//! The UI has no device handle. Only the VHDX owner can apply the five lab commands.
use super::*;
use serde::Deserialize;
pub(crate) mod service;
mod setup;
pub(crate) use service::ServiceView;
use std::{
    io::{self, Write},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Default, Clone, Debug, Deserialize, PartialEq)]
pub struct Telemetry {
    pub id: String,
    volume: String,
    pub phase: String,
    time: u64,
    pub stats: [u64; 7],
    #[serde(default)]
    bytes: Option<[u64; 7]>,
}

impl Telemetry {
    fn valid(&self) -> bool {
        self.id.strip_prefix("PrimoccheVhd_").is_some_and(|suffix| {
            suffix.len() == 12 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        })
    }

    fn recent(&self, now: u64) -> bool {
        self.valid() && now.checked_sub(self.time).is_some_and(|age| age <= 5)
    }

    fn live(&self) -> bool {
        self.phase == "live" && self.recent(now())
    }

    fn label(&self) -> &'static str {
        if self.phase == "closed" {
            return "已结束";
        }
        if !self.recent(now()) {
            return "未连接";
        }
        match self.phase.as_str() {
            "live" => "已连接",
            "bench" => "正在测速",
            "check" => "故障验证中",
            _ => "未连接",
        }
    }

    fn mode(&self) -> &'static str {
        match (self.stats[4] != 0, self.stats[0] != 0) {
            (true, true) => "both",
            (true, false) => "l1",
            (false, true) => "l2",
            _ => "pass",
        }
    }

    pub fn load() -> Self {
        fs::read(data_dir().join("kernel-lab.json"))
            .ok()
            .and_then(|data| serde_json::from_slice::<Self>(&data).ok())
            .filter(Self::valid)
            .unwrap_or_default()
    }

    fn request(&self, dir: &Path, mode: &str) -> io::Result<()> {
        if !self.live() || !matches!(mode, "pass" | "l1" | "l2" | "both" | "stop") {
            return Err(io::Error::other("会话未连接"));
        }
        let dest = dir.join(format!("{}.request", self.id));
        if dest.exists() {
            return Err(io::Error::other("上次请求尚未处理"));
        }
        let tmp = dir.join(format!("{}-{}.tmp", self.id, std::process::id()));
        let mut f = fs::File::create_new(&tmp)?;
        let result = f.write_all(mode.as_bytes());
        drop(f);
        let result = result.and_then(|_| fs::rename(&tmp, &dest));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    pub fn view(&self, view: &Dashboard, cx: &mut Context<Dashboard>) -> Div {
        let connected = self.live();
        let [ssd, disk, miss, bypass, ram, memory, fault] = self.stats;
        let hit = byte_rate(self.bytes);
        let metric = |label: &'static str, value: String| {
            div()
                .flex_1()
                .min_w_0()
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(0xffffff))
                .p(px(18.))
                .rounded(px(6.))
                .child(div().text_color(rgb(MUTED)).child(label))
                .child(
                    div()
                        .mt(px(8.))
                        .text_size(px(24.))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(value),
                )
        };
        let header = row()
            .h(px(60.))
            .bg(rgb(0xffffff))
            .px(px(20.))
            .child(
                button("返回任务", false).on_click(cx.listener(|v, _, _, cx| {
                    v.kernel = None;
                    v.message.clear();
                    cx.notify();
                })),
            )
            .child(icon("cpu", BLUE))
            .child(
                div()
                    .flex_1()
                    .text_size(px(17.))
                    .child("内核实验　/　NTFS 虚拟盘"),
            )
            .child(
                div()
                    .text_color(rgb(if connected { 0x087759 } else { MUTED }))
                    .child(self.label()),
            );
        let volume = if self.valid() {
            self.volume.clone()
        } else {
            "—".into()
        };
        let modes = row().children(
            [
                ("透传", "pass"),
                ("仅内存", "l1"),
                ("仅 SSD", "l2"),
                ("双级缓存", "both"),
                ("结束会话", "stop"),
            ]
            .map(|(label, mode)| {
                button(label, connected && self.mode() == mode)
                    .when(!connected, |b| b.opacity(0.5).cursor_default())
                    .when(connected, |b| {
                        b.on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(t) = &v.kernel {
                                v.message = t.request(&data_dir(), mode).map_or_else(
                                    |e| e.to_string(),
                                    |_| "已发送，等待驱动回报".into(),
                                );
                                cx.notify();
                            }
                        }))
                    })
            }),
        );
        let hint = if fault != 0 {
            "二级缓存 I/O 失败，已停止访问该文件。重新选择模式可重建。"
        } else if connected {
            "模式切换将清空缓存。可在虚拟卷上读取 source.bin，结束会话后虚拟盘会被回收。"
        } else {
            "在管理员 PowerShell 中运行 driver\\vhd-test.ps1 并传入 -LiveSeconds 才能控制。离线时保留最后一次统计。"
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Microsoft YaHei UI")
            .text_size(px(14.))
            .text_color(rgb(0x182638))
            .bg(rgb(0xf3f6fa))
            .child(header)
            .child(
                div()
                    .id("kernel-sections")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .p(px(22.))
                    .gap(px(16.))
                    .child(service::panel(view, cx))
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child("临时虚拟盘会话　·　独立于后台任务"),
                    )
                    .child(
                        row()
                            .child(metric("隔离卷", volume))
                            .child(metric("一级内存", format!("{} MiB", ram >> 20)))
                            .child(metric("二级文件", format!("{} MiB", ssd >> 20)))
                            .child(metric("读命中率 · 含旁路字节", hit)),
                    )
                    .child(
                        row()
                            .child(metric("内存命中", memory.to_string()))
                            .child(metric("文件命中", disk.to_string()))
                            .child(metric("回源", miss.to_string()))
                            .child(metric("旁路", bypass.to_string())),
                    )
                    .when_some(self.bytes, |d, bytes| {
                        d.child(div().text_color(rgb(MUTED)).child(byte_summary(bytes)))
                    })
                    .child(
                        div()
                            .p(px(20.))
                            .bg(rgb(0xffffff))
                            .rounded(px(6.))
                            .flex()
                            .flex_col()
                            .gap(px(14.))
                            .child("当前模式　·　每级 32 MiB，写入直接下传")
                            .child(modes)
                            .child(
                                div()
                                    .text_color(rgb(if fault == 0 { MUTED } else { 0xb42c30 }))
                                    .child(hint),
                            )
                            .child(div().text_color(rgb(BLUE)).child(view.message.clone())),
                    ),
            )
    }
}

fn byte_rate(bytes: Option<[u64; 7]>) -> String {
    match bytes {
        Some([total, l1, l2, ..]) if total != 0 => {
            format!("{:.2}%", 100.0 * (l1 as f64 + l2 as f64) / total as f64)
        }
        _ => "—".into(),
    }
}

fn byte_summary([total, l1, l2, bypass, write, done, fill]: [u64; 7]) -> String {
    let mib = |b: u64| format!("{:.2}", b as f64 / 1048576.);
    format!(
        "MiB　读 {}　L1 {}　L2 {}　旁路 {}　请求写 {}　完成写 {}　L2 回填 {}",
        mib(total),
        mib(l1),
        mib(l2),
        mib(bypass),
        mib(write),
        mib(done),
        mib(fill)
    )
}

#[test]
fn rate_counts_bytes_including_bypasses() {
    assert_eq!(
        byte_rate(Some([4096 + 1048576, 4096, 0, 1048576, 0, 0, 0])),
        "0.39%"
    );
    assert_eq!(byte_rate(Some([100, 25, 20, 50, 0, 0, 0])), "45.00%");
    assert_eq!(byte_rate(Some([0; 7])), "—");
    assert_eq!(byte_rate(None), "—");
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[test]
fn kernel_commands_are_session_scoped() {
    let mut t = Telemetry {
        id: "PrimoccheVhd_12ab12345678".into(),
        phase: "live".into(),
        time: now(),
        ..Default::default()
    };
    let dir = std::env::temp_dir().join(format!("primocche-kernel-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    assert!(!t.recent(t.time + 6));
    assert!(t.request(&dir, "reboot").is_err());
    t.request(&dir, "both").unwrap();
    assert!(t.request(&dir, "stop").is_err());
    let path = dir.join(format!("{}.request", t.id));
    assert_eq!(fs::read_to_string(&path).unwrap(), "both");
    fs::remove_file(path).unwrap();
    t.id = "../escape".into();
    assert!(t.request(&dir, "stop").is_err());
    fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore = "requires an explicitly selected live, disposable VHDX session"]
fn switch_live_ntfs_modes() {
    use std::time::{Duration, Instant};
    let id = std::env::var("PRIMO_TEST_SESSION").unwrap();
    let read = || {
        let t = Telemetry::load();
        assert_eq!(t.id, id);
        t
    };
    for mode in ["pass", "l2", "both", "l1", "stop"] {
        read().request(&data_dir(), mode).unwrap();
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(120));
            let t = read();
            if (mode == "stop" && t.phase == "closed") || (mode == t.mode() && t.live()) {
                println!("confirmed {mode} {:?}", t.stats);
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(8), "{mode}: {t:?}");
        }
    }
}
