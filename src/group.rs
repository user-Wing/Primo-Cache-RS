//! File-backed groups. One owner serializes reads, writes and flushes.
use crate::{
    BLOCK,
    cache::{Cache, Tier, checksum, read_at, write_blocks},
    journal::Journal,
};
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Mode {
    #[default]
    Active,
    Paused,
    Frozen,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Pause,
    Freeze,
    Resume,
    Clear,
    Flush,
    StopDelay,
    ResumeDelay,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub mode: Mode,
    pub delaying: bool,
    pub reads: u64,
    pub ram_hits: u64,
    pub disk_hits: u64,
    pub writes: u64,
    pub committed: u64,
    pub dirty: usize,
    pub prefetched: u64,
    pub prefetch_requested: u64,
    pub cached_writes: u64,
    pub disk_fills: u64,
    pub urgent: u64,
    pub regular: u64,
    pub ram_used: u64,
    pub disk_used: u64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub enum WriteMode {
    #[default]
    Original,
    Smart,
    Idle,
    Buffer,
    Balanced,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Settings {
    pub mode: WriteMode,
    pub ignore_busy: bool,
    pub keep_after_flush: bool,
    pub spill: bool,
    pub ram_read: Option<u8>,
    pub ssd_read: Option<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct Volume {
    pub read: bool,
    pub l1: bool,
    pub l2: bool,
    pub delay: bool,
}

impl Default for Volume {
    fn default() -> Self {
        Self {
            read: true,
            l1: true,
            l2: true,
            delay: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Ram(u64),
    Disk(u64),
}

enum Dirty {
    Ram(Box<[u8]>),
    Disk(u64), // checksum, never fall back to stale source bytes
}

struct Pending {
    key: u64,
    since: Instant,
    data: Dirty,
}

pub struct Group {
    cache: Cache,
    block: usize,
    stats: Vec<Stats>,
    delay: Option<Duration>,
    settings: Settings,
    volumes: Vec<Volume>,
    ram_write: Option<u64>,
    disk_write: Option<u64>,
    pending: BTreeMap<Slot, Pending>,
    last_drain: Option<Instant>,
    journal: Option<Journal>,
}

impl Group {
    pub fn new(
        mut sources: Vec<File>,
        ssd: Option<File>,
        block: usize,
        ram: u64,
        disk: u64,
        delay: Option<Duration>,
    ) -> io::Result<Self> {
        if sources.is_empty() || delay.is_some_and(|t| t.is_zero() || (ram == 0 && disk == 0)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let stats = vec![
            Stats {
                delaying: delay.is_some(),
                ..Stats::default()
            };
            sources.len()
        ];
        let mut cache = Cache::layers(sources.remove(0), ssd, block, ram, disk)?;
        cache.others = sources;
        Ok(Self {
            cache,
            block,
            volumes: vec![Volume::default(); stats.len()],
            settings: Settings::default(),
            ram_write: None,
            disk_write: None,
            last_drain: None,
            stats,
            delay,
            pending: BTreeMap::new(),
            journal: None,
        })
    }

    /// Pair an existing dedicated lab file with a new log exactly once.
    /// Never use this to replace a missing log after a crash.
    pub fn create_journaled(
        source: &Path,
        log: &Path,
        block: usize,
        ram: u64,
        delay: Duration,
    ) -> io::Result<Self> {
        Self::open_journaled(source, log, block, ram, delay, true)
    }

    /// Reopen the original pair. Keep both files together without outside
    /// modifications. Missing, empty, damaged or legacy logs fail closed.
    pub fn journaled(
        source: &Path,
        log: &Path,
        block: usize,
        ram: u64,
        delay: Duration,
    ) -> io::Result<Self> {
        Self::open_journaled(source, log, block, ram, delay, false)
    }

    fn open_journaled(
        source: &Path,
        log: &Path,
        block: usize,
        ram: u64,
        delay: Duration,
        create: bool,
    ) -> io::Result<Self> {
        if !matches!(block, 4096 | 65536 | 1048576)
            || ram == 0
            || !ram.is_multiple_of(block as u64)
            || delay.is_zero()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (file, journal) = Journal::open(source, log, block, create)?;
        let mut g = Self::new(vec![file], None, block, ram, 0, Some(delay))?;
        g.journal = Some(journal);
        Ok(g)
    }

    pub fn stats(&self) -> &[Stats] {
        &self.stats
    }

    pub fn snapshot(&self) -> Vec<Stats> {
        let mut stats = self.stats.clone();
        let n = stats.len() as u64;
        for (key, tier) in self
            .cache
            .used_keys()
            .chain(self.pending.iter().map(|(slot, p)| {
                (
                    p.key,
                    if matches!(slot, Slot::Ram(_)) {
                        Tier::Ram
                    } else {
                        Tier::Ssd
                    },
                )
            }))
        {
            let s = &mut stats[(key % n) as usize];
            if tier == Tier::Ram {
                s.ram_used += 1;
            } else {
                s.disk_used += 1;
            }
        }
        stats
    }

    /// Apply the layout once, before any access. Journaled groups always drain atomically.
    pub fn with_policy(mut self, volumes: Vec<Volume>, settings: Settings) -> io::Result<Self> {
        if self.journal.is_some()
            || volumes.len() != self.stats.len()
            || self.ram_write.is_some()
            || self.disk_write.is_some()
            || self
                .stats
                .iter()
                .any(|s| s.reads + s.writes + s.prefetched != 0)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let split = |slots: &mut u64, read: Option<u8>| -> io::Result<Option<u64>> {
            let Some(read) = read else { return Ok(None) };
            if read > 100 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let total = *slots;
            *slots = total * u64::from(read) / 100;
            Ok(Some(total - *slots))
        };
        self.ram_write = split(&mut self.cache.ram_slots, settings.ram_read)?;
        self.disk_write = split(&mut self.cache.capacity, settings.ssd_read)?;
        self.settings = settings;
        self.volumes = volumes;
        for i in 0..self.stats.len() {
            self.stats[i].delaying = self.delay.is_some() && self.volumes[i].delay;
            if self.stats[i].delaying && self.write_slots(i) == (0, 0) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Ok(self)
    }

    fn write_slots(&self, v: usize) -> (u64, u64) {
        let policy = self.volumes[v];
        let ram = if policy.l1 {
            self.ram_write.unwrap_or(self.cache.ram_slots)
        } else {
            0
        };
        let disk = if policy.l2 && (ram == 0 || self.settings.spill) {
            self.disk_write.unwrap_or(self.cache.capacity)
        } else {
            0
        };
        (ram, disk)
    }

    fn slots(&self, key: u64) -> [Option<Slot>; 2] {
        let (ram, disk) = self.write_slots((key % self.stats.len() as u64) as usize);
        let start = if self.disk_write.is_some() {
            self.cache.capacity
        } else {
            0
        };
        [
            key.checked_rem(ram).map(Slot::Ram),
            key.checked_rem(disk).map(|s| Slot::Disk(start + s)),
        ]
    }

    fn pending_slot(&self, key: u64) -> Option<Slot> {
        self.slots(key)
            .into_iter()
            .flatten()
            .find(|s| self.pending.get(s).is_some_and(|p| p.key == key))
    }

    fn key(&self, volume: usize, block: u64, len: usize) -> io::Result<u64> {
        if volume >= self.stats.len()
            || len != self.block
            || block >= i64::MAX as u64 / self.block as u64
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        block
            .checked_mul(self.stats.len() as u64)
            .and_then(|base| base.checked_add(volume as u64))
            .ok_or(io::ErrorKind::InvalidInput.into())
    }

    fn lookup(&mut self, volume: usize, key: u64, buf: &mut [u8]) -> io::Result<Tier> {
        let v = self.volumes[volume];
        let shared_dirty = self.ram_write.is_none()
            && key
                .checked_rem(self.cache.ram_slots)
                .is_some_and(|slot| self.pending.contains_key(&Slot::Ram(slot)));
        let (tier, filled) = self.cache.lookup(
            key,
            buf,
            self.stats[volume].mode == Mode::Active,
            v.l1 && !shared_dirty,
            v.l2,
            |slot| self.pending.contains_key(&Slot::Disk(slot)),
        )?;
        self.stats[volume].disk_fills += u64::from(filled);
        Ok(tier)
    }

    fn copy_dirty(&self, slot: Slot, buf: &mut [u8]) -> io::Result<Tier> {
        match (&self.pending[&slot].data, slot) {
            (Dirty::Ram(data), _) => {
                buf.copy_from_slice(data);
                Ok(Tier::Ram)
            }
            (Dirty::Disk(sum), Slot::Disk(pos)) => {
                read_at(self.cache.ssd.as_ref().unwrap(), pos, buf)?;
                if *sum != checksum(buf) {
                    return Err(io::Error::other("dirty L2 checksum mismatch"));
                }
                Ok(Tier::Ssd)
            }
            _ => unreachable!(),
        }
    }

    pub fn read(&mut self, volume: usize, block: u64, buf: &mut [u8]) -> io::Result<Tier> {
        let key = self.key(volume, block, buf.len())?;
        let tier = if let Some(slot) = self.pending_slot(key) {
            self.copy_dirty(slot, buf)?
        } else if self.stats[volume].mode == Mode::Paused || !self.volumes[volume].read {
            read_at(self.cache.backing(key).0, block, buf)?;
            Tier::Source
        } else {
            self.lookup(volume, key, buf)?
        };
        let stats = &mut self.stats[volume];
        stats.reads += 1;
        stats.ram_hits += u64::from(tier == Tier::Ram);
        stats.disk_hits += u64::from(tier == Tier::Ssd);
        Ok(tier)
    }

    fn stage_disk(&mut self, pos: u64, key: u64, since: Instant, bytes: &[u8]) -> io::Result<()> {
        let slot = Slot::Disk(pos);
        if self.pending.contains_key(&slot) {
            // Never overwrite the only copy of an acknowledged block.
            self.drain(None, Some(&[slot]), true)?;
        }
        self.cache.evict_disk(pos);
        let mut scratch = vec![0; self.block + BLOCK];
        let start = scratch.as_ptr().align_offset(BLOCK);
        let aligned = &mut scratch[start..start + self.block];
        aligned.copy_from_slice(bytes);
        write_blocks(
            self.cache.ssd.as_ref().unwrap(),
            pos * (self.block / BLOCK) as u64,
            aligned,
        )?;
        self.pending.insert(
            slot,
            Pending {
                key,
                since,
                data: Dirty::Disk(checksum(bytes)),
            },
        );
        Ok(())
    }

    pub fn write(&mut self, volume: usize, block: u64, data: &[u8]) -> io::Result<()> {
        let key = self.key(volume, block, data.len())?;
        if self.journal.as_ref().is_some_and(|j| block >= j.blocks) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.stats[volume].delaying && self.stats[volume].mode == Mode::Active {
            let [ram, disk] = self.slots(key);
            if let Some(slot @ Slot::Ram(pos)) = ram {
                if let Some(old) = self.pending.get(&slot)
                    && old.key != key
                {
                    if let Some(Slot::Disk(dst)) = self.slots(old.key)[1] {
                        let Dirty::Ram(bytes) = &old.data else {
                            unreachable!()
                        };
                        self.stage_disk(dst, old.key, old.since, &bytes.clone())?;
                        self.pending.remove(&slot);
                    } else if self.journal.is_some() {
                        self.flush(None)?;
                    } else {
                        self.drain(None, Some(&[slot]), true)?;
                    }
                }
                if self
                    .journal
                    .as_ref()
                    .is_some_and(|j| j.records >= self.cache.ram_slots)
                {
                    self.flush(None)?;
                }
                if let Some(journal) = &mut self.journal {
                    journal.append(block, data)?;
                }
                self.cache.invalidate(key);
                if self.ram_write.is_none() {
                    self.cache.evict_ram(pos);
                }
                let since = if let Some(previous) = self.pending_slot(key) {
                    self.pending.remove(&previous).unwrap().since
                } else {
                    self.stats[volume].dirty += 1;
                    Instant::now()
                };
                self.pending.insert(
                    slot,
                    Pending {
                        key,
                        since,
                        data: Dirty::Ram(data.into()),
                    },
                );
            } else if let Some(Slot::Disk(pos)) = disk {
                self.cache.invalidate(key);
                self.stage_disk(pos, key, Instant::now(), data)?;
                self.stats[volume].dirty += 1;
            } else {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            self.stats[volume].cached_writes += 1;
        } else {
            self.cache.write_chunk(key, data)?;
            self.stats[volume].committed += 1;
        }
        self.stats[volume].writes += 1;
        Ok(())
    }

    pub fn flush_due(&mut self, now: Instant) -> io::Result<()> {
        self.tick(now, false)
    }

    pub fn tick(&mut self, now: Instant, idle: bool) -> io::Result<()> {
        let Some(delay) = self.delay else {
            return Ok(());
        };
        let Some(first) = self.pending.values().map(|p| p.since).min() else {
            return Ok(());
        };
        let age = now.saturating_duration_since(first);
        if age >= delay || (self.settings.mode == WriteMode::Idle && idle) {
            return self.flush(None);
        }
        let n = self.pending.len() as u64;
        let (mut r, mut d) = (0, 0);
        for (i, _) in self.stats.iter().enumerate().filter(|(_, s)| s.delaying) {
            let (ram, disk) = self.write_slots(i);
            r = r.max(ram);
            d = d.max(disk);
        }
        let cap = r + d;
        let busy = !idle && !self.settings.ignore_busy;
        let count = match self.settings.mode {
            WriteMode::Smart if !busy && n * 100 >= cap * 90 => cap.div_ceil(10),
            WriteMode::Buffer if !busy && n * 100 >= cap * 40 => n - cap / 5,
            WriteMode::Balanced => {
                let elapsed =
                    now.saturating_duration_since(self.last_drain.unwrap_or(first).max(first));
                (n as f64 * elapsed.as_secs_f64() / (delay - age + elapsed).as_secs_f64()) as u64
            }
            _ => 0,
        };
        if count > 0 {
            let mut slots: Vec<_> = self.pending.keys().copied().collect();
            slots.sort_by_key(|s| self.pending[s].since);
            slots.truncate(count as usize);
            self.drain(None, Some(&slots), false)?;
            self.last_drain = Some(now);
        }
        Ok(())
    }

    pub fn flush(&mut self, volume: Option<usize>) -> io::Result<()> {
        self.drain(volume, None, false)
    }

    fn drain(
        &mut self,
        volume: Option<usize>,
        subset: Option<&[Slot]>,
        urgent: bool,
    ) -> io::Result<()> {
        let n = self.stats.len() as u64;
        if volume.is_some_and(|v| v >= self.stats.len())
            || (subset.is_some() && self.journal.is_some())
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut scratch = vec![0u8; self.block + BLOCK];
        let start = scratch.as_ptr().align_offset(BLOCK);
        let aligned = &mut scratch[start..start + self.block];
        let slots = subset.map_or_else(
            || self.pending.keys().copied().collect::<Vec<_>>(),
            |s| s.to_vec(),
        );
        for v in 0..self.stats.len() {
            if volume.is_some_and(|id| id != v) {
                continue;
            }
            let selected: Vec<_> = slots
                .iter()
                .copied()
                .filter(|s| self.pending.get(s).is_some_and(|p| p.key % n == v as u64))
                .collect();
            if selected.is_empty() && subset.is_some() {
                continue;
            }
            for &slot in &selected {
                self.copy_dirty(slot, aligned)?;
                self.cache.write_chunk(self.pending[&slot].key, aligned)?;
            }
            // Keep the entire volume's dirty set if any write or the barrier fails.
            self.cache.backing(v as u64).0.sync_all()?;
            if let Some(journal) = &mut self.journal {
                journal.clear()?;
            }
            for slot in selected {
                let page = self.pending.remove(&slot).unwrap();
                if self.settings.keep_after_flush && self.volumes[v].read {
                    match (slot, page.data) {
                        (Slot::Ram(_), Dirty::Ram(bytes)) if self.cache.ram_slots > 0 => {
                            self.cache.keep_ram(page.key, &bytes);
                        }
                        (Slot::Disk(pos), Dirty::Disk(sum)) if self.disk_write.is_none() => {
                            self.cache.keep_disk(pos, page.key, sum);
                        }
                        _ => {}
                    }
                }
                let stats = &mut self.stats[v];
                stats.committed += 1;
                stats.dirty -= 1;
                if urgent {
                    stats.urgent += 1;
                } else {
                    stats.regular += 1;
                }
            }
        }
        Ok(())
    }

    pub fn control(&mut self, volume: Option<usize>, action: Action) -> io::Result<()> {
        if action == Action::ResumeDelay && self.delay.is_none() {
            return Err(io::Error::other("deferred writes are not configured"));
        }
        self.flush(volume)?;
        for (i, state) in self.stats.iter_mut().enumerate() {
            if volume.is_some_and(|v| v != i) {
                continue;
            }
            match action {
                Action::Pause => state.mode = Mode::Paused,
                Action::Freeze => state.mode = Mode::Frozen,
                Action::Resume => state.mode = Mode::Active,
                Action::Clear => self.cache.clear_volume(i as u64),
                Action::Flush => {}
                Action::StopDelay => state.delaying = false,
                Action::ResumeDelay => state.delaying = self.volumes[i].delay,
            }
        }
        Ok(())
    }

    pub fn prefetch(&mut self, volume: usize, blocks: &[u64], prefer_l2: bool) -> io::Result<()> {
        self.flush(Some(volume))?;
        if self.stats[volume].mode != Mode::Active || !self.volumes[volume].read {
            return Ok(());
        }
        self.stats[volume].prefetch_requested += blocks.len() as u64;
        let mut scratch = vec![0; self.block + BLOCK];
        let start = scratch.as_ptr().align_offset(BLOCK);
        let buf = &mut scratch[start..start + self.block];
        for &block in blocks {
            let key = self.key(volume, block, self.block)?;
            if !prefer_l2 {
                self.cache.invalidate(key);
            }
            self.lookup(volume, key, buf)?;
            self.stats[volume].prefetched += 1;
        }
        Ok(())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.pending.is_empty() {
            let _ = self.flush(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::Tier::*;
    use crate::{Aligned, scratch};

    fn fixture(name: &str, delay: bool) -> io::Result<Group> {
        let file = |id| scratch(&std::env::temp_dir(), &format!("{name}-{id}"));
        let sources = vec![file(0)?, file(1)?];
        for s in &sources {
            s.set_len(8 * BLOCK as u64)?;
        }
        Group::new(
            sources,
            Some(file(2)?),
            BLOCK,
            8192,
            32768,
            delay.then_some(Duration::from_secs(5)),
        )
    }

    fn disk(g: &Group, v: usize) -> io::Result<u8> {
        let mut buf = Aligned([0; BLOCK]);
        read_at(g.cache.backing(v as u64).0, 0, &mut buf.0)?;
        Ok(buf.0[0])
    }

    #[test]
    fn mixed_volume_writes_match_reference_after_eviction_and_flush() -> io::Result<()> {
        for split in [None, Some(50)] {
            let mut g = fixture("mixed-tiers", true)?.with_policy(
                vec![
                    Volume::default(),
                    Volume {
                        l1: false,
                        ..Volume::default()
                    },
                ],
                Settings {
                    ram_read: split,
                    ssd_read: split,
                    spill: true,
                    keep_after_flush: true,
                    ..Settings::default()
                },
            )?;
            let mut expected = [[0u8; 8]; 2];
            let mut buf = Aligned([0; BLOCK]);
            let mut seed = 47u32;
            for i in 0..512 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let v = (seed >> 31) as usize;
                let block = ((seed >> 22) & 7) as usize;
                if seed & 3 != 0 {
                    let value = (seed >> 8) as u8;
                    g.write(v, block as u64, &Aligned([value; BLOCK]).0)?;
                    expected[v][block] = value;
                }
                if i % 31 == 0 {
                    g.flush(Some(1 - v))?;
                }
                if i % 7 == 0 {
                    for (volume, blocks) in expected.iter().enumerate() {
                        for (key, value) in blocks.iter().enumerate() {
                            g.read(volume, key as u64, &mut buf.0)?;
                            assert!(buf.0.iter().all(|b| b == value));
                        }
                    }
                    assert_eq!(g.pending.len(), g.stats().iter().map(|s| s.dirty).sum());
                }
            }
            g.flush(None)?;
            for (volume, blocks) in expected.iter().enumerate() {
                for (key, value) in blocks.iter().enumerate() {
                    read_at(g.cache.backing(volume as u64).0, key as u64, &mut buf.0)?;
                    assert!(buf.0.iter().all(|b| b == value));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn volume_policy_and_dirty_spill_respect_shared_capacity() -> io::Result<()> {
        let mut g = fixture("spill", true)?.with_policy(
            vec![
                Volume {
                    l1: false,
                    delay: false,
                    ..Volume::default()
                },
                Volume::default(),
            ],
            Settings {
                spill: true,
                ..Settings::default()
            },
        )?;
        let mut buf = Aligned([0; BLOCK]);
        g.write(0, 0, &Aligned([8; BLOCK]).0)?;
        assert_eq!(disk(&g, 0)?, 8);
        assert_eq!(g.read(0, 0, &mut buf.0)?, Source);
        assert_eq!(g.read(0, 0, &mut buf.0)?, Ssd);
        g.write(1, 0, &[3; BLOCK])?;
        g.write(1, 1, &[4; BLOCK])?;
        // L1 slot collision. The older page must survive a complete FIFO cycle.
        for n in 0..8 {
            g.read(0, n, &mut buf.0)?;
        }
        assert_eq!(g.read(1, 0, &mut buf.0)?, Ssd);
        assert_eq!(buf.0[0], 3);
        assert_eq!(disk(&g, 1)?, 0);
        g.flush(None)?;
        assert_eq!(disk(&g, 1)?, 3);
        assert_eq!(g.stats()[1].regular, 2);
        g.control(None, Action::ResumeDelay)?;
        assert!(!g.stats()[0].delaying);
        Ok(())
    }

    #[test]
    fn l2_only_overwrites_and_retention_after_flush() -> io::Result<()> {
        for keep in [false, true] {
            let mut g = fixture("l2-rewrite", true)?.with_policy(
                vec![
                    Volume {
                        l1: false,
                        ..Volume::default()
                    };
                    2
                ],
                Settings {
                    keep_after_flush: keep,
                    ..Settings::default()
                },
            )?;
            let mut b = Aligned([0; BLOCK]);
            g.write(0, 0, &[8; BLOCK])?;
            g.write(0, 0, &[9; BLOCK])?;
            assert_eq!(disk(&g, 0)?, 8);
            assert_eq!(g.stats()[0].dirty, 1);
            assert_eq!(g.stats()[0].urgent, 1);
            assert_eq!(g.read(0, 0, &mut b.0)?, Ssd);
            assert_eq!(b.0[0], 9);
            g.flush(None)?;
            assert_eq!(g.stats()[0].dirty, 0);
            assert_eq!(disk(&g, 0)?, 9);
            assert_eq!(g.read(0, 0, &mut b.0)?, if keep { Ssd } else { Source });
            assert_eq!(b.0[0], 9);
        }
        Ok(())
    }

    #[test]
    fn partitioned_l2_writes_fail_closed_on_corruption() -> io::Result<()> {
        let mut g = fixture("l2-dirty", true)?.with_policy(
            vec![Volume::default(); 2],
            Settings {
                ram_read: Some(100),
                ssd_read: Some(50),
                ..Settings::default()
            },
        )?;
        g.write(0, 0, &[3; BLOCK])?;
        let mut b = Aligned([0; BLOCK]);
        assert_eq!(g.read(0, 0, &mut b.0)?, Ssd);
        assert_eq!(b.0[0], 3);
        assert_eq!(g.snapshot()[0].disk_used, 1);
        g.cache.ssd.as_ref().unwrap().set_len(0)?;
        assert!(g.read(0, 0, &mut b.0).is_err());
        assert!(g.flush(None).is_err());
        assert_eq!(disk(&g, 0)?, 0);
        assert_eq!(g.stats()[0].dirty, 1);
        Ok(())
    }

    #[test]
    fn schedules_obey_idle_pressure_and_deadline() -> io::Result<()> {
        for (mode, idle, ignore_busy, expected) in [
            (WriteMode::Original, true, false, 2),
            (WriteMode::Idle, false, false, 2),
            (WriteMode::Idle, true, false, 0),
            (WriteMode::Smart, false, false, 2),
            (WriteMode::Smart, false, true, 1),
            (WriteMode::Buffer, true, false, 0),
            (WriteMode::Balanced, false, false, 1),
        ] {
            let mut g = fixture("schedule", true)?.with_policy(
                vec![Volume::default(); 2],
                Settings {
                    mode,
                    ignore_busy,
                    ..Settings::default()
                },
            )?;
            g.write(0, 0, &[2; BLOCK])?;
            g.write(1, 0, &[3; BLOCK])?;
            let now = Instant::now();
            g.tick(now + Duration::from_secs(3), idle)?;
            assert_eq!(g.pending.len(), expected, "{mode:?}");
            g.tick(now + Duration::from_secs(6), false)?;
            assert!(g.pending.is_empty());
        }
        Ok(())
    }

    #[test]
    fn targets_with_same_block_address_never_alias() -> io::Result<()> {
        let mut g = fixture("targets", false)?;
        let mut buf = Aligned([0; BLOCK]);
        for v in 0..2 {
            g.write(v, 0, &Aligned([v as u8 + 1; BLOCK]).0)?;
            assert_eq!(g.read(v, 0, &mut buf.0)?, Source);
        }
        g.read(0, 1, &mut buf.0)?;
        assert_eq!(g.read(0, 0, &mut buf.0)?, Ssd);
        assert_eq!(buf.0[0], 1);
        assert_eq!(g.read(1, 0, &mut buf.0)?, Ram);
        assert_eq!(buf.0[0], 2);
        g.control(Some(0), Action::Clear)?;
        assert_eq!(g.read(0, 0, &mut buf.0)?, Source);
        assert_eq!(g.read(1, 0, &mut buf.0)?, Ram);
        Ok(())
    }

    #[test]
    fn deferred_overwrite_and_timer() -> io::Result<()> {
        let mut g = fixture("timer", true)?;
        let mut buf = Aligned([0; BLOCK]);
        for val in [7, 8] {
            g.write(0, 0, &[val; BLOCK])?;
        }
        g.write(1, 0, &[3; BLOCK])?;
        assert_eq!(disk(&g, 0)?, 0);
        assert_eq!(g.read(0, 0, &mut buf.0)?, Ram);
        assert_eq!(buf.0[0], 8);
        g.control(Some(1), Action::Flush)?;
        assert_eq!(disk(&g, 1)?, 3);
        assert_eq!(disk(&g, 0)?, 0);
        g.flush_due(Instant::now() + Duration::from_secs(6))?;
        assert_eq!(disk(&g, 0)?, 8);
        assert_eq!(g.stats()[0].committed, 1);
        assert!(g.pending.is_empty());
        Ok(())
    }

    #[test]
    fn freeze_is_read_only_pause_is_bypass_and_resume_reenables_delay() -> io::Result<()> {
        let mut g = fixture("state", true)?;
        let mut b = Aligned([0; BLOCK]);
        g.prefetch(0, &[0], true)?;
        g.control(Some(0), Action::Freeze)?;
        assert_eq!(g.read(0, 0, &mut b.0)?, Ram);
        for _ in 0..2 {
            assert_eq!(g.read(0, 2, &mut b.0)?, Source);
        }
        g.control(None, Action::Pause)?;
        assert_eq!(g.read(0, 0, &mut b.0)?, Source);
        g.control(None, Action::Resume)?;
        g.write(0, 0, &[9; BLOCK])?;
        g.control(None, Action::StopDelay)?;
        assert_eq!(disk(&g, 0)?, 9);
        g.control(None, Action::ResumeDelay)?;
        g.write(0, 0, &[10; BLOCK])?;
        assert_eq!(disk(&g, 0)?, 9);
        g.control(None, Action::Clear)?;
        assert_eq!(disk(&g, 0)?, 10);
        Ok(())
    }

    #[test]
    fn cross_volume_dirty_slot_is_reserved_until_flushed() -> io::Result<()> {
        let mut g = fixture("collide", true)?;
        g.cache.ram_slots = 1;
        g.write(0, 0, &[23; BLOCK])?;
        g.prefetch(1, &[0], false)?;
        let mut data = Aligned([0; BLOCK]);
        assert_eq!(g.read(0, 0, &mut data.0)?, Ram);
        assert_eq!(data.0[0], 23);
        assert_eq!(g.read(1, 0, &mut data.0)?, Ssd);
        assert_eq!(disk(&g, 0)?, 0);
        g.flush(Some(0))?;
        assert_eq!(g.read(1, 0, &mut data.0)?, Ssd);
        g.write(0, 0, &[24; BLOCK])?;
        g.write(1, 0, &[48; BLOCK])?;
        assert_eq!(disk(&g, 0)?, 24);
        assert_eq!(g.stats()[0].dirty, 0);
        g.flush(None)?;
        assert_eq!(disk(&g, 1)?, 48);
        assert_eq!(g.read(0, 0, &mut data.0)?, Source);
        assert_eq!(data.0[0], 24);
        Ok(())
    }

    #[test]
    fn rejected_invalid_writes_never_become_dirty() -> io::Result<()> {
        let mut g = fixture("invalid", true)?;
        assert!(g.write(0, 1 << 58, &[1; BLOCK]).is_err());
        assert!(g.write(2, 0, &[1; BLOCK]).is_err());
        assert!(g.write(0, 0, &[1; 16]).is_err());
        assert_eq!(g.stats()[0].dirty, 0);
        Ok(())
    }

    #[test]
    fn failed_flush_preserves_dirty_data_and_mode() -> io::Result<()> {
        let mut g = fixture("failure", true)?;
        let mut b = Aligned([0; BLOCK]);
        let good = std::mem::replace(&mut g.cache.source, File::open(std::env::current_exe()?)?);
        g.write(0, 0, &[29; BLOCK])?;
        assert!(g.control(None, Action::Pause).is_err());
        assert_eq!(g.stats()[0].mode, Mode::Active);
        assert_eq!(g.stats()[0].dirty, 1);
        assert_eq!(g.read(0, 0, &mut b.0)?, Ram);
        assert_eq!(b.0[0], 29);
        g.cache.source = good;
        g.flush(None)?;
        assert_eq!(disk(&g, 0)?, 29);
        Ok(())
    }
}
