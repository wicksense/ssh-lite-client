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

    #[cfg(unix)]
    #[tokio::test]
    async fn live_openssh_end_to_end_smoke_test() {
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;
        use std::process::{Child, Command, Stdio};

        use crate::sftp::{
            RemoteEntry, delete_remote_path, is_binary_content, posix_join, sort_entries,
        };
        use crate::terminal::decode_utf8_stream;
        use russh::ChannelMsg;

        if !Path::new("/usr/sbin/sshd").is_file() {
            eprintln!("Skipping live OpenSSH smoke test: /usr/sbin/sshd not installed");
            return;
        }

        struct ChildGuard(Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ssh-lite-e2e-{nanos}"));
        let work_dir = root.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();

        let host_key = root.join("host_ed25519");
        let user_ed25519 = root.join("user_ed25519");
        let user_rsa = root.join("user_rsa");
        let kh_path = root.join("known-hosts.json");

        // Generate host key, passphrase-protected Ed25519 user key, and RSA-2048 user key
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&host_key)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "smoke-pass-123", "-f"])
                .arg(&user_ed25519)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "rsa", "-b", "2048", "-N", "", "-f"])
                .arg(&user_rsa)
                .status()
                .unwrap()
                .success()
        );

        // Read OpenSSH's own SHA256 fingerprint for the host key
        let fp_out = Command::new("ssh-keygen")
            .args(["-lf"])
            .arg(root.join("host_ed25519.pub"))
            .output()
            .unwrap();
        assert!(fp_out.status.success());
        let expected_fp = String::from_utf8(fp_out.stdout)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string();
        assert!(expected_fp.starts_with("SHA256:"));

        let auth_keys = root.join("authorized_keys");
        let pub_ed = std::fs::read_to_string(root.join("user_ed25519.pub")).unwrap();
        let pub_rsa = std::fs::read_to_string(root.join("user_rsa.pub")).unwrap();
        std::fs::write(&auth_keys, format!("{pub_ed}{pub_rsa}")).unwrap();
        std::fs::set_permissions(&auth_keys, std::fs::Permissions::from_mode(0o600)).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let sshd_cfg = root.join("sshd_config");
        std::fs::write(
            &sshd_cfg,
            format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {}\n\
                 AuthorizedKeysFile {}\n\
                 PasswordAuthentication no\n\
                 PubkeyAuthentication yes\n\
                 UsePAM no\n\
                 StrictModes no\n\
                 PidFile {}\n\
                 Subsystem sftp internal-sftp\n",
                host_key.display(),
                auth_keys.display(),
                root.join("sshd.pid").display()
            ),
        )
        .unwrap();

        let _sshd = ChildGuard(
            Command::new("/usr/sbin/sshd")
                .args(["-D", "-e", "-f"])
                .arg(&sshd_cfg)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sshd"),
        );

        // Wait briefly for sshd to start listening
        for _ in 0..30 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let username = std::env::var("USER").unwrap_or_else(|_| "root".to_string());
        let state = AppState::default();
        let mut ssh_cfg = client::Config::default();
        ssh_cfg.inactivity_timeout = None;
        let ssh_cfg = Arc::new(ssh_cfg);

        // 1. First connect without TOFU -> must fail with captured OpenSSH SHA256 fingerprint
        let captured = Arc::new(Mutex::new(None));
        let handler_untrusted = ClientHandler {
            conn_id: 1,
            host: "127.0.0.1".into(),
            port,
            trusted_hosts: HashMap::new(),
            known_hosts_path: kh_path.clone(),
            trust_on_first_use: false,
            captured_untrusted_key: captured.clone(),
            state_inner: state.inner.clone(),
        };
        let first_attempt =
            client::connect(ssh_cfg.clone(), ("127.0.0.1", port), handler_untrusted).await;
        assert!(first_attempt.is_err());
        let got_key = captured.lock().await.clone().expect("host key captured");
        assert_eq!(got_key.fingerprint, expected_fp);

        // 2. Reconnect with TOFU + encrypted Ed25519 private key auth
        let handler_tofu = ClientHandler {
            conn_id: 2,
            host: "127.0.0.1".into(),
            port,
            trusted_hosts: HashMap::new(),
            known_hosts_path: kh_path.clone(),
            trust_on_first_use: true,
            captured_untrusted_key: Arc::new(Mutex::new(None)),
            state_inner: state.inner.clone(),
        };
        let mut handle = client::connect(ssh_cfg.clone(), ("127.0.0.1", port), handler_tofu)
            .await
            .expect("connect with TOFU");
        let ed_pem = std::fs::read_to_string(&user_ed25519).unwrap();
        let ed_key =
            decode_secret_key(&ed_pem, Some("smoke-pass-123")).expect("decode encrypted ed25519");
        let auth_ed = handle
            .authenticate_publickey(
                &username,
                PrivateKeyWithHashAlg::new(Arc::new(ed_key), None),
            )
            .await
            .unwrap();
        assert!(auth_ed.success(), "encrypted Ed25519 auth failed");
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;

        // 3. Reconnect using saved known-hosts.json (TOFU off) + RSA-2048 key auth
        let saved_hosts = load_known_hosts(&kh_path);
        let handler_trusted = ClientHandler {
            conn_id: 3,
            host: "127.0.0.1".into(),
            port,
            trusted_hosts: saved_hosts,
            known_hosts_path: kh_path.clone(),
            trust_on_first_use: false,
            captured_untrusted_key: Arc::new(Mutex::new(None)),
            state_inner: state.inner.clone(),
        };
        let mut handle = client::connect(ssh_cfg, ("127.0.0.1", port), handler_trusted)
            .await
            .expect("connect with saved known-hosts");
        let rsa_pem = std::fs::read_to_string(&user_rsa).unwrap();
        let rsa_key = decode_secret_key(&rsa_pem, None).expect("decode RSA key");
        let rsa_hash = handle.best_supported_rsa_hash().await.unwrap().flatten();
        let auth_rsa = handle
            .authenticate_publickey(
                &username,
                PrivateKeyWithHashAlg::new(Arc::new(rsa_key), rsa_hash),
            )
            .await
            .unwrap();
        assert!(auth_rsa.success(), "RSA SHA-2 auth failed");

        // 4. SFTP subsystem: write, read, binary detection, symlink dir, rename, recursive delete
        let sftp_ch = handle.channel_open_session().await.unwrap();
        sftp_ch.request_subsystem(true, "sftp").await.unwrap();
        let sftp = SftpSession::new(sftp_ch.into_stream()).await.unwrap();

        let remote_base = work_dir.to_string_lossy().into_owned();
        let sub_dir = posix_join(&remote_base, "nested");
        sftp.create_dir(&sub_dir).await.unwrap();
        let cfg_file = posix_join(&sub_dir, "app.conf");
        sftp.write(&cfg_file, b"port=8080\nmode=lite\n")
            .await
            .unwrap();
        let bin_file = posix_join(&remote_base, "blob.bin");
        sftp.write(&bin_file, b"\x7fELF\x02\x01\x00binary")
            .await
            .unwrap();
        let link_dir = posix_join(&remote_base, "nested_link");
        std::os::unix::fs::symlink(&sub_dir, &link_dir).unwrap();

        let read_back = sftp.read(&cfg_file).await.unwrap();
        assert!(!is_binary_content(&read_back));
        assert_eq!(
            String::from_utf8(read_back).unwrap(),
            "port=8080\nmode=lite\n"
        );

        let bin_back = sftp.read(&bin_file).await.unwrap();
        assert!(is_binary_content(&bin_back));

        // Verify directory listing + symlink-to-directory classification
        let mut entries = Vec::new();
        for item in sftp.read_dir(&remote_base).await.unwrap() {
            let name = item.file_name();
            let ftype = item.file_type();
            let entry_type = if ftype.is_dir() {
                "directory".to_string()
            } else if ftype.is_symlink() {
                let target = posix_join(&remote_base, &name);
                match sftp.metadata(&target).await {
                    Ok(m) if m.is_dir() => "directory".to_string(),
                    _ => "symlink".to_string(),
                }
            } else {
                "file".to_string()
            };
            entries.push(RemoteEntry {
                name,
                entry_type,
                size: item.metadata().size,
                mtime: item.metadata().mtime,
            });
        }
        sort_entries(&mut entries);
        assert_eq!(entries[0].name, "nested");
        assert_eq!(entries[0].entry_type, "directory");
        assert_eq!(entries[1].name, "nested_link");
        assert_eq!(entries[1].entry_type, "directory");
        assert_eq!(entries[2].name, "blob.bin");
        assert_eq!(entries[2].entry_type, "file");

        // Rename & symlink-safe recursive delete
        let renamed_cfg = posix_join(&sub_dir, "app-renamed.conf");
        sftp.rename(&cfg_file, &renamed_cfg).await.unwrap();
        assert!(sftp.try_exists(&renamed_cfg).await.unwrap());

        // Deleting symlink must NOT wipe the target directory contents
        delete_remote_path(&sftp, link_dir.clone()).await.unwrap();
        assert!(sftp.try_exists(&renamed_cfg).await.unwrap());

        // Deleting directory recursively removes nested contents + directory
        delete_remote_path(&sftp, sub_dir.clone()).await.unwrap();
        assert!(!sftp.try_exists(&sub_dir).await.unwrap());

        // 5. Interactive remote shell (non-PTY because unprivileged sshd cannot chown /dev/pts)
        let shell_ch = handle.channel_open_session().await.unwrap();
        shell_ch.request_shell(true).await.unwrap();
        let (mut shell_read, shell_write) = shell_ch.split();

        let writer_task = tokio::spawn(async move {
            let _ = shell_write
                .data_bytes(b"echo SSH_LITE_SMOKE_OK_42 && exit\n".as_slice())
                .await;
        });

        let mut output = String::new();
        let mut pending_utf8 = Vec::new();
        let read_shell = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(msg) = shell_read.wait().await {
                match msg {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                        output.push_str(&decode_utf8_stream(&mut pending_utf8, &data));
                        if output.contains("SSH_LITE_SMOKE_OK_42") {
                            break;
                        }
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
        })
        .await;
        writer_task.abort();
        assert!(
            read_shell.is_ok(),
            "timed out waiting for shell output; got: {output}"
        );
        assert!(
            output.contains("SSH_LITE_SMOKE_OK_42"),
            "unexpected shell output: {output}"
        );

        let _ = sftp.close().await;
        let _ = handle
            .disconnect(Disconnect::ByApplication, "done", "en")
            .await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
