//! Live monitor of the host over the terminal: CPU, memory, disk, load and
//! network, read over SSH every few seconds by the terminal's own connection
//! or by the server for its sessions. Nothing is installed on the host.
//!
//! As with the latency, a hidden tab does not read: the strip marks itself as
//! seen when it renders. After errors it reads less often, and it stops on
//! the ones that time does not fix (no permission, closed connection).


use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, Div, Hsla, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, Task, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme, Sizable, StyledExt, h_flex, v_flex};
use termoak_ssh::HostMetrics;

use super::{TermKind, TerminalView};
use crate::ops_model::{self as model, OpsError};
use crate::ui::{self, IconName};
use crate::views::ops::{HostOpsPanel, OpsContext, OpsSource, call};

/// Feature of `/api/v1/info` of the servers with a monitor and operations.
const FEATURE: &str = "ops";

#[derive(Default)]
pub(super) struct Monitor {
    pub open: bool,
    expanded: bool,
    metrics: Option<HostMetrics>,
    /// Bytes per second received and sent.
    net: Option<(f64, f64)>,
    error: Option<String>,
    /// Painted since the last reading.
    seen: bool,
    /// Reads while it exists.
    task: Option<Task<()>>,
}

impl Monitor {
    /// The connection ended: what is on screen stays, marked as old.
    pub fn pause(&mut self) {
        self.task = None;
    }

    fn apply(&mut self, m: HostMetrics) {
        let before = self.metrics.as_ref().and_then(model::net_counters);
        self.net = before
            .zip(model::net_counters(&m))
            .and_then(|(a, b)| model::net_rate(a, b));
        self.metrics = Some(m);
        self.error = None;
    }
}

impl TerminalView {
    /// Where the monitor and the operations of this terminal run: its own SSH
    /// connection, or the server for its sessions if it can (0.8).
    pub(super) fn ops_source(&self, cx: &App) -> Option<OpsSource> {
        if let Some(conn) = self.ssh_connection() {
            return Some(OpsSource::Direct(conn));
        }
        let TermKind::Server {
            host_id: Some(host_id),
            account,
            ..
        } = &self.kind
        else {
            return None;
        };
        let app = self.app.read(cx);
        let id = account.or_else(|| app.account_of_host(*host_id))?;
        app.account(id)
            .filter(|a| a.info.features[FEATURE].is_object())?;
        Some(OpsSource::Server {
            api: app.api_of(Some(id))?,
            host_id: *host_id,
        })
    }

    /// Connected (again): the monitor and the panel go on with the new
    /// connection.
    pub(super) fn resume_ops(&mut self, cx: &mut Context<Self>) {
        let source = self.ops_source(cx);
        if self.monitor.open && self.monitor.task.is_none() {
            self.read_metrics(cx);
        }
        if let (Some(panel), Some(source)) = (self.ops_panel.clone(), source) {
            panel.update(cx, |p, cx| p.set_source(source, cx));
        }
    }

    pub(super) fn toggle_monitor(&mut self, cx: &mut Context<Self>) {
        if self.monitor.open {
            self.monitor = Monitor::default();
        } else if self.ops_source(cx).is_some() {
            self.monitor.open = true;
            self.read_metrics(cx);
        }
        cx.notify();
    }

    fn read_metrics(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.ops_source(cx) else {
            return;
        };
        self.monitor.seen = true;
        self.monitor.task = Some(cx.spawn(async move |this, cx| {
            let mut failures = 0;
            loop {
                let Ok(seen) = this.update(cx, |t, cx| {
                    // Painted again as soon as its tab is on the screen.
                    cx.notify();
                    std::mem::take(&mut t.monitor.seen)
                }) else {
                    return;
                };
                if seen {
                    let source = source.clone();
                    let Ok(read) = this.update(cx, |_, cx| {
                        call(cx, async move { source.metrics().await })
                    }) else {
                        return;
                    };
                    let res = read.await;
                    failures = if res.is_ok() { 0 } else { failures + 1 };
                    let more = this.update(cx, |t, cx| t.on_metrics(res, cx));
                    if !more.unwrap_or(false) {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(model::poll_delay(failures))
                    .await;
            }
        }));
    }

    /// Shows a reading. Returns whether to go on.
    fn on_metrics(&mut self, res: Result<HostMetrics, OpsError>, cx: &mut Context<Self>) -> bool {
        cx.notify();
        match res {
            Ok(m) => self.monitor.apply(m),
            Err(e) => {
                self.monitor.error = Some(e.message);
                return !e.is_final;
            }
        }
        true
    }

    pub(super) fn toggle_ops(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.ops_panel.take().is_some() {
            cx.notify();
            return;
        }
        let Some(source) = self.ops_source(cx) else {
            return;
        };
        let (writer, closer) = (cx.entity().downgrade(), cx.entity().downgrade());
        let ctx = OpsContext {
            source,
            host: self.label(cx),
            file: None,
            on_command: Some(std::rc::Rc::new(move |command, window, cx| {
                writer
                    .update(cx, |t, cx| {
                        if !t.writable() {
                            return false;
                        }
                        // Without Enter: whoever uses the terminal runs it.
                        t.write_input(command.into_bytes(), cx);
                        t.focus.focus(window, cx);
                        true
                    })
                    .unwrap_or(false)
            })),
            on_close: std::rc::Rc::new(move |_, cx| {
                let _ = closer.update(cx, |t, cx| {
                    t.ops_panel = None;
                    cx.notify();
                });
            }),
        };
        let app = self.app.clone();
        self.ops_panel = Some(cx.new(|cx| HostOpsPanel::new(app, ctx, window, cx)));
        cx.notify();
    }

    pub(super) fn render_monitor(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.monitor.open {
            return None;
        }
        self.monitor.seen = true;
        let theme = cx.theme();
        let bar = |bg: Hsla| {
            h_flex()
                .px_3()
                .py_1()
                .gap_3()
                .items_center()
                .flex_wrap()
                .border_b_1()
                .border_color(theme.border)
                .bg(bg)
                .text_xs()
        };
        let close = Button::new("mon-close")
            .xsmall()
            .ghost()
            .icon(ui::icon(IconName::X))
            .tooltip(t!("ops.monitor.close"))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_monitor(cx)));
        let Some(m) = &self.monitor.metrics else {
            let (text, color) = match &self.monitor.error {
                Some(e) => (e.clone(), theme.danger),
                None => (
                    t!("ops.monitor.loading").to_string(),
                    theme.muted_foreground,
                ),
            };
            return Some(
                bar(theme.tab_bar)
                    .child(div().flex_1().min_w_0().text_color(color).child(text))
                    .child(close)
                    .into_any_element(),
            );
        };
        let faint = |text: String| div().text_color(theme.muted_foreground).child(text);
        let level = |percent: f64| {
            if percent > 85. {
                theme.danger
            } else if percent > 65. {
                theme.warning
            } else {
                theme.success
            }
        };
        let dash = |name: &str| (format!("{name} —"), theme.muted_foreground);
        let cpu = match m.cpu_percent.map(f64::from) {
            Some(c) => (format!("CPU {c:.0}%"), level(c)),
            None => dash("CPU"),
        };
        let ram = match (m.mem_used_bytes, m.mem_total_bytes) {
            (Some(used), Some(total)) if total > 0 => (
                format!(
                    "RAM {} / {}",
                    ui::format_bytes(used),
                    ui::format_bytes(total)
                ),
                level(used as f64 * 100. / total as f64),
            ),
            _ => dash("RAM"),
        };
        let root = m.disks.iter().find(|d| d.mount == "/");
        let disk = match root.or(m.disks.first()) {
            Some(d) => (
                format!("{} {:.0}%", d.mount, d.used_percent),
                level(f64::from(d.used_percent)),
            ),
            None => dash(&t!("ops.monitor.disk")),
        };
        // Without an answer, the numbers on screen are old.
        let stale = self.monitor.error.clone().or_else(|| {
            self.monitor
                .task
                .is_none()
                .then(|| t!("ops.connection_closed").to_string())
        });
        let strip = bar(theme.tab_bar)
            .children([cpu, ram, disk].map(|(text, color)| {
                let color = if stale.is_some() {
                    theme.muted_foreground
                } else {
                    color
                };
                ui::pill(text, color)
            }))
            .when_some(m.load_1, |this, l| {
                this.child(
                    faint(t!("ops.monitor.load", value = format!("{l:.2}")).to_string())
                        .id("mon-load")
                        .tooltip(|window, cx| {
                            Tooltip::new(t!("ops.monitor.load_title")).build(window, cx)
                        }),
                )
            })
            .when_some(m.uptime_secs, |this, s| {
                let time = model::format_uptime(s);
                this.child(faint(t!("ops.monitor.uptime", time = time).to_string()))
            })
            .when_some(self.monitor.net, |this, (rx, tx)| {
                this.child(faint(format!(
                    "↓ {}/s  ↑ {}/s",
                    ui::format_bytes(rx as u64),
                    ui::format_bytes(tx as u64)
                )))
            })
            .when_some(stale, |this, why| {
                this.child(
                    div()
                        .id("mon-stale")
                        .text_color(theme.warning)
                        .child(t!("ops.monitor.stale"))
                        .tooltip(move |window, cx| Tooltip::new(why.clone()).build(window, cx)),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("mon-expand")
                    .xsmall()
                    .ghost()
                    .label(if self.monitor.expanded {
                        t!("ops.monitor.less")
                    } else {
                        t!("ops.monitor.details")
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.monitor.expanded = !this.monitor.expanded;
                        cx.notify();
                    })),
            )
            .child(close);
        let column = |title: gpui::SharedString, rows: Vec<Div>| {
            v_flex()
                .gap_1()
                .min_w(px(220.))
                .child(div().font_semibold().child(title))
                .children(rows)
        };
        let detail = self.monitor.expanded.then(|| {
            let disks = m
                .disks
                .iter()
                .map(|d| {
                    faint(format!(
                        "{} · {} / {} ({:.0}%)",
                        d.mount,
                        ui::format_bytes(d.used_bytes),
                        ui::format_bytes(d.total_bytes),
                        d.used_percent
                    ))
                })
                .collect();
            let processes = m
                .top_processes
                .iter()
                .take(6)
                .map(|p| {
                    faint(format!(
                        "CPU {:.1}% · RAM {:.1}% · {}",
                        p.cpu_percent,
                        p.mem_percent,
                        t!(
                            "ops.monitor.process",
                            name = p.command,
                            user = p.user,
                            pid = p.pid
                        )
                    ))
                })
                .collect();
            bar(theme.sidebar)
                .items_start()
                .gap_4()
                .child(column(t!("ops.monitor.disks"), disks))
                .child(column(t!("ops.monitor.top_processes"), processes))
        });
        Some(v_flex().child(strip).children(detail).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(ms: i64, rx: u64, tx: u64) -> HostMetrics {
        serde_json::from_value(serde_json::json!({
            "collected_at_ms": ms, "hostname": "web-1", "os": "Linux", "net_rx_bytes": rx, "net_tx_bytes": tx,
            "disks": [], "top_processes": [],
        }))
        .unwrap()
    }

    #[test]
    fn the_network_needs_two_readings() {
        let mut m = Monitor::default();
        m.apply(reading(1_000, 1_000, 500));
        assert_eq!(m.net, None);
        m.apply(reading(6_000, 11_000, 500));
        assert_eq!(m.net, Some((2_000., 0.)));
        // The host restarted.
        m.apply(reading(11_000, 100, 0));
        assert_eq!(m.net, None);
        m.error = Some("x".into());
        m.apply(reading(16_000, 100, 0));
        assert_eq!((m.net, m.error), (Some((0., 0.)), None));
    }
}
