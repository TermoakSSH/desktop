//! Private networks (0.7): the networks of the accounts in sight, whose
//! server joins them (`termoak-netd`) and reaches their hosts. Only shown
//! when an account's server has `features.networks`; never for This device.
//!
//! - The list: name, kind, vault and state (in the server: down, waiting
//!   for the WireGuard handshake, connected, error), with the plan's usage.
//! - A network: its state and last handshake, the server's public key to
//!   add as a peer on the other side (copy), its configuration, "Bring up"
//!   (which also tests it), "Bring down", the hosts that use it and the
//!   network's devices (WireGuard: its peers' allowed IPs) to add hosts at.
//! - Add or edit: WireGuard with a pasted or imported `.conf`, or with the
//!   private key generated on the server ("Generate key on the server").
//!   The private key is never shown again: it is a secret like a password.
//!   Tailscale/Headscale (when the server lists it in
//!   `features.network_kinds`): the control server, an optional auth key
//!   (kept, replaced or removed when editing), hostname, tags and
//!   "ephemeral"; its state says what a login needs (the login page for
//!   Editors, then the state every 2 s until it is up), and its devices can
//!   be added as hosts by their MagicDNS name. ZeroTier comes later.
//!
//! Changes go through the REST API (the plan's limit and the public key
//! are the server's) and reach the local stores by sync.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, ClickEvent, ClipboardItem, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::select::Select;
use gpui_component::switch::Switch;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme, Disableable, Sizable, StyledExt, h_flex, v_flex};
use termoak_client::{SaveTarget, Scope};
use termoak_core::Id;
use termoak_core::model::{
    Host, HostSettings, Network, NetworkKind, NetworkSecret, SyncMode, WireguardConfig,
};

use crate::accounts::VaultEntry;
use crate::networks::{self, NetBook, NetPeer, NetState, NetStatus, WgConf, api};
use crate::runtime;
use crate::state::{AppModel, ModelEvent, ToastKind};
use crate::ui::{self, Choice, ChoiceState, IconName};

/// Time between state checks of the networks on screen.
const POLL: Duration = Duration::from_secs(15);

/// A Tailscale login or approval: its state this often...
const LOGIN_POLL: Duration = Duration::from_secs(2);
/// ...for this long at most.
const LOGIN_WAIT: Duration = Duration::from_secs(5 * 60);
/// Test of a Tailscale network: how long it may stay "starting".
const TAILNET_SETTLE: Duration = Duration::from_secs(30);

/// A network as the screen shows it (from the local store, or just created
/// here and not synced yet).
#[derive(Clone)]
struct Row {
    account: Id,
    vault: Option<Id>,
    network: Network,
    can_write: bool,
    has_secret: bool,
}

/// Color of a state.
fn state_color(state: NetState, cx: &gpui::App) -> gpui::Hsla {
    let theme = cx.theme();
    match state {
        NetState::Up => theme.success,
        NetState::Waiting
        | NetState::Starting
        | NetState::NeedsAuth
        | NetState::NeedsLogin
        | NetState::NeedsApproval => theme.warning,
        NetState::Error => theme.danger,
        NetState::Down | NetState::Unknown => theme.muted_foreground,
    }
}

/// Name of a kind ("WireGuard").
pub fn kind_label(kind: &NetworkKind) -> String {
    match kind {
        NetworkKind::Wireguard => "WireGuard".into(),
        NetworkKind::Tailscale => "Tailscale".into(),
        NetworkKind::Zerotier => "ZeroTier".into(),
        NetworkKind::Other(s) => s.clone(),
    }
}

/// "5 s ago", "3 min ago"... from a time in ms.
fn ago(ms: i64) -> SharedString {
    let now = chrono::Utc::now().timestamp_millis();
    crate::host_status::ago_text(Duration::from_millis(now.saturating_sub(ms).max(0) as u64))
}

/// State pill of a network (with its explanation as a tooltip).
pub fn state_pill(
    id: impl Into<gpui::ElementId>,
    state: NetState,
    cx: &gpui::App,
) -> impl IntoElement {
    let hint = state.hint();
    h_flex()
        .id(id.into())
        .flex_shrink_0()
        .child(ui::pill(state.label(), state_color(state, cx)))
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
}

/// The same, shorter (for the list).
fn state_pill_short(
    id: impl Into<gpui::ElementId>,
    state: NetState,
    cx: &gpui::App,
) -> impl IntoElement {
    let hint = format!("{}: {}", state.label(), state.hint());
    h_flex()
        .id(id.into())
        .flex_shrink_0()
        .child(ui::pill(state.short_label(), state_color(state, cx)))
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
}

/// The state of a network, from what the server said.
pub fn state_of(book: &NetBook, network: &Network) -> NetState {
    book.status(network.id)
        .map(|s| s.state(&network.kind))
        .unwrap_or(NetState::Unknown)
}

/// A WireGuard configuration as a `.conf` without keys but the peers'
/// public ones (to edit it as text).
fn conf_text(wg: &WireguardConfig) -> String {
    let mut out = String::from("[Interface]\n");
    out.push_str(&format!("# {}\n", t!("networks.form.conf_key_kept")));
    if !wg.addresses.is_empty() {
        out.push_str(&format!("Address = {}\n", wg.addresses.join(", ")));
    }
    if !wg.dns.is_empty() {
        out.push_str(&format!("DNS = {}\n", wg.dns.join(", ")));
    }
    if let Some(mtu) = wg.mtu {
        out.push_str(&format!("MTU = {mtu}\n"));
    }
    for p in &wg.peers {
        out.push_str("\n[Peer]\n");
        out.push_str(&format!("PublicKey = {}\n", p.public_key));
        if let Some(e) = &p.endpoint {
            out.push_str(&format!("Endpoint = {e}\n"));
        }
        if !p.allowed_ips.is_empty() {
            out.push_str(&format!("AllowedIPs = {}\n", p.allowed_ips.join(", ")));
        }
        if let Some(k) = p.persistent_keepalive {
            out.push_str(&format!("PersistentKeepalive = {k}\n"));
        }
    }
    out
}

/// Template for a new network.
const CONF_TEMPLATE: &str = "[Interface]\nAddress = 10.0.0.2/32\n# DNS = 10.0.0.1\n\n[Peer]\nPublicKey = \nEndpoint = vpn.example.com:51820\nAllowedIPs = 10.0.0.0/24\nPersistentKeepalive = 25\n";

pub struct NetworksView {
    model: Entity<AppModel>,
    book: Entity<NetBook>,
    selected: Option<Id>,
    /// Networks created or changed here that sync has not brought yet.
    pending: HashMap<Id, Row>,
    /// Public keys generated here (before sync brings them).
    generated: HashMap<Id, String>,
    /// Per account: networks billed to the user and the plan's maximum.
    usage: HashMap<Id, (u64, Option<u64>)>,
    /// Devices of the selected network.
    peers: Option<(Id, Result<Vec<NetPeer>, String>)>,
    loading_peers: bool,
    busy: bool,
    poll: Option<Task<()>>,
    /// A Tailscale network waiting for its login or approval: its state
    /// every 2 s until it settles.
    watching: Option<(Id, Task<()>)>,
    /// The detail panel (back to its top when another network is chosen).
    detail_scroll: gpui::ScrollHandle,
    _subs: Vec<Subscription>,
}

impl NetworksView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let book = NetBook::global(cx);
        let subs = vec![
            cx.observe_in(&model, window, |this, _, _, cx| {
                // What sync brought replaces what was pending.
                let known: Vec<Id> = this
                    .model
                    .read(cx)
                    .networks
                    .iter()
                    .map(|n| n.data.id)
                    .collect();
                this.pending.retain(|id, _| !known.contains(id));
                cx.notify();
            }),
            cx.observe(&book, |_, _, cx| cx.notify()),
            cx.subscribe_in(&model, window, |this, _, ev: &ModelEvent, window, cx| {
                if let ModelEvent::SessionChanged = ev {
                    this.selected = None;
                    this.peers = None;
                    this.pending.clear();
                    this.refresh(window, cx);
                }
            }),
        ];
        Self {
            model,
            book,
            selected: None,
            pending: HashMap::new(),
            generated: HashMap::new(),
            usage: HashMap::new(),
            peers: None,
            loading_peers: false,
            busy: false,
            poll: None,
            watching: None,
            detail_scroll: gpui::ScrollHandle::new(),
            _subs: subs,
        }
    }

    /// Entering the section: the plan's usage and every state again.
    pub fn refresh(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // The servers may have gained or lost private networks.
        let in_view: Vec<Id> = self
            .model
            .read(cx)
            .accounts_in_view()
            .into_iter()
            .map(|a| a.id())
            .collect();
        self.model.update(cx, |m, cx| {
            for id in in_view {
                m.refresh_server_info(id, cx);
            }
        });
        let accounts = self.model.read(cx).network_accounts();
        for account in accounts {
            let Some(api) = self.model.read(cx).api_of(Some(account)) else {
                continue;
            };
            runtime::run(
                cx,
                async move { api::usage(&api).await },
                move |this, res, cx| {
                    match res {
                        Ok(u) => {
                            this.usage.insert(account, u);
                        }
                        Err(e) => tracing::debug!(error = %e, "network usage"),
                    }
                    cx.notify();
                },
            );
        }
        let rows = self.rows(cx);
        for r in rows {
            self.refresh_state(&r, true, cx);
        }
        self.model.update(cx, |m, cx| m.sync_now(cx));
    }

    fn refresh_state(&mut self, row: &Row, force: bool, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(row.account)) else {
            return;
        };
        let id = row.network.id;
        self.book.update(cx, |b, cx| b.refresh(api, id, force, cx));
    }

    /// The networks on screen: those of the accounts with networks, plus
    /// the ones created here that sync has not brought yet.
    fn rows(&self, cx: &gpui::App) -> Vec<Row> {
        let m = self.model.read(cx);
        let accounts = m.network_accounts();
        let mut rows: Vec<Row> = m
            .networks
            .iter()
            .filter_map(|n| {
                let account = n.scope.account()?;
                accounts.contains(&account).then(|| Row {
                    account,
                    vault: m.vault_of(n),
                    network: n.data.clone(),
                    can_write: n.access.can_write(),
                    has_secret: n.meta.has_secret,
                })
            })
            .collect();
        for p in self.pending.values() {
            if !rows.iter().any(|r| r.network.id == p.network.id) {
                rows.push(p.clone());
            }
        }
        rows.sort_by_key(|r| r.network.name.to_lowercase());
        rows
    }

    fn row(&self, id: Id, cx: &gpui::App) -> Option<Row> {
        self.rows(cx).into_iter().find(|r| r.network.id == id)
    }

    fn vault_entry(&self, row: &Row, cx: &gpui::App) -> Option<VaultEntry> {
        self.model
            .read(cx)
            .vault_entry(row.account, row.vault?)
            .cloned()
    }

    fn select(&mut self, id: Id, cx: &mut Context<Self>) {
        if self.selected != Some(id) {
            self.selected = Some(id);
            self.peers = None;
            self.detail_scroll.set_offset(gpui::point(px(0.), px(0.)));
        }
        if let Some(row) = self.row(id, cx) {
            self.refresh_state(&row, false, cx);
        }
        cx.notify();
    }

    /// Something changed in the server: sync the account (the editors
    /// read the local store).
    fn changed(&mut self, account: Id, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| m.sync_account(account, cx));
        if let Some(api) = self.model.read(cx).api_of(Some(account)) {
            runtime::run(
                cx,
                async move { api::usage(&api).await },
                move |this, res, cx| {
                    if let Ok(u) = res {
                        this.usage.insert(account, u);
                        cx.notify();
                    }
                },
            );
        }
    }

    // ----- Actions -----

    fn up(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(row.account)) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let id = row.network.id;
        let kind = row.network.kind.clone();
        let name = row.network.name.clone();
        let tailnet = kind == NetworkKind::Tailscale;
        let zerotier = kind == NetworkKind::Zerotier;
        let async_join = tailnet || zerotier;
        let n2 = name.clone();
        let row2 = row.clone();
        runtime::run_in(
            cx,
            window,
            async move {
                if !async_join {
                    return api::up(&api, id).await.map_err(networks::error_text);
                }
                // `up` waits up to 10 s; joining can take a little longer.
                let mut st = api::up(&api, id).await.map_err(|e| {
                    if zerotier {
                        networks::zerotier_error_text(e, &n2)
                    } else {
                        networks::tailscale_error_text(e, &n2)
                    }
                })?;
                let until = Instant::now() + TAILNET_SETTLE;
                while st.state == "starting" && Instant::now() < until {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if let Ok(s) = api::status(&api, id).await {
                        st = s;
                    }
                }
                Ok(st)
            },
            move |this, res, window, cx| {
                this.busy = false;
                match res {
                    Ok(status) if zerotier => {
                        let state = status.state(&kind);
                        let summary = networks::zerotier_summary(&status, true);
                        let message = status.message.clone().unwrap_or_default();
                        let node_id = status
                            .node
                            .as_ref()
                            .and_then(|n| n.node_id.clone())
                            .unwrap_or_else(|| "—".to_string());
                        this.book.update(cx, |b, cx| b.set_status(id, status, cx));
                        match state {
                            NetState::Up => ui::success(
                                window,
                                cx,
                                t!("networks.zt.up_done", name = name, summary = summary),
                            ),
                            NetState::NeedsAuth => {
                                ui::notify(
                                    window,
                                    cx,
                                    ToastKind::Warning,
                                    t!("networks.zt.test.approval", name = name, node = node_id),
                                );
                                this.watch_login(&row2, window, cx);
                            }
                            NetState::Error => ui::error(
                                window,
                                cx,
                                t!("networks.ts.test.error", name = name, error = message),
                            ),
                            other => ui::notify(
                                window,
                                cx,
                                ToastKind::Warning,
                                format!("{} · {}", other.label_for(&kind), other.hint_for(&kind)),
                            ),
                        }
                    }
                    Ok(status) if tailnet => {
                        let state = status.state(&kind);
                        let summary = networks::tailnet_summary(&status, true);
                        let message = status.message.clone().unwrap_or_default();
                        let node = status
                            .node
                            .as_ref()
                            .and_then(|n| n.name.clone())
                            .unwrap_or_default();
                        this.book.update(cx, |b, cx| b.set_status(id, status, cx));
                        match state {
                            NetState::Up => ui::success(
                                window,
                                cx,
                                t!("networks.ts.up_done", name = name, summary = summary),
                            ),
                            NetState::NeedsLogin => {
                                ui::notify(
                                    window,
                                    cx,
                                    ToastKind::Warning,
                                    t!("networks.ts.test.login", name = name),
                                );
                                this.watch_login(&row2, window, cx);
                            }
                            NetState::NeedsApproval => {
                                ui::notify(
                                    window,
                                    cx,
                                    ToastKind::Warning,
                                    t!("networks.ts.test.approval", name = name, node = node),
                                );
                                this.watch_login(&row2, window, cx);
                            }
                            NetState::Error => ui::error(
                                window,
                                cx,
                                t!("networks.ts.test.error", name = name, error = message),
                            ),
                            other => ui::notify(
                                window,
                                cx,
                                ToastKind::Warning,
                                format!("{} · {}", other.label_for(&kind), other.hint()),
                            ),
                        }
                    }
                    Ok(status) => {
                        let state = status.state(&kind);
                        this.book.update(cx, |b, cx| b.set_status(id, status, cx));
                        match state {
                            NetState::Up => {
                                ui::success(window, cx, t!("networks.up.done", name = name))
                            }
                            NetState::Error => {
                                ui::error(window, cx, t!("networks.up.error", name = name))
                            }
                            other => ui::notify(
                                window,
                                cx,
                                ToastKind::Warning,
                                format!("{} · {}", other.label(), other.hint()),
                            ),
                        }
                    }
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            },
        );
    }

    fn down(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(row.account)) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let id = row.network.id;
        let api2 = api.clone();
        runtime::run_in(
            cx,
            window,
            async move { api::down(&api, id).await.map_err(networks::error_text) },
            move |this, res, window, cx| {
                this.busy = false;
                match res {
                    Ok(()) => {
                        this.book.update(cx, |b, cx| b.refresh(api2, id, true, cx));
                        ui::success(window, cx, t!("networks.down.done"));
                    }
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            },
        );
    }

    /// Follows a Tailscale login or approval: the state every 2 s until it
    /// is no longer pending (5 minutes at most, while this view lives).
    fn watch_login(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        let id = row.network.id;
        if self.watching.as_ref().is_some_and(|(w, _)| *w == id) {
            return;
        }
        let kind = row.network.kind.clone();
        let name = row.network.name.clone();
        let account = row.account;
        let deadline = Instant::now() + LOGIN_WAIT;
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(LOGIN_POLL).await;
                let go_on = this.update_in(cx, |this, window, cx| {
                    let state = this
                        .book
                        .read(cx)
                        .status(id)
                        .map(|s| s.state(&kind))
                        .unwrap_or(NetState::Unknown);
                    if !state.pending() && state != NetState::Unknown {
                        if state == NetState::Up {
                            let summary = this
                                .book
                                .read(cx)
                                .status(id)
                                .map(|s| networks::tailnet_summary(s, true))
                                .unwrap_or_default();
                            ui::success(
                                window,
                                cx,
                                t!("networks.ts.up_done", name = name, summary = summary),
                            );
                        }
                        return false;
                    }
                    if Instant::now() > deadline {
                        return false;
                    }
                    if let Some(api) = this.model.read(cx).api_of(Some(account)) {
                        this.book.update(cx, |b, cx| b.refresh(api, id, true, cx));
                    }
                    true
                });
                if !matches!(go_on, Ok(true)) {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.watching.as_ref().is_some_and(|(w, _)| *w == id) {
                    this.watching = None;
                }
                cx.notify();
            });
        });
        self.watching = Some((id, task));
        cx.notify();
    }

    /// "Open the login page": the browser, then the state every 2 s.
    fn open_login(&mut self, row: Row, url: String, window: &mut Window, cx: &mut Context<Self>) {
        cx.open_url(&url);
        self.watch_login(&row, window, cx);
    }

    /// Adds every device of a tailnet that is not a host yet (port 22, by
    /// its MagicDNS name).
    fn add_all_devices(
        &mut self,
        row: Row,
        devices: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = devices.len();
        let tasks: Vec<_> = devices
            .into_iter()
            .map(|(label, address)| {
                let host = Host {
                    id: Id::nil(),
                    label,
                    address,
                    group_id: None,
                    tags: Vec::new(),
                    settings: HostSettings {
                        network_id: Some(row.network.id),
                        ..Default::default()
                    },
                    notes: String::new(),
                    color: None,
                    os: None,
                    os_version: None,
                    favorite: false,
                    protocol: Default::default(),
                    icon: None,
                };
                let target = SaveTarget::Account {
                    account: row.account,
                    vault: row.vault,
                };
                self.model.update(cx, |m, cx| {
                    m.save_host(host, None, None, Some(SyncMode::Synced), Some(target), cx)
                })
            })
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let mut errors = Vec::new();
            for t in tasks {
                if let Err(e) = t.await {
                    errors.push(e.to_string());
                }
            }
            let _ = this.update_in(cx, |_, window, cx| {
                if errors.is_empty() {
                    ui::success(window, cx, tn!("networks.ts.devices.added_all", count));
                } else {
                    ui::error(window, cx, errors.join("; "));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn generate_key(
        &mut self,
        row: Row,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = self.model.read(cx).api_of(Some(row.account)) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let id = row.network.id;
        let account = row.account;
        runtime::run_in(
            cx,
            window,
            async move {
                api::generate_key(&api, id, replace)
                    .await
                    .map_err(networks::error_text)
            },
            move |this, res, window, cx| {
                this.busy = false;
                match res {
                    Ok(key) => {
                        this.generated.insert(id, key);
                        if let Some(p) = this.pending.get_mut(&id) {
                            p.has_secret = true;
                        }
                        ui::success(window, cx, t!("networks.key.generated"));
                        this.changed(account, cx);
                    }
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            },
        );
    }

    fn confirm_replace_key(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        ui::confirm(
            window,
            cx,
            t!("networks.key.replace_title"),
            t!("networks.key.replace_message"),
            t!("networks.key.replace_ok"),
            true,
            move |window, cx| {
                if let Some(v) = weak.upgrade() {
                    let row = row.clone();
                    v.update(cx, |v, cx| v.generate_key(row, true, window, cx));
                }
            },
        );
    }

    fn delete(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let hosts = self.hosts_using(row.network.id, cx).len();
        let message = if hosts > 0 {
            format!(
                "{} {}",
                t!("networks.delete.message", name = row.network.name),
                tn!("networks.delete.hosts", hosts)
            )
        } else {
            t!("networks.delete.message", name = row.network.name).to_string()
        };
        let weak = cx.entity().downgrade();
        ui::confirm(
            window,
            cx,
            t!("networks.delete.title"),
            message,
            t!("common.delete"),
            true,
            move |window, cx| {
                let Some(v) = weak.upgrade() else {
                    return;
                };
                let row = row.clone();
                v.update(cx, |this, cx| {
                    let Some(api) = this.model.read(cx).api_of(Some(row.account)) else {
                        return;
                    };
                    let id = row.network.id;
                    let name = row.network.name.clone();
                    let account = row.account;
                    runtime::run_in(
                        cx,
                        window,
                        async move { api::delete(&api, id).await.map_err(networks::error_text) },
                        move |this, res, window, cx| {
                            match res {
                                Ok(()) => {
                                    this.pending.remove(&id);
                                    if this.selected == Some(id) {
                                        this.selected = None;
                                    }
                                    ui::success(
                                        window,
                                        cx,
                                        t!("networks.delete.done", name = name),
                                    );
                                    this.changed(account, cx);
                                }
                                Err(e) => ui::error(window, cx, e),
                            }
                            cx.notify();
                        },
                    );
                });
            },
        );
    }

    fn load_peers(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(row.account)) else {
            return;
        };
        self.loading_peers = true;
        cx.notify();
        let id = row.network.id;
        let name = row.network.name.clone();
        let tailnet = row.network.kind == NetworkKind::Tailscale;
        let zerotier = row.network.kind == NetworkKind::Zerotier;
        runtime::run_in(
            cx,
            window,
            async move {
                api::peers(&api, id).await.map_err(|e| {
                    if zerotier {
                        networks::zerotier_error_text(e, &name)
                    } else if tailnet {
                        networks::tailscale_error_text(e, &name)
                    } else {
                        networks::error_text(e)
                    }
                })
            },
            move |this, res, _, cx| {
                this.loading_peers = false;
                if this.selected == Some(id) {
                    this.peers = Some((id, res));
                }
                cx.notify();
            },
        );
    }

    /// Hosts whose connections go through a network (own or inherited).
    fn hosts_using(&self, network: Id, cx: &gpui::App) -> Vec<(Id, String)> {
        let m = self.model.read(cx);
        m.hosts
            .iter()
            .filter(|h| m.host_network(h.data.id).is_some_and(|n| n.id == network))
            .map(|h| (h.data.id, h.data.label.clone()))
            .collect()
    }

    /// "Add host…" at an address of a device of the network.
    fn add_host(
        &mut self,
        row: Row,
        address: networks::HostAddress,
        label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tailnet = row.network.kind == NetworkKind::Tailscale;
        let zerotier = row.network.kind == NetworkKind::Zerotier;
        let addr = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if tailnet && address.exact {
                    "nas.tail1234.ts.net"
                } else if zerotier {
                    "10.147.20.10"
                } else {
                    "10.0.0.5"
                })
                .default_value(address.address.clone())
        });
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("networks.add_host.label_placeholder"))
                .default_value(if address.exact { label } else { String::new() })
        });
        ui::focus_later(if address.exact { &name } else { &addr }, window, cx);
        let (a2, n2) = (addr.clone(), name.clone());
        let model = self.model.clone();
        let hint = if tailnet && address.exact {
            t!("networks.ts.address_hint")
        } else if zerotier && address.exact {
            t!("networks.zt.address_hint")
        } else {
            t!(
                "networks.add_host.address_hint",
                source = address.source,
                network = row.network.name
            )
        };
        ui::open_form_dialog(
            window,
            cx,
            t!("networks.add_host.title", network = row.network.name),
            t!("networks.add_host.ok"),
            440.,
            move |_, cx| {
                v_flex()
                    .gap_3()
                    .child(ui::field_with_hint(
                        t!("networks.add_host.address"),
                        Input::new(&addr),
                        hint.clone(),
                        cx,
                    ))
                    .child(ui::field(t!("common.name"), Input::new(&name), cx))
                    .into_any_element()
            },
            move |window, cx| {
                let address = a2.read(cx).value().trim().to_string();
                if address.is_empty()
                    || address.ends_with('.')
                    || address.contains(char::is_whitespace)
                {
                    ui::error(window, cx, t!("networks.add_host.error_address"));
                    return false;
                }
                let label = Some(n2.read(cx).value().trim().to_string())
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| address.clone());
                let host = Host {
                    id: Id::nil(),
                    label: label.clone(),
                    address,
                    group_id: None,
                    tags: Vec::new(),
                    settings: HostSettings {
                        network_id: Some(row.network.id),
                        ..Default::default()
                    },
                    notes: String::new(),
                    color: None,
                    os: None,
                    os_version: None,
                    favorite: false,
                    protocol: Default::default(),
                    icon: None,
                };
                let target = SaveTarget::Account {
                    account: row.account,
                    vault: row.vault,
                };
                let task = model.update(cx, |m, cx| {
                    m.save_host(host, None, None, Some(SyncMode::Synced), Some(target), cx)
                });
                window
                    .spawn(cx, async move |cx| {
                        let res = task.await;
                        let _ = cx.update(|window, cx| match res {
                            Ok(_) => {
                                ui::success(window, cx, t!("networks.add_host.done", name = label))
                            }
                            Err(e) => ui::error(window, cx, e),
                        });
                    })
                    .detach();
                true
            },
        );
    }

    /// Add (`None`) or edit a network (`key_mode`: the Tailscale key
    /// choice to start with, "Use another key").
    fn open_form(
        &mut self,
        editing: Option<Row>,
        key_mode: Option<TsKeyMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = cx
            .new(|cx| NetworkForm::new(self.model.clone(), editing.clone(), key_mode, window, cx));
        if form.read(cx).destinations.is_empty() && editing.is_none() {
            ui::error(window, cx, t!("networks.form.no_vault"));
            return;
        }
        let weak = cx.entity().downgrade();
        let f2 = form.clone();
        ui::open_form_dialog(
            window,
            cx,
            if editing.is_some() {
                t!("networks.form.edit_title")
            } else {
                t!("networks.form.new_title")
            },
            t!("common.save"),
            620.,
            move |_, _| f2.clone().into_any_element(),
            move |window, cx| {
                let plan = match form.update(cx, |f, cx| f.plan(cx)) {
                    Ok(p) => p,
                    Err(e) => {
                        ui::error(window, cx, e);
                        return false;
                    }
                };
                if let Some(v) = weak.upgrade() {
                    v.update(cx, |v, cx| v.submit(plan, window, cx));
                }
                true
            },
        );
    }

    fn submit(&mut self, mut plan: SavePlan, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(plan.account)) else {
            ui::error(window, cx, t!("error.not_logged_in"));
            return;
        };
        self.busy = true;
        cx.notify();
        let account = plan.account;
        let generate = plan.generate;
        let replace = plan.replace;
        let creating = plan.vault.is_some();
        // A new Tailscale or ZeroTier network, or a new key/token: join it at once (Test).
        let join = matches!(
            plan.network.kind,
            NetworkKind::Tailscale | NetworkKind::Zerotier
        ) && (creating || plan.secret.is_some());
        let task = runtime::spawn(cx, async move {
            let res = match plan.vault {
                Some(vault) => api::create(&api, vault, &plan.network, plan.secret.as_ref()).await,
                None => {
                    let change = match (&plan.secret, plan.clear_secret) {
                        (Some(s), _) => api::SecretChange::Set(s),
                        (None, true) => api::SecretChange::Clear,
                        (None, false) => api::SecretChange::Keep,
                    };
                    api::update(&api, &plan.network, change).await
                }
            };
            if let Some(s) = plan.secret.as_mut() {
                s.zeroize();
            }
            let rec = res.map_err(networks::save_error_text)?;
            // The server makes the private key and keeps it.
            let key = if generate {
                match api::generate_key(&api, rec.data.id, replace).await {
                    Ok(k) => Some(Ok(k)),
                    Err(e) => Some(Err(networks::error_text(e))),
                }
            } else {
                None
            };
            Ok::<_, String>((rec, key))
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok((rec, key)) => {
                        let id = rec.data.id;
                        let name = rec.data.name.clone();
                        let mut has_secret = rec.meta.has_secret;
                        match key {
                            Some(Ok(k)) => {
                                this.generated.insert(id, k);
                                has_secret = true;
                            }
                            Some(Err(e)) => ui::error(window, cx, e),
                            None => {}
                        }
                        this.pending.insert(
                            id,
                            Row {
                                account,
                                vault: rec.meta.vault_id,
                                network: rec.data,
                                can_write: true,
                                has_secret,
                            },
                        );
                        this.selected = Some(id);
                        this.peers = None;
                        ui::success(
                            window,
                            cx,
                            if creating {
                                t!("networks.form.created", name = name)
                            } else {
                                t!("networks.form.saved", name = name)
                            },
                        );
                        if let Some(row) = this.pending.get(&id).cloned() {
                            if join {
                                this.up(row, window, cx);
                            } else {
                                this.refresh_state(&row, true, cx);
                            }
                        }
                        this.changed(account, cx);
                    }
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ----- Rendering -----

    fn render_usage(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let m = self.model.read(cx);
        let accounts = m.network_accounts();
        let multi = accounts.len() > 1;
        let theme = cx.theme();
        let lines: Vec<gpui::AnyElement> = accounts
            .iter()
            .filter_map(|a| {
                let (used, max) = *self.usage.get(a)?;
                let text = match max {
                    Some(max) => t!("networks.usage", used = used, max = max),
                    None => t!("networks.usage_unlimited", used = used),
                };
                let full = max.is_some_and(|max| used >= max);
                let who = multi
                    .then(|| {
                        m.account(*a)
                            .map(|acc| crate::accounts::AccountRow::new(&acc.info).label())
                    })
                    .flatten();
                Some(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(
                                    who.unwrap_or_else(|| t!("networks.usage_label").to_string()),
                                )
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_color(if full {
                                            theme.warning
                                        } else {
                                            theme.foreground
                                        })
                                        .child(text),
                                ),
                        )
                        .when_some(max.filter(|m| *m > 0), |this, max| {
                            let pct = (used as f32 / max as f32).min(1.0);
                            this.child(
                                div()
                                    .h(px(4.))
                                    .w_full()
                                    .rounded_full()
                                    .bg(theme.border)
                                    .child(
                                        div()
                                            .h_full()
                                            .rounded_full()
                                            .w(gpui::relative(pct))
                                            .bg(if full { theme.warning } else { theme.primary }),
                                    ),
                            )
                        })
                        .into_any_element(),
                )
            })
            .collect();
        (!lines.is_empty()).then(|| v_flex().gap_2().mb_3().children(lines).into_any_element())
    }

    fn render_list(&self, rows: &[Row], cx: &mut Context<Self>) -> gpui::AnyElement {
        let book = self.book.read(cx);
        let states: Vec<NetState> = rows.iter().map(|r| state_of(book, &r.network)).collect();
        let joinable: Vec<bool> = {
            let m = self.model.read(cx);
            rows.iter()
                .map(|r| m.network_kind_supported(r.account, &r.network.kind))
                .collect()
        };
        let vaults: Vec<String> = rows
            .iter()
            .map(|r| {
                self.vault_entry(r, cx)
                    .map(|v| v.label())
                    .unwrap_or_default()
            })
            .collect();
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .children(rows.iter().enumerate().map(|(i, r)| {
                let id = r.network.id;
                let active = self.selected == Some(id);
                let sub = if vaults[i].is_empty() {
                    kind_label(&r.network.kind)
                } else {
                    format!("{} · {}", kind_label(&r.network.kind), vaults[i])
                };
                h_flex()
                    .id(("network", i))
                    .p_3()
                    .gap_3()
                    .items_center()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(if active { theme.primary } else { theme.border })
                    .bg(theme.secondary)
                    .hover(|s| s.bg(theme.secondary_hover))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(id, cx)))
                    .child(
                        div()
                            .size(px(36.))
                            .flex_shrink_0()
                            .rounded(theme.radius)
                            .bg(crate::theme::color_for(&r.network.name))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                ui::icon(IconName::Network)
                                    .size(px(18.))
                                    .text_color(gpui::white()),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_sm()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(r.network.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(sub),
                            ),
                    )
                    .map(|this| {
                        if joinable[i] {
                            this.child(state_pill_short(("network-state", i), states[i], cx))
                        } else {
                            this.child(ui::pill(
                                t!("networks.state.cannot_join"),
                                theme.muted_foreground,
                            ))
                        }
                    })
            }))
            .into_any_element()
    }

    fn render_detail(
        &self,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let status: Option<NetStatus> = self.book.read(cx).status(row.network.id).cloned();
        let loading = self.book.read(cx).is_loading(row.network.id);
        let state = status
            .as_ref()
            .map(|s| s.state(&row.network.kind))
            .unwrap_or(NetState::Unknown);
        let vault = self.vault_entry(&row, cx).map(|v| v.label());
        let hosts = self.hosts_using(row.network.id, cx);
        let busy = self.busy;
        let editable = row.can_write;
        let wireguard = row.network.kind == NetworkKind::Wireguard;
        let tailnet = row.network.kind == NetworkKind::Tailscale;
        let zerotier = row.network.kind == NetworkKind::Zerotier;
        // The server can join it (a Tailscale network synced from a server
        // that can, seen through one that cannot).
        let available = self
            .model
            .read(cx)
            .network_kind_supported(row.account, &row.network.kind);
        let watching = self
            .watching
            .as_ref()
            .is_some_and(|(id, _)| *id == row.network.id);
        let hosts_all: Vec<(Id, String, String, Option<Id>)> = {
            let m = self.model.read(cx);
            m.hosts
                .iter()
                .map(|h| {
                    (
                        h.data.id,
                        h.data.label.clone(),
                        h.data.address.clone(),
                        h.data.settings.network_id,
                    )
                })
                .collect()
        };
        let wg = row.network.wireguard.clone().unwrap_or_default();
        let public_key = self
            .generated
            .get(&row.network.id)
            .cloned()
            .or_else(|| wg.public_key.clone())
            .or_else(|| {
                status
                    .as_ref()
                    .and_then(|s| s.node.as_ref()?.public_key.clone())
            });
        let has_key = row.has_secret || public_key.is_some();
        let theme = cx.theme();
        let mono = ui::mono_family(cx);
        let (r_up, r_down, r_edit, r_del, r_gen, r_rep, r_peers, r_ref) = (
            row.clone(),
            row.clone(),
            row.clone(),
            row.clone(),
            row.clone(),
            row.clone(),
            row.clone(),
            row.clone(),
        );
        let (r_login, r_key) = (row.clone(), row.clone());

        let header =
            h_flex()
                .gap_3()
                .items_center()
                .flex_wrap()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_xl()
                                        .font_semibold()
                                        .child(row.network.name.clone()),
                                )
                                .child(ui::pill(kind_label(&row.network.kind), theme.info)),
                        )
                        .child(div().text_sm().text_color(theme.muted_foreground).child(
                            match &vault {
                                Some(v) => t!("networks.detail.in_vault", vault = v),
                                None => SharedString::default(),
                            },
                        ))
                        .when(!row.network.description.trim().is_empty(), |this| {
                            this.child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(row.network.description.clone()),
                            )
                        }),
                )
                .when(editable, |this| {
                    this.child(
                        Button::new("network-edit")
                            .small()
                            .icon(ui::icon(IconName::Pencil))
                            .label(t!("common.edit"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.open_form(Some(r_edit.clone()), None, window, cx)
                            })),
                    )
                    .child(
                        Button::new("network-delete")
                            .small()
                            .danger()
                            .icon(ui::icon(IconName::Trash))
                            .label(t!("common.delete"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.delete(r_del.clone(), window, cx)
                            })),
                    )
                });

        // State in the server.
        let mut facts: Vec<(SharedString, String)> = Vec::new();
        if let Some(s) = &status {
            if wireguard {
                facts.push((
                    t!("networks.detail.handshake"),
                    match s.last_handshake_at {
                        Some(at) => ago(at).to_string(),
                        None => t!("networks.detail.never").to_string(),
                    },
                ));
            }
            if tailnet && s.state == "up" {
                facts.push((
                    t!("networks.ts.detail.summary"),
                    networks::tailnet_summary(s, true),
                ));
            }
            if tailnet {
                facts.push((
                    t!("networks.ts.detail.control"),
                    networks::control_server_label(
                        s.control_url.as_deref().or(row
                            .network
                            .tailscale
                            .as_ref()
                            .and_then(|t| t.control_url.as_deref())),
                    ),
                ));
                if let Some(v) = s.tailnet.clone().filter(|v| !v.is_empty()) {
                    facts.push((t!("networks.ts.detail.tailnet"), v));
                }
                if let Some(v) = s.magic_dns_suffix.clone().filter(|v| !v.is_empty()) {
                    facts.push((t!("networks.ts.detail.magic_dns"), v));
                }
                if zerotier {
                if let Some(zt) = &row.network.zerotier
                    && !zt.network_id.is_empty()
                {
                    facts.push((t!("networks.zt.detail.network_id"), zt.network_id.clone()));
                }
                if let Some(v) = s.tailnet.clone().filter(|v| !v.is_empty()) {
                    facts.push((t!("networks.zt.detail.name"), v));
                }
                if let Some(idn) = s.node.as_ref().and_then(|n| n.node_id.clone())
                    && !idn.is_empty()
                {
                    facts.push((t!("networks.zt.detail.node_id"), idn));
                }
            }
            if let Some(node) = &s.node {
                    let mut names: Vec<String> = Vec::new();
                    names.extend(node.name.clone());
                    if let Some(d) = node.dns_name.as_deref().map(|d| d.trim_end_matches('.'))
                        && !names.iter().any(|n| n == d)
                    {
                        names.push(d.to_string());
                    }
                    if !names.is_empty() {
                        facts.push((t!("networks.ts.detail.node"), names.join(" · ")));
                    }
                    if let Some(idn) = node.node_id.clone() {
                        facts.push((t!("networks.ts.detail.node_id"), idn));
                    }
                }
                if let Some(e) = s.ephemeral {
                    facts.push((
                        t!("networks.ts.detail.ephemeral"),
                        if e {
                            t!("networks.ts.detail.ephemeral_yes").to_string()
                        } else {
                            t!("networks.ts.detail.ephemeral_no").to_string()
                        },
                    ));
                }
            }
            if zerotier {
                if let Some(zt) = &row.network.zerotier
                    && !zt.network_id.is_empty()
                {
                    facts.push((t!("networks.zt.detail.network_id"), zt.network_id.clone()));
                }
                if let Some(v) = s.tailnet.clone().filter(|v| !v.is_empty()) {
                    facts.push((t!("networks.zt.detail.name"), v));
                }
                if let Some(idn) = s.node.as_ref().and_then(|n| n.node_id.clone())
                    && !idn.is_empty()
                {
                    facts.push((t!("networks.zt.detail.node_id"), idn));
                }
            }
            if let Some(node) = &s.node
                && !node.addresses.is_empty()
            {
                facts.push((
                    t!("networks.detail.node_addresses"),
                    node.addresses.join(", "),
                ));
            }
            if s.rx_bytes.is_some() || s.tx_bytes.is_some() {
                facts.push((
                    t!("networks.detail.traffic"),
                    format!(
                        "↓ {} · ↑ {}",
                        ui::format_bytes(s.rx_bytes.unwrap_or(0)),
                        ui::format_bytes(s.tx_bytes.unwrap_or(0))
                    ),
                ));
            }
            if let Some(n) = s.streams.filter(|n| *n > 0) {
                facts.push((t!("networks.detail.streams"), n.to_string()));
            }
        }
        let message = status
            .as_ref()
            .and_then(|s| s.message.clone())
            .filter(|m| !m.trim().is_empty())
            // A tailnet's login/approval and ZeroTier's approval are said below, in words.
            .filter(|_| {
                !(tailnet && matches!(state, NetState::NeedsLogin | NetState::NeedsApproval))
                    && !(zerotier && state == NetState::NeedsAuth)
            });
        let last_error = status
            .as_ref()
            .filter(|_| {
                (tailnet && state == NetState::Error)
                    || (zerotier && matches!(state, NetState::Error | NetState::NeedsAuth))
            })
            .and_then(|s| s.last_error.clone())
            .filter(|e| !message.as_deref().unwrap_or("").contains(e.as_str()));
        let auth_url = status
            .as_ref()
            .and_then(|s| s.node.as_ref()?.auth_url.clone())
            .filter(|u| !u.trim().is_empty());
        let node_name = status
            .as_ref()
            .and_then(|s| s.node.as_ref()?.name.clone())
            .unwrap_or_else(|| "—".to_string());
        let zt_node_id = status
            .as_ref()
            .and_then(|s| s.node.as_ref()?.node_id.clone())
            .filter(|id| !id.trim().is_empty());
        let zt_nwid = row
            .network
            .zerotier
            .as_ref()
            .map(|z| z.network_id.clone())
            .unwrap_or_else(|| "—".to_string());
        let r_zt_token = row.clone();
        let zerotier_box: Option<gpui::AnyElement> =
            (zerotier && available).then(|| match state {
                NetState::NeedsAuth => v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.warning)
                    .child(div().font_semibold().child(t!("networks.zt.approval.title")))
                    .child(
                        div()
                            .text_sm()
                            .child(t!("networks.zt.approval.text", nwid = zt_nwid)),
                    )
                    .when_some(zt_node_id.clone(), |this, nid| {
                        let copy_nid = nid.clone();
                        this.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_family(mono.clone())
                                        .px_2()
                                        .py_1()
                                        .rounded(theme.radius)
                                        .bg(theme.secondary)
                                        .child(nid),
                                )
                                .child(
                                    Button::new("zt-copy-node-id")
                                        .small()
                                        .icon(ui::icon(IconName::Copy))
                                        .label(t!("common.copy"))
                                        .on_click(move |_, window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_nid.clone(),
                                            ));
                                            ui::success(
                                                window,
                                                cx,
                                                t!("networks.zt.node_id_copied"),
                                            );
                                        }),
                                ),
                        )
                    })
                    .when(watching, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t!("networks.zt.approval.waiting")),
                        )
                    })
                    .when(editable, |this| {
                        this.child(
                            h_flex().child(
                                Button::new("zt-edit-token")
                                    .small()
                                    .icon(ui::icon(IconName::KeyRound))
                                    .label(t!("networks.zt.error.other_token"))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.open_form(
                                                Some(r_zt_token.clone()),
                                                Some(TsKeyMode::New),
                                                window,
                                                cx,
                                            )
                                        },
                                    )),
                            ),
                        )
                    })
                    .into_any_element(),
                NetState::Error if editable => h_flex()
                    .child(
                        Button::new("zt-new-token")
                            .small()
                            .icon(ui::icon(IconName::KeyRound))
                            .label(t!("networks.zt.error.other_token"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.open_form(
                                    Some(r_zt_token.clone()),
                                    Some(TsKeyMode::New),
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .into_any_element(),
                _ => div().into_any_element(),
            });
        // What a Tailscale login or approval needs, and "Use another key".
        let tailnet_box: Option<gpui::AnyElement> = (tailnet && available).then(|| match state {
            NetState::NeedsLogin => {
                let can_open = editable && auth_url.is_some();
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.warning)
                    .child(div().font_semibold().child(t!("networks.ts.login.title")))
                    .child(div().text_sm().child(if can_open {
                        t!("networks.ts.login.text")
                    } else {
                        t!("networks.ts.login.use_only")
                    }))
                    .when(watching, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t!("networks.ts.login.waiting")),
                        )
                    })
                    .when_some(auth_url.clone().filter(|_| can_open), |this, url| {
                        this.child(
                            h_flex().child(
                                Button::new("tailnet-login")
                                    .small()
                                    .primary()
                                    .icon(ui::icon(IconName::ExternalLink))
                                    .label(t!("networks.ts.login.open"))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.open_login(
                                                r_login.clone(),
                                                url.clone(),
                                                window,
                                                cx,
                                            )
                                        },
                                    )),
                            ),
                        )
                    })
                    .into_any_element()
            }
            NetState::NeedsApproval => v_flex()
                .gap_2()
                .p_3()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.warning)
                .child(
                    div()
                        .font_semibold()
                        .child(t!("networks.ts.approval.title")),
                )
                .child(
                    div()
                        .text_sm()
                        .child(t!("networks.ts.approval.text", node = node_name)),
                )
                .into_any_element(),
            NetState::Error if editable => h_flex()
                .child(
                    Button::new("tailnet-new-key")
                        .small()
                        .icon(ui::icon(IconName::KeyRound))
                        .label(t!("networks.ts.error.other_key"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_form(Some(r_key.clone()), Some(TsKeyMode::New), window, cx)
                        })),
                )
                .into_any_element(),
            _ => div().into_any_element(),
        });
        let state_card = ui::card(cx)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(div().font_semibold().child(t!("networks.detail.state")))
                    .child(state_pill("detail-state", state, cx))
                    .when(loading, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t!("common.loading")),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("network-refresh")
                            .small()
                            .ghost()
                            .icon(ui::icon(IconName::RefreshCw))
                            .tooltip(t!("common.refresh"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.refresh_state(&r_ref, true, cx)
                            })),
                    )
                    .when(editable && available, |this| {
                        this.child(
                            Button::new("network-up")
                                .small()
                                .primary()
                                .icon(ui::icon(IconName::Power))
                                .label(t!("networks.up.button"))
                                .tooltip(t!("networks.up.tooltip"))
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.up(r_up.clone(), window, cx)
                                })),
                        )
                        .child(
                            Button::new("network-down")
                                .small()
                                .icon(ui::icon(IconName::PowerOff))
                                .label(t!("networks.down.button"))
                                .disabled(busy || matches!(state, NetState::Down))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.down(r_down.clone(), window, cx)
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(if available {
                        state.hint_for(&row.network.kind)
                    } else if tailnet {
                        t!("networks.ts.unsupported").to_string()
                    } else if zerotier {
                        t!("networks.zt.unsupported").to_string()
                    } else {
                        t!("networks.unsupported_kind").to_string()
                    }),
            )
            .when_some(message, |this, m| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(if state == NetState::Error {
                            theme.danger
                        } else {
                            theme.muted_foreground
                        })
                        .child(m),
                )
            })
            .when_some(last_error, |this, e| {
                this.child(
                    div()
                        .text_xs()
                        .font_family(mono.clone())
                        .text_color(theme.muted_foreground)
                        .child(t!("networks.ts.error.details", error = e)),
                )
            })
            .children(tailnet_box)
            .children(zerotier_box)
            .children(facts.into_iter().map(|(k, v)| {
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .w(px(150.))
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground)
                            .child(k),
                    )
                    .child(div().min_w_0().child(v))
            }));

        // The server's public key, to add as a peer on the other side.
        let key_card = wireguard.then(|| {
            let allowed = wg.addresses.join(", ");
            ui::card(cx)
                .p_4()
                .gap_3()
                .child(div().font_semibold().child(t!("networks.key.title")))
                .map(|this| match public_key.clone() {
                    Some(key) => {
                        let copy = key.clone();
                        this.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .id("server-public-key")
                                        .flex_1()
                                        .min_w_0()
                                        .p_2()
                                        .rounded(theme.radius)
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(theme.border)
                                        .font_family(mono.clone())
                                        .text_sm()
                                        .child(key),
                                )
                                .child(
                                    Button::new("copy-public-key")
                                        .small()
                                        .icon(ui::icon(IconName::Copy))
                                        .label(t!("common.copy"))
                                        .on_click(move |_, window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy.clone(),
                                            ));
                                            ui::success(window, cx, t!("networks.key.copied"));
                                        }),
                                ),
                        )
                        .child(
                            div().text_sm().text_color(theme.muted_foreground).child(
                                if allowed.is_empty() {
                                    t!("networks.key.instructions_no_address")
                                } else {
                                    t!("networks.key.instructions", addresses = allowed)
                                },
                            ),
                        )
                    }
                    None if has_key => this.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(t!("networks.key.pending")),
                    ),
                    None => this.child(
                        div()
                            .text_sm()
                            .text_color(theme.warning)
                            .child(t!("networks.key.missing")),
                    ),
                })
                .when(editable, |this| {
                    this.child(h_flex().gap_2().child(if has_key {
                        Button::new("replace-key")
                            .small()
                            .icon(ui::icon(IconName::RefreshCw))
                            .label(t!("networks.key.replace"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.confirm_replace_key(r_rep.clone(), window, cx)
                            }))
                    } else {
                        Button::new("generate-key")
                            .small()
                            .primary()
                            .icon(ui::icon(IconName::KeyRound))
                            .label(t!("networks.key.generate"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.generate_key(r_gen.clone(), false, window, cx)
                            }))
                    }))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t!("networks.key.private_note")),
                )
        });

        // Configuration (no secrets).
        let config_card = wireguard.then(|| {
            let mut lines: Vec<(SharedString, String)> = vec![(
                t!("networks.detail.addresses"),
                if wg.addresses.is_empty() {
                    "—".into()
                } else {
                    wg.addresses.join(", ")
                },
            )];
            if !wg.dns.is_empty() {
                lines.push((t!("networks.detail.dns"), wg.dns.join(", ")));
            }
            if let Some(mtu) = wg.mtu {
                lines.push(("MTU".into(), mtu.to_string()));
            }
            ui::card(cx)
                .p_4()
                .gap_2()
                .child(
                    div()
                        .font_semibold()
                        .child(t!("networks.detail.configuration")),
                )
                .children(lines.into_iter().map(|(k, v)| {
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .w(px(150.))
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .child(k),
                        )
                        .child(div().min_w_0().child(v))
                }))
                .children(wg.peers.iter().map(|p| {
                    let key: String = p.public_key.chars().take(12).collect();
                    v_flex()
                        .mt_1()
                        .p_2()
                        .gap_0p5()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .text_sm()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().font_semibold().child(t!("networks.detail.peer")))
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{key}…")),
                                ),
                        )
                        .child(format!(
                            "{}: {}",
                            t!("networks.detail.endpoint"),
                            p.endpoint.clone().unwrap_or_else(|| "—".into())
                        ))
                        .child(format!(
                            "{}: {}",
                            t!("networks.detail.allowed_ips"),
                            if p.allowed_ips.is_empty() {
                                "—".into()
                            } else {
                                p.allowed_ips.join(", ")
                            }
                        ))
                        .when_some(p.persistent_keepalive, |this, k| {
                            this.child(format!("{}: {k} s", t!("networks.detail.keepalive")))
                        })
                }))
        });

        // Tailscale settings (no secrets).
        let tailscale_card = tailnet.then(|| {
            let ts = row.network.tailscale.clone().unwrap_or_default();
            let mut lines: Vec<(SharedString, String)> = vec![
                (
                    t!("networks.ts.detail.control"),
                    match &ts.control_url {
                        Some(u) => format!("Headscale · {u}"),
                        None => "Tailscale".to_string(),
                    },
                ),
                (
                    t!("networks.ts.form.hostname"),
                    ts.hostname.clone().unwrap_or_else(|| {
                        networks::default_tailscale_hostname(Some(row.network.id))
                    }),
                ),
                (
                    t!("networks.ts.form.tags"),
                    if ts.tags.is_empty() {
                        t!("networks.ts.detail.key_tags").to_string()
                    } else {
                        ts.tags.join(", ")
                    },
                ),
                (
                    t!("networks.ts.detail.ephemeral"),
                    match ts.ephemeral {
                        Some(true) => t!("networks.ts.detail.ephemeral_yes").to_string(),
                        Some(false) => t!("networks.ts.detail.ephemeral_no").to_string(),
                        None => t!("networks.ts.detail.ephemeral_default").to_string(),
                    },
                ),
            ];
            if editable {
                lines.push((
                    t!("networks.ts.form.key"),
                    if row.has_secret {
                        t!("networks.ts.detail.with_key").to_string()
                    } else {
                        t!("networks.ts.detail.without_key").to_string()
                    },
                ));
            }
            ui::card(cx)
                .p_4()
                .gap_2()
                .child(
                    div()
                        .font_semibold()
                        .child(t!("networks.detail.configuration")),
                )
                .children(lines.into_iter().map(|(k, v)| {
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .w(px(150.))
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .child(k),
                        )
                        .child(div().min_w_0().child(v))
                }))
        });

        // ZeroTier settings (no secrets).
        let zerotier_card = zerotier.then(|| {
            let zt = row.network.zerotier.clone().unwrap_or_default();
            let mut lines: Vec<(SharedString, String)> = vec![(
                t!("networks.zt.detail.network_id"),
                zt.network_id.clone(),
            )];
            if let Some(u) = zt.central_url.clone().filter(|u| !u.is_empty()) {
                lines.push((t!("networks.zt.detail.controller"), u));
            }
            if editable {
                lines.push((
                    t!("networks.zt.form.token"),
                    if row.has_secret {
                        t!("networks.zt.with_token").to_string()
                    } else {
                        t!("networks.zt.without_token").to_string()
                    },
                ));
            }
            ui::card(cx)
                .p_4()
                .gap_2()
                .child(
                    div()
                        .font_semibold()
                        .child(t!("networks.detail.configuration")),
                )
                .children(lines.into_iter().map(|(k, v)| {
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .w(px(150.))
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .child(k),
                        )
                        .child(div().min_w_0().child(v))
                }))
        });

        // Hosts that use it.
        let hosts_card = ui::card(cx)
            .p_4()
            .gap_2()
            .child(
                div()
                    .font_semibold()
                    .child(tn!("networks.detail.hosts", hosts.len())),
            )
            .when(hosts.is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(t!("networks.detail.no_hosts")),
                )
            })
            .child(
                h_flex().gap_1().flex_wrap().children(
                    hosts
                        .iter()
                        .map(|(_, l)| ui::pill(l.clone(), theme.muted_foreground)),
                ),
            );

        // Devices of the network, to add hosts at (WireGuard).
        let peers_card = (editable && available && !tailnet && !zerotier).then(|| {
            let peers = self
                .peers
                .as_ref()
                .filter(|(id, _)| *id == row.network.id)
                .map(|(_, p)| p.clone());
            let now = chrono::Utc::now().timestamp_millis();
            ui::card(cx)
                .p_4()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .font_semibold()
                                .child(t!("networks.peers.title")),
                        )
                        .child(
                            Button::new("network-peers")
                                .small()
                                .icon(ui::icon(IconName::Import))
                                .label(if peers.is_some() {
                                    t!("common.refresh")
                                } else {
                                    t!("networks.peers.show")
                                })
                                .disabled(self.loading_peers)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.load_peers(&r_peers, window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(if wireguard {
                            t!("networks.peers.hint_wireguard")
                        } else {
                            t!("networks.peers.hint")
                        }),
                )
                .map(|this| match peers {
                    None => this,
                    Some(Err(e)) => this.child(div().text_sm().text_color(theme.danger).child(e)),
                    Some(Ok(list)) if list.is_empty() => this.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(t!("networks.peers.empty")),
                    ),
                    Some(Ok(list)) => this.children(list.into_iter().enumerate().map(|(i, p)| {
                        let online = p.online.unwrap_or_else(|| {
                            p.last_seen
                                .is_some_and(|at| networks::handshake_fresh(at, now))
                        });
                        let seen = p.last_seen.map(ago);
                        let title = p.title();
                        let addresses = networks::host_addresses(&p);
                        h_flex()
                            .gap_3()
                            .items_center()
                            .flex_wrap()
                            .p_2()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .child(div().size(px(8.)).rounded_full().bg(if online {
                                theme.success
                            } else {
                                theme.muted_foreground
                            }))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_sm().font_semibold().child(title.clone()))
                                    .child(
                                        div().text_xs().text_color(theme.muted_foreground).child(
                                            match &seen {
                                                Some(s) => format!(
                                                    "{} · {}",
                                                    p.addresses.join(", "),
                                                    t!("networks.peers.seen", ago = s)
                                                ),
                                                None => p.addresses.join(", "),
                                            },
                                        ),
                                    ),
                            )
                            .children(addresses.into_iter().enumerate().map(|(j, a)| {
                                let row = row.clone();
                                let title = title.clone();
                                let label = if a.exact {
                                    t!("networks.peers.add_at", address = a.address)
                                } else {
                                    t!("networks.peers.add_in", subnet = a.source)
                                };
                                Button::new(("peer-add", i * 100 + j))
                                    .xsmall()
                                    .icon(ui::icon(IconName::ServerPlus))
                                    .label(label)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.add_host(
                                                row.clone(),
                                                a.clone(),
                                                title.clone(),
                                                window,
                                                cx,
                                            )
                                        },
                                    ))
                            }))
                    })),
                })
        });

        // Tailscale / ZeroTier: devices/members the server sees, to add as
        // hosts (marked once added).
        let devices_card = (editable && available && (tailnet || zerotier)).then(|| {
            let peers = self
                .peers
                .as_ref()
                .filter(|(id, _)| *id == row.network.id)
                .map(|(_, p)| p.clone());
            let net_id = row.network.id;
            let fresh: Vec<(String, String)> = match &peers {
                Some(Ok(list)) => list
                    .iter()
                    .filter(|p| p.imported_in(net_id, &hosts_all).is_none())
                    .filter_map(|p| {
                        let address = p.device_address()?;
                        Some((p.name.clone().unwrap_or_else(|| address.clone()), address))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let r_all = row.clone();
            let r_load = row.clone();
            ui::card(cx)
                .p_4()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .font_semibold()
                                .child(if zerotier {
                                    t!("networks.zt.members.title")
                                } else {
                                    t!("networks.ts.devices.title")
                                }),
                        )
                        .when(fresh.len() > 1, |this| {
                            let n = fresh.len();
                            let fresh = fresh.clone();
                            this.child(
                                Button::new("tailnet-add-all")
                                    .small()
                                    .primary()
                                    .icon(ui::icon(IconName::ServerPlus))
                                    .label(tn!("networks.ts.devices.add_all", n))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.add_all_devices(
                                                r_all.clone(),
                                                fresh.clone(),
                                                window,
                                                cx,
                                            )
                                        },
                                    )),
                            )
                        })
                        .child(
                            Button::new("network-peers")
                                .small()
                                .icon(ui::icon(IconName::Import))
                                .label(if peers.is_some() {
                                    t!("common.refresh")
                                } else {
                                    t!("networks.peers.show")
                                })
                                .disabled(self.loading_peers)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.load_peers(&r_load, window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t!("networks.ts.devices.hint")),
                )
                .map(|this| match peers {
                    None => this,
                    Some(Err(e)) => this.child(div().text_sm().text_color(theme.danger).child(e)),
                    Some(Ok(list)) if list.is_empty() => this.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(t!("networks.ts.devices.empty")),
                    ),
                    Some(Ok(list)) => this.children(list.into_iter().enumerate().map(|(i, p)| {
                        let online = p.online.unwrap_or(false);
                        let title = p.title();
                        let imported = p
                            .imported_in(net_id, &hosts_all)
                            .map(|(_, label, _, _)| label.clone());
                        let address = p.device_address();
                        let routes = p.host_routes();
                        let mut meta: Vec<String> = Vec::new();
                        meta.extend(address.clone().filter(|a| *a != title));
                        if !p.addresses.is_empty() {
                            meta.push(p.addresses.join(", "));
                        }
                        meta.extend(p.os.clone());
                        if !online && let Some(at) = p.last_seen {
                            meta.push(t!("networks.peers.seen", ago = ago(at)).to_string());
                        }
                        if !routes.is_empty() {
                            meta.push(
                                t!("networks.ts.devices.routes", routes = routes.join(", "))
                                    .to_string(),
                            );
                        }
                        let row_a = row.clone();
                        h_flex()
                            .gap_3()
                            .items_center()
                            .flex_wrap()
                            .p_2()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .child(div().size(px(8.)).rounded_full().bg(if online {
                                theme.success
                            } else {
                                theme.muted_foreground
                            }))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_semibold()
                                                    .mr_1()
                                                    .child(title.clone()),
                                            )
                                            .children(
                                                p.tags
                                                    .iter()
                                                    .map(|tag| ui::pill(tag.clone(), theme.info)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(meta.join(" · ")),
                                    ),
                            )
                            .map(|this| match (&imported, &address) {
                                (Some(label), _) => this.child(ui::pill(
                                    t!("networks.ts.devices.imported", name = label),
                                    theme.success,
                                )),
                                (None, Some(addr)) => {
                                    let a = networks::HostAddress {
                                        address: addr.clone(),
                                        exact: true,
                                        source: addr.clone(),
                                    };
                                    let (row, title) = (row_a.clone(), title.clone());
                                    this.child(
                                        Button::new(("device-add", i))
                                            .xsmall()
                                            .icon(ui::icon(IconName::ServerPlus))
                                            .label(t!("networks.ts.devices.add"))
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, window, cx| {
                                                    this.add_host(
                                                        row.clone(),
                                                        a.clone(),
                                                        title.clone(),
                                                        window,
                                                        cx,
                                                    )
                                                },
                                            )),
                                    )
                                }
                                (None, None) => this,
                            })
                            .children(routes.into_iter().enumerate().map(|(j, r)| {
                                let row = row_a.clone();
                                let a = networks::host_addresses(&NetPeer {
                                    addresses: vec![r.clone()],
                                    ..Default::default()
                                })
                                .into_iter()
                                .next()
                                .unwrap_or(
                                    networks::HostAddress {
                                        address: String::new(),
                                        exact: false,
                                        source: r.clone(),
                                    },
                                );
                                Button::new(("device-route", i * 100 + j))
                                    .xsmall()
                                    .icon(ui::icon(IconName::ServerPlus))
                                    .label(t!("networks.peers.add_in", subnet = r))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.add_host(
                                                row.clone(),
                                                a.clone(),
                                                String::new(),
                                                window,
                                                cx,
                                            )
                                        },
                                    ))
                            }))
                    })),
                })
        });

        let _ = window;
        v_flex()
            .gap_4()
            .max_w(px(820.))
            .child(header)
            .child(state_card)
            .children(key_card)
            .children(config_card)
            .children(tailscale_card)
            .children(zerotier_card)
            .child(hosts_card)
            .children(peers_card)
            .children(devices_card)
            .when(!editable, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(t!("networks.detail.read_only")),
                )
            })
            .into_any_element()
    }
}

impl Render for NetworksView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let supported = !self.model.read(cx).network_accounts().is_empty();
        if self
            .selected
            .is_none_or(|s| !rows.iter().any(|r| r.network.id == s))
            && let Some(first) = rows.first()
        {
            self.selected = Some(first.network.id);
        }
        // States of what is on screen, every POLL while it is.
        for r in &rows {
            self.refresh_state(r, false, cx);
        }
        if self.poll.is_none() && supported {
            self.poll = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(POLL).await;
                let _ = this.update(cx, |this, cx| {
                    this.poll = None;
                    cx.notify();
                });
            }));
        }
        let can_add = self.model.read(cx).network_accounts().iter().any(|a| {
            self.model.read(cx).account(*a).is_some_and(|acc| {
                acc.vaults.iter().any(VaultEntry::can_write) || acc.vaults.is_empty()
            })
        });
        let usage = self.render_usage(cx);
        let detail = self
            .selected
            .and_then(|id| rows.iter().find(|r| r.network.id == id).cloned())
            .map(|r| self.render_detail(r, window, cx));
        let list = (!rows.is_empty()).then(|| self.render_list(&rows, cx));
        let theme = cx.theme();
        let body: gpui::AnyElement = if !supported {
            ui::empty_state(
                IconName::Network,
                t!("networks.unsupported"),
                t!("networks.unsupported_hint"),
                cx,
            )
            .into_any_element()
        } else if rows.is_empty() {
            v_flex()
                .p_6()
                .gap_4()
                .children(usage)
                .child(ui::empty_state(
                    IconName::Network,
                    t!("networks.empty"),
                    t!("networks.empty_hint"),
                    cx,
                ))
                .into_any_element()
        } else {
            h_flex()
                .size_full()
                .items_start()
                .child(
                    div()
                        .w(px(320.))
                        .h_full()
                        .flex_shrink_0()
                        .border_r_1()
                        .border_color(theme.border)
                        .child(
                            v_flex()
                                .id("network-list")
                                .size_full()
                                .overflow_y_scroll()
                                .p_4()
                                .children(usage)
                                .children(list),
                        ),
                )
                .child(
                    div().flex_1().min_w_0().h_full().child(
                        v_flex()
                            .id("network-detail")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.detail_scroll)
                            .p_6()
                            .children(detail),
                    ),
                )
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(ui::section_header(
                t!("networks.title"),
                t!("networks.subtitle"),
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("refresh-networks")
                            .icon(ui::icon(IconName::RefreshCw))
                            .label(t!("common.refresh"))
                            .disabled(!supported)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.refresh(window, cx)
                            })),
                    )
                    .child(
                        Button::new("new-network")
                            .primary()
                            .icon(ui::icon(IconName::Plus))
                            .label(t!("networks.add"))
                            .disabled(!supported || !can_add || self.busy)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_form(None, None, window, cx)
                            })),
                    ),
                cx,
            ))
            .child(div().flex_1().min_h_0().child(body))
    }
}

// ----- Add / edit form -----

/// What the form decided: the request to send.
struct SavePlan {
    account: Id,
    /// Creating: the vault (editing: `None`).
    vault: Option<Id>,
    network: Network,
    /// `None`: keep (editing) or none yet.
    secret: Option<NetworkSecret>,
    /// Remove the stored secret (Tailscale: "Remove the key").
    clear_secret: bool,
    /// Ask the server for the private key afterwards.
    generate: bool,
    /// ...replacing the stored one.
    replace: bool,
}

/// Where a new network can go: a vault (Editor) of an account with
/// networks.
#[derive(Clone, PartialEq)]
struct Destination {
    account: Id,
    vault: Id,
    /// The vault is end-to-end encrypted: the network's key stays readable
    /// by the server (decision §9.3 of E2EE-SSO-AUDIT.md).
    e2ee: bool,
}

/// What an edit does with a Tailscale auth key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TsKeyMode {
    /// Keep the stored key (or none, if there is none).
    Keep,
    /// A new key (creating: the optional key).
    New,
    /// Remove the stored key (the next start needs a login).
    Remove,
}

struct NetworkForm {
    editing: Option<Row>,
    destinations: Vec<Destination>,
    destination: Option<ChoiceState<usize>>,
    /// Accounts whose server joins Tailscale networks.
    tailscale_accounts: Vec<Id>,
    /// Accounts whose server joins ZeroTier networks.
    zerotier_accounts: Vec<Id>,
    kind: NetworkKind,
    name: Entity<InputState>,
    description: Entity<InputState>,
    conf: Entity<TextareaState>,
    parsed: Option<Result<WgConf, String>>,
    /// The server makes the private key (when the `.conf` has none it
    /// always does).
    generate: bool,
    /// Whether the last parsed `.conf` had a private key.
    conf_has_key: Option<bool>,
    // Tailscale / Headscale.
    ts_headscale: bool,
    ts_url: Entity<InputState>,
    ts_key: Entity<InputState>,
    ts_key_mode: TsKeyMode,
    ts_hostname: Entity<InputState>,
    ts_tags: Entity<InputState>,
    /// The stored `ephemeral` (`None`: the default).
    ts_ephemeral: Option<bool>,
    /// The switch, once the user changed it.
    ts_ephemeral_set: Option<bool>,
    // ZeroTier.
    zt_network_id: Entity<InputState>,
    zt_central_url: Entity<InputState>,
    zt_token: Entity<InputState>,
    zt_token_mode: TsKeyMode,
    /// Editing a network of an end-to-end encrypted vault.
    editing_e2ee: bool,
    _subs: Vec<Subscription>,
}

impl NetworkForm {
    fn new(
        model: Entity<AppModel>,
        editing: Option<Row>,
        key_mode: Option<TsKeyMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let m = model.read(cx);
        let multi = m.network_accounts().len() > 1;
        let editing_e2ee = editing.as_ref().is_some_and(|r| {
            let personal = m.account(r.account).and_then(|a| a.info.user_id);
            r.vault
                .or(personal)
                .and_then(|v| m.vault_entry(r.account, v))
                .is_some_and(|v| v.vault.crypto == termoak_core::model::VaultCrypto::E2ee)
        });
        let tailscale_accounts: Vec<Id> = m
            .network_accounts()
            .into_iter()
            .filter(|a| m.network_kind_supported(*a, &NetworkKind::Tailscale))
            .collect();
        let zerotier_accounts: Vec<Id> = m
            .network_accounts()
            .into_iter()
            .filter(|a| m.network_kind_supported(*a, &NetworkKind::Zerotier))
            .collect();
        let mut destinations = Vec::new();
        let mut choices = Vec::new();
        if editing.is_none() {
            for account in m.network_accounts() {
                let Some(acc) = m.account(account) else {
                    continue;
                };
                let label = crate::accounts::AccountRow::new(&acc.info).label();
                for v in acc.vaults.iter().filter(|v| v.can_write()) {
                    choices.push(Choice::new(
                        if multi {
                            format!("{} · {label}", v.label())
                        } else {
                            v.label()
                        },
                        destinations.len(),
                    ));
                    destinations.push(Destination {
                        account,
                        vault: v.id(),
                        e2ee: v.vault.crypto == termoak_core::model::VaultCrypto::E2ee,
                    });
                }
            }
        }
        // The vault of the picker or the last one used, if it is offered.
        let preferred = match m.new_item_target() {
            SaveTarget::Account { account, vault } => destinations
                .iter()
                .position(|d| d.account == account && (vault.is_none() || Some(d.vault) == vault)),
            _ => None,
        }
        .unwrap_or(0);
        let destination = (!choices.is_empty() && editing.is_none())
            .then(|| ui::choice_state(choices, Some(&preferred), window, cx));
        let net = editing.as_ref().map(|r| r.network.clone());
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("networks.form.name_placeholder"))
                .default_value(net.as_ref().map(|n| n.name.clone()).unwrap_or_default())
        });
        let description = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("networks.form.description_placeholder"))
                .default_value(
                    net.as_ref()
                        .map(|n| n.description.clone())
                        .unwrap_or_default(),
                )
        });
        let conf_value = net
            .as_ref()
            .and_then(|n| n.wireguard.as_ref())
            .map(conf_text)
            .unwrap_or_default();
        let conf = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(8, 16)
                .placeholder(CONF_TEMPLATE)
                .default_value(conf_value)
        });
        let ts = net
            .as_ref()
            .and_then(|n| n.tailscale.clone())
            .unwrap_or_default();
        let ts_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://headscale.example.com")
                .default_value(ts.control_url.clone().unwrap_or_default())
        });
        let ts_key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("tskey-auth-… · hskey-auth-…")
        });
        let net_id = net.as_ref().map(|n| n.id);
        let ts_hostname = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!(
                    "networks.ts.form.hostname_auto",
                    name = networks::default_tailscale_hostname(net_id)
                ))
                .default_value(ts.hostname.clone().unwrap_or_default())
        });
        let ts_tags = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("tag:termoak")
                .default_value(ts.tags.join(", "))
        });
        let zt = net
            .as_ref()
            .and_then(|n| n.zerotier.clone())
            .unwrap_or_default();
        let zt_network_id = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("8056c2e21c000001")
                .default_value(zt.network_id.clone())
        });
        let zt_central_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://api.zerotier.com")
                .default_value(zt.central_url.clone().unwrap_or_default())
        });
        let zt_token = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("…"));
        let kind = net
            .as_ref()
            .map(|n| n.kind.clone())
            .unwrap_or(NetworkKind::Wireguard);
        let ts_key_mode = match (&editing, key_mode) {
            (_, Some(m)) => m,
            (Some(_), None) => TsKeyMode::Keep,
            (None, None) => TsKeyMode::New,
        };
        let zt_token_mode = ts_key_mode;
        if key_mode == Some(TsKeyMode::New) {
            if kind == NetworkKind::Zerotier {
                ui::focus_later(&zt_token, window, cx);
            } else {
                ui::focus_later(&ts_key, window, cx);
            }
        } else {
            ui::focus_later(&name, window, cx);
        }
        let subs = vec![
            cx.subscribe_in(&conf, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.reparse(cx);
                }
            }),
            cx.subscribe_in(&ts_key, window, |_, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            }),
        ];
        let mut form = Self {
            editing,
            destinations,
            destination,
            tailscale_accounts,
            zerotier_accounts,
            kind,
            name,
            description,
            conf,
            parsed: None,
            generate: true,
            conf_has_key: None,
            ts_headscale: ts.control_url.is_some(),
            ts_url,
            ts_key,
            ts_key_mode,
            ts_hostname,
            ts_tags,
            ts_ephemeral: ts.ephemeral,
            ts_ephemeral_set: None,
            zt_network_id,
            zt_central_url,
            zt_token,
            zt_token_mode,
            editing_e2ee,
            _subs: subs,
        };
        form.reparse(cx);
        form
    }

    fn reparse(&mut self, cx: &mut Context<Self>) {
        let text = self.conf.read(cx).value().to_string();
        self.parsed =
            (!text.trim().is_empty()).then(|| networks::parse_conf(&text).map_err(|e| e.message()));
        // A .conf with its own private key uses it; without, the server
        // makes one (decided again only when that changes, so the switch
        // keeps the user's choice while typing).
        let has_key = matches!(&self.parsed, Some(Ok(c)) if c.private_key.is_some());
        if self.conf_has_key != Some(has_key) {
            self.conf_has_key = Some(has_key);
            self.generate = !has_key && self.editing.as_ref().is_none_or(|r| !r.has_secret);
        }
        cx.notify();
    }

    fn import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("networks.form.import_prompt")),
        });
        let conf = self.conf.clone();
        let name = self.name.clone();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = rx.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                let text = match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() > 64 * 1024 => {
                        Err(t!("networks.form.import_too_big").to_string())
                    }
                    Ok(_) => std::fs::read_to_string(&path).map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                };
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let _ = cx.update(|window, cx| match text {
                    Ok(text) => {
                        conf.update(cx, |c, cx| c.set_value(text, window, cx));
                        if name.read(cx).value().trim().is_empty() {
                            name.update(cx, |n, cx| n.set_value(stem, window, cx));
                        }
                    }
                    Err(e) => ui::error(window, cx, e),
                });
            })
            .detach();
    }

    /// The destination chosen (creating), or the network's account
    /// (editing).
    fn target(&self, cx: &App) -> Result<(Id, Option<Id>), String> {
        match &self.editing {
            Some(r) => Ok((r.account, None)),
            None => {
                let ix = self
                    .destination
                    .as_ref()
                    .and_then(|d| ui::chosen(d, cx))
                    .unwrap_or(0);
                self.destinations
                    .get(ix)
                    .map(|d| (d.account, Some(d.vault)))
                    .ok_or_else(|| t!("networks.form.no_vault").to_string())
            }
        }
    }

    /// Whether the network will have an auth key after saving (for the
    /// default of "ephemeral").
    fn ts_key_after(&self, cx: &App) -> bool {
        let has_secret = self.editing.as_ref().is_some_and(|r| r.has_secret);
        match self.ts_key_mode {
            TsKeyMode::Keep => has_secret,
            TsKeyMode::Remove => false,
            TsKeyMode::New => {
                self.editing.is_some() || !self.ts_key.read(cx).value().trim().is_empty()
            }
        }
    }

    /// The request to send, or why not.
    fn plan(&mut self, cx: &mut Context<Self>) -> Result<SavePlan, String> {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err(t!("networks.form.error_name").to_string());
        }
        let description = self.description.read(cx).value().trim().to_string();
        let (account, vault) = self.target(cx)?;
        let mut network = match &self.editing {
            Some(r) => r.network.clone(),
            None => Network {
                id: Id::nil(),
                name: String::new(),
                kind: self.kind.clone(),
                description: String::new(),
                wireguard: None,
                tailscale: None,
                zerotier: None,
            },
        };
        network.name = name;
        network.description = description;
        if self.kind == NetworkKind::Tailscale {
            return self.plan_tailscale(account, vault, network, cx);
        }
        if self.kind == NetworkKind::Zerotier {
            return self.plan_zerotier(account, vault, network, cx);
        }
        self.reparse(cx);
        let parsed = match self.parsed.clone() {
            Some(Ok(c)) => c,
            Some(Err(e)) => return Err(e),
            None => return Err(t!("networks.form.error_conf").to_string()),
        };
        if parsed.private_key.is_none()
            && parsed.preshared_key.is_some()
            && self.editing.as_ref().is_some_and(|r| r.has_secret)
        {
            return Err(t!("networks.form.error_psk_needs_key").to_string());
        }
        network.kind = NetworkKind::Wireguard;
        let mut config = parsed.config.clone();
        // The server derives it from the private key.
        config.public_key = None;
        network.wireguard = Some(config);
        let secret = match (&parsed.private_key, self.generate) {
            (Some(k), false) => Some(NetworkSecret {
                private_key: Some(k.clone()),
                preshared_key: parsed.preshared_key.clone(),
                ..Default::default()
            }),
            // A preshared key alone (the server's key comes next).
            (_, true) if parsed.preshared_key.is_some() && vault.is_some() => Some(NetworkSecret {
                preshared_key: parsed.preshared_key.clone(),
                ..Default::default()
            }),
            _ => None,
        };
        let has_secret = self.editing.as_ref().is_some_and(|r| r.has_secret);
        Ok(SavePlan {
            account,
            vault,
            network,
            secret,
            clear_secret: false,
            generate: self.generate,
            replace: self.generate && has_secret,
        })
    }

    fn plan_tailscale(
        &mut self,
        account: Id,
        vault: Option<Id>,
        mut network: Network,
        cx: &mut Context<Self>,
    ) -> Result<SavePlan, String> {
        if !self.tailscale_accounts.contains(&account) {
            return Err(t!("networks.ts.unsupported").to_string());
        }
        let stored = network.tailscale.clone().unwrap_or_default();
        let url = self
            .ts_url
            .read(cx)
            .value()
            .trim()
            .trim_end_matches('/')
            .to_string();
        let hostname = self.ts_hostname.read(cx).value().trim().to_string();
        let config = termoak_core::model::TailscaleConfig {
            control_url: self.ts_headscale.then_some(url),
            hostname: Some(hostname).filter(|h| !h.is_empty()),
            tags: networks::parse_tags(&self.ts_tags.read(cx).value()),
            ephemeral: self.ts_ephemeral_set.or(stored.ephemeral),
        };
        let key = self.ts_key.read(cx).value().trim().to_string();
        let new_key = self.ts_key_mode == TsKeyMode::New && !key.is_empty();
        if self.ts_key_mode == TsKeyMode::New && key.is_empty() && self.editing.is_some() {
            return Err(t!("networks.ts.error.key_missing").to_string());
        }
        networks::tailscale_problem(&config, new_key.then_some(key.as_str()))?;
        network.kind = NetworkKind::Tailscale;
        network.tailscale = Some(config);
        Ok(SavePlan {
            account,
            vault,
            network,
            secret: new_key.then(|| NetworkSecret {
                auth_key: Some(key),
                ..Default::default()
            }),
            clear_secret: self.ts_key_mode == TsKeyMode::Remove,
            generate: false,
            replace: false,
        })
    }

    fn plan_zerotier(
        &mut self,
        account: Id,
        vault: Option<Id>,
        mut network: Network,
        cx: &mut Context<Self>,
    ) -> Result<SavePlan, String> {
        if !self.zerotier_accounts.contains(&account) {
            return Err(t!("networks.zt.unsupported").to_string());
        }
        let network_id = self
            .zt_network_id
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let central_url = self
            .zt_central_url
            .read(cx)
            .value()
            .trim()
            .trim_end_matches('/')
            .to_string();
        let config = termoak_core::model::ZerotierConfig {
            network_id,
            central_url: Some(central_url).filter(|u| !u.is_empty()),
        };
        let token = self.zt_token.read(cx).value().trim().to_string();
        let new_token = self.zt_token_mode == TsKeyMode::New && !token.is_empty();
        if self.zt_token_mode == TsKeyMode::New && token.is_empty() && self.editing.is_some() {
            return Err(t!("networks.zt.error.token_missing").to_string());
        }
        networks::zerotier_problem(&config, new_token.then_some(token.as_str()))?;
        network.kind = NetworkKind::Zerotier;
        network.zerotier = Some(config);
        Ok(SavePlan {
            account,
            vault,
            network,
            secret: new_token.then(|| NetworkSecret {
                api_token: Some(token),
                ..Default::default()
            }),
            clear_secret: self.zt_token_mode == TsKeyMode::Remove,
            generate: false,
            replace: false,
        })
    }

    fn render_wireguard(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editing = self.editing.is_some();
        let has_secret = self.editing.as_ref().is_some_and(|r| r.has_secret);
        let theme = cx.theme();
        let summary: gpui::AnyElement = match &self.parsed {
            None => div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("networks.form.conf_hint"))
                .into_any_element(),
            Some(Err(e)) => div()
                .text_xs()
                .text_color(theme.danger)
                .child(e.clone())
                .into_any_element(),
            Some(Ok(c)) => {
                let peers = c.config.peers.len();
                v_flex()
                    .gap_0p5()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(div().text_color(theme.success).child(t!(
                        "networks.form.conf_ok",
                        addresses = if c.config.addresses.is_empty() {
                            "—".to_string()
                        } else {
                            c.config.addresses.join(", ")
                        },
                        peers = peers
                    )))
                    .child(match (&c.private_key, has_secret) {
                        (Some(_), _) => t!("networks.form.key_from_conf"),
                        (None, true) => t!("networks.form.key_kept"),
                        (None, false) => t!("networks.form.key_generated"),
                    })
                    .when(c.preshared_key.is_some(), |this| {
                        this.child(t!("networks.form.psk_from_conf"))
                    })
                    .when(!c.ignored.is_empty(), |this| {
                        this.child(t!("networks.form.ignored", keys = c.ignored.join(", ")))
                    })
                    .into_any_element()
            }
        };
        let conf_has_key = matches!(&self.parsed, Some(Ok(c)) if c.private_key.is_some());
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground)
                                    .child(if editing {
                                        t!("networks.form.conf_edit")
                                    } else {
                                        t!("networks.form.conf")
                                    }),
                            )
                            .child(
                                Button::new("conf-template")
                                    .xsmall()
                                    .ghost()
                                    .label(t!("networks.form.template"))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.conf.update(cx, |c, cx| {
                                            c.set_value(CONF_TEMPLATE, window, cx)
                                        });
                                    })),
                            )
                            .child(
                                Button::new("conf-import")
                                    .xsmall()
                                    .icon(ui::icon(IconName::FileUp))
                                    .label(t!("networks.form.import"))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.import_file(window, cx)
                                    })),
                            ),
                    )
                    .child(Textarea::new(&self.conf))
                    .child(summary),
            )
            .when(conf_has_key, |this| {
                this.child(
                    Switch::new("generate-key")
                        .label(t!("networks.form.generate_instead"))
                        .checked(self.generate)
                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                            this.generate = *v;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    fn render_tailscale(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editing = self.editing.is_some();
        let has_secret = self.editing.as_ref().is_some_and(|r| r.has_secret);
        let headscale = self.ts_headscale;
        let key_mode = self.ts_key_mode;
        let key_after = self.ts_key_after(cx);
        let ephemeral = self
            .ts_ephemeral_set
            .or(self.ts_ephemeral)
            .unwrap_or(key_after);
        let ephemeral_note = if self.ts_ephemeral_set.is_some() || self.ts_ephemeral.is_some() {
            t!("networks.ts.form.ephemeral_set")
        } else if key_after {
            t!("networks.ts.form.ephemeral_default_on")
        } else {
            t!("networks.ts.form.ephemeral_default_off")
        };
        let net_id = self.editing.as_ref().map(|r| r.network.id);
        let theme = cx.theme();
        let toggle = |id: &'static str, label: SharedString, on: bool| {
            Button::new(id)
                .small()
                .label(label)
                .map(|b| if on { b.primary() } else { b.ghost() })
        };
        let key_hint = v_flex()
            .gap_0p5()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(t!("networks.ts.form.key_hint"))
            .child(if headscale {
                t!("networks.ts.form.key_hint_headscale")
            } else {
                t!("networks.ts.form.key_hint_tailscale")
            })
            .child(t!("networks.ts.form.key_hint_none"));
        let modes: Vec<(TsKeyMode, &'static str, SharedString)> = if !editing {
            Vec::new()
        } else if has_secret {
            vec![
                (
                    TsKeyMode::Keep,
                    "ts-key-keep",
                    t!("networks.ts.form.key_keep"),
                ),
                (TsKeyMode::New, "ts-key-new", t!("networks.ts.form.key_new")),
                (
                    TsKeyMode::Remove,
                    "ts-key-remove",
                    t!("networks.ts.form.key_remove"),
                ),
            ]
        } else {
            vec![
                (
                    TsKeyMode::Keep,
                    "ts-key-none",
                    t!("networks.ts.form.key_none"),
                ),
                (TsKeyMode::New, "ts-key-add", t!("networks.ts.form.key_add")),
            ]
        };
        let mode_hint = match (key_mode, has_secret) {
            (TsKeyMode::Keep, true) => t!("networks.ts.form.key_keep_hint"),
            (TsKeyMode::Keep, false) => t!("networks.ts.form.key_none_hint"),
            (TsKeyMode::Remove, _) => t!("networks.ts.form.key_remove_hint"),
            (TsKeyMode::New, _) => t!("networks.ts.form.key_new_hint"),
        };
        v_flex()
            .gap_3()
            .child(ui::field(
                t!("networks.ts.form.control"),
                h_flex()
                    .gap_2()
                    .child(
                        toggle("ts-control-tailscale", "Tailscale".into(), !headscale).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.ts_headscale = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        toggle("ts-control-headscale", "Headscale".into(), headscale).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.ts_headscale = true;
                                cx.notify();
                            }),
                        ),
                    ),
                cx,
            ))
            .when(headscale, |this| {
                this.child(ui::field_with_hint(
                    t!("networks.ts.form.control_url"),
                    Input::new(&self.ts_url),
                    t!("networks.ts.form.control_url_hint"),
                    cx,
                ))
            })
            .when(!modes.is_empty(), |this| {
                this.child(
                    ui::field(
                        t!("networks.ts.form.key"),
                        h_flex().gap_2().flex_wrap().children(modes.into_iter().map(
                            |(mode, id, label)| {
                                toggle(id, label, key_mode == mode).on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.ts_key_mode = mode;
                                        if mode == TsKeyMode::New {
                                            this.ts_key.update(cx, |k, cx| k.focus(window, cx));
                                        }
                                        cx.notify();
                                    },
                                ))
                            },
                        )),
                        cx,
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(mode_hint),
                    ),
                )
            })
            .when(key_mode == TsKeyMode::New, |this| {
                this.child(
                    ui::field(
                        if editing {
                            t!("networks.ts.form.key_new_label")
                        } else {
                            t!("networks.ts.form.key_optional")
                        },
                        Input::new(&self.ts_key).mask_toggle(),
                        cx,
                    )
                    .child(key_hint),
                )
            })
            .child(
                div()
                    .pt_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child(t!("networks.ts.form.advanced")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().flex_1().min_w_0().child(ui::field_with_hint(
                        t!("networks.ts.form.hostname"),
                        Input::new(&self.ts_hostname),
                        t!(
                            "networks.ts.form.hostname_hint",
                            name = networks::default_tailscale_hostname(net_id)
                        ),
                        cx,
                    )))
                    .child(div().flex_1().min_w_0().child(ui::field_with_hint(
                        t!("networks.ts.form.tags"),
                        Input::new(&self.ts_tags),
                        t!("networks.ts.form.tags_hint"),
                        cx,
                    ))),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("ts-ephemeral")
                            .label(t!("networks.ts.form.ephemeral"))
                            .checked(ephemeral)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.ts_ephemeral_set = Some(*v);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(ephemeral_note),
                    ),
            )
            .into_any_element()
    }

    fn render_zerotier(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editing = self.editing.is_some();
        let has_secret = self.editing.as_ref().is_some_and(|r| r.has_secret);
        let token_mode = self.zt_token_mode;
        let theme = cx.theme();
        let toggle = |id: &'static str, label: SharedString, on: bool| {
            Button::new(id)
                .small()
                .label(label)
                .map(|b| if on { b.primary() } else { b.ghost() })
        };
        let modes: Vec<(TsKeyMode, &'static str, SharedString)> = if !editing {
            Vec::new()
        } else if has_secret {
            vec![
                (
                    TsKeyMode::Keep,
                    "zt-tok-keep",
                    t!("networks.zt.form.token_keep"),
                ),
                (
                    TsKeyMode::New,
                    "zt-tok-new",
                    t!("networks.zt.form.token_new"),
                ),
                (
                    TsKeyMode::Remove,
                    "zt-tok-remove",
                    t!("networks.zt.form.token_remove"),
                ),
            ]
        } else {
            vec![
                (
                    TsKeyMode::Keep,
                    "zt-tok-none",
                    t!("networks.zt.form.token_none"),
                ),
                (
                    TsKeyMode::New,
                    "zt-tok-add",
                    t!("networks.zt.form.token_add"),
                ),
            ]
        };
        let mode_hint = match (token_mode, has_secret) {
            (TsKeyMode::Keep, true) => t!("networks.zt.form.token_keep_hint"),
            (TsKeyMode::Keep, false) => t!("networks.zt.form.token_none_hint"),
            (TsKeyMode::Remove, _) => t!("networks.zt.form.token_remove_hint"),
            (TsKeyMode::New, _) => t!("networks.zt.form.token_new_hint"),
        };
        v_flex()
            .gap_3()
            .child(ui::field_with_hint(
                t!("networks.zt.form.network_id"),
                Input::new(&self.zt_network_id),
                t!("networks.zt.form.network_id_hint"),
                cx,
            ))
            .when(!modes.is_empty(), |this| {
                this.child(
                    ui::field(
                        t!("networks.zt.form.token"),
                        h_flex().gap_2().flex_wrap().children(modes.into_iter().map(
                            |(mode, id, label)| {
                                toggle(id, label, token_mode == mode).on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.zt_token_mode = mode;
                                        if mode == TsKeyMode::New {
                                            this.zt_token.update(cx, |k, cx| k.focus(window, cx));
                                        }
                                        cx.notify();
                                    },
                                ))
                            },
                        )),
                        cx,
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(mode_hint),
                    ),
                )
            })
            .when(token_mode == TsKeyMode::New, |this| {
                this.child(ui::field_with_hint(
                    if editing {
                        t!("networks.zt.form.token_new_label")
                    } else {
                        t!("networks.zt.form.token_optional")
                    },
                    Input::new(&self.zt_token).mask_toggle(),
                    t!("networks.zt.form.token_hint"),
                    cx,
                ))
            })
            .child(
                div()
                    .pt_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child(t!("networks.ts.form.advanced")),
            )
            .child(ui::field_with_hint(
                t!("networks.zt.form.central_url"),
                Input::new(&self.zt_central_url),
                t!("networks.zt.form.central_url_hint"),
                cx,
            ))
            .into_any_element()
    }
}

impl Render for NetworkForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editing = self.editing.is_some();
        let kind = self.kind.clone();
        let tailscale_ok = !self.tailscale_accounts.is_empty();
        let zerotier_ok = !self.zerotier_accounts.is_empty();
        let body = if kind == NetworkKind::Tailscale {
            self.render_tailscale(cx)
        } else if kind == NetworkKind::Zerotier {
            self.render_zerotier(cx)
        } else {
            self.render_wireguard(cx)
        };
        let theme = cx.theme();
        let kind_button = |id: &'static str, label: SharedString, on: bool, enabled: bool| {
            Button::new(id)
                .small()
                .label(label)
                .map(|b| if on { b.primary() } else { b.ghost() })
                .disabled(!enabled)
        };
        let e2ee = self.editing_e2ee
            || self
                .destination
                .as_ref()
                .and_then(|d| ui::chosen(d, cx))
                .and_then(|i| self.destinations.get(i))
                .is_some_and(|d| d.e2ee);
        let warning = theme.warning;
        v_flex()
            .gap_3()
            .when(e2ee, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .p_2()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(warning)
                        .child(ui::icon(IconName::TriangleAlert).text_color(warning))
                        .child(div().text_sm().child(t!("vault_e2ee.network_form_warning"))),
                )
            })
            .when(!editing, |this| {
                this.child(ui::field(
                    t!("networks.form.kind"),
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(
                            kind_button(
                                "kind-wireguard",
                                "WireGuard".into(),
                                kind == NetworkKind::Wireguard,
                                true,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.kind = NetworkKind::Wireguard;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            kind_button(
                                "kind-tailscale",
                                if tailscale_ok {
                                    "Tailscale / Headscale".into()
                                } else {
                                    t!("networks.form.kind_unavailable", kind = "Tailscale")
                                },
                                kind == NetworkKind::Tailscale,
                                tailscale_ok,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.kind = NetworkKind::Tailscale;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            kind_button(
                                "kind-zerotier",
                                if zerotier_ok {
                                    "ZeroTier".into()
                                } else {
                                    t!("networks.form.kind_unavailable", kind = "ZeroTier")
                                },
                                kind == NetworkKind::Zerotier,
                                zerotier_ok,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.kind = NetworkKind::Zerotier;
                                    cx.notify();
                                },
                            )),
                        ),
                    cx,
                ))
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().flex_1().min_w_0().child(ui::field(
                        t!("common.name"),
                        Input::new(&self.name),
                        cx,
                    )))
                    .when_some(self.destination.clone(), |this, d| {
                        this.child(div().w(px(220.)).flex_shrink_0().child(ui::field(
                            t!("networks.form.vault"),
                            Select::new(&d),
                            cx,
                        )))
                    }),
            )
            .child(ui::field(
                t!("networks.form.description"),
                Input::new(&self.description),
                cx,
            ))
            .child(body)
            .child(div().text_xs().text_color(theme.muted_foreground).child(
                if kind == NetworkKind::Tailscale {
                    t!("networks.ts.form.secret_note")
                } else {
                    t!("networks.form.secret_note")
                },
            ))
    }
}

// ----- The "Network" field of the host and group editors -----

/// Choices of the "Network" field for a host or group in `place`: Direct
/// (or the group's, for hosts) and the networks of the same vault.
pub fn network_choices(
    m: &AppModel,
    place: (Scope, Option<Id>),
    for_host: bool,
) -> Vec<Choice<Option<Id>>> {
    // A host without its own network takes its group's (like the proxy).
    let none = if for_host {
        t!("networks.field.inherit")
    } else {
        t!("networks.field.direct")
    };
    let mut out = vec![Choice::new(none, None)];
    out.extend(m.networks_in(place).into_iter().map(|n| {
        Choice::new(
            format!("{} ({})", n.data.name, kind_label(&n.data.kind)),
            Some(n.data.id),
        )
    }));
    out
}

/// The field is offered: a place in an account whose server has networks,
/// or a host or group that already has one (to see it and keep it).
pub fn network_field_shown(m: &AppModel, place: (Scope, Option<Id>), current: Option<Id>) -> bool {
    match place.0 {
        Scope::Device => false,
        // The team may forbid private networks in its vaults (0.7 phase 4b).
        Scope::Account(a) => {
            let allowed = m
                .vault_entry_of_place(place)
                .is_none_or(|e| crate::access::gates(e.role(), e.vault.policy.as_ref()).networks);
            (m.networks_supported(a) && allowed) || current.is_some()
        }
    }
}

/// Help under the "Network" field: the chosen network's state in the
/// server (asking for it when needed), or what "Direct" means here (the
/// group's network, for hosts in a group that has one).
pub fn network_field_hint(
    model: &Entity<AppModel>,
    book: &Entity<NetBook>,
    place: (Scope, Option<Id>),
    chosen: Option<Id>,
    group: Option<Id>,
    cx: &mut gpui::App,
) -> SharedString {
    match chosen {
        Some(id) => {
            let (net, api) = {
                let m = model.read(cx);
                (
                    m.networks_in(place)
                        .into_iter()
                        .find(|n| n.data.id == id)
                        .map(|n| n.data.clone()),
                    place.0.account().and_then(|a| m.api_of(Some(a))),
                )
            };
            let Some(net) = net else {
                return t!("networks.field.unavailable");
            };
            if let Some(api) = api {
                book.update(cx, |b, cx| b.refresh(api, id, false, cx));
            }
            let book = book.read(cx);
            let state = state_of(book, &net);
            let mut text = format!("{} · {}", kind_label(&net.kind), state.label());
            if let Some(at) = book.status(id).and_then(|s| s.last_handshake_at) {
                text.push_str(" · ");
                text.push_str(&t!("networks.field.handshake", ago = ago(at)));
            }
            text.push_str(". ");
            text.push_str(&t!("networks.field.how"));
            text.into()
        }
        None => {
            let m = model.read(cx);
            let groups: Vec<&termoak_core::model::Group> = m
                .groups
                .iter()
                .filter(|g| g.scope == place.0 && m.vault_of(g) == place.1)
                .map(|g| &g.data)
                .collect();
            match networks::inherited_network(group, &groups) {
                Some(net) => {
                    let name = m
                        .network_record(net)
                        .map(|n| n.data.name.clone())
                        .unwrap_or_else(|| t!("networks.missing").to_string());
                    t!("networks.field.inherited", network = name)
                }
                None => t!("networks.field.direct_hint"),
            }
        }
    }
}

/// Hint under a host's address when its network (chosen, or its group's)
/// is a Tailscale one: what a tailnet address looks like.
pub fn tailnet_address_hint(
    model: &Entity<AppModel>,
    place: (Scope, Option<Id>),
    chosen: Option<Id>,
    group: Option<Id>,
    cx: &App,
) -> Option<SharedString> {
    let m = model.read(cx);
    let id = chosen.or_else(|| {
        let groups: Vec<&termoak_core::model::Group> = m
            .groups
            .iter()
            .filter(|g| g.scope == place.0 && m.vault_of(g) == place.1)
            .map(|g| &g.data)
            .collect();
        networks::inherited_network(group, &groups)
    })?;
    let net = m.network_record(id)?;
    (net.data.kind == NetworkKind::Tailscale).then(|| t!("networks.ts.address_hint"))
}
