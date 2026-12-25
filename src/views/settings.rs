//! Settings: the current account (with two-step verification), appearance,
//! language, terminal (with autocomplete), copy and paste, the hosts list
//! and tabs (status checks, off by default; reopening the tabs), privacy
//! (hiding the emails of your accounts), the app lock (macOS and
//! Windows), notifications and updates. Accounts (sign in, sign out, the account of each server) and the
//! AI (where it runs, API keys, AI credit) have their own pages.

use gpui::{
    AppContext, ClickEvent, Context, Entity, EventEmitter, IntoElement, ParentElement, Render,
    Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement;
use gpui_component::select::{Select, SelectEvent};
use gpui_component::switch::Switch;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::{ActiveTheme, Disableable, Sizable, StyledExt, h_flex, v_flex};

use termoak_core::Id;

use super::OpenRequest;
use super::accounts::AccountsView;
use super::add_account::{self, web_link};
use super::ai_settings::AiSettingsView;
use super::two_factor::TwoFactorPanel;
use crate::i18n;
use crate::runtime;
use crate::state::AppModel;
use crate::theme;
use crate::ui::{self, IconName};
use crate::update::{self, UpdateModel, UpdateStatus};

/// Pages of the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    General,
    /// End-to-end encryption and linked identities (0.7 phase 5b).
    Security,
    /// Your activity: the account's audit (0.7 phase 5b).
    Activity,
    Accounts,
    Ai,
}

pub struct SettingsView {
    model: Entity<AppModel>,
    page: SettingsPage,
    /// Settings → AI.
    ai: Entity<AiSettingsView>,
    /// Settings → Accounts.
    accounts: Entity<AccountsView>,
    updates: Entity<UpdateModel>,
    font_family: Entity<InputState>,
    /// Interface language (`None` = the system language).
    language: ui::ChoiceState<Option<String>>,
    two_factor: Entity<TwoFactorPanel>,
    /// Settings → Security: end-to-end encryption of the current account.
    e2ee: Entity<super::e2ee::E2eePanel>,
    /// Settings → Security: linked identities (SSO).
    identities: Entity<super::sso::LinkedIdentities>,
    /// Settings → Security: your activity (per account).
    activity: Option<(Id, Entity<super::audit::AuditPanel>)>,
    /// Your personal SSH CA (servers with teams security), per account.
    personal_ca: Option<(Id, Entity<super::ca_panel::CaPanel>)>,
    personal_host_ca: Option<Entity<super::host_ca::HostCaPanel>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<OpenRequest> for SettingsView {}

/// Choices of the language selector: the system language and every
/// available translation, by its own name.
fn language_items() -> Vec<ui::Choice<Option<String>>> {
    let system = i18n::system().unwrap_or(i18n::DEFAULT);
    let mut items = vec![ui::Choice::new(
        t!(
            "settings.language.system",
            language = i18n::language_name(system)
        ),
        None,
    )];
    items.extend(
        i18n::available()
            .into_iter()
            .map(|l| ui::Choice::new(i18n::language_name(l), Some(l.to_string()))),
    );
    items
}

impl SettingsView {
    pub fn new(
        model: Entity<AppModel>,
        updates: Entity<UpdateModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let m = model.read(cx);
        let family = m.settings.font_family.clone();
        let language_choice = m.settings.language.clone();
        let font_family = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("settings.placeholder.font_family"))
                .default_value(family)
        });
        let language = ui::choice_state(language_items(), Some(&language_choice), window, cx);
        let two_factor = cx.new(|cx| TwoFactorPanel::new(model.clone(), window, cx));
        let e2ee = cx.new(|cx| super::e2ee::E2eePanel::new(model.clone(), window, cx));
        let identities = cx.new(|cx| super::sso::LinkedIdentities::new(model.clone(), window, cx));
        let ai = cx.new(|cx| AiSettingsView::new(model.clone(), window, cx));
        let accounts = cx.new(|cx| AccountsView::new(model.clone(), window, cx));
        let subs = vec![
            cx.subscribe_in(
                &language,
                window,
                |this, _, ev: &SelectEvent<Vec<ui::Choice<Option<String>>>>, window, cx| {
                    let SelectEvent::Confirm(Some(choice)) = ev else {
                        return;
                    };
                    this.set_language(choice.clone(), window, cx);
                },
            ),
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.observe_in(&model, window, |this, _, window, cx| {
                this.sync_personal_ca(window, cx);
                // The activity panel follows the current account.
                let current = this.model.read(cx).current_account;
                if matches!(this.page, SettingsPage::Security | SettingsPage::Activity)
                    && this.activity.as_ref().map(|(a, _)| *a) != current
                {
                    this.sync_security(window, cx);
                }
            }),
            cx.observe(&updates, |_, _, cx| cx.notify()),
            cx.observe(&two_factor, |_, _, cx| cx.notify()),
        ];
        Self {
            model,
            page: SettingsPage::General,
            ai,
            accounts,
            updates,
            font_family,
            language,
            two_factor,
            e2ee,
            identities,
            activity: None,
            personal_ca: None,
            personal_host_ca: None,
            _subs: subs,
        }
    }

    /// Settings → Security follows the current account: its activity
    /// panel, its identities and E2EE state read again.
    fn sync_security(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = {
            let m = self.model.read(cx);
            m.current_account
                .filter(|a| m.logged_in() && m.audit_v2(*a).is_some())
        };
        match (current, &self.activity) {
            (None, _) => self.activity = None,
            (Some(a), Some((b, _))) if a == *b => {}
            (Some(a), _) => {
                let model = self.model.clone();
                let view = cx.new(|cx| {
                    super::audit::AuditPanel::new(
                        model,
                        a,
                        termoak_client::audit::AuditOf::Me,
                        String::new(),
                        window,
                        cx,
                    )
                });
                self.activity = Some((a, view));
            }
        }
        self.identities.update(cx, |v, cx| v.load(window, cx));
        self.e2ee.update(cx, |v, cx| v.refresh(cx));
        cx.notify();
    }

    /// The personal CA panel follows the current account.
    fn sync_personal_ca(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = {
            let m = self.model.read(cx);
            m.current_account
                .filter(|a| m.logged_in() && m.teams_security(*a))
        };
        match (current, &self.personal_ca) {
            (None, None) => {}
            (None, Some(_)) => {
                self.personal_ca = None;
                self.personal_host_ca = None;
            }
            (Some(a), Some((b, _))) if a == *b => {}
            (Some(a), _) => {
                let model = self.model.clone();
                let view = cx.new(|cx| {
                    super::ca_panel::CaPanel::new(
                        model,
                        Some(a),
                        super::ca_panel::CaScope::Personal,
                        window,
                        cx,
                    )
                });
                self.personal_ca = Some((a, view));
                self.personal_host_ca = self
                    .model
                    .read(cx)
                    .teams_feature(a, "host_ca")
                    .then(|| self.model.clone())
                    .map(|model| {
                        cx.new(|cx| {
                            super::host_ca::HostCaPanel::new(
                                model,
                                Some(a),
                                super::ca_panel::CaScope::Personal,
                                window,
                                cx,
                            )
                        })
                    });
                cx.notify();
            }
        }
    }

    /// Reloads what depends on the server (when the section is entered).
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == SettingsPage::Ai {
            self.ai.update(cx, |v, cx| v.refresh(window, cx));
        }
        if matches!(self.page, SettingsPage::Security | SettingsPage::Activity) {
            self.sync_security(window, cx);
        }
    }

    /// Shows a page (the AI one reloads its data when it appears).
    pub fn show_page(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        self.page = page;
        if matches!(page, SettingsPage::Security | SettingsPage::Activity) {
            self.sync_security(window, cx);
        }
        self.refresh(window, cx);
        cx.notify();
    }

    /// A `termoak://invite?...` link opened from outside the app: "Add
    /// account" with the sign-up form filled in.
    pub fn open_invite_link(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((server, token)) = add_account::parse_invite_link(link) else {
            return;
        };
        self.show_page(SettingsPage::Accounts, window, cx);
        add_account::open(
            self.model.clone(),
            add_account::Start::Invite { server, token },
            window,
            cx,
        );
    }

    pub(crate) fn set_dark(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        theme::apply(dark, Some(window), cx);
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            s.dark = dark;
            m.save_settings(s, cx);
        });
    }

    fn set_language(
        &mut self,
        choice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.read(cx).settings.language == choice {
            return;
        }
        self.model
            .update(cx, |m, cx| m.set_language(choice.clone(), cx));
        // "System default" names the system language in the new language.
        self.language.update(cx, |state, cx| {
            state.set_items(language_items(), window, cx);
            state.set_selected_value(&choice, window, cx);
        });
    }

    fn change_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            s.font_size = (s.font_size + delta).clamp(9., 28.);
            m.save_settings(s, cx);
        });
    }

    fn apply_font_family(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let family = self.font_family.read(cx).value().trim().to_string();
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            s.font_family = family;
            m.save_settings(s, cx);
        });
        ui::success(window, cx, t!("settings.font.updated"));
    }

    fn set_agent(&mut self, on: bool, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            s.use_agent = on;
            m.save_settings(s, cx);
        });
    }

    fn set_telnet_auto_login(&mut self, on: bool, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            s.telnet_auto_login = on;
            m.save_settings(s, cx);
        });
    }

    fn set_ai_failed_chip(&mut self, on: bool, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            s.ai_failed_chip = on;
            m.save_settings(s, cx);
        });
    }

    fn set_autocomplete(&mut self, on: bool, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            s.autocomplete = on;
            m.save_settings(s, cx);
        });
    }

    /// Changes the copy and paste preferences.
    fn set_paste(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut crate::state::Settings)) {
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            f(&mut s);
            m.save_settings(s, cx);
        });
    }

    fn render_paste(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let settings = self.model.read(cx).settings.clone();
        let muted = cx.theme().muted_foreground;
        let hint = |text: gpui::SharedString| div().text_xs().text_color(muted).child(text);
        let mac = cfg!(target_os = "macos");
        let right_click = settings.right_click;
        self.render_card(t!("settings.paste.title"), IconName::ClipboardPaste, cx)
            .child(hint(if mac {
                t!("settings.paste.shortcuts_macos")
            } else {
                t!("settings.paste.shortcuts")
            }))
            .when(!mac, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(
                            Switch::new("ctrl-v-pastes")
                                .label(t!("settings.paste.ctrl_v"))
                                .checked(settings.ctrl_v_pastes)
                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                    let v = *v;
                                    this.set_paste(cx, |s| s.ctrl_v_pastes = v)
                                })),
                        )
                        .child(hint(t!("settings.paste.ctrl_v_hint"))),
                )
            })
            .child(ui::field_with_hint(
                t!("settings.paste.right_click"),
                h_flex().gap_2().flex_wrap().children(
                    crate::terminal::paste::RightClick::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(i, choice)| {
                            Button::new(("right-click", i))
                                .small()
                                .label(match choice {
                                    crate::terminal::paste::RightClick::Menu => {
                                        t!("settings.paste.right_click_menu")
                                    }
                                    crate::terminal::paste::RightClick::Paste => {
                                        t!("settings.paste.right_click_paste")
                                    }
                                    crate::terminal::paste::RightClick::CopyOrPaste => {
                                        t!("settings.paste.right_click_copy_paste")
                                    }
                                })
                                .when(right_click == choice, |b| b.primary())
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_paste(cx, |s| s.right_click = choice)
                                }))
                        }),
                ),
                t!("settings.paste.right_click_hint"),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("copy-on-select")
                            .label(t!("settings.paste.copy_on_select"))
                            .checked(settings.copy_on_select)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                let v = *v;
                                this.set_paste(cx, |s| s.copy_on_select = v)
                            })),
                    )
                    .child(hint(t!("settings.paste.copy_on_select_hint"))),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("confirm-multiline")
                            .label(t!("settings.paste.confirm_multiline"))
                            .checked(settings.confirm_multiline_paste)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                let v = *v;
                                this.set_paste(cx, |s| s.confirm_multiline_paste = v)
                            })),
                    )
                    .child(hint(t!("settings.paste.confirm_multiline_hint"))),
            )
    }

    /// Changes the notification preferences. Turning them on asks macOS
    /// for permission (only the first time does the system ask).
    fn set_notifications(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut crate::notifications::NotificationPrefs),
    ) {
        self.model.update(cx, |m, cx| {
            let mut s = m.settings.clone();
            let was = s.notifications.enabled;
            f(&mut s.notifications);
            if s.notifications.enabled && !was {
                crate::notifications::request_authorization();
            }
            m.save_settings(s, cx);
        });
    }

    fn render_notifications(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let prefs = self.model.read(cx).settings.notifications;
        let muted = cx.theme().muted_foreground;
        let hint = |text: gpui::SharedString| div().text_xs().text_color(muted).child(text);
        let off = !prefs.enabled;
        self.render_card(t!("settings.notifications.title"), IconName::Bell, cx)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("notifications-enabled")
                            .label(t!("settings.notifications.enabled"))
                            .checked(prefs.enabled)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                let v = *v;
                                this.set_notifications(cx, |p| p.enabled = v)
                            })),
                    )
                    .child(hint(if cfg!(target_os = "macos") {
                        t!("settings.notifications.enabled_hint_macos")
                    } else {
                        t!("settings.notifications.enabled_hint")
                    })),
            )
            .child(
                v_flex()
                    .gap_3()
                    .pl_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Switch::new("notifications-sharing")
                                    .label(t!("settings.notifications.sharing"))
                                    .checked(prefs.sharing)
                                    .disabled(off)
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        let v = *v;
                                        this.set_notifications(cx, |p| p.sharing = v)
                                    })),
                            )
                            .child(hint(t!("settings.notifications.sharing_hint"))),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Switch::new("notifications-shared")
                                    .label(t!("settings.notifications.shared_with_me"))
                                    .checked(prefs.shared_with_me)
                                    .disabled(off)
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        let v = *v;
                                        this.set_notifications(cx, |p| p.shared_with_me = v)
                                    })),
                            )
                            .child(hint(t!("settings.notifications.shared_with_me_hint"))),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Switch::new("notifications-access")
                                    .label(t!("settings.notifications.access"))
                                    .checked(prefs.access)
                                    .disabled(off)
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        let v = *v;
                                        this.set_notifications(cx, |p| p.access = v)
                                    })),
                            )
                            .child(hint(t!("settings.notifications.access_hint"))),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Switch::new("notifications-ai")
                                    .label(t!("settings.notifications.ai"))
                                    .checked(prefs.ai)
                                    .disabled(off)
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        let v = *v;
                                        this.set_notifications(cx, |p| p.ai = v)
                                    })),
                            )
                            .child(hint(t!("settings.notifications.ai_hint"))),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("notifications-commands")
                            .label(t!("settings.notifications.commands"))
                            .checked(prefs.commands)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                let v = *v;
                                this.set_notifications(cx, |p| p.commands = v)
                            })),
                    )
                    .child(hint(t!("settings.notifications.commands_hint")))
                    .child(
                        h_flex()
                            .pt_1()
                            .gap_1()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_sm()
                                    .pr_1()
                                    .child(t!("settings.notifications.commands_after")),
                            )
                            .children(crate::notifications::COMMAND_SECS_CHOICES.map(|secs| {
                                Button::new(("command-secs", secs as usize))
                                    .xsmall()
                                    .label(crate::notifications::format_duration(
                                        std::time::Duration::from_secs(secs),
                                    ))
                                    .when(prefs.command_secs == secs, |b| b.primary())
                                    .disabled(!prefs.commands)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_notifications(cx, |p| p.command_secs = secs)
                                    }))
                            })),
                    ),
            )
    }

    /// Hosts list and tabs: the status check of the hosts and reopening
    /// the tabs at start.
    fn render_hosts_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let settings = self.model.read(cx).settings.clone();
        let muted = cx.theme().muted_foreground;
        let hint = |text: gpui::SharedString| div().text_xs().text_color(muted).child(text);
        self.render_card(
            t!("settings.hosts_tabs.title"),
            IconName::LayoutPanelLeft,
            cx,
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    Switch::new("host-status")
                        .label(t!("settings.hosts_tabs.host_status"))
                        .checked(settings.host_status)
                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                            let v = *v;
                            this.set_paste(cx, |s| s.host_status = v)
                        })),
                )
                .child(hint(t!("settings.hosts_tabs.host_status_hint"))),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    Switch::new("reopen-tabs")
                        .label(t!("settings.hosts_tabs.reopen_tabs"))
                        .checked(settings.reopen_tabs)
                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                            let v = *v;
                            this.set_paste(cx, |s| s.reopen_tabs = v);
                            // Off: what was kept is forgotten.
                            if !v {
                                let ws = crate::workspaces::Workspaces::global(&this.model, cx);
                                ws.update(cx, |w, _| w.clear_session());
                            }
                        })),
                )
                .child(hint(t!("settings.hosts_tabs.reopen_tabs_hint"))),
        )
    }

    /// Touch ID / Windows Hello (only where the system has it).
    /// Privacy: hide the emails of your own accounts (for screenshots and
    /// screen sharing).
    fn render_privacy(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let settings = self.model.read(cx).settings.clone();
        let muted = cx.theme().muted_foreground;
        self.render_card(t!("settings.privacy.title"), IconName::EyeOff, cx)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("hide-emails")
                            .label(t!("settings.privacy.hide_emails"))
                            .checked(settings.hide_emails)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                let v = *v;
                                this.set_paste(cx, |s| s.hide_emails = v)
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("settings.privacy.hide_emails_hint")),
                    ),
            )
    }

    fn render_lock(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lock = self.model.read(cx).settings.lock;
        let muted = cx.theme().muted_foreground;
        let hint = |text: gpui::SharedString| div().text_xs().text_color(muted).child(text);
        let method = crate::app_lock::method_name();
        let off = !lock.enabled;
        self.render_card(t!("settings.lock.title"), IconName::LockKeyhole, cx)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("app-lock")
                            .label(t!("settings.lock.enabled"))
                            .checked(lock.enabled)
                            .on_click(cx.listener(|this, v: &bool, window, cx| {
                                crate::app_lock::set_enabled(&this.model, *v, window, cx);
                            })),
                    )
                    .child(hint(t!(
                        "settings.lock.enabled_hint",
                        method = method.clone()
                    ))),
            )
            .child(ui::field(
                t!("settings.lock.after"),
                h_flex().gap_2().flex_wrap().children(
                    crate::app_lock::AFTER_CHOICES
                        .into_iter()
                        .enumerate()
                        .map(|(i, minutes)| {
                            Button::new(("lock-after", i))
                                .small()
                                .label(match minutes {
                                    0 => t!("settings.lock.after_background"),
                                    60 => t!("settings.lock.after_hour"),
                                    m => t!("settings.lock.after_minutes", n = m),
                                })
                                .disabled(off)
                                .when(lock.after_minutes == minutes, |b| b.primary())
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_paste(cx, |s| s.lock.after_minutes = minutes)
                                }))
                        }),
                ),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("lock-secrets")
                            .label(t!("settings.lock.secrets"))
                            .checked(lock.protect_secrets)
                            .disabled(off)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                let v = *v;
                                this.set_paste(cx, |s| s.lock.protect_secrets = v)
                            })),
                    )
                    .child(hint(t!("settings.lock.secrets_hint"))),
            )
            .child(
                h_flex().child(
                    Button::new("lock-now")
                        .small()
                        .icon(ui::icon(IconName::Lock))
                        .label(t!("settings.lock.lock_now"))
                        .disabled(off)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            let lock = crate::app_lock::AppLock::global(&this.model, cx);
                            lock.update(cx, |l, cx| l.lock_now(cx));
                        })),
                ),
            )
    }

    fn clear_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.model.read(cx).ws.clone();
        ui::confirm(
            window,
            cx,
            t!("settings.history.clear_title"),
            t!("settings.history.clear_message"),
            t!("common.delete"),
            true,
            move |window, cx| {
                let ws = ws.clone();
                let task = runtime::spawn(cx, async move { ws.clear_history(None).await });
                window
                    .spawn(cx, async move |cx| {
                        let res = task.await;
                        let _ = cx.update(|window, cx| match res {
                            Ok(()) => ui::success(window, cx, t!("settings.history.cleared")),
                            Err(e) => ui::error(
                                window,
                                cx,
                                t!("settings.history.clear_failed", error = e),
                            ),
                        });
                    })
                    .detach();
            },
        );
    }

    fn render_card(
        &self,
        title: impl Into<gpui::SharedString>,
        icon: IconName,
        cx: &Context<Self>,
    ) -> gpui::Div {
        ui::card(cx).p_5().gap_4().w_full().max_w(px(760.)).child(
            h_flex()
                .gap_2()
                .items_center()
                .child(ui::icon(icon).size(px(18.)).text_color(cx.theme().primary))
                .child(div().text_lg().font_semibold().child(title.into())),
        )
    }

    fn render_appearance(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let settings = self.model.read(cx).settings.clone();
        let dark = cx.theme().is_dark();
        self.render_card(t!("settings.appearance.title"), IconName::Palette, cx)
            .child(ui::field_with_hint(
                t!("settings.language.label"),
                div().w(px(280.)).child(Select::new(&self.language)),
                t!("settings.language.hint"),
                cx,
            ))
            .child(ui::field(
                t!("settings.appearance.theme"),
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("theme-dark")
                            .icon(ui::icon(IconName::Moon))
                            .label(t!("settings.appearance.dark"))
                            .when(dark, |b| b.primary())
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.set_dark(true, window, cx)
                            })),
                    )
                    .child(
                        Button::new("theme-light")
                            .icon(ui::icon(IconName::Sun))
                            .label(t!("settings.appearance.light"))
                            .when(!dark, |b| b.primary())
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.set_dark(false, window, cx)
                            })),
                    ),
                cx,
            ))
            .child(ui::field(
                t!("settings.font.size"),
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("font-smaller")
                            .small()
                            .icon(ui::icon(IconName::Minus))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.change_font_size(-1., cx)
                            })),
                    )
                    .child(
                        div()
                            .w(px(48.))
                            .text_center()
                            .child(format!("{:.0} px", settings.font_size)),
                    )
                    .child(
                        Button::new("font-bigger")
                            .small()
                            .icon(ui::icon(IconName::Plus))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.change_font_size(1., cx)
                            })),
                    ),
                cx,
            ))
            .child(ui::field_with_hint(
                t!("settings.font.family"),
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.font_family)))
                    .child(
                        Button::new("font-apply")
                            .label(t!("settings.font.apply"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.apply_font_family(window, cx)
                            })),
                    ),
                t!("settings.font.family_hint"),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("use-agent")
                            .label(t!("settings.agent.label"))
                            .checked(settings.use_agent)
                            .on_click(cx.listener(|this, v: &bool, _, cx| this.set_agent(*v, cx))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("settings.agent.hint")),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("telnet-auto-login")
                            .label(t!("settings.telnet_auto_login.label"))
                            .checked(settings.telnet_auto_login)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.set_telnet_auto_login(*v, cx)
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("settings.telnet_auto_login.hint")),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                Switch::new("autocomplete")
                                    .label(t!("settings.autocomplete.label"))
                                    .checked(settings.autocomplete)
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        this.set_autocomplete(*v, cx)
                                    })),
                            )
                            .child(
                                Button::new("clear-history")
                                    .xsmall()
                                    .ghost()
                                    .icon(ui::icon(IconName::Trash))
                                    .label(t!("settings.history.clear"))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.clear_history(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("settings.autocomplete.hint")),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new("ai-failed-chip")
                            .label(t!("settings.ai_failed_chip.label"))
                            .checked(settings.ai_failed_chip)
                            .on_click(
                                cx.listener(|this, v: &bool, _, cx| {
                                    this.set_ai_failed_chip(*v, cx)
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("settings.ai_failed_chip.hint")),
                    ),
            )
    }

    /// The current account: who, which server, sync and two-step
    /// verification; the accounts themselves are managed in their page.
    fn render_account(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let m = self.model.read(cx);
        let logged_in = m.logged_in();
        let user = m.current_account_name().unwrap_or_default();
        // An alias stands for the account: the name the server knows is not
        // shown with it.
        let aliased = m
            .current_account
            .is_some_and(|id| m.settings.account_aliases.contains_key(&id));
        let display_name =
            m.me.as_ref()
                .map(|u| u.name.clone())
                .filter(|n| !n.is_empty() && !aliased);
        let is_admin = m.is_admin();
        let url = m.server_url.clone().unwrap_or_default();
        let syncing = m.syncing;
        let last = m.last_sync.clone();
        let online = m.events_online;
        let accounts = m.accounts.len();
        let pending = m.pending_verification.clone();
        let theme = cx.theme();
        let card = self.render_card(t!("settings.account.title"), IconName::Cloud, cx);
        let manage = Button::new("manage-accounts")
            .icon(ui::icon(IconName::Users))
            .label(tn!("settings.account.manage", accounts))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.show_page(SettingsPage::Accounts, window, cx)
            }));
        if !logged_in {
            return card
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(if accounts == 0 {
                            t!("settings.account.none")
                        } else {
                            t!("settings.account.current_signed_out")
                        }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .when_some(pending, |this, p| {
                            let model = self.model.clone();
                            this.child(
                                Button::new("enter-code")
                                    .primary()
                                    .icon(ui::icon(IconName::Mail))
                                    .label(t!("accounts.enter_code"))
                                    .on_click(move |_: &ClickEvent, window, cx| {
                                        add_account::open(
                                            model.clone(),
                                            add_account::Start::Verify(p.account),
                                            window,
                                            cx,
                                        )
                                    }),
                            )
                        })
                        .child(
                            Button::new("add-account")
                                .primary()
                                .icon(ui::icon(IconName::UserPlus))
                                .label(t!("accounts.add"))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    add_account::open(
                                        this.model.clone(),
                                        add_account::Start::Choose,
                                        window,
                                        cx,
                                    )
                                })),
                        )
                        .when(accounts > 0, |this| this.child(manage)),
                );
        }
        let (last_text, last_color) = match &last {
            Some(Ok(sync)) => (
                t!(
                    "settings.account.last_sync",
                    changes = t!(
                        "settings.account.sync_changes",
                        pushed = sync.pushed,
                        pulled = sync.pulled
                    ),
                    time = sync.at.format("%H:%M:%S")
                ),
                theme.muted_foreground,
            ),
            Some(Err(e)) => (t!("settings.account.sync_error", error = e), theme.danger),
            None => (t!("settings.account.never_synced"), theme.muted_foreground),
        };
        card.child(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .when_some(display_name, |this, n| {
                            this.child(div().font_semibold().child(n))
                        })
                        .child(div().font_medium().child(user))
                        .child(ui::pill(
                            if online {
                                t!("settings.account.online")
                            } else {
                                t!("settings.account.offline")
                            },
                            if online { theme.success } else { theme.warning },
                        ))
                        .when(is_admin, |this| {
                            this.child(ui::pill(t!("settings.account.server_admin"), theme.primary))
                        }),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(url),
                )
                .child(div().text_sm().text_color(last_color).child(last_text)),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t!("settings.account.sync_hint")),
        )
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("sync-now")
                        .primary()
                        .icon(ui::icon(IconName::RefreshCw))
                        .label(t!("settings.account.sync_now"))
                        .loading(syncing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.model.update(cx, |m, cx| m.sync_now(cx));
                        })),
                )
                .child(
                    Button::new("web-account")
                        .icon(ui::icon(IconName::ExternalLink))
                        .label(t!("settings.account.web_account"))
                        .tooltip(t!("settings.account.web_account_tooltip"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            let url = this.model.read(cx).server_url.clone().unwrap_or_default();
                            if let Some(link) = web_link(&url, "/app/account") {
                                cx.open_url(&link);
                            }
                        })),
                )
                .child(manage),
        )
        .child(self.two_factor.clone())
        .children(self.personal_ca.as_ref().map(|(_, ca)| {
            div()
                .pt_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(ca.clone())
        }))
        .children(self.personal_host_ca.as_ref().map(|ca| {
            div()
                .pt_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(ca.clone())
        }))
    }

    /// Settings → Security: the current account's end-to-end encryption,
    /// linked identities and activity.
    fn render_security(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let m = self.model.read(cx);
        let current = m.current_account.filter(|_| m.logged_in());
        let Some(account) = current else {
            return ui::empty_state(
                IconName::ShieldLock,
                t!("settings.security.signed_out"),
                t!("settings.security.signed_out_hint"),
                cx,
            )
            .into_any_element();
        };
        let e2ee = m.e2ee_supported(account);
        let sso = m.sso_supported(account);
        v_flex()
            .gap_5()
            .when(e2ee, |this| {
                this.child(ui::card(cx).p_4().gap_3().child(self.e2ee.clone()))
            })
            .when(!e2ee, |this| {
                this.child(
                    ui::card(cx).p_4().child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("settings.security.no_e2ee")),
                    ),
                )
            })
            .when(sso, |this| {
                this.child(ui::card(cx).p_4().child(self.identities.clone()))
            })
            .into_any_element()
    }

    /// Settings → Activity: the current account's audit (servers with the
    /// extended audit).
    fn render_activity(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let m = self.model.read(cx);
        let account = m.current_account.filter(|_| m.logged_in());
        let panel = self
            .activity
            .as_ref()
            .filter(|(a, _)| Some(*a) == account)
            .map(|(_, v)| v.clone());
        match panel {
            Some(p) => ui::card(cx).p_4().child(p).into_any_element(),
            None => ui::empty_state(
                IconName::ScrollText,
                t!("settings.activity.none"),
                t!("settings.activity.none_hint"),
                cx,
            )
            .into_any_element(),
        }
    }

    fn render_updates(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let u = self.updates.read(cx);
        let status = u.status.clone();
        let text = u.status_text();
        // Without an updater of its own (a Flatpak, or a build without
        // updates) there is nothing to check: only the status is shown.
        let checks = u.checks();
        let ready = u.ready_version().is_some();
        let busy = matches!(
            status,
            UpdateStatus::Checking | UpdateStatus::Downloading(_)
        );
        let available = matches!(status, UpdateStatus::Available(_));
        self.render_card(t!("settings.updates.title"), IconName::Download, cx)
            .child(
                v_flex()
                    .gap_1()
                    .child(div().font_medium().child(t!(
                        "settings.updates.installed",
                        version = update::current_version()
                    )))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(text),
                    ),
            )
            .when(checks, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("check-updates")
                                .icon(ui::icon(IconName::RefreshCw))
                                .label(t!("settings.updates.check"))
                                .loading(busy)
                                .disabled(ready)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.updates.update(cx, |u, cx| u.check_now(cx));
                                })),
                        )
                        .when(ready, |this| {
                            this.child(
                                Button::new("restart-update")
                                    .primary()
                                    .label(t!("settings.updates.restart"))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.updates.read(cx).restart_now();
                                    })),
                            )
                        })
                        .when(available, |this| {
                            this.child(
                                Button::new("open-releases")
                                    .icon(ui::icon(IconName::ExternalLink))
                                    .label(t!("settings.updates.download"))
                                    .on_click(|_: &ClickEvent, _, cx| {
                                        cx.open_url(update::RELEASES_PAGE)
                                    }),
                            )
                        }),
                )
            })
    }

    fn render_about(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let dir = self.model.read(cx).ws.dir.display().to_string();
        self.render_card(t!("settings.about.title"), IconName::Info, cx)
            .child(div().text_sm().child(t!("settings.about.description")))
            .child(ui::field(
                t!("settings.about.local_data"),
                div().text_sm().font_family(ui::mono_family(cx)).child(dir),
                cx,
            ))
            .child(
                Button::new("repo")
                    .small()
                    .ghost()
                    .icon(ui::icon(IconName::Github))
                    .label(t!("settings.about.source_code"))
                    .on_click(|_: &ClickEvent, _, cx| {
                        cx.open_url("https://github.com/TermoakSSH/desktop")
                    }),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = TabBar::new("settings-pages")
            .segmented()
            .selected_index(match self.page {
                SettingsPage::General => 0,
                SettingsPage::Security => 1,
                SettingsPage::Activity => 2,
                SettingsPage::Accounts => 3,
                SettingsPage::Ai => 4,
            })
            .child(
                Tab::new()
                    .icon(ui::icon(IconName::Settings))
                    .label(t!("settings.page.general")),
            )
            .child(
                Tab::new()
                    .icon(ui::icon(IconName::ShieldLock))
                    .label(t!("settings.page.security")),
            )
            .child(
                Tab::new()
                    .icon(ui::icon(IconName::ScrollText))
                    .label(t!("settings.page.activity")),
            )
            .child(
                Tab::new()
                    .icon(ui::icon(IconName::Users))
                    .label(t!("settings.page.accounts")),
            )
            .child(
                Tab::new()
                    .icon(ui::icon(IconName::Sparkles))
                    .label(t!("settings.page.ai")),
            )
            .on_click(cx.listener(|this, ix: &usize, window, cx| {
                let page = match *ix {
                    1 => SettingsPage::Security,
                    2 => SettingsPage::Activity,
                    3 => SettingsPage::Accounts,
                    4 => SettingsPage::Ai,
                    _ => SettingsPage::General,
                };
                this.show_page(page, window, cx);
            }));
        let header = ui::section_header(
            t!("settings.title"),
            match self.page {
                SettingsPage::General => t!("settings.subtitle"),
                SettingsPage::Security => t!("settings.subtitle_security"),
                SettingsPage::Activity => t!("settings.subtitle_activity"),
                SettingsPage::Accounts => t!("settings.subtitle_accounts"),
                SettingsPage::Ai => t!("settings.subtitle_ai"),
            },
            pages,
            cx,
        );
        match self.page {
            SettingsPage::Ai => {
                return v_flex()
                    .size_full()
                    .child(header)
                    .child(div().flex_1().min_h_0().child(self.ai.clone()));
            }
            SettingsPage::Accounts => {
                return v_flex()
                    .size_full()
                    .child(header)
                    .child(div().flex_1().min_h_0().child(self.accounts.clone()));
            }
            SettingsPage::Activity => {
                let activity = self.render_activity(cx);
                return v_flex().size_full().child(header).child(
                    div().flex_1().min_h_0().child(
                        v_flex()
                            .size_full()
                            .overflow_y_scrollbar()
                            .child(v_flex().p_6().gap_5().child(activity)),
                    ),
                );
            }
            SettingsPage::Security => {
                let security = self.render_security(cx);
                return v_flex().size_full().child(header).child(
                    div().flex_1().min_h_0().child(
                        v_flex()
                            .size_full()
                            .overflow_y_scrollbar()
                            .child(v_flex().p_6().gap_5().child(security)),
                    ),
                );
            }
            SettingsPage::General => {}
        }
        let account = self.render_account(cx);
        let appearance = self.render_appearance(cx);
        let paste = self.render_paste(cx);
        let notifications = self.render_notifications(cx);
        let hosts_tabs = self.render_hosts_tabs(cx);
        let privacy = self.render_privacy(cx);
        let lock = crate::app_lock::supported().then(|| self.render_lock(cx));
        let updates = self.render_updates(cx);
        let about = self.render_about(cx);
        v_flex().size_full().child(header).child(
            div().flex_1().min_h_0().child(
                v_flex().size_full().overflow_y_scrollbar().child(
                    v_flex()
                        .p_6()
                        .gap_5()
                        .child(account)
                        .child(appearance)
                        .child(paste)
                        .child(hosts_tabs)
                        .child(privacy)
                        .children(lock)
                        .child(notifications)
                        .child(updates)
                        .child(about),
                ),
            ),
        )
    }
}
