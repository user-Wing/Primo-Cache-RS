use super::*;
use std::collections::VecDeque;
use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

pub(super) struct History {
    since: String,
    baseline: Vec<Stats>,
    samples: VecDeque<(Instant, Vec<Stats>)>,
}

impl History {
    pub fn new(stats: &[Stats]) -> Self {
        let mut t = SYSTEMTIME::default();
        unsafe { GetLocalTime(&mut t) };
        Self {
            since: format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
            ),
            baseline: stats.to_vec(),
            samples: VecDeque::from([(Instant::now(), stats.to_vec())]),
        }
    }

    pub fn sample(&mut self, now: Instant, stats: &[Stats]) -> bool {
        if stats.is_empty()
            || now.duration_since(self.samples.back().unwrap().0) < Duration::from_secs(1)
        {
            return false;
        }
        if self.samples.len() == 61 {
            self.samples.pop_front();
        }
        self.samples.push_back((now, stats.to_vec()));
        true
    }

    pub fn series(&self, metric: Metric, spec: &Spec, volume: Option<usize>) -> Vec<(u64, f64)> {
        use Metric::*;
        let end = self.samples.back().unwrap().0;
        self.samples
            .iter()
            .zip(self.samples.iter().skip(1))
            .filter_map(|((before, prev), (now, stats))| {
                let count = |f: fn(&Stats) -> u64| sum(stats, volume, f);
                let total = |f| count(f).saturating_sub(sum(&self.baseline, volume, f));
                let rate = |f| {
                    count(f).saturating_sub(sum(prev, volume, f)) as f64
                        / now.duration_since(*before).as_secs_f64()
                };
                let mib = spec.block as f64 / 1024.;
                let value = match metric {
                    Hit | L1 | L2 => {
                        let hits = match metric {
                            L1 => total(|s| s.ram_hits),
                            L2 => total(|s| s.disk_hits),
                            _ => total(|s| s.ram_hits + s.disk_hits),
                        };
                        percent(hits, total(|s| s.reads))?
                    }
                    Dirty => percent(count(|s| s.dirty as u64), spec.write_slots())?,
                    Iops => rate(|s| s.reads + s.writes),
                    Reads => rate(|s| s.reads) * mib,
                    Writes => rate(|s| s.writes) * mib,
                    Flush => rate(|s| s.regular + s.urgent) * mib,
                    Fill => rate(|s| s.disk_fills) * mib,
                    Bypass | Completed | Source => return None,
                };
                Some((end.duration_since(*now).as_secs(), value))
            })
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Metric {
    Hit,
    L1,
    L2,
    Dirty,
    Iops,
    Reads,
    Writes,
    Flush,
    Fill,
    Bypass,
    Completed,
    Source,
}

impl Metric {
    pub fn unit(self) -> &'static str {
        match self {
            Self::Hit | Self::L1 | Self::L2 | Self::Dirty => "%",
            Self::Iops | Self::Source => " IOPS",
            _ => " MiB/s",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Hit => "累计读命中率",
            Self::L1 => "累计 L1 命中率",
            Self::L2 => "累计 L2 命中率",
            Self::Dirty => "占任务写缓存",
            Self::Iops => "每秒读写请求",
            Self::Reads => "读取速度",
            Self::Writes => "请求写入速度",
            Self::Flush => "回刷速度",
            Self::Fill => "读取回填 L2",
            Self::Bypass => "旁路读取",
            Self::Completed => "下层完成写入",
            Self::Source => "每秒回源请求",
        }
    }
}

fn sum(stats: &[Stats], volume: Option<usize>, get: fn(&Stats) -> u64) -> u64 {
    match volume {
        None => stats.iter().map(get).sum(),
        Some(i) => stats.get(i).map_or(0, get),
    }
}

fn percent(n: u64, total: u64) -> Option<f64> {
    if total == 0 {
        None
    } else {
        Some(n as f64 * 100. / total as f64)
    }
}

fn size(kib: u64) -> String {
    if kib < 1024 {
        format!("{kib} KiB")
    } else if kib < 1024 * 1024 {
        format!("{:.2} MiB", kib as f64 / 1024.)
    } else {
        format!("{:.2} GiB", kib as f64 / (1024. * 1024.))
    }
}

pub(super) fn statistics(
    spec: &Spec,
    volume: Option<usize>,
    snapshot: Option<(&[Stats], &History)>,
) -> Vec<(&'static str, String)> {
    let active = snapshot.filter(|(stats, _)| !stats.is_empty());
    let stats = active.map_or(&[][..], |(stats, _)| stats);
    let baseline = active.map_or(&[][..], |(_, h)| h.baseline.as_slice());
    let total = |f| sum(stats, volume, f).saturating_sub(sum(baseline, volume, f));
    let block = u64::from(spec.block);
    let amount = |n| size(n * block);
    let fraction = |n, total| percent(n, total).map_or("—".into(), |v| format!("{v:.2}%"));
    let ratio = |n, total| format!("{}  ({})", amount(n), fraction(n, total));
    let reads = total(|s| s.reads);
    let dirty = sum(stats, volume, |s| s.dirty as u64);
    let free = |capacity: u64, f| {
        if capacity == 0 {
            "关闭".into()
        } else {
            // A physical slot belongs to the whole task, even in the single-volume view.
            size(
                capacity
                    .saturating_mul(1024)
                    .saturating_sub(sum(stats, None, f) * block),
            )
        }
    };
    let mut rows = vec![
        ("读取总计", amount(reads)),
        (
            "读取缓存",
            ratio(total(|s| s.ram_hits + s.disk_hits), reads),
        ),
        ("读取 L1", ratio(total(|s| s.ram_hits), reads)),
        ("读取 L2", ratio(total(|s| s.disk_hits), reads)),
        ("读回填 L2", amount(total(|s| s.disk_fills))),
        ("请求写入总计", amount(total(|s| s.writes))),
        ("写入 L1/L2", amount(total(|s| s.cached_writes))),
        (
            "写入源文件",
            ratio(total(|s| s.committed), total(|s| s.writes)),
        ),
        (
            "紧急 / 常规",
            format!(
                "{} / {}",
                amount(total(|s| s.urgent)),
                amount(total(|s| s.regular))
            ),
        ),
        (
            "缓写数据块",
            format!("{dirty} 块  ({})", fraction(dirty, spec.write_slots())),
        ),
        (
            "预取完成 / 请求",
            format!(
                "{} / {}",
                amount(total(|s| s.prefetched)),
                amount(total(|s| s.prefetch_requested))
            ),
        ),
        ("整组闲置 L1", free(spec.ram, |s| s.ram_used)),
        ("整组闲置 L2", free(spec.ssd, |s| s.disk_used)),
        (
            "统计开始时间",
            active.map_or_else(String::new, |(_, h)| h.since.clone()),
        ),
    ];
    if active.is_none() {
        for (_, value) in &mut rows {
            *value = "—".into();
        }
    }
    rows.insert(10, ("TRIM 裁剪", "文件实验不支持".into()));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_volume_reset_preserves_live_gauges_and_shared_free_space() {
        let spec = Spec {
            block: 64,
            ram: 2,
            ssd: 4,
            ..Spec::default()
        };
        let mut stats = [
            Stats {
                reads: 80,
                ram_hits: 50,
                dirty: 2,
                ram_used: 3,
                ..Stats::default()
            },
            Stats {
                reads: 7,
                disk_hits: 1,
                ram_used: 1,
                ..Stats::default()
            },
        ];
        let history = History::new(&stats);
        stats[0].reads += 2;
        stats[0].ram_hits += 1;
        stats[1].reads += 6;
        stats[1].disk_hits += 1;
        let field = |volume, name| {
            statistics(&spec, volume, Some((&stats, &history)))
                .into_iter()
                .find(|(k, _)| *k == name)
                .unwrap()
                .1
        };
        assert_eq!(field(None, "读取缓存"), "128 KiB  (25.00%)");
        assert_eq!(field(Some(0), "读取缓存"), "64 KiB  (50.00%)");
        assert_eq!(field(Some(1), "读取 L2"), "64 KiB  (16.67%)");
        assert_eq!(field(Some(1), "整组闲置 L1"), "1.75 MiB");
        assert!(field(Some(0), "缓写数据块").starts_with("2 块"));
        assert_eq!(field(Some(1), "写入源文件"), "0 KiB  (—)");
        assert_eq!(statistics(&spec, None, None)[0].1, "—");
    }

    #[test]
    fn bounded_history_uses_actual_elapsed_seconds_and_ignores_idle_ratios() {
        let spec = Spec {
            block: 64,
            ..Spec::default()
        };
        let mut history = History::new(&[]);
        let now = history.samples[0].0;
        let mut stats = [Stats::default()];
        assert!(!history.sample(now + Duration::from_millis(500), &stats));
        history.sample(now + Duration::from_secs(1), &stats);
        assert!(history.series(Metric::Hit, &spec, None).is_empty());
        stats[0].reads = 32;
        stats[0].ram_hits = 24;
        stats[0].writes = 4;
        stats[0].regular = 16;
        history.sample(now + Duration::from_secs(3), &stats);
        assert_eq!(history.series(Metric::Reads, &spec, None)[1].1, 1.);
        assert_eq!(history.series(Metric::Iops, &spec, None)[1].1, 18.);
        assert_eq!(history.series(Metric::Flush, &spec, None)[1].1, 0.5);
        for n in 4..80 {
            history.sample(now + Duration::from_secs(n), &stats);
        }
        let hits = history.series(Metric::Hit, &spec, None);
        assert_eq!(hits.len(), 60);
        assert_eq!(hits[59], (0, 75.));
        assert_eq!(history.series(Metric::Writes, &spec, None)[59].1, 0.);
    }
}
