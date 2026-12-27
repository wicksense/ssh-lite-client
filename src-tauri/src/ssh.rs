use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use russh::Disconnect;
use russh::client::{self, DisconnectReason, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key};
use russh_sftp::client::SftpSession;
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{Mutex, oneshot};

use crate::state::{AppState, HostKeyInfo, ShellCommand, SshSessionState};
use crate::storage::{known_hosts_file, load_known_hosts, save_known_hosts};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectConfig {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub private_key: String,
    #[serde(default)]
    pub passphrase: String,
    #[serde(default)]
    pub trust_on_first_use: bool,
}

pub struct ClientHandler {
    conn_id: u64,
    host: String,
    port: u16,
    trusted_hosts: HashMap<String, String>,
    known_hosts_path: PathBuf,
    trust_on_first_use: bool,
    captured_untrusted_key: Arc<Mutex<Option<HostKeyInfo>>>,
    state_inner: Arc<Mutex<SshSessionState>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = server_public_key
            .public_key()
            .fingerprint(HashAlg::Sha256)
            .to_string();
        let host_port = format!("{}:{}", self.host, self.port);

        if let Some(trusted) = self.trusted_hosts.get(&host_port)
            && trusted == &fingerprint
        {
            return Ok(true);
        }

        if self.trust_on_first_use {
            self.trusted_hosts.insert(host_port, fingerprint);
            let _ = save_known_hosts(&self.known_hosts_path, &self.trusted_hosts);
            let mut slot = self.captured_untrusted_key.lock().await;
            *slot = None;
            return Ok(true);
        }

        let mut slot = self.captured_untrusted_key.lock().await;
        *slot = Some(HostKeyInfo {
            host: self.host.clone(),
            port: self.port,
            fingerprint,
        });
        Ok(false)
    }

    async fn disconnected(
        &mut self,
        _reason: DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        let mut guard = self.state_inner.lock().await;
        if guard.conn_id == self.conn_id {
            guard.connected = false;
            guard.sftp = None;
            guard.ssh_handle = None;
            if let Some(tx) = guard.shell_tx.take() {
                let _ = tx.send(ShellCommand::Close);
            }
        }
        Ok(())
    }
}

async fn authenticate_password_or_kbd(
    handle: &mut client::Handle<ClientHandler>,
    username: &str,
    password: &str,
) -> Result<bool, String> {
    let auth_res = handle
        .authenticate_password(username, password)
        .await
        .map_err(|e| format!("Authentication failed: {e}"))?;

    if auth_res.success() {
        return Ok(true);
    }

    // Fallback for servers that require PAM keyboard-interactive instead of password auth.
    let mut kbd = match handle
        .authenticate_keyboard_interactive_start(username, None)
        .await
    {
        Ok(resp) => resp,
        Err(_) => return Ok(false),
    };

    for _ in 0..4 {
        match kbd {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let responses = prompts.iter().map(|_| password.to_string()).collect();
                kbd = handle
                    .authenticate_keyboard_interactive_respond(responses)
                    .await
                    .map_err(|e| format!("Keyboard-interactive authentication failed: {e}"))?;
            }
        }
    }

    Ok(false)
}

#[tauri::command]
pub async fn ssh_connect(
    app: AppHandle,
    state: State<'_, AppState>,
    config: ConnectConfig,
) -> Result<Value, String> {
    let conn_id = {
        let mut guard = state.inner.lock().await;
        if guard.connected {
            return Ok(json!({ "ok": true }));
        }
        guard.pending_host_key = None;
        guard.conn_id = guard.conn_id.wrapping_add(1);
        guard.conn_id
    };

    let host = config.host.trim().to_string();
    let username = config.username.trim().to_string();
    let port = config.port.filter(|&p| p > 0).unwrap_or(22);

    if host.is_empty() || username.is_empty() {
        return Ok(json!({ "ok": false, "error": "Host and username are required" }));
    }

    let kh_path = match known_hosts_file(&app) {
        Ok(p) => p,
        Err(error) => return Ok(json!({ "ok": false, "error": error })),
    };
    let trusted_hosts = load_known_hosts(&kh_path);
    let captured_untrusted_key = Arc::new(Mutex::new(None));

    let handler = ClientHandler {
        conn_id,
        host: host.clone(),
        port,
        trusted_hosts,
        known_hosts_path: kh_path,
        trust_on_first_use: config.trust_on_first_use,
        captured_untrusted_key: captured_untrusted_key.clone(),
        state_inner: state.inner.clone(),
    };

    let mut ssh_config = client::Config::default();
    ssh_config.inactivity_timeout = None;
    ssh_config.keepalive_interval = Some(Duration::from_secs(30));
    ssh_config.keepalive_max = 3;
    let ssh_config = Arc::new(ssh_config);

    let connect_result = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client::connect(ssh_config, (host.as_str(), port), handler),
    )
    .await;

    let mut handle = match connect_result {
        Ok(Ok(h)) => h,
        Ok(Err(err)) => {
            let untrusted = captured_untrusted_key.lock().await.clone();
            if let Some(host_key) = untrusted {
                let mut guard = state.inner.lock().await;
                guard.pending_host_key = Some(host_key.clone());
                return Ok(json!({
                    "ok": false,
                    "code": "HOST_UNTRUSTED",
                    "hostKey": host_key
                }));
            }
            return Ok(json!({ "ok": false, "error": format!("SSH connection failed: {err}") }));
        }
        Err(_) => {
            return Ok(json!({ "ok": false, "error": "Connection timed out after 12 seconds" }));
        }
    };

    let auth_ok = if !config.private_key.trim().is_empty() {
        let passphrase = if config.passphrase.is_empty() {
            None
        } else {
            Some(config.passphrase.as_str())
        };

        let key_pair = match decode_secret_key(config.private_key.trim(), passphrase) {
            Ok(k) => k,
            Err(err) => {
                let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
                return Ok(
                    json!({ "ok": false, "error": format!("Invalid private key or passphrase: {err}") }),
                );
            }
        };

        let hash_alg = if key_pair.algorithm().is_rsa() {
            handle
                .best_supported_rsa_hash()
                .await
                .ok()
                .flatten()
                .flatten()
        } else {
            None
        };

        let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash_alg);
        match handle.authenticate_publickey(&username, key_with_alg).await {
            Ok(res) => res.success(),
            Err(err) => {
                let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
                return Ok(
                    json!({ "ok": false, "error": format!("Public key auth failed: {err}") }),
                );
            }
        }
    } else {
        match authenticate_password_or_kbd(&mut handle, &username, &config.password).await {
            Ok(ok) => ok,
            Err(err) => {
                let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
                return Ok(json!({ "ok": false, "error": err }));
            }
        }
    };

    if !auth_ok {
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        return Ok(
            json!({ "ok": false, "error": "Authentication failed. Check credentials and try again." }),
        );
    }

    let channel = match handle.channel_open_session().await {
        Ok(ch) => ch,
        Err(err) => {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
            return Ok(
                json!({ "ok": false, "error": format!("Failed opening SFTP channel: {err}") }),
            );
        }
    };

    if let Err(err) = channel.request_subsystem(true, "sftp").await {
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        return Ok(json!({ "ok": false, "error": format!("SFTP subsystem init failed: {err}") }));
    }

    let sftp = match SftpSession::new(channel.into_stream()).await {
        Ok(session) => session,
        Err(err) => {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
            return Ok(json!({ "ok": false, "error": format!("SFTP init failed: {err}") }));
        }
    };

    {
        let mut guard = state.inner.lock().await;
        guard.connected = true;
        guard.ssh_handle = Some(Arc::new(handle));
        guard.sftp = Some(Arc::new(sftp));
        guard.pending_host_key = None;
    }

    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn ssh_disconnect(state: State<'_, AppState>) -> Result<Value, String> {
    let (shell_tx, sftp, handle) = {
        let mut guard = state.inner.lock().await;
        guard.connected = false;
        guard.conn_id = guard.conn_id.wrapping_add(1);
        (
            guard.shell_tx.take(),
            guard.sftp.take(),
            guard.ssh_handle.take(),
        )
    };

    if let Some(tx) = shell_tx {
        let _ = tx.send(ShellCommand::Close);
    }

    if let Some(sftp_session) = sftp {
        let _ = sftp_session.close().await;
    }

    if let Some(ssh_handle) = handle {
        let _ = ssh_handle
            .disconnect(Disconnect::ByApplication, "User disconnected", "en")
            .await;
    }

    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn ssh_get_pending_host_key(state: State<'_, AppState>) -> Result<Value, String> {
    let host_key = state.inner.lock().await.pending_host_key.clone();
    Ok(json!({ "ok": true, "hostKey": host_key }))
}

#[tauri::command]
pub async fn ssh_trust_host_key(
    app: AppHandle,
    state: State<'_, AppState>,
    host_key: HostKeyInfo,
) -> Result<Value, String> {
    if host_key.host.trim().is_empty()
        || host_key.port == 0
        || host_key.fingerprint.trim().is_empty()
    {
        return Ok(json!({ "ok": false, "error": "Invalid host key payload" }));
    }

    let kh_path = match known_hosts_file(&app) {
        Ok(p) => p,
        Err(error) => return Ok(json!({ "ok": false, "error": error })),
    };

    let mut trusted_hosts = load_known_hosts(&kh_path);
    trusted_hosts.insert(
        format!("{}:{}", host_key.host, host_key.port),
        host_key.fingerprint,
    );

    if let Err(error) = save_known_hosts(&kh_path, &trusted_hosts) {
        return Ok(json!({ "ok": false, "error": error }));
    }

    state.inner.lock().await.pending_host_key = None;
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn ssh_pick_private_key(app: AppHandle) -> Value {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Select Private Key")
        .pick_file(move |picked| {
            let _ = tx.send(picked);
        });

    let picked = match rx.await {
        Ok(Some(fp)) => fp,
        _ => return json!({ "ok": false, "canceled": true }),
    };

    let path = match picked.into_path() {
        Ok(p) => p,
        Err(err) => return json!({ "ok": false, "error": format!("Invalid file path: {err}") }),
    };

    match tokio::fs::read_to_string(&path).await {
        Ok(key_content) => json!({
            "ok": true,
            "filePath": path.to_string_lossy(),
            "keyContent": key_content
        }),
        Err(err) => json!({ "ok": false, "error": format!("Failed reading key file: {err}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::client::Handler;
    use russh::keys::PublicKey;
    use russh::keys::ssh_key::public::{Ed25519PublicKey, KeyData};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_known_hosts_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ssh-lite-kh-{tag}-{nanos}.json"))
    }

    fn test_ed25519_pubkey(seed: u8) -> PublicKeyOrCertificate {
        let key = PublicKey::new(KeyData::Ed25519(Ed25519PublicKey([seed; 32])), "test");
        PublicKeyOrCertificate::from(key)
    }

    #[tokio::test]
    async fn host_key_untrusted_then_tofu_then_trusted() {
        let kh_path = temp_known_hosts_path("flow");
        let server_key = test_ed25519_pubkey(7);
        let state = AppState::default();

        // 1. Unknown host without TOFU -> rejected and captured
        let captured = Arc::new(Mutex::new(None));
        let mut handler = ClientHandler {
            conn_id: 1,
            host: "192.168.1.50".into(),
            port: 22,
            trusted_hosts: HashMap::new(),
            known_hosts_path: kh_path.clone(),
            trust_on_first_use: false,
            captured_untrusted_key: captured.clone(),
            state_inner: state.inner.clone(),
        };

        let accepted = handler.check_server_key(&server_key).await.unwrap();
        assert!(!accepted);
        let info = captured
            .lock()
            .await
            .clone()
            .expect("untrusted key captured");
        assert_eq!(info.host, "192.168.1.50");
        assert_eq!(info.port, 22);
        assert!(info.fingerprint.starts_with("SHA256:"));

        // 2. With TOFU enabled -> accepted and saved to known-hosts.json
        let captured_tofu = Arc::new(Mutex::new(None));
        let mut tofu_handler = ClientHandler {
            conn_id: 2,
            host: "192.168.1.50".into(),
            port: 22,
            trusted_hosts: HashMap::new(),
            known_hosts_path: kh_path.clone(),
            trust_on_first_use: true,
            captured_untrusted_key: captured_tofu.clone(),
            state_inner: state.inner.clone(),
        };

        assert!(tofu_handler.check_server_key(&server_key).await.unwrap());
        assert!(captured_tofu.lock().await.is_none());

        // 3. Subsequent connection loads saved known-hosts.json -> accepted without TOFU
        let saved = load_known_hosts(&kh_path);
        assert_eq!(
            saved.get("192.168.1.50:22").map(String::as_str),
            Some(info.fingerprint.as_str())
        );

        let mut trusted_handler = ClientHandler {
            conn_id: 3,
            host: "192.168.1.50".into(),
            port: 22,
            trusted_hosts: saved,
            known_hosts_path: kh_path.clone(),
            trust_on_first_use: false,
            captured_untrusted_key: Arc::new(Mutex::new(None)),
            state_inner: state.inner.clone(),
        };
        assert!(trusted_handler.check_server_key(&server_key).await.unwrap());

        // 4. Different host key for same host:port -> rejected (MITM protection)
        let rotated_key = test_ed25519_pubkey(42);
        assert!(
            !trusted_handler
                .check_server_key(&rotated_key)
                .await
                .unwrap()
        );

        let _ = std::fs::remove_file(&kh_path);
    }
}
