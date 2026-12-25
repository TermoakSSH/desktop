//! Cloud integrations: the servers of a Hetzner Cloud, DigitalOcean or Vultr
//! account, or of a Proxmox VE cluster, synced into a vault by the Termoak
//! server (0.8). The API token is stored encrypted there and never comes
//! back. The rules without the interface are in `cloud_model.rs`.

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement;
use gpui_component::select::{Select, SelectEvent};
use gpui_component::{ActiveTheme, Disableable, Sizable, StyledExt, WindowExt, h_flex, v_flex};
use serde_json::{Map, Value, json};
use termoak_client::ClientError;
use termoak_core::Id;
use termoak_client::{SaveTarget, Scope};
use termoak_core::store::CloudIntegration;

use crate::cloud_model::{self as model, PROVIDERS, PROXMOX};
use crate::runtime;
use crate::state::{AppModel, api_error};
use crate::ui::{self, Choice, ChoiceState, IconName};

const PATH: &str = "/api/v1/cloud/integrations";

/// An integration and the account it is in.
#[derive(Clone)]
struct Row {
    account: Id,
    item: CloudIntegration,
}

fn ago(ms: i64) -> SharedString {
    let now = chrono::Utc::now().timestamp_millis();
    crate::host_status::ago_text(Duration::from_millis(now.saturating_sub(ms).max(0) as u64))
}

fn every_text(minutes: i64) -> SharedString {
    match minutes as u64 {
        0 => t!("cloud.every.off"),
        m if m % 1440 == 0 => tn!("cloud.every.days", m / 1440),
        m if m % 60 == 0 => tn!("cloud.every.hours", m / 60),
        m => tn!("cloud.every.minutes", m),
    }
}

fn token_help(provider: &str) -> SharedString {
    match provider {
        "hetzner" => t!("cloud.token_help.hetzner"),
        "digitalocean" => t!("cloud.token_help.digitalocean"),
        "vultr" => t!("cloud.token_help.vultr"),
        _ => t!("cloud.token_help.proxmox"),
    }
}

pub struct CloudSyncView {
    model: Entity<AppModel>,
    rows: Vec<Row>,
    loading: bool,
    error: Option<String>,
    /// Integration with something going on.
    busy: Option<Id>,
}

impl CloudSyncView {
    fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            model,
            rows: Vec::new(),
            loading: false,
            error: None,
            busy: None,
        };
        view.refresh(window, cx);
        view
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let m = self.model.read(cx);
        let apis: Vec<_> = m
            .cloud_accounts()
            .into_iter()
            .filter_map(|id| Some((id, m.api_of(Some(id))?)))
            .collect();
        self.loading = true;
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move {
                let mut rows = Vec::new();
                let mut error = None;
                for (account, api) in apis {
                    match api.get::<Value>(PATH).await {
                        Ok(v) => {
                            let items: Vec<CloudIntegration> =
                                serde_json::from_value(v["integrations"].clone())
                                    .unwrap_or_default();
                            rows.extend(items.into_iter().map(|item| Row { account, item }));
                        }
                        Err(e) => error = Some(api_error(e)),
                    }
                }
                Ok::<_, String>((rows, error))
            },
            |this, res, _, cx| {
                this.loading = false;
                if let Ok((rows, error)) = res {
                    this.rows = rows;
                    this.error = error;
                }
                cx.notify();
            },
        );
    }

    /// Can change the vault of an integration.
    fn can_edit(&self, row: &Row, cx: &App) -> bool {
        self.model
            .read(cx)
            .vault_entry(row.account, row.item.vault_id)
            .is_some_and(|v| v.can_write())
    }

    /// The form of a new integration, or of the one in `editing`.
    fn open_form(&mut self, editing: Option<Row>, window: &mut Window, cx: &mut Context<Self>) {
        let form =
            cx.new(|cx| IntegrationForm::new(self.model.clone(), editing.clone(), window, cx));
        if editing.is_none() && form.read(cx).destinations.is_empty() {
            ui::error(window, cx, t!("cloud.no_vault"));
            return;
        }
        let (title, ok) = match &editing {
            Some(r) => (
                t!("cloud.edit_title", name = r.item.name),
                t!("common.save"),
            ),
            None => (t!("cloud.add_title"), t!("cloud.add")),
        };
        let weak = cx.entity().downgrade();
        let shown = form.clone();
        ui::open_form_dialog(
            window,
            cx,
            title,
            ok,
            600.,
            move |_, _| shown.clone().into_any_element(),
            move |window, cx| {
                let (account, values) = form.read(cx).values(cx);
                if let Some(key) = model::problem(&values, editing.is_none()) {
                    let text = if key == "cloud.required" {
                        t!("cloud.required")
                    } else {
                        t!("cloud.endpoint_invalid")
                    };
                    ui::error(window, cx, text);
                    return false;
                }
                let Some(account) = account else {
                    return false;
                };
                if form.read(cx).saving {
                    return false;
                }
                form.update(cx, |f, cx| f.set_saving(true, cx));
                let body = model::body(&values, editing.as_ref().map(|r| &r.item));
                let (editing, form) = (editing.clone(), form.clone());
                let _ = weak.update(cx, |this, cx| {
                    this.save(account, editing, body, form, window, cx)
                });
                // It closes when the server says it is saved: a wrong field
                // does not lose the token that was typed.
                false
            },
        );
    }

    fn save(
        &mut self,
        account: Id,
        editing: Option<Row>,
        body: Map<String, Value>,
        form: Entity<IntegrationForm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = self.model.read(cx).api_of(Some(account)) else {
            form.update(cx, |f, cx| f.set_saving(false, cx));
            ui::error(window, cx, t!("error.not_logged_in"));
            return;
        };
        let created = editing.is_none();
        let sync = created || model::reconnects(&body);
        let unchanged = body.is_empty();
        let body = Value::Object(body);
        runtime::run_in(
            cx,
            window,
            async move {
                match editing {
                    Some(r) if unchanged => Ok(r.item),
                    Some(r) => api.patch(&format!("{PATH}/{}", r.item.id), &body).await,
                    None => api.post(PATH, &body).await,
                }
                .map_err(api_error)
            },
            move |this, res: Result<CloudIntegration, String>, window, cx| {
                form.update(cx, |f, cx| f.set_saving(false, cx));
                match res {
                    Ok(item) => {
                        window.close_dialog(cx);
                        let text = if created {
                            t!("cloud.saved")
                        } else {
                            t!("cloud.updated")
                        };
                        ui::success(window, cx, text);
                        let row = Row { account, item };
                        match this.rows.iter_mut().find(|r| r.item.id == row.item.id) {
                            Some(r) => *r = row.clone(),
                            None => this.rows.push(row.clone()),
                        }
                        if sync {
                            this.sync(row, window, cx);
                        }
                        cx.notify();
                    }
                    Err(e) => ui::error(window, cx, e),
                }
            },
        );
    }

    fn sync(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api_of(Some(row.account)) else {
            return;
        };
        let id = row.item.id;
        self.busy = Some(id);
        cx.notify();
        let task = runtime::spawn(cx, async move {
            Ok::<_, String>(
                api.post::<Value>(&format!("{PATH}/{id}/sync"), &json!({}))
                    .await,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match res {
                    Ok(Ok(report)) => {
                        this.report(&row, &report, window, cx);
                        this.model.update(cx, |m, cx| m.sync_now(cx));
                    }
                    Ok(Err(e)) => this.sync_failed(row, e, window, cx),
                    Err(e) => ui::error(window, cx, e),
                }
                this.refresh(window, cx);
            });
        })
        .detach();
    }

    /// A Proxmox with its own certificate (as it comes) asks to trust it.
    fn sync_failed(
        &mut self,
        row: Row,
        e: ClientError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fingerprint = match &e {
            ClientError::Api { code, details, .. } if code == "cloud_tls_untrusted" => {
                details["fingerprint"].as_str().map(str::to_string)
            }
            _ => None,
        };
        let Some(fingerprint) = fingerprint else {
            ui::error(window, cx, api_error(e));
            return;
        };
        let changed = row.item.tls_fingerprint.is_some();
        let text = format!(
            "{}\n\n{}\n\n{}",
            if changed {
                t!("cloud.tls.changed")
            } else {
                t!("cloud.tls.text")
            },
            model::fingerprint_text(&fingerprint),
            t!("cloud.tls.where")
        );
        let weak = cx.entity().downgrade();
        ui::confirm(
            window,
            cx,
            t!("cloud.tls.title"),
            text,
            t!("cloud.tls.accept"),
            changed,
            move |window, cx| {
                let (row, fingerprint) = (row.clone(), fingerprint.clone());
                let _ = weak.update(cx, |this, cx| this.trust(row, fingerprint, window, cx));
            },
        );
    }

    fn trust(
        &mut self,
        row: Row,
        fingerprint: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = self.model.read(cx).api_of(Some(row.account)) else {
            return;
        };
        let (account, id) = (row.account, row.item.id);
        runtime::run_in(
            cx,
            window,
            async move {
                api.patch(
                    &format!("{PATH}/{id}"),
                    &json!({ "tls_fingerprint": fingerprint }),
                )
                .await
                .map_err(api_error)
            },
            move |this, res: Result<CloudIntegration, String>, window, cx| match res {
                Ok(item) => this.sync(Row { account, item }, window, cx),
                Err(e) => ui::error(window, cx, e),
            },
        );
    }

    /// What a sync did: a toast, or a dialog if some servers need attention.
    fn report(&mut self, row: &Row, r: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let count = |k: &str| r[k].as_u64().unwrap_or(0);
        let done = t!(
            "cloud.sync_done",
            discovered = count("discovered"),
            created = count("created"),
            updated = count("updated")
        );
        let ignored = count("ignored");
        let list = |k: &str| r[k].as_array().cloned().unwrap_or_default();
        let skipped: Vec<String> = list("skipped")
            .iter()
            .map(|s| {
                let why = if s["reason"] == "no_address" {
                    t!("cloud.report.no_address")
                } else {
                    t!("cloud.report.invalid")
                };
                format!("{}: {why}", s["label"].as_str().unwrap_or_default())
            })
            .collect();
        let missing: Vec<String> = list("missing")
            .iter()
            .map(|m| {
                let since = m["since"].as_i64().map(ago).unwrap_or_default();
                format!("{} · {since}", m["label"].as_str().unwrap_or_default())
            })
            .collect();
        if ignored == 0 && skipped.is_empty() && missing.is_empty() {
            ui::success(window, cx, done);
            return;
        }
        let title = t!("cloud.report.title", name = row.item.name);
        ui::open_info_dialog(window, cx, title, 520., move |_, cx| {
            let faint = cx.theme().muted_foreground;
            let part = |title: SharedString, lines: &[String], after: Option<SharedString>| {
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_semibold().child(title))
                    .children(lines.iter().map(|l| div().text_sm().child(l.clone())))
                    .children(after.map(|a| div().text_xs().text_color(faint).child(a)))
            };
            v_flex()
                .id("cloud-report")
                .gap_3()
                .max_h(px(440.))
                .overflow_y_scrollbar()
                .child(div().text_sm().child(done.clone()))
                .when(ignored > 0, |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(faint)
                            .child(tn!("cloud.report.ignored", ignored)),
                    )
                })
                .when(!skipped.is_empty(), |this| {
                    this.child(part(t!("cloud.report.skipped"), &skipped, None))
                })
                .when(!missing.is_empty(), |this| {
                    let after = t!("cloud.report.missing_text");
                    this.child(part(t!("cloud.report.missing"), &missing, Some(after)))
                })
                .into_any_element()
        });
    }

    fn delete(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        ui::confirm(
            window,
            cx,
            t!("cloud.delete_title"),
            t!("cloud.delete_text", name = row.item.name),
            t!("cloud.delete"),
            true,
            move |window, cx| {
                let (account, id) = (row.account, row.item.id);
                let _ = weak.update(cx, |this, cx| {
                    let Some(api) = this.model.read(cx).api_of(Some(account)) else {
                        return;
                    };
                    this.busy = Some(id);
                    cx.notify();
                    runtime::run_in(
                        cx,
                        window,
                        async move {
                            api.delete(&format!("{PATH}/{id}"))
                                .await
                                .map_err(api_error)
                        },
                        move |this, res, window, cx| {
                            this.busy = None;
                            match res {
                                Ok(_) => this.rows.retain(|r| r.item.id != id),
                                Err(e) => ui::error(window, cx, e),
                            }
                            cx.notify();
                        },
                    );
                });
            },
        );
    }

    fn render_row(&self, i: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let item = &row.item;
        let can = self.can_edit(row, cx);
        let m = self.model.read(cx);
        let vault = m
            .vault_entry(row.account, item.vault_id)
            .map(|v| v.label())
            .unwrap_or_else(|| t!("cloud.vault_gone").to_string());
        let mut meta = vec![vault];
        meta.extend(item.endpoint.clone());
        meta.push(format!("•••• {}", item.hint));
        meta.push(match item.last_sync_at {
            Some(at) => {
                let count = item.last_count.max(0) as u64;
                tn!("cloud.last_sync", count, time = ago(at)).to_string()
            }
            None => t!("cloud.never_synced").to_string(),
        });
        meta.push(every_text(item.auto_sync_minutes).to_string());
        let busy = self.busy == Some(item.id);
        let (to_sync, to_edit, to_delete) = (row.clone(), row.clone(), row.clone());
        h_flex()
            .gap_2()
            .p_2p5()
            .items_center()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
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
                                    .min_w_0()
                                    .truncate()
                                    .font_semibold()
                                    .text_sm()
                                    .child(item.name.clone()),
                            )
                            .child(ui::pill(
                                model::provider_label(&item.provider).to_string(),
                                theme.info,
                            ))
                            .when(item.last_error.is_some(), |this| {
                                this.child(ui::pill(t!("cloud.failing"), theme.danger))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(meta.join(" · ")),
                    )
                    .when_some(item.last_error.clone(), |this, e| {
                        this.child(div().text_xs().text_color(theme.danger).child(e))
                    }),
            )
            .child(
                Button::new(("cloud-sync", i))
                    .small()
                    .primary()
                    .icon(ui::icon(IconName::RefreshCw))
                    .label(t!("cloud.sync_now"))
                    .loading(busy)
                    .disabled(!can || self.busy.is_some())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.sync(to_sync.clone(), window, cx)
                    })),
            )
            .when(can, |this| {
                this.child(
                    Button::new(("cloud-edit", i))
                        .small()
                        .ghost()
                        .icon(ui::icon(IconName::Pencil))
                        .tooltip(t!("cloud.edit"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_form(Some(to_edit.clone()), window, cx)
                        })),
                )
            })
            .child(
                Button::new(("cloud-del", i))
                    .small()
                    .ghost()
                    .icon(ui::icon(IconName::Trash))
                    .tooltip(t!("cloud.delete"))
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.delete(to_delete.clone(), window, cx)
                    })),
            )
            .into_any_element()
    }
}

impl Render for CloudSyncView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| self.render_row(i, row, cx))
            .collect();
        let theme = cx.theme();
        let faint = theme.muted_foreground;
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(faint)
                            .child(t!("cloud.subtitle")),
                    )
                    .child(
                        Button::new("cloud-add")
                            .primary()
                            .icon(ui::icon(IconName::Plus))
                            .label(t!("cloud.add_title"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_form(None, window, cx)
                            })),
                    ),
            )
            .when_some(self.error.clone(), |this, e| {
                this.child(div().text_sm().text_color(theme.danger).child(e))
            })
            .when(rows.is_empty() && self.loading, |this| {
                this.child(div().text_sm().text_color(faint).child(t!("cloud.loading")))
            })
            .when(
                rows.is_empty() && !self.loading && self.error.is_none(),
                |this| {
                    this.child(ui::empty_state(
                        IconName::Cloud,
                        t!("cloud.empty_title"),
                        t!("cloud.empty_text"),
                        cx,
                    ))
                },
            )
            .child(
                v_flex()
                    .id("cloud-list")
                    .max_h(px(420.))
                    .overflow_y_scrollbar()
                    .gap_2()
                    .children(rows),
            )
    }
}

/// Fields of an integration.
struct IntegrationForm {
    model: Entity<AppModel>,
    editing: Option<Row>,
    /// Vaults a new one can go to: `(account, vault)`.
    destinations: Vec<(Id, Id)>,
    destination: Option<ChoiceState<usize>>,
    provider: ChoiceState<&'static str>,
    network: ChoiceState<Option<Id>>,
    every: ChoiceState<i64>,
    name: Entity<InputState>,
    token: Entity<InputState>,
    endpoint: Entity<InputState>,
    user: Entity<InputState>,
    tag: Entity<InputState>,
    saving: bool,
    _subs: Vec<gpui::Subscription>,
}

impl IntegrationForm {
    fn new(
        model: Entity<AppModel>,
        editing: Option<Row>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let item = editing.as_ref().map(|r| r.item.clone());
        let m = model.read(cx);
        let accounts = m.cloud_accounts();
        let mut destinations = Vec::new();
        let mut choices = Vec::new();
        for account in accounts.iter().filter(|_| editing.is_none()) {
            let Some(acc) = m.account(*account) else {
                continue;
            };
            for v in acc.vaults.iter().filter(|v| v.can_write()) {
                let label = if accounts.len() > 1 {
                    let name = crate::accounts::AccountRow::new(&acc.info).label();
                    format!("{} · {name}", v.label())
                } else {
                    v.label()
                };
                choices.push(Choice::new(label, destinations.len()));
                destinations.push((*account, v.id()));
            }
        }
        // The vault of the picker or the last one used, if it is offered.
        let preferred = match m.new_item_target() {
            SaveTarget::Account { account, vault } => destinations
                .iter()
                .position(|d| d.0 == account && (vault.is_none() || Some(d.1) == vault)),
            _ => None,
        }
        .unwrap_or(0);
        let destination = (!choices.is_empty())
            .then(|| ui::choice_state(choices, Some(&preferred), window, cx));
        let current = item.as_ref().and_then(|i| {
            PROVIDERS
                .iter()
                .find(|(id, ..)| *id == i.provider)
                .map(|(id, ..)| *id)
        });
        let provider = ui::choice_state(
            PROVIDERS
                .iter()
                .map(|(id, label, _)| Choice::new(*label, *id))
                .collect(),
            Some(&current.unwrap_or(PROVIDERS[0].0)),
            window,
            cx,
        );
        let minutes = item.as_ref().map_or(0, |i| i.auto_sync_minutes);
        let every = ui::choice_state(
            model::sync_options(minutes)
                .into_iter()
                .map(|m| Choice::new(every_text(m), m))
                .collect(),
            Some(&minutes),
            window,
            cx,
        );
        let text = |placeholder: SharedString, value: String, window: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let of = |f: fn(&CloudIntegration) -> Option<String>| item.as_ref().and_then(f);
        let name = text(
            t!("cloud.name_placeholder"),
            of(|i| Some(i.name.clone())).unwrap_or_default(),
            window,
            cx,
        );
        let endpoint = text(
            "https://pve.example.com:8006".into(),
            of(|i| i.endpoint.clone()).unwrap_or_default(),
            window,
            cx,
        );
        let user = text(
            "root".into(),
            of(|i| Some(i.default_user.clone())).unwrap_or_else(|| "root".into()),
            window,
            cx,
        );
        let tag = text(
            SharedString::default(),
            of(|i| i.tag_prefix.clone()).unwrap_or_default(),
            window,
            cx,
        );
        let keep = item
            .as_ref()
            .map(|i| t!("cloud.token_keep", hint = i.hint))
            .unwrap_or_default();
        let token = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(keep));
        let network = ui::choice_state(Vec::new(), None, window, cx);
        let mut subs = vec![cx.subscribe_in(
            &provider,
            window,
            |_, _, _: &SelectEvent<Vec<Choice<&'static str>>>, _, cx| cx.notify(),
        )];
        if let Some(d) = &destination {
            // The networks are those of the chosen vault.
            subs.push(cx.subscribe_in(
                d,
                window,
                |this, _, _: &SelectEvent<Vec<Choice<usize>>>, window, cx| {
                    this.load_networks(None, window, cx);
                    cx.notify();
                },
            ));
        }
        ui::focus_later(&name, window, cx);
        let mut form = Self {
            model,
            editing,
            destinations,
            destination,
            provider,
            network,
            every,
            name,
            token,
            endpoint,
            user,
            tag,
            saving: false,
            _subs: subs,
        };
        form.load_networks(item.and_then(|i| i.network_id), window, cx);
        form
    }

    fn set_saving(&mut self, saving: bool, cx: &mut Context<Self>) {
        self.saving = saving;
        cx.notify();
    }

    /// Account and vault of the integration.
    fn place(&self, cx: &App) -> Option<(Id, Id)> {
        if let Some(r) = &self.editing {
            return Some((r.account, r.item.vault_id));
        }
        let ix = ui::chosen(self.destination.as_ref()?, cx)?;
        self.destinations.get(ix).copied()
    }

    fn provider(&self, cx: &App) -> &'static str {
        ui::chosen(&self.provider, cx).unwrap_or(PROVIDERS[0].0)
    }

    /// Private networks of the vault, to reach a Proxmox through one.
    fn load_networks(&mut self, chosen: Option<Id>, window: &mut Window, cx: &mut Context<Self>) {
        let mut choices = vec![Choice::new(t!("cloud.network_none"), None)];
        if let Some((account, vault)) = self.place(cx) {
            let m = self.model.read(cx);
            if m.networks_supported(account) {
                choices.extend(
                    m.networks_in((Scope::Account(account), Some(vault)))
                        .into_iter()
                        .map(|n| Choice::new(n.data.name.clone(), Some(n.data.id))),
                );
            }
        }
        self.network = ui::choice_state(choices, Some(&chosen), window, cx);
    }

    fn values(&self, cx: &App) -> (Option<Id>, model::Form) {
        let text = |s: &Entity<InputState>| s.read(cx).value().to_string();
        let place = self.place(cx);
        (
            place.map(|p| p.0),
            model::Form {
                provider: self.provider(cx).into(),
                vault_id: place.map(|p| p.1),
                name: text(&self.name),
                token: text(&self.token),
                endpoint: text(&self.endpoint),
                network_id: ui::chosen(&self.network, cx).flatten(),
                default_user: text(&self.user),
                tag_prefix: text(&self.tag),
                auto_sync_minutes: ui::chosen(&self.every, cx).unwrap_or(0),
            },
        )
    }
}

impl Render for IntegrationForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let provider = self.provider(cx);
        let proxmox = provider == PROXMOX;
        let networks = proxmox
            && self
                .place(cx)
                .is_some_and(|(a, _)| self.model.read(cx).networks_supported(a));
        let url = PROVIDERS
            .iter()
            .find(|(id, ..)| *id == provider)
            .and_then(|(.., url)| *url);
        let faint = cx.theme().muted_foreground;
        let half = |child: AnyElement| div().flex_1().min_w_0().child(child);
        v_flex()
            .gap_3()
            .child(div().text_xs().text_color(faint).child(t!("cloud.add_sub")))
            .when(self.editing.is_none(), |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .child(half(
                            ui::field(t!("cloud.provider"), Select::new(&self.provider), cx)
                                .into_any_element(),
                        ))
                        .children(self.destination.as_ref().map(|d| {
                            half(
                                ui::field(t!("cloud.vault"), Select::new(d), cx).into_any_element(),
                            )
                        })),
                )
            })
            .child(ui::field(t!("cloud.name"), Input::new(&self.name), cx))
            .when(proxmox, |this| {
                this.child(ui::field_with_hint(
                    t!("cloud.endpoint"),
                    Input::new(&self.endpoint),
                    t!("cloud.endpoint_hint"),
                    cx,
                ))
            })
            .when(networks, |this| {
                this.child(ui::field_with_hint(
                    t!("cloud.network"),
                    Select::new(&self.network),
                    t!("cloud.network_hint"),
                    cx,
                ))
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(ui::field_with_hint(
                        t!("cloud.token"),
                        Input::new(&self.token).mask_toggle(),
                        token_help(provider),
                        cx,
                    ))
                    .when_some(url, |this, url| {
                        this.child(
                            h_flex().child(
                                Button::new("cloud-token-open")
                                    .link()
                                    .xsmall()
                                    .label(t!("cloud.token_open"))
                                    .on_click(move |_: &ClickEvent, _, cx| cx.open_url(url)),
                            ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(half(
                        ui::field(t!("cloud.default_user"), Input::new(&self.user), cx)
                            .into_any_element(),
                    ))
                    .child(half(
                        ui::field_with_hint(
                            t!("cloud.tag_prefix"),
                            Input::new(&self.tag),
                            t!("cloud.tag_hint"),
                            cx,
                        )
                        .into_any_element(),
                    ))
                    .child(half(
                        ui::field(t!("cloud.every"), Select::new(&self.every), cx)
                            .into_any_element(),
                    )),
            )
    }
}

/// Opens the cloud integrations.
pub fn open_cloud_sync_dialog(model: Entity<AppModel>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| CloudSyncView::new(model, window, cx));
    ui::open_info_dialog(window, cx, t!("cloud.title"), 760., move |_, _| {
        view.clone().into_any_element()
    });
}
