# SSH Lite Client

Lightweight cross-platform desktop app for quickly editing config files and scripts on remote Linux machines over SSH/SFTP.

![SSH Lite Client main window (dark mode)](docs/images/app-main-dark.png)

## Why this exists

Sometimes you just want to SSH into a Linux box (Raspberry Pi, home server, VM, etc.) and quickly edit a config file or a small script.

VS Code Remote SSH can do this, but for quick edits it can feel heavy:
- slower startup
- multiple setup/login steps
- more IDE overhead than needed for small maintenance changes

WinSCP is usually faster for file access, but it does not provide the same built-in editing flow this app is aiming for.

SSH Lite Client is built for that quick-fix workflow:
- connect fast
- browse files fast
- open/edit/save in one truly lightweight app (~3 MB installer, ~6.5 MB native binary)
- optional built-in terminal when needed

## Install

1. Go to the project's **Releases** page on GitHub.
2. Download the asset for your OS:
   - **Windows**: `SSH Lite Client_<version>_x64-setup.exe`
   - **Linux**: `SSH Lite Client_<version>_amd64.deb` or `.AppImage`
   - **macOS**: `SSH Lite Client_<version>_<arch>.dmg` or `.zip`
3. Run/install it for your platform.

### macOS (unsigned build) install note

Current macOS builds are unsigned, so Gatekeeper may block first launch with a misleading "damaged" message.

Recommended path:
1. Use the `.zip` asset.
2. Move **SSH Lite Client.app** to `/Applications`.
3. Run:
   ```bash
   xattr -dr com.apple.quarantine "/Applications/SSH Lite Client.app"
   ```
4. Right-click the app and choose **Open** for first launch.

## First-time use

1. Enter host, port, username, and password (or load a private key).
2. Click **Connect**.
3. If prompted, verify and trust the host fingerprint (`SHA256:...`).
4. Browse files on the left, open/edit on the right, and click **Save** (`Ctrl/Cmd+S`).

## Optional: Save a profile

- Fill connection details
- Enter a profile name
- Optionally check **Save credentials with profile (secure)** to store credentials in your OS keychain
- Click **Save Profile** for quick reconnects later

## Current features

- SSH connection with password (including PAM keyboard-interactive fallback) or private key (OpenSSH, PEM, PKCS#8, encrypted keys, and PuTTY `.ppk`)
- Native private key file picker
- Host key trust confirmation + saved trusted SHA-256 fingerprints
- Saved connection profiles (name, host, port, username, start path)
- Optional secure credential storage in native OS keychain (Windows Credential Manager, macOS Keychain, Linux Secret Service)
- Remote directory browsing over SFTP (with symlink-to-directory support, rename, recursive delete, upload, single & multi-file download with progress)
- Fast syntax-highlighted remote file editor powered by CodeMirror 6 (Find, Replace, Go to line, dirty tracking, 5 MB / binary safety guards)
- Built-in interactive PTY terminal pane (`xterm.js`)
- Dark mode by default, with switchable light/dark theme in Settings
- Resizable file explorer pane
- Native application menu with Help -> About

## How it is built

SSH Lite Client is built with **Tauri v2 + Rust + Vite + CodeMirror 6 + xterm.js**:

- **Tauri v2**: Uses the OS native WebView instead of bundling Chromium/Node.js (~2.84 MiB Linux `.deb` package, ~6.5 MB stripped native binary).
- **Rust backend (`src-tauri/`)**:
  - `russh` + `russh-sftp` (pure Rust async SSH, PTY shell, and pipelined SFTP over `tokio`)
  - `keyring` for cross-platform OS credential storage
  - `tauri-plugin-dialog` for native file/folder pickers
- **Frontend (`src/`)**: Vanilla HTML/CSS/JS bundled with Vite, **CodeMirror 6** for fast syntax-highlighted editing, and **@xterm/xterm** for the interactive terminal (~322 KB gzipped total).

## Local development

### Prerequisites

- **Rust** (1.93+) and **Cargo**
- **Node.js** (20+) and **npm**
- **Linux only** (Ubuntu/Debian):
  ```bash
  sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev libdbus-1-dev librsvg2-dev patchelf libxdo-dev
  ```

### Run & build

```bash
# Install frontend dependencies
npm install

# Launch in development mode (Vite HMR + Rust backend)
npm run tauri:dev

# Run frontend production build + Rust unit tests + Clippy
npm run build
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings

# Build release binary and native installers
npm run tauri:build
```

## Notes

- Profiles and trusted host fingerprints are stored in the platform Tauri app data directory (`com.wicksense.sshliteclient`). On first launch, `v0.4.0+` automatically imports existing profiles and converts trusted host fingerprints from legacy Electron (`v0.3.x`) installations.
- On Windows, the NSIS installer automatically detects and removes legacy Electron (`v0.3.x`) installations before installing `v0.4.0+`.
- Packaging currently produces unsigned installers.
