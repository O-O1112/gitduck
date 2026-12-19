mod auth;
mod cache;
mod events;
mod filter;
mod github;
mod vfs;

use auth::resolve_github_token;
use events::EventLog;
use github::GitHubClient;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use vfs::{available_drive_letters, preload_winfsp_dll, GitDuckFs};
use winfsp::host::{FileSystemHost, VolumeParams};
use winfsp::winfsp_init;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        print_help();
        return;
    }

    match args[0].as_str() {
        "-V" | "--version" => println!("GITDUCK {}", env!("CARGO_PKG_VERSION")),
        "status" => cmd_status(),
        "create-repo" => {
            if let Some(name) = args.get(1) {
                cmd_create_repo(name);
            } else {
                eprintln!("Usage: gitduck create-repo <repo-name>");
                std::process::exit(1);
            }
        }
        "mount" => {
            let mut drive: Option<String> = None;
            let mut flat_mode = true;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--drive" => {
                        if let Some(d) = args.get(i + 1) {
                            drive = Some(d.trim_end_matches('\\').to_string());
                            i += 1;
                        }
                    }
                    "--branches" => flat_mode = false,
                    "--flat" => flat_mode = true,
                    _ => {}
                }
                i += 1;
            }
            let target_drive = drive.unwrap_or_else(|| {
                available_drive_letters()
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "U:".to_string())
            });
            cmd_mount(&target_drive, flat_mode);
        }
        other => {
            eprintln!("Unknown command: {other}\n");
            print_help();
            std::process::exit(1);
        }
    }
}

fn connect_client() -> (GitHubClient, String) {
    let token = match resolve_github_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[gitduck] {e}");
            std::process::exit(1);
        }
    };
    let client = match GitHubClient::new(token) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[gitduck] {e}");
            std::process::exit(1);
        }
    };
    let user = match client.current_user() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[gitduck] {e}");
            std::process::exit(1);
        }
    };
    (client, user.login)
}

fn cmd_status() {
    let (client, login) = connect_client();
    match client.list_repos() {
        Ok(repos) => {
            println!("Signed in as: {login}");
            println!("Accessible owner repositories: {}", repos.len());
            for repo in repos.iter().take(10) {
                let vis = if repo.private { "private" } else { "public" };
                println!(
                    "  - {}/{} ({vis}, default: {})",
                    repo.owner.login, repo.name, repo.default_branch
                );
            }
        }
        Err(e) => {
            eprintln!("[gitduck] {e}");
            std::process::exit(1);
        }
    }
}

fn cmd_create_repo(name: &str) {
    if !filter::is_valid_repo_name(name) {
        eprintln!("[gitduck] Invalid repository name: '{name}'");
        std::process::exit(1);
    }
    let (client, _login) = connect_client();
    match client.create_private_repo(name) {
        Ok(repo) => {
            println!(
                "Created private repository: {}/{} (default branch: {})",
                repo.owner.login, repo.name, repo.default_branch
            );
        }
        Err(e) => {
            eprintln!("[gitduck] {e}");
            std::process::exit(1);
        }
    }
}

fn cmd_mount(drive: &str, flat_mode: bool) {
    let (client, login) = connect_client();
    let mode_label = if flat_mode {
        "flat default-branch mode"
    } else {
        "multi-branch mode"
    };
    println!("GITDUCK starting for '{login}' on {drive}\\ ({mode_label})...");
    println!(
        "Tip: Right-click -> New Folder inside {drive}\\{login}\\ and rename it to create a Private Repo."
    );
    println!("Tip: Run `gitduck-manager` for the zero-console Soft-Geo desktop manager.");

    preload_winfsp_dll();
    if let Err(e) = winfsp_init() {
        eprintln!(
            "[gitduck] Failed to load WinFsp runtime ({e:?}). Ensure WinFsp is installed (`winget install WinFsp.WinFsp`)."
        );
        std::process::exit(1);
    }

    let events = EventLog::new();
    let fs = GitDuckFs::new(client, login, flat_mode, events.clone());
    let stop_flag = Arc::new(AtomicBool::new(false));
    fs.spawn_sync_worker(Arc::clone(&stop_flag));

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
            eprintln!("[gitduck] failed to initialize WinFsp host: {e:?}");
            std::process::exit(1);
        }
    };

    if let Err(e) = host.mount(drive) {
        eprintln!("[gitduck] failed to mount {drive}: {e:?}");
        std::process::exit(1);
    }

    if let Err(e) = host.start() {
        eprintln!("[gitduck] failed to start WinFsp host: {e:?}");
        std::process::exit(1);
    }

    println!("Mounted! Open Windows File Explorer at {drive}\\");
    println!("Press Ctrl+C to flush pending commits and unmount cleanly.");

    let ctrl_stop = Arc::clone(&stop_flag);
    let _ = ctrlc::set_handler(move || {
        ctrl_stop.store(true, Ordering::Relaxed);
    });

    let mut printed = 0usize;
    while !stop_flag.load(Ordering::Relaxed) {
        let snap = events.snapshot();
        if snap.len() > printed {
            for ev in &snap[printed..] {
                println!("[{}] {}", ev.timestamp, ev.message);
            }
            printed = snap.len();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    println!("Flushing pending commits and unmounting {drive}\\...");
    host.stop();
    std::thread::sleep(std::time::Duration::from_millis(400));
    let snap = events.snapshot();
    for ev in &snap[printed..] {
        println!("[{}] {}", ev.timestamp, ev.message);
    }
    println!("Unmounted cleanly. Bye!");
}

fn print_help() {
    println!(
        "GITDUCK v{}\n\
Mount your GitHub account, repositories, and branches as a Windows virtual drive via WinFsp.\n\n\
Usage:\n\
  gitduck mount [--drive U:] [--branches]   Mount GitHub (default U:, flat mode)\n\
  gitduck status                            Verify GitHub login and list repositories\n\
  gitduck create-repo <name>                Create a new private repository\n\
  gitduck --version                         Show version\n\
  gitduck --help                            Show this help\n\n\
GUI:\n\
  gitduck-manager                           Launch the Soft-Geo desktop manager (no console window)",
        env!("CARGO_PKG_VERSION")
    );
}
