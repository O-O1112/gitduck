#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gitduck::auth::resolve_github_token;
use gitduck::cache::Store;
use gitduck::events::{EventKind, EventLog};
use gitduck::filter::is_valid_repo_name;
use gitduck::github::{is_conflict_error, GitHubClient};
use gitduck::vfs::{
    available_drive_letters, build_commit_message, is_winfsp_installed, preload_winfsp_dll,
    GitDuckFs,
};
use serde::Serialize;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, State};
use winfsp::host::{FileSystemHost, VolumeParams};
use winfsp::winfsp_init;

struct MountSession {
    drive: String,
    flat_mode: bool,
    stop: Arc<AtomicBool>,
    flush_now: Arc<AtomicBool>,
    store: Arc<Mutex<Store>>,
    handle: Option<JoinHandle<()>>,
}

struct AppState {
    client: Option<GitHubClient>,
    account_login: Option<String>,
    repo_count: Option<usize>,
    repos: Vec<RepoSummary>,
    owners: Vec<String>,
    mount: Option<MountSession>,
    events: EventLog,
    winfsp_installed: bool,
    available_drives: Vec<String>,
    commit_prefix: String,
    toast_enabled: bool,
    quitting: bool,
}

#[derive(Debug, Clone, Serialize)]
struct RepoSummary {
    owner: String,
    name: String,
    private: bool,
    default_branch: String,
}

#[derive(Debug, Clone, Serialize)]
struct EventDto {
    timestamp: String,
    kind: String,
    message: String,
}

#[derive(Debug, Clone, Serialize)]
struct StateSnapshot {
    account_login: Option<String>,
    repo_count: usize,
    repos: Vec<RepoSummary>,
    owners: Vec<String>,
    mounted: bool,
    drive: String,
    flat_mode: bool,
    pending_count: usize,
    conflict_count: usize,
    commit_prefix: String,
    toast_enabled: bool,
    winfsp_installed: bool,
    available_drives: Vec<String>,
    events: Vec<EventDto>,
}

struct SharedState(Mutex<AppState>);

impl AppState {
    fn new() -> Self {
        let events = EventLog::new();
        let winfsp_installed = is_winfsp_installed();
        let available_drives = available_drive_letters();
        let mut s = Self {
            client: None,
            account_login: None,
            repo_count: None,
            repos: Vec::new(),
            owners: Vec::new(),
            mount: None,
            events,
            winfsp_installed,
            available_drives,
            commit_prefix: "GITDUCK".to_string(),
            toast_enabled: true,
            quitting: false,
        };
        if !winfsp_installed {
            s.events.warn(
                "WinFsp runtime not detected. Install via: winget install WinFsp.WinFsp",
            );
        }
        s.connect();
        s
    }

    fn connect(&mut self) {
        self.winfsp_installed = is_winfsp_installed();
        self.available_drives = available_drive_letters();
        let token = match resolve_github_token() {
            Ok(t) => t,
            Err(e) => {
                self.events.error(e);
                return;
            }
        };
        let client = match GitHubClient::new(token) {
            Ok(c) => c,
            Err(e) => {
                self.events.error(e);
                return;
            }
        };
        match client.current_user() {
            Ok(user) => {
                let mut repos = Vec::new();
                let mut owners = vec![user.login.clone()];
                if let Ok(list) = client.list_repos() {
                    for r in list {
                        if !owners
                            .iter()
                            .any(|o| o.eq_ignore_ascii_case(&r.owner.login))
                        {
                            owners.push(r.owner.login.clone());
                        }
                        repos.push(RepoSummary {
                            owner: r.owner.login,
                            name: r.name,
                            private: r.private,
                            default_branch: r.default_branch,
                        });
                    }
                }
                let count = repos.len();
                let org_count = owners.len().saturating_sub(1);
                self.events.success(format!(
                    "Connected as @{} ({count} repos across {} org(s))",
                    user.login, org_count
                ));
                self.account_login = Some(user.login);
                self.repo_count = Some(count);
                self.repos = repos;
                self.owners = owners;
                self.client = Some(client);
            }
            Err(e) => self.events.error(e),
        }
    }

    fn stop_mount(&mut self) {
        if let Some(mut session) = self.mount.take() {
            self.events
                .info(format!("Flushing pending commits and unmounting {}...", session.drive));
            session.stop.store(true, Ordering::Relaxed);
            if let Some(h) = session.handle.take() {
                let _ = h.join();
            }
            self.available_drives = available_drive_letters();
        }
    }

    fn snapshot(&self) -> StateSnapshot {
        let events = self
            .events
            .snapshot()
            .into_iter()
            .map(|e| EventDto {
                timestamp: e.timestamp,
                kind: match e.kind {
                    EventKind::Info => "info",
                    EventKind::Success => "success",
                    EventKind::Warning => "warning",
                    EventKind::Error => "error",
                }
                .to_string(),
                message: e.message,
            })
            .collect();

        let (pending_count, conflict_count) = self
            .mount
            .as_ref()
            .and_then(|m| {
                m.store
                    .lock()
                    .ok()
                    .map(|s| (s.pending_change_count(), s.conflicts.len()))
            })
            .unwrap_or((0, 0));

        let default_drive = self
            .available_drives
            .first()
            .cloned()
            .unwrap_or_else(|| "U:".to_string());

        StateSnapshot {
            account_login: self.account_login.clone(),
            repo_count: self.repo_count.unwrap_or(0),
            repos: self.repos.clone(),
            owners: self.owners.clone(),
            mounted: self.mount.is_some(),
            drive: self
                .mount
                .as_ref()
                .map(|m| m.drive.clone())
                .unwrap_or(default_drive),
            flat_mode: self.mount.as_ref().map(|m| m.flat_mode).unwrap_or(true),
            pending_count,
            conflict_count,
            commit_prefix: self.commit_prefix.clone(),
            toast_enabled: self.toast_enabled,
            winfsp_installed: self.winfsp_installed,
            available_drives: self.available_drives.clone(),
            events,
        }
    }
}

#[tauri::command]
fn get_state(state: State<'_, SharedState>) -> StateSnapshot {
    state.0.lock().unwrap().snapshot()
}

#[tauri::command]
fn reconnect_github(state: State<'_, SharedState>) -> StateSnapshot {
    let mut s = state.0.lock().unwrap();
    s.connect();
    s.snapshot()
}

#[tauri::command]
fn set_preferences(
    state: State<'_, SharedState>,
    commit_prefix: Option<String>,
    toast_enabled: Option<bool>,
) -> StateSnapshot {
    let mut s = state.0.lock().unwrap();
    if let Some(prefix) = commit_prefix {
        let clean = prefix.trim().to_string();
        let effective = if clean.is_empty() {
            "GITDUCK".to_string()
        } else {
            clean
        };
        s.commit_prefix = effective.clone();
        if let Some(m) = &s.mount {
            if let Ok(mut st) = m.store.lock() {
                st.commit_prefix = effective;
            }
        }
    }
    if let Some(enabled) = toast_enabled {
        s.toast_enabled = enabled;
    }
    s.snapshot()
}

#[tauri::command]
fn refresh_trees(state: State<'_, SharedState>) -> StateSnapshot {
    let s = state.0.lock().unwrap();
    if let Some(m) = &s.mount {
        if let Ok(mut st) = m.store.lock() {
            st.clear_tree_cache();
        }
        s.events.info("Cleared directory tree cache — next open fetches latest from GitHub");
    }
    s.snapshot()
}

#[tauri::command]
fn mount_drive(state: State<'_, SharedState>, drive: String, flat_mode: bool) -> StateSnapshot {
    let mut s = state.0.lock().unwrap();
    if s.mount.is_some() {
        return s.snapshot();
    }
    if !is_winfsp_installed() {
        s.winfsp_installed = false;
        s.events
            .error("WinFsp is not installed. Run `winget install WinFsp.WinFsp` first.");
        return s.snapshot();
    }
    s.winfsp_installed = true;

    let (Some(client), Some(login)) = (s.client.clone(), s.account_login.clone()) else {
        s.events
            .error("Not signed in to GitHub. Run `gh auth login` first.");
        return s.snapshot();
    };

    let clean_drive = drive.trim().trim_end_matches('\\').to_string();
    let events = s.events.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flush_now = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let flush_thread = Arc::clone(&flush_now);
    let drive_for_thread = clean_drive.clone();
    let toast_enabled = Arc::new(AtomicBool::new(s.toast_enabled));
    let toast_worker = Arc::clone(&toast_enabled);

    let fs = GitDuckFs::new(client.clone(), login.clone(), flat_mode, events.clone());
    if let Ok(mut st) = fs.store.lock() {
        st.commit_prefix = s.commit_prefix.clone();
    }
    let shared_store = Arc::clone(&fs.store);
    let worker_store = Arc::clone(&fs.store);
    let worker_events = events.clone();

    events.info(format!(
        "Mounting {clean_drive}\\ for @{login} ({})...",
        if flat_mode {
            "flat default-branch"
        } else {
            "multi-branch"
        }
    ));

    let handle = std::thread::spawn(move || {
        preload_winfsp_dll();
        if let Err(e) = winfsp_init() {
            events.error(format!("WinFsp runtime failed to load: {e:?}"));
            return;
        }

        let stop_for_worker = Arc::clone(&stop_thread);
        std::thread::spawn(move || {
            while !stop_for_worker.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(400));
                let force = flush_thread.swap(false, Ordering::Relaxed);
                flush_batches_now(&client, &worker_store, &worker_events, force, &toast_worker);
            }
            flush_batches_now(&client, &worker_store, &worker_events, true, &toast_worker);
        });

        let mut params = VolumeParams::new();
        params.filesystem_name("GITDUCK");
        params.case_sensitive_search(false);
        params.case_preserved_names(true);
        params.unicode_on_disk(true);
        params.persistent_acls(false);
        params.post_cleanup_when_modified_only(true);
        params.flush_and_purge_on_cleanup(true);

        let mut host = match FileSystemHost::new(params, fs) {
            Ok(h) => h,
            Err(e) => {
                events.error(format!("WinFsp host init failed: {e:?}"));
                return;
            }
        };

        if let Err(e) = host.mount(&drive_for_thread) {
            events.error(format!("Failed to mount {drive_for_thread}: {e:?}"));
            return;
        }

        if let Err(e) = host.start() {
            events.error(format!("Failed to start {drive_for_thread}: {e:?}"));
            return;
        }

        events.success(format!(
            "Mounted at {drive_for_thread}\\ — ready in File Explorer"
        ));

        while !stop_thread.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }

        host.stop();
        events.info(format!("Unmounted {drive_for_thread}\\ cleanly"));
    });

    s.mount = Some(MountSession {
        drive: clean_drive,
        flat_mode,
        stop,
        flush_now,
        store: shared_store,
        handle: Some(handle),
    });
    s.snapshot()
}

fn flush_batches_now(
    client: &GitHubClient,
    store: &Arc<Mutex<Store>>,
    events: &EventLog,
    force: bool,
    toast_enabled: &Arc<AtomicBool>,
) {
    let (batches, prefix) = {
        let Ok(mut s) = store.lock() else {
            return;
        };
        let p = s.commit_prefix.clone();
        (s.take_ready_batches(force), p)
    };
    for (key, changes) in batches {
        let count = changes.len();
        let message = build_commit_message(&changes, &prefix);
        events.info(format!(
            "Syncing {count} change(s) to {}/{}@{}...",
            key.owner, key.repo, key.branch
        ));
        match client.commit_batch(&key.owner, &key.repo, &key.branch, &changes, &message) {
            Ok(sha) => {
                let short = if sha.len() >= 7 { &sha[..7] } else { &sha };
                let ok_msg = format!("Committed {short}: {message}");
                events.success(ok_msg.clone());
                if toast_enabled.load(Ordering::Relaxed) {
                    notify_windows("GITDUCK Synced", &format!("{}/{} — {short}", key.owner, key.repo));
                }
            }
            Err(err) if is_conflict_error(&err) => {
                if let Ok(mut s) = store.lock() {
                    s.conflicts.push((key.clone(), err.clone()));
                }
                events.error(format!(
                    "Conflict on {}/{}@{} (remote changed or protected; refresh trees): {err}",
                    key.owner, key.repo, key.branch
                ));
            }
            Err(err) => {
                if let Ok(mut s) = store.lock() {
                    s.requeue_batch(key.clone(), changes);
                }
                events.error(format!(
                    "Sync failed for {}/{}@{} (requeued for retry): {err}",
                    key.owner, key.repo, key.branch
                ));
            }
        }
    }
}

fn notify_windows(title: &str, body: &str) {
    #[cfg(windows)]
    {
        let safe_title = title.replace('\'', " ");
        let safe_body = body.replace('\'', " ");
        let script = format!(
            "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
             $xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
             $t = $xml.GetElementsByTagName('text'); \
             $t.Item(0).AppendChild($xml.CreateTextNode('{safe_title}')) > $null; \
             $t.Item(1).AppendChild($xml.CreateTextNode('{safe_body}')) > $null; \
             $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('GITDUCK').Show($toast);"
        );
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .spawn();
    }
}

#[tauri::command]
fn sync_now(state: State<'_, SharedState>) -> StateSnapshot {
    let s = state.0.lock().unwrap();
    if let Some(m) = &s.mount {
        m.flush_now.store(true, Ordering::Relaxed);
        s.events.info("Manual sync requested...");
    }
    s.snapshot()
}

#[tauri::command]
fn unmount_drive(state: State<'_, SharedState>) -> StateSnapshot {
    let mut s = state.0.lock().unwrap();
    s.stop_mount();
    s.snapshot()
}

#[tauri::command]
fn open_explorer(state: State<'_, SharedState>, owner: Option<String>, sub_path: Option<String>) {
    let s = state.0.lock().unwrap();
    let base = s
        .mount
        .as_ref()
        .map(|m| m.drive.clone())
        .unwrap_or_else(|| "U:".to_string());
    let target_owner = owner.or_else(|| s.account_login.clone());
    let target = match (sub_path, target_owner) {
        (Some(repo), Some(own)) if !repo.is_empty() => format!("{base}\\{own}\\{repo}"),
        _ => format!("{base}\\"),
    };
    let _ = Command::new("explorer").arg(target).spawn();
}

#[tauri::command]
fn open_github_repo(state: State<'_, SharedState>, owner: Option<String>, repo: String) {
    let s = state.0.lock().unwrap();
    if let Some(own) = owner.or_else(|| s.account_login.clone()) {
        let url = format!("https://github.com/{own}/{repo}");
        let _ = Command::new("cmd").args(["/C", "start", "", &url]).spawn();
    }
}

#[tauri::command]
fn create_private_repo(state: State<'_, SharedState>, name: String) -> StateSnapshot {
    let mut s = state.0.lock().unwrap();
    let trimmed = name.trim().to_string();
    if !is_valid_repo_name(&trimmed) {
        s.events
            .warn(format!("Invalid repo name '{trimmed}' (use letters, digits, -, _, .)"));
        return s.snapshot();
    }
    let Some(client) = s.client.clone() else {
        s.events.error("Not signed in to GitHub.");
        return s.snapshot();
    };
    s.events
        .info(format!("Creating private repo '{trimmed}'..."));
    match client.create_private_repo(&trimmed) {
        Ok(repo) => {
            s.events.success(format!(
                "Created private repo {}/{} ({})",
                repo.owner.login, repo.name, repo.default_branch
            ));
            s.repos.insert(
                0,
                RepoSummary {
                    owner: repo.owner.login,
                    name: repo.name,
                    private: repo.private,
                    default_branch: repo.default_branch,
                },
            );
            s.repo_count = Some(s.repos.len());
        }
        Err(e) => s.events.error(e),
    }
    s.snapshot()
}

#[tauri::command]
fn clear_events(state: State<'_, SharedState>) -> StateSnapshot {
    let s = state.0.lock().unwrap();
    s.events.clear();
    s.snapshot()
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Show GITDUCK Manager", true, None::<&str>)?;
    let open = MenuItem::with_id(app, "open_drive", "Open Drive in Explorer", true, None::<&str>)?;
    let sync = MenuItem::with_id(app, "sync", "Sync Now", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Unmount & Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &open, &sync, &quit])?;

    let icon = app.default_window_icon().cloned();
    let mut builder = TrayIconBuilder::new().menu(&menu).tooltip("GITDUCK");
    if let Some(ico) = icon {
        builder = builder.icon(ico);
    }

    builder
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            "open_drive" => {
                let st = app.state::<SharedState>();
                let base = st
                    .0
                    .lock()
                    .unwrap()
                    .mount
                    .as_ref()
                    .map(|m| m.drive.clone())
                    .unwrap_or_else(|| "U:".to_string());
                let _ = Command::new("explorer").arg(format!("{base}\\")).spawn();
            }
            "sync" => {
                let st = app.state::<SharedState>();
                let guard = st.0.lock().unwrap();
                if let Some(m) = &guard.mount {
                    m.flush_now.store(true, Ordering::Relaxed);
                }
            }
            "quit" => {
                let st = app.state::<SharedState>();
                let mut guard = st.0.lock().unwrap();
                guard.quitting = true;
                guard.stop_mount();
                drop(guard);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                if let Some(win) = tray.app_handle().get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        })
        .build(app)?;

    Ok(())
}

fn main() {
    tauri::Builder::default()
        .manage(SharedState(Mutex::new(AppState::new())))
        .setup(|app| {
            setup_tray(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            reconnect_github,
            set_preferences,
            refresh_trees,
            mount_drive,
            unmount_drive,
            sync_now,
            open_explorer,
            open_github_repo,
            create_private_repo,
            clear_events
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<SharedState>();
                let should_hide = {
                    let s = state.0.lock().unwrap();
                    !s.quitting && s.mount.is_some()
                };
                if should_hide {
                    // Minimize to tray instead of unmounting the live drive!
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    state.0.lock().unwrap().stop_mount();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running GITDUCK Manager");
}
