//! Durable sequential split writes for a dedicated pair of local lab files.
//! An append never replaces committed bytes. The SSD owns dirty ranges until
//! their source writes, flush and readback have all succeeded.
use crate::{Aligned, BLOCK, journal::file_info};
use std::{
    fs::{File, OpenOptions},
    io::{self, Error, ErrorKind},
    os::windows::fs::{FileExt, OpenOptionsExt},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use xxhash_rust::xxh3::xxh3_64;

const PAGE: usize = 16 * 1024;
const DATA: u64 = (2 * PAGE) as u64;
const STEP: usize = 4 << 20;
const LIMIT: usize = (PAGE - 128) / 24;
const MAGIC: &[u8; 8] = b"PRMSPL01";

fn invalid() -> Error {
    Error::new(
        ErrorKind::InvalidData,
        "invalid split cache or file identity",
    )
}

fn open(path: &Path, new: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(new)
        .share_mode(0)
        .custom_flags(0x20200000) // NO_BUFFERING | OPEN_REPARSE_POINT
        .open(path)
}

fn id(f: &File) -> io::Result<[u8; 28]> {
    let s = file_info(f)?;
    let mut bytes = [0; 28];
    for (dst, field) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([s[7], s[11], s[12], s[1], s[2], s[8], s[9]])
    {
        dst.copy_from_slice(&field.to_le_bytes());
    }
    Ok(bytes)
}

fn write(file: &File, at: u64, bytes: &[u8]) -> io::Result<()> {
    for (i, b) in bytes.chunks(STEP).enumerate() {
        if file.seek_write(b, at + (i * STEP) as u64)? != b.len() {
            return Err(ErrorKind::WriteZero.into());
        }
    }
    Ok(())
}

fn read(file: &File, at: u64, bytes: &mut [u8]) -> io::Result<()> {
    for (i, b) in bytes.chunks_mut(STEP).enumerate() {
        if file.seek_read(b, at + (i * STEP) as u64)? != b.len() {
            return Err(ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

fn initialize(file: &File, size: u64) -> io::Result<()> {
    // Materialize the entire file before timing, so a later skip on NTFS
    // does not first have to zero a gap in the foreground.
    file.set_len(size)?;
    let zeros = vec![0; STEP + BLOCK];
    let start = zeros.as_ptr().align_offset(BLOCK);
    for pos in (0..size).step_by(STEP) {
        let n = (size - pos).min(STEP as u64) as usize;
        write(file, pos, &zeros[start..start + n])?;
    }
    file.sync_all()
}

#[derive(Clone, Copy)]
struct Extent {
    at: u64,
    len: u64,
    sum: u64,
}

#[derive(Default)]
struct State {
    generation: u64,
    committed: u64,
    pending: Vec<Extent>,
}

impl State {
    fn dirty(&self) -> u64 {
        self.pending.iter().map(|e| e.len).sum()
    }

    fn encode(&self, ids: &[[u8; 28]; 2]) -> Aligned<PAGE> {
        let mut p = Aligned([0; PAGE]);
        let b = &mut p.0;
        b[..8].copy_from_slice(MAGIC);
        b[8..36].copy_from_slice(&ids[0]);
        b[36..64].copy_from_slice(&ids[1]);
        let head = [self.generation, self.committed, self.pending.len() as u64];
        let values = head
            .into_iter()
            .chain(self.pending.iter().flat_map(|e| [e.at, e.len, e.sum]));
        for (slot, value) in b[64..].as_chunks_mut::<8>().0.iter_mut().zip(values) {
            slot.copy_from_slice(&value.to_le_bytes());
        }
        let hash = xxh3_64(&b[..PAGE - 8]);
        b[PAGE - 8..].copy_from_slice(&hash.to_le_bytes());
        p
    }

    fn decode(b: &[u8; PAGE], ids: &[[u8; 28]; 2], size: u64, capacity: u64) -> io::Result<Self> {
        let get = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        if &b[..8] != MAGIC
            || b[8..36] != ids[0]
            || b[36..64] != ids[1]
            || xxh3_64(&b[..PAGE - 8]) != get(PAGE - 8)
            || get(80) > LIMIT as u64
            || get(72) > size
            || !get(72).is_multiple_of(BLOCK as u64)
            || get(64) == 0
        {
            return Err(invalid());
        }
        let mut s = Self {
            generation: get(64),
            committed: get(72),
            pending: vec![],
        };
        let mut last = 0;
        for i in 0..get(80) as usize {
            let at = 88 + 24 * i;
            let e = Extent {
                at: get(at),
                len: get(at + 8),
                sum: get(at + 16),
            };
            if e.at < last
                || e.at > s.committed
                || e.len == 0
                || e.len > STEP as u64
                || e.len > s.committed - e.at
                || !(e.at | e.len).is_multiple_of(BLOCK as u64)
            {
                return Err(invalid());
            }
            last = e.at + e.len;
            s.pending.push(e);
        }
        if s.dirty() > capacity {
            return Err(invalid());
        }
        Ok(s)
    }
}

pub struct Split {
    source: File,
    cache: File,
    ids: [[u8; 28]; 2],
    size: u64,
    capacity: u64,
    state: State,
    failed: bool,
    last: Instant,
    copied: usize,
    checked: usize,
}

impl Split {
    /// Both paths must be new. Capacity excludes the 32 KiB of commit metadata.
    pub fn create(source: &Path, cache: &Path, size: u64, capacity: u64) -> io::Result<Self> {
        if capacity == 0
            || size < capacity
            || size > i64::MAX as u64 - DATA
            || !(size | capacity).is_multiple_of(BLOCK as u64)
        {
            return Err(invalid());
        }
        let source = open(source, true)?;
        let cache = open(cache, true)?;
        initialize(&source, size)?;
        initialize(&cache, capacity + DATA)?;
        let ids = [id(&source)?, id(&cache)?];
        let mut this = Self {
            source,
            cache,
            ids,
            size,
            capacity,
            state: State::default(),
            failed: true,
            last: Instant::now(),
            copied: 0,
            checked: 0,
        };
        this.commit()?;
        Ok(this)
    }

    /// Never initialize a missing cache or guess a drive identity on recovery.
    pub fn reopen(source: &Path, cache: &Path) -> io::Result<Self> {
        let source = open(source, false)?;
        let cache = open(cache, false)?;
        let ids = [id(&source)?, id(&cache)?];
        let size = source.metadata()?.len();
        let capacity = cache
            .metadata()?
            .len()
            .checked_sub(DATA)
            .ok_or_else(invalid)?;
        let mut page = Aligned([0; PAGE]);
        let mut valid = Vec::new();
        for at in [0, PAGE as u64] {
            read(&cache, at, &mut page.0)?;
            if let Ok(state) = State::decode(&page.0, &ids, size, capacity) {
                valid.push((at, state));
            }
        }
        valid.sort_by_key(|(_, s)| s.generation);
        let (at, state) = valid.pop().ok_or_else(invalid)?;
        let this = Self {
            source,
            cache,
            ids,
            size,
            capacity,
            state,
            failed: false,
            last: Instant::now(),
            copied: 0,
            checked: 0,
        };
        this.verify_cache()?;
        // Recovery can itself be interrupted. Never rewrite the newest good copy.
        if valid
            .first()
            .is_none_or(|(_, s)| s.generation != this.state.generation)
        {
            let repair = this.state.encode(&this.ids);
            write(&this.cache, PAGE as u64 - at, &repair.0)?;
        }
        this.cache.sync_all()?;
        Ok(this)
    }

    fn commit(&mut self) -> io::Result<()> {
        self.failed = true;
        self.state.generation = self.state.generation.checked_add(1).ok_or_else(invalid)?;
        let page = self.state.encode(&self.ids);
        for at in [0, PAGE as u64] {
            write(&self.cache, at, &page.0)?;
            self.cache.sync_all()?;
        }
        self.failed = false;
        Ok(())
    }

    pub fn committed(&self) -> u64 {
        self.state.committed
    }
    pub fn dirty(&self) -> u64 {
        self.state.dirty()
    }

    /// Split one batch by the measured source and SSD write rates. All writes
    /// are append-only; at capacity additional data goes entirely to source.
    pub fn append(&mut self, bytes: &[u8], source_rate: u32, cache_rate: u32) -> io::Result<u64> {
        if self.failed
            || source_rate == 0
            || bytes.is_empty()
            || !bytes.len().is_multiple_of(BLOCK)
            || bytes.as_ptr().align_offset(BLOCK) != 0
            || bytes.len() as u64 > self.size - self.committed()
        {
            return Err(invalid());
        }
        let total = u64::from(source_rate) + u64::from(cache_rate);
        let pages = bytes.len() / BLOCK;
        let want = ((pages as u128 * cache_rate as u128 + u128::from(total / 2))
            / u128::from(total)) as usize;
        let free = (self.capacity - self.dirty()) as usize;
        let n = (want.min(pages - 1) * BLOCK)
            .min(free)
            .min((LIMIT - self.state.pending.len()) * STEP);
        let (direct, spill) = bytes.split_at(bytes.len() - n);
        let base = self.committed();
        let slot = DATA + self.dirty();
        self.failed = true;
        if n == 0 {
            write(&self.source, base, direct)?;
            self.source.sync_all()?;
        } else {
            let extents = thread::scope(|scope| -> io::Result<Vec<Extent>> {
                let dest = scope.spawn(|| {
                    write(&self.source, base, direct)?;
                    self.source.sync_all()
                });
                let ssd = scope.spawn(|| {
                    write(&self.cache, slot, spill)?;
                    self.cache.sync_all()
                });
                let list = spill
                    .chunks(STEP)
                    .enumerate()
                    .map(|(i, part)| Extent {
                        at: base + (direct.len() + i * STEP) as u64,
                        len: part.len() as u64,
                        sum: xxh3_64(part),
                    })
                    .collect();
                dest.join().unwrap()?;
                ssd.join().unwrap()?;
                Ok(list)
            })?;
            self.state.pending.extend(extents);
        }
        self.state.committed += bytes.len() as u64;
        self.commit()?;
        self.last = Instant::now();
        Ok(n as u64)
    }

    /// Read a complete committed prefix, skipping the holes still owned by L2.
    pub fn read_all(&mut self, out: &mut [u8]) -> io::Result<()> {
        if self.failed
            || out.len() as u64 != self.committed()
            || out.as_ptr().align_offset(BLOCK) != 0
        {
            return Err(invalid());
        }
        let mut rest = &mut *out;
        let mut at = 0;
        let mut slot = DATA;
        let mut entries = self.state.pending.iter().peekable();
        while let Some(first) = entries.next() {
            let from = first.at;
            let mut end = from + first.len;
            while let Some(e) = entries.next_if(|e| e.at == end) {
                end += e.len;
            }
            let (prefix, tail) = rest.split_at_mut((from - at) as usize);
            let (cached, tail) = tail.split_at_mut((end - from) as usize);
            thread::scope(|scope| -> io::Result<()> {
                let job = scope.spawn(|| read(&self.source, at, prefix));
                read(&self.cache, slot, cached)?;
                job.join().unwrap()
            })?;
            rest = tail;
            slot += end - from;
            at = end;
        }
        read(&self.source, at, rest)?;
        for e in &self.state.pending {
            if xxh3_64(&out[e.at as usize..(e.at + e.len) as usize]) != e.sum {
                return Err(invalid());
            }
        }
        self.last = Instant::now();
        Ok(())
    }

    fn verify_cache(&self) -> io::Result<()> {
        let mut buf = vec![0; STEP + BLOCK];
        let start = buf.as_ptr().align_offset(BLOCK);
        let mut slot = DATA;
        for e in &self.state.pending {
            let bytes = &mut buf[start..start + e.len as usize];
            read(&self.cache, slot, bytes)?;
            if xxh3_64(bytes) != e.sum {
                return Err(invalid());
            }
            slot += e.len;
        }
        Ok(())
    }

    // A failed drain never clears the manifest. A repeated drain is idempotent.
    // One idle tick moves at most one extent; a foreground operation resets the timer.
    pub fn idle_tick(&mut self, quiet: Duration) -> io::Result<bool> {
        if self.failed {
            return Err(invalid());
        }
        if self.state.pending.is_empty() || self.last.elapsed() < quiet {
            return Ok(false);
        }
        // Verify in separate ticks so that a new foreground request can interrupt
        // either phase at the next 4 MiB boundary. Appends never overwrite prior data.
        let copying = self.copied < self.state.pending.len();
        let e = self.state.pending[if copying { self.copied } else { self.checked }];
        let mut buf = vec![0; e.len as usize + BLOCK];
        let start = buf.as_ptr().align_offset(BLOCK);
        let bytes = &mut buf[start..start + e.len as usize];
        if copying {
            let slot = DATA
                + self.state.pending[..self.copied]
                    .iter()
                    .map(|e| e.len)
                    .sum::<u64>();
            read(&self.cache, slot, bytes)?;
            if xxh3_64(bytes) != e.sum {
                return Err(invalid());
            }
            write(&self.source, e.at, bytes)?;
            if self.copied + 1 == self.state.pending.len() {
                self.source.sync_all()?;
            }
            self.copied += 1;
        } else {
            read(&self.source, e.at, bytes)?;
            if xxh3_64(bytes) != e.sum {
                self.copied = 0;
                self.checked = 0;
                return Err(invalid());
            }
            self.checked += 1;
            if self.checked == self.state.pending.len() {
                self.state.pending.clear();
                self.copied = 0;
                self.checked = 0;
                self.commit()?;
            }
        }
        Ok(true)
    }

    /// Schedule after a burst. The foreground may keep appending or reading
    /// through the same mutex. Only active I/O time is reported, excluding idle waits.
    pub fn flush_when_idle(
        shared: &std::sync::Mutex<Self>,
        quiet: Duration,
    ) -> io::Result<Duration> {
        let mut elapsed = Duration::ZERO;
        loop {
            let mut disk = shared
                .lock()
                .map_err(|_| Error::other("split worker poisoned"))?;
            if disk.failed {
                return Err(invalid());
            }
            if disk.state.pending.is_empty() {
                return Ok(elapsed);
            }
            let remaining = quiet.saturating_sub(disk.last.elapsed());
            if !remaining.is_zero() {
                drop(disk);
                thread::sleep(remaining);
                continue;
            }
            let start = Instant::now();
            disk.idle_tick(quiet)?;
            elapsed += start.elapsed();
            drop(disk);
            thread::yield_now();
        }
    }

    pub fn drain(&mut self) -> io::Result<()> {
        while self.idle_tick(Duration::ZERO)? {}
        Ok(())
    }
}
