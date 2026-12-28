use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::state::{Profile, ProfileSecret};

pub const CREDENTIAL_SERVICE: &str = "ssh-lite-client";

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfilesStore {
    #[serde(default)]
    profiles: Vec<Profile>,
}

pub fn profile_credential_account(profile: &Profile) -> String {
    format!("{}|{}|{}", profile.name, profile.host, profile.username)
}

pub fn profiles_file(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed resolving app data dir: {e}"))?;
    Ok(dir.join("profiles.json"))
}

pub fn known_hosts_file(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed resolving app data dir: {e}"))?;
    Ok(dir.join("known-hosts.json"))
}

pub fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => T::default(),
    }
}

pub fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating storage directory: {e}"))?;
    }
    let body =
        serde_json::to_string_pretty(value).map_err(|e| format!("JSON serialize error: {e}"))?;
    std::fs::write(path, body).map_err(|e| format!("Failed writing {}: {e}", path.display()))
}

pub fn load_known_hosts(path: &Path) -> HashMap<String, String> {
    read_json_or_default(path)
}

pub fn save_known_hosts(path: &Path, hosts: &HashMap<String, String>) -> Result<(), String> {
    write_json_pretty(path, hosts)
}

/// Converts a legacy Node.js `ssh2` SHA-256 hex fingerprint (`SHA256:<64 hex chars>`)
/// to OpenSSH standard unpadded base64 (`SHA256:<43 base64 chars>`).
/// Already-base64 or unrecognized values are preserved as-is.
pub fn convert_legacy_fingerprint(fp: &str) -> String {
    let Some(hex) = fp.strip_prefix("SHA256:") else {
        return fp.to_string();
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return fp.to_string();
    }

    let mut bytes = [0u8; 32];
    for i in 0..32 {
        let Ok(val) = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16) else {
            return fp.to_string();
        };
        bytes[i] = val;
    }

    format!("SHA256:{}", encode_base64_no_pad(&bytes))
}

fn encode_base64_no_pad(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        }
    }
    out
}

/// Non-destructively imports `profiles.json` and `known-hosts.json` from a legacy
/// Electron `userData` folder into Tauri's `app_data_dir` on first launch.
pub fn migrate_legacy_electron_dir(legacy_config_root: &Path, target_data_dir: &Path) {
    let candidates = [
        legacy_config_root.join("SSH Lite Client"),
        legacy_config_root.join("ssh-lite-client"),
    ];

    let target_profiles = target_data_dir.join("profiles.json");
    if !target_profiles.exists() {
        for dir in &candidates {
            let legacy_profiles = dir.join("profiles.json");
            if legacy_profiles.is_file() {
                let store: ProfilesStore = read_json_or_default(&legacy_profiles);
                if !store.profiles.is_empty() {
                    let _ = write_json_pretty(&target_profiles, &store);
                    break;
                }
            }
        }
    }

    let target_known_hosts = target_data_dir.join("known-hosts.json");
    if !target_known_hosts.exists() {
        for dir in &candidates {
            let legacy_kh = dir.join("known-hosts.json");
            if legacy_kh.is_file() {
                let legacy_map: HashMap<String, String> = read_json_or_default(&legacy_kh);
                if !legacy_map.is_empty() {
                    let converted: HashMap<String, String> = legacy_map
                        .into_iter()
                        .map(|(k, v)| (k, convert_legacy_fingerprint(&v)))
                        .collect();
                    let _ = write_json_pretty(&target_known_hosts, &converted);
                    break;
                }
            }
        }
    }
}

pub fn migrate_legacy_electron_data_if_needed(app: &AppHandle) {
    let Ok(target_dir) = app.path().app_data_dir() else {
        return;
    };
    let Ok(config_root) = app.path().config_dir() else {
        return;
    };
    migrate_legacy_electron_dir(&config_root, &target_dir);
}

fn upsert_profile_in_file(path: &Path, profile: Profile) -> Result<Vec<Profile>, String> {
    if profile.name.trim().is_empty()
        || profile.host.trim().is_empty()
        || profile.username.trim().is_empty()
    {
        return Err("Profile needs name, host, and username".to_string());
    }

    let normalized = Profile {
        name: profile.name.trim().to_string(),
        host: profile.host.trim().to_string(),
        port: if profile.port == 0 { 22 } else { profile.port },
        username: profile.username.trim().to_string(),
        start_path: if profile.start_path.trim().is_empty() {
            ".".to_string()
        } else {
            profile.start_path.trim().to_string()
        },
    };

    let mut store: ProfilesStore = read_json_or_default(path);
    if let Some(existing) = store
        .profiles
        .iter_mut()
        .find(|p| p.name == normalized.name)
    {
        *existing = normalized;
    } else {
        store.profiles.push(normalized);
    }

    write_json_pretty(path, &store)?;
    Ok(store.profiles)
}

fn delete_profile_in_file(
    path: &Path,
    profile_name: &str,
) -> Result<(Option<Profile>, Vec<Profile>), String> {
    let mut store: ProfilesStore = read_json_or_default(path);
    let target = store
        .profiles
        .iter()
        .find(|p| p.name == profile_name)
        .cloned();
    store.profiles.retain(|p| p.name != profile_name);
    write_json_pretty(path, &store)?;
    Ok((target, store.profiles))
}

#[tauri::command]
pub async fn profiles_list(app: AppHandle) -> Value {
    let path = match profiles_file(&app) {
        Ok(p) => p,
        Err(error) => return json!({ "ok": false, "error": error }),
    };
    let store: ProfilesStore = read_json_or_default(&path);
    json!({ "ok": true, "profiles": store.profiles })
}

#[tauri::command]
pub async fn profiles_save(app: AppHandle, profile: Profile) -> Value {
    let path = match profiles_file(&app) {
        Ok(p) => p,
        Err(error) => return json!({ "ok": false, "error": error }),
    };

    match upsert_profile_in_file(&path, profile) {
        Ok(profiles) => json!({ "ok": true, "profiles": profiles }),
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

#[tauri::command]
pub async fn profiles_delete(app: AppHandle, profile_name: String) -> Value {
    let path = match profiles_file(&app) {
        Ok(p) => p,
        Err(error) => return json!({ "ok": false, "error": error }),
    };

    match delete_profile_in_file(&path, &profile_name) {
        Ok((target, profiles)) => {
            if let Some(profile) = target {
                let account = profile_credential_account(&profile);
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(entry) = keyring::Entry::new(CREDENTIAL_SERVICE, &account) {
                        let _ = entry.delete_credential();
                    }
                })
                .await;
            }
            json!({ "ok": true, "profiles": profiles })
        }
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

#[tauri::command]
pub async fn profiles_get_secret(profile: Profile) -> Value {
    if profile.name.trim().is_empty()
        || profile.host.trim().is_empty()
        || profile.username.trim().is_empty()
    {
        return json!({ "ok": false, "error": "Invalid profile for secret lookup" });
    }

    let account = profile_credential_account(&profile);
    let result = tokio::task::spawn_blocking(move || {
        let entry = keyring::Entry::new(CREDENTIAL_SERVICE, &account)?;
        entry.get_password()
    })
    .await;

    match result {
        Ok(Ok(raw)) => match serde_json::from_str::<ProfileSecret>(&raw) {
            Ok(secret) => json!({ "ok": true, "found": true, "secret": secret }),
            Err(err) => json!({ "ok": false, "error": format!("Invalid stored secret: {err}") }),
        },
        Ok(Err(keyring::Error::NoEntry)) => json!({ "ok": true, "found": false }),
        Ok(Err(err)) => json!({ "ok": false, "error": err.to_string() }),
        Err(err) => json!({ "ok": false, "error": err.to_string() }),
    }
}

#[tauri::command]
pub async fn profiles_save_secret(profile: Profile, secret: ProfileSecret) -> Value {
    if profile.name.trim().is_empty()
        || profile.host.trim().is_empty()
        || profile.username.trim().is_empty()
    {
        return json!({ "ok": false, "error": "Invalid profile for secret save" });
    }

    let raw = match serde_json::to_string(&secret) {
        Ok(v) => v,
        Err(err) => return json!({ "ok": false, "error": err.to_string() }),
    };

    let account = profile_credential_account(&profile);
    let result = tokio::task::spawn_blocking(move || {
        let entry = keyring::Entry::new(CREDENTIAL_SERVICE, &account)?;
        entry.set_password(&raw)
    })
    .await;

    match result {
        Ok(Ok(())) => json!({ "ok": true }),
        Ok(Err(err)) => json!({ "ok": false, "error": err.to_string() }),
        Err(err) => json!({ "ok": false, "error": err.to_string() }),
    }
}

#[tauri::command]
pub async fn profiles_delete_secret(profile: Profile) -> Value {
    if profile.name.trim().is_empty()
        || profile.host.trim().is_empty()
        || profile.username.trim().is_empty()
    {
        return json!({ "ok": false, "error": "Invalid profile for secret delete" });
    }

    let account = profile_credential_account(&profile);
    let result = tokio::task::spawn_blocking(move || {
        let entry = keyring::Entry::new(CREDENTIAL_SERVICE, &account)?;
        entry.delete_credential()
    })
    .await;

    match result {
        Ok(Ok(())) | Ok(Err(keyring::Error::NoEntry)) => json!({ "ok": true }),
        Ok(Err(err)) => json!({ "ok": false, "error": err.to_string() }),
        Err(err) => json!({ "ok": false, "error": err.to_string() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ssh-lite-test-{name}-{nanos}.json"))
    }

    #[test]
    fn profile_crud_roundtrip() {
        let path = temp_path("profiles");
        let p1 = Profile {
            name: "prod".into(),
            host: "10.0.0.5".into(),
            port: 2222,
            username: "admin".into(),
            start_path: "/etc".into(),
        };

        let list = upsert_profile_in_file(&path, p1.clone()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0], p1);

        let updated = Profile {
            host: "10.0.0.9".into(),
            ..p1
        };
        let list = upsert_profile_in_file(&path, updated.clone()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].host, "10.0.0.9");

        let (removed, remaining) = delete_profile_in_file(&path, "prod").unwrap();
        assert_eq!(removed.unwrap().host, "10.0.0.9");
        assert!(remaining.is_empty());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn known_hosts_roundtrip() {
        let path = temp_path("known-hosts");
        let mut hosts = HashMap::new();
        hosts.insert("192.168.1.20:22".into(), "SHA256:abc123".into());
        save_known_hosts(&path, &hosts).unwrap();

        let loaded = load_known_hosts(&path);
        assert_eq!(
            loaded.get("192.168.1.20:22").map(String::as_str),
            Some("SHA256:abc123")
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn credential_account_matches_electron_format() {
        let p = Profile {
            name: "pi".into(),
            host: "192.168.1.10".into(),
            port: 22,
            username: "pi".into(),
            start_path: ".".into(),
        };
        assert_eq!(profile_credential_account(&p), "pi|192.168.1.10|pi");
    }

    #[test]
    fn converts_legacy_ssh2_hex_fingerprint_to_openssh_base64() {
        // SHA-256("hello") in hex -> standard unpadded base64
        let hex_fp = "SHA256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let expected = "SHA256:LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ";
        assert_eq!(convert_legacy_fingerprint(hex_fp), expected);

        // Already OpenSSH base64 -> unchanged
        assert_eq!(convert_legacy_fingerprint(expected), expected);
    }

    #[test]
    fn migrates_legacy_electron_profiles_and_known_hosts_once() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ssh-lite-mig-{nanos}"));
        let legacy_config = root.join("config");
        let legacy_app = legacy_config.join("SSH Lite Client");
        let target_data = root.join("tauri-data");

        std::fs::create_dir_all(&legacy_app).unwrap();
        let legacy_profiles = ProfilesStore {
            profiles: vec![Profile {
                name: "home".into(),
                host: "192.168.1.20".into(),
                port: 22,
                username: "pi".into(),
                start_path: "/home/pi".into(),
            }],
        };
        write_json_pretty(&legacy_app.join("profiles.json"), &legacy_profiles).unwrap();

        let mut legacy_hosts: HashMap<String, String> = HashMap::new();
        legacy_hosts.insert(
            "192.168.1.20:22".into(),
            "SHA256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(),
        );
        write_json_pretty(&legacy_app.join("known-hosts.json"), &legacy_hosts).unwrap();

        migrate_legacy_electron_dir(&legacy_config, &target_data);

        let migrated_profiles: ProfilesStore =
            read_json_or_default(&target_data.join("profiles.json"));
        assert_eq!(migrated_profiles.profiles.len(), 1);
        assert_eq!(migrated_profiles.profiles[0].name, "home");

        let migrated_hosts = load_known_hosts(&target_data.join("known-hosts.json"));
        assert_eq!(
            migrated_hosts.get("192.168.1.20:22").map(String::as_str),
            Some("SHA256:LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ")
        );

        // Must NOT overwrite existing Tauri files on subsequent launches.
        let newer_profiles = ProfilesStore {
            profiles: vec![Profile {
                name: "new-server".into(),
                host: "10.0.0.1".into(),
                port: 2222,
                username: "root".into(),
                start_path: "/".into(),
            }],
        };
        write_json_pretty(&target_data.join("profiles.json"), &newer_profiles).unwrap();
        migrate_legacy_electron_dir(&legacy_config, &target_data);

        let after_second_run: ProfilesStore =
            read_json_or_default(&target_data.join("profiles.json"));
        assert_eq!(after_second_run.profiles.len(), 1);
        assert_eq!(after_second_run.profiles[0].name, "new-server");

        let _ = std::fs::remove_dir_all(&root);
    }
}
