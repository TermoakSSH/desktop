//! Sections of the main window.

pub mod access_policy;
pub mod access_requests;
pub mod accounts;
pub mod activity;
pub mod add_account;
pub mod admin;
pub mod ai;
pub mod ai_chat;
pub mod ai_settings;
pub mod ai_ui;
pub mod audit;
pub mod ca_panel;
pub mod cert_fields;
pub mod cloud;
pub mod e2ee;
pub mod forwards;
pub mod host_ca;
pub mod host_editor;
pub mod host_picker;
pub mod hosts;
pub mod import;
pub mod import_export;
pub mod join;
pub mod keychain;
pub mod keychain_sk;
pub mod known_hosts;
pub mod networks;
pub mod ops;
pub mod recording_player;
pub mod serial;
pub mod server_sessions;
pub mod settings;
pub mod sftp;
pub mod share;
pub mod snippet_vars;
pub mod snippets;
pub mod sso;
pub mod syntax;
pub mod team_security;
pub mod teams;
pub mod transfer;
pub mod two_factor;
pub mod upload;
pub mod vault_e2ee;
pub mod vaults;

use std::sync::Arc;

use termoak_core::Id;
use termoak_ssh::Connection;

/// Requests from the sections to the main window (open tabs).
#[derive(Clone)]
pub enum OpenRequest {
    /// SSH terminal from this computer.
    Local { host_id: Id },
    /// Terminal that lives on the server (the host's account; This device
    /// hosts: the current account).
    Server { host_id: Id },
    /// Attach to a server session of an account (`None`: the current one).
    Attach {
        session_id: Id,
        title: String,
        account: Option<Id>,
    },
    /// Join a session shared with a link (maybe on another server).
    JoinLink {
        session_id: Id,
        title: String,
        link: crate::terminal::backend::LinkJoin,
    },
    /// SFTP browser (reusing a connection if there is one).
    Sftp {
        host_id: Id,
        conn: Option<Arc<Connection>>,
    },
    /// Several hosts in a split view (one tab, a grid of terminals): added
    /// to the current workspace (`current`) or in a new tab.
    Split { hosts: Vec<Id>, current: bool },
    /// Local terminal: a shell on this computer.
    Shell,
    /// Serial terminal: a port on this computer.
    Serial(crate::terminal::serial::SerialParams),
    /// Settings → AI (where the AI runs, API keys, AI credit).
    AiSettings,
    /// A new AI task on these hosts ("Ask AI" on a group or a selection).
    AiTask { host_ids: Vec<Id> },
}
