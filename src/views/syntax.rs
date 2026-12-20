//! Lightweight zero-dependency syntax tokenizer for SFTP file previews and
//! config inspection (JSON, TOML, YAML, shell, Nginx/conf, Rust, Python, JS/TS,
//! SQL, Dockerfile, .env).

use gpui::{App, Hsla};
use gpui_component::ActiveTheme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Plain,
    Comment,
    String,
    Keyword,
    Number,
    Key,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Json,
    YamlToml,
    ShellConf,
    Code,
    Plain,
}

impl Language {
    pub fn from_filename(name: &str) -> Self {
        let lower = name.to_lowercase();
        let ext = lower.rsplit('.').next().unwrap_or("");
        if lower == "dockerfile" || lower.ends_with(".dockerfile") {
            return Language::ShellConf;
        }
        match ext {
            "json" | "jsonc" => Language::Json,
            "yml" | "yaml" | "toml" | "ini" | "env" => Language::YamlToml,
            "sh" | "bash" | "zsh" | "conf" | "cfg" | "nginx" | "caddy" | "service" | "unit" => {
                Language::ShellConf
            }
            "rs" | "py" | "js" | "mjs" | "ts" | "tsx" | "go" | "c" | "cpp" | "h" | "java"
            | "kt" | "swift" | "sql" | "rb" | "php" => Language::Code,
            _ => Language::Plain,
        }
    }
}

const KEYWORDS: &[&str] = &[
    "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "match", "if", "else", "for",
    "while", "loop", "return", "async", "await", "use", "mod", "const", "static", "true", "false",
    "null", "none", "def", "class", "import", "from", "try", "except", "finally", "with", "as",
    "function", "var", "export", "default", "new", "switch", "case", "break", "continue", "select",
    "where", "insert", "update", "delete", "create", "table", "server", "location", "upstream",
    "proxy_pass", "listen", "root", "fi", "then", "do", "done", "esac", "elif", "run", "cmd",
    "copy", "workdir", "expose", "entrypoint",
];

/// Tokenizes a single line into `(text, TokenKind)` spans for rendering.
pub fn highlight_line(line: &str, lang: Language) -> Vec<(String, TokenKind)> {
    if lang == Language::Plain || line.is_empty() {
        return vec![(line.to_string(), TokenKind::Plain)];
    }
    let trimmed = line.trim_start();
    if matches!(lang, Language::YamlToml | Language::ShellConf) && trimmed.starts_with('#') {
        return vec![(line.to_string(), TokenKind::Comment)];
    }
    if lang == Language::Code && (trimmed.starts_with("//") || trimmed.starts_with('#')) {
        return vec![(line.to_string(), TokenKind::Comment)];
    }

    // YAML/TOML/INI `key = value` or `key: value` prefix.
    if lang == Language::YamlToml {
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            return vec![(line.to_string(), TokenKind::Keyword)];
        }
        let sep = line.find('=').or_else(|| line.find(':'));
        if let Some(ix) = sep {
            let (left, right) = line.split_at(ix + 1);
            let mut out = vec![(left.to_string(), TokenKind::Key)];
            out.extend(scan_inline(right, lang));
            return out;
        }
    }

    scan_inline(line, lang)
}

fn scan_inline(s: &str, lang: Language) -> Vec<(String, TokenKind)> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut plain_start = 0;

    let flush_plain = |out: &mut Vec<(String, TokenKind)>, start: usize, end: usize| {
        if end > start {
            out.push((s[start..end].to_string(), TokenKind::Plain));
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        // Inline comment
        if (b == b'#' && matches!(lang, Language::YamlToml | Language::ShellConf))
            || (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' && lang == Language::Code)
        {
            flush_plain(&mut out, plain_start, i);
            out.push((s[i..].to_string(), TokenKind::Comment));
            return out;
        }
        // Quoted string
        if b == b'"' || b == b'\'' {
            flush_plain(&mut out, plain_start, i);
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let kind = if lang == Language::Json && s[i..].trim_start().starts_with(':') {
                TokenKind::Key
            } else {
                TokenKind::String
            };
            out.push((s[start..i].to_string(), kind));
            plain_start = i;
            continue;
        }
        // Number literal
        if b.is_ascii_digit()
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            flush_plain(&mut out, plain_start, start);
            out.push((s[start..i].to_string(), TokenKind::Number));
            plain_start = i;
            continue;
        }
        // Identifier / keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &s[start..i];
            if KEYWORDS.contains(&word.to_lowercase().as_str()) {
                flush_plain(&mut out, plain_start, start);
                out.push((word.to_string(), TokenKind::Keyword));
                plain_start = i;
            }
            continue;
        }
        // Advance over UTF-8 char safely
        let ch = s[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    flush_plain(&mut out, plain_start, bytes.len());
    out
}

pub fn token_color(kind: TokenKind, cx: &App) -> Hsla {
    let theme = cx.theme();
    match kind {
        TokenKind::Plain => theme.foreground,
        TokenKind::Comment => theme.muted_foreground,
        TokenKind::String => theme.success,
        TokenKind::Keyword => theme.primary,
        TokenKind::Number => theme.warning,
        TokenKind::Key => theme.info,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_json_toml_and_code() {
        let json = highlight_line(r#"  "port": 8080, "enabled": true"#, Language::Json);
        assert!(json.iter().any(|(t, k)| t == "\"port\"" && *k == TokenKind::Key));
        assert!(json.iter().any(|(t, k)| t == "8080" && *k == TokenKind::Number));
        assert!(json.iter().any(|(t, k)| t == "true" && *k == TokenKind::Keyword));

        let toml = highlight_line("listen = \"0.0.0.0:443\" # tls", Language::YamlToml);
        assert_eq!(toml[0].1, TokenKind::Key);
        assert!(toml.iter().any(|(_, k)| *k == TokenKind::String));
        assert!(toml.iter().any(|(_, k)| *k == TokenKind::Comment));

        assert_eq!(Language::from_filename("nginx.conf"), Language::ShellConf);
        assert_eq!(Language::from_filename("main.rs"), Language::Code);
        assert_eq!(Language::from_filename("Dockerfile"), Language::ShellConf);
    }
}
