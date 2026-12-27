#![windows_subsystem = "windows"]

use gpui_kit::{
    Bounds, Context, Div, Entity, PathPromptOptions, QuitMode, Stateful, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowOptions,
    assets::Assets,
    base::TestSupportExt,
    component::{
        Theme, ThemeMode,
        input::{Input, InputEvent, InputState},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, rgb, size, svg,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

const BLUE: u32 = 0x0875cc;
const LINE: u32 = 0xd7dfe8;
const MUTED: u32 = 0x5b6979;
const SERVICE_RAM_MIB: u64 = 128;

mod dashboard;
mod kernel;
mod runtime;
mod storage;
use dashboard::Dashboard;
use primocche_rs::group::WriteMode;
use runtime::{Spec, Strategy};

#[cfg(not(debug_assertions))]
fn data_dir() -> PathBuf {
    std::env::current_exe()
        .expect("The application executable path is unavailable")
        .with_file_name("data")
}

#[cfg(debug_assertions)]
fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target")
}

fn setting(ini: &str, key: &str) -> Option<String> {
    ini.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, value)| value.trim().to_owned())
}

fn capacities(ram: &str, ssd: &str) -> Result<(u64, u64), &'static str> {
    let mib = |text: &str| {
        text.parse::<u64>()
            .ok()
            .filter(|n| n.checked_mul(1 << 20).is_some())
    };
    let ram = mib(ram).ok_or("请填写有效的一级缓存容量")?;
    let ssd = mib(ssd).ok_or("请填写有效的二级缓存容量")?;
    if ram == 0 && ssd == 0 {
        return Err("请至少启用一级或二级缓存");
    }
    Ok((ram, ssd))
}

#[test]
fn settings_support_unicode_directories_and_bom() {
    let ini = "\u{feff}source=F:\\\r\ncache=C:\\临时=目录\r\n";
    assert_eq!(setting(ini, "source").as_deref(), Some("F:\\"));
    assert_eq!(setting(ini, "cache").as_deref(), Some("C:\\临时=目录"));
}

#[test]
fn capacities_allow_either_or_both_tiers() {
    assert_eq!(capacities("512", "0"), Ok((512, 0)));
    assert_eq!(capacities("0", "4096"), Ok((0, 4096)));
    assert_eq!(capacities("2048", "65536"), Ok((2048, 65536)));
    assert!(capacities("0", "0").is_err());
    assert!(capacities("512", "").is_err());
    assert!(capacities("512", &u64::MAX.to_string()).is_err());
}

fn drives() -> Vec<String> {
    // Query local volume types without probing network shares or opening data files.
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, letter)| format!("{letter}:\\"))
        .filter(|root| {
            let wide: Vec<_> = root.encode_utf16().chain([0]).collect();
            matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, 2 | 3)
        })
        .collect()
}

fn row() -> Div {
    div().flex().items_center().gap(px(10.))
}

fn panel(title: &'static str) -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .px(px(22.))
        .pt(px(24.))
        .pb(px(20.))
        .gap(px(16.))
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(rgb(LINE))
        .rounded(px(6.))
        .child(
            div()
                .absolute()
                .top(px(-12.))
                .left(px(14.))
                .px(px(8.))
                .bg(rgb(0xffffff))
                .text_color(rgb(BLUE))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(title),
        )
}

fn icon(name: &'static str, color: u32) -> impl IntoElement {
    svg()
        .path(format!("icons/{name}.svg"))
        .text_color(rgb(color))
        .size(px(17.))
        .flex_shrink_0()
}

#[test]
fn bundled_icons_are_available() {
    use gpui_kit::AssetSource;
    for name in ["cpu", "hard-drive", "info", "circle-check", "settings-2"] {
        let path = format!("icons/{name}.svg");
        assert!(Assets.load(&path).unwrap().is_some(), "{path}");
    }
}

fn button_frame(label: &str) -> Stateful<Div> {
    div()
        .id(label.to_owned())
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .h(px(32.))
        .px(px(13.))
        .rounded(px(4.))
        .border_1()
        .whitespace_nowrap()
        .child(label.to_owned())
}

fn button(label: &str, selected: bool) -> Stateful<Div> {
    button_frame(label)
        .border_color(rgb(if selected { BLUE } else { LINE }))
        .bg(rgb(if selected { 0xeaf5ff } else { 0xffffff }))
        .text_color(rgb(if selected { 0x006ac2 } else { 0x1d3045 }))
        .hover(|s| s.border_color(rgb(BLUE)).bg(rgb(0xe9f4ff)))
        .active(|s| s.bg(rgb(0xd3e9ff)))
}

fn save_button() -> Stateful<Div> {
    button_frame("确定")
        .w(px(94.))
        .border_color(rgb(BLUE))
        .bg(rgb(BLUE))
        .text_color(rgb(0xffffff))
        .hover(|s| s.bg(rgb(0x005fa7)))
        .active(|s| s.bg(rgb(0x005394)))
}

#[test]
fn save_button_can_be_constructed() {
    let _ = save_button();
}

pub fn legacy() -> Option<Spec> {
    let ini = fs::read_to_string(data_dir().join("cache.ini")).ok()?;
    let get = |key| setting(&ini, key);
    let (ram, ssd) = capacities(&get("ram_mib")?, &get("ssd_mib")?).ok()?;
    Some(Spec {
        id: 1,
        sources: vec![get("source")?],
        directory: get("cache")?,
        ram,
        ssd,
        block: get("block_kib")?.parse().ok()?,
        ..Spec::default()
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    General,
    Volumes,
    Advanced,
}

struct Config {
    owner: WeakEntity<Dashboard>,
    service: bool,
    spec: Spec,
    adding: bool,
    drives: Vec<String>,
    directory: Entity<InputState>,
    ram: Entity<InputState>,
    ssd: Entity<InputState>,
    seconds: Entity<InputState>,
    ram_read: Entity<InputState>,
    ssd_read: Entity<InputState>,
    page: Page,
    message: String,
}

impl Config {
    fn new(
        owner: WeakEntity<Dashboard>,
        spec: Spec,
        adding: bool,
        service: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let directory =
            cx.new(|cx| InputState::new(window, cx).default_value(spec.directory.clone()));
        let mut number = |value: u64| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value.to_string())
                    .validate(|s, _| s.bytes().all(|b| b.is_ascii_digit()))
            })
        };
        let ram = number(spec.ram);
        let ssd = number(spec.ssd);
        let seconds = number(if spec.seconds > 0 || spec.override_seconds > 0 {
            spec.delay_seconds()
        } else {
            10
        });
        let ram_read = number(u64::from(spec.ram_read.unwrap_or(50)));
        let ssd_read = number(u64::from(spec.ssd_read.unwrap_or(50)));
        for input in [&directory, &ram, &ssd, &seconds, &ram_read, &ssd_read] {
            cx.subscribe(input, |view, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    view.edited(cx);
                }
            })
            .detach();
        }
        let mut drives = drives();
        for d in &spec.sources {
            if !drives.contains(d) {
                drives.push(d.clone());
            }
        }
        Self {
            owner,
            service,
            spec,
            adding,
            drives,
            directory,
            ram,
            ssd,
            seconds,
            ram_read,
            ssd_read,
            page: Page::General,
            message: String::new(),
        }
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.message.clear();
        cx.notify();
    }

    fn save(&self, cx: &mut Context<Self>) -> Result<(), String> {
        let mut spec = self.spec.clone();
        spec.directory = self.directory.read(cx).value().trim().to_string();
        (spec.ram, spec.ssd) = capacities(&self.ram.read(cx).value(), &self.ssd.read(cx).value())?;
        if spec.seconds != 0 || spec.overrides.values().any(|v| v.delay == Some(true)) {
            let seconds = self
                .seconds
                .read(cx)
                .value()
                .parse::<u64>()
                .ok()
                .filter(|t| *t > 0)
                .ok_or("请输入大于 0 的延时秒数")?;
            if spec.seconds > 0 {
                spec.seconds = seconds;
            }
            spec.override_seconds = seconds;
        }
        for (ratio, input) in [
            (&mut spec.ram_read, &self.ram_read),
            (&mut spec.ssd_read, &self.ssd_read),
        ] {
            if ratio.is_some() {
                *ratio = Some(
                    input
                        .read(cx)
                        .value()
                        .parse::<u8>()
                        .ok()
                        .filter(|v| *v <= 100)
                        .ok_or("请将读缓存比例设为 0 至 100 之间的整数")?,
                );
            }
        }
        spec.from_l2 &= spec.ssd > 0;
        if !spec.any_prefetch() {
            spec.login = false;
            spec.lock = false;
            spec.from_l2 = false;
        }
        if spec.ram == 0
            || spec.ssd == 0
            || spec.ram_read == Some(100)
            || spec.ssd_read == Some(100)
        {
            spec.spill = false;
        }
        spec.overrides.retain(|_, p| *p != Default::default());
        spec.validate()?;
        if self.service {
            kernel::service::allocation(&spec)?;
        }
        for root in &spec.sources {
            if !spec.volume_ids.contains_key(root) {
                let id =
                    storage::volume_id(root).ok_or_else(|| format!("无法获取 {root} 的卷标识"))?;
                spec.volume_ids.insert(root.to_owned(), id);
            }
        }
        self.owner
            .update(cx, |owner, cx| owner.save(spec, cx))
            .map_err(|e| e.to_string())?
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择缓存目录".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            if let Ok(Ok(Some(paths))) = result.await
                && let Some(path) = paths.first()
            {
                let _ = view.update_in(cx, |view, window, cx| {
                    view.directory.update(cx, |state, cx| {
                        state.set_value(path.display().to_string(), window, cx)
                    });
                    view.edited(cx);
                });
            }
        })
        .detach();
    }

    fn storage(&self, cx: &mut Context<Self>) -> Div {
        let ram = self.ram.read(cx).value().parse::<u64>().unwrap_or(0);
        let ssd = self.ssd.read(cx).value().parse::<u64>().unwrap_or(0);
        let directory = self.directory.read(cx).value();
        let field = |name: &'static str, input: &Entity<InputState>, index| {
            row()
                .child(div().flex_1().text_color(rgb(MUTED)).child(name))
                .child(
                    div()
                        .w(px(142.))
                        .child(Input::new(input).aria_label(name).tab_index(index)),
                )
                .child("MiB")
        };
        panel("缓存大小")
            .child(row().child(icon("cpu", BLUE)).child("一级缓存（内存）"))
            .child(field("系统内存", &self.ram, 0))
            .child(div().w_full().h(px(1.)).bg(rgb(0xe5e9ef)))
            .child(
                row()
                    .child(icon("hard-drive", BLUE))
                    .child("二级缓存（SSD）"),
            )
            .child(
                row()
                    .child(div().text_color(rgb(MUTED)).child("目录"))
                    .child(
                        div()
                            .id("cache-directory")
                            .flex_1()
                            .min_w_0()
                            .tooltip(move |window, cx| {
                                Tooltip::new(directory.clone()).build(window, cx)
                            })
                            .child(
                                Input::new(&self.directory)
                                    .aria_label("缓存目录")
                                    .tab_index(1),
                            ),
                    )
                    .child(
                        button("浏览", false)
                            .on_click(cx.listener(|view, _, w, cx| view.browse(w, cx))),
                    ),
            )
            .child(field("缓存文件大小", &self.ssd, 2))
            .child(div().flex_1())
            .child(
                row()
                    .text_color(rgb(MUTED))
                    .text_size(px(13.))
                    .child(icon("info", MUTED))
                    .child(format!(
                        "合计 {:.2} GiB　容量设为 0 可停用该级缓存",
                        (ram as f64 + ssd as f64) / 1024.
                    )),
            )
    }

    fn toggle(
        &self,
        name: &'static str,
        value: bool,
        enabled: bool,
        change: fn(&mut Spec),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        row()
            .id(name)
            .gap(px(8.))
            .h(px(24.))
            .text_color(rgb(if enabled { 0x172d44 } else { 0x8998a8 }))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        change(&mut view.spec);
                        view.edited(cx);
                    }))
            })
            .child(
                div()
                    .size(px(16.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(if value { BLUE } else { 0xa8b9c8 }))
                    .bg(rgb(if value { BLUE } else { 0xffffff }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(0xffffff))
                    .child(if value { "✓" } else { "" }),
            )
            .child(name)
    }

    fn volumes(&self, cx: &mut Context<Self>) -> Div {
        let mut spec = self.spec.clone();
        spec.ram = self.ram.read(cx).value().parse().unwrap_or(0);
        spec.ssd = self.ssd.read(cx).value().parse().unwrap_or(0);
        let plan = kernel::service::allocation(&spec);
        let cell = || div().flex_1().min_w_0().flex().justify_center();
        let table_row = || {
            row()
                .h(px(48.))
                .px(px(16.))
                .border_b_1()
                .border_color(rgb(LINE))
                .flex_shrink_0()
        };
        let label = |on| if on { "启用" } else { "禁用" };
        let header = table_row()
            .h(px(36.))
            .bg(rgb(0xf4f7fa))
            .text_color(rgb(MUTED))
            .child(div().w(px(160.)).child("目标逻辑卷"))
            .children(
                (if self.service {
                    ["缓存策略", "一级缓存", "二级缓存", "L1 计划", "L2 计划"]
                } else {
                    ["缓存策略", "一级缓存", "二级缓存", "延时写入", "预取"]
                })
                .map(|t| cell().child(t)),
            );
        let global =
            table_row()
                .bg(rgb(0xeef7ff))
                .child(div().w(px(160.)).child("缓存任务（全局）"))
                .when(self.service, |d| {
                    d.child(cell().child("仅读"))
                        .children(
                            spec.enabled(None)[..2]
                                .iter()
                                .map(|&on| cell().child(label(on))),
                        )
                        .children([true, false].map(|ram| {
                            cell().child(plan.as_ref().map_or("—".into(), |items| {
                                format!(
                                    "{} MiB",
                                    items
                                        .iter()
                                        .map(|(r, s)| if ram { r } else { s })
                                        .sum::<u64>()
                                )
                            }))
                        }))
                })
                .when(!self.service, |d| {
                    d.child(cell().child(button(spec.strategy.label(), true).on_click(
                        cx.listener(|v, _, _, cx| {
                            v.spec.strategy = match v.spec.strategy {
                                Strategy::ReadWrite => Strategy::Read,
                                Strategy::Read => Strategy::Write,
                                Strategy::Write => Strategy::ReadWrite,
                            };
                            v.edited(cx);
                        }),
                    )))
                    .children(spec.enabled(None).map(|on| cell().child(label(on))))
                });
        let mut list = div()
            .flex_1()
            .min_h_0()
            .id("volume-policy-list")
            .overflow_y_scroll()
            .when(spec.sources.is_empty(), |d| {
                d.child(
                    div()
                        .p(px(20.))
                        .text_color(rgb(MUTED))
                        .child("请先选择一个或多个目标卷。"),
                )
            });
        for (i, root) in spec.sources.iter().enumerate() {
            let p = spec.overrides.get(root).copied().unwrap_or_default();
            let enabled = spec.enabled(Some(i));
            let strategy = p.strategy.map_or_else(
                || format!("继承（{}）", spec.policy_label(None)),
                |s| s.label().into(),
            );
            let choose = button(&strategy, p.strategy.is_some())
                .px(px(6.))
                .on_click(cx.listener(move |v, _, _, cx| {
                    let p = v
                        .spec
                        .overrides
                        .entry(v.spec.sources[i].clone())
                        .or_default();
                    p.strategy = match p.strategy {
                        None => Some(Strategy::ReadWrite),
                        Some(Strategy::ReadWrite) => Some(Strategy::Read),
                        Some(Strategy::Read) => Some(Strategy::Write),
                        Some(Strategy::Write) => None,
                    };
                    v.edited(cx);
                }))
                .test_support();
            let switches = [p.l1, p.l2, p.delay, p.prefetch]
                .into_iter()
                .take(if self.service { 2 } else { 4 })
                .enumerate()
                .map(|(col, value)| {
                    let text = value.map_or_else(
                        || format!("继承（{}）", label(enabled[col])),
                        |on| label(on).into(),
                    );
                    let change = cx.listener(move |v, _, _, cx| {
                        let p = v
                            .spec
                            .overrides
                            .entry(v.spec.sources[i].clone())
                            .or_default();
                        let target = match col {
                            0 => &mut p.l1,
                            1 => &mut p.l2,
                            2 => &mut p.delay,
                            _ => &mut p.prefetch,
                        };
                        *target = match *target {
                            None => Some(true),
                            Some(true) => Some(false),
                            Some(false) => None,
                        };
                        v.edited(cx);
                    });
                    cell()
                        .id(("switch", col))
                        .child(button(&text, value.is_some()).px(px(6.)).on_click(change))
                });
            list = list.child(
                table_row()
                    .id(("volume-policy", i))
                    .child(div().w(px(160.)).child(root.clone()))
                    .when(!self.service, |d| {
                        d.child(cell().id("strategy").child(choose))
                    })
                    .when(self.service, |d| {
                        d.child(cell().child(if spec.read_tiers(i) == (false, false) {
                            "不可读"
                        } else {
                            "仅读"
                        }))
                    })
                    .children(switches)
                    .when(self.service, |d| {
                        d.children([true, false].map(|ram| {
                            cell().child(plan.as_ref().map_or("—".into(), |items| {
                                format!("{} MiB", if ram { items[i].0 } else { items[i].1 })
                            }))
                        }))
                    }),
            );
        }
        let reset = button("重置卷设置", false)
            .on_click(cx.listener(|v, _, _, cx| {
                if v.service {
                    for p in v.spec.overrides.values_mut() {
                        p.l1 = None;
                        p.l2 = None;
                    }
                } else {
                    v.spec.overrides.clear();
                }
                v.edited(cx);
            }))
            .test_support();
        let table = div()
            .flex_1()
            .min_h_0()
            .border_1()
            .border_color(rgb(LINE))
            .rounded(px(6.))
            .flex()
            .flex_col()
            .child(header)
            .child(global)
            .child(list);
        div().flex_1().min_h_0().flex().flex_col().gap(px(12.))
            .child(row().child(div().flex_1().child(if self.service {"点击一级或二级缓存开关，切换继承、启用或禁用。"} else {"点击策略或开关可循环切换。继承项跟随任务设置，括号中显示实际状态。"})).child(reset))
            .child(table)
            .child(div().text_color(rgb(MUTED)).text_size(px(13.)).child(if self.service {plan.err().unwrap_or_else(||"后台仅使用读空间，每层按启用的卷数分配。仅写策略请先在文件实验中调整。".into())} else {"缓存空间由任务共享。仅读策略不缓写，仅写策略需启用延时写入。容量及全局开关在基本设置中修改。".into()}))
    }

    fn advanced(&self, cx: &mut Context<Self>) -> Div {
        use WriteMode::*;
        let s = &self.spec;
        let pressure = matches!(s.mode, Smart | Buffer);
        let has_space =
            |input: &Entity<InputState>| input.read(cx).value().parse::<u64>().is_ok_and(|n| n > 0);
        let spill = has_space(&self.ram)
            && has_space(&self.ssd)
            && (s.ram_read.is_none() || self.ram_read.read(cx).value().as_ref() != "100")
            && (s.ssd_read.is_none() || self.ssd_read.read(cx).value().as_ref() != "100");
        let ratio = |input: &Entity<InputState>, enabled: bool, index| {
            let write = input
                .read(cx)
                .value()
                .parse::<u8>()
                .ok()
                .filter(|v| *v <= 100)
                .map_or("—".into(), |v| format!("{}%", 100 - v));
            row()
                .child("读")
                .child(
                    div()
                        .w(px(72.))
                        .child(Input::new(input).disabled(!enabled).tab_index(index)),
                )
                .child("%")
                .child(div().text_color(rgb(MUTED)).child(if enabled {
                    format!("写 {write}")
                } else {
                    "读写共享".into()
                }))
        };
        let ram_ratio = ratio(&self.ram_read, s.ram_read.is_some(), 4);
        let disk_ratio = ratio(&self.ssd_read, s.ssd_read.is_some(), 5);
        let hint = match s.mode {
            Original => "最早一块达到延时时间时，刷回全部待写数据。",
            Smart => "占用达到 90% 时，在系统空闲时提前刷回约 10% 容量。",
            Idle => "系统空闲时立即刷回所有待写数据。",
            Buffer => "占用达到 40% 时，在系统空闲时刷回至 20% 占用。",
            Balanced => "按剩余延时时间分批刷回，降低集中写入峰值。",
        };
        let modes = [
            (Original, "原始"),
            (Smart, "智能"),
            (Idle, "空闲"),
            (Buffer, "缓冲"),
            (Balanced, "均衡"),
        ]
        .map(|(mode, label)| {
            button(label, s.mode == mode)
                .px(px(10.))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.spec.mode = mode;
                    v.edited(cx);
                }))
                .test_support()
        });
        let help = |hint: &'static str| div().text_color(rgb(MUTED)).text_size(px(13.)).child(hint);
        let busy = self.toggle(
            "无视 Windows 忙碌",
            s.ignore_busy && pressure,
            pressure,
            |s| s.ignore_busy = !s.ignore_busy,
            cx,
        );
        let release = self.toggle(
            "写入后释放相应缓存",
            !s.keep_after_flush,
            true,
            |s| s.keep_after_flush = !s.keep_after_flush,
            cx,
        );
        let transfer = self.toggle(
            "L1 槽位冲突时将缓写数据移至 L2",
            s.spill && spill,
            spill,
            |s| s.spill = !s.spill,
            cx,
        );
        let suspend = self.toggle(
            "待机时尝试刷入所有缓写数据",
            s.flush_on_suspend,
            true,
            |s| s.flush_on_suspend = !s.flush_on_suspend,
            cx,
        );
        let power_hint =
            "以 CPU 空闲率 ≥ 80% 估算空闲状态。待机通知不保证刷回完成，暂不支持关机免写。";
        let schedule = panel("延时写入高级设置")
            .gap(px(12.))
            .child(row().gap(px(6.)).children(modes))
            .child(help(hint))
            .child(busy)
            .child(release)
            .child(transfer)
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(suspend.test_support())
            .child(self.toggle("关机时跳过刷入缓写数据", false, false, |_| {}, cx))
            .child(help(power_hint));
        let note = "仅用于隔离文件。延时写入须在任务或卷上开启。二级待写数据不提供断电恢复，设备断开或进程退出可能丢失未刷回数据。";
        let warning = div()
            .rounded(px(4.))
            .p(px(10.))
            .bg(rgb(0xfff2db))
            .text_color(rgb(0x93480d))
            .text_size(px(13.))
            .child(note);
        let memory = self.toggle(
            "一级缓存独立读写空间",
            s.ram_read.is_some(),
            true,
            |s| s.ram_read = s.ram_read.is_none().then_some(50),
            cx,
        );
        let disk = self.toggle(
            "二级缓存独立读写空间",
            s.ssd_read.is_some(),
            true,
            |s| s.ssd_read = s.ssd_read.is_none().then_some(50),
            cx,
        );
        let explanation =
            "按块划分容量。读比例设为 100% 时该层不缓写。一级写空间为零时可直接使用二级写空间。";
        let layout = panel("读写空间")
            .child(memory.test_support())
            .child(ram_ratio)
            .child(disk.test_support())
            .child(disk_ratio)
            .child(help(explanation))
            .child(warning);
        row()
            .flex_1()
            .min_h_0()
            .gap(px(18.))
            .child(schedule)
            .child(layout)
    }

    fn options(&self, cx: &mut Context<Self>) -> Div {
        let s = &self.spec;
        let delay = s.seconds > 0;
        let any_delay = delay || s.overrides.values().any(|p| p.delay == Some(true));
        let prefetch = s.any_prefetch() || s.prefetch;
        let disk = self.ssd.read(cx).value().parse::<u64>().unwrap_or(0) > 0;
        panel("更多设置")
            .gap(px(9.))
            .child(row().child(div().flex_1().child("缓存粒度")).children(
                [(4, "4 KiB"), (64, "64 KiB"), (1024, "1 MiB")].map(|(size, label)| {
                    button(label, s.block == size).on_click(cx.listener(move |view, _, _, cx| {
                        view.spec.block = size;
                        view.edited(cx);
                    }))
                }),
            ))
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(
                row()
                    .child(self.toggle(
                        "启用延时写入",
                        delay,
                        true,
                        |s| s.seconds = if s.seconds == 0 { 10 } else { 0 },
                        cx,
                    ))
                    .child(div().flex_1())
                    .child(
                        div().w(px(92.)).child(
                            Input::new(&self.seconds)
                                .disabled(!any_delay)
                                .aria_label("延时秒数")
                                .tab_index(3),
                        ),
                    )
                    .child("秒"),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .rounded(px(4.))
                    .px(px(10.))
                    .py(px(8.))
                    .bg(rgb(if any_delay { 0xfff2db } else { 0xeff6fc }))
                    .text_color(rgb(if any_delay { 0x93480d } else { MUTED }))
                    .child(if any_delay {
                        "断电、拔盘或崩溃可能丢失尚未刷回的写入。"
                    } else {
                        "直接写入源文件，写入时使旧缓存失效。"
                    }),
            )
            .child(self.toggle(
                "预取上次缓存",
                s.prefetch,
                true,
                |s| {
                    s.prefetch = !s.prefetch;
                    if !s.prefetch {
                        s.lock = false;
                        s.login = false;
                        s.from_l2 = false;
                    }
                },
                cx,
            ))
            .child(div().pl(px(24.)).child(self.toggle(
                "Windows 登录时启动程序并预取",
                s.login,
                prefetch,
                |s| s.login = !s.login,
                cx,
            )))
            .child(div().pl(px(24.)).child(self.toggle(
                "锁定预取内容",
                s.lock,
                prefetch,
                |s| s.lock = !s.lock,
                cx,
            )))
            .child(div().pl(px(24.)).child(self.toggle(
                "优先从二级缓存预取",
                s.from_l2 && disk,
                prefetch && disk,
                |s| s.from_l2 = !s.from_l2,
                cx,
            )))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(MUTED))
                    .child("仅保存访问过的块地址，重新打开时从新文件取数。"),
            )
    }
}

impl Render for Config {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = row()
            .h(px(48.))
            .bg(rgb(BLUE))
            .text_color(rgb(0xffffff))
            .pl(px(22.))
            .child(icon("settings-2", 0xffffff))
            .child(format!(
                "{}　/　缓存任务 #{}",
                if self.adding {
                    "添加逻辑卷"
                } else {
                    "缓存配置"
                },
                self.spec.id
            ))
            .child(div().flex_1())
            .pr(px(22.))
            .children(
                [
                    (Page::General, "基本设置"),
                    (Page::Volumes, "目标逻辑卷专属设置"),
                    (Page::Advanced, "延时写入高级设置"),
                ]
                .into_iter()
                .filter(|(page, _)| !self.service || *page != Page::Advanced)
                .map(|(page, label)| {
                    button(label, self.page == page)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.page = page;
                            cx.notify();
                        }))
                        .test_support()
                }),
            );
        let targets = row()
            .child("目标逻辑卷（可多选）")
            .children(self.drives.iter().map(|drive| {
                let root = drive.clone();
                button(
                    root.trim_end_matches('\\'),
                    self.spec.sources.contains(&root),
                )
                .test_support()
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(i) = view.spec.sources.iter().position(|v| v == &root) {
                        view.spec.sources.remove(i);
                        view.spec.overrides.remove(&root);
                        view.spec.volume_ids.remove(&root);
                    } else {
                        view.spec.sources.push(root.clone());
                    }
                    view.edited(cx);
                }))
            }))
            .child(div().flex_1())
            .child(
                row()
                    .text_color(rgb(MUTED))
                    .text_size(px(13.))
                    .child(icon("info", MUTED))
                    .child(if self.service {
                        "后台服务 · 仅缓存读取"
                    } else {
                        "每卷使用独立测试文件，组内共享缓存"
                    }),
            );
        let presets = row().child("预设配置").children(
            [
                (
                    "仅内存",
                    if self.service { SERVICE_RAM_MIB } else { 2048 },
                    0,
                ),
                (
                    "双级缓存",
                    if self.service { SERVICE_RAM_MIB } else { 512 },
                    4096,
                ),
                ("仅 SSD", 0, 4096),
            ]
            .map(|(label, ram, ssd)| {
                let active = self.ram.read(cx).value().as_ref() == ram.to_string()
                    && self.ssd.read(cx).value().as_ref() == ssd.to_string();
                button(label, active).on_click(cx.listener(move |view, _, window, cx| {
                    view.ram
                        .update(cx, |input, cx| input.set_value(ram.to_string(), window, cx));
                    view.ssd
                        .update(cx, |input, cx| input.set_value(ssd.to_string(), window, cx));
                    view.edited(cx);
                }))
            }),
        );
        let footer = row()
            .h(px(64.))
            .px(px(24.))
            .bg(rgb(0xf5f7fa))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex_1()
                    .text_color(rgb(0xb42c30))
                    .child(self.message.clone()),
            )
            .child(
                save_button()
                    .test_support()
                    .on_click(cx.listener(|view, _, window, cx| {
                        match view.save(cx) {
                            Ok(()) => window.remove_window(),
                            Err(e) => view.message = e,
                        }
                        cx.notify();
                    })),
            )
            .child(
                button("取消", false)
                    .w(px(94.))
                    .test_support()
                    .on_click(cx.listener(|_, _, window, _| window.remove_window())),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Microsoft YaHei UI")
            .text_size(px(14.))
            .text_color(rgb(0x182638))
            .bg(rgb(0xffffff))
            .child(title)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .px(px(24.))
                    .py(px(20.))
                    .gap(px(23.))
                    .child(targets)
                    .child(match self.page {
                        Page::Volumes => self.volumes(cx),
                        Page::Advanced => self.advanced(cx),
                        Page::General => row()
                            .flex_1()
                            .gap(px(18.))
                            .child(self.storage(cx))
                            .child(if self.service {
                        panel("后台读缓存")
                         .child("写入直通　·　粒度固定 4 KiB")
                         .child("请选择非系统盘上的 NTFS 测试卷。后台缓存总内存含索引与缓冲区，不超过物理内存的 1/16。")
                         .child(format!("可用读比例　L1 {}%　L2 {}%",self.spec.ram_read.unwrap_or(100),self.spec.ssd_read.unwrap_or(100)))
                         .child("在目标逻辑卷专属设置中选择各卷使用的缓存层并核对分配容量。")
                         .child(div().text_color(rgb(MUTED)).child("二级目录只用于确定缓存卷，实际文件由服务管理。保存后需在主界面手动启动。"))
                    }else{self.options(cx)}),
                    })
                    .when(self.page == Page::General, |d| d.child(presets)),
            )
            .child(footer)
    }
}

#[gpui_kit::test]
fn editor_switches_volume_and_advanced_settings(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{base::Root, point, test::TestWindowExt};
    cx.update(gpui_kit::init);
    let mut owner = None;
    let (_handle, cx) = cx.add_window_view(|w, cx| {
        let view = cx.new(|cx| Dashboard::new(w, cx, Ok(vec![])));
        let spec = Spec {
            id: 1,
            sources: vec![r"C:\".into()],
            ram: 256,
            ssd: 512,
            block: 64,
            seconds: 10,
            ..Spec::default()
        };
        let editor = cx.new(|cx| Config::new(view.downgrade(), spec, false, false, w, cx));
        owner = Some((view, editor.clone()));
        Root::new(editor, w, cx)
    });
    let (_view, editor) = owner.unwrap();
    cx.simulate_resize(size(px(940.), px(630.)));
    cx.run_until_parked();
    for label in [
        "目标逻辑卷专属设置",
        "继承（读写）",
        "延时写入高级设置",
        "均衡",
        "二级缓存独立读写空间",
        "待机时尝试刷入所有缓写数据",
    ] {
        let pos = cx.update(|window, cx| {
            window.render_frame(cx);
            let bounds = window.find(label).bounds();
            assert!(
                bounds.right() <= px(940.) && bounds.bottom() <= px(570.),
                "{label} {bounds:?}"
            );
            bounds.origin + point(px(8.), px(10.))
        });
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
    }
    cx.update(|_, cx| {
        let s = &editor.read(cx).spec;
        assert_eq!(s.overrides[r"C:\"].strategy, Some(Strategy::ReadWrite));
        assert_eq!(s.mode, WriteMode::Balanced);
        assert_eq!(s.ssd_read, Some(50));
        assert!(s.flush_on_suspend);
    });
}

fn main() {
    // The distribution uses requireAdministrator. Direct Cargo builds still
    // carry GPUI's asInvoker manifest.
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
    use windows_sys::core::w;
    if unsafe { IsUserAnAdmin() } == 0 {
        if !std::env::args().any(|a| a == "--elevated")
            && let Ok(exe) = std::env::current_exe()
        {
            let path: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
            let args = if std::env::args().any(|a| a == "--login") {
                w!("--elevated --login")
            } else {
                w!("--elevated")
            };
            unsafe {
                ShellExecuteW(
                    ptr::null_mut(),
                    w!("runas"),
                    path.as_ptr(),
                    args,
                    ptr::null(),
                    1,
                );
            }
        }
        return;
    }
    gpui_kit::application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            let bounds = Bounds::centered(None, size(px(1040.), px(686.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some(
                            concat!(
                                "PrimoCache-RS ",
                                env!("CARGO_PKG_VERSION_MAJOR"),
                                ".",
                                env!("CARGO_PKG_VERSION_MINOR"),
                                "  ·  缓存管理"
                            )
                            .into(),
                        ),
                        appears_transparent: false,
                        ..Default::default()
                    }),
                    window_min_size: Some(size(px(940.), px(630.))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        let configs = fs::create_dir_all(data_dir()).and_then(|_| storage::load());
                        Dashboard::new(window, cx, configs)
                    })
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
