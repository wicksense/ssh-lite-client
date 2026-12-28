use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use russh_sftp::client::SftpSession;
use serde::Serialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::DialogExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::state::AppState;

pub const MAX_EDITABLE_FILE_BYTES: u64 = 5 * 1024 * 1024; // 5 MB safety cap for in-app text editor
pub const BINARY_CHECK_BYTES: usize = 4096;
const TRANSFER_CHUNK_SIZE: usize = 64 * 1024;
const PROGRESS_EMIT_INTERVAL_MS: u128 = 50;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub entry_type: String,
    pub size: Option<u64>,
    pub mtime: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferProgressPayload {
    op_id: String,
    direction: &'static str,
    scope: &'static str,
    phase: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_name: Option<String>,
    transferred_bytes: u64,
    total_bytes: u64,
    overall_transferred_bytes: u64,
    overall_total_bytes: u64,
    file_index: usize,
    total_files: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn emit_transfer_progress(app: &AppHandle, payload: TransferProgressPayload) {
    let _ = app.emit("transfer:progress", payload);
}

async fn get_sftp(state: &State<'_, AppState>) -> Result<Arc<SftpSession>, Value> {
    let guard = state.inner.lock().await;
    if !guard.connected {
        return Err(json!({ "ok": false, "error": "Not connected" }));
    }
    guard
        .sftp
        .clone()
        .ok_or_else(|| json!({ "ok": false, "error": "Not connected" }))
}

pub fn posix_join(base: &str, name: &str) -> String {
    let trimmed = if base.is_empty() { "." } else { base };
    if trimmed == "." {
        name.to_string()
    } else if trimmed.ends_with('/') {
        format!("{trimmed}{name}")
    } else {
        format!("{trimmed}/{name}")
    }
}

pub fn remote_basename(remote_path: &str) -> String {
    let trimmed = remote_path.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("download.txt")
        .to_string()
}

pub fn is_binary_content(data: &[u8]) -> bool {
    let probe_len = data.len().min(BINARY_CHECK_BYTES);
    data[..probe_len].contains(&0)
}

pub fn sort_entries(entries: &mut [RemoteEntry]) {
    entries.sort_by(|a, b| {
        let a_is_dir = a.entry_type == "directory";
        let b_is_dir = b.entry_type == "directory";
        b_is_dir
            .cmp(&a_is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

pub fn unique_local_path(target_dir: &Path, base_name: &str) -> PathBuf {
    let candidate = target_dir.join(base_name);
    if !candidate.exists() {
        return candidate;
    }

    let base_path = Path::new(base_name);
    let stem = base_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| base_name.to_string());
    let ext = base_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    let mut idx = 1usize;
    loop {
        let next = target_dir.join(format!("{stem} ({idx}){ext}"));
        if !next.exists() {
            return next;
        }
        idx += 1;
    }
}

#[tauri::command]
pub async fn sftp_list(state: State<'_, AppState>, remote_path: String) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    let target_dir = if remote_path.trim().is_empty() {
        ".".to_string()
    } else {
        remote_path
    };

    let dir_entries = match sftp.read_dir(&target_dir).await {
        Ok(list) => list,
        Err(err) => return Ok(json!({ "ok": false, "error": err.to_string() })),
    };

    let mut entries = Vec::new();
    for item in dir_entries {
        let name = item.file_name();
        let meta = item.metadata();
        let ftype = item.file_type();

        let entry_type = if ftype.is_dir() {
            "directory".to_string()
        } else if ftype.is_symlink() {
            let full_path = posix_join(&target_dir, &name);
            match sftp.metadata(&full_path).await {
                Ok(target_meta) if target_meta.is_dir() => "directory".to_string(),
                _ => "symlink".to_string(),
            }
        } else {
            "file".to_string()
        };

        entries.push(RemoteEntry {
            name,
            entry_type,
            size: meta.size,
            mtime: meta.mtime,
        });
    }

    sort_entries(&mut entries);
    Ok(json!({ "ok": true, "entries": entries }))
}

#[tauri::command]
pub async fn sftp_read_file(
    state: State<'_, AppState>,
    remote_path: String,
) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    let mb = MAX_EDITABLE_FILE_BYTES / (1024 * 1024);
    match sftp.metadata(&remote_path).await {
        Ok(stats) => {
            if stats.size.unwrap_or(0) > MAX_EDITABLE_FILE_BYTES {
                return Ok(json!({
                    "ok": false,
                    "error": format!(
                        "File is too large to open in editor (limit {mb} MB). Use terminal tools for large files."
                    )
                }));
            }
        }
        Err(err) => {
            return Ok(json!({
                "ok": false,
                "error": format!("Unable to read remote file metadata: {err}")
            }));
        }
    }

    let mut file = match sftp.open(&remote_path).await {
        Ok(f) => f,
        Err(err) => return Ok(json!({ "ok": false, "error": err.to_string() })),
    };

    let mut data = Vec::new();
    let mut buf = vec![0u8; TRANSFER_CHUNK_SIZE];
    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if (data.len() as u64) + (n as u64) > MAX_EDITABLE_FILE_BYTES {
                    let _ = file.close().await;
                    return Ok(json!({
                        "ok": false,
                        "error": format!("File is too large to open in editor (limit {mb} MB).")
                    }));
                }
                data.extend_from_slice(&buf[..n]);
            }
            Err(err) => {
                let _ = file.close().await;
                return Ok(json!({ "ok": false, "error": err.to_string() }));
            }
        }
    }
    let _ = file.close().await;

    if is_binary_content(&data) {
        return Ok(json!({
            "ok": false,
            "error": "This looks like a binary file and cannot be opened in the text editor."
        }));
    }

    let content = String::from_utf8_lossy(&data).into_owned();
    Ok(json!({ "ok": true, "content": content }))
}

#[tauri::command]
pub async fn sftp_write_file(
    state: State<'_, AppState>,
    remote_path: String,
    content: String,
) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    match sftp.write(&remote_path, content.as_bytes()).await {
        Ok(()) => Ok(json!({ "ok": true })),
        Err(err) => Ok(json!({ "ok": false, "error": err.to_string() })),
    }
}

#[tauri::command]
pub async fn sftp_upload_to(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_dir: String,
) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Select file to upload")
        .pick_file(move |picked| {
            let _ = tx.send(picked);
        });

    let picked = match rx.await {
        Ok(Some(fp)) => fp,
        _ => return Ok(json!({ "ok": false, "canceled": true })),
    };

    let local_path = match picked.into_path() {
        Ok(p) => p,
        Err(err) => {
            return Ok(json!({ "ok": false, "error": format!("Invalid file path: {err}") }));
        }
    };

    let file_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "upload.bin".to_string());
    let remote_path = posix_join(&remote_dir, &file_name);
    let op_id = format!("upload-{}", Uuid::new_v4());

    let total_bytes = tokio::fs::metadata(&local_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);

    emit_transfer_progress(
        &app,
        TransferProgressPayload {
            op_id: op_id.clone(),
            direction: "upload",
            scope: "single",
            phase: "start",
            file_name: Some(file_name.clone()),
            transferred_bytes: 0,
            total_bytes,
            overall_transferred_bytes: 0,
            overall_total_bytes: total_bytes,
            file_index: 1,
            total_files: 1,
            error: None,
        },
    );

    let mut local_file = match tokio::fs::File::open(&local_path).await {
        Ok(f) => f,
        Err(err) => {
            emit_transfer_progress(
                &app,
                TransferProgressPayload {
                    op_id,
                    direction: "upload",
                    scope: "single",
                    phase: "error",
                    file_name: Some(file_name),
                    transferred_bytes: 0,
                    total_bytes,
                    overall_transferred_bytes: 0,
                    overall_total_bytes: total_bytes,
                    file_index: 1,
                    total_files: 1,
                    error: Some(err.to_string()),
                },
            );
            return Ok(json!({ "ok": false, "error": err.to_string() }));
        }
    };

    let mut remote_file = match sftp.create(&remote_path).await {
        Ok(f) => f,
        Err(err) => {
            emit_transfer_progress(
                &app,
                TransferProgressPayload {
                    op_id,
                    direction: "upload",
                    scope: "single",
                    phase: "error",
                    file_name: Some(file_name),
                    transferred_bytes: 0,
                    total_bytes,
                    overall_transferred_bytes: 0,
                    overall_total_bytes: total_bytes,
                    file_index: 1,
                    total_files: 1,
                    error: Some(err.to_string()),
                },
            );
            return Ok(json!({ "ok": false, "error": err.to_string() }));
        }
    };

    let mut buf = vec![0u8; TRANSFER_CHUNK_SIZE];
    let mut transferred = 0u64;
    let mut last_emit = Instant::now();

    loop {
        match local_file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if let Err(err) = remote_file.write_all(&buf[..n]).await {
                    let _ = remote_file.close().await;
                    emit_transfer_progress(
                        &app,
                        TransferProgressPayload {
                            op_id,
                            direction: "upload",
                            scope: "single",
                            phase: "error",
                            file_name: Some(file_name),
                            transferred_bytes: transferred,
                            total_bytes,
                            overall_transferred_bytes: transferred,
                            overall_total_bytes: total_bytes,
                            file_index: 1,
                            total_files: 1,
                            error: Some(err.to_string()),
                        },
                    );
                    return Ok(json!({ "ok": false, "error": err.to_string() }));
                }
                transferred += n as u64;
                if last_emit.elapsed().as_millis() >= PROGRESS_EMIT_INTERVAL_MS {
                    last_emit = Instant::now();
                    emit_transfer_progress(
                        &app,
                        TransferProgressPayload {
                            op_id: op_id.clone(),
                            direction: "upload",
                            scope: "single",
                            phase: "progress",
                            file_name: Some(file_name.clone()),
                            transferred_bytes: transferred,
                            total_bytes,
                            overall_transferred_bytes: transferred,
                            overall_total_bytes: total_bytes,
                            file_index: 1,
                            total_files: 1,
                            error: None,
                        },
                    );
                }
            }
            Err(err) => {
                let _ = remote_file.close().await;
                emit_transfer_progress(
                    &app,
                    TransferProgressPayload {
                        op_id,
                        direction: "upload",
                        scope: "single",
                        phase: "error",
                        file_name: Some(file_name),
                        transferred_bytes: transferred,
                        total_bytes,
                        overall_transferred_bytes: transferred,
                        overall_total_bytes: total_bytes,
                        file_index: 1,
                        total_files: 1,
                        error: Some(err.to_string()),
                    },
                );
                return Ok(json!({ "ok": false, "error": err.to_string() }));
            }
        }
    }

    if let Err(err) = remote_file.close().await {
        return Ok(json!({ "ok": false, "error": err.to_string() }));
    }

    let final_total = total_bytes.max(transferred);
    emit_transfer_progress(
        &app,
        TransferProgressPayload {
            op_id,
            direction: "upload",
            scope: "single",
            phase: "done",
            file_name: Some(file_name),
            transferred_bytes: final_total,
            total_bytes: final_total,
            overall_transferred_bytes: final_total,
            overall_total_bytes: final_total,
            file_index: 1,
            total_files: 1,
            error: None,
        },
    );

    Ok(json!({
        "ok": true,
        "localPath": local_path.to_string_lossy(),
        "remotePath": remote_path
    }))
}

struct DownloadProgressCtx<'a> {
    op_id: &'a str,
    scope: &'static str,
    file_index: usize,
    total_files: usize,
    file_total: u64,
    completed_before: u64,
    overall_total: u64,
}

async fn download_single_file(
    app: &AppHandle,
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &Path,
    ctx: &DownloadProgressCtx<'_>,
) -> Result<u64, String> {
    let file_name = remote_basename(remote_path);
    let mut remote_file = sftp.open(remote_path).await.map_err(|e| e.to_string())?;
    let mut local_file = tokio::fs::File::create(local_path)
        .await
        .map_err(|e| e.to_string())?;

    let mut buf = vec![0u8; TRANSFER_CHUNK_SIZE];
    let mut transferred = 0u64;
    let mut last_emit = Instant::now();

    loop {
        match remote_file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                local_file
                    .write_all(&buf[..n])
                    .await
                    .map_err(|e| e.to_string())?;
                transferred += n as u64;

                if last_emit.elapsed().as_millis() >= PROGRESS_EMIT_INTERVAL_MS {
                    last_emit = Instant::now();
                    emit_transfer_progress(
                        app,
                        TransferProgressPayload {
                            op_id: ctx.op_id.to_string(),
                            direction: "download",
                            scope: ctx.scope,
                            phase: "progress",
                            file_name: Some(file_name.clone()),
                            transferred_bytes: transferred,
                            total_bytes: ctx.file_total,
                            overall_transferred_bytes: ctx.completed_before + transferred,
                            overall_total_bytes: ctx.overall_total,
                            file_index: ctx.file_index,
                            total_files: ctx.total_files,
                            error: None,
                        },
                    );
                }
            }
            Err(err) => {
                let _ = remote_file.close().await;
                return Err(err.to_string());
            }
        }
    }

    local_file.flush().await.map_err(|e| e.to_string())?;
    let _ = remote_file.close().await;
    Ok(transferred)
}

#[tauri::command]
pub async fn sftp_download_from(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_path: String,
) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    let suggested = remote_basename(&remote_path);
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Save remote file as")
        .set_file_name(&suggested)
        .save_file(move |picked| {
            let _ = tx.send(picked);
        });

    let picked = match rx.await {
        Ok(Some(fp)) => fp,
        _ => return Ok(json!({ "ok": false, "canceled": true })),
    };

    let local_path = match picked.into_path() {
        Ok(p) => p,
        Err(err) => {
            return Ok(json!({ "ok": false, "error": format!("Invalid file path: {err}") }));
        }
    };

    let op_id = format!("download-{}", Uuid::new_v4());
    let total_bytes = sftp
        .metadata(&remote_path)
        .await
        .ok()
        .and_then(|m| m.size)
        .unwrap_or(0);

    emit_transfer_progress(
        &app,
        TransferProgressPayload {
            op_id: op_id.clone(),
            direction: "download",
            scope: "single",
            phase: "start",
            file_name: Some(suggested.clone()),
            transferred_bytes: 0,
            total_bytes,
            overall_transferred_bytes: 0,
            overall_total_bytes: total_bytes,
            file_index: 1,
            total_files: 1,
            error: None,
        },
    );

    let ctx = DownloadProgressCtx {
        op_id: &op_id,
        scope: "single",
        file_index: 1,
        total_files: 1,
        file_total: total_bytes,
        completed_before: 0,
        overall_total: total_bytes,
    };

    match download_single_file(&app, &sftp, &remote_path, &local_path, &ctx).await {
        Ok(bytes) => {
            let final_total = total_bytes.max(bytes);
            emit_transfer_progress(
                &app,
                TransferProgressPayload {
                    op_id,
                    direction: "download",
                    scope: "single",
                    phase: "done",
                    file_name: Some(suggested),
                    transferred_bytes: final_total,
                    total_bytes: final_total,
                    overall_transferred_bytes: final_total,
                    overall_total_bytes: final_total,
                    file_index: 1,
                    total_files: 1,
                    error: None,
                },
            );
            Ok(json!({
                "ok": true,
                "localPath": local_path.to_string_lossy(),
                "remotePath": remote_path
            }))
        }
        Err(error) => {
            emit_transfer_progress(
                &app,
                TransferProgressPayload {
                    op_id,
                    direction: "download",
                    scope: "single",
                    phase: "error",
                    file_name: Some(suggested),
                    transferred_bytes: 0,
                    total_bytes,
                    overall_transferred_bytes: 0,
                    overall_total_bytes: total_bytes,
                    file_index: 1,
                    total_files: 1,
                    error: Some(error.clone()),
                },
            );
            Ok(json!({ "ok": false, "error": error }))
        }
    }
}

#[tauri::command]
pub async fn sftp_download_many_from(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_paths: Vec<String>,
) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    if remote_paths.is_empty() {
        return Ok(json!({ "ok": false, "error": "No files selected for download" }));
    }

    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Select local folder for downloaded files")
        .pick_folder(move |picked| {
            let _ = tx.send(picked);
        });

    let picked = match rx.await {
        Ok(Some(fp)) => fp,
        _ => return Ok(json!({ "ok": false, "canceled": true })),
    };

    let target_dir = match picked.into_path() {
        Ok(p) => p,
        Err(err) => {
            return Ok(json!({ "ok": false, "error": format!("Invalid folder path: {err}") }));
        }
    };

    let op_id = format!("download-many-{}", Uuid::new_v4());
    let mut file_sizes = Vec::with_capacity(remote_paths.len());
    for rp in &remote_paths {
        let size = sftp
            .metadata(rp)
            .await
            .ok()
            .and_then(|m| m.size)
            .unwrap_or(0);
        file_sizes.push(size);
    }

    let overall_total: u64 = file_sizes.iter().sum();
    let total_files = remote_paths.len();

    emit_transfer_progress(
        &app,
        TransferProgressPayload {
            op_id: op_id.clone(),
            direction: "download",
            scope: "batch",
            phase: "start",
            file_name: Some(remote_basename(&remote_paths[0])),
            transferred_bytes: 0,
            total_bytes: file_sizes[0],
            overall_transferred_bytes: 0,
            overall_total_bytes: overall_total,
            file_index: 1,
            total_files,
            error: None,
        },
    );

    let mut downloaded = Vec::new();
    let mut completed_bytes = 0u64;

    for (idx, remote_path) in remote_paths.iter().enumerate() {
        let file_name = remote_basename(remote_path);
        let local_path = unique_local_path(&target_dir, &file_name);
        let file_total = file_sizes[idx];

        emit_transfer_progress(
            &app,
            TransferProgressPayload {
                op_id: op_id.clone(),
                direction: "download",
                scope: "batch",
                phase: "progress",
                file_name: Some(file_name.clone()),
                transferred_bytes: 0,
                total_bytes: file_total,
                overall_transferred_bytes: completed_bytes,
                overall_total_bytes: overall_total,
                file_index: idx + 1,
                total_files,
                error: None,
            },
        );

        let ctx = DownloadProgressCtx {
            op_id: &op_id,
            scope: "batch",
            file_index: idx + 1,
            total_files,
            file_total,
            completed_before: completed_bytes,
            overall_total,
        };

        match download_single_file(&app, &sftp, remote_path, &local_path, &ctx).await {
            Ok(bytes) => {
                completed_bytes += file_total.max(bytes);
                downloaded.push(json!({
                    "remotePath": remote_path,
                    "localPath": local_path.to_string_lossy()
                }));
            }
            Err(error) => {
                emit_transfer_progress(
                    &app,
                    TransferProgressPayload {
                        op_id,
                        direction: "download",
                        scope: "batch",
                        phase: "error",
                        file_name: Some(file_name),
                        transferred_bytes: 0,
                        total_bytes: file_total,
                        overall_transferred_bytes: completed_bytes,
                        overall_total_bytes: overall_total,
                        file_index: idx + 1,
                        total_files,
                        error: Some(error.clone()),
                    },
                );
                return Ok(json!({
                    "ok": false,
                    "error": format!("Failed downloading {remote_path}: {error}"),
                    "downloaded": downloaded,
                    "targetDir": target_dir.to_string_lossy()
                }));
            }
        }
    }

    let final_overall = overall_total.max(completed_bytes);
    emit_transfer_progress(
        &app,
        TransferProgressPayload {
            op_id,
            direction: "download",
            scope: "batch",
            phase: "done",
            file_name: None,
            transferred_bytes: final_overall,
            total_bytes: final_overall,
            overall_transferred_bytes: final_overall,
            overall_total_bytes: final_overall,
            file_index: total_files,
            total_files,
            error: None,
        },
    );

    Ok(json!({
        "ok": true,
        "downloaded": downloaded,
        "count": downloaded.len(),
        "targetDir": target_dir.to_string_lossy()
    }))
}

pub(crate) fn delete_remote_path<'a>(
    sftp: &'a SftpSession,
    remote_path: String,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
    Box::pin(async move {
        // Use lstat so symlinks are unlinked rather than recursing into target directories.
        let meta = sftp
            .symlink_metadata(&remote_path)
            .await
            .map_err(|e| e.to_string())?;

        if !meta.is_dir() {
            sftp.remove_file(&remote_path)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(());
        }

        let children = sftp
            .read_dir(&remote_path)
            .await
            .map_err(|e| e.to_string())?;

        for child in children {
            let child_path = posix_join(&remote_path, &child.file_name());
            delete_remote_path(sftp, child_path).await?;
        }

        sftp.remove_dir(&remote_path)
            .await
            .map_err(|e| e.to_string())
    })
}

#[tauri::command]
pub async fn sftp_rename_path(
    state: State<'_, AppState>,
    from_path: String,
    to_path: String,
) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    if from_path.is_empty() || to_path.is_empty() {
        return Ok(
            json!({ "ok": false, "error": "Both source and destination paths are required" }),
        );
    }

    match sftp.rename(&from_path, &to_path).await {
        Ok(()) => Ok(json!({ "ok": true, "fromPath": from_path, "toPath": to_path })),
        Err(err) => Ok(json!({ "ok": false, "error": err.to_string() })),
    }
}

#[tauri::command]
pub async fn sftp_delete_paths(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<Value, String> {
    let sftp = match get_sftp(&state).await {
        Ok(s) => s,
        Err(err) => return Ok(err),
    };

    if paths.is_empty() {
        return Ok(json!({ "ok": false, "error": "No paths provided for deletion" }));
    }

    let mut deleted = Vec::new();
    for remote_path in paths {
        if let Err(err) = delete_remote_path(&sftp, remote_path.clone()).await {
            return Ok(json!({
                "ok": false,
                "error": format!("Failed deleting {remote_path}: {err}"),
                "deleted": deleted
            }));
        }
        deleted.push(remote_path);
    }

    let count = deleted.len();
    Ok(json!({ "ok": true, "deleted": deleted, "count": count }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn posix_join_handles_dot_root_and_nested() {
        assert_eq!(posix_join(".", "config.yml"), "config.yml");
        assert_eq!(posix_join("/", "etc"), "/etc");
        assert_eq!(
            posix_join("/etc/nginx", "nginx.conf"),
            "/etc/nginx/nginx.conf"
        );
        assert_eq!(
            posix_join("/etc/nginx/", "nginx.conf"),
            "/etc/nginx/nginx.conf"
        );
    }

    #[test]
    fn remote_basename_extracts_filename() {
        assert_eq!(remote_basename("/etc/ssh/sshd_config"), "sshd_config");
        assert_eq!(remote_basename("notes.txt"), "notes.txt");
        assert_eq!(remote_basename("/"), "download.txt");
    }

    #[test]
    fn binary_detection_checks_nul_prefix() {
        assert!(!is_binary_content(b"hello world\nkey=value\n"));
        assert!(is_binary_content(b"\x7fELF\x02\x01\x01\x00"));

        let mut large_text = vec![b'a'; BINARY_CHECK_BYTES + 10];
        large_text[BINARY_CHECK_BYTES + 5] = 0;
        assert!(!is_binary_content(&large_text));
    }

    #[test]
    fn sort_entries_puts_directories_first_then_alphabetical() {
        let mut entries = vec![
            RemoteEntry {
                name: "zeta.txt".into(),
                entry_type: "file".into(),
                size: Some(10),
                mtime: None,
            },
            RemoteEntry {
                name: "Beta".into(),
                entry_type: "directory".into(),
                size: None,
                mtime: None,
            },
            RemoteEntry {
                name: "alpha.conf".into(),
                entry_type: "file".into(),
                size: Some(20),
                mtime: None,
            },
            RemoteEntry {
                name: "app".into(),
                entry_type: "directory".into(),
                size: None,
                mtime: None,
            },
        ];

        sort_entries(&mut entries);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["app", "Beta", "alpha.conf", "zeta.txt"]);
    }

    #[test]
    fn unique_local_path_avoids_collisions() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ssh-lite-unique-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        let p0 = unique_local_path(&dir, "report.txt");
        assert_eq!(p0, dir.join("report.txt"));
        std::fs::write(&p0, "a").unwrap();

        let p1 = unique_local_path(&dir, "report.txt");
        assert_eq!(p1, dir.join("report (1).txt"));
        std::fs::write(&p1, "b").unwrap();

        let p2 = unique_local_path(&dir, "report.txt");
        assert_eq!(p2, dir.join("report (2).txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
