//! Cloud integrations without the interface: what each provider asks for and
//! the bodies of the requests. The web has the same rules in
//! `site/js/cloud-logic.js`.

use serde_json::{Map, Value, json};
use termoak_core::Id;
use termoak_core::store::CloudIntegration;

/// Feature of `/api/v1/info`: `null` when the administrator turned the
/// integrations off, and missing before 0.8.
const FEATURE: &str = "cloud";

pub const PROXMOX: &str = "proxmox";

/// Providers this app knows: id, name and where its tokens are created.
pub const PROVIDERS: [(&str, &str, Option<&str>); 4] = [
    (
        "hetzner",
        "Hetzner Cloud",
        Some("https://console.hetzner.cloud/"),
    ),
    (
        "digitalocean",
        "DigitalOcean",
        Some("https://cloud.digitalocean.com/account/api/tokens"),
    ),
    (
        "vultr",
        "Vultr",
        Some("https://my.vultr.com/settings/#settingsapi"),
    ),
    (PROXMOX, "Proxmox VE", None),
];

/// Whether a server's `/info.features` has cloud integrations.
pub fn supported(features: &Value) -> bool {
    features[FEATURE].is_object()
}

pub fn provider_label(id: &str) -> &str {
    PROVIDERS
        .iter()
        .find(|(k, ..)| *k == id)
        .map_or(id, |(_, label, _)| label)
}

/// Minutes between automatic syncs that the form offers (0: only by hand),
/// with the current value if it was set with the API.
pub fn sync_options(current: i64) -> Vec<i64> {
    let mut list = vec![0, 60, 360, 1440];
    if current > 0 && !list.contains(&current) {
        list.push(current);
        list.sort_unstable();
    }
    list
}

/// Proxmox address as people type it: `pve.lan` is `https://pve.lan:8006`.
/// `None` if it is not one.
pub fn proxmox_url(text: &str) -> Option<String> {
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    let full = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let u = url::Url::parse(&full).ok()?;
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    let host = u.host_str().filter(|h| !h.is_empty())?;
    // The URL forgets the port when it is the one of https.
    let typed_443 = full["https://".len()..]
        .split(['/', '?', '#'])
        .next()
        .is_some_and(|authority| authority.ends_with(":443"));
    let port = u.port().unwrap_or(if typed_443 { 443 } else { 8006 });
    Some(format!("https://{host}:{port}"))
}

/// The form of an integration, as typed.
#[derive(Debug, Clone, Default)]
pub struct Form {
    pub provider: String,
    /// Vault of a new one.
    pub vault_id: Option<Id>,
    pub name: String,
    /// Empty keeps the saved one.
    pub token: String,
    pub endpoint: String,
    pub network_id: Option<Id>,
    pub default_user: String,
    pub tag_prefix: String,
    pub auto_sync_minutes: i64,
}

/// What is missing or wrong in the form (key of its text).
pub fn problem(form: &Form, creating: bool) -> Option<&'static str> {
    if form.name.trim().is_empty() || (creating && form.token.trim().is_empty()) {
        Some("cloud.required")
    } else if form.provider == PROXMOX && proxmox_url(&form.endpoint).is_none() {
        Some("cloud.endpoint_invalid")
    } else {
        None
    }
}

/// Body to create an integration, or (with `current`) to change it: only
/// what is different.
pub fn body(form: &Form, current: Option<&CloudIntegration>) -> Map<String, Value> {
    let user = form.default_user.trim();
    let mut body = Map::new();
    body.insert("name".into(), json!(form.name.trim()));
    body.insert(
        "default_user".into(),
        json!(if user.is_empty() { "root" } else { user }),
    );
    body.insert("tag_prefix".into(), json!(form.tag_prefix.trim()));
    body.insert("auto_sync_minutes".into(), json!(form.auto_sync_minutes));
    if form.provider == PROXMOX {
        body.insert("endpoint".into(), json!(proxmox_url(&form.endpoint)));
        body.insert("network_id".into(), json!(form.network_id));
    }
    let token = form.token.trim();
    let Some(current) = current else {
        body.retain(|_, v| !v.is_null() && v != "");
        body.insert("provider".into(), json!(form.provider));
        body.insert("token".into(), json!(token));
        if let Some(vault) = form.vault_id {
            body.insert("vault_id".into(), json!(vault));
        }
        return body;
    };
    let before = serde_json::to_value(current).unwrap_or_default();
    // Unset fields come empty, as null or not at all.
    let unset = |v: &Value| v.is_null() || v == "" || v == 0;
    body.retain(|k, v| *v != before[k.as_str()] && !(unset(v) && unset(&before[k.as_str()])));
    // Another server: the certificate that was accepted is not its own.
    if body.contains_key("endpoint") && current.tls_fingerprint.is_some() {
        body.insert("tls_fingerprint".into(), json!(""));
    }
    if !token.is_empty() {
        body.insert("token".into(), json!(token));
    }
    body
}

/// Whether a change is worth a sync at once.
pub fn reconnects(body: &Map<String, Value>) -> bool {
    ["token", "endpoint", "network_id"]
        .iter()
        .any(|k| body.contains_key(*k))
}

/// `ab12...` as `AB:12:...`, to compare it with what Proxmox shows.
pub fn fingerprint_text(hex: &str) -> String {
    let chars: Vec<char> = hex.to_uppercase().chars().collect();
    chars
        .chunks(2)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved() -> CloudIntegration {
        serde_json::from_value(json!({
            "id": "0190a0a0-0000-7000-8000-000000000001",
            "vault_id": "0190a0a0-0000-7000-8000-000000000002",
            "provider": "proxmox", "name": "Lab", "endpoint": "https://pve.lan:8006",
            "default_user": "root", "hint": "1234", "tls_fingerprint": "ab12",
            "auto_sync_minutes": 0, "last_count": 0, "created_at": 1, "updated_at": 1,
        }))
        .unwrap()
    }

    fn form() -> Form {
        Form {
            provider: PROXMOX.into(),
            name: "Lab".into(),
            endpoint: "pve.lan".into(),
            default_user: "root".into(),
            ..Default::default()
        }
    }

    #[test]
    fn servers_with_integrations() {
        assert!(supported(&json!({ "cloud": { "auto_sync": true } })));
        assert!(!supported(&json!({ "cloud": null })));
        assert!(!supported(&json!({})));
    }

    #[test]
    fn proxmox_addresses() {
        let url = |s| proxmox_url(s);
        assert_eq!(url("pve.lan").as_deref(), Some("https://pve.lan:8006"));
        assert_eq!(url(" https://pve.lan/ ").unwrap(), "https://pve.lan:8006");
        assert_eq!(url("https://pve.lan:443/x").unwrap(), "https://pve.lan:443");
        assert_eq!(url("10.0.0.2:9000").unwrap(), "https://10.0.0.2:9000");
        assert_eq!(url("[fd00::1]").unwrap(), "https://[fd00::1]:8006");
        for bad in ["", "https://", "http://pve.lan", "https://root@pve.lan", "a b"] {
            assert_eq!(url(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_new_one_sends_what_was_filled_in() {
        let vault = termoak_core::new_id();
        let b = body(
            &Form {
                provider: "hetzner".into(),
                vault_id: Some(vault),
                name: " Prod ".into(),
                token: " secret ".into(),
                endpoint: "ignored".into(),
                ..Default::default()
            },
            None,
        );
        assert_eq!(
            Value::Object(b),
            json!({
                "provider": "hetzner", "vault_id": vault, "name": "Prod",
                "token": "secret", "default_user": "root", "auto_sync_minutes": 0,
            })
        );
    }

    #[test]
    fn a_change_sends_only_the_difference() {
        assert!(body(&form(), Some(&saved())).is_empty());
        let b = body(
            &Form {
                endpoint: "pve2.lan".into(),
                auto_sync_minutes: 60,
                ..form()
            },
            Some(&saved()),
        );
        assert_eq!(
            Value::Object(b.clone()),
            json!({
                "endpoint": "https://pve2.lan:8006", "tls_fingerprint": "",
                "auto_sync_minutes": 60,
            })
        );
        assert!(reconnects(&b));
        let tag = Form {
            tag_prefix: "lab".into(),
            ..form()
        };
        assert!(!reconnects(&body(&tag, Some(&saved()))));
        // Leaving its network is a change to `null`.
        let mut current = saved();
        current.network_id = Some(termoak_core::new_id());
        let b = body(&form(), Some(&current));
        assert_eq!(Value::Object(b), json!({ "network_id": null }));
    }

    #[test]
    fn problems_of_the_form() {
        assert_eq!(problem(&form(), true), Some("cloud.required"));
        assert_eq!(problem(&form(), false), None);
        let bad = Form {
            endpoint: "http://x".into(),
            ..form()
        };
        assert_eq!(problem(&bad, false), Some("cloud.endpoint_invalid"));
    }

    #[test]
    fn small_texts() {
        assert_eq!(fingerprint_text("ab12ff"), "AB:12:FF");
        assert_eq!(provider_label("vultr"), "Vultr");
        assert_eq!(provider_label("new"), "new");
        assert_eq!(sync_options(0), [0, 60, 360, 1440]);
        assert_eq!(sync_options(90), [0, 60, 90, 360, 1440]);
    }
}
