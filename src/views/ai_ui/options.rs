//! What a request to the AI can choose besides its provider: the profile
//! (a routine task with its permissions) and the reasoning effort. Both came
//! with 0.8: an older server gets neither.

use gpui::{
    ClickEvent, Context, IntoElement, ParentElement, SharedString, Styled,
    Window, div, prelude::FluentBuilder,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use gpui_component::{ActiveTheme, Selectable, Sizable, StyledExt, h_flex, v_flex};
use serde_json::Value;
use termoak_ai::profiles::AiProfile;

use crate::i18n;
use crate::ui::{self, IconName};

/// Reasoning efforts, from less to more.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn effort_name(effort: &str) -> SharedString {
    match effort {
        "low" => t!("ai.effort.low"),
        "medium" => t!("ai.effort.medium"),
        "high" => t!("ai.effort.high"),
        "xhigh" => t!("ai.effort.xhigh"),
        "max" => t!("ai.effort.max"),
        other => other.to_string().into(),
    }
}

/// A profile with its texts in the language of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub label: SharedString,
    pub hint: SharedString,
    /// What is written in the empty box when it is chosen.
    pub prompt: SharedString,
    pub mode: &'static str,
}

impl From<AiProfile> for Profile {
    fn from(p: AiProfile) -> Self {
        // One the app does not know comes with the server's texts.
        let text = |key: &str, other: String| {
            i18n::try_text(&format!("ai.profile.{}{key}", p.id)).unwrap_or(other)
        };
        Self {
            label: text("", p.label.clone()).into(),
            hint: text(".text", p.description.clone()).into(),
            prompt: text(".prompt", p.starter_prompt.clone()).into(),
            mode: match p.default_mode.as_str() {
                "read_only" => "read_only",
                "confirm" => "confirm",
                "auto" => "auto",
                _ => "ask",
            },
            id: p.id,
        }
    }
}

/// Profiles of the AI of this computer.
pub fn local_profiles() -> Vec<Profile> {
    let list = termoak_ai::builtin_profiles();
    list.into_iter().map(Profile::from).collect()
}

/// Profiles of a server (its `/ai/providers`); none before 0.8.
pub fn server_profiles(providers: &Value) -> Vec<Profile> {
    let list: Vec<AiProfile> =
        serde_json::from_value(providers["profiles"].clone()).unwrap_or_default();
    list.into_iter().map(Profile::from).collect()
}

/// The profiles as buttons; clicking the chosen one leaves it.
pub fn profile_buttons<V: 'static>(
    id: &'static str,
    profiles: &[Profile],
    chosen: Option<&str>,
    choose: impl Fn(&mut V, Option<Profile>, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &Context<V>,
) -> gpui::Div {
    let buttons = profiles.iter().enumerate().map(|(i, p)| {
        let active = chosen == Some(p.id.as_str());
        let next = (!active).then(|| p.clone());
        let choose = choose.clone();
        Button::new((id, i))
            .xsmall()
            .map(|b| if active { b.primary() } else { b.ghost() })
            .label(p.label.clone())
            .tooltip(p.hint.clone())
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                choose(this, next.clone(), window, cx);
                cx.notify();
            }))
    });
    v_flex()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_medium()
                .text_color(cx.theme().muted_foreground)
                .child(t!("ai.profiles")),
        )
        .child(h_flex().gap_1p5().flex_wrap().children(buttons))
}

/// The effort as a menu.
pub fn effort_button<V: 'static>(
    id: &'static str,
    chosen: Option<&str>,
    choose: impl Fn(&mut V, Option<String>) + Clone + 'static,
    cx: &Context<V>,
) -> impl IntoElement {
    let label = chosen.map_or_else(|| t!("ai.effort"), effort_name);
    let current = chosen.map(str::to_string);
    let me = cx.entity().downgrade();
    Button::new(id)
        .xsmall()
        .ghost()
        .icon(ui::icon(IconName::Gauge))
        .label(label)
        .selected(chosen.is_some())
        .tooltip(t!("ai.effort"))
        .dropdown_menu(move |mut menu, _, _| {
            let options = std::iter::once(None).chain(EFFORTS.into_iter().map(Some));
            for value in options {
                let label = value.map_or_else(|| t!("ai.effort.default"), effort_name);
                let (me, choose) = (me.clone(), choose.clone());
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(current.as_deref() == value)
                        .on_click(move |_, _, cx| {
                            let _ = me.update(cx, |v, cx| {
                                choose(v, value.map(str::to_string));
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn profiles_have_the_texts_of_the_app() {
        let list = local_profiles();
        assert_eq!(list.len(), 5);
        for p in &list {
            // Every one is translated.
            for key in ["", ".text", ".prompt"] {
                let key = format!("ai.profile.{}{key}", p.id);
                assert!(i18n::try_text(&key).is_some(), "{key}");
            }
        }
        let docker = list.iter().find(|p| p.id == "docker_diag").unwrap();
        assert_eq!((docker.label.as_ref(), docker.mode), ("Docker", "read_only"));
    }

    #[test]
    fn a_new_profile_keeps_the_texts_of_the_server() {
        let v = json!({ "profiles": [{
            "id": "later", "label": "Later", "description": "New", "default_mode": "x",
            "system_hint": "", "starter_prompt": "Go",
        }]});
        let list = server_profiles(&v);
        assert_eq!(
            (list[0].label.as_ref(), list[0].prompt.as_ref(), list[0].mode),
            ("Later", "Go", "ask")
        );
        assert!(server_profiles(&json!({ "providers": [] })).is_empty());
    }
}
