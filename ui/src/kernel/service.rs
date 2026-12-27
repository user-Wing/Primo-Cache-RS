use super::*;
use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead, BufReader, Read},
    os::windows::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

#[derive(Default, Deserialize)]
struct Reply {
    rows: Vec<Binding>,
    error: Option<String>,
    #[serde(default)]
    local: bool,
}

#[derive(Deserialize)]
struct Binding {
    id: u64,
    volume: String,
    counters: Option<[u64; 16]>,
}

pub(crate) type Counters = [u64; 16];

#[derive(Default)]
pub(crate) struct Series {
    baseline: Counters,
    pub reset: bool,
    samples: VecDeque<(Instant, Counters)>,
}

impl Series {
    pub fn latest(&self) -> Counters {
        let mut counters = self.samples.back().unwrap().1;
        for i in [1, 2, 3, 5, 7, 8, 9, 10, 11, 12, 13, 15] {
            counters[i] -= self.baseline[i];
        }
        counters
    }

    fn record(&mut self, now: Instant, values: Counters) {
        if let Some((last, _)) = self.samples.back()
            && now.duration_since(*last) < Duration::from_secs(1)
        {
            self.samples.pop_back();
        }
        if self.samples.len() == 61 {
            self.samples.pop_front();
        }
        self.samples.push_back((now, values));
    }

    pub fn trend(&self, metric: crate::dashboard::Metric) -> Vec<(u64, f64)> {
        use crate::dashboard::Metric::*;
        let end = self.samples.back().unwrap().0;
        self.samples
            .iter()
            .enumerate()
            .filter_map(|(i, (at, c))| {
                let total = |n: usize| c[n] - self.baseline[n];
                let rate = |n: usize| {
                    let (prev, values) = &self.samples[i - 1];
                    (c[n] - values[n]) as f64 / at.duration_since(*prev).as_secs_f64()
                };
                let value = match metric {
                    Hit | L1 | L2 => {
                        if total(7) == 0 {
                            return None;
                        }
                        let hit = match metric {
                            L1 => total(8),
                            L2 => total(9),
                            _ => total(8).saturating_add(total(9)),
                        };
                        hit as f64 * 100. / total(7) as f64
                    }
                    _ if i == 0 => return None,
                    Reads => rate(7) / 1048576.,
                    Writes => rate(11) / 1048576.,
                    Completed => rate(12) / 1048576.,
                    Fill => rate(13) / 1048576.,
                    Bypass => rate(10) / 1048576.,
                    Source => rate(2),
                    Iops | Dirty | Flush => return None,
                };
                Some((end.duration_since(*at).as_secs(), value))
            })
            .collect()
    }
}

#[derive(Default)]
pub(crate) struct ServiceView {
    reply: Reply,
    pub connected: bool,
    pending: Option<Instant>,
    pub managing: bool,
    poll: Option<Instant>,
    pub message: String,
    // Empty GUID stores the aggregate only when all members reported counters.
    series: BTreeMap<(u64, String), Series>,
}

impl ServiceView {
    pub fn active(&self, id: u64) -> bool {
        self.reply.rows.iter().any(|row| row.id == id)
    }

    pub fn busy(&self) -> bool {
        self.managing || self.pending.is_some()
    }

    pub fn local(&self) -> bool {
        self.reply.local
    }

    pub fn idle(&self) -> bool {
        self.reply.rows.is_empty() && !self.busy()
    }

    pub fn reset(&mut self, id: u64) {
        for ((task, _), s) in &mut self.series {
            if *task == id {
                let last = *s.samples.back().unwrap();
                s.baseline = last.1;
                s.reset = true;
                s.samples = VecDeque::from([last]);
            }
        }
    }

    fn disconnect(&mut self, message: String) {
        *self = Self {
            message,
            ..Self::default()
        };
    }

    fn accept(&mut self, mut reply: Reply, now: Instant) {
        self.connected = true;
        self.poll = Some(now + Duration::from_secs(1));
        let mut groups: BTreeMap<u64, Vec<&Binding>> = BTreeMap::new();
        for r in &mut reply.rows {
            r.volume.make_ascii_lowercase();
            groups.entry(r.id).or_default().push(r);
        }
        let mut prior = std::mem::take(&mut self.series);
        for (id, rows) in groups {
            // Changes of membership, capacity or counter epoch invalidate the whole baseline.
            let restart = rows.len() != self.reply.rows.iter().filter(|r| r.id == id).count()
                || rows.iter().any(|r| {
                    let Some(c) = r.counters else {
                        return !self.reply.rows.iter().any(|prev| {
                            prev.id == id && prev.volume == r.volume && prev.counters.is_none()
                        });
                    };
                    let Some(s) = prior.get(&(id, r.volume.clone())) else {
                        return true;
                    };
                    let old = s.samples.back().unwrap().1;
                    c[0] != old[0]
                        || c[4] != old[4]
                        || c[14] != old[14]
                        || [1, 2, 3, 5, 7, 8, 9, 10, 11, 12, 13, 15]
                            .iter()
                            .any(|&i| c[i] < old[i])
                });
            let mut record = |key, values| {
                let mut history = if restart {
                    Series::default()
                } else {
                    prior.remove(&key).unwrap_or_default()
                };
                history.record(now, values);
                self.series.insert(key, history);
            };
            let mut sum = [0u64; 16];
            let mut complete = true;
            for row in rows {
                if let Some(c) = row.counters {
                    for (total, v) in sum.iter_mut().zip(c) {
                        *total = total.saturating_add(v);
                    }
                    record((id, row.volume.clone()), c);
                } else {
                    complete = false;
                }
            }
            if complete {
                record((id, String::new()), sum);
            }
        }
        self.reply = reply;
    }

    fn has_volume(&self, spec: &Spec, i: usize) -> Option<String> {
        let volume = guid(spec.volume_ids.get(spec.sources.get(i)?)?).ok()?;
        self.reply
            .rows
            .iter()
            .any(|r| r.id == spec.id && r.volume == volume)
            .then_some(volume)
    }

    pub fn matches(&self, spec: &Spec) -> bool {
        self.reply.rows.iter().filter(|r| r.id == spec.id).count() == spec.sources.len()
            && (0..spec.sources.len()).all(|i| self.has_volume(spec, i).is_some())
    }

    pub fn stream(&self, spec: &Spec, volume: Option<usize>) -> Option<&Series> {
        let key = match volume {
            Some(i) => self.has_volume(spec, i)?,
            None if self.matches(spec) => String::new(),
            None => return None,
        };
        self.series.get(&(spec.id, key))
    }

    pub fn state(&self, spec: &Spec, volume: Option<usize>) -> &'static str {
        if !self.connected {
            return if self.busy() {
                "连接中"
            } else {
                "未连接"
            };
        }
        if !self.active(spec.id) {
            return "未启动";
        }
        if volume.map_or_else(
            || !self.matches(spec),
            |i| self.has_volume(spec, i).is_none(),
        ) {
            return "绑定不符";
        }
        let Some(s) = self.stream(spec, volume) else {
            return "设备不可用";
        };
        let c = s.latest();
        if c[6] != 0 {
            "L2 故障"
        } else if c[0] == 0 && c[4] == 0 {
            "缓存已停用"
        } else {
            "运行中"
        }
    }
}

fn guid(name: &str) -> Result<String, String> {
    name.strip_prefix(r"\\?\Volume{")
        .and_then(|s| s.strip_suffix(r"}\"))
        .filter(|s| {
            s.len() == 36
                && s.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
        })
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "请重新核对并保存卷标识".into())
}

// The disk filter owns one index per target. Split the configured read budget,
// preserving the remainder, among volumes that have that tier enabled.
pub(crate) fn allocation(spec: &Spec) -> Result<Vec<(u64, u64)>, String> {
    if spec.sources.is_empty() || spec.sources.len() > 16 {
        return Err("每个服务任务支持 1 到 16 个卷".into());
    }
    if spec.ram > i64::MAX as u64 >> 20
        || spec.ssd > i64::MAX as u64 >> 20
        || spec.ram_read > Some(100)
        || spec.ssd_read > Some(100)
    {
        return Err("缓存容量或读空间比例无效".into());
    }
    let tiers: Vec<_> = (0..spec.sources.len())
        .map(|i| spec.read_tiers(i))
        .collect();
    let budget = |size: u64, ratio: Option<u8>| size * u64::from(ratio.unwrap_or(100)) / 100;
    let mut ram = budget(spec.ram, spec.ram_read);
    let mut ssd = budget(spec.ssd, spec.ssd_read);
    let mut nr = tiers.iter().filter(|(l1, _)| *l1).count() as u64;
    let mut ns = tiers.iter().filter(|(_, l2)| *l2).count() as u64;
    let share = |enabled: bool, available: &mut u64, n: &mut u64| -> Result<u64, String> {
        if !enabled {
            return Ok(0);
        }
        let size = *available / *n;
        if size == 0 {
            return Err("每个启用的缓存层至少需要 1 MiB 读空间".into());
        }
        *available -= size;
        *n -= 1;
        Ok(size)
    };
    spec.sources
        .iter()
        .zip(tiers)
        .map(|(source, (l1, l2))| {
            if !l1 && !l2 {
                return Err(format!("{source} 没有启用读缓存，服务不支持仅写卷"));
            }
            Ok((share(l1, &mut ram, &mut nr)?, share(l2, &mut ssd, &mut ns)?))
        })
        .collect()
}

fn start(spec: &Spec, depot: Option<&str>) -> Result<String, String> {
    let plan = allocation(spec)?;
    let cache = if plan.iter().any(|&(_, s)| s != 0) {
        guid(depot.ok_or("无法识别缓存卷")?)?
    } else {
        "-".into()
    };
    let mut request = format!("start {} {cache}", spec.id);
    let mut seen = std::collections::BTreeSet::new();
    for (source, (r, s)) in spec.sources.iter().zip(plan) {
        let id = guid(
            spec.volume_ids
                .get(source)
                .ok_or("请编辑并保存任务以绑定卷标识")?,
        )?;
        if id == cache || !seen.insert(id.clone()) {
            return Err("目标卷重复或与缓存卷相同".into());
        }
        request.push_str(&format!(" {id},{r},{s}"));
    }
    Ok(request)
}

fn exchange(name: &str, request: String) -> io::Result<Reply> {
    let mut pipe = fs::OpenOptions::new()
        .access_mode(0x100003) // SYNCHRONIZE | FILE_READ_DATA | FILE_WRITE_DATA
        .security_qos_flags(0x10000) // SECURITY_IDENTIFICATION
        .open(format!(r"\\.\pipe\{name}"))?;
    pipe.write_all(request.as_bytes())?;
    let mut line = Vec::new();
    BufReader::new(pipe)
        .take(16384)
        .read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::other("服务响应不完整"));
    }
    Ok(serde_json::from_slice(&line)?)
}

impl Dashboard {
    pub(crate) fn poll_service(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self
            .service
            .pending
            .is_some_and(|at| now.duration_since(at) > Duration::from_secs(5))
        {
            self.service
                .disconnect("服务响应超时，任务状态未知，请重新连接核对".into());
            cx.notify();
        } else if self.service.poll.is_some_and(|at| now >= at) {
            self.send_service("status".into(), cx);
        }
    }

    pub(crate) fn refresh_service(&mut self, cx: &mut Context<Self>) {
        self.service.message.clear();
        self.send_service("status".into(), cx);
    }

    pub(crate) fn manage_service(
        &mut self,
        action: &'static str,
        request: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.service.busy() || (action == "remove" && !self.service.idle()) {
            return;
        }
        let targets;
        let (title, details) = match action {
            "prepare" => {
                let Some(task) = self.groups.iter().find(|g| g.id == self.selected.0) else {
                    return;
                };
                targets = format!(
                    "任务 #{}　{}\n首次绑定会重新启动所选卷设备，可能短暂中断访问。请先关闭正在使用这些卷的程序。",
                    task.id,
                    task.sources.join("、")
                );
                ("启动后台任务", targets.as_str())
            }
            "remove" => ("卸载服务", "移除本程序的后台服务和测试驱动，保留任务配置。"),
            _ => (
                "安装服务",
                "安装并启动本机读缓存服务，登记按需加载的测试驱动。仅限已开启测试签名的 Windows，本次不会绑定卷。",
            ),
        };
        let answer = window.prompt(
            gpui_kit::PromptLevel::Warning,
            title,
            Some(details),
            &[
                gpui_kit::PromptButton::ok(title),
                gpui_kit::PromptButton::cancel("取消"),
            ],
            cx,
        );
        self.service.managing = true;
        self.service.message.clear();
        self.message = format!("正在{title}…");
        cx.notify();
        cx.spawn(async move |owner, cx| {
            let result = if matches!(answer.await, Ok(0)) {
                Some(
                    cx.background_spawn(
                        async move { setup::run(action, &request).map(|_| request) },
                    )
                    .await,
                )
            } else {
                None
            };
            let _ = owner.update(cx, |v, cx| {
                v.service.managing = false;
                v.message.clear();
                match result {
                    None => {}
                    Some(Err(e)) => v.service.message = e,
                    Some(Ok(_)) if action == "remove" => {
                        v.service = ServiceView::default();
                        v.message = "服务已卸载，已保留任务配置".into();
                    }
                    Some(Ok(cmd)) if action == "prepare" => v.send_service(cmd, cx),
                    Some(Ok(_)) => {
                        v.message = "服务已安装并启动".into();
                        v.refresh_service(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_service(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.service.busy() || !self.service.connected {
            return;
        }
        let Some(spec) = self.groups.iter().find(|g| g.id == id) else {
            return;
        };
        let request = if self.service.active(id) {
            if !self.service.matches(spec) {
                Err("任务卷标识不一致，请进入内核实验核对后台绑定后再停止".into())
            } else {
                Ok(format!("stop {id}"))
            }
        } else {
            spec.validate().and_then(|_| {
                let dir = spec.directory.get(..3).and_then(storage::volume_id);
                start(spec, dir.as_deref())
            })
        };
        self.message.clear();
        match request {
            Ok(cmd) if self.service.local() && cmd.starts_with("start ") => {
                self.manage_service("prepare", cmd, window, cx);
            }
            Ok(cmd) => self.send_service(cmd, cx),
            Err(e) => {
                self.service.message = e;
                cx.notify();
            }
        }
    }

    fn send_service(&mut self, request: String, cx: &mut Context<Self>) {
        if self.service.busy() {
            return;
        }
        let token = Instant::now();
        self.service.pending = Some(token);
        self.service.poll = None;
        let automatic = request == "status";
        let result = cx.background_spawn(async move { exchange("PrimoccheReadCache", request) });
        cx.spawn(async move |owner, cx| {
            let reply = result.await;
            let _ = owner.update(cx, |v, cx| {
                let s = &mut v.service;
                if s.pending != Some(token) {
                    return;
                }
                s.pending = None;
                match reply {
                    Ok(reply) => {
                        if !automatic
                            || reply.error.is_some()
                            || !s.connected
                            || s.reply.rows.iter().any(|r| r.counters.is_none())
                        {
                            s.message = reply.error.clone().unwrap_or_default();
                        }
                        s.accept(reply, Instant::now());
                    }
                    Err(e) => s.disconnect(format!("服务未连接，状态未知　{e}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

pub(super) fn panel(view: &Dashboard, cx: &mut Context<Dashboard>) -> Div {
    let s = &view.service;
    let id = view.selected.0;
    let selected = view.groups.iter().find(|g| g.id == id);
    let mut bar = row()
        .child(div().flex_1().text_size(px(17.)).child("后台读缓存服务"))
        .child(
            button(
                if s.busy() {
                    "查询中"
                } else {
                    "连接 / 刷新"
                },
                false,
            )
            .on_click(cx.listener(|v, _, _, cx| {
                v.refresh_service(cx);
            })),
        );
    if selected.is_some() && s.connected && !s.active(id) {
        bar = bar.child(
            button(&format!("启动任务 #{id} 读缓存"), true).on_click(cx.listener(
                move |v, _, window, cx| {
                    v.toggle_service(id, window, cx);
                },
            )),
        );
    }
    let mut card = div().flex().flex_col().flex_shrink_0().bg(rgb(0xffffff)).rounded(px(6.))
        .p(px(16.)).gap(px(10.)).child(bar)
        .child(div().text_color(rgb(MUTED)).child("仅限已授权的测试卷。按卷平分各层读空间，粒度 4 KiB，写入直通。L2 文件位于授权卷根目录。"))
        .child(div().text_color(rgb(MUTED)).child("关闭界面后任务继续运行。修改配置后需停止并重新启动后台任务。"));
    if !s.message.is_empty() {
        card = card.child(div().text_color(rgb(0xb42c30)).child(s.message.clone()));
    }
    if s.connected && s.reply.rows.is_empty() {
        card = card.child("已连接，暂无活动任务");
    }
    let mut last = None;
    for r in &s.reply.rows {
        let task = r.id;
        if last != Some(task) {
            last = Some(task);
            card =
                card.child(
                    row()
                        .child(div().flex_1().child(format!("任务 #{task}")))
                        .child(button(&format!("停止后台任务 #{task}"), false).on_click(
                            cx.listener(move |v, _, _, cx| {
                                v.send_service(format!("stop {task}"), cx);
                            }),
                        )),
                );
        }
        let Some(c) = r.counters else {
            card = card.child(format!("{}　设备状态不可用", r.volume));
            continue;
        };
        let bytes = c[7..14].try_into().unwrap();
        let fault = if c[6] != 0 { "　L2 故障" } else { "" };
        card = card
            .child(format!(
                "{}　L1 {} MiB　L2 {} MiB　命中率 {}{fault}",
                r.volume,
                c[4] >> 20,
                c[0] >> 20,
                byte_rate(Some(bytes))
            ))
            .child(div().text_color(rgb(MUTED)).child(byte_summary(bytes)));
        if c[14] != 0 {
            card = card.child(format!(
                "持久化 L2　已核对并复用 {:.2} MiB，首读仍访问源盘",
                c[15] as f64 / 1048576.
            ));
        }
    }
    card
}

#[test]
#[ignore = "requires driver/service-build.ps1 output, uses mock bindings only"]
fn offline_service_bridge() {
    use std::process::{Command, Stdio};
    let mut child = Command::new(data_dir().join("driver/ServiceTest.exe"))
        .arg("--bridge")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stream = BufReader::new(child.stdout.take().unwrap());
    let name = stream
        .lines()
        .map(Result::unwrap)
        .find(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap();
    let result = exchange(&name, "status".to_owned());
    assert!(child.wait().unwrap().success());
    let reply = result.unwrap();
    assert!(reply.error.is_none());
    assert_eq!(reply.rows.len(), 2);
    assert!(reply.rows.iter().all(|r| r.counters.is_some()));
}

#[test]
fn read_plan_respects_overrides_and_shared_budget() {
    use crate::runtime::Override;
    let a = "aaaa0000-0000-0000-0000-000000000001";
    let b = "bbbb0000-0000-0000-0000-000000000002";
    let wrap = |s| format!(r"\\?\Volume{{{s}}}\");
    let mut spec = Spec {
        id: 7,
        block: 4,
        sources: vec!["X".into(), "Y".into()],
        ram: 34,
        ram_read: Some(50),
        ssd: 64,
        volume_ids: [("X".into(), wrap(a)), ("Y".into(), wrap(b))].into(),
        overrides: [(
            "Y".into(),
            Override {
                l2: Some(false),
                ..Default::default()
            },
        )]
        .into(),
        ..Spec::default()
    };
    assert!(start(&spec, None).is_err());
    assert!(start(&spec, Some(&wrap(a))).is_err());
    let d = "cccc0000-0000-0000-0000-000000000003";
    assert_eq!(
        start(&spec, Some(&wrap(d))).unwrap(),
        format!("start 7 {d} {a},8,64 {b},9,0")
    );
    spec.volume_ids.clear();
    assert!(start(&spec, Some(&wrap(d))).is_err());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::Metric;

    const A: &str = "aaaa0000-0000-0000-0000-000000000001";
    const B: &str = "bbbb0000-0000-0000-0000-000000000002";

    fn spec() -> Spec {
        Spec {
            id: 42,
            sources: vec!["X".into(), "Y".into()],
            ram: 32,
            block: 64,
            seconds: 10,
            volume_ids: [
                ("X".to_owned(), format!(r"\\?\Volume{{{A}}}\")),
                ("Y".to_owned(), format!(r"\\?\Volume{{{B}}}\")),
            ]
            .into(),
            ..Default::default()
        }
    }

    fn reply(n: u64) -> Reply {
        let mut a = [0; 16];
        a[4] = 16 << 20;
        a[5] = n;
        a[7] = n * 4096;
        a[8] = n * 4096;
        a[11] = n << 20;
        a[12] = n << 20;
        let mut b = [0; 16];
        b[4] = 16 << 20;
        b[7] = n << 20;
        b[10] = n << 20;
        b[3] = n;
        Reply {
            local: true,
            rows: vec![
                Binding {
                    id: 42,
                    volume: B.to_uppercase(),
                    counters: Some(b),
                },
                Binding {
                    id: 42,
                    volume: A.into(),
                    counters: Some(a),
                },
            ],
            error: None,
        }
    }

    #[test]
    fn service_series_use_guid_and_raw_bytes_then_rebase_on_reset() {
        let spec = spec();
        let mut view = ServiceView::default();
        let now = Instant::now();
        view.accept(reply(1), now);
        let group = view.stream(&spec, None).unwrap();
        assert!(group.trend(Metric::Reads).is_empty());
        assert!((group.trend(Metric::Hit)[0].1 - 0.3891).abs() < 0.001);
        assert_eq!(
            view.stream(&spec, Some(0)).unwrap().trend(Metric::Hit),
            [(0, 100.)]
        );
        assert_eq!(view.stream(&spec, Some(1)).unwrap().latest()[10], 1 << 20);
        view.reset(42);
        view.accept(reply(5), now + Duration::from_secs(2));
        let group = view.stream(&spec, None).unwrap();
        assert_eq!(group.latest()[4], 32 << 20);
        assert_eq!(group.latest()[5], 4);
        assert_eq!(group.trend(Metric::Writes), [(0, 2.)]);
        assert_eq!(group.trend(Metric::Bypass), [(0, 2.)]);
        view.accept(reply(1), now + Duration::from_secs(4));
        let group = view.stream(&spec, None).unwrap();
        assert_eq!(group.latest()[5], 1);
        assert!(group.trend(Metric::Reads).is_empty());
    }

    #[test]
    fn no_stale_aggregate_on_missing_mismatched_or_offline_source() {
        let mut spec = spec();
        let mut view = ServiceView::default();
        let now = Instant::now();
        view.accept(reply(1), now);
        let mut partial = reply(2);
        partial.rows[0].counters = None;
        partial.rows[1].counters.as_mut().unwrap()[6] = 1;
        view.accept(partial, now + Duration::from_secs(2));
        assert_eq!(view.state(&spec, None), "设备不可用");
        assert_eq!(view.state(&spec, Some(0)), "L2 故障");
        assert!(view.stream(&spec, None).is_none());
        view.accept(reply(3), now + Duration::from_secs(3));
        spec.volume_ids.remove("Y");
        assert_eq!(view.state(&spec, None), "绑定不符");
        assert!(view.stream(&spec, None).is_none());
        assert!(view.stream(&spec, Some(1)).is_none());
        view.disconnect("offline".into());
        assert!(!view.active(42));
        assert_eq!(view.state(&spec, Some(0)), "未连接");
        assert!(view.stream(&spec, Some(0)).is_none());
    }

    #[gpui_kit::test]
    fn dashboard_separates_background_from_file_controls(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, point, test::TestWindowExt};
        cx.update(gpui_kit::init);
        let (_handle, cx) = cx.add_window_view(|w, cx| {
            let owner = cx.new(|cx| Dashboard::new(w, cx, Ok(vec![spec()])));
            owner.update(cx, |view, _| {
                view.service.accept(reply(1), Instant::now());
                view.service.poll = None;
            });
            Root::new(owner, w, cx)
        });
        cx.simulate_resize(size(px(940.), px(630.)));
        cx.run_until_parked();
        for label in [
            "旁路",
            "复制统计",
            "文件实验",
            "复制统计",
            "后台读缓存",
            "重置整组统计",
            "复制统计",
        ] {
            let pos = cx.update(|w, cx| {
                w.render_frame(cx);
                assert!(w.find("刷新卷").bounds().right() <= px(940.));
                if label == "旁路" {
                    assert!(w.find("停止后台任务").bounds().right() <= px(940.));
                    assert!(
                        w.find("计数起点").bounds().bottom() < w.find("内核实验").bounds().top()
                    );
                }
                w.find(label).bounds().origin + point(px(6.), px(8.))
            });
            cx.simulate_click(pos, Default::default());
            cx.run_until_parked();
            if label == "文件实验" {
                let s = cx.read_from_clipboard().unwrap().text().unwrap();
                assert!(s.contains("写入策略\t直接下传") && s.contains("0.39%"));
            } else if label == "后台读缓存" {
                let s = cx.read_from_clipboard().unwrap().text().unwrap();
                assert!(s.contains("隔离文件实验") && !s.contains("0.39%"));
            }
        }
        let s = cx.read_from_clipboard().unwrap().text().unwrap();
        assert!(s.contains("计数起点\t手动重置") && s.contains("请求读取\t0 B"));
    }
}
