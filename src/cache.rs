use super::{Aligned, BLOCK};
use std::{
    collections::HashMap,
    fs::File,
    hash::{DefaultHasher, Hasher},
    io,
    os::windows::fs::FileExt,
};

type Block = Aligned<BLOCK>;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tier {
    Source,
    Ram,
    Ssd,
}

pub(crate) fn checksum(buf: &[u8]) -> u64 {
    let mut hash = DefaultHasher::new();
    hash.write(buf);
    hash.finish()
}

fn offset(key: u64, size: usize) -> io::Result<u64> {
    key.checked_mul(size as u64)
        .ok_or(io::ErrorKind::InvalidInput.into())
}

pub fn read_at(file: &File, key: u64, buf: &mut [u8]) -> io::Result<()> {
    if file.seek_read(buf, offset(key, buf.len())?)? != buf.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

pub fn read_block(file: &File, key: u64, buf: &mut Block) -> io::Result<()> {
    read_at(file, key, &mut buf.0)
}

pub fn write_blocks(file: &File, key: u64, data: &[u8]) -> io::Result<()> {
    if file.seek_write(data, offset(key, BLOCK)?)? != data.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

// L1 is direct-mapped. L2 uses FIFO. Both indexes grow only on first touch.
pub struct Cache {
    pub source: File,
    pub(crate) others: Vec<File>,
    pub ssd: Option<File>,
    block: usize,
    pub(crate) ram_slots: u64,
    ram: HashMap<u64, (u64, Box<[u8]>)>,
    pub(crate) capacity: u64,
    index: HashMap<u64, u64>,
    slots: HashMap<u64, (u64, u64)>,
    next: u64,
}

impl Cache {
    pub fn new(source: File, ssd: File, capacity: usize) -> io::Result<Self> {
        Self::layers(source, Some(ssd), BLOCK, 0, offset(capacity as u64, BLOCK)?)
    }

    pub fn layers(
        source: File,
        ssd: Option<File>,
        block: usize,
        ram: u64,
        disk: u64,
    ) -> io::Result<Self> {
        if !matches!(block, 4096 | 65536 | 1048576) || !ram.is_multiple_of(block as u64) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut cache = Self {
            source,
            others: Vec::new(),
            ssd,
            block,
            ram_slots: ram / block as u64,
            ram: HashMap::new(),
            capacity: 0,
            index: HashMap::new(),
            slots: HashMap::new(),
            next: 0,
        };
        cache.resize(disk)?;
        Ok(cache)
    }

    pub fn resize(&mut self, bytes: u64) -> io::Result<()> {
        if bytes > i64::MAX as u64
            || !bytes.is_multiple_of(self.block as u64)
            || (bytes > 0 && self.ssd.is_none())
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.ram.clear();
        self.index.clear();
        self.slots.clear();
        self.capacity = 0;
        self.next = 0;
        if let Some(file) = &self.ssd {
            file.set_len(bytes)?;
        }
        self.capacity = bytes / self.block as u64;
        Ok(())
    }

    pub(crate) fn invalidate(&mut self, key: u64) {
        if self.ram_slots > 0 {
            let slot = key % self.ram_slots;
            if self.ram.get(&slot).is_some_and(|(tag, _)| *tag == key) {
                self.ram.remove(&slot);
            }
        }
        if let Some(slot) = self.index.remove(&key) {
            self.slots.remove(&slot);
        }
    }

    pub(crate) fn evict_ram(&mut self, slot: u64) {
        self.ram.remove(&slot);
    }

    pub(crate) fn evict_disk(&mut self, slot: u64) {
        if let Some((old, _)) = self.slots.remove(&slot) {
            self.index.remove(&old);
        }
    }

    pub(crate) fn keep_disk(&mut self, slot: u64, key: u64, sum: u64) {
        self.index.insert(key, slot);
        self.slots.insert(slot, (key, sum));
    }

    pub(crate) fn used_keys(&self) -> impl Iterator<Item = (u64, Tier)> + '_ {
        self.ram
            .values()
            .map(|(k, _)| (*k, Tier::Ram))
            .chain(self.index.keys().map(|k| (*k, Tier::Ssd)))
    }

    pub(crate) fn keep_ram(&mut self, key: u64, data: &[u8]) {
        let slot = key % self.ram_slots;
        let (tag, bytes) = self
            .ram
            .entry(slot)
            .or_insert_with(|| (key, vec![0; self.block].into_boxed_slice()));
        bytes.copy_from_slice(data);
        *tag = key;
    }

    pub(crate) fn clear_volume(&mut self, id: u64) {
        let n = 1 + self.others.len() as u64;
        self.ram.retain(|_, (key, _)| *key % n != id);
        self.index.retain(|key, _| *key % n != id);
        self.slots.retain(|_, (key, _)| *key % n != id);
    }

    pub(crate) fn backing(&self, key: u64) -> (&File, u64) {
        let n = 1 + self.others.len() as u64;
        let file = match key % n {
            0 => &self.source,
            i => &self.others[i as usize - 1],
        };
        (file, key / n)
    }

    pub fn write(&mut self, key: u64, buf: &Block) -> io::Result<()> {
        self.write_chunk(key, &buf.0)
    }

    pub fn write_chunk(&mut self, key: u64, data: &[u8]) -> io::Result<()> {
        if data.len() != self.block {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.invalidate(key);
        let (file, local) = self.backing(key);
        write_blocks(file, offset(local, self.block)? / BLOCK as u64, data)
    }

    pub fn read(&mut self, key: u64, buf: &mut Block) -> io::Result<bool> {
        Ok(self.read_chunk(key, &mut buf.0)? != Tier::Source)
    }

    pub fn read_chunk(&mut self, key: u64, data: &mut [u8]) -> io::Result<Tier> {
        self.lookup(key, data, true, true, true, |_| false)
            .map(|(tier, _)| tier)
    }

    pub(crate) fn lookup(
        &mut self,
        key: u64,
        data: &mut [u8],
        admit: bool,
        allow_ram: bool,
        allow_disk: bool,
        reserved: impl Fn(u64) -> bool,
    ) -> io::Result<(Tier, bool)> {
        if data.len() != self.block {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let ram_slot = key.checked_rem(self.ram_slots).filter(|_| allow_ram);
        if let Some(slot) = ram_slot
            && let Some((tag, bytes)) = self.ram.get(&slot)
            && *tag == key
        {
            data.copy_from_slice(bytes);
            return Ok((Tier::Ram, false));
        }
        let mut tier = Tier::Source;
        let mut filled = false;
        if allow_disk && let Some(&slot) = self.index.get(&key) {
            if read_at(self.ssd.as_ref().unwrap(), slot, data).is_ok()
                && self.slots.get(&slot) == Some(&(key, checksum(data)))
            {
                tier = Tier::Ssd;
            } else {
                self.invalidate(key);
            }
        }
        if tier == Tier::Source {
            let (file, local) = self.backing(key);
            read_at(file, local, data)?;
            if admit && allow_disk && self.capacity > 0 {
                let slot = self.next;
                self.next = (slot + 1) % self.capacity;
                if !reserved(slot) {
                    self.evict_disk(slot);
                    let sector = slot * (self.block / BLOCK) as u64;
                    if write_blocks(self.ssd.as_ref().unwrap(), sector, data).is_ok() {
                        self.keep_disk(slot, key, checksum(data));
                        filled = true;
                    }
                }
            }
        }
        if admit && ram_slot.is_some() {
            self.keep_ram(key, data);
        }
        Ok((tier, filled))
    }
}
