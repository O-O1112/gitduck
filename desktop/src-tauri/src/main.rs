#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gitduck::auth::resolve_github_token;
use gitduck::cache::Store;
use gitduck::events::{EventKind, EventLog};
use gitduck::filter::is_valid_repo_name;
use gitduck::github::GitHubClient;
use gitduck::vfs::{available_drive_letters, is_winfsp_installed, preload_winfsp_dll, GitDuckFs};
use serde::Serialize;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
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
    mount: Option<MountSession>,
    events: EventLog,
    winfsp_installed: bool,
    available_drives: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct RepoSummary {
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
    mounted: bool,
    drive: String,
    flat_mode: bool,
    pending_count: usize,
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
            mount: None,
            events,
            winfsp_installed,
            available_drives,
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
                if let Ok(list) = client.list_repos() {
                    repos = list
                        .into_iter()
                        .map(|r| RepoSummary {
                            name: r.name,
                            private: r.private,
                            default_branch: r.default_branch,
                        })
                        .collect();
                }
                let count = repos.len();
                self.events
                    .success(format!("Connected to GitHub as @{} ({count} repos)", user.login));
                self.account_login = Some(user.login);
                self.repo_count = Some(count);
                self.repos = repos;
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

        let pending_count = self
            .mount
            .as_ref()
            .and_then(|m| m.store.lock().ok().map(|s| s.pending_change_count()))
            .unwrap_or(0);

        let default_drive = self
            .available_drives
            .first()
            .cloned()
            .unwrap_or_else(|| "U:".to_string());

        StateSnapshot {
            account_login: self.account_login.clone(),
            repo_count: self.repo_count.unwrap_or(0),
            repos: self.repos.clone(),
            mounted: self.mount.is_some(),
            drive: self
                .mount
                .as_ref()
                .map(|m| m.drive.clone())
                .unwrap_or(default_drive),
            flat_mode: self.mount.as_ref().map(|m| m.flat_mode).unwrap_or(true),
            pending_count,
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
fn mount_drive(state: State<'_, SharedState>, drive: String, flat_mode: bool) -> StateSnapshot {
    let mut s = state.0.lock().unwrap();
    if s.mount.is_some() {
        return s.snapshot();
    }
    if !is_winfsp_installed() {
        s.winfsp_installed = false;
        s.events.error(
            "WinFsp is not installed. Run `winget install WinFsp.WinFsp` first.",
        );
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

    let fs = GitDuckFs::new(client.clone(), login.clone(), flat_mode, events.clone());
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

        // Start sync worker controlled by both stop and manual flush flags.
        let stop_for_worker = Arc::clone(&stop_thread);
        std::thread::spawn(move || {
            while !stop_for_worker.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(400));
                let force = flush_thread.swap(false, Ordering::Relaxed);
                if force {
                    flush_batches_now(&client, &worker_store, &worker_events, true);
                } else {
                    flush_batches_now(&client, &worker_store, &worker_events, false);
                }
            }
            flush_batches_now(&client, &worker_store, &worker_events, true);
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
) {
    let batches = {
        let Ok(mut s) = store.lock() else {
            return;
        };
        s.take_ready_batches(force)
    };
    for (key, changes) in batches {
        let count = changes.len();
        let message = if count == 1 {
            match &changes[0] {
                gitduck::github::StagedChange::PutFile { rel_path, .. } => {
                    format!("Update {rel_path} via GITDUCK")
                }
                gitduck::github::StagedChange::DeletePath { rel_path } => {
                    format!("Delete {rel_path} via GITDUCK")
                }
            }
        } else {
            format!("Sync {count} file changes via GITDUCK")
        };
        events.info(format!(
            "Syncing {count} change(s) to {}/{}@{}...",
            key.owner, key.repo, key.branch
        ));
        match client.commit_batch(&key.owner, &key.repo, &key.branch, &changes, &message) {
            Ok(sha) => {
                let short = if sha.len() >= 7 { &sha[..7] } else { &sha };
                events.success(format!("Committed {short}: {message}"));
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
fn open_explorer(state: State<'_, SharedState>, sub_path: Option<String>) {
    let s = state.0.lock().unwrap();
    let base = s
        .mount
        .as_ref()
        .map(|m| m.drive.clone())
        .unwrap_or_else(|| "U:".to_string());
    let target = match (sub_path, s.account_login.as_deref()) {
        (Some(repo), Some(login)) if !repo.is_empty() => format!("{base}\\{login}\\{repo}"),
        _ => format!("{base}\\"),
    };
    let _ = Command::new("explorer").arg(target).spawn();
}

#[tauri::command]
fn open_github_repo(state: State<'_, SharedState>, repo: String) {
    let s = state.0.lock().unwrap();
    if let Some(login) = s.account_login.as_deref() {
        let url = format!("https://github.com/{login}/{repo}");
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

fn main() {
    tauri::Builder::default()
        .manage(SharedState(Mutex::new(AppState::new())))
        .invoke_handler(tauri::generate_handler![
            get_state,
            reconnect_github,
            mount_drive,
            unmount_drive,
            sync_now,
            open_explorer,
            open_github_repo,
            create_private_repo,
            clear_events
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                let state = window.state::<SharedState>();
                state.0.lock().unwrap().stop_mount();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running GITDUCK Manager");
}
