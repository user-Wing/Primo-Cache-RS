//! Redo log for a single persistent lab file. Windows file identity, never a drive letter.
//! Acknowledgement requires a synced payload and two separately synced commits.
//! A verified committed prefix may be followed by one interrupted append.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use xxhash_rust::xxh3::{xxh3_64, xxh3_64_with_seed};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut [u32; 13]) -> i32;
}

fn open(path: &Path, create: bool) -> io::Result<(File, [u32; 13])> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(create)
        .share_mode(0)
        .custom_flags(0x00200000)
        .open(path)?; // OPEN_REPARSE_POINT
    let info = file_info(&file)?;
    Ok((file, info))
}

pub(crate) fn file_info(file: &File) -> io::Result<[u32; 13]> {
    let mut info = [0; 13];
    // BY_HANDLE_FILE_INFORMATION contains 13 consecutive DWORDs on Windows.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info[0] & 0x410 != 0 || info[10] != 1 || info[11] | info[12] == 0 {
        return Err(io::Error::other(
            "expected a single-link regular file with stable identity",
        ));
    }
    Ok(info)
}

// Keep each header and record in separate 16 KiB-aligned ranges.
const PAGE: usize = 16 * 1024;
const DATA: u64 = (2 * PAGE) as u64;
const MAGIC: &[u8; 8] = b"PRIMOW03";

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "journal identity, length or checksum mismatch",
    )
}

fn invalid_heads(magic: &[u8]) -> io::Error {
    if magic == b"PRIMOW01" || magic == b"PRIMOW02" {
        io::Error::other("legacy journal: replay the original pair with the matching version")
    } else {
        invalid()
    }
}

pub(crate) struct Journal {
    file: File,
    identity: u64,
    generation: u64,
    tip: u64,
    record: Vec<u8>,
    pub blocks: u64,
    pub records: u64,
    failed: bool,
}

impl Journal {
    pub fn open(
        source: &Path,
        path: &Path,
        block: usize,
        create: bool,
    ) -> io::Result<(File, Self)> {
        let (mut data, info) = open(source, false)?;
        let size = data.metadata()?.len();
        if size == 0 || !size.is_multiple_of(block as u64) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if create {
            data.sync_all()?;
        }
        let (file, journal_info) = open(path, create)?;
        let mut identity = 0;
        // Creation time, volume serial and file index of each file.
        for fields in [info, journal_info] {
            for i in [1, 2, 7, 11, 12] {
                identity = xxh3_64_with_seed(&fields[i].to_le_bytes(), identity);
            }
        }
        identity = xxh3_64_with_seed(&size.to_le_bytes(), identity);
        identity = xxh3_64_with_seed(&(block as u64).to_le_bytes(), identity);
        let mut log = Self {
            file,
            identity,
            generation: 0,
            tip: identity,
            blocks: size / block as u64,
            records: 0,
            record: vec![0; (block + 16).next_multiple_of(PAGE)],
            failed: false,
        };
        if create {
            log.publish(false)?;
            return Ok((data, log));
        }
        log.recover(&mut data, block)?;
        Ok((data, log))
    }

    fn recover(&mut self, data: &mut File, block: usize) -> io::Result<()> {
        let size = self.file.metadata()?.len();
        if size < DATA {
            let mut magic = [0; 8];
            self.file.read_exact(&mut magic)?;
            return Err(invalid_heads(&magic));
        }
        let mut heads = [[0; PAGE]; 2];
        let mut newest = 0;
        let mut drained = false;
        // Select on header integrity alone. Never fall back to an older
        // commitment if verification of the newest payload fails.
        for i in 0..2 {
            self.file.read_exact(&mut heads[i])?;
            let h = &heads[i];
            let get = |at| u64::from_le_bytes(h[at..at + 8].try_into().unwrap());
            if xxh3_64(&h[..PAGE - 8]) != get(PAGE - 8) {
                continue;
            }
            if &h[..8] != MAGIC || get(8) != self.identity || get(16) == 0 || get(40) > 1 {
                return Err(invalid());
            }
            if self.generation != 0 && self.generation.abs_diff(get(16)) > 1 {
                return Err(invalid());
            }
            if get(16) > self.generation {
                newest = i;
                self.generation = get(16);
                self.records = get(24);
                self.tip = get(32);
                drained = get(40) != 0;
            } else if get(16) == self.generation && *h != heads[newest] {
                return Err(invalid());
            }
        }
        if self.generation == 0 {
            return Err(invalid_heads(&heads[0][..8]));
        }
        let len = size - DATA;
        let stride = self.record.len() as u64;
        let committed = self.records.checked_mul(stride).ok_or_else(invalid)?;
        if drained {
            if self.records == 0 || len > committed {
                return Err(invalid());
            }
        } else {
            if len < committed || len - committed > stride {
                return Err(invalid());
            }
            self.scan(block, None)?;
        }
        // Repair the other head before any further update, including clear.
        if heads[0] != heads[1] {
            self.write_head(1 - newest, &heads[newest])?;
        } else {
            // A dead process may have written the second copy without syncing it.
            self.file.sync_all()?;
        }
        if drained {
            return self.finish_clear();
        }
        if len != committed {
            self.file.set_len(DATA + committed)?;
            self.file.sync_all()?;
        }
        if self.records != 0 {
            self.scan(block, Some(data))?;
            data.sync_all()?;
            self.clear()?;
        }
        Ok(())
    }

    fn scan(&mut self, block: usize, mut replay: Option<&mut File>) -> io::Result<()> {
        self.file.seek(io::SeekFrom::Start(DATA))?;
        let mut tip = self.identity;
        for _ in 0..self.records {
            let r = &mut self.record;
            self.file.read_exact(r)?;
            let key = u64::from_le_bytes(r[..8].try_into().unwrap());
            let end = r.len() - 8;
            tip = xxh3_64_with_seed(&r[..end], tip);
            if key >= self.blocks || tip.to_le_bytes() != r[end..] {
                return Err(invalid());
            }
            if let Some(data) = &mut replay {
                data.seek(io::SeekFrom::Start(key * block as u64))?;
                data.write_all(&r[8..8 + block])?;
            }
        }
        if tip != self.tip {
            return Err(invalid());
        }
        Ok(())
    }

    fn write_head(&mut self, index: usize, h: &[u8; PAGE]) -> io::Result<()> {
        self.file.seek(io::SeekFrom::Start((index * PAGE) as u64))?;
        self.file.write_all(h)?;
        self.file.sync_all()
    }

    fn publish(&mut self, drained: bool) -> io::Result<()> {
        self.generation = self.generation.checked_add(1).ok_or_else(invalid)?;
        let mut h = [0; PAGE];
        h[..8].copy_from_slice(MAGIC);
        let fields = [
            self.identity,
            self.generation,
            self.records,
            self.tip,
            u64::from(drained),
        ];
        for (dst, field) in h[8..].as_chunks_mut::<8>().0.iter_mut().zip(fields) {
            dst.copy_from_slice(&field.to_le_bytes());
        }
        let sum = xxh3_64(&h[..PAGE - 8]);
        h[PAGE - 8..].copy_from_slice(&sum.to_le_bytes());
        self.write_head(0, &h)?;
        self.write_head(1, &h)
    }

    pub fn append(&mut self, key: u64, bytes: &[u8]) -> io::Result<()> {
        if key >= self.blocks || self.failed {
            return Err(io::Error::other(
                "journal unavailable or write out of range",
            ));
        }
        let end = self.record.len() - 8;
        self.record[..8].copy_from_slice(&key.to_le_bytes());
        self.record[8..8 + bytes.len()].copy_from_slice(bytes);
        self.tip = xxh3_64_with_seed(&self.record[..end], self.tip);
        self.record[end..].copy_from_slice(&self.tip.to_le_bytes());
        self.failed = true;
        self.file.seek(io::SeekFrom::End(0))?;
        self.file.write_all(&self.record)?;
        self.file.sync_all()?;
        self.records += 1;
        self.publish(false)?;
        self.failed = false;
        Ok(())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("journal must be reopened"));
        }
        if self.records == 0 {
            return Ok(());
        }
        // The caller has synced the source. Both heads must record this
        // before any committed body byte can be discarded.
        self.failed = true;
        self.publish(true)?;
        self.finish_clear()
    }

    fn finish_clear(&mut self) -> io::Result<()> {
        self.file.set_len(DATA)?;
        self.file.sync_all()?;
        self.records = 0;
        self.tip = self.identity;
        self.publish(false)?;
        self.failed = false;
        Ok(())
    }
}
