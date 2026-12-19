# GITDUCK

**Google Drive for GitHub.** Mount your GitHub account, repositories, and branches as a real **Windows virtual drive** via WinFsp — upload, preview, rename, and organize files straight inside **Windows File Explorer**, backed by a **Soft-Geo** desktop manager with zero console window.

## Why GITDUCK?

Stop cloning entire repos just to drop a file, edit a config, or organize docs.

```mermaid
flowchart LR
    A["This PC (Windows Explorer)"] --> B["GITDUCK (U:)"]
    B --> C["@your-account"]
    C --> D["repo-name"]
    D --> E["files & folders (default branch flat mode)"]
    E --> F["3s debounced atomic commit via GitHub Git Data API"]
```

- **Flat default-branch mode (on by default)**: Open `U:\<account>\<repo>\` directly to your default branch's files without clicking through an extra `main\` folder. Toggle off anytime for full multi-branch browsing.
- **Right-click → New Folder creates a Private Repo**: Creating a folder under `U:\<account>\` waits for Windows Explorer to finish renaming (`New Folder` / `新增資料夾`) before calling `POST /user/repos` (`private: true`, `auto_init: true`).
- **GitHub Organizations support**: Browse both your personal account and organization repositories cleanly under `U:\<owner-or-org>\<repo>\` with owner filter pills inside the manager.
- **System Tray & Toast Notifications (`v0.2.0`)**: Closing the window while mounted minimizes cleanly to the Windows system tray (right-click to show, open drive, sync now, or safely unmount & quit). Optional native Windows toast alerts notify you when each atomic commit finishes.
- **Conflict-aware atomic commits**: Dragging 20 files into a folder coalesces them into **one single commit** (with customizable commit suffix tag). Transient network errors requeue automatically; non-fast-forward / protected branch conflicts (`409` / `422`) surface clearly instead of looping forever.
- **Refresh Trees button**: Clear cached remote directory trees on demand to pull changes pushed by teammates without remounting.
- **Soft-Geo Bento Desktop Manager (`gitduck-manager.exe`)**: Tauri v2 + React companion app featuring `Night Ops` and `Focus Light` editions, auto-mount on launch, free drive letter detection, live pending-sync badge with `Sync now`, clickable repo cards (open in Explorer or GitHub), and real-time sync activity logs.
- **Zero-hardcode auth**: Reuses `GITHUB_TOKEN` env var if set, otherwise reads your existing `gh auth login` session.

## Prerequisites

- Windows 10 / 11
- [WinFsp](https://winfsp.dev/) runtime (`winget install WinFsp.WinFsp`)
- GitHub CLI logged in (`gh auth login`) or `GITHUB_TOKEN` environment variable

## Quick Start

### Desktop Manager (Recommended)

Launch `gitduck-manager.exe` — it detects your GitHub account, picks a free drive letter (default `U:`), and auto-mounts in flat default-branch mode with zero black console window.

### CLI

```powershell
gitduck mount                          # Mount first free drive (default U:, flat mode)
gitduck mount --drive V: --branches    # Custom drive with multi-branch hierarchy
gitduck status                         # Verify GitHub auth and list repositories
gitduck create-repo my-app             # Create a new private repository
```

Press `Ctrl+C` in CLI mode to flush pending commits and unmount cleanly.

## Build from Source

Prerequisites for building: Rust stable + LLVM (`winget install LLVM.LLVM` for `libclang` used by `bindgen` inside `winfsp-sys`). `winfsp-sys` bundles its own headers, so contributors do **not** need the WinFsp Developer SDK.

```powershell
# Core tests & CLI
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test
cargo install --path . --force

# Soft-Geo Desktop Manager (Tauri v2)
cd desktop
npm install
npx tauri build --no-bundle
```

## Safety Notes

- Deleting a **file** inside a repo queues a Git deletion in the next atomic commit.
- Deleting a **real repository folder** directly from File Explorer is blocked (`STATUS_CANNOT_DELETE`) to prevent accidental repo wipes.
- All newly created repositories default to **private**.

## License

[MIT](LICENSE)
