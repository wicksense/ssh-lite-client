mod sftp;
mod ssh;
mod state;
mod storage;
mod terminal;

use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use state::AppState;

const ABOUT_MENU_ID: &str = "help_about";

fn build_app_menu(app: &tauri::App) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let file_menu = SubmenuBuilder::new(app, "File")
        .item(&PredefinedMenuItem::quit(app, None)?)
        .build()?;

    let edit_menu = SubmenuBuilder::new(app, "Edit")
        .item(&PredefinedMenuItem::undo(app, None)?)
        .item(&PredefinedMenuItem::redo(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::cut(app, None)?)
        .item(&PredefinedMenuItem::copy(app, None)?)
        .item(&PredefinedMenuItem::paste(app, None)?)
        .item(&PredefinedMenuItem::select_all(app, None)?)
        .build()?;

    let window_menu = SubmenuBuilder::new(app, "Window")
        .item(&PredefinedMenuItem::minimize(app, None)?)
        .item(&PredefinedMenuItem::close_window(app, None)?)
        .build()?;

    let about_item = MenuItemBuilder::with_id(ABOUT_MENU_ID, "About SSH Lite Client").build(app)?;
    let help_menu = SubmenuBuilder::new(app, "Help").item(&about_item).build()?;

    MenuBuilder::new(app)
        .items(&[&file_menu, &edit_menu, &window_menu, &help_menu])
        .build()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(|app| {
            storage::migrate_legacy_electron_data_if_needed(app.handle());
            let menu = build_app_menu(app)?;
            app.set_menu(menu)?;
            Ok(())
        })
        .on_menu_event(|app, event| {
            if event.id().as_ref() == ABOUT_MENU_ID {
                let version = app.package_info().version.to_string();
                let detail = format!(
                    "SSH Lite Client v{version}\n\n\
                    Lightweight SSH + SFTP editor for fast remote Linux maintenance.\n\
                    Built with Tauri v2, Rust (russh + russh-sftp), CodeMirror 6, and xterm.js."
                );
                app.dialog()
                    .message(detail)
                    .title("About SSH Lite Client")
                    .kind(MessageDialogKind::Info)
                    .show(|_| {});
            }
        })
        .invoke_handler(tauri::generate_handler![
            ssh::ssh_connect,
            ssh::ssh_disconnect,
            ssh::ssh_get_pending_host_key,
            ssh::ssh_trust_host_key,
            ssh::ssh_pick_private_key,
            storage::profiles_list,
            storage::profiles_save,
            storage::profiles_delete,
            storage::profiles_get_secret,
            storage::profiles_save_secret,
            storage::profiles_delete_secret,
            terminal::terminal_start,
            terminal::terminal_send,
            terminal::terminal_resize,
            terminal::terminal_stop,
            sftp::sftp_list,
            sftp::sftp_read_file,
            sftp::sftp_write_file,
            sftp::sftp_upload_to,
            sftp::sftp_download_from,
            sftp::sftp_download_many_from,
            sftp::sftp_rename_path,
            sftp::sftp_delete_paths,
        ])
        .run(tauri::generate_context!())
        .expect("error while running SSH Lite Client");
}
