use russh::ChannelMsg;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::mpsc;

use crate::state::{AppState, ShellCommand};

fn emit_terminal_data(app: &AppHandle, text: &str) {
    let _ = app.emit("terminal:data", text);
}

#[tauri::command]
pub async fn terminal_start(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    let (handle, conn_id) = {
        let guard = state.inner.lock().await;
        if !guard.connected {
            return Ok(json!({ "ok": false, "error": "Not connected" }));
        }
        if let Some(tx) = &guard.shell_tx
            && !tx.is_closed()
        {
            return Ok(json!({ "ok": true }));
        }
        let Some(handle) = guard.ssh_handle.clone() else {
            return Ok(json!({ "ok": false, "error": "Not connected" }));
        };
        (handle, guard.conn_id)
    };

    let mut channel = match handle.channel_open_session().await {
        Ok(ch) => ch,
        Err(err) => {
            return Ok(
                json!({ "ok": false, "error": format!("Failed opening shell channel: {err}") }),
            );
        }
    };

    if let Err(err) = channel
        .request_pty(true, "xterm-256color", 120, 30, 0, 0, &[])
        .await
    {
        let _ = channel.close().await;
        return Ok(json!({ "ok": false, "error": format!("Failed requesting PTY: {err}") }));
    }

    if let Err(err) = channel.request_shell(true).await {
        let _ = channel.close().await;
        return Ok(json!({ "ok": false, "error": format!("Failed starting remote shell: {err}") }));
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<ShellCommand>();
    {
        let mut guard = state.inner.lock().await;
        if !guard.connected || guard.conn_id != conn_id {
            let _ = channel.close().await;
            return Ok(json!({ "ok": false, "error": "Connection closed before shell started" }));
        }
        guard.shell_tx = Some(tx);
    }

    let state_inner = state.inner.clone();
    tokio::spawn(async move {
        let mut utf8_pending: Vec<u8> = Vec::new();

        loop {
            tokio::select! {
                msg = channel.wait() => {
                    match msg {
                        Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                            let text = decode_utf8_stream(&mut utf8_pending, &data);
                            if !text.is_empty() {
                                emit_terminal_data(&app, &text);
                            }
                        }
                        Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                            if !utf8_pending.is_empty() {
                                let tail = String::from_utf8_lossy(&utf8_pending).into_owned();
                                emit_terminal_data(&app, &tail);
                                utf8_pending.clear();
                            }
                            emit_terminal_data(&app, "\n[terminal closed]\n");
                            break;
                        }
                        _ => {}
                    }
                }
                cmd = rx.recv() => {
                    match cmd {
                        Some(ShellCommand::Input(bytes)) => {
                            if channel.data_bytes(bytes).await.is_err() {
                                break;
                            }
                        }
                        Some(ShellCommand::Resize { cols, rows }) => {
                            let _ = channel.window_change(cols, rows, 0, 0).await;
                        }
                        Some(ShellCommand::Close) | None => {
                            let _ = channel.data_bytes(b"exit\n".as_slice()).await;
                            let _ = channel.eof().await;
                            let _ = channel.close().await;
                            break;
                        }
                    }
                }
            }
        }

        let mut guard = state_inner.lock().await;
        if guard.conn_id == conn_id {
            guard.shell_tx = None;
        }
    });

    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn terminal_send(state: State<'_, AppState>, data: String) -> Result<Value, String> {
    let tx = state.inner.lock().await.shell_tx.clone();
    let Some(tx) = tx else {
        return Ok(json!({ "ok": false, "error": "Terminal not started" }));
    };

    if tx.send(ShellCommand::Input(data.into_bytes())).is_err() {
        return Ok(json!({ "ok": false, "error": "Terminal session is closed" }));
    }
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn terminal_resize(
    state: State<'_, AppState>,
    cols: u32,
    rows: u32,
) -> Result<Value, String> {
    let tx = state.inner.lock().await.shell_tx.clone();
    let Some(tx) = tx else {
        return Ok(json!({ "ok": false, "error": "Terminal not started" }));
    };

    let safe_cols = cols.max(20);
    let safe_rows = rows.max(8);

    if tx
        .send(ShellCommand::Resize {
            cols: safe_cols,
            rows: safe_rows,
        })
        .is_err()
    {
        return Ok(json!({ "ok": false, "error": "Terminal session is closed" }));
    }
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn terminal_stop(state: State<'_, AppState>) -> Result<Value, String> {
    let tx = state.inner.lock().await.shell_tx.take();
    if let Some(tx) = tx {
        let _ = tx.send(ShellCommand::Close);
    }
    Ok(json!({ "ok": true }))
}

/// Decodes streaming UTF-8 bytes while preserving incomplete trailing multi-byte sequences
/// across SSH packet boundaries.
pub fn decode_utf8_stream(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut output = String::new();

    loop {
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                output.push_str(valid);
                pending.clear();
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    // SAFETY: `valid_up_to` is guaranteed to be valid UTF-8.
                    let valid = std::str::from_utf8(&pending[..valid_up_to]).unwrap_or("");
                    output.push_str(valid);
                }
                match err.error_len() {
                    Some(invalid_len) => {
                        output.push('\u{FFFD}');
                        pending.drain(..valid_up_to + invalid_len);
                    }
                    None => {
                        // Incomplete multi-byte sequence at the end; retain for next packet.
                        pending.drain(..valid_up_to);
                        break;
                    }
                }
            }
        }
    }

    output
}

#[cfg(test)]
mod tests {
    use super::decode_utf8_stream;

    #[test]
    fn handles_split_multibyte_utf8_sequences() {
        let emoji = "🚀".as_bytes(); // 4 bytes
        let mut pending = Vec::new();

        let part1 = decode_utf8_stream(&mut pending, &emoji[..2]);
        assert_eq!(part1, "");
        assert_eq!(pending.len(), 2);

        let part2 = decode_utf8_stream(&mut pending, &emoji[2..]);
        assert_eq!(part2, "🚀");
        assert!(pending.is_empty());
    }

    #[test]
    fn replaces_invalid_utf8_bytes() {
        let mut pending = Vec::new();
        let text = decode_utf8_stream(&mut pending, b"hi\xffok");
        assert_eq!(text, "hi\u{FFFD}ok");
        assert!(pending.is_empty());
    }
}
