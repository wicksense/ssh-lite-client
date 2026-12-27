use std::sync::Arc;

use russh::client::Handle;
use russh_sftp::client::SftpSession;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};

use crate::ssh::ClientHandler;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HostKeyInfo {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub name: String,
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    #[serde(default = "default_start_path")]
    pub start_path: String,
}

fn default_ssh_port() -> u16 {
    22
}

fn default_start_path() -> String {
    ".".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSecret {
    #[serde(default)]
    pub use_key_auth: bool,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub private_key: String,
    #[serde(default)]
    pub passphrase: String,
}

pub enum ShellCommand {
    Input(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Close,
}

#[derive(Default)]
pub struct SshSessionState {
    pub conn_id: u64,
    pub connected: bool,
    pub ssh_handle: Option<Arc<Handle<ClientHandler>>>,
    pub sftp: Option<Arc<SftpSession>>,
    pub shell_tx: Option<mpsc::UnboundedSender<ShellCommand>>,
    pub pending_host_key: Option<HostKeyInfo>,
}

#[derive(Clone, Default)]
pub struct AppState {
    pub inner: Arc<Mutex<SshSessionState>>,
}
