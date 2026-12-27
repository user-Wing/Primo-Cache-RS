use primocche_rs::{
    BLOCK,
    group::{Action, Group, Settings, Stats, Volume, WriteMode},
    scratch,
};
use serde::{Deserialize, Serialize};
mod power;
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Strategy {
    #[default]
    ReadWrite,
    Read,
    Write,
}

impl Strategy {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadWrite => "读写",
            Self::Read => "仅读",
            Self::Write => "仅写",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Override {
    pub strategy: Option<Strategy>,
    pub l1: Option<bool>,
    pub l2: Option<bool>,
    pub delay: Option<bool>,
    pub prefetch: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "WriteMode")]
enum ModeName {
    Original,
    Smart,
    Idle,
    Buffer,
    Balanced,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub id: u64,
    pub sources: Vec<String>,
    pub directory: String,
    pub ram: u64,
    pub ssd: u64,
    pub block: u32,
    pub seconds: u64,
    pub prefetch: bool,
    pub login: bool,
    pub lock: bool,
    pub from_l2: bool,
    #[serde(default)]
    pub strategy: Strategy,
    #[serde(default)]
    pub overrides: BTreeMap<String, Override>,
    #[serde(default)]
    pub volume_ids: BTreeMap<String, String>,
    #[serde(default)]
    pub ram_read: Option<u8>,
    #[serde(default)]
    pub ssd_read: Option<u8>,
    #[serde(default, with = "ModeName")]
    pub mode: WriteMode,
    #[serde(default)]
    pub ignore_busy: bool,
    #[serde(default)]
    pub keep_after_flush: bool,
    #[serde(default)]
    pub spill: bool,
    #[serde(default)]
    pub flush_on_suspend: bool,
    #[serde(default)]
    pub override_seconds: u64,
}

impl Spec {
    fn settings_for(&self, i: Option<usize>) -> Override {
        i.and_then(|v| self.sources.get(v))
            .and_then(|d| self.overrides.get(d))
            .copied()
            .unwrap_or_default()
    }

    fn strategy_for(&self, i: Option<usize>) -> Strategy {
        self.settings_for(i).strategy.unwrap_or(self.strategy)
    }

    pub fn policy_label(&self, i: Option<usize>) -> &'static str {
        self.strategy_for(i).label()
    }

    pub fn mode_label(&self) -> &'static str {
        match self.mode {
            WriteMode::Original => "原始",
            WriteMode::Smart => "智能",
            WriteMode::Idle => "空闲",
            WriteMode::Buffer => "缓冲",
            WriteMode::Balanced => "均衡",
        }
    }

    pub fn options_label(&self) -> String {
        let mut opts = Vec::new();
        if self.ignore_busy && matches!(self.mode, WriteMode::Smart | WriteMode::Buffer) {
            opts.push("忽略忙碌");
        }
        if !self.keep_after_flush {
            opts.push("写后释放");
        }
        if self.spill {
            opts.push("L1→L2");
        }
        if self.flush_on_suspend {
            opts.push("待机刷入");
        }
        if opts.is_empty() {
            return "无".into();
        }
        opts.join(" ")
    }

    pub fn enabled(&self, i: Option<usize>) -> [bool; 4] {
        let p = self.settings_for(i);
        let strategy = self.strategy_for(i);
        let l1 = self.ram > 0 && p.l1.unwrap_or(true);
        let l2 = self.ssd > 0 && p.l2.unwrap_or(true);
        let delay = p.delay.unwrap_or(self.seconds > 0) && strategy != Strategy::Read;
        let prefetch = p.prefetch.unwrap_or(self.prefetch) && strategy != Strategy::Write;
        [l1, l2, delay, prefetch]
    }

    pub fn read_tiers(&self, i: usize) -> (bool, bool) {
        if self.strategy_for(Some(i)) == Strategy::Write {
            return (false, false);
        }
        let [l1, l2, ..] = self.enabled(Some(i));
        let can_read = |size: u64, p: Option<u8>| {
            size * 1024 / u64::from(self.block.max(1)) * u64::from(p.unwrap_or(100)) >= 100
        };
        (
            l1 && can_read(self.ram, self.ram_read),
            l2 && can_read(self.ssd, self.ssd_read),
        )
    }

    pub fn any_prefetch(&self) -> bool {
        (0..self.sources.len()).any(|i| self.enabled(Some(i))[3])
    }

    pub fn delay_seconds(&self) -> u64 {
        if self.seconds > 0 {
            self.seconds
        } else {
            self.override_seconds.max(1)
        }
    }

    fn writable(&self, i: usize) -> (u64, u64) {
        let [l1, l2, ..] = self.enabled(Some(i));
        let slots = |mib: u64, p: Option<u8>| {
            let n = mib * 1024 / u64::from(self.block.max(1));
            n - n * u64::from(p.unwrap_or(0).min(100)) / 100
        };
        let ram = if l1 {
            slots(self.ram, self.ram_read)
        } else {
            0
        };
        let disk = if l2 && (self.spill || ram == 0) {
            slots(self.ssd, self.ssd_read)
        } else {
            0
        };
        (ram, disk)
    }

    pub fn write_slots(&self) -> u64 {
        let (mut ram, mut disk) = (0, 0);
        for i in 0..self.sources.len() {
            if self.enabled(Some(i))[2] {
                let (r, d) = self.writable(i);
                ram = ram.max(r);
                disk = disk.max(d);
            }
        }
        ram + disk
    }

    pub fn validate(&self) -> Result<(), String> {
        let drives = super::drives();
        if self.sources.is_empty()
            || self
                .sources
                .iter()
                .enumerate()
                .any(|(i, v)| !drives.contains(v) || self.sources[..i].contains(v))
        {
            return Err("请选择已连接的本地卷，移除离线或重复的卷".into());
        }
        if self.ram == 0 && self.ssd == 0
            || !matches!(self.block, 4 | 64 | 1024)
            || self.ram > (i64::MAX as u64 >> 20)
            || self.ssd > (i64::MAX as u64 >> 20)
        {
            return Err("缓存大小或粒度无效".into());
        }
        if self.ram_read > Some(100)
            || self.ssd_read > Some(100)
            || self
                .overrides
                .keys()
                .chain(self.volume_ids.keys())
                .any(|d| !self.sources.contains(d))
        {
            return Err("请检查读写空间比例和卷专属设置".into());
        }
        for (i, d) in self.sources.iter().enumerate() {
            if let Some(id) = self.volume_ids.get(d)
                && super::storage::volume_id(d).as_ref() != Some(id)
            {
                return Err(format!("{d} 卷标识已变化，请核对后重新选择目标卷"));
            }
            let p = self.settings_for(Some(i));
            let [l1, l2, delay, prefetch] = self.enabled(Some(i));
            if !l1 && !l2 || p.l1 == Some(true) && !l1 || p.l2 == Some(true) && !l2 {
                return Err(format!("{d} 请检查启用的缓存层及容量"));
            }
            if delay
                && (self.writable(i) == (0, 0) || self.seconds == 0 && self.override_seconds == 0)
            {
                return Err(format!("{d} 缓写需要可写空间和大于 0 的延时时间"));
            }
            if self.strategy_for(Some(i)) == Strategy::Write && !delay {
                return Err(format!("{d} 仅写策略需要启用延时写入"));
            }
            if (prefetch || !delay) && self.read_tiers(i) == (false, false) {
                return Err(format!("{d} 缺少可读缓存空间"));
            }
            if p.delay == Some(true) && !delay || p.prefetch == Some(true) && !prefetch {
                return Err(format!("{d} 强制启用的选项与缓存策略冲突"));
            }
        }
        if self.ssd > 0 {
            let root = self.directory.get(..3).unwrap_or_default();
            if !drives.iter().any(|d| d.eq_ignore_ascii_case(root))
                || !Path::new(&self.directory).is_dir()
            {
                return Err("请选择已存在的本地缓存目录".into());
            }
            if self.sources.iter().any(|d| d.eq_ignore_ascii_case(root)) {
                return Err("二级缓存目录与目标卷重叠，请换一个卷".into());
            }
        }
        Ok(())
    }

    fn open(&self) -> io::Result<Group> {
        self.validate().map_err(io::Error::other)?;
        let mut sources = vec![];
        for (i, dir) in self.sources.iter().enumerate() {
            let temp = std::env::temp_dir();
            let source = if temp.starts_with(dir) {
                temp.as_path()
            } else {
                Path::new(dir)
            };
            let file = scratch(source, &format!("group-{}-{i}", self.id))?;
            file.set_len(8 << 20)?;
            sources.push(file);
        }
        let disk = if self.ssd != 0 {
            Some(scratch(
                Path::new(&self.directory),
                &format!("ssd-{}", self.id),
            )?)
        } else {
            None
        };
        let bytes = |size: u64| size.checked_mul(1 << 20).ok_or(io::ErrorKind::InvalidInput);
        let policy: Vec<_> = (0..sources.len())
            .map(|i| {
                let [l1, l2, delay, _] = self.enabled(Some(i));
                Volume {
                    l1,
                    l2,
                    delay,
                    read: self.strategy_for(Some(i)) != Strategy::Write,
                }
            })
            .collect();
        let delay = policy
            .iter()
            .any(|v| v.delay)
            .then(|| Duration::from_secs(self.delay_seconds()));
        Group::new(
            sources,
            disk,
            self.block as usize * 1024,
            bytes(self.ram)?,
            bytes(self.ssd)?,
            delay,
        )?
        .with_policy(
            policy,
            Settings {
                mode: self.mode,
                ram_read: self.ram_read,
                ssd_read: self.ssd_read,
                spill: self.spill,
                keep_after_flush: self.keep_after_flush,
                ignore_busy: self.ignore_busy,
            },
        )
    }

    pub fn hints(&self) -> std::path::PathBuf {
        super::data_dir().join(format!("prefetch-{}.json", self.id))
    }

    fn warm(&self, group: &mut Group) -> io::Result<()> {
        let bytes = match fs::read(self.hints()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        let (block, volumes, keys): (u32, Vec<String>, Vec<u64>) = serde_json::from_slice(&bytes)?;
        if block == self.block && volumes == self.sources {
            for i in 0..self.sources.len() {
                if self.enabled(Some(i))[3] {
                    group.prefetch(i, &keys, self.from_l2)?;
                }
            }
        }
        Ok(())
    }

    // A bounded, explicit workload on disposable files, never on existing content.
    fn exercise(&self, group: &mut Group) -> io::Result<()> {
        let block = self.block as usize * 1024;
        let mut storage = vec![0; block + BLOCK];
        let offset = storage.as_ptr().align_offset(BLOCK);
        let buf = &mut storage[offset..offset + block];
        let count = (8 << 20) / block;
        let shift = group.stats()[0].writes / 4;
        let keys: Vec<u64> = (0..count.min(64) as u64)
            .map(|k| (k + shift) % count as u64)
            .collect();
        for i in 0..self.sources.len() {
            for &key in &keys {
                group.read(i, key, buf)?;
            }
            for &key in keys.iter().take(4) {
                let marker = (group.stats()[i].writes as u8)
                    .wrapping_add(i as u8)
                    .wrapping_add(1);
                buf.fill(marker);
                group.write(i, key, buf)?;
                buf.fill(0);
                group.read(i, key, buf)?;
                if buf.iter().any(|b| *b != marker) {
                    return Err(io::Error::other("readback mismatch"));
                }
            }
            for &key in &keys {
                group.read(i, key, buf)?;
            }
        }
        if !self.lock || !self.hints().exists() {
            fs::write(
                self.hints(),
                serde_json::to_vec(&(self.block, &self.sources, keys))?,
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub stats: Vec<Stats>,
    pub error: String,
    pub message: String,
    pub version: u64,
}

impl Snapshot {
    fn update(&mut self, group: &Group, result: io::Result<()>, msg: &str) {
        self.stats = group.snapshot();
        self.version += 1;
        self.error = result.err().map(|e| e.to_string()).unwrap_or_default();
        self.message = msg.into();
    }
}

pub enum Command {
    Run,
    Warm,
    Control(Option<usize>, Action),
    Suspend(mpsc::Sender<()>),
    Close(mpsc::Sender<io::Result<()>>),
}

pub struct Runner {
    tx: Arc<mpsc::Sender<Command>>,
    state: Arc<Mutex<Snapshot>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Runner {
    pub fn start(spec: Spec) -> Self {
        let (tx, rx) = mpsc::channel();
        let tx = Arc::new(tx);
        let subscribe = spec.flush_on_suspend.then(|| Arc::downgrade(&tx));
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let view = state.clone();
        let handle = thread::spawn(move || {
            let mut group = match subscribe
                .map(power::subscribe)
                .transpose()
                .and_then(|_| spec.open())
            {
                Ok(g) => g,
                Err(e) => {
                    let mut s = view.lock().unwrap();
                    s.error = e.to_string();
                    s.version += 1;
                    return;
                }
            };
            let initial = if spec.any_prefetch() {
                spec.warm(&mut group)
            } else {
                Ok(())
            };
            view.lock()
                .unwrap()
                .update(&group, initial, "已打开测试文件");
            let mut times = None;
            let _ = power::idle(&mut times);
            loop {
                let (mut result, msg) = match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(Command::Run) => (spec.exercise(&mut group), "读写校验完成"),
                    Ok(Command::Warm) if !spec.hints().is_file() => {
                        (Ok(()), "没有预取记录，请先试运行")
                    }
                    Ok(Command::Warm) => (spec.warm(&mut group), "预取处理完成"),
                    Ok(Command::Control(v, action)) => (group.control(v, action), "操作完成"),
                    Ok(Command::Suspend(reply)) => {
                        let result = group.flush(None);
                        view.lock()
                            .unwrap()
                            .update(&group, result, "收到待机通知，已尝试刷回");
                        let _ = reply.send(());
                        continue;
                    }
                    Ok(Command::Close(reply)) => {
                        let result = group.flush(None);
                        let done = result.is_ok();
                        if done {
                            view.lock().unwrap().update(&group, Ok(()), "已刷回");
                        }
                        let _ = reply.send(result);
                        if done {
                            break;
                        }
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if group.stats().iter().all(|s| s.dirty == 0) {
                            continue;
                        }
                        let before: usize = group.stats().iter().map(|s| s.dirty).sum();
                        let result = group.tick(Instant::now(), power::idle(&mut times));
                        if result.is_ok()
                            && group.stats().iter().map(|s| s.dirty).sum::<usize>() == before
                        {
                            continue;
                        }
                        view.lock().unwrap().update(&group, result, "定时刷回完成");
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                if result.is_ok() {
                    result = group.tick(Instant::now(), power::idle(&mut times));
                }
                view.lock().unwrap().update(&group, result, msg);
            }
        });
        Self {
            tx,
            state,
            thread: Some(handle),
        }
    }
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|h| h.is_finished())
    }
    pub fn send(&self, cmd: Command) -> Result<(), String> {
        self.tx.send(cmd).map_err(|_| self.snapshot().error)
    }
    pub fn snapshot(&self) -> Snapshot {
        self.state.lock().unwrap().clone()
    }
    pub fn stop(&mut self) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Command::Close(tx)).is_ok() {
            rx.recv()
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
        }
        if let Some(t) = self.thread.take() {
            t.join().map_err(|_| "缓存线程异常退出".to_owned())?;
        }
        Ok(())
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Spec {
        let dir = std::env::temp_dir();
        let root = dir.ancestors().last().unwrap().display().to_string();
        Spec {
            id: (std::process::id() as u64) << 32,
            sources: vec![root],
            ram: 1,
            block: 4,
            seconds: 1,
            directory: dir.display().to_string(),
            ..Spec::default()
        }
    }

    #[test]
    fn validate_settings() {
        let mut s = example();
        assert!(s.validate().is_ok());
        s.ssd = 1;
        assert!(s.validate().is_err());
        s.ssd = 0;
        s.sources.push(s.sources[0].clone());
        assert!(s.validate().is_err());
        s.sources.pop();
        s.ram = 0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn legacy_json_inherits_defaults_and_volume_overrides_roundtrip() {
        let legacy = r#"{"id":9,"sources":["C:\\","D:\\"],"directory":"E:\\","ram":1,"ssd":2,"block":4,"seconds":10,"prefetch":false,"login":false,"lock":false,"from_l2":false}"#;
        let mut s: Spec = serde_json::from_str(legacy).unwrap();
        assert_eq!(s.mode, WriteMode::Original);
        assert_eq!(s.enabled(Some(0)), [true, true, true, false]);
        s.overrides.insert(
            s.sources[0].clone(),
            Override {
                l2: Some(false),
                strategy: Some(Strategy::Read),
                prefetch: Some(true),
                ..Default::default()
            },
        );
        s.ram_read = Some(50);
        s.ssd_read = Some(25);
        s.spill = true;
        s.mode = WriteMode::Smart;
        assert!(s.any_prefetch());
        assert_eq!(s.enabled(Some(0)), [true, false, false, true]);
        assert_eq!(s.read_tiers(0), (true, false));
        assert_eq!(s.enabled(Some(1)), [true, true, true, false]);
        assert_eq!(s.write_slots(), 128 + 384);
        s.sources.reverse();
        assert_eq!(s.policy_label(Some(1)), "仅读");
        let loaded: Spec = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(s, loaded);
    }

    #[test]
    fn conflicting_overrides_and_reassigned_letters_are_rejected() {
        let mut s = example();
        let root = s.sources[0].clone();
        s.volume_ids.insert(root.clone(), "old-volume".into());
        assert!(s.validate().is_err());
        s.volume_ids
            .insert(root.clone(), crate::storage::volume_id(&root).unwrap());
        assert!(s.validate().is_ok());
        s.ram_read = Some(100);
        assert!(s.validate().is_err());
        s.seconds = 0;
        assert!(s.validate().is_ok());
        s.overrides.entry(root.clone()).or_default().l1 = Some(false);
        assert!(s.validate().is_err());
        s.overrides.remove(&root);
        s.ram_read = Some(101);
        assert!(s.validate().is_err());
    }

    #[test]
    fn volume_only_write_override_can_enable_delay_in_a_read_task() -> io::Result<()> {
        let mut s = example();
        s.id += 1;
        s.strategy = Strategy::Read;
        s.seconds = 0;
        s.override_seconds = 10;
        s.overrides.insert(
            s.sources[0].clone(),
            Override {
                strategy: Some(Strategy::Write),
                delay: Some(true),
                ..Default::default()
            },
        );
        let mut group = s.open()?;
        let mut buf = primocche_rs::Aligned([0u8; BLOCK]);
        group.write(0, 0, &[5; BLOCK])?;
        assert_eq!(group.stats()[0].dirty, 1);
        group.read(0, 0, &mut buf.0)?;
        assert_eq!(buf.0[0], 5);
        group.flush(None)?;
        for _ in 0..2 {
            assert_eq!(
                group.read(0, 0, &mut buf.0)?,
                primocche_rs::cache::Tier::Source
            );
        }
        Ok(())
    }

    fn wait_for(r: &Runner, condition: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let start = Instant::now();
        loop {
            let s = r.snapshot();
            assert!(s.error.is_empty(), "{}", s.error);
            if !s.stats.is_empty() && condition(&s) {
                return s;
            }
            assert!(start.elapsed() < Duration::from_secs(6), "{}", s.message);
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn simulated_suspend_drains_acknowledged_file_writes() -> Result<(), String> {
        let mut s = example();
        s.id += 2;
        s.seconds = 60;
        let path = s.hints();
        let mut r = Runner::start(s);
        r.send(Command::Run)?;
        wait_for(&r, |s| s.stats[0].dirty == 4);
        let (tx, rx) = mpsc::channel();
        r.send(Command::Suspend(tx))?;
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let view = r.snapshot();
        assert_eq!(view.stats[0].dirty, 0);
        assert_eq!(view.stats[0].committed, 4);
        assert!(view.error.is_empty());
        r.stop()?;
        fs::remove_file(path).unwrap();
        Ok(())
    }

    #[test]
    fn timer_stop_and_restart_with_locked_prefetch() -> Result<(), String> {
        let mut spec = example();
        let path = spec.hints();
        assert!(!path.exists());
        let mut r = Runner::start(spec.clone());
        r.send(Command::Run)?;
        wait_for(&r, |s| s.stats[0].dirty == 4);
        let hints = fs::read(&path).unwrap();
        let s = wait_for(&r, |s| s.stats[0].committed == 4);
        assert_eq!(s.stats[0].dirty, 0);
        r.stop()?;
        spec.prefetch = true;
        spec.lock = true;
        spec.seconds = 60;
        let mut r = Runner::start(spec);
        wait_for(&r, |s| s.stats[0].prefetched == 64);
        r.send(Command::Run)?;
        r.send(Command::Run)?;
        wait_for(&r, |s| s.stats[0].writes == 8);
        assert_eq!(fs::read(&path).unwrap(), hints);
        r.stop()?;
        assert_eq!(r.snapshot().stats[0].committed, 5);
        assert_eq!(r.snapshot().stats[0].dirty, 0);
        fs::remove_file(path).unwrap();
        Ok(())
    }
}
