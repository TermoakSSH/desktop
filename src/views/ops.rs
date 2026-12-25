//! Operations of a host: listening ports (with a tunnel in one click),
//! Docker or Podman containers, `systemd` services, firewall, scheduled jobs
//! and logs. Everything is read over SSH, by the terminal's own connection or
//! by the server for its sessions; nothing is installed on the host. The
//! rules without the interface are in `ops_model.rs`.

use std::collections::HashSet;
use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext, ClickEvent, ClipboardItem, Context, Div, Entity,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Disableable, Sizable, StyledExt, h_flex, v_flex};
use termoak_client::ApiClient;
use termoak_core::Id;
use termoak_ssh::{
    Connection, ContainerAction, HostMetrics, OpsActionResult, OpsLogOutput, OpsSnapshot,
    ServiceAction, SshError, collect_metrics, docker_action, docker_logs, list_ops, systemd_action,
    systemd_logs, tail_file_from,
};

use crate::ops_model::{self as model, LogBuffer, OpsError, UNITS_PAGE};
use crate::runtime;
use crate::state::{AppModel, ToastKind};
use crate::ui::{self, IconName};

/// Lines read of a log.
const LOG_LINES: u32 = 300;
/// How often a followed log is read.
const FOLLOW_EVERY: Duration = Duration::from_millis(2500);

/// Where the commands run.
#[derive(Clone)]
pub enum OpsSource {
    /// The SSH connection of a terminal of this computer.
    Direct(Arc<Connection>),
    /// The server's connection to the host, for its sessions.
    Server { api: ApiClient, host_id: Id },
}

fn ssh_error(conn: &Connection, e: SshError) -> OpsError {
    if conn.is_closed() {
        OpsError::closed()
    } else {
        OpsError::text(e.to_string())
    }
}

impl OpsSource {
    pub async fn metrics(&self) -> Result<HostMetrics, OpsError> {
        match self {
            OpsSource::Direct(conn) => collect_metrics(conn).await.map_err(|e| ssh_error(conn, e)),
            OpsSource::Server { api, host_id } => Ok(api
                .get(&format!("/api/v1/hosts/{host_id}/metrics"))
                .await?),
        }
    }

    async fn snapshot(&self) -> Result<OpsSnapshot, OpsError> {
        match self {
            OpsSource::Direct(conn) => list_ops(conn).await.map_err(|e| ssh_error(conn, e)),
            OpsSource::Server { api, host_id } => {
                Ok(api.get(&format!("/api/v1/hosts/{host_id}/ops")).await?)
            }
        }
    }

    async fn act(&self, action: &Action) -> Result<OpsActionResult, OpsError> {
        match (self, action) {
            (OpsSource::Direct(conn), Action::Container { id, action, .. }) => {
                docker_action(conn, id, *action)
                    .await
                    .map_err(|e| ssh_error(conn, e))
            }
            (OpsSource::Direct(conn), Action::Unit { name, action, sudo }) => {
                systemd_action(conn, name, *action, *sudo)
                    .await
                    .map_err(|e| ssh_error(conn, e))
            }
            (OpsSource::Server { api, host_id }, Action::Container { id, action, .. }) => Ok(api
                .post(
                    &format!(
                        "/api/v1/hosts/{host_id}/ops/docker/{id}/{}",
                        action.as_str()
                    ),
                    &serde_json::json!({}),
                )
                .await?),
            (OpsSource::Server { api, host_id }, Action::Unit { name, action, sudo }) => Ok(api
                .post(
                    &format!(
                        "/api/v1/hosts/{host_id}/ops/systemd/{name}/{}",
                        action.as_str()
                    ),
                    &serde_json::json!({ "sudo": sudo }),
                )
                .await?),
        }
    }

    async fn log(&self, target: &LogTarget, from: Option<u64>) -> Result<OpsLogOutput, OpsError> {
        match self {
            OpsSource::Direct(conn) => match target {
                LogTarget::Container { id, .. } => docker_logs(conn, id, LOG_LINES).await,
                LogTarget::Unit(name) => systemd_logs(conn, name, LOG_LINES).await,
                LogTarget::File(path) => tail_file_from(conn, path, LOG_LINES, from).await,
            }
            .map_err(|e| ssh_error(conn, e)),
            OpsSource::Server { api, host_id } => {
                let path = match target {
                    LogTarget::Container { id, .. } => {
                        format!("ops/docker/{id}/logs?tail={LOG_LINES}")
                    }
                    LogTarget::Unit(name) => format!("ops/systemd/{name}/logs?tail={LOG_LINES}"),
                    LogTarget::File(path) => {
                        let mut q = url::form_urlencoded::Serializer::new(String::new());
                        q.append_pair("path", path)
                            .append_pair("lines", &LOG_LINES.to_string());
                        if let Some(from) = from {
                            q.append_pair("from", &from.to_string());
                        }
                        format!("logs/tail?{}", q.finish())
                    }
                };
                Ok(api.get(&format!("/api/v1/hosts/{host_id}/{path}")).await?)
            }
        }
    }
}

/// Runs `fut` on tokio, keeping the kind of its error.
pub fn call<T, F>(cx: &App, fut: F) -> Pin<Box<dyn Future<Output = Result<T, OpsError>>>>
where
    T: Send + 'static,
    F: Future<Output = Result<T, OpsError>> + Send + 'static,
{
    let task = runtime::spawn(cx, async move { Ok::<_, String>(fut.await) });
    Box::pin(async move { task.await.unwrap_or_else(|e| Err(OpsError::text(e))) })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpsTab {
    Ports,
    Docker,
    Systemd,
    Firewall,
    Cron,
    File,
}

const TABS: [OpsTab; 6] = [
    OpsTab::Ports,
    OpsTab::Docker,
    OpsTab::Systemd,
    OpsTab::Firewall,
    OpsTab::Cron,
    OpsTab::File,
];

impl OpsTab {
    fn label(self) -> SharedString {
        match self {
            OpsTab::Ports => t!("ops.tab.ports"),
            OpsTab::Docker => t!("ops.tab.docker"),
            OpsTab::Systemd => t!("ops.tab.systemd"),
            OpsTab::Firewall => t!("ops.tab.firewall"),
            OpsTab::Cron => t!("ops.tab.cron"),
            OpsTab::File => t!("ops.tab.tail"),
        }
    }
}

/// Something to do to a container or a service.
#[derive(Debug, Clone)]
enum Action {
    Container {
        id: String,
        name: String,
        action: ContainerAction,
    },
    Unit {
        name: String,
        action: ServiceAction,
        sudo: bool,
    },
}

impl Action {
    fn name(&self) -> &str {
        match self {
            Action::Container { name, .. } | Action::Unit { name, .. } => name,
        }
    }

    fn verb(&self) -> &'static str {
        match self {
            Action::Container { action, .. } => action.as_str(),
            Action::Unit { action, .. } => action.as_str(),
        }
    }

    /// Item it acts on, to disable its buttons meanwhile.
    fn key(&self) -> String {
        match self {
            Action::Container { id, .. } => format!("c:{id}"),
            Action::Unit { name, .. } => format!("u:{name}"),
        }
    }

    /// Question before cutting something: title and text.
    fn question(&self) -> Option<(SharedString, String)> {
        let name = self.name();
        let (title, text) = match self.verb() {
            "stop" => (
                t!("ops.confirm.stop_title", name = name),
                t!("ops.confirm.stop_text"),
            ),
            "restart" => (
                t!("ops.confirm.restart_title", name = name),
                t!("ops.confirm.restart_text"),
            ),
            _ => return None,
        };
        let mut text = text.to_string();
        if matches!(self, Action::Unit { name, .. } if model::is_lifeline(name)) {
            text = format!("{text}\n\n{}", t!("ops.confirm.lifeline"));
        }
        Some((title, text))
    }

    fn done(&self) -> SharedString {
        let name = self.name();
        match self.verb() {
            "start" => t!("ops.done.start", name = name),
            "stop" => t!("ops.done.stop", name = name),
            "unpause" => t!("ops.done.unpause", name = name),
            _ => t!("ops.done.restart", name = name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LogTarget {
    Container { id: String, name: String },
    Unit(String),
    File(String),
}

impl LogTarget {
    fn title(&self) -> &str {
        match self {
            LogTarget::Container { name, .. } => name,
            LogTarget::Unit(name) => name,
            LogTarget::File(path) => path,
        }
    }

    /// Tab where it is shown.
    fn tab(&self) -> OpsTab {
        match self {
            LogTarget::Container { .. } => OpsTab::Docker,
            LogTarget::Unit(_) => OpsTab::Systemd,
            LogTarget::File(_) => OpsTab::File,
        }
    }
}

/// The log on the panel.
struct LogView {
    target: LogTarget,
    buffer: LogBuffer,
    /// Lines shown (those that match the filter).
    shown: Rc<Vec<SharedString>>,
    error: Option<String>,
    loading: bool,
}

type LogRead = Pin<Box<dyn Future<Output = Result<OpsLogOutput, OpsError>>>>;

/// What the task that reads a log does next.
enum Step {
    Stop,
    /// Nobody sees the panel now.
    Wait,
    Read(LogRead),
}

/// Writes a command in the terminal; returns whether it could.
type OnCommand = Rc<dyn Fn(String, &mut Window, &mut App) -> bool>;

/// What the panel is opened with.
pub struct OpsContext {
    pub source: OpsSource,
    /// Name of the host.
    pub host: String,
    /// Opens on this log file.
    pub file: Option<String>,
    /// Where the commands are written (a panel without a terminal has none).
    pub on_command: Option<OnCommand>,
    pub on_close: Rc<dyn Fn(&mut Window, &mut App)>,
}

/// Operations panel of a host.
pub struct HostOpsPanel {
    app: Entity<AppModel>,
    ctx: OpsContext,
    tab: OpsTab,
    snapshot: Option<OpsSnapshot>,
    loading: bool,
    error: Option<String>,
    /// Containers and services with an action going on.
    busy: HashSet<String>,
    only_failed: bool,
    use_sudo: bool,
    local_only: bool,
    units_shown: usize,
    search: Entity<InputState>,
    path: Entity<InputState>,
    log: Option<LogView>,
    /// The log open now: answers of the ones before are ignored.
    log_gen: u64,
    log_filter: Entity<InputState>,
    log_scroll: UniformListScrollHandle,
    log_task: Option<Task<()>>,
    follow: bool,
    /// Painted since the last reading: a hidden tab does not ask the host.
    seen: bool,
    _subs: Vec<gpui::Subscription>,
}

impl HostOpsPanel {
    pub fn new(
        app: Entity<AppModel>,
        ctx: OpsContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("ops.ports.search")));
        let log_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("ops.logs.filter")));
        let file = ctx.file.clone();
        let first_path = file.clone().unwrap_or_else(|| "/var/log/syslog".into());
        let path = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("/var/log/nginx/error.log");
            s.set_value(first_path, window, cx);
            s
        });
        let subs = vec![
            cx.subscribe(&search, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.units_shown = UNITS_PAGE;
                    cx.notify();
                }
            }),
            cx.subscribe(&log_filter, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.filter_log(cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&path, window, |this: &mut Self, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.open_file(cx);
                }
            }),
            // The tunnels of the host.
            cx.observe(&app, |_, _, cx| cx.notify()),
        ];
        let mut panel = Self {
            app,
            ctx,
            tab: OpsTab::Ports,
            snapshot: None,
            loading: false,
            error: None,
            busy: HashSet::new(),
            only_failed: false,
            use_sudo: false,
            local_only: false,
            units_shown: UNITS_PAGE,
            search,
            path,
            log: None,
            log_gen: 0,
            log_filter,
            log_scroll: UniformListScrollHandle::new(),
            log_task: None,
            follow: false,
            seen: true,
            _subs: subs,
        };
        if file.is_some() {
            panel.tab = OpsTab::File;
            panel.follow = true;
            panel.open_file(cx);
        } else {
            panel.refresh(cx);
        }
        panel
    }

    /// The terminal reconnected: from now on its new connection.
    pub fn set_source(&mut self, source: OpsSource, cx: &mut Context<Self>) {
        self.ctx.source = source;
        self.error = None;
        self.refresh(cx);
        if self.follow && self.log.is_some() {
            self.read_log(cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let source = self.ctx.source.clone();
        let task = call(cx, async move { source.snapshot().await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match res {
                    Ok(s) => {
                        this.snapshot = Some(s);
                        this.error = None;
                    }
                    // The lists stay, with the error above them.
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn select_tab(&mut self, tab: OpsTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.close_log(cx);
        let placeholder = match tab {
            OpsTab::Systemd => t!("ops.systemd.search"),
            OpsTab::Cron => t!("ops.cron.search"),
            _ => t!("ops.ports.search"),
        };
        self.search.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder(placeholder, window, cx);
        });
        self.units_shown = UNITS_PAGE;
        if tab != OpsTab::File && self.snapshot.is_none() {
            self.refresh(cx);
        }
        cx.notify();
    }

    // ----- Actions -----

    /// Runs an action, asking first if it cuts something.
    fn ask(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some((title, text)) = action.question() else {
            self.run(action, window, cx);
            return;
        };
        let ok = match action.verb() {
            "stop" => t!("ops.action.stop"),
            _ => t!("ops.action.restart"),
        };
        let this = cx.entity().downgrade();
        ui::confirm(window, cx, title, text, ok, true, move |window, cx| {
            let _ = this.update(cx, |this, cx| this.run(action.clone(), window, cx));
        });
    }

    fn run(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy.insert(action.key()) {
            return;
        }
        let source = self.ctx.source.clone();
        let sent = action.clone();
        let task = call(cx, async move { source.act(&sent).await });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy.remove(&action.key());
                let name = action.name();
                match res {
                    Ok(r) if r.ok => ui::success(window, cx, action.done()),
                    Ok(r) if r.timed_out => ui::notify(
                        window,
                        cx,
                        ToastKind::Warning,
                        t!("ops.timed_out", name = name),
                    ),
                    Ok(r) => {
                        let why = [r.stderr.trim(), r.stdout.trim()]
                            .into_iter()
                            .find(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("exit {}", r.exit_code));
                        ui::error(window, cx, t!("ops.failed", name = name, error = why));
                    }
                    Err(e) => {
                        ui::error(window, cx, t!("ops.failed", name = name, error = e.message))
                    }
                }
                this.refresh(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// A tunnel to a port of the host: opened over the terminal's connection,
    /// or its `ssh` command copied when the connection is the server's.
    fn tunnel(&mut self, address: &str, port: u16, window: &mut Window, cx: &mut Context<Self>) {
        let dest = model::tunnel_dest(address);
        match &self.ctx.source {
            OpsSource::Direct(conn) => {
                let (host, conn) = (self.ctx.host.clone(), conn.clone());
                self.app
                    .update(cx, |m, cx| m.open_quick_tunnel(host, conn, dest, port, cx));
            }
            OpsSource::Server { host_id, .. } => {
                let app = self.app.read(cx);
                let Some(host) = app.host(*host_id) else {
                    return;
                };
                let command = model::tunnel_command(
                    app.effective_user(host).as_deref(),
                    &host.address,
                    app.effective_port(host),
                    &dest,
                    port,
                );
                cx.write_to_clipboard(ClipboardItem::new_string(command));
                ui::success(window, cx, t!("ops.ports.tunnel_copied"));
            }
        }
    }

    // ----- Logs -----

    fn open_file(&mut self, cx: &mut Context<Self>) {
        let path = self.path.read(cx).value().trim().to_string();
        if !path.is_empty() {
            self.open_log(LogTarget::File(path), cx);
        }
    }

    fn open_log(&mut self, target: LogTarget, cx: &mut Context<Self>) {
        self.log = Some(LogView {
            target,
            buffer: LogBuffer::default(),
            shown: Rc::default(),
            error: None,
            loading: true,
        });
        self.read_log(cx);
    }

    fn close_log(&mut self, cx: &mut Context<Self>) {
        self.log = None;
        self.log_gen += 1;
        self.log_task = None;
        self.follow = false;
        cx.notify();
    }

    fn set_follow(&mut self, follow: bool, cx: &mut Context<Self>) {
        self.follow = follow;
        if follow && self.log.is_some() {
            self.read_log(cx);
        }
        cx.notify();
    }

    /// Reads the open log, once or while it is followed.
    fn read_log(&mut self, cx: &mut Context<Self>) {
        self.log_gen += 1;
        let run = self.log_gen;
        self.log_task = Some(cx.spawn(async move |this, cx| {
            let mut first = true;
            while let Ok(step) = this.update(cx, |this, cx| this.log_step(run, first, cx)) {
                match step {
                    Step::Stop => break,
                    Step::Wait => {}
                    Step::Read(read) => {
                        let res = read.await;
                        let more = this
                            .update(cx, |this, cx| this.log_answer(run, res, cx))
                            .unwrap_or(false);
                        if !more {
                            break;
                        }
                    }
                }
                first = false;
                cx.background_executor().timer(FOLLOW_EVERY).await;
            }
        }));
        cx.notify();
    }

    fn log_step(&mut self, run: u64, first: bool, cx: &mut Context<Self>) -> Step {
        let Some(log) = self.log.as_ref().filter(|_| run == self.log_gen) else {
            return Step::Stop;
        };
        if !first && !self.follow {
            return Step::Stop;
        }
        if !first && !std::mem::take(&mut self.seen) {
            // Painted again as soon as its tab is on the screen.
            cx.notify();
            return Step::Wait;
        }
        let source = self.ctx.source.clone();
        let (target, from) = (log.target.clone(), log.buffer.offset);
        Step::Read(call(cx, async move { source.log(&target, from).await }))
    }

    /// Applies what was read. Returns whether to go on.
    fn log_answer(
        &mut self,
        run: u64,
        res: Result<OpsLogOutput, OpsError>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(log) = self.log.as_mut().filter(|_| run == self.log_gen) else {
            return false;
        };
        // Reading the lines above: it does not jump to the end.
        let at_end = log.loading || self.log_scroll.is_scrolled_to_end().unwrap_or(true);
        log.loading = false;
        let changed = match res {
            Ok(out) => {
                log.error = out.error.clone();
                if out.error.is_some() {
                    self.follow = false;
                }
                log.buffer.apply(&out)
            }
            Err(e) => {
                if e.is_final {
                    self.follow = false;
                }
                log.error = Some(e.message);
                false
            }
        };
        if changed {
            self.filter_log(cx);
            if at_end {
                self.log_scroll.scroll_to_bottom();
            }
        }
        cx.notify();
        self.follow
    }

    fn filter_log(&mut self, cx: &App) {
        let query = self.log_filter.read(cx).value();
        if let Some(log) = &mut self.log {
            let lines = log.buffer.filtered(&query);
            log.shown = Rc::new(lines.into_iter().map(SharedString::from).collect());
        }
    }

    // ----- Interface -----

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let on_close = self.ctx.on_close.clone();
        let tabs = TABS.into_iter().map(|tab| {
            Button::new(("ops-tab", tab as usize))
                .xsmall()
                .map(|b| {
                    if self.tab == tab {
                        b.primary()
                    } else {
                        b.ghost()
                    }
                })
                .label(tab.label())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.select_tab(tab, window, cx)
                }))
        });
        v_flex()
            .px_3()
            .py_2()
            .gap_1p5()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        ui::icon(IconName::Layers)
                            .size(px(15.))
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_semibold()
                            .text_sm()
                            .child(t!("ops.title", name = self.ctx.host)),
                    )
                    .child(
                        Button::new("ops-refresh")
                            .xsmall()
                            .ghost()
                            .icon(ui::icon(IconName::RefreshCw))
                            .tooltip(t!("ops.refresh"))
                            .loading(self.loading)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if this.tab == OpsTab::File {
                                    this.open_file(cx);
                                } else {
                                    this.refresh(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("ops-close")
                            .xsmall()
                            .ghost()
                            .icon(ui::icon(IconName::X))
                            .tooltip(t!("common.close"))
                            .on_click(move |_: &ClickEvent, window, cx| on_close(window, cx)),
                    ),
            )
            .child(h_flex().gap_1().flex_wrap().children(tabs))
    }

    /// The open log: filter, follow, copy and its lines.
    fn log_box(&self, log: &LogView, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let is_file = matches!(log.target, LogTarget::File(_));
        let lines = log.shown.clone();
        let empty = lines.is_empty();
        let list = {
            let lines = lines.clone();
            uniform_list(
                "ops-log-lines",
                lines.len(),
                move |range: Range<usize>, _, _| {
                    range
                        .map(|i| {
                            div()
                                .px_2()
                                .whitespace_nowrap()
                                // An empty line is as tall as the others.
                                .child(if lines[i].is_empty() {
                                    " ".into()
                                } else {
                                    lines[i].clone()
                                })
                        })
                        .collect::<Vec<_>>()
                },
            )
            .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
            .track_scroll(&self.log_scroll)
            .size_full()
        };
        v_flex()
            .gap_1p5()
            .min_h_0()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .when(!is_file, |this| {
                        this.child(
                            div()
                                .max_w(px(150.))
                                .truncate()
                                .text_xs()
                                .font_semibold()
                                .child(log.target.title().to_string()),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.log_filter).small()),
                    )
                    .child(
                        Switch::new("ops-follow")
                            .small()
                            .label(t!("ops.tail.follow"))
                            .checked(self.follow)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.set_follow(*on, cx);
                            })),
                    )
                    .child(
                        Button::new("ops-log-copy")
                            .xsmall()
                            .ghost()
                            .icon(ui::icon(IconName::Copy))
                            .tooltip(t!("ops.logs.copy"))
                            .disabled(empty)
                            .on_click(move |_: &ClickEvent, window, cx| {
                                let text = lines
                                    .iter()
                                    .map(|l| l.as_ref())
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                                ui::success(window, cx, t!("common.copied"));
                            }),
                    )
                    .when(!is_file, |this| {
                        this.child(
                            Button::new("ops-log-close")
                                .xsmall()
                                .ghost()
                                .icon(ui::icon(IconName::X))
                                .tooltip(t!("common.close"))
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.close_log(cx)),
                                ),
                        )
                    }),
            )
            .when_some(log.error.clone(), |this, e| {
                this.child(div().text_xs().text_color(theme.danger).child(e))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .py_1()
                    .rounded(theme.radius)
                    .bg(theme.background)
                    .font_family(ui::mono_family(cx))
                    .text_xs()
                    .map(|this| {
                        if empty {
                            this.child(
                                div()
                                    .px_2()
                                    .text_color(theme.muted_foreground)
                                    .child(if log.loading {
                                        t!("ops.loading")
                                    } else {
                                        t!("ops.logs.empty")
                                    }),
                            )
                        } else {
                            this.child(list).vertical_scrollbar(&self.log_scroll)
                        }
                    }),
            )
    }
}

fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .p_2()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn warning(text: impl Into<SharedString>, cx: &App) -> Div {
    let color = cx.theme().warning;
    h_flex()
        .p_2()
        .gap_2()
        .items_start()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(color)
        .text_xs()
        .child(
            ui::icon(IconName::TriangleAlert)
                .size(px(14.))
                .flex_shrink_0()
                .text_color(color),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// Why a part could not be read, or that it is not there.
fn problem(error: Option<&String>, missing: SharedString, cx: &App) -> AnyElement {
    match error {
        Some(e) => warning(e.clone(), cx).into_any_element(),
        None => muted(missing, cx).into_any_element(),
    }
}

fn item(cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .p_2()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
}

/// Name of an item, cut if it does not fit, with something after it.
fn title(name: impl Into<SharedString>, after: impl IntoElement) -> Div {
    h_flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_semibold()
                .child(name.into()),
        )
        .child(after)
}

fn scroll_list(
    id: &'static str,
    items: impl IntoIterator<Item = impl IntoElement>,
) -> impl IntoElement {
    v_flex()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .gap_1p5()
        .children(items)
}

impl HostOpsPanel {
    fn action_button(
        &self,
        id: (&'static str, usize),
        label: SharedString,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .xsmall()
            .ghost()
            .label(label)
            .disabled(self.busy.contains(&action.key()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.ask(action.clone(), window, cx)
            }))
    }

    fn logs_button(
        &self,
        id: (&'static str, usize),
        target: LogTarget,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .xsmall()
            .ghost()
            .label(t!("ops.logs.short"))
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.open_log(target.clone(), cx)),
            )
    }

    fn ports(&self, snap: &OpsSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let ports = &snap.ports;
        if !ports.available || ports.error.is_some() {
            return problem(ports.error.as_ref(), t!("ops.ports.unavailable"), cx);
        }
        let direct = match &self.ctx.source {
            OpsSource::Direct(conn) => Some(conn.clone()),
            OpsSource::Server { .. } => None,
        };
        let q = self.search.read(cx).value().trim().to_lowercase();
        let rows: Vec<AnyElement> = ports
            .ports
            .iter()
            .filter(|p| !self.local_only || p.local_only)
            .filter(|p| {
                let text = format!(
                    "{} {} {} {} {}",
                    p.port,
                    p.proto,
                    p.address,
                    p.process,
                    p.pid.map(|n| n.to_string()).unwrap_or_default()
                );
                q.is_empty() || text.to_lowercase().contains(&q)
            })
            .enumerate()
            .map(|(i, p)| {
                let theme = cx.theme();
                let mut meta = format!("{}:{}", p.address, p.port);
                if !p.process.is_empty() {
                    meta += &format!(" · {}", p.process);
                }
                if let Some(pid) = p.pid {
                    meta += &format!(" · PID {pid}");
                }
                let (reach, color) = if p.local_only {
                    (t!("ops.ports.local_badge"), theme.muted_foreground)
                } else {
                    (t!("ops.ports.exposed_badge"), theme.warning)
                };
                let (address, port) = (p.address.clone(), p.port);
                let badges = h_flex()
                    .gap_1()
                    .child(ui::pill(p.proto.clone(), theme.muted_foreground))
                    .child(ui::pill(reach, color));
                item(cx)
                    .child(title(format!(":{}", p.port), badges))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(meta),
                            )
                            .when(p.proto.starts_with("tcp"), |this| {
                                this.child(
                                    Button::new(("ops-tunnel", i))
                                        .xsmall()
                                        .ghost()
                                        .label(if direct.is_some() {
                                            t!("ops.ports.tunnel")
                                        } else {
                                            t!("ops.ports.copy_tunnel")
                                        })
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.tunnel(&address, port, window, cx)
                                            },
                                        )),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        let tunnels: Vec<_> = match &direct {
            Some(conn) => self
                .app
                .read(cx)
                .quick_tunnels
                .iter()
                .filter(|t| Arc::ptr_eq(&t.running.conn, conn))
                .map(|t| (t.id, t.local(), format!("→ {}", t.dest_label())))
                .collect(),
            None => Vec::new(),
        };
        let tunnels: Vec<_> = tunnels
            .into_iter()
            .enumerate()
            .map(|(i, (id, local, dest))| self.tunnel_row(i, id, local, dest, cx))
            .collect();
        v_flex()
            .size_full()
            .gap_2()
            .children(tunnels)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search).small()),
                    )
                    .child(
                        Switch::new("ops-ports-local")
                            .small()
                            .label(t!("ops.ports.local_only"))
                            .checked(self.local_only)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.local_only = *on;
                                cx.notify();
                            })),
                    ),
            )
            .when(rows.is_empty(), |this| {
                this.child(muted(t!("ops.ports.empty"), cx))
            })
            .child(scroll_list("ops-ports", rows))
            .into_any_element()
    }

    /// An open tunnel to this host.
    fn tunnel_row(
        &self,
        i: usize,
        id: Id,
        local: String,
        dest: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let copy = local.clone();
        h_flex()
            .gap_1p5()
            .p_1p5()
            .items_center()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.success)
            .bg(theme.background)
            .child(ui::pill(local, theme.success))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(dest),
            )
            .child(
                Button::new(("ops-tunnel-copy", i))
                    .xsmall()
                    .ghost()
                    .icon(ui::icon(IconName::Copy))
                    .tooltip(t!("common.copy"))
                    .on_click(move |_: &ClickEvent, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        ui::success(window, cx, t!("common.copied"));
                    }),
            )
            .child(
                Button::new(("ops-tunnel-stop", i))
                    .xsmall()
                    .ghost()
                    .icon(ui::icon(IconName::X))
                    .tooltip(t!("forwards.stop"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.app.update(cx, |m, cx| m.stop_quick_tunnel(id, cx));
                    })),
            )
    }

    fn containers(&self, snap: &OpsSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let docker = &snap.docker;
        if !docker.available || docker.error.is_some() {
            return problem(docker.error.as_ref(), t!("ops.docker.unavailable"), cx);
        }
        if docker.containers.is_empty() {
            return muted(t!("ops.docker.empty"), cx).into_any_element();
        }
        let mut rows = Vec::new();
        for (i, c) in docker.containers.iter().enumerate() {
            let theme = cx.theme();
            let color = match c.state.as_str() {
                "running" => theme.success,
                "restarting" | "paused" => theme.warning,
                _ => theme.muted_foreground,
            };
            let faint = theme.muted_foreground;
            let running = c.state == "running";
            let act = |action| Action::Container {
                id: c.id.clone(),
                name: c.name.clone(),
                action,
            };
            let mut buttons = Vec::new();
            match c.state.as_str() {
                "running" => {
                    let restart = act(ContainerAction::Restart);
                    buttons.push(self.action_button(
                        ("ops-c-restart", i),
                        t!("ops.action.restart"),
                        restart,
                        cx,
                    ));
                    let stop = act(ContainerAction::Stop);
                    buttons.push(self.action_button(
                        ("ops-c-stop", i),
                        t!("ops.action.stop"),
                        stop,
                        cx,
                    ));
                }
                "paused" => {
                    let unpause = act(ContainerAction::Unpause);
                    buttons.push(self.action_button(
                        ("ops-c-unpause", i),
                        t!("ops.action.unpause"),
                        unpause,
                        cx,
                    ));
                }
                _ => {
                    let start = act(ContainerAction::Start);
                    buttons.push(self.action_button(
                        ("ops-c-start", i),
                        t!("ops.action.start"),
                        start,
                        cx,
                    ));
                }
            }
            let target = LogTarget::Container {
                id: c.id.clone(),
                name: c.name.clone(),
            };
            buttons.push(self.logs_button(("ops-c-logs", i), target, cx));
            if let Some(write) = self.ctx.on_command.clone().filter(|_| running) {
                let command = model::container_shell(docker, &c.id);
                buttons.push(
                    Button::new(("ops-c-shell", i))
                        .xsmall()
                        .ghost()
                        .icon(ui::icon(IconName::SquareTerminal))
                        .label(t!("ops.docker.shell"))
                        .tooltip(t!("ops.docker.shell_title"))
                        .on_click(move |_: &ClickEvent, window, cx| {
                            if write(command.clone(), window, cx) {
                                ui::notify(
                                    window,
                                    cx,
                                    ToastKind::Info,
                                    t!("ops.docker.shell_ready"),
                                );
                            }
                        }),
                );
            }
            rows.push(
                item(cx)
                    .child(title(c.name.clone(), ui::pill(c.state.clone(), color)))
                    .child(div().text_xs().text_color(faint).child(format!(
                        "{} · {}{}",
                        c.image,
                        c.status,
                        if c.ports.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", c.ports)
                        }
                    )))
                    .child(h_flex().gap_1().flex_wrap().children(buttons)),
            );
        }
        v_flex()
            .size_full()
            .gap_2()
            .when(docker.sudo, |this| {
                this.child(muted(t!("ops.docker.sudo"), cx))
            })
            .child(scroll_list("ops-containers", rows))
            .into_any_element()
    }

    fn services(&self, snap: &OpsSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let systemd = &snap.systemd;
        if !systemd.available || systemd.error.is_some() {
            return problem(systemd.error.as_ref(), t!("ops.systemd.unavailable"), cx);
        }
        let q = self.search.read(cx).value();
        let units = model::filter_units(&systemd.units, &q, self.only_failed);
        let more = units.len().saturating_sub(self.units_shown);
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, u) in units.iter().take(self.units_shown).enumerate() {
            let theme = cx.theme();
            let active = model::is_active(u);
            let color = match u.active_state.as_str() {
                "failed" => theme.danger,
                _ if active => theme.success,
                _ => theme.muted_foreground,
            };
            let faint = theme.muted_foreground;
            let act = |action| Action::Unit {
                name: u.name.clone(),
                action,
                sudo: self.use_sudo,
            };
            let mut buttons = Vec::new();
            if active {
                let restart = act(ServiceAction::Restart);
                buttons.push(self.action_button(
                    ("ops-u-restart", i),
                    t!("ops.action.restart"),
                    restart,
                    cx,
                ));
                let stop = act(ServiceAction::Stop);
                buttons.push(self.action_button(
                    ("ops-u-stop", i),
                    t!("ops.action.stop"),
                    stop,
                    cx,
                ));
            } else {
                let start = act(ServiceAction::Start);
                buttons.push(self.action_button(
                    ("ops-u-start", i),
                    t!("ops.action.start"),
                    start,
                    cx,
                ));
            }
            buttons.push(self.logs_button(
                ("ops-u-logs", i),
                LogTarget::Unit(u.name.clone()),
                cx,
            ));
            rows.push(
                item(cx)
                    .child(title(
                        u.name.clone(),
                        ui::pill(u.active_state.clone(), color),
                    ))
                    .when(!u.description.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(faint)
                                .child(u.description.clone()),
                        )
                    })
                    .child(h_flex().gap_1().children(buttons))
                    .into_any_element(),
            );
        }
        if rows.is_empty() {
            rows.push(muted(t!("ops.systemd.empty"), cx).into_any_element());
        }
        if more > 0 {
            rows.push(
                Button::new("ops-u-more")
                    .small()
                    .label(tn!("ops.show_more", more))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.units_shown += UNITS_PAGE;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        v_flex()
            .size_full()
            .gap_2()
            .child(Input::new(&self.search).small())
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        Switch::new("ops-u-failed")
                            .small()
                            .label(t!("ops.systemd.failed_only"))
                            .checked(self.only_failed)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.only_failed = *on;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("ops-u-sudo")
                            .small()
                            .label(t!("ops.systemd.sudo"))
                            .checked(self.use_sudo)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.use_sudo = *on;
                                cx.notify();
                            })),
                    ),
            )
            .child(scroll_list("ops-units", rows))
            .into_any_element()
    }

    fn firewall(&self, snap: &OpsSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let fw = &snap.firewall;
        if fw.needs_root {
            return warning(t!("ops.firewall.needs_root"), cx).into_any_element();
        }
        if !fw.available {
            return problem(fw.error.as_ref(), t!("ops.firewall.unavailable"), cx);
        }
        let theme = cx.theme();
        let rows = fw.rules.iter().map(|r| {
            let color = match model::rule_allows(&r.action) {
                Some(true) => theme.success,
                Some(false) => theme.danger,
                None => theme.muted_foreground,
            };
            item(cx)
                .child(title(r.target.clone(), ui::pill(r.action.clone(), color)))
                .when(!r.source.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(t!("ops.firewall.from", source = r.source)),
                    )
                })
        });
        let (state, color) = if fw.active {
            (t!("ops.firewall.active"), theme.success)
        } else {
            (t!("ops.firewall.inactive"), theme.warning)
        };
        v_flex()
            .size_full()
            .gap_2()
            .child(title(
                fw.backend
                    .clone()
                    .unwrap_or_else(|| OpsTab::Firewall.label().to_string()),
                ui::pill(state, color),
            ))
            .when_some(fw.error.clone(), |this, e| this.child(warning(e, cx)))
            .when(fw.rules.is_empty() && fw.error.is_none(), |this| {
                this.child(muted(t!("ops.firewall.empty"), cx))
            })
            .child(scroll_list("ops-rules", rows))
            .into_any_element()
    }

    fn jobs(&self, snap: &OpsSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let cron = &snap.cron;
        if cron.jobs.is_empty() {
            return problem(cron.error.as_ref(), t!("ops.cron.empty"), cx);
        }
        let theme = cx.theme();
        let q = self.search.read(cx).value().trim().to_lowercase();
        let rows: Vec<_> = cron
            .jobs
            .iter()
            .filter(|j| {
                let text = format!("{} {} {} {}", j.command, j.schedule, j.human, j.source);
                q.is_empty() || text.to_lowercase().contains(&q)
            })
            .map(|j| {
                let mut meta = vec![j.source.clone()];
                if j.human != j.schedule {
                    meta.push(j.schedule.clone());
                }
                if let Some(next) = &j.next_run {
                    meta.push(t!("ops.cron.next", time = next).to_string());
                }
                if let Some(last) = &j.last_run {
                    meta.push(t!("ops.cron.last", time = last).to_string());
                }
                let when = if j.human.is_empty() {
                    &j.schedule
                } else {
                    &j.human
                };
                item(cx)
                    .child(
                        div()
                            .font_family(ui::mono_family(cx))
                            .text_xs()
                            .child(j.command.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .items_center()
                            .child(ui::pill(when.clone(), theme.primary))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(meta.join(" · ")),
                            ),
                    )
            })
            .collect();
        v_flex()
            .size_full()
            .gap_2()
            .when_some(cron.error.clone(), |this, e| this.child(warning(e, cx)))
            .child(Input::new(&self.search).small())
            .when(rows.is_empty(), |this| {
                this.child(muted(t!("ops.cron.empty"), cx))
            })
            .child(scroll_list("ops-jobs", rows))
            .into_any_element()
    }

    fn file(&self, cx: &mut Context<Self>) -> AnyElement {
        let log = self.log.as_ref();
        v_flex()
            .size_full()
            .gap_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.path).small()),
                    )
                    .child(
                        Button::new("ops-file-open")
                            .small()
                            .primary()
                            .label(t!("ops.tail.load"))
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.open_file(cx)),
                            ),
                    ),
            )
            .map(|this| match log {
                Some(log) => this.child(self.log_box(log, cx).flex_1()),
                None => this.child(muted(t!("ops.tail.hint"), cx)),
            })
            .into_any_element()
    }
}

impl Render for HostOpsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.seen = true;
        let snapshot = self.snapshot.take();
        let body = match (&snapshot, self.tab) {
            (_, OpsTab::File) => self.file(cx),
            (None, _) if self.error.is_some() => div().into_any_element(),
            (None, _) => muted(t!("ops.loading"), cx).into_any_element(),
            (Some(s), OpsTab::Ports) => self.ports(s, cx),
            (Some(s), OpsTab::Docker) => self.containers(s, cx),
            (Some(s), OpsTab::Systemd) => self.services(s, cx),
            (Some(s), OpsTab::Firewall) => self.firewall(s, cx),
            (Some(s), OpsTab::Cron) => self.jobs(s, cx),
        };
        self.snapshot = snapshot;
        let below = self
            .log
            .as_ref()
            .filter(|l| self.tab != OpsTab::File && l.target.tab() == self.tab)
            .map(|log| {
                self.log_box(log, cx)
                    .h(px(260.))
                    .flex_shrink_0()
                    .p_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
            });
        let header = self.header(cx);
        let error = self.error.clone().filter(|_| self.tab != OpsTab::File);
        let theme = cx.theme();
        v_flex()
            .size_full()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(header)
            .when_some(error, |this, e| {
                this.child(div().px_3().pt_2().child(warning(e, cx)))
            })
            .child(div().flex_1().min_h_0().p_2().child(body))
            .children(below)
    }
}
