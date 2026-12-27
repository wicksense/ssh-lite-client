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
}
