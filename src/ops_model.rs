//! Monitor and operations of a host without the interface: the log buffer,
//! what is worth reading again, which services keep you connected, and the
//! commands the panel writes or copies. The web has the same rules in
//! `site/js/ops-logic.js`.

use std::time::Duration;

use termoak_client::ClientError;
use termoak_ssh::{DockerSummary, HostMetrics, OpsLogOutput, SystemdUnit};

/// Lines a log keeps.
pub const MAX_LOG_LINES: usize = 5000;
/// Services drawn at a time (a host has hundreds).
pub const UNITS_PAGE: usize = 60;

/// An error of the panel or the monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsError {
    pub message: String,
    /// Reading again cannot help: no permission, the host or the connection
    /// is gone, or it wants something from a person.
    pub is_final: bool,
}

impl OpsError {
    pub fn text(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_final: false,
        }
    }

    pub fn closed() -> Self {
        Self {
            message: t!("ops.connection_closed").to_string(),
            is_final: true,
        }
    }
}

impl std::fmt::Display for OpsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<ClientError> for OpsError {
    fn from(e: ClientError) -> Self {
        let is_final = match &e {
            ClientError::Api { status, code, .. } => is_final(*status, code),
            ClientError::NotLoggedIn | ClientError::SessionExpired => true,
            _ => false,
        };
        Self {
            message: crate::state::api_error(e),
            is_final,
        }
    }
}

/// Whether an answer of the server will be the same next time.
pub fn is_final(status: u16, code: &str) -> bool {
    matches!(status, 400 | 401 | 403 | 404 | 409)
        || code.starts_with("e2ee_")
        || code.starts_with("access_")
        || matches!(code, "auth_failed" | "host_key_changed" | "host_key_unknown")
}

/// Time to the next reading after `failures` errors in a row.
pub fn poll_delay(failures: u32) -> Duration {
    Duration::from_secs((5 * 2u64.pow(failures.min(4))).min(60))
}

/// `(ms, received, sent)` counters of a reading.
pub fn net_counters(m: &HostMetrics) -> Option<(i64, u64, u64)> {
    Some((m.collected_at_ms, m.net_rx_bytes?, m.net_tx_bytes?))
}

/// Bytes per second between two readings (`None`: unknown, e.g. the host
/// restarted and its counters went back to zero).
pub fn net_rate(prev: (i64, u64, u64), now: (i64, u64, u64)) -> Option<(f64, f64)> {
    let ms = now.0 - prev.0;
    if ms <= 0 {
        return None;
    }
    let secs = ms as f64 / 1000.;
    Some((
        now.1.checked_sub(prev.1)? as f64 / secs,
        now.2.checked_sub(prev.2)? as f64 / secs,
    ))
}

/// Text without terminal escape sequences (colors, titles) and carriage
/// returns.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {}
            '\u{1b}' => match it.next() {
                Some('[') => {
                    for c in it.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = it.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            it.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            },
            c => out.push(c),
        }
    }
    out
}

/// What a log view has read so far.
#[derive(Debug, Default)]
pub struct LogBuffer {
    lines: Vec<String>,
    /// The last line has no line break yet: more of it may come.
    partial: bool,
    /// Byte to continue from (files on 0.8 servers).
    pub offset: Option<u64>,
}

impl LogBuffer {
    /// Adds an answer, or replaces what there was if it is not the
    /// continuation. Returns whether the lines changed.
    pub fn apply(&mut self, out: &OpsLogOutput) -> bool {
        // Only an error (its text also comes in `lines`, for older apps):
        // what was read stays.
        if out
            .error
            .as_deref()
            .is_some_and(|e| e.trim() == out.lines.trim())
        {
            return false;
        }
        let more = self.offset.is_some() && !out.reset;
        self.offset = out.next_offset;
        if more && out.lines.is_empty() {
            return false;
        }
        let text = strip_ansi(&out.lines);
        if !more && text.is_empty() {
            self.partial = false;
            return !std::mem::take(&mut self.lines).is_empty();
        }
        let mut new = text.split('\n').map(str::to_string);
        let before = (!more).then(|| std::mem::take(&mut self.lines));
        if !more {
            self.partial = false;
        }
        if self.partial
            && let (Some(last), Some(first)) = (self.lines.last_mut(), new.next())
        {
            last.push_str(&first);
        }
        self.lines.extend(new);
        self.partial = !text.ends_with('\n');
        if !self.partial {
            // `a\n` is one line, not one and an empty one.
            self.lines.pop();
        }
        if self.lines.len() > MAX_LOG_LINES {
            self.lines.drain(..self.lines.len() - MAX_LOG_LINES);
        }
        before.is_none_or(|b| b != self.lines)
    }

    /// The lines with `query` (all without one).
    pub fn filtered(&self, query: &str) -> Vec<String> {
        let q = query.trim().to_lowercase();
        self.lines
            .iter()
            .filter(|l| q.is_empty() || l.to_lowercase().contains(&q))
            .cloned()
            .collect()
    }
}

/// Whether the unit is at work.
pub fn is_active(unit: &SystemdUnit) -> bool {
    matches!(
        unit.active_state.as_str(),
        "active" | "activating" | "reloading"
    )
}

/// Units that match the filters: the failed ones, the active ones and the
/// rest (servers before 0.8.0 send them by name).
pub fn filter_units<'a>(
    units: &'a [SystemdUnit],
    query: &str,
    failed: bool,
) -> Vec<&'a SystemdUnit> {
    let q = query.trim().to_lowercase();
    let mut list: Vec<&SystemdUnit> = units
        .iter()
        .filter(|u| !failed || u.active_state == "failed")
        .filter(|u| {
            q.is_empty()
                || u.name.to_lowercase().contains(&q)
                || u.description.to_lowercase().contains(&q)
        })
        .collect();
    let rank = |u: &SystemdUnit| match u.active_state.as_str() {
        "failed" => 0,
        _ if is_active(u) => 1,
        _ => 2,
    };
    list.sort_by(|a, b| (rank(a), &a.name).cmp(&(rank(b), &b.name)));
    list
}

/// Whether the connection to the host may depend on a service: stopping it
/// can leave you without a way in.
pub fn is_lifeline(unit: &str) -> bool {
    let Some(name) = unit
        .strip_suffix(".service")
        .or_else(|| unit.strip_suffix(".socket"))
    else {
        return false;
    };
    let base = name.split('@').next().unwrap_or(name);
    matches!(
        base,
        "ssh"
            | "sshd"
            | "dropbear"
            | "network"
            | "networking"
            | "NetworkManager"
            | "systemd-networkd"
            | "systemd-resolved"
            | "dhcpcd"
            | "wpa_supplicant"
            | "wg-quick"
            | "tailscaled"
            | "headscale"
            | "zerotier-one"
            | "ufw"
            | "firewalld"
            | "nftables"
            | "iptables"
            | "ip6tables"
            | "netfilter-persistent"
    ) || [
        "netplan",
        "wireguard",
        "openvpn",
        "strongswan",
        "cloudflared",
        "netbird",
    ]
    .iter()
    .any(|p| base.starts_with(p))
}

/// Whether a firewall rule lets traffic in (`None`: neither yes nor no).
pub fn rule_allows(action: &str) -> Option<bool> {
    let a = action.to_uppercase();
    let has = |words: &[&str]| words.iter().any(|w| a.contains(w));
    if has(&["ALLOW", "ACCEPT", "LIMIT"]) {
        Some(true)
    } else if has(&["DENY", "DROP", "REJECT"]) {
        Some(false)
    } else {
        None
    }
}

/// Where a tunnel reaches a listening port, from the host itself.
pub fn tunnel_dest(address: &str) -> String {
    // `127.0.0.53%lo`: the interface is not part of the address.
    let a = address.split('%').next().unwrap_or_default();
    let a = a.trim_start_matches('[').trim_end_matches(']');
    match a {
        "" | "*" | "0.0.0.0" => "127.0.0.1".into(),
        "::" => "localhost".into(),
        a => a.into(),
    }
}

/// Local port to ask for: the ones below 1024 need root on this computer.
pub fn local_port(port: u16) -> u16 {
    if port < 1024 { port + 8000 } else { port }
}

/// A word safe to paste in a POSIX shell.
pub fn shell_quote(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// `ssh -L` command to reach a port of a host from any computer.
pub fn tunnel_command(
    user: Option<&str>,
    address: &str,
    ssh_port: u16,
    dest: &str,
    port: u16,
) -> String {
    let dest = if dest.contains(':') {
        format!("[{dest}]")
    } else {
        dest.to_string()
    };
    let target = match user.filter(|u| !u.is_empty()) {
        Some(u) => format!("{u}@{address}"),
        None => address.to_string(),
    };
    let ssh_port = match ssh_port {
        22 => String::new(),
        p => format!(" -p {p}"),
    };
    format!(
        "ssh -N -L {}:{dest}:{port}{ssh_port} {}",
        local_port(port),
        shell_quote(&target)
    )
}

/// Command that opens a shell in a container.
pub fn container_shell(docker: &DockerSummary, id: &str) -> String {
    let sudo = if docker.sudo { "sudo " } else { "" };
    let runtime = match docker.runtime.as_deref() {
        Some("podman") => "podman",
        _ => "docker",
    };
    format!("{sudo}{runtime} exec -it {} sh", shell_quote(id))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn out(lines: &str, next: Option<u64>) -> OpsLogOutput {
        OpsLogOutput {
            lines: lines.into(),
            next_offset: next,
            ..Default::default()
        }
    }

    #[test]
    fn follows_a_file_without_losing_or_repeating() {
        let mut b = LogBuffer::default();
        assert!(b.apply(&out("one\ntwo\n", Some(8))));
        assert!(!b.apply(&out("", Some(8))));
        assert!(b.apply(&out("thr", Some(11))));
        assert!(b.apply(&out("ee\nfour\n", Some(19))));
        assert_eq!(b.filtered(""), ["one", "two", "three", "four"]);
        assert_eq!(b.filtered("O"), ["one", "two", "four"]);
        // Rotated: it starts again.
        let mut again = out("new\n", Some(4));
        again.reset = true;
        assert!(b.apply(&again));
        assert_eq!(b.filtered(""), ["new"]);
        // An error keeps what was read.
        let mut failed = out("x: no such file", None);
        failed.error = Some("x: no such file".into());
        assert!(!b.apply(&failed));
        assert_eq!(b.filtered(""), ["new"]);
    }

    #[test]
    fn whole_logs_are_replaced() {
        let mut b = LogBuffer::default();
        assert!(b.apply(&out("a\n", None)));
        assert!(!b.apply(&out("a\n", None)));
        assert!(b.apply(&out("a\nb", None)));
        assert_eq!(b.filtered(""), ["a", "b"]);
        let long: String = (0..MAX_LOG_LINES + 10).map(|i| format!("{i}\n")).collect();
        b.apply(&out(&long, None));
        assert_eq!(b.filtered("").len(), MAX_LOG_LINES);
        assert_eq!(b.filtered("")[0], "10");
    }

    #[test]
    fn escape_sequences() {
        assert_eq!(strip_ansi("\u{1b}[31mERR\u{1b}[0m ok\r\n"), "ERR ok\n");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}a"), "a");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{1b}\\b"), "b");
        assert_eq!(strip_ansi("cut \u{1b}[3"), "cut ");
    }

    #[test]
    fn units_in_order() {
        let unit = |name: &str, state: &str| SystemdUnit {
            name: name.into(),
            load_state: "loaded".into(),
            active_state: state.into(),
            sub_state: String::new(),
            description: format!("About {name}"),
        };
        let units = [
            unit("a.service", "inactive"),
            unit("b.service", "active"),
            unit("c.service", "failed"),
        ];
        let names = |q: &str, failed: bool| -> Vec<String> {
            filter_units(&units, q, failed)
                .iter()
                .map(|u| u.name.clone())
                .collect()
        };
        assert_eq!(names("", false), ["c.service", "b.service", "a.service"]);
        assert_eq!(names("ABOUT B", false), ["b.service"]);
        assert_eq!(names("", true), ["c.service"]);
    }

    #[test]
    fn services_that_keep_you_connected() {
        for unit in [
            "ssh.service",
            "sshd.service",
            "ssh.socket",
            "wg-quick@wg0.service",
            "tailscaled.service",
            "openvpn-client@home.service",
            "firewalld.service",
        ] {
            assert!(is_lifeline(unit), "{unit}");
        }
        for unit in ["nginx.service", "sshguard.service", "networks.service"] {
            assert!(!is_lifeline(unit), "{unit}");
        }
    }

    #[test]
    fn commands() {
        assert_eq!(tunnel_dest("127.0.0.53%lo"), "127.0.0.53");
        assert_eq!(tunnel_dest("[::]"), "localhost");
        assert_eq!(
            tunnel_command(Some("ana"), "web.example.com", 2222, "127.0.0.1", 443),
            "ssh -N -L 8443:127.0.0.1:443 -p 2222 ana@web.example.com"
        );
        assert_eq!(
            tunnel_command(None, "h", 22, "fd00::1", 5432),
            "ssh -N -L 5432:[fd00::1]:5432 h"
        );
        let docker = DockerSummary {
            sudo: true,
            runtime: Some("docker".into()),
            ..Default::default()
        };
        assert_eq!(
            container_shell(&docker, "ab12"),
            "sudo docker exec -it ab12 sh"
        );
        assert_eq!(shell_quote("a b'c"), "'a b'\\''c'");
    }

    #[test]
    fn network_rate_and_retries() {
        assert_eq!(net_rate((0, 0, 0), (2000, 4000, 200)), Some((2000., 100.)));
        assert_eq!(net_rate((0, 9, 9), (2000, 1, 10)), None);
        assert_eq!(net_rate((5, 0, 0), (5, 1, 1)), None);
        assert_eq!(poll_delay(0).as_secs(), 5);
        assert_eq!(poll_delay(9).as_secs(), 60);
        assert!(is_final(404, "not_found") && !is_final(502, "ssh_error"));
        assert!(is_final(502, "host_key_changed"));
        assert_eq!(rule_allows("ALLOW IN"), Some(true));
        assert_eq!(rule_allows("jump"), None);
    }
}
