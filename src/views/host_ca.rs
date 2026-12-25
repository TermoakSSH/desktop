//! Host certificates (0.8 phase E, docs-next/TEAMS-SECURITY.md §4.10): the
//! authority that vouches for the hosts of a team or of your own vaults
//! (shown under the CA for people of [`super::ca_panel`]) and "Host
//! certificate…" of one host.
//!
//! The server signs a host's key; the apps then trust that host without
//! asking, also after it is reinstalled and signed again.

use gpui::{
    App, AppContext, ClickEvent, ClipboardItem, Context, Entity, IntoElement, ParentElement,
    Render, SharedString, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::select::Select;
use gpui_component::{ActiveTheme, Disableable, Sizable, StyledExt, WindowExt, h_flex, v_flex};
use serde::Deserialize;
use serde_json::{Value, json};
use termoak_client::ApiClient;
use termoak_core::Id;
use termoak_core::access::{CaInfo, CaStatus, IssuedCertificate};

use super::ca_panel::{CaScope, encode, install_command};
use crate::runtime;
use crate::state::{AppModel, api_error};
use crate::ui::{self, Choice, ChoiceState, IconName};

const DAY_MS: i64 = 86_400_000;
/// Days before the end of a certificate when it is shown as "renew it".
const SOON_DAYS: i64 = 30;
/// Lengths offered (days).
const DAYS: [u32; 5] = [90, 180, 365, 730, 1825];

/// `GET …/ca/host`.
#[derive(Debug, Clone, Default, Deserialize)]
struct HostCaOverview {
    ca: Option<CaInfo>,
    #[serde(default)]
    previous: Vec<CaInfo>,
    /// `@cert-authority` lines for other SSH clients.
    #[serde(default)]
    known_hosts: Vec<String>,
    /// Certificates that are valid now.
    #[serde(default)]
    certificates: usize,
    #[serde(default)]
    can_manage: bool,
}

/// `GET /hosts/{id}/host-certificate`.
#[derive(Debug, Clone, Default, Deserialize)]
struct HostCertificateInfo {
    #[serde(default)]
    available: bool,
    #[serde(default)]
    can_sign: bool,
    #[serde(default)]
    certificate: Option<IssuedCertificate>,
}

/// `POST /hosts/{id}/host-certificate`.
#[derive(Debug, Clone, Deserialize)]
struct SignedHost {
    certificate: IssuedCertificate,
    script: String,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    install_error: Option<String>,
}

/// How a certificate is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertState {
    Valid,
    /// Ends within 30 days.
    Soon,
    Expired,
    Revoked,
}

pub fn cert_state(c: &IssuedCertificate, now: i64) -> CertState {
    if c.revoked_at.is_some() {
        CertState::Revoked
    } else if c.valid_before <= now {
        CertState::Expired
    } else if c.valid_before - now <= SOON_DAYS * DAY_MS {
        CertState::Soon
    } else {
        CertState::Valid
    }
}

/// The names of a certificate besides the host's address (which the server
/// always adds), lowercase and without duplicates.
pub fn extra_names(address: &str, text: &str) -> Vec<String> {
    let own = address.trim().to_lowercase();
    let mut out: Vec<String> = Vec::new();
    for n in text.split(|c: char| c == ',' || c.is_whitespace()) {
        let n = n.to_lowercase();
        if !n.is_empty() && n != own && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn state_label(c: &IssuedCertificate, now: i64, cx: &App) -> (SharedString, gpui::Hsla) {
    let theme = cx.theme();
    match cert_state(c, now) {
        CertState::Valid => (
            t!("ca.cert.until", time = ui::format_ms(c.valid_before)),
            theme.success,
        ),
        CertState::Soon => (
            t!("host_ca.cert.soon", time = ui::format_ms(c.valid_before)),
            theme.warning,
        ),
        CertState::Expired => (t!("ca.cert.expired"), theme.danger),
        CertState::Revoked => (t!("ca.cert.revoked"), theme.danger),
    }
}

/// A public key as sshd writes it.
fn is_public_key(text: &str) -> bool {
    text.starts_with("ssh-") || text.starts_with("ecdsa-")
}

/// Text in the app's code font with a copy button.
fn code_block(id: &'static str, text: String, copied: SharedString, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    let t2 = text.clone();
    h_flex()
        .gap_2()
        .items_start()
        .p_2()
        .rounded(theme.radius)
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .font_family(ui::mono_family(cx))
                .child(text),
        )
        .child(
            Button::new(id)
                .xsmall()
                .ghost()
                .icon(ui::icon(IconName::Copy))
                .tooltip(t!("common.copy"))
                .on_click(move |_: &ClickEvent, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(t2.clone()));
                    ui::success(window, cx, copied.clone());
                }),
        )
}

fn algorithm_choice(window: &mut Window, cx: &mut App) -> ChoiceState<&'static str> {
    ui::choice_state(
        vec![
            Choice::new(t!("ca.algorithm.ed25519"), "ed25519"),
            Choice::new(t!("ca.algorithm.ecdsa"), "ecdsa-p256"),
        ],
        Some(&"ed25519"),
        window,
        cx,
    )
}

// ----- The authority -----

pub struct HostCaPanel {
    model: Entity<AppModel>,
    account: Option<Id>,
    scope: CaScope,
    overview: Option<HostCaOverview>,
    error: Option<String>,
    busy: bool,
    algorithm: ChoiceState<&'static str>,
    certs: Vec<IssuedCertificate>,
    certs_error: Option<String>,
}

impl HostCaPanel {
    pub fn new(
        model: Entity<AppModel>,
        account: Option<Id>,
        scope: CaScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            model,
            account,
            scope,
            overview: None,
            error: None,
            busy: false,
            algorithm: algorithm_choice(window, cx),
            certs: Vec::new(),
            certs_error: None,
        };
        this.load(window, cx);
        this
    }

    fn api(&self, cx: &App) -> Option<ApiClient> {
        self.model.read(cx).api_of(self.account)
    }

    fn base(&self) -> String {
        format!("{}/host", self.scope.base())
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.api(cx) else {
            self.error = Some(t!("vaults.not_signed_in").to_string());
            return;
        };
        let base = self.base();
        runtime::run_in(
            cx,
            window,
            async move { api.get::<HostCaOverview>(&base).await.map_err(api_error) },
            |this, res, window, cx| {
                match res {
                    Ok(o) => {
                        let certs = o.can_manage && o.ca.is_some();
                        this.overview = Some(o);
                        this.error = None;
                        if certs {
                            this.load_certs(window, cx);
                        }
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
        );
    }

    fn load_certs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.api(cx) else {
            return;
        };
        let path = format!("{}/certificates?limit=200", self.base());
        runtime::run_in(
            cx,
            window,
            async move {
                api.get::<Vec<IssuedCertificate>>(&path)
                    .await
                    .map_err(api_error)
            },
            |this, res, _, cx| {
                match res {
                    Ok(list) => {
                        this.certs = list;
                        this.certs_error = None;
                    }
                    Err(e) => this.certs_error = Some(e),
                }
                cx.notify();
            },
        );
    }

    /// Sends a change, reloads and syncs (the vaults say whose certificates
    /// to trust).
    fn change(
        &mut self,
        fut: impl std::future::Future<Output = Result<Value, String>> + Send + 'static,
        ok: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        cx.notify();
        runtime::run_in(cx, window, fut, move |this, res, window, cx| {
            this.busy = false;
            match res {
                Ok(_) => {
                    ui::success(window, cx, ok);
                    this.load(window, cx);
                    let account = this.account.or(this.model.read(cx).current_account);
                    if let Some(a) = account {
                        this.model.update(cx, |m, cx| m.sync_account(a, cx));
                    }
                }
                Err(e) => ui::error(window, cx, e),
            }
            cx.notify();
        });
    }

    fn post(
        &mut self,
        path: String,
        body: Value,
        ok: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = self.api(cx) else {
            return;
        };
        self.change(
            async move { api.post::<Value>(&path, &body).await.map_err(api_error) },
            ok,
            window,
            cx,
        );
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let algorithm = ui::chosen(&self.algorithm, cx).unwrap_or("ed25519");
        let body = json!({"algorithm": algorithm});
        self.post(self.base(), body, t!("host_ca.created"), window, cx);
    }

    fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hours = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("720")
                .default_value("720")
        });
        let weak = cx.entity().downgrade();
        let h2 = hours.clone();
        ui::open_form_dialog(
            window,
            cx,
            t!("host_ca.rotate.title"),
            t!("ca.rotate.ok"),
            460.,
            move |_, cx| {
                v_flex()
                    .gap_3()
                    .child(div().text_sm().child(t!("host_ca.rotate.message")))
                    .child(ui::field_with_hint(
                        t!("ca.rotate.overlap"),
                        Input::new(&hours),
                        t!("host_ca.rotate.overlap_hint"),
                        cx,
                    ))
                    .into_any_element()
            },
            move |window, cx| {
                let text = h2.read(cx).value().trim().to_string();
                let Some(overlap) = text.parse::<u32>().ok().filter(|h| (1..=2160).contains(h))
                else {
                    ui::error(window, cx, t!("host_ca.rotate.overlap_error"));
                    return false;
                };
                if let Some(v) = weak.upgrade() {
                    v.update(cx, |this, cx| {
                        let path = format!("{}/rotate", this.base());
                        this.post(
                            path,
                            json!({"overlap_hours": overlap}),
                            t!("host_ca.rotated"),
                            window,
                            cx,
                        );
                    });
                }
                true
            },
        );
    }

    fn disable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let word = self.scope.confirm_word();
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder(word.clone()));
        let weak = cx.entity().downgrade();
        let t2 = typed.clone();
        let w2 = word.clone();
        ui::open_form_dialog(
            window,
            cx,
            t!("host_ca.disable.title"),
            t!("ca.disable.ok"),
            460.,
            move |_, cx| {
                v_flex()
                    .gap_3()
                    .child(div().text_sm().child(t!("host_ca.disable.message")))
                    .child(ui::field(
                        t!("ca.disable.type", word = word.clone()),
                        Input::new(&typed),
                        cx,
                    ))
                    .into_any_element()
            },
            move |window, cx| {
                let text = t2.read(cx).value().trim().to_string();
                if text != w2.trim() {
                    ui::error(window, cx, t!("ca.disable.mismatch"));
                    return false;
                }
                if let Some(v) = weak.upgrade() {
                    v.update(cx, |this, cx| {
                        let Some(api) = this.api(cx) else {
                            return;
                        };
                        let path = format!("{}?confirm={}", this.base(), encode(&text));
                        this.change(
                            async move { api.delete(&path).await.map_err(api_error) },
                            t!("host_ca.disabled"),
                            window,
                            cx,
                        );
                    });
                }
                true
            },
        );
    }

    fn revoke(&mut self, body: Value, window: &mut Window, cx: &mut Context<Self>) {
        let path = format!("{}/revoke", self.base());
        self.post(path, body, t!("host_ca.revoked"), window, cx);
    }

    fn revoke_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key =
            cx.new(|cx| InputState::new(window, cx).placeholder("ssh-ed25519 AAAA… root@web-1"));
        let reason = cx.new(|cx| InputState::new(window, cx).placeholder(t!("ca.revoke.reason")));
        let weak = cx.entity().downgrade();
        let (k2, r2) = (key.clone(), reason.clone());
        ui::open_form_dialog(
            window,
            cx,
            t!("host_ca.revoke_key.title"),
            t!("ca.revoke_key.ok"),
            520.,
            move |_, cx| {
                v_flex()
                    .gap_3()
                    .child(div().text_sm().child(t!("host_ca.revoke_key.message")))
                    .child(ui::field(t!("ca.revoke_key.key"), Input::new(&key), cx))
                    .child(ui::field(t!("ca.revoke.reason"), Input::new(&reason), cx))
                    .into_any_element()
            },
            move |window, cx| {
                let public_key = k2.read(cx).value().trim().to_string();
                if !is_public_key(&public_key) {
                    ui::error(window, cx, t!("ca.revoke_key.invalid"));
                    return false;
                }
                let reason = r2.read(cx).value().trim().to_string();
                if let Some(v) = weak.upgrade() {
                    v.update(cx, |this, cx| {
                        this.revoke(
                            json!({"public_key": public_key, "reason": (!reason.is_empty()).then_some(reason)}),
                            window,
                            cx,
                        )
                    });
                }
                true
            },
        );
    }

    fn render_ca(&self, o: &HostCaOverview, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let Some(ca) = &o.ca else {
            return v_flex()
                .gap_3()
                .child(div().text_sm().text_color(muted).child(t!("host_ca.none")))
                .when(o.can_manage, |this| {
                    this.child(
                        h_flex()
                            .gap_2()
                            .items_end()
                            .child(div().w(px(260.)).child(ui::field(
                                t!("ca.algorithm.label"),
                                Select::new(&self.algorithm),
                                cx,
                            )))
                            .child(
                                Button::new("hostca-create")
                                    .primary()
                                    .icon(ui::icon(IconName::ShieldPlus))
                                    .label(t!("host_ca.create"))
                                    .loading(self.busy)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.create(window, cx)
                                    })),
                            ),
                    )
                })
                .into_any_element();
        };
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(ui::pill(t!("ca.status.active"), theme.success))
                    .child(div().text_sm().font_medium().child(ca.algorithm.clone()))
                    .child(div().text_xs().text_color(muted).child(format!(
                        "{} · {}",
                        t!("ca.created_at", date = ui::format_ms(ca.created_at)),
                        tn!("host_ca.signed", o.certificates)
                    ))),
            )
            .child(ui::field(
                t!("ca.fingerprint"),
                code_block(
                    "hostca-fp",
                    ca.fingerprint.clone(),
                    t!("ca.copied.fingerprint"),
                    cx,
                ),
                cx,
            ))
            .children(
                o.previous
                    .iter()
                    .filter(|c| c.status == CaStatus::Retiring)
                    .map(|c| {
                        div().text_xs().text_color(theme.warning).child(t!(
                            "host_ca.retiring",
                            fingerprint = c.fingerprint.clone(),
                            date = c.retire_at.map(ui::format_ms).unwrap_or_default()
                        ))
                    }),
            )
            .child(div().text_sm().child(t!("host_ca.how")))
            .child(ui::field_with_hint(
                t!("host_ca.known_hosts"),
                code_block(
                    "hostca-known",
                    o.known_hosts.join("\n"),
                    t!("host_ca.copied.known_hosts"),
                    cx,
                ),
                t!("host_ca.known_hosts_hint"),
                cx,
            ))
            .when(o.can_manage, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("hostca-rotate")
                                .small()
                                .icon(ui::icon(IconName::RefreshCw))
                                .label(t!("ca.rotate.button"))
                                .loading(self.busy)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.rotate(window, cx)
                                })),
                        )
                        .child(
                            Button::new("hostca-disable")
                                .small()
                                .danger()
                                .icon(ui::icon(IconName::Ban))
                                .label(t!("ca.disable.button"))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.disable(window, cx)
                                })),
                        ),
                )
                .child(self.render_certs(cx))
            })
            .into_any_element()
    }

    fn render_certs(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let now = termoak_core::time::now_ms();
        let model = self.model.read(cx);
        let rows: Vec<_> = self
            .certs
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let name = c
                    .host_id
                    .and_then(|h| model.host_record(h))
                    .map(|h| h.data.label.clone())
                    .or_else(|| c.principals.first().cloned())
                    .unwrap_or_default();
                let (label, color) = state_label(c, now, cx);
                let live = matches!(cert_state(c, now), CertState::Valid | CertState::Soon);
                let serial = c.serial;
                h_flex()
                    .gap_2()
                    .py_1()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(
                        div()
                            .w(px(48.))
                            .text_color(muted)
                            .child(format!("#{serial}")),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(name.clone()))
                            .child(div().text_color(muted).child(c.principals.join(", "))),
                    )
                    .child(div().text_color(color).child(label))
                    .when(live, |this| {
                        this.child(
                            Button::new(("hostca-revoke", i))
                                .xsmall()
                                .ghost()
                                .icon(ui::icon(IconName::Ban))
                                .tooltip(t!("ca.revoke.serial"))
                                .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                                    let weak = cx.entity().downgrade();
                                    ui::confirm(
                                        window,
                                        cx,
                                        t!("ca.revoke.serial"),
                                        t!("host_ca.revoke.message", name = name.clone()),
                                        t!("ca.revoke_key.ok"),
                                        true,
                                        move |window, cx| {
                                            if let Some(v) = weak.upgrade() {
                                                v.update(cx, |v, cx| {
                                                    v.revoke(json!({"serial": serial}), window, cx)
                                                });
                                            }
                                        },
                                    );
                                })),
                        )
                    })
            })
            .collect();
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_semibold()
                            .child(t!("host_ca.certs.title")),
                    )
                    .child(
                        Button::new("hostca-revoke-key")
                            .xsmall()
                            .icon(ui::icon(IconName::KeyRound))
                            .label(t!("host_ca.revoke_key.button"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.revoke_key(window, cx)
                            })),
                    ),
            )
            .when_some(self.certs_error.clone(), |this, e| {
                this.child(div().text_xs().text_color(theme.danger).child(e))
            })
            .when(
                self.certs.is_empty() && self.certs_error.is_none(),
                |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("host_ca.certs.empty")),
                    )
                },
            )
            .children(rows)
            .into_any_element()
    }
}

impl Render for HostCaPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let body = match (&self.overview, &self.error) {
            (_, Some(e)) => div()
                .text_sm()
                .text_color(theme.danger)
                .child(e.clone())
                .into_any_element(),
            (Some(o), None) => {
                let o = o.clone();
                self.render_ca(&o, cx)
            }
            (None, None) => div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t!("common.loading"))
                .into_any_element(),
        };
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(ui::icon(IconName::Server).size(px(16.)))
                    .child(div().font_semibold().child(t!("host_ca.title"))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t!("host_ca.hint")),
            )
            .child(body)
    }
}

// ----- One host -----

/// How the certificate gets to the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignHow {
    /// The server installs it.
    Install,
    /// The server reads the key; you run the script.
    Script,
    /// You paste the host's key.
    Key,
}

/// The body of `POST /hosts/{id}/host-certificate` (`Err`: the key is
/// missing or is not one).
pub fn sign_body(
    how: SignHow,
    address: &str,
    names: &str,
    days: u32,
    key: &str,
) -> Result<Value, &'static str> {
    let mut body = json!({
        "principals": extra_names(address, names),
        "days": days,
        "install": how == SignHow::Install,
    });
    if how == SignHow::Key {
        let key = key.trim();
        if !is_public_key(key) {
            return Err("ca.revoke_key.invalid");
        }
        body["public_key"] = json!(key);
    }
    Ok(body)
}

/// "Host certificate…" of a host in an account's vault.
pub struct HostCertificateView {
    model: Entity<AppModel>,
    account: Id,
    host: Id,
    address: String,
    info: Option<HostCertificateInfo>,
    error: Option<String>,
    names: Entity<InputState>,
    days: ChoiceState<u32>,
    how: ChoiceState<SignHow>,
    key: Entity<InputState>,
    busy: bool,
    signed: Option<SignedHost>,
}

/// Opens it in a dialog.
pub fn open(
    model: Entity<AppModel>,
    account: Id,
    host: Id,
    label: String,
    address: String,
    window: &mut Window,
    cx: &mut App,
) {
    let view =
        cx.new(|cx| HostCertificateView::new(model, account, host, address.clone(), window, cx));
    window.open_dialog(cx, move |d, _, _| {
        d.title(t!("host_ca.sign.title", name = label.clone()))
            .w(px(580.))
            .child(view.clone())
    });
}

impl HostCertificateView {
    fn new(
        model: Entity<AppModel>,
        account: Id,
        host: Id,
        address: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let names =
            cx.new(|cx| InputState::new(window, cx).placeholder("web-1, web-1.example.com"));
        let days = ui::choice_state(
            DAYS.iter()
                .map(|d| {
                    let label = match d {
                        365 | 730 | 1825 => tn!("host_ca.sign.years", d / 365),
                        d => tn!("access.duration.days", *d),
                    };
                    Choice::new(label, *d)
                })
                .collect(),
            Some(&365),
            window,
            cx,
        );
        let how = ui::choice_state(
            vec![
                Choice::new(t!("host_ca.sign.how_install"), SignHow::Install),
                Choice::new(t!("host_ca.sign.how_script"), SignHow::Script),
                Choice::new(t!("host_ca.sign.how_key"), SignHow::Key),
            ],
            Some(&SignHow::Install),
            window,
            cx,
        );
        cx.observe(&how, |_, _, cx| cx.notify()).detach();
        let key =
            cx.new(|cx| InputState::new(window, cx).placeholder("ssh-ed25519 AAAA… root@web-1"));
        let this = Self {
            model,
            account,
            host,
            address,
            info: None,
            error: None,
            names,
            days,
            how,
            key,
            busy: false,
            signed: None,
        };
        this.load(window, cx);
        this
    }

    fn path(&self) -> String {
        format!("/api/v1/hosts/{}/host-certificate", self.host)
    }

    fn load(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(self.account)) else {
            return;
        };
        let path = self.path();
        runtime::run_in(
            cx,
            window,
            async move {
                api.get::<HostCertificateInfo>(&path)
                    .await
                    .map_err(api_error)
            },
            |this, res, window, cx| {
                match res {
                    Ok(info) => {
                        if let Some(c) = &info.certificate {
                            let extra = extra_names(&this.address, &c.principals.join(","));
                            this.names
                                .update(cx, |i, cx| i.set_value(extra.join(", "), window, cx));
                        }
                        this.info = Some(info);
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
        );
    }

    fn sign(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(self.account)) else {
            return;
        };
        let body = match sign_body(
            ui::chosen(&self.how, cx).unwrap_or(SignHow::Install),
            &self.address,
            self.names.read(cx).value().as_ref(),
            ui::chosen(&self.days, cx).unwrap_or(365),
            self.key.read(cx).value().as_ref(),
        ) {
            Ok(b) => b,
            Err(e) => {
                ui::error(window, cx, t!(e));
                return;
            }
        };
        let path = self.path();
        self.busy = true;
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move {
                api.post::<SignedHost>(&path, &body)
                    .await
                    .map_err(api_error)
            },
            |this, res, window, cx| {
                this.busy = false;
                match res {
                    Ok(s) => this.signed = Some(s),
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            },
        );
    }

    fn render_signed(&self, s: &SignedHost, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let command = install_command(&s.script);
        v_flex()
            .gap_3()
            .child(if s.installed {
                div()
                    .text_sm()
                    .text_color(theme.success)
                    .child(t!("host_ca.sign.installed"))
            } else {
                div().text_sm().child(t!("host_ca.sign.done"))
            })
            .when_some(s.install_error.clone(), |this, e| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.warning)
                        .child(t!("host_ca.sign.install_failed", error = e)),
                )
            })
            .child(cert_summary(&s.certificate, cx))
            .when(!s.installed, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t!("host_ca.sign.script_hint")),
                )
                .child(
                    h_flex().child(
                        Button::new("hostcert-copy")
                            .primary()
                            .small()
                            .icon(ui::icon(IconName::Copy))
                            .label(t!("ca.install.copy"))
                            .on_click(move |_: &ClickEvent, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                                ui::success(window, cx, t!("ca.copied.install"));
                            }),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_form(&self, info: &HostCertificateInfo, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        let current = match &info.certificate {
            Some(c) => cert_summary(c, cx),
            None => div()
                .text_sm()
                .text_color(muted)
                .child(t!("host_ca.cert.none")),
        };
        if !info.can_sign {
            return v_flex()
                .gap_3()
                .child(current)
                .child(div().text_sm().child(if info.available {
                    t!("host_ca.sign.managers_only")
                } else {
                    t!("host_ca.sign.no_ca")
                }))
                .into_any_element();
        }
        let how = ui::chosen(&self.how, cx).unwrap_or(SignHow::Install);
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("host_ca.sign.hint")),
            )
            .child(current)
            .child(ui::field_with_hint(
                t!("host_ca.sign.names"),
                Input::new(&self.names),
                t!("host_ca.sign.names_hint", address = self.address.clone()),
                cx,
            ))
            .child(ui::field(
                t!("host_ca.sign.days"),
                Select::new(&self.days),
                cx,
            ))
            .child(ui::field_with_hint(
                t!("host_ca.sign.how"),
                Select::new(&self.how),
                match how {
                    SignHow::Install => t!("host_ca.sign.how_install_hint"),
                    SignHow::Script => t!("host_ca.sign.how_script_hint"),
                    SignHow::Key => t!("host_ca.sign.how_key_hint"),
                },
                cx,
            ))
            .when(how == SignHow::Key, |this| {
                this.child(ui::field_with_hint(
                    t!("host_ca.sign.key"),
                    Input::new(&self.key),
                    t!("host_ca.sign.key_hint"),
                    cx,
                ))
            })
            .child(
                h_flex().justify_end().child(
                    Button::new("hostcert-sign")
                        .primary()
                        .icon(ui::icon(IconName::ShieldCheck))
                        .label(if info.certificate.is_some() {
                            t!("host_ca.sign.renew")
                        } else {
                            t!("host_ca.sign.ok")
                        })
                        .loading(self.busy)
                        .disabled(self.busy)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.sign(window, cx)),
                        ),
                ),
            )
            .into_any_element()
    }
}

/// State, names and key of a certificate.
fn cert_summary(c: &IssuedCertificate, cx: &App) -> gpui::Div {
    let muted = cx.theme().muted_foreground;
    let (label, color) = state_label(c, termoak_core::time::now_ms(), cx);
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(ui::pill(label, color))
                .child(div().text_sm().child(c.principals.join(", "))),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .font_family(ui::mono_family(cx))
                .child(c.key_fingerprint.clone()),
        )
}

impl Render for HostCertificateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(s) = self.signed.clone() {
            return self.render_signed(&s, cx);
        }
        let theme = cx.theme();
        match (&self.info, &self.error) {
            (_, Some(e)) => div()
                .text_sm()
                .text_color(theme.danger)
                .child(e.clone())
                .into_any_element(),
            (Some(i), None) => {
                let i = i.clone();
                self.render_form(&i, cx)
            }
            (None, None) => div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t!("common.loading"))
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cert(valid_before: i64, revoked_at: Option<i64>) -> IssuedCertificate {
        serde_json::from_value(json!({
            "serial": 7, "ca_id": Id::nil(), "user_id": Id::nil(), "purpose": "host",
            "key_fingerprint": "SHA256:x", "key_id": "termoak-host:web:7", "principals": ["web-1"],
            "valid_after": 0, "valid_before": valid_before, "created_at": 0, "revoked_at": revoked_at,
        }))
        .unwrap()
    }

    #[test]
    fn certificates_say_when_to_renew() {
        let now = 1_000 * DAY_MS;
        assert_eq!(
            cert_state(&cert(now + 200 * DAY_MS, None), now),
            CertState::Valid
        );
        assert_eq!(
            cert_state(&cert(now + 10 * DAY_MS, None), now),
            CertState::Soon
        );
        assert_eq!(cert_state(&cert(now, None), now), CertState::Expired);
        assert_eq!(
            cert_state(&cert(now + DAY_MS, Some(1)), now),
            CertState::Revoked
        );
    }

    #[test]
    fn signing_asks_what_the_form_says() {
        let b = sign_body(
            SignHow::Install,
            "Web-1.example.com",
            "web-1 WEB-1.example.com, 10.0.0.5,web-1",
            365,
            "ignored",
        )
        .unwrap();
        assert_eq!(b["principals"], json!(["web-1", "10.0.0.5"]));
        assert_eq!(b["install"], true);
        assert!(b.get("public_key").is_none());
        let b = sign_body(SignHow::Key, "h", "", 90, " ssh-ed25519 AAAA ").unwrap();
        assert_eq!(
            (&b["public_key"], &b["install"]),
            (&json!("ssh-ed25519 AAAA"), &json!(false))
        );
        assert!(sign_body(SignHow::Key, "h", "", 90, "nope").is_err());
    }
}
