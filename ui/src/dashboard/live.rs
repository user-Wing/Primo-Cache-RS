use super::*;
use crate::kernel::service::allocation;

fn bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1 << 20 {
        format!("{:.2} KiB", n as f64 / 1024.)
    } else if n < 1 << 30 {
        format!("{:.2} MiB", n as f64 / 1048576.)
    } else {
        format!("{:.2} GiB", n as f64 / 1073741824.)
    }
}

impl Dashboard {
    pub(super) fn service_details(&self, spec: &Spec, cx: &mut Context<Self>) -> Div {
        let volume = self.selected.1;
        let service = &self.service;
        let stream = service.stream(spec, volume);
        let values = stream.map(|s| s.latest());
        let c = values.unwrap_or_default();
        let state = service.state(spec, volume);
        let plan = allocation(spec);
        let planned = plan.as_ref().ok().map(|shares| match volume {
            Some(i) => shares[i],
            None => shares.iter().fold((0, 0), |(r, d), (a, b)| (r + a, d + b)),
        });
        let title = if let Some(i) = volume {
            format!("后台任务 #{}　/　{}", spec.id, spec.sources[i])
        } else {
            format!("后台任务 #{}　/　整组", spec.id)
        };
        let planned_size = |tier| {
            planned.map_or_else(
                || "—".into(),
                |(ram, ssd)| capacity(if tier { ram } else { ssd }),
            )
        };
        let measured = |i: usize| {
            if values.is_none() {
                "—".into()
            } else {
                capacity(c[i] >> 20)
            }
        };
        let guid = volume
            .and_then(|i| spec.volume_ids.get(&spec.sources[i]))
            .cloned();
        let config = vec![
            ("状态", state.into()),
            ("读缓存粒度", "4 KiB".into()),
            ("L1 计划分配", planned_size(true)),
            ("L1 实际容量", measured(4)),
            ("L2 计划分配", planned_size(false)),
            ("L2 实际容量", measured(0)),
            (
                "L2 设备故障",
                values.map_or_else(|| "—".into(), |_| format!("{} 个卷", c[6])),
            ),
            (
                "持久化 L2",
                values.map_or_else(|| "—".into(), |_| format!("{} 个卷", c[14])),
            ),
            ("写入策略", "直接下传".into()),
            ("缓写 / 预取", "服务不支持".into()),
            (
                "目标标识",
                guid.unwrap_or_else(|| {
                    if volume.is_some() {
                        "未绑定".into()
                    } else {
                        format!("{} 个卷", spec.sources.len())
                    }
                }),
            ),
            (
                "计划缓存卷",
                if planned.is_some_and(|(_, d)| d > 0) {
                    spec.directory.get(..3).unwrap_or("—").into()
                } else {
                    "—".into()
                },
            ),
        ];
        let ratio = |n| {
            if c[7] == 0 {
                bytes(n)
            } else {
                format!("{}  ({:.2}%)", bytes(n), 100. * n as f64 / c[7] as f64)
            }
        };
        let mut data = vec![
            ("请求读取", bytes(c[7])),
            ("读取缓存", ratio(c[8].saturating_add(c[9]))),
            ("读取 L1", ratio(c[8])),
            ("读取 L2", ratio(c[9])),
            ("旁路读取", ratio(c[10])),
            ("读回填 L2", bytes(c[13])),
            ("核对复用 L2", bytes(c[15])),
            ("请求写入", bytes(c[11])),
            ("下层完成写入", bytes(c[12])),
            ("L1 命中次数", c[5].to_string()),
            ("L2 命中次数", c[1].to_string()),
            ("回源次数", c[2].to_string()),
            ("旁路次数", c[3].to_string()),
        ];
        if stream.is_none() {
            for (_, value) in &mut data {
                *value = "—".into();
            }
        }
        data.push((
            "计数起点",
            stream
                .map_or("—", |s| {
                    if s.reset {
                        "手动重置"
                    } else {
                        "设备启动"
                    }
                })
                .into(),
        ));
        let note = if let Err(error) = plan {
            error
        } else if state == "绑定不符" {
            "卷标识不符，请在内核实验核对后台绑定".into()
        } else if state == "设备不可用" {
            "缺少设备计数，暂停显示相关统计".into()
        } else if state == "L2 故障" {
            "L2 已降级，请排查设备后重启任务".into()
        } else {
            "各层读空间按启用卷数分配，写入直通".into()
        };
        self.summary(
            spec,
            Summary {
                title,
                config,
                data,
                note,
                reset: stream.is_some(),
            },
            cx,
        )
    }

    pub(super) fn service_controls(&self, spec: Option<&Spec>, cx: &mut Context<Self>) -> Div {
        let service = &self.service;
        let label = if service.connected {
            "刷新服务"
        } else if service.busy() {
            "连接中"
        } else {
            "连接服务"
        };
        let mut bar = row().gap(px(6.)).child(
            button(label, false)
                .px(px(9.))
                .on_click(cx.listener(|v, _, _, cx| {
                    v.refresh_service(cx);
                }))
                .test_support(),
        );
        if let Some(spec) = spec {
            let id = spec.id;
            let running = service.active(id);
            let can_toggle = service.connected
                && !service.busy()
                && if running {
                    service.matches(spec)
                } else {
                    allocation(spec).is_ok()
                        && spec.sources.iter().all(|d| spec.volume_ids.contains_key(d))
                };
            let hint = if !service.connected {
                "请先连接后台服务"
            } else if running {
                "停止本任务的全部后台读缓存"
            } else {
                "逐卷应用读缓存设置。首次使用旧任务请先重新保存卷标识"
            };
            bar = bar.child(
                button(
                    if running {
                        "停止后台任务"
                    } else {
                        "启动后台任务"
                    },
                    can_toggle && !running,
                )
                .px(px(9.))
                .when(!can_toggle, |b| b.opacity(0.5).cursor_default())
                .when(can_toggle, |b| {
                    b.on_click(
                        cx.listener(move |v, _, window, cx| v.toggle_service(id, window, cx)),
                    )
                })
                .tooltip(move |w, cx| Tooltip::new(hint).build(w, cx))
                .test_support(),
            );
        }
        bar
    }
}
