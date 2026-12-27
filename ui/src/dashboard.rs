use super::*;
use crate::{
    runtime::{Command, Runner, Snapshot},
    storage::{self, Volumes},
};
use gpui_kit::{
    AnyElement,
    base::TestSupportExt,
    component::{
        chart::LineChart,
        menu::{ContextMenuExt, PopupMenuItem},
    },
};
use primocche_rs::group::{Action, Mode, Stats};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader},
    time::{Duration, Instant},
};

mod live;
mod monitor;
pub(crate) use monitor::Metric;
use monitor::{History, statistics};

struct Summary {
    title: String,
    config: Vec<(&'static str, String)>,
    data: Vec<(&'static str, String)>,
    note: String,
    reset: bool,
}

type Target = (u64, Option<usize>);

fn imported_spec(mut reader: impl BufRead, id: u64) -> Result<Spec, String> {
    if reader
        .fill_buf()
        .map_err(|e| e.to_string())?
        .starts_with(b"\xef\xbb\xbf")
    {
        reader.consume(3);
    }
    let mut spec: Spec =
        serde_json::from_reader(reader).map_err(|e| format!("配置格式无效  {e}"))?;
    spec.id = id;
    // A file from another installation must never opt this account into startup.
    spec.login = false;
    spec.validate()?;
    Ok(spec)
}

#[derive(Clone, Copy)]
enum Op {
    New,
    Add,
    Delete,
    Control(Action),
    Edit,
    Export,
    Run,
    Warm,
    Stop,
}

struct Session {
    runner: Runner,
    snapshot: Snapshot,
    history: History,
}

impl Session {
    fn start(spec: Spec) -> Self {
        Self {
            runner: Runner::start(spec),
            snapshot: Snapshot::default(),
            history: History::new(&[]),
        }
    }
}

pub struct Dashboard {
    editor: Option<gpui_kit::AnyWindowHandle>,
    opening_editor: bool,
    pub kernel: Option<crate::kernel::Telemetry>,
    pub(crate) service: crate::kernel::ServiceView,
    pub(crate) groups: Vec<Spec>,
    pub(crate) selected: Target,
    collapsed: BTreeSet<u64>,
    volumes: Volumes,
    active: BTreeMap<u64, Session>,
    metric: Metric,
    file_lab: bool,
    confirm: Option<u64>,
    pub message: String,
    load_error: bool,
}

impl Dashboard {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        loaded: std::io::Result<Vec<Spec>>,
    ) -> Self {
        let error = loaded
            .as_ref()
            .err()
            .map(|e| format!("配置读取失败，已禁止覆盖  {e}"));
        let groups = loaded.unwrap_or_default();
        let login = std::env::args().any(|a| a == "--login");
        if !cfg!(test) && !login && storage::local_service_installed() {
            cx.defer_in(window, |view, _, cx| view.refresh_service(cx));
        }
        let active = groups
            .iter()
            .filter(|s| login && s.any_prefetch() && s.login)
            .map(|s| (s.id, Session::start(s.clone())))
            .collect();
        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            owner
                .update(cx, |view, cx| {
                    if view.service.managing || view.focus_editor(cx) {
                        return false;
                    }
                    for id in view.active.keys().copied().collect::<Vec<_>>() {
                        if let Err(e) = view.stop(id) {
                            view.message = format!("任务 #{id} 刷回失败  {e}");
                            cx.notify();
                            return false;
                        }
                    }
                    true
                })
                .unwrap_or(true)
        });
        cx.spawn(async move |owner, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                if owner
                    .update(cx, |view, cx| {
                        if let Some(current) = view.kernel.as_mut() {
                            let next = crate::kernel::Telemetry::load();
                            if next.stats != current.stats || next.phase != current.phase {
                                view.message.clear();
                            }
                            *current = next;
                            cx.notify();
                        }
                        view.poll_service(cx);
                        let now = Instant::now();
                        for (id, session) in &mut view.active {
                            let next = session.runner.snapshot();
                            if next.version != session.snapshot.version {
                                session.snapshot = next;
                                cx.notify();
                            }
                            if session.history.sample(now, &session.snapshot.stats)
                                && *id == view.selected.0
                                && view.kernel.is_none()
                            {
                                cx.notify();
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            selected: (groups.first().map_or(0, |s| s.id), None),
            groups,
            volumes: storage::volumes(),
            active,
            metric: Metric::Hit,
            file_lab: login,
            editor: None,
            opening_editor: false,
            kernel: None,
            service: Default::default(),
            confirm: None,
            collapsed: BTreeSet::new(),
            load_error: error.is_some(),
            message: error.unwrap_or_default(),
        }
    }

    fn stop(&mut self, id: u64) -> Result<(), String> {
        if let Some(session) = self.active.get_mut(&id) {
            session.runner.stop()?;
        }
        self.active.remove(&id);
        Ok(())
    }

    fn replace(&mut self, id: u64, new: Option<Spec>) -> Result<(), String> {
        if self.load_error {
            return Err("请先检查 groups.json".into());
        }
        if self.service.managing {
            return Err("请等待服务操作完成".into());
        }
        if self.service.active(id) {
            return Err("请先停止对应的后台任务".into());
        }
        let mut groups = self.groups.clone();
        let old = groups.iter().position(|s| s.id == id);
        let restart = self.active.contains_key(&id);
        let clear_hints = old.is_some_and(|i| {
            new.as_ref()
                .is_none_or(|n| n.sources != groups[i].sources || n.block != groups[i].block)
        });
        match (old, &new) {
            (Some(i), Some(spec)) => groups[i] = spec.clone(),
            (None, Some(spec)) => groups.push(spec.clone()),
            (Some(i), None) => {
                groups.remove(i);
            }
            (None, None) => return Err("任务不存在".into()),
        }
        self.stop(id)?;
        storage::store(&self.groups, &groups).map_err(|e| format!("保存失败  {e}"))?;
        if clear_hints && let Some(i) = old {
            let _ = fs::remove_file(self.groups[i].hints());
        }
        self.groups = groups;
        self.collapsed.remove(&id);
        self.confirm = None;
        self.selected = (
            new.as_ref().or(self.groups.first()).map_or(0, |s| s.id),
            None,
        );
        if let Some(spec) = new.filter(|s| self.file_lab && (restart || s.any_prefetch())) {
            self.active.insert(id, Session::start(spec));
        }
        Ok(())
    }

    pub fn save(&mut self, spec: Spec, cx: &mut Context<Self>) -> Result<(), String> {
        self.replace(spec.id, Some(spec))?;
        self.message = "配置已保存".into();
        self.volumes = storage::volumes();
        cx.notify();
        Ok(())
    }

    fn export(&self, spec: Spec, cx: &mut Context<Self>) {
        let name = format!("primocche-{}.json", spec.id);
        let path = cx.prompt_for_new_path(&data_dir(), Some(&name));
        cx.spawn(async move |owner, cx| {
            let result = match path.await {
                Ok(Ok(Some(path))) => {
                    use std::io::Write;
                    fs::File::create_new(path)
                        .and_then(|mut f| f.write_all(&serde_json::to_vec_pretty(&spec)?))
                        .map_or_else(
                            |e| format!("导出失败，请选择新文件  {e}"),
                            |_| "配置已导出".into(),
                        )
                }
                Ok(Ok(None)) => return,
                _ => "无法打开保存对话框".into(),
            };
            let _ = owner.update(cx, |v, cx| {
                v.message = result;
                cx.notify();
            });
        })
        .detach();
    }

    fn next_id(&self) -> Option<u64> {
        self.groups
            .iter()
            .map(|s| s.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
    }

    fn focus_editor(&self, cx: &mut Context<Self>) -> bool {
        self.opening_editor
            || self.editor.is_some_and(|handle| {
                handle
                    .update(cx, |_, window, _| window.activate_window())
                    .is_ok()
            })
    }

    fn open_editor(&mut self, spec: Spec, adding: bool, cx: &mut Context<Self>) {
        if self.focus_editor(cx) {
            return;
        }
        let title = if adding {
            "添加逻辑卷"
        } else if self.groups.iter().any(|g| g.id == spec.id) {
            "修改缓存任务"
        } else {
            "新建缓存任务"
        };
        let owner = cx.weak_entity();
        let service = !self.file_lab;
        self.opening_editor = true;
        let opening = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1000.), px(640.)),
                    cx,
                ))),
                window_min_size: Some(size(px(940.), px(570.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(format!("{title} #{}  ·  PrimoCache-RS", spec.id).into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            cx,
            move |window, cx| cx.new(|cx| Config::new(owner, spec, adding, service, window, cx)),
        );
        cx.spawn(async move |owner, cx| {
            let opened = opening.await;
            let _ = owner.update(cx, |view, cx| {
                view.opening_editor = false;
                match opened {
                    Ok((handle, config)) => {
                        view.editor = Some(handle);
                        cx.observe_release(&config, |view, _, cx| {
                            view.editor = None;
                            cx.notify();
                        })
                        .detach();
                    }
                    Err(e) => view.message = format!("无法打开配置窗口  {e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_editor(cx) {
            return;
        }
        let path = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("导入任务 JSON".into()),
        });
        cx.spawn_in(window, async move |owner, cx| {
            let result = match path.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    fs::File::open(&paths[0]).map_err(|e| e.to_string())
                }
                Ok(Ok(_)) => return,
                _ => Err("无法打开文件对话框".into()),
            };
            let _ = owner.update_in(cx, |view, _, cx| {
                let spec = result.and_then(|file| {
                    let id = view.next_id().ok_or("任务编号已用尽")?;
                    imported_spec(BufReader::new(file), id)
                });
                match spec {
                    Ok(spec) => {
                        view.open_editor(spec, false, cx);
                        view.message.clear();
                    }
                    Err(e) => view.message = format!("导入失败  {e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn execute(&mut self, target: Target, op: Op, cx: &mut Context<Self>) {
        if matches!(op, Op::Delete) && self.focus_editor(cx) {
            return;
        }
        let (id, volume) = target;
        self.selected = target;
        self.confirm = None;
        if self.load_error {
            return;
        }
        self.message.clear();
        cx.notify();
        let spec = if matches!(op, Op::New) {
            let Some(id) = self.next_id() else {
                self.message = "任务编号已用尽".into();
                return;
            };
            Spec {
                id,
                directory: std::env::temp_dir().display().to_string(),
                ram: if self.file_lab { 512 } else { SERVICE_RAM_MIB },
                block: if self.file_lab { 64 } else { 4 },
                ..Spec::default()
            }
        } else if let Some(spec) = self.groups.iter().find(|s| s.id == id) {
            spec.clone()
        } else {
            return;
        };
        match op {
            Op::New | Op::Edit | Op::Add => {
                self.open_editor(spec, matches!(op, Op::Add), cx);
            }
            Op::Export => self.export(spec, cx),
            Op::Delete => self.confirm = Some(id),
            Op::Stop => {
                self.message = self.stop(id).map_or_else(
                    |e| format!("刷回失败  {e}"),
                    |_| "已刷回并关闭测试文件".into(),
                );
            }
            Op::Run | Op::Warm | Op::Control(_) => {
                if self.active.get(&id).is_some_and(|s| s.runner.finished()) {
                    self.active.remove(&id);
                }
                let session = self
                    .active
                    .entry(id)
                    .or_insert_with(|| Session::start(spec));
                let cmd = match op {
                    Op::Run => Command::Run,
                    Op::Warm => Command::Warm,
                    Op::Control(a) => Command::Control(volume, a),
                    _ => unreachable!(),
                };
                if let Err(e) = session.runner.send(cmd) {
                    self.message = e;
                }
            }
        }
    }

    fn tree_row(&self, spec: &Spec, volume: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        let id = spec.id;
        let target = (id, volume);
        let selected = self.selected == target;
        let collapsed = self.collapsed.contains(&id);
        let snapshot = self.active.get(&id).map(|s| &s.snapshot);
        let status = if self.file_lab {
            state(snapshot, volume)
        } else {
            self.service.state(spec, volume)
        };
        let color = if selected {
            0xffffff
        } else if matches!(
            status,
            "异常" | "绑定不符" | "设备不可用" | "L2 故障" | "刷回失败"
        ) {
            0xb23837
        } else {
            MUTED
        };
        let mut item = row()
            .id(format!("target-{id}-{volume:?}"))
            .h(px(38.))
            .w_full()
            .flex_shrink_0()
            .gap_0()
            .cursor_pointer()
            .border_b_1()
            .border_color(rgb(0xe6ebf0))
            .bg(rgb(if selected { BLUE } else { 0xffffff }))
            .text_color(rgb(if selected { 0xffffff } else { 0x192e44 }))
            .when(!selected, |d| d.hover(|d| d.bg(rgb(0xf0f7ff))))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.select(target, cx);
            }));
        if let Some(i) = volume {
            let root = &spec.sources[i];
            let fields = self.volumes.get(root).cloned().unwrap_or_else(|| {
                [
                    format!("{root}　离线"),
                    "—".into(),
                    "—".into(),
                    "—".into(),
                    "—".into(),
                ]
            });
            item = item
                .child(
                    row()
                        .pl(px(52.))
                        .flex_1()
                        .min_w_0()
                        .child(icon("hard-drive", color))
                        .child(div().truncate().child(fields[0].clone())),
                )
                .children(
                    fields
                        .into_iter()
                        .skip(1)
                        .zip(WIDTHS)
                        .map(|(value, width)| cell(value, width)),
                );
        } else {
            item = item.child(
                row()
                    .pl(px(10.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id(format!("fold-{id}"))
                            .w(px(22.))
                            .text_size(px(20.))
                            .child(if collapsed { "＋" } else { "−" })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                cx.stop_propagation();
                                if !v.collapsed.remove(&id) {
                                    v.collapsed.insert(id);
                                }
                                v.select(target, cx);
                            })),
                    )
                    .child(icon("cpu", if selected { 0xffffff } else { BLUE }))
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(format!("缓存任务 #{id}")),
                    )
                    .child(
                        div()
                            .text_color(rgb(color))
                            .text_size(px(13.))
                            .truncate()
                            .child(if self.file_lab {
                                format!(
                                    "{} 个卷　 ·　L1 {}　 L2 {}",
                                    spec.sources.len(),
                                    capacity(spec.ram),
                                    capacity(spec.ssd)
                                )
                            } else {
                                format!(
                                    "{} 个卷 · {}",
                                    spec.sources.len(),
                                    if delay_enabled(spec, None) {
                                        "易失性延时写"
                                    } else {
                                        "写穿"
                                    }
                                )
                            }),
                    ),
            );
        }
        let owner = cx.weak_entity();
        let delay = delay_enabled(spec, volume);
        let file_lab = self.file_lab;
        let bound = self.service.active(id);
        item.child(cell(status.to_owned(), 104.).text_color(rgb(color)))
            .context_menu(move |mut menu, _, cx| {
                let _ = owner.update(cx, |view, cx| view.select(target, cx));
                use Action::*;
                use Op::*;
                for (i, (label, op)) in [
                    ("新建缓存任务…", New),
                    ("添加逻辑卷…", Add),
                    ("删除缓存任务", Delete),
                    ("暂停缓存", Control(Pause)),
                    ("冻结缓存", Control(Freeze)),
                    ("恢复缓存", Control(Resume)),
                    ("清空缓存内容", Control(Clear)),
                    ("刷入缓写数据", Control(Flush)),
                    ("暂停延时写入", Control(StopDelay)),
                    ("恢复延时写入", Control(ResumeDelay)),
                    ("查看 / 修改配置…", Edit),
                    ("导出配置…", Export),
                ]
                .into_iter()
                .enumerate()
                {
                    if !file_lab && matches!(op, Control(_)) {
                        if matches!(op, Control(Flush)) && bound && delay {
                            let owner = owner.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new("刷回整组待写数据").on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |v, cx| {
                                        v.send_service(format!("flush {id}"), cx)
                                    });
                                }),
                            );
                        }
                        continue;
                    }
                    if matches!(i, 2 | 7 | 10) {
                        menu = menu.separator();
                    }
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .disabled(
                                !delay && matches!(i, 8 | 9)
                                    || bound && matches!(op, Add | Delete | Edit),
                            )
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |view, cx| view.execute(target, op, cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn select(&mut self, target: Target, cx: &mut Context<Self>) {
        self.selected = target;
        self.confirm = None;
        if !self.load_error {
            self.message.clear();
        }
        cx.notify();
    }

    fn details(&self, spec: &Spec, cx: &mut Context<Self>) -> Div {
        let volume = self.selected.1;
        let session = self.active.get(&spec.id);
        let snapshot = session.map(|s| &s.snapshot);
        let stats = scope(snapshot, volume);
        let [ram, disk, default_delay, prefetch] = spec.enabled(volume);
        let delay = delay_enabled(spec, volume);
        let seconds = spec.delay_seconds();
        let count = stats
            .iter()
            .filter(|s| s.delaying && s.mode == Mode::Active)
            .count();
        let interval = if !delay {
            "禁用".into()
        } else if stats.is_empty() && !default_delay {
            format!("{seconds} 秒（按卷启用）")
        } else if stats.is_empty() || count == stats.len() {
            format!("{seconds} 秒")
        } else if count == 0 {
            format!("{seconds} 秒（已暂停）")
        } else {
            format!("{seconds} 秒（部分启用）")
        };
        let ratio = |enabled: bool, read: Option<u8>| match (enabled, read) {
            (false, _) => "—".into(),
            (true, None) => "读写共享".into(),
            (true, Some(p)) => format!("读 {p}% / 写 {}%", 100u8.saturating_sub(p)),
        };
        let title = match volume {
            Some(i) => format!("缓存任务 #{}　/　{}", spec.id, spec.sources[i]),
            None => format!("缓存任务 #{}　/　全局", spec.id),
        };
        let config = vec![
            ("状态", state(snapshot, volume).to_string()),
            ("一级内存", capacity(if ram { spec.ram } else { 0 })),
            ("L1 读写空间", ratio(ram, spec.ram_read)),
            ("二级文件", capacity(if disk { spec.ssd } else { 0 })),
            ("L2 读写空间", ratio(disk, spec.ssd_read)),
            (
                "缓存目录",
                if disk {
                    spec.directory.clone()
                } else {
                    "—".into()
                },
            ),
            ("缓存粒度", format!("{} KiB", spec.block)),
            ("缓存策略", spec.policy_label(volume).into()),
            ("延时写入", interval),
            (
                "写入模式",
                if delay { spec.mode_label() } else { "—" }.into(),
            ),
            (
                "高级选项",
                if delay {
                    spec.options_label()
                } else {
                    "—".into()
                },
            ),
            ("预取", if prefetch { "启用" } else { "禁用" }.into()),
            ("额外内存开销", "未采集".into()),
        ];
        let data = statistics(
            spec,
            volume,
            session.map(|s| (s.snapshot.stats.as_slice(), &s.history)),
        );
        self.summary(
            spec,
            Summary {
                title,
                config,
                data,
                note: "L1 和 L2 容量由组内各卷共享".into(),
                reset: !stats.is_empty(),
            },
            cx,
        )
    }

    fn summary(&self, spec: &Spec, summary: Summary, cx: &mut Context<Self>) -> Div {
        let Summary {
            title,
            config,
            data,
            note,
            reset,
        } = summary;
        let source = if self.file_lab {
            "隔离文件实验"
        } else {
            "卷缓存"
        };
        let mut text = format!("{title}　{source}\r\n");
        for (name, value) in config.iter().chain(&data) {
            text.push_str(&format!("{name}\t{value}\r\n"));
        }
        let config = card(title).w(px(260.)).child(fields(config)).child(
            div()
                .flex_1()
                .flex()
                .items_end()
                .text_size(px(12.))
                .text_color(rgb(MUTED))
                .child(note),
        );
        let header = row()
            .h(px(25.))
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    .text_color(rgb(BLUE))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("读写统计"),
            )
            .child(
                button("复制统计", false)
                    .h(px(25.))
                    .px(px(7.))
                    .text_size(px(12.))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
                        view.message = "配置与统计已复制".into();
                        cx.notify();
                    }))
                    .test_support(),
            )
            .child(
                button("重置整组统计", false)
                    .h(px(25.))
                    .px(px(7.))
                    .text_size(px(12.))
                    .when(!reset, |b| b.opacity(0.5).cursor_default())
                    .when(reset, |b| {
                        b.on_click(cx.listener(|view, _, _, cx| {
                            if !view.file_lab {
                                view.service.reset(view.selected.0);
                                view.message = "已重置整组显示统计，后台缓存继续运行".into();
                                cx.notify();
                            } else if let Some(s) = view.active.get_mut(&view.selected.0) {
                                s.snapshot = s.runner.snapshot();
                                s.history = History::new(&s.snapshot.stats);
                                view.message = "整组统计已重置，缓存内容与待刷数据保持不变".into();
                                cx.notify();
                            }
                        }))
                    })
                    .test_support(),
            );
        let summary = frame().w(px(322.)).child(header).child(fields(data));
        row()
            .w_full()
            .h(px(373.))
            .text_size(px(13.))
            .flex_shrink_0()
            .child(config)
            .child(summary)
            .child(self.chart(spec, cx))
    }

    fn chart(&self, spec: &Spec, cx: &mut Context<Self>) -> Div {
        use Metric::*;
        let metric = self.metric;
        let session = self.active.get(&spec.id);
        let service = self.service.stream(spec, self.selected.1);
        let trend = if self.file_lab {
            session.map(|s| s.history.series(metric, spec, self.selected.1))
        } else {
            service.map(|s| s.trend(metric))
        }
        .unwrap_or_default();
        let unit = metric.unit();
        let latest = trend
            .last()
            .map_or_else(|| "—".into(), |(_, y)| format!("{y:.2}{unit}"));
        let color = match metric {
            Dirty | Flush | Writes => 0xbb6316,
            Hit | L1 | L2 => 0x078065,
            _ => BLUE,
        };
        let mut plot = div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center();
        if trend.is_empty() {
            let hint = if !self.file_lab && service.is_none() {
                "等待后台任务的设备计数"
            } else if self.file_lab && session.is_none() {
                "试运行后显示统计曲线"
            } else if matches!(metric, Dirty) && spec.write_slots() == 0 {
                "未启用写缓存"
            } else if matches!(metric, Hit | L1 | L2) {
                "等待读取数据"
            } else {
                "等待首次采样"
            };
            plot = plot.child(div().text_color(rgb(MUTED)).child(hint));
        } else {
            let top = if unit == "%" {
                100.
            } else {
                trend.iter().map(|(_, y)| *y).fold(1.0_f64, f64::max).ceil()
            };
            plot = plot.child(
                LineChart::new(trend)
                    .x(|(seconds, _)| format!("{seconds} 秒前"))
                    .y(|(_, v)| *v)
                    .stroke(rgb(color))
                    .linear()
                    .dot()
                    .x_tick_count(3)
                    .grid_columns(5)
                    .y_axis(true)
                    .y_tick_count(6)
                    .y_domain(0., top)
                    .y_padding(3., 3.)
                    .y_tick_format(move |v| {
                        if unit == "%" {
                            format!("{v:.0}%")
                        } else {
                            format!("{v:.1}")
                        }
                    })
                    .tooltip_value(move |_, v| format!("{v:.2}{unit}").into())
                    .name(metric.title())
                    .appear(false),
            );
        }
        let select = |(value, label): (Metric, &'static str)| {
            button(label, value == metric)
                .h(px(26.))
                .px(px(3.))
                .flex_1()
                .text_size(px(12.))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.metric = value;
                    cx.notify();
                }))
                .test_support()
        };
        frame()
            .flex_1()
            .min_w_0()
            .child(
                row()
                    .h(px(25.))
                    .child(
                        div()
                            .flex_1()
                            .text_color(rgb(BLUE))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(metric.title()),
                    )
                    .child(
                        div()
                            .text_size(px(16.))
                            .text_color(rgb(color))
                            .child(latest),
                    ),
            )
            .child(plot)
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .text_size(px(12.))
                    .child("约每秒采样 · 最近 60 个样本"),
            )
            .child(
                row().gap(px(4.)).children(
                    [
                        (Hit, "总命中"),
                        (L1, "L1"),
                        (L2, "L2"),
                        (Dirty, "脏块"),
                        (Bypass, "旁路"),
                        if self.file_lab {
                            (Iops, "IOPS")
                        } else {
                            (Source, "回源")
                        },
                    ]
                    .into_iter()
                    .filter(|(m, _)| !self.file_lab || !matches!(m, Bypass | Completed))
                    .map(select),
                ),
            )
            .child(
                row().gap(px(4.)).children(
                    [
                        (Reads, "读取"),
                        (Writes, "写入"),
                        (Flush, "回刷"),
                        (Completed, "完成写"),
                        (Fill, "L2 回填"),
                    ]
                    .into_iter()
                    .filter(|(m, _)| !self.file_lab || !matches!(m, Bypass | Completed))
                    .map(select),
                ),
            )
    }
}

fn delay_enabled(spec: &Spec, volume: Option<usize>) -> bool {
    match volume {
        Some(_) => spec.enabled(volume)[2],
        None => (0..spec.sources.len()).any(|v| spec.enabled(Some(v))[2]),
    }
}

fn scope(snap: Option<&Snapshot>, volume: Option<usize>) -> &[Stats] {
    let stats = snap.map_or(&[][..], |s| s.stats.as_slice());
    match volume {
        Some(i) => stats.get(i..=i).unwrap_or_default(),
        None => stats,
    }
}

fn state(snap: Option<&Snapshot>, volume: Option<usize>) -> &'static str {
    if snap.is_none() {
        return "未运行";
    }
    if snap.is_some_and(|s| !s.error.is_empty()) {
        return "异常";
    }
    let stats = scope(snap, volume);
    let Some(first) = stats.first() else {
        return "准备中";
    };
    if stats.iter().any(|s| s.mode != first.mode) {
        return "部分启用";
    }
    match first.mode {
        Mode::Paused => "已暂停",
        Mode::Frozen => "已冻结",
        Mode::Active => "运行中",
    }
}

fn capacity(mib: u64) -> String {
    if mib == 0 {
        "关闭".into()
    } else if mib >= 1024 {
        format!("{:.2} GiB", mib as f64 / 1024.)
    } else {
        format!("{mib} MiB")
    }
}
const WIDTHS: [f32; 4] = [110., 122., 122., 100.];
fn cell(text: String, width: f32) -> Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .pr(px(18.))
        .text_right()
        .truncate()
        .child(text)
}

fn frame() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .h_full()
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(0xffffff))
        .rounded(px(6.))
        .p(px(11.))
}

fn card(title: String) -> Div {
    frame().child(
        div()
            .h(px(25.))
            .flex()
            .items_center()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .text_color(rgb(BLUE))
            .child(title),
    )
}

fn fields(rows: Vec<(&'static str, String)>) -> Div {
    div().children(rows.into_iter().map(|(label, value)| {
        row()
            .h(px(21.))
            .border_b_1()
            .border_color(rgb(0xf0f2f5))
            .child(
                div()
                    .w(px(94.))
                    .whitespace_nowrap()
                    .text_color(rgb(MUTED))
                    .child(label),
            )
            .child(
                div()
                    .id(label)
                    .flex_1()
                    .truncate()
                    .child(value.clone())
                    .tooltip(move |w, cx| Tooltip::new(value.clone()).build(w, cx))
                    .test_support(),
            )
    }))
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(session) = &self.kernel {
            return session.view(self, cx).into_any_element();
        }
        let target = self.selected;
        let group = self.groups.iter().find(|g| g.id == target.0);
        let active = self.active.get(&target.0);
        let tab = |label: &'static str, file: bool| {
            button(label, self.file_lab == file)
                .px(px(8.))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.file_lab == file || v.focus_editor(cx) {
                        return;
                    }
                    v.file_lab = file;
                    v.metric = Metric::Hit;
                    if !v.load_error {
                        v.message.clear();
                    }
                    if file {
                        for spec in v.groups.iter().filter(|s| s.any_prefetch()) {
                            v.active
                                .entry(spec.id)
                                .or_insert_with(|| Session::start(spec.clone()));
                        }
                    }
                    cx.notify();
                }))
                .test_support()
        };
        let mut tools = row()
            .gap(px(6.))
            .h(px(60.))
            .px(px(18.))
            .bg(rgb(0xffffff))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(tab("卷缓存", false))
            .child(tab("文件实验", true));
        let control = |label: &'static str, op: Op, cx: &mut Context<Self>| {
            button(label, matches!(op, Op::Run))
                .px(px(8.))
                .on_click(cx.listener(move |v, _, _, cx| v.execute(target, op, cx)))
                .test_support()
        };
        if let Some(id) = self.confirm {
            tools = tools
                .child(
                    div()
                        .flex_1()
                        .text_color(rgb(0xb42c30))
                        .child(format!("刷回并删除整个缓存任务 #{id} 及其配置？")),
                )
                .child(
                    button("确认删除", false).on_click(cx.listener(move |v, _, _, cx| {
                        v.message = v
                            .replace(id, None)
                            .map_or_else(|e| e, |_| "任务已删除".into());
                        cx.notify();
                    })),
                )
                .child(button("取消", false).on_click(cx.listener(|v, _, _, cx| {
                    v.confirm = None;
                    cx.notify();
                })));
        } else {
            tools = tools.child(control("新建任务", Op::New, cx)).child(
                button("导入配置", false)
                    .when(self.load_error, |b| b.opacity(0.5).cursor_default())
                    .when(!self.load_error, |b| {
                        b.on_click(cx.listener(|v, _, w, cx| v.import(w, cx)))
                    }),
            );
            if group.is_some() && !self.service.active(target.0) {
                tools = tools
                    .child(control("添加逻辑卷", Op::Add, cx))
                    .child(control("配置", Op::Edit, cx));
            }
            if !self.file_lab {
                tools = tools.child(self.service_controls(group, cx));
            } else if group.is_some() {
                tools = tools
                    .child(control("试运行整组", Op::Run, cx))
                    .child(control("立即预取", Op::Warm, cx));
                if active.is_some() {
                    tools = tools.child(control("停止整组", Op::Stop, cx));
                }
            }
            tools = tools.child(div().flex_1()).child(
                button("刷新卷", false)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.volumes = storage::volumes();
                        cx.notify();
                    }))
                    .test_support(),
            );
        }
        let header = row()
            .h(px(35.))
            .flex_shrink_0()
            .gap_0()
            .bg(rgb(0xf3f7fb))
            .border_b_1()
            .border_color(rgb(LINE))
            .text_color(rgb(MUTED))
            .child(div().pl(px(16.)).flex_1().child("名称"))
            .children(
                ["文件系统", "容量", "可用空间", "簇大小"]
                    .into_iter()
                    .zip(WIDTHS)
                    .map(|(t, width)| cell(t.into(), width)),
            )
            .child(cell("状态".into(), 104.));
        let mut tree = div().id("tasks").flex_1().min_h_0().overflow_y_scroll();
        for spec in &self.groups {
            tree = tree.child(self.tree_row(spec, None, cx));
            if !self.collapsed.contains(&spec.id) {
                for i in 0..spec.sources.len() {
                    tree = tree.child(self.tree_row(spec, Some(i), cx));
                }
            }
        }
        if self.groups.is_empty() {
            tree = tree.child(div().p(px(36.)).text_color(rgb(MUTED)).child(
                if !self.file_lab && !self.service.connected {
                    "首次使用请点击左下角的“安装服务”，再新建缓存任务。"
                } else {
                    "新建缓存任务，选择一个或多个逻辑卷。"
                },
            ));
        }
        let mut message = self.message.clone();
        let mut warning = self.load_error || message.contains("失败");
        if !self.file_lab {
            if !self.service.message.is_empty() {
                message = self.service.message.clone();
                warning = true;
            } else if message.is_empty() {
                message = if !self.service.connected {
                    "首次使用请安装服务，已有服务可直接连接"
                } else if group.is_some_and(|s| {
                    s.sources
                        .iter()
                        .any(|root| !s.volume_ids.contains_key(root))
                }) {
                    "请重新保存任务以绑定卷标识"
                } else {
                    "已启动的卷缓存任务在关闭界面后继续运行"
                }
                .into();
            }
        } else if let Some(s) = active.map(|s| &s.snapshot) {
            if !s.error.is_empty() {
                message = s.error.clone();
                warning = true;
            } else if message.is_empty() {
                message = s.message.clone();
            }
        }
        if message.is_empty() {
            message = "右键任务或逻辑卷可管理缓存".into();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Microsoft YaHei UI")
            .text_size(px(14.))
            .text_color(rgb(0x182638))
            .bg(rgb(0xf3f6fa))
            .child(tools)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .mx(px(16.))
                    .my(px(14.))
                    .gap(px(14.))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .bg(rgb(0xffffff))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(LINE))
                            .overflow_hidden()
                            .child(header)
                            .child(tree),
                    )
                    .children(group.map(|g| {
                        if self.file_lab {
                            self.details(g, cx)
                        } else {
                            self.service_details(g, cx)
                        }
                    })),
            )
            .child(
                row()
                    .px(px(18.))
                    .h(px(37.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(0xffffff))
                    .text_size(px(13.))
                    .child(icon("info", BLUE))
                    .child(if self.file_lab {
                        "隔离文件实验"
                    } else {
                        if group.is_some_and(|s| delay_enabled(s, target.1)) {
                            "卷缓存 · 易失性延时写"
                        } else {
                            "卷缓存 · 写穿"
                        }
                    })
                    .child(
                        button("内核实验", false)
                            .h(px(26.))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.kernel = Some(crate::kernel::Telemetry::load());
                                v.message.clear();
                                cx.notify();
                            }))
                            .test_support(),
                    )
                    .when(
                        !self.file_lab && (!self.service.connected || self.service.local()),
                        |bar| {
                            let remove = self.service.local();
                            let enabled = self.service.idle();
                            bar.child(
                                button(
                                    if remove {
                                        "卸载服务"
                                    } else {
                                        "安装服务"
                                    },
                                    !remove,
                                )
                                .h(px(26.))
                                .when(!enabled, |b| b.opacity(0.5).cursor_default())
                                .when(enabled, |b| {
                                    b.on_click(cx.listener(move |v, _, w, cx| {
                                        v.manage_service(
                                            if remove { "remove" } else { "install" },
                                            String::new(),
                                            w,
                                            cx,
                                        );
                                    }))
                                })
                                .test_support(),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_right()
                            .truncate()
                            .text_color(rgb(if warning { 0xb42c30 } else { MUTED }))
                            .id("status-message")
                            .child(message.clone())
                            .tooltip(move |w, cx| Tooltip::new(message.clone()).build(w, cx)),
                    ),
            )
            .into_any_element()
    }
}

#[test]
fn import_creates_a_validated_copy_without_login_side_effects() {
    let mut spec = Spec {
        id: 1,
        sources: vec![drives()[0].clone()],
        block: 64,
        ram: 2,
        login: true,
        prefetch: true,
        ..Spec::default()
    };
    let mut bytes = b"\xef\xbb\xbf".to_vec();
    bytes.extend(serde_json::to_vec(&spec).unwrap());
    let copy = imported_spec(bytes.as_slice(), 9).unwrap();
    assert_eq!(copy.id, 9);
    assert!(!copy.login && copy.prefetch);
    spec.block = 0;
    assert!(imported_spec(serde_json::to_vec(&spec).unwrap().as_slice(), 9).is_err());
    assert!(imported_spec(b"{}".as_slice(), 9).is_err());
}

#[gpui_kit::test]
fn compact_statistics_fit_switch_and_copy(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{base::Root, point, test::TestWindowExt};
    cx.update(gpui_kit::init);
    let mut owner = None;
    let (_handle, cx) = cx.add_window_view(|w, cx| {
        let mut spec = Spec {
            id: 1,
            sources: vec![r"C:\".into(), r"D:\".into()],
            block: 64,
            ram: 512,
            override_seconds: 12,
            ..Spec::default()
        };
        spec.overrides.entry(r"D:\".into()).or_default().delay = Some(true);
        let view = cx.new(|cx| Dashboard::new(w, cx, Ok(vec![spec])));
        view.update(cx, |v, cx| {
            v.file_lab = true;
            v.select((1, Some(1)), cx)
        });
        owner = Some(view.clone());
        Root::new(view, w, cx)
    });
    let owner = owner.unwrap();
    cx.simulate_resize(size(px(940.), px(630.)));
    cx.run_until_parked();
    for label in ["IOPS", "复制统计"] {
        let pos = cx.update(|window, cx| {
            window.render_frame(cx);
            for id in ["刷新卷", "统计开始时间", "L2 回填", "额外内存开销"] {
                let bounds = window.find(id).bounds();
                assert!(bounds.right() <= px(940.), "{id} {bounds:?}");
                assert!(bounds.bottom() <= px(630.), "{id} {bounds:?}");
            }
            assert!(
                window.find("统计开始时间").bounds().bottom()
                    < window.find("内核实验").bounds().top()
            );
            window.find(label).bounds().origin + point(px(8.), px(10.))
        });
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
    }
    cx.update(|_, cx| assert!(owner.read(cx).metric == Metric::Iops));
    let copied = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(copied.contains("延时写入\t12 秒"));
    assert!(copied.contains("读取总计\t—"));
}

#[gpui_kit::test]
fn cancel_install_from_empty_dashboard(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{base::Root, point, test::TestWindowExt};
    cx.update(gpui_kit::init);
    let mut owner = None;
    let (_handle, cx) = cx.add_window_view(|w, cx| {
        let view = cx.new(|cx| Dashboard::new(w, cx, Ok(vec![])));
        owner = Some(view.clone());
        Root::new(view, w, cx)
    });
    let owner = owner.unwrap();
    cx.simulate_resize(size(px(940.), px(630.)));
    cx.run_until_parked();
    let pos = cx.update(|w, cx| {
        w.render_frame(cx);
        w.find("安装服务").bounds().origin + point(px(8.), px(8.))
    });
    cx.simulate_click(pos, Default::default());
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("取消");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let view = owner.read(cx);
        assert!(!view.service.connected && view.service.idle());
        assert!(view.service.message.is_empty() && view.groups.is_empty());
    });
}

#[gpui_kit::test]
fn service_editor_saves_once_and_cancel_preserves_task(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{VisualTestContext, base::Root, test::TestWindowExt};
    let dir = storage::data_dir();
    fs::create_dir(&dir).unwrap();
    cx.update(gpui_kit::init);
    let mut owner = None;
    let (_handle, cx) = cx.add_window_view(|w, cx| {
        let view = cx.new(|cx| Dashboard::new(w, cx, Ok(vec![])));
        owner = Some(view.clone());
        Root::new(view, w, cx)
    });
    let owner = owner.unwrap();
    cx.simulate_resize(size(px(940.), px(630.)));
    let drive = drives()
        .into_iter()
        .find(|d| storage::volume_id(d).is_some())
        .unwrap();
    for (op, finish) in [("新建任务", "确定"), ("配置", "取消")] {
        cx.update(|w, cx| {
            w.render_frame(cx);
            w.click(op, cx);
        });
        cx.run_until_parked();
        let handle = cx.update(|w, cx| {
            w.render_frame(cx);
            w.click("新建任务", cx);
            w.click("文件实验", cx);
            owner.read(cx).editor.unwrap()
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(cx.windows().len(), 2);
            assert!(!owner.read(cx).file_lab);
        });
        let mut editor = VisualTestContext::from_window(handle, cx);
        editor.simulate_resize(size(px(940.), px(570.)));
        editor.update(|w, cx| {
            w.render_frame(cx);
            w.click(drive[..2].to_owned(), cx);
            w.click("启用延时写入", cx);
            w.click("延时写入高级设置", cx);
            w.render_frame(cx);
            w.click("均衡", cx);
            w.click("一级缓存独立读写空间", cx);
            w.click(finish, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(cx.windows().len(), 1);
            let view = owner.read(cx);
            assert!(view.editor.is_none());
            assert_eq!(view.selected, (1, None));
            assert_eq!(view.groups, storage::load().unwrap());
            assert_eq!(view.groups[0].sources, std::slice::from_ref(&drive));
            assert_eq!(view.groups[0].ram, 128);
            assert_eq!(view.groups[0].seconds, 10);
            assert_eq!(view.groups[0].ram_read, Some(50));
            assert_eq!(view.groups[0].mode, WriteMode::Balanced);
        });
    }
    fs::remove_file(dir.join("groups.json")).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[gpui_kit::test]
fn open_volume_menu_and_create_editor(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{MouseButton, base::Root, point, test::TestWindowExt};
    cx.update(gpui_kit::init);
    let mut owner = None;
    let (handle, cx) = cx.add_window_view(|w, cx| {
        let tasks = vec![
            Spec {
                id: 1,
                sources: vec![r"C:\".into(), r"D:\".into()],
                block: 64,
                ram: 1,
                ..Spec::default()
            },
            Spec {
                id: 2,
                sources: vec![r"D:\".into()],
                block: 4,
                ram: 1,
                ..Spec::default()
            },
        ];
        let view = cx.new(|cx| Dashboard::new(w, cx, Ok(tasks)));
        view.update(cx, |v, _| v.file_lab = true);
        owner = Some(view.clone());
        Root::new(view, w, cx)
    });
    let owner = owner.unwrap();
    cx.update(|window, cx| window.render_frame(cx));
    let point = |x, y| point(px(x), px(y));
    let target = point(180., 204.);
    cx.simulate_mouse_down(target, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(target, MouseButton::Right, Default::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.render_frame(cx);
        assert_eq!(owner.read(cx).selected, (1, Some(1)));
        assert!(window.find("popup-menu").bounds().size.height > px(220.));
    });
    let pos = cx.update(|window, _| window.find("popup-menu").bounds().origin + point(48., 18.));
    cx.simulate_click(pos, Default::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.render_frame(cx);
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(owner.read(cx).groups.len(), 2);
        assert!(window.find("刷新卷").bounds().size.width > px(0.));
        let child = owner.read(cx).editor.unwrap();
        child
            .update(cx, |_, window, cx| {
                let root = window.root::<Root>().unwrap().unwrap();
                let config = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Config>()
                    .ok()
                    .unwrap();
                assert_eq!(config.read(cx).spec.id, 3);
                assert_eq!(config.read(cx).spec.seconds, 0);
                window.remove_window();
            })
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(owner.read(cx).editor.is_none());
        assert_eq!(cx.windows().len(), 1);
    });
    cx.simulate_mouse_down(target, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(target, MouseButton::Right, Default::default());
    cx.run_until_parked();
    let pos = cx.update(|window, cx| {
        window.render_frame(cx);
        let menu = window.find("popup-menu").bounds();
        menu.origin + point(48., f32::from(menu.size.height) - 44.)
    });
    cx.simulate_click(pos, Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(cx.windows().len(), 2);
        let child = owner.read(cx).editor.unwrap();
        child
            .update(cx, |_, window, cx| {
                let root = window.root::<Root>().unwrap().unwrap();
                let config = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Config>()
                    .ok()
                    .unwrap();
                assert_eq!(config.read(cx).spec, owner.read(cx).groups[0]);
            })
            .unwrap();
    });
    drop(handle);
}

#[gpui_kit::test]
fn kernel_panel_opens_and_returns(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{base::Root, point, test::TestWindowExt};
    cx.update(gpui_kit::init);
    let mut owner = None;
    let (_handle, cx) = cx.add_window_view(|w, cx| {
        let view = cx.new(|cx| Dashboard::new(w, cx, Ok(vec![])));
        owner = Some(view.clone());
        Root::new(view, w, cx)
    });
    let owner = owner.unwrap();
    let open = cx.update(|window, cx| {
        window.render_frame(cx);
        window.find("内核实验").bounds().origin + point(px(18.), px(12.))
    });
    cx.simulate_click(open, Default::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.render_frame(cx);
        assert!(owner.read(cx).kernel.is_some());
    });
    cx.simulate_click(point(px(55.), px(30.)), Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(owner.read(cx).kernel.is_none()));
}
