//! Agentless live server monitor & Docker / Podman / `systemd` / `tail -f`
//! panel for Desktop terminals (works directly over the open SSH connection
//! without any Termoak server, or via the server API for server sessions).

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Sizable, StyledExt, h_flex, v_flex};
use termoak_client::ApiClient;
use termoak_core::Id;
use termoak_core::model::ForwardKind;
use termoak_ssh::{
    Connection, ContainerAction, ForwardHandle, ForwardSpec, HostMetrics, OpsActionResult,
    OpsLogOutput, OpsSnapshot, ServiceAction, collect_metrics, docker_action, docker_logs,
    list_ops, systemd_action, systemd_logs, tail_file,
};

use crate::runtime;
use crate::ui::{self, IconName};

/// Where agentless metrics & ops commands execute.
#[derive(Clone)]
pub enum OpsSource {
    /// Direct SSH connection held by this desktop terminal (works offline / Device-only).
    Direct(Arc<Connection>),
    /// Server-side pooled SSH connection (for persistent server sessions).
    Server { api: ApiClient, host_id: Id },
}

impl OpsSource {
    pub async fn metrics(&self) -> Result<HostMetrics, String> {
        match self {
            OpsSource::Direct(conn) => collect_metrics(conn).await.map_err(|e| e.to_string()),
            OpsSource::Server { api, host_id } => api
                .get::<HostMetrics>(&format!("/api/v1/hosts/{host_id}/metrics"))
                .await
                .map_err(crate::state::api_error),
        }
    }

    pub async fn ops(&self) -> Result<OpsSnapshot, String> {
        match self {
            OpsSource::Direct(conn) => list_ops(conn).await.map_err(|e| e.to_string()),
            OpsSource::Server { api, host_id } => api
                .get::<OpsSnapshot>(&format!("/api/v1/hosts/{host_id}/ops"))
                .await
                .map_err(crate::state::api_error),
        }
    }

    pub async fn docker_act(
        &self,
        container: &str,
        action: ContainerAction,
    ) -> Result<OpsActionResult, String> {
        match self {
            OpsSource::Direct(conn) => docker_action(conn, container, action)
                .await
                .map_err(|e| e.to_string()),
            OpsSource::Server { api, host_id } => api
                .post::<OpsActionResult>(
                    &format!(
                        "/api/v1/hosts/{host_id}/ops/docker/{container}/{}",
                        action.as_str()
                    ),
                    &serde_json::json!({}),
                )
                .await
                .map_err(crate::state::api_error),
        }
    }

    pub async fn docker_log(&self, container: &str, tail: u32) -> Result<OpsLogOutput, String> {
        match self {
            OpsSource::Direct(conn) => docker_logs(conn, container, tail)
                .await
                .map_err(|e| e.to_string()),
            OpsSource::Server { api, host_id } => api
                .get::<OpsLogOutput>(&format!(
                    "/api/v1/hosts/{host_id}/ops/docker/{container}/logs?tail={tail}"
                ))
                .await
                .map_err(crate::state::api_error),
        }
    }

    pub async fn systemd_act(
        &self,
        unit: &str,
        action: ServiceAction,
        use_sudo: bool,
    ) -> Result<OpsActionResult, String> {
        match self {
            OpsSource::Direct(conn) => systemd_action(conn, unit, action, use_sudo)
                .await
                .map_err(|e| e.to_string()),
            OpsSource::Server { api, host_id } => api
                .post::<OpsActionResult>(
                    &format!(
                        "/api/v1/hosts/{host_id}/ops/systemd/{unit}/{}",
                        action.as_str()
                    ),
                    &serde_json::json!({"sudo": use_sudo}),
                )
                .await
                .map_err(crate::state::api_error),
        }
    }

    pub async fn systemd_log(&self, unit: &str, tail: u32) -> Result<OpsLogOutput, String> {
        match self {
            OpsSource::Direct(conn) => systemd_logs(conn, unit, tail)
                .await
                .map_err(|e| e.to_string()),
            OpsSource::Server { api, host_id } => api
                .get::<OpsLogOutput>(&format!(
                    "/api/v1/hosts/{host_id}/ops/systemd/{unit}/logs?tail={tail}"
                ))
                .await
                .map_err(crate::state::api_error),
        }
    }

    pub async fn tail(&self, path: &str, lines: u32) -> Result<OpsLogOutput, String> {
        match self {
            OpsSource::Direct(conn) => tail_file(conn, path, lines)
                .await
                .map_err(|e| e.to_string()),
            OpsSource::Server { api, host_id } => {
                let encoded = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("path", path)
                    .append_pair("lines", &lines.to_string())
                    .finish();
                api.get::<OpsLogOutput>(&format!("/api/v1/hosts/{host_id}/logs/tail?{encoded}"))
                    .await
                    .map_err(crate::state::api_error)
            }
        }
    }
}

pub fn format_uptime(secs: u64) -> String {
    let d = secs / 86400;
    let h = (secs % 86400) / 3600;
    let m = (secs % 3600) / 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpsTab {
    Ports,
    Docker,
    Systemd,
    Firewall,
    Cron,
    Tail,
}

/// Interactive Ops drawer/panel: listening ports (+ 1-click live SSH tunnel),
/// Docker containers, systemd services, firewall, cron/timers, and live
/// filtered log viewer (`tail -f`).
pub struct HostOpsPanel {
    source: OpsSource,
    tab: OpsTab,
    snapshot: Option<OpsSnapshot>,
    loading: bool,
    error: Option<String>,
    only_failed: bool,
    use_sudo: bool,
    ports_local_only: bool,
    active_forwards: Vec<(u16, String, ForwardHandle)>,
    search: Entity<InputState>,
    log_title: Option<String>,
    log_lines: String,
    log_filter: Entity<InputState>,
    tail_path: Entity<InputState>,
    tail_follow: bool,
    _tail_task: Option<gpui::Task<()>>,
    on_exec: Arc<dyn Fn(String, &mut Window, &mut App) + 'static>,
    on_close: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
    _subs: Vec<gpui::Subscription>,
}

impl HostOpsPanel {
    pub fn new(
        source: OpsSource,
        initial_tail_path: Option<String>,
        on_exec: impl Fn(String, &mut Window, &mut App) + 'static,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("ops.systemd.search")));
        let log_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("ops.logs.filter")));
        let initial_path = initial_tail_path
            .clone()
            .unwrap_or_else(|| "/var/log/syslog".into());
        let tail_path = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("/var/log/nginx/error.log");
            s.set_value(initial_path, window, cx);
            s
        });
        let subs = vec![
            cx.subscribe(&search, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&log_filter, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let tab = if initial_tail_path.is_some() {
            OpsTab::Tail
        } else {
            OpsTab::Ports
        };
        let mut panel = Self {
            source,
            tab,
            snapshot: None,
            loading: false,
            error: None,
            only_failed: false,
            use_sudo: false,
            ports_local_only: false,
            active_forwards: Vec::new(),
            search,
            log_title: None,
            log_lines: String::new(),
            log_filter,
            tail_path,
            tail_follow: false,
            _tail_task: None,
            on_exec: Arc::new(on_exec),
            on_close: Arc::new(on_close),
            _subs: subs,
        };
        if tab == OpsTab::Tail {
            panel.fetch_tail(window, cx);
        } else {
            panel.refresh(window, cx);
        }
        panel
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let src = self.source.clone();
        self.loading = true;
        self.error = None;
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move { src.ops().await },
            |this, res, _, cx| {
                this.loading = false;
                match res {
                    Ok(snap) => this.snapshot = Some(snap),
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
        );
    }

    fn run_docker(
        &mut self,
        container: String,
        action: ContainerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let src = self.source.clone();
        runtime::run_in(
            cx,
            window,
            async move { src.docker_act(&container, action).await },
            |this, res, window, cx| {
                match res {
                    Ok(r) if r.ok => ui::success(window, cx, t!("ops.action.done")),
                    Ok(r) => ui::error(
                        window,
                        cx,
                        if r.stderr.trim().is_empty() {
                            format!("exit {}", r.exit_code)
                        } else {
                            r.stderr
                        },
                    ),
                    Err(e) => ui::error(window, cx, e),
                }
                this.refresh(window, cx);
            },
        );
    }

    fn open_docker_logs(&mut self, container: String, window: &mut Window, cx: &mut Context<Self>) {
        let src = self.source.clone();
        let title = container.clone();
        self.log_title = Some(title.clone());
        self.log_lines = t!("ops.loading").to_string();
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move { src.docker_log(&container, 200).await },
            move |this, res, _, cx| {
                match res {
                    Ok(out) => this.log_lines = out.lines,
                    Err(e) => this.log_lines = e,
                }
                cx.notify();
            },
        );
    }

    fn run_systemd(
        &mut self,
        unit: String,
        action: ServiceAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let src = self.source.clone();
        let use_sudo = self.use_sudo;
        runtime::run_in(
            cx,
            window,
            async move { src.systemd_act(&unit, action, use_sudo).await },
            |this, res, window, cx| {
                match res {
                    Ok(r) if r.ok => ui::success(window, cx, t!("ops.action.done")),
                    Ok(r) => ui::error(
                        window,
                        cx,
                        if r.stderr.trim().is_empty() {
                            format!("exit {}", r.exit_code)
                        } else {
                            r.stderr
                        },
                    ),
                    Err(e) => ui::error(window, cx, e),
                }
                this.refresh(window, cx);
            },
        );
    }

    fn open_systemd_logs(&mut self, unit: String, window: &mut Window, cx: &mut Context<Self>) {
        let src = self.source.clone();
        self.log_title = Some(unit.clone());
        self.log_lines = t!("ops.loading").to_string();
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move { src.systemd_log(&unit, 200).await },
            |this, res, _, cx| {
                match res {
                    Ok(out) => this.log_lines = out.lines,
                    Err(e) => this.log_lines = e,
                }
                cx.notify();
            },
        );
    }

    fn fetch_tail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.tail_path.read(cx).value().trim().to_string();
        if path.is_empty() {
            return;
        }
        let src = self.source.clone();
        self.log_title = Some(path.clone());
        runtime::run_in(
            cx,
            window,
            async move { src.tail(&path, 250).await },
            |this, res, _, cx| {
                match res {
                    Ok(out) => this.log_lines = out.lines,
                    Err(e) => this.log_lines = e,
                }
                cx.notify();
            },
        );
    }

    fn set_tail_follow(&mut self, follow: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.tail_follow = follow;
        self._tail_task = None;
        if follow {
            self.fetch_tail(window, cx);
            let src = self.source.clone();
            self._tail_task = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
                    let path = this
                        .update(cx, |this, cx| {
                            this.tail_follow
                                .then(|| this.tail_path.read(cx).value().trim().to_string())
                        })
                        .ok()
                        .flatten();
                    let Some(path) = path.filter(|p| !p.is_empty()) else {
                        break;
                    };
                    if let Ok(out) = src.tail(&path, 250).await {
                        let alive = this
                            .update(cx, |this, cx| {
                                this.log_lines = out.lines;
                                cx.notify();
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                }
            }));
        }
        cx.notify();
    }

    fn open_quick_tunnel(
        &mut self,
        remote_addr: String,
        remote_port: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dest = if remote_addr == "0.0.0.0" || remote_addr == "::" || remote_addr.is_empty() {
            "127.0.0.1".to_string()
        } else {
            remote_addr
        };
        match &self.source {
            OpsSource::Direct(conn) => {
                let conn = conn.clone();
                let dest_clone = dest.clone();
                runtime::run_in(
                    cx,
                    window,
                    async move {
                        let preferred = ForwardSpec {
                            kind: ForwardKind::Local,
                            bind_address: "127.0.0.1".into(),
                            bind_port: remote_port,
                            dest_host: Some(dest_clone.clone()),
                            dest_port: Some(remote_port),
                        };
                        match conn.start_forward(preferred).await {
                            Ok(h) => Ok(h),
                            Err(_) => conn
                                .start_forward(ForwardSpec {
                                    kind: ForwardKind::Local,
                                    bind_address: "127.0.0.1".into(),
                                    bind_port: 0,
                                    dest_host: Some(dest_clone),
                                    dest_port: Some(remote_port),
                                })
                                .await
                                .map_err(|e| e.to_string()),
                        }
                    },
                    move |this, res, window, cx| match res {
                        Ok(handle) => {
                            let local = format!("127.0.0.1:{}", handle.bound_port);
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(local.clone()));
                            ui::success(
                                window,
                                cx,
                                format!("{} ({local})", t!("ops.ports.tunnel_started")),
                            );
                            this.active_forwards.push((remote_port, dest.clone(), handle));
                            cx.notify();
                        }
                        Err(e) => ui::error(window, cx, e),
                    },
                );
            }
            OpsSource::Server { .. } => {
                let cmd = format!("ssh -L {remote_port}:{dest}:{remote_port} <host>");
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd));
                ui::success(window, cx, t!("ops.ports.tunnel_copied"));
            }
        }
    }

    fn stop_quick_tunnel(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.active_forwards.len() {
            return;
        }
        let (_, _, handle) = self.active_forwards.remove(index);
        runtime::handle(cx).spawn(async move {
            handle.stop().await;
        });
        ui::success(window, cx, t!("ops.ports.tunnel_stopped"));
        cx.notify();
    }

    fn filtered_logs(&self, cx: &App) -> String {
        let q = self.log_filter.read(cx).value().trim().to_lowercase();
        if q.is_empty() {
            return self.log_lines.clone();
        }
        self.log_lines
            .lines()
            .filter(|l| l.to_lowercase().contains(&q))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Render for HostOpsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = match self.tab {
            OpsTab::Ports => self.render_ports(cx),
            OpsTab::Docker => self.render_docker(cx),
            OpsTab::Systemd => self.render_systemd(cx),
            OpsTab::Firewall => self.render_firewall(cx),
            OpsTab::Cron => self.render_cron(cx),
            OpsTab::Tail => self.render_tail(cx),
        };
        let theme_border = cx.theme().border;
        let theme_primary = cx.theme().primary;
        let theme_background = cx.theme().background;
        let theme_sidebar = cx.theme().sidebar;
        let theme_danger = cx.theme().danger;
        let theme_radius = cx.theme().radius;
        let on_close = self.on_close.clone();
        let header = v_flex()
            .px_3()
            .py_2()
            .gap_1p5()
            .border_b_1()
            .border_color(theme_border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(ui::icon(IconName::Layers).size(px(15.)).text_color(theme_primary))
                    .child(div().font_semibold().text_sm().child(t!("ops.short")))
                    .child(div().flex_1())
                    .child(
                        Button::new("ops-refresh")
                            .xsmall()
                            .ghost()
                            .icon(ui::icon(IconName::RefreshCw))
                            .loading(self.loading)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                if this.tab == OpsTab::Tail {
                                    this.fetch_tail(window, cx);
                                } else {
                                    this.refresh(window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("ops-close")
                            .xsmall()
                            .ghost()
                            .icon(ui::icon(IconName::X))
                            .on_click(move |_: &ClickEvent, window, cx| on_close(window, cx)),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("ops-tab-ports")
                            .xsmall()
                            .map(|b| if self.tab == OpsTab::Ports { b.primary() } else { b.ghost() })
                            .label(t!("ops.tab.ports"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.tab = OpsTab::Ports;
                                this.set_tail_follow(false, window, cx);
                                if this.snapshot.is_none() {
                                    this.refresh(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ops-tab-docker")
                            .xsmall()
                            .map(|b| if self.tab == OpsTab::Docker { b.primary() } else { b.ghost() })
                            .label("Docker")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.tab = OpsTab::Docker;
                                this.set_tail_follow(false, window, cx);
                                if this.snapshot.is_none() {
                                    this.refresh(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ops-tab-systemd")
                            .xsmall()
                            .map(|b| if self.tab == OpsTab::Systemd { b.primary() } else { b.ghost() })
                            .label("systemd")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.tab = OpsTab::Systemd;
                                this.set_tail_follow(false, window, cx);
                                if this.snapshot.is_none() {
                                    this.refresh(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ops-tab-firewall")
                            .xsmall()
                            .map(|b| if self.tab == OpsTab::Firewall { b.primary() } else { b.ghost() })
                            .label(t!("ops.tab.firewall"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.tab = OpsTab::Firewall;
                                this.set_tail_follow(false, window, cx);
                                if this.snapshot.is_none() {
                                    this.refresh(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ops-tab-cron")
                            .xsmall()
                            .map(|b| if self.tab == OpsTab::Cron { b.primary() } else { b.ghost() })
                            .label(t!("ops.tab.cron"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.tab = OpsTab::Cron;
                                this.set_tail_follow(false, window, cx);
                                if this.snapshot.is_none() {
                                    this.refresh(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ops-tab-tail")
                            .xsmall()
                            .map(|b| if self.tab == OpsTab::Tail { b.primary() } else { b.ghost() })
                            .label(t!("ops.tab.tail"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.tab = OpsTab::Tail;
                                this.fetch_tail(window, cx);
                                cx.notify();
                            })),
                    ),
            );

        let log_box = (self.tab != OpsTab::Tail && self.log_title.is_some()).then(|| {
            let title = self.log_title.clone().unwrap_or_default();
            let text = self.filtered_logs(cx);
            v_flex()
                .h(px(210.))
                .border_t_1()
                .border_color(theme_border)
                .p_2()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().font_semibold().child(title))
                        .child(div().flex_1().child(Input::new(&self.log_filter).small()))
                        .child(
                            Button::new("ops-log-close")
                                .xsmall()
                                .ghost()
                                .icon(ui::icon(IconName::X))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.log_title = None;
                                    this.log_lines.clear();
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("ops-log-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .p_2()
                        .rounded(theme_radius)
                        .bg(theme_background)
                        .font_family(ui::mono_family(cx))
                        .text_xs()
                        .child(text),
                )
        });

        v_flex()
            .size_full()
            .border_l_1()
            .border_color(theme_border)
            .bg(theme_sidebar)
            .child(header)
            .when_some(self.error.clone(), |this, e| {
                this.child(div().p_3().text_xs().text_color(theme_danger).child(e))
            })
            .child(div().flex_1().min_h_0().child(body))
            .children(log_box)
    }
}

impl HostOpsPanel {
    fn render_ports(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme_radius = cx.theme().radius;
        let theme_border = cx.theme().border;
        let theme_bg = cx.theme().background;
        let theme_success = cx.theme().success;
        let theme_warning = cx.theme().warning;
        let theme_muted = cx.theme().muted_foreground;
        let Some(snap) = &self.snapshot else {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme_muted)
                .child(t!("ops.loading"))
                .into_any_element();
        };
        if !snap.ports.available {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme_muted)
                .child(t!("ops.ports.unavailable"))
                .into_any_element();
        }
        let q = self.search.read(cx).value().trim().to_lowercase();
        let is_direct = matches!(self.source, OpsSource::Direct(_));
        let active_banners: Vec<_> = self
            .active_forwards
            .iter()
            .enumerate()
            .map(|(idx, (rport, dest, h))| {
                let local = format!("127.0.0.1:{}", h.bound_port);
                let local_copy = local.clone();
                h_flex()
                    .gap_1p5()
                    .p_1p5()
                    .items_center()
                    .rounded(theme_radius)
                    .border_1()
                    .border_color(theme_success)
                    .bg(theme_bg)
                    .child(ui::pill(local, theme_success))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme_muted)
                            .flex_1()
                            .child(format!("→ {dest}:{rport}")),
                    )
                    .child(
                        Button::new(("ops-fw-copy", idx))
                            .xsmall()
                            .ghost()
                            .icon(ui::icon(IconName::Copy))
                            .on_click(move |_: &ClickEvent, window, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    local_copy.clone(),
                                ));
                                ui::success(window, cx, t!("ops.ports.tunnel_copied"));
                            }),
                    )
                    .child(
                        Button::new(("ops-fw-stop", idx))
                            .xsmall()
                            .ghost()
                            .icon(ui::icon(IconName::X))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.stop_quick_tunnel(idx, window, cx);
                            })),
                    )
            })
            .collect();

        let rows: Vec<_> = snap
            .ports
            .ports
            .iter()
            .filter(|p| !self.ports_local_only || p.local_only)
            .filter(|p| {
                q.is_empty()
                    || p.port.to_string().contains(&q)
                    || p.process.to_lowercase().contains(&q)
                    || p.address.to_lowercase().contains(&q)
                    || p.proto.to_lowercase().contains(&q)
            })
            .enumerate()
            .map(|(i, p)| {
                let is_tcp = p.proto.starts_with("tcp");
                let addr = p.address.clone();
                let port = p.port;
                let meta = match (p.process.is_empty(), p.pid) {
                    (false, Some(pid)) => format!("{}:{} · {} (PID {pid})", p.address, p.port, p.process),
                    (false, None) => format!("{}:{} · {}", p.address, p.port, p.process),
                    (true, Some(pid)) => format!("{}:{} · PID {pid}", p.address, p.port),
                    (true, None) => format!("{}:{}", p.address, p.port),
                };
                h_flex()
                    .gap_2()
                    .p_2()
                    .items_center()
                    .rounded(theme_radius)
                    .border_1()
                    .border_color(theme_border)
                    .bg(theme_bg)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(div().text_sm().font_semibold().child(format!(":{}", p.port)))
                                    .child(ui::pill(
                                        p.proto.clone(),
                                        if is_tcp { theme_success } else { theme_muted },
                                    ))
                                    .child(ui::pill(
                                        if p.local_only {
                                            t!("ops.ports.local_badge")
                                        } else {
                                            t!("ops.ports.exposed_badge")
                                        },
                                        if p.local_only { theme_warning } else { theme_muted },
                                    )),
                            )
                            .child(div().text_xs().text_color(theme_muted).child(meta)),
                    )
                    .when(is_tcp, |this| {
                        this.child(
                            Button::new(("ops-port-tun", i))
                                .xsmall()
                                .map(|b| if is_direct { b.primary() } else { b.ghost() })
                                .label(if is_direct {
                                    t!("ops.ports.tunnel")
                                } else {
                                    t!("ops.ports.copy_tunnel")
                                })
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.open_quick_tunnel(addr.clone(), port, window, cx);
                                })),
                        )
                    })
            })
            .collect();

        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .when(!active_banners.is_empty(), |this| {
                this.child(v_flex().gap_1().children(active_banners))
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.search).small()))
                    .child(
                        Switch::new("ops-ports-local")
                            .small()
                            .label(t!("ops.ports.local_only"))
                            .checked(self.ports_local_only)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.ports_local_only = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("ops-ports-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .gap_1p5()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_firewall(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(snap) = &self.snapshot else {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("ops.loading"))
                .into_any_element();
        };
        if !snap.firewall.available {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("ops.firewall.unavailable"))
                .into_any_element();
        }
        let rows = snap.firewall.rules.iter().map(|r| {
            let allow = r.action.to_uppercase().contains("ALLOW")
                || r.action.to_uppercase().contains("ACCEPT");
            v_flex()
                .gap_0p5()
                .p_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().font_semibold().flex_1().child(r.target.clone()))
                        .child(ui::pill(
                            r.action.clone(),
                            if allow { theme.success } else { theme.danger },
                        )),
                )
                .when(!r.source.is_empty(), |this| {
                    this.child(div().text_xs().text_color(theme.muted_foreground).child(r.source.clone()))
                })
        });
        v_flex()
            .id("ops-fw-list")
            .size_full()
            .overflow_y_scrollbar()
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child(snap.firewall.backend.clone().unwrap_or_else(|| "firewall".into())),
                    )
                    .child(ui::pill(
                        if snap.firewall.status_text.is_empty() {
                            if snap.firewall.active { "active".into() } else { "inactive".into() }
                        } else {
                            snap.firewall.status_text.clone()
                        },
                        if snap.firewall.active { theme.success } else { theme.warning },
                    )),
            )
            .children(rows)
            .into_any_element()
    }

    fn render_cron(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme_radius = cx.theme().radius;
        let theme_border = cx.theme().border;
        let theme_bg = cx.theme().background;
        let theme_primary = cx.theme().primary;
        let theme_muted = cx.theme().muted_foreground;
        let mono = ui::mono_family(cx);
        let Some(snap) = &self.snapshot else {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme_muted)
                .child(t!("ops.loading"))
                .into_any_element();
        };
        if snap.cron.jobs.is_empty() {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme_muted)
                .child(t!("ops.cron.empty"))
                .into_any_element();
        }
        let q = self.search.read(cx).value().trim().to_lowercase();
        let rows: Vec<_> = snap
            .cron
            .jobs
            .iter()
            .filter(|j| {
                q.is_empty()
                    || j.command.to_lowercase().contains(&q)
                    || j.schedule.to_lowercase().contains(&q)
                    || j.human.to_lowercase().contains(&q)
                    || j.source.to_lowercase().contains(&q)
            })
            .map(|j| {
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(theme_radius)
                    .border_1()
                    .border_color(theme_border)
                    .bg(theme_bg)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(ui::pill(j.human.clone(), theme_primary))
                            .child(ui::pill(j.source.clone(), theme_muted))
                            .child(div().text_xs().text_color(theme_muted).child(j.schedule.clone())),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_xs()
                            .child(j.command.clone()),
                    )
            })
            .collect();
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .child(Input::new(&self.search).small())
            .child(
                v_flex()
                    .id("ops-cron-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .gap_1p5()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_docker(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(snap) = &self.snapshot else {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("ops.loading"))
                .into_any_element();
        };
        if !snap.docker.available {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("ops.docker.unavailable"))
                .into_any_element();
        }
        if snap.docker.containers.is_empty() {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("ops.docker.empty"))
                .into_any_element();
        }
        let runtime = snap
            .docker
            .runtime
            .clone()
            .unwrap_or_else(|| "docker".into());
        let rows = snap.docker.containers.iter().enumerate().map(|(i, c)| {
            let color = match c.state.as_str() {
                "running" => theme.success,
                "restarting" => theme.warning,
                _ => theme.muted_foreground,
            };
            let running = c.state == "running";
            let id1 = c.id.clone();
            let id2 = c.id.clone();
            let id3 = c.id.clone();
            let name_shell = c.name.clone();
            let rt = runtime.clone();
            let on_exec = self.on_exec.clone();
            v_flex()
                .gap_1()
                .p_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().font_semibold().flex_1().min_w_0().child(c.name.clone()))
                        .child(ui::pill(c.state.clone(), color)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("{} · {}", c.image, c.status)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(if running {
                            Button::new(("ops-dk-rst", i))
                                .xsmall()
                                .ghost()
                                .label(t!("ops.action.restart"))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.run_docker(id1.clone(), ContainerAction::Restart, window, cx)
                                }))
                        } else {
                            Button::new(("ops-dk-start", i))
                                .xsmall()
                                .primary()
                                .label(t!("ops.action.start"))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.run_docker(id1.clone(), ContainerAction::Start, window, cx)
                                }))
                        })
                        .when(running, |this| {
                            this.child(
                                Button::new(("ops-dk-stop", i))
                                    .xsmall()
                                    .ghost()
                                    .label(t!("ops.action.stop"))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.run_docker(id2.clone(), ContainerAction::Stop, window, cx)
                                    })),
                            )
                        })
                        .child(
                            Button::new(("ops-dk-logs", i))
                                .xsmall()
                                .ghost()
                                .label(t!("ops.logs.short"))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.open_docker_logs(id3.clone(), window, cx)
                                })),
                        )
                        .when(running, |this| {
                            this.child(
                                Button::new(("ops-dk-sh", i))
                                    .xsmall()
                                    .primary()
                                    .label(t!("ops.docker.shell"))
                                    .on_click(move |_: &ClickEvent, window, cx| {
                                        on_exec(format!("{rt} exec -it {name_shell} sh\r"), window, cx);
                                    }),
                            )
                        }),
                )
        });
        v_flex()
            .id("ops-docker-list")
            .size_full()
            .overflow_y_scrollbar()
            .p_2()
            .gap_2()
            .children(rows)
            .into_any_element()
    }

    fn render_systemd(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(snap) = &self.snapshot else {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("ops.loading"))
                .into_any_element();
        };
        if !snap.systemd.available {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("ops.systemd.unavailable"))
                .into_any_element();
        }
        let q = self.search.read(cx).value().trim().to_lowercase();
        let rows: Vec<_> = snap
            .systemd
            .units
            .iter()
            .filter(|u| !self.only_failed || u.active_state == "failed")
            .filter(|u| {
                q.is_empty()
                    || u.name.to_lowercase().contains(&q)
                    || u.description.to_lowercase().contains(&q)
            })
            .take(60)
            .enumerate()
            .map(|(i, u)| {
                let color = match u.active_state.as_str() {
                    "active" => theme.success,
                    "failed" => theme.danger,
                    _ => theme.muted_foreground,
                };
                let active = u.active_state == "active";
                let u1 = u.name.clone();
                let u2 = u.name.clone();
                let u3 = u.name.clone();
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_xs().font_semibold().flex_1().min_w_0().child(u.name.clone()))
                            .child(ui::pill(u.active_state.clone(), color)),
                    )
                    .when(!u.description.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(u.description.clone()),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("ops-sd-rst", i))
                                    .xsmall()
                                    .ghost()
                                    .label(t!("ops.action.restart"))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.run_systemd(u1.clone(), ServiceAction::Restart, window, cx)
                                    })),
                            )
                            .child(if active {
                                Button::new(("ops-sd-stop", i))
                                    .xsmall()
                                    .ghost()
                                    .label(t!("ops.action.stop"))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.run_systemd(u2.clone(), ServiceAction::Stop, window, cx)
                                    }))
                            } else {
                                Button::new(("ops-sd-start", i))
                                    .xsmall()
                                    .primary()
                                    .label(t!("ops.action.start"))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.run_systemd(u2.clone(), ServiceAction::Start, window, cx)
                                    }))
                            })
                            .child(
                                Button::new(("ops-sd-logs", i))
                                    .xsmall()
                                    .ghost()
                                    .label(t!("ops.logs.short"))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.open_systemd_logs(u3.clone(), window, cx)
                                    })),
                            ),
                    )
            })
            .collect();

        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.search).small()))
                    .child(
                        Switch::new("ops-sd-failed")
                            .small()
                            .label(t!("ops.systemd.failed_only"))
                            .checked(self.only_failed)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.only_failed = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("ops-sd-sudo")
                            .small()
                            .label("sudo")
                            .checked(self.use_sudo)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.use_sudo = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("ops-sd-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .gap_1p5()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_tail(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let text = self.filtered_logs(cx);
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.tail_path).small()))
                    .child(
                        Button::new("ops-tail-load")
                            .xsmall()
                            .primary()
                            .label(t!("ops.tail.load"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.fetch_tail(window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.log_filter).small()))
                    .child(
                        Switch::new("ops-tail-follow")
                            .small()
                            .label(t!("ops.tail.follow"))
                            .checked(self.tail_follow)
                            .on_click(cx.listener(|this, v: &bool, window, cx| {
                                this.set_tail_follow(*v, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("ops-tail-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_2()
                    .rounded(theme.radius)
                    .bg(theme.background)
                    .font_family(ui::mono_family(cx))
                    .text_xs()
                    .child(if text.is_empty() {
                        SharedString::from(t!("ops.tail.hint"))
                    } else {
                        SharedString::from(text)
                    }),
            )
            .into_any_element()
    }
}
