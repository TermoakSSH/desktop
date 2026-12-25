//! Texts of Mosh terminals: why a host that asks for Mosh got an SSH one,
//! and how long it has been silent.

use std::time::Duration;

use termoak_ssh::MoshUnavailable;

/// Why the terminal of `host` is not a Mosh one, for a notice.
pub fn no_mosh_text(host: &str, why: &MoshUnavailable) -> String {
    match why {
        MoshUnavailable::NotInstalled => t!("terminal.mosh.not_installed", host = host),
        MoshUnavailable::Route => t!("terminal.mosh.route", host = host),
        MoshUnavailable::NoUdp { port } => {
            t!("terminal.mosh.no_udp", host = host, port = port)
        }
        MoshUnavailable::Failed(detail) => {
            t!("terminal.mosh.failed", host = host, error = detail)
        }
    }
    .to_string()
}

/// "No answer for 12 s" (in minutes from two on).
pub fn silence_text(silence: Duration) -> String {
    match silence.as_secs() {
        s if s < 120 => t!("terminal.mosh.silent", seconds = s),
        s => t!("terminal.mosh.silent_minutes", minutes = s / 60),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_why_and_how_long() {
        let text = no_mosh_text("web-1", &MoshUnavailable::NoUdp { port: 60001 });
        assert!(text.contains("web-1") && text.contains("60001"), "{text}");
        let text = no_mosh_text("web-1", &MoshUnavailable::Failed("no locale".into()));
        assert!(text.contains("no locale"), "{text}");
        assert!(silence_text(Duration::from_secs(12)).contains("12"));
        let long = silence_text(Duration::from_secs(600));
        assert!(long.contains("10") && !long.contains("600"), "{long}");
    }
}
