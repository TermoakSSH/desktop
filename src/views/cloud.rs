//! Cloud & Proxmox VE host discovery dialog (Hetzner Cloud, DigitalOcean,
//! Proxmox VE, Vultr): save encrypted API tokens on your Termoak server and
//! sync discovered instances directly into a vault.

use gpui::{
    AppContext, ClickEvent, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement;
use gpui_component::{ActiveTheme, Sizable, StyledExt, h_flex, v_flex};
use serde_json::{Value, json};
use termoak_core::store::CloudIntegration;

use crate::runtime;
use crate::state::AppModel;
use crate::ui::{self, IconName};

const PROVIDERS: [(&str, &str); 4] = [
    ("hetzner", "Hetzner Cloud"),
    ("digitalocean", "DigitalOcean"),
    ("proxmox", "Proxmox VE"),
    ("vultr", "Vultr"),
];

pub struct CloudSyncView {
    model: Entity<AppModel>,
    integrations: Vec<CloudIntegration>,
    loading: bool,
    busy_id: Option<String>,
    provider: &'static str,
    name: Entity<InputState>,
    endpoint: Entity<InputState>,
    token: Entity<InputState>,
    default_user: Entity<InputState>,
    tag_prefix: Entity<InputState>,
}

impl CloudSyncView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(t!("cloud.name_placeholder")));
        let endpoint = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://pve.example.com:8006")
        });
        let token = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t!("cloud.token_placeholder"))
        });
        let default_user = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("root");
            s.set_value("root", window, cx);
            s
        });
        let tag_prefix =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("cloud.tag_placeholder")));
        let mut view = Self {
            model,
            integrations: Vec::new(),
            loading: false,
            busy_id: None,
            provider: "hetzner",
            name,
            endpoint,
            token,
            default_user,
            tag_prefix,
        };
        view.refresh(window, cx);
        view
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api.clone() else {
            return;
        };
        self.loading = true;
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move { api.get::<Value>("/api/v1/cloud/integrations").await },
            |this, res, _, cx| {
                this.loading = false;
                if let Ok(v) = res {
                    this.integrations =
                        serde_json::from_value(v["integrations"].clone()).unwrap_or_default();
                }
                cx.notify();
            },
        );
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api.clone() else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_string();
        let token = self.token.read(cx).value().trim().to_string();
        let endpoint = self.endpoint.read(cx).value().trim().to_string();
        let default_user = self.default_user.read(cx).value().trim().to_string();
        let tag_prefix = self.tag_prefix.read(cx).value().trim().to_string();
        if name.is_empty() || token.is_empty() {
            ui::error(window, cx, t!("cloud.required"));
            return;
        }
        let mut body = json!({
            "provider": self.provider,
            "name": name,
            "token": token,
            "default_user": if default_user.is_empty() { "root" } else { &default_user },
        });
        if self.provider == "proxmox" && !endpoint.is_empty() {
            body["endpoint"] = json!(endpoint);
        }
        if !tag_prefix.is_empty() {
            body["tag_prefix"] = json!(tag_prefix);
        }
        self.busy_id = Some("create".into());
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move { api.post::<Value>("/api/v1/cloud/integrations", &body).await },
            |this, res, window, cx| {
                this.busy_id = None;
                match res {
                    Ok(_) => {
                        this.name.update(cx, |i, cx| i.set_value("", window, cx));
                        this.token.update(cx, |i, cx| i.set_value("", window, cx));
                        ui::success(window, cx, t!("cloud.saved"));
                        this.refresh(window, cx);
                    }
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            },
        );
    }

    fn sync_now(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api.clone() else {
            return;
        };
        self.busy_id = Some(id.clone());
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move {
                api.post::<Value>(&format!("/api/v1/cloud/integrations/{id}/sync"), &json!({}))
                    .await
            },
            |this, res, window, cx| {
                this.busy_id = None;
                match res {
                    Ok(v) => {
                        let discovered = v["discovered"].as_u64().unwrap_or(0);
                        let created = v["created"].as_u64().unwrap_or(0);
                        let updated = v["updated"].as_u64().unwrap_or(0);
                        ui::success(
                            window,
                            cx,
                            t!(
                                "cloud.sync_done",
                                discovered = discovered,
                                created = created,
                                updated = updated
                            ),
                        );
                        this.model.update(cx, |m, cx| m.sync_now(cx));
                        this.refresh(window, cx);
                    }
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            },
        );
    }

    fn delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.model.read(cx).api.clone() else {
            return;
        };
        self.busy_id = Some(id.clone());
        cx.notify();
        runtime::run_in(
            cx,
            window,
            async move { api.delete(&format!("/api/v1/cloud/integrations/{id}")).await },
            |this, res, window, cx| {
                this.busy_id = None;
                match res {
                    Ok(_) => this.refresh(window, cx),
                    Err(e) => ui::error(window, cx, e),
                }
                cx.notify();
            },
        );
    }
}

impl Render for CloudSyncView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let rows = self.integrations.iter().enumerate().map(|(i, item)| {
            let id_sync = item.id.to_string();
            let id_del = item.id.to_string();
            let busy = self.busy_id.as_deref() == Some(id_sync.as_str());
            let label = PROVIDERS
                .iter()
                .find(|(k, _)| *k == item.provider)
                .map(|(_, l)| *l)
                .unwrap_or(item.provider.as_str());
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
                                .child(div().font_semibold().text_sm().child(item.name.clone()))
                                .child(ui::pill(label, theme.info))
                                .child(ui::pill(format!("•••• {}", item.hint), theme.muted_foreground)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(if item.last_sync_at.is_some() {
                                    format!("{} hosts", item.last_count)
                                } else {
                                    t!("cloud.never_synced").to_string()
                                }),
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
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.sync_now(id_sync.clone(), window, cx)
                        })),
                )
                .child(
                    Button::new(("cloud-del", i))
                        .small()
                        .ghost()
                        .icon(ui::icon(IconName::Trash))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.delete(id_del.clone(), window, cx)
                        })),
                )
        });

        v_flex()
            .id("cloud-sync-view")
            .max_h(px(560.))
            .overflow_y_scrollbar()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t!("cloud.subtitle")),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(PROVIDERS.iter().map(|&(k, label)| {
                        Button::new(SharedString::from(format!("cloud-prov-{k}")))
                            .xsmall()
                            .map(|b| if self.provider == k { b.primary() } else { b.ghost() })
                            .label(label)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.provider = k;
                                cx.notify();
                            }))
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(ui::field(t!("cloud.name"), Input::new(&self.name), cx)))
                    .child(div().flex_1().child(ui::field(t!("cloud.token"), Input::new(&self.token).mask_toggle(), cx))),
            )
            .when(self.provider == "proxmox", |this| {
                this.child(ui::field(t!("cloud.endpoint"), Input::new(&self.endpoint), cx))
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(div().w(px(140.)).child(ui::field(t!("cloud.default_user"), Input::new(&self.default_user), cx)))
                    .child(div().flex_1().child(ui::field(t!("cloud.tag_prefix"), Input::new(&self.tag_prefix), cx)))
                    .child(
                        Button::new("cloud-save")
                            .small()
                            .primary()
                            .icon(ui::icon(IconName::Plus))
                            .label(t!("cloud.add"))
                            .loading(self.busy_id.as_deref() == Some("create"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.create(window, cx)
                            })),
                    ),
            )
            .child(v_flex().gap_2().children(rows))
    }
}

/// Opens the Cloud & Proxmox Sync modal dialog.
pub fn open_cloud_sync_dialog(model: Entity<AppModel>, window: &mut Window, cx: &mut gpui::App) {
    let view = cx.new(|cx| CloudSyncView::new(model, window, cx));
    ui::open_info_dialog(window, cx, t!("cloud.title"), 660., move |_, _| {
        view.clone().into_any_element()
    });
}
