use crate::cache::{BranchCache, BranchKey, DirItem, Store, VirtualPath};
use crate::events::EventLog;
use crate::filter::{is_ignored_path, is_placeholder_folder_name, is_valid_repo_name};
use crate::github::{is_conflict_error, GitHubClient, StagedChange};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    STATUS_ACCESS_DENIED, STATUS_CANNOT_DELETE, STATUS_DIRECTORY_NOT_EMPTY,
    STATUS_INVALID_PARAMETER, STATUS_NO_SUCH_FILE, STATUS_OBJECT_NAME_COLLISION,
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
};
use winfsp::filesystem::{
    DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo, VolumeInfo,
    WideNameInfo,
};
use winfsp::{FspError, Result, U16CStr};

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
const TREE_TTL: Duration = Duration::from_secs(60);

pub struct GitDuckHandle {
    pub path: String,
    pub is_dir: bool,
    pub write_buf: Mutex<Option<Vec<u8>>>,
}

pub struct GitDuckFs {
    pub client: GitHubClient,
    pub store: Arc<Mutex<Store>>,
    pub flat_mode: bool,
    pub events: EventLog,
}

impl GitDuckFs {
    pub fn new(client: GitHubClient, account_login: String, flat_mode: bool, events: EventLog) -> Self {
        Self {
            client,
            store: Arc::new(Mutex::new(Store::new(account_login))),
            flat_mode,
            events,
        }
    }

    pub fn spawn_sync_worker(&self, stop_flag: Arc<std::sync::atomic::AtomicBool>) {
        let client = self.client.clone();
        let store = Arc::clone(&self.store);
        let events = self.events.clone();
        std::thread::spawn(move || {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(750));
                flush_ready_batches(&client, &store, &events, false);
            }
            flush_ready_batches(&client, &store, &events, true);
        });
    }

    #[allow(dead_code)]
    pub fn flush_all(&self) {
        flush_ready_batches(&self.client, &self.store, &self.events, true);
    }

    fn default_branch_for(&self, owner: &str, repo: &str) -> String {
        let _ = self.ensure_repos_loaded();
        let store = self.store.lock().unwrap();
        store
            .repos
            .iter()
            .find(|r| {
                r.owner.login.eq_ignore_ascii_case(owner) && r.name.eq_ignore_ascii_case(repo)
            })
            .map(|r| r.default_branch.clone())
            .unwrap_or_else(|| "main".to_string())
    }

    fn parse_path(&self, raw: &str) -> VirtualPath {
        if !self.flat_mode {
            return VirtualPath::parse(raw);
        }
        let parts: Vec<&str> = raw
            .trim_matches(['\\', '/'])
            .split(['\\', '/'])
            .filter(|s| !s.is_empty())
            .collect();
        match parts.as_slice() {
            [] => VirtualPath::Root,
            [owner] => VirtualPath::Account {
                owner: (*owner).to_string(),
            },
            [owner, repo] => {
                let branch = self.default_branch_for(owner, repo);
                VirtualPath::BranchRoot {
                    owner: (*owner).to_string(),
                    repo: (*repo).to_string(),
                    branch,
                }
            }
            [owner, repo, rest @ ..] => {
                let branch = self.default_branch_for(owner, repo);
                VirtualPath::Entry {
                    owner: (*owner).to_string(),
                    repo: (*repo).to_string(),
                    branch,
                    rel_path: rest.join("/"),
                }
            }
        }
    }

    fn ensure_repos_loaded(&self) -> Result<()> {
        let already = self
            .store
            .lock()
            .map(|s| s.repos_loaded)
            .unwrap_or(false);
        if already {
            return Ok(());
        }
        let repos = self.client.list_repos().map_err(|e| {
            eprintln!("[gitduck] failed to list repos: {e}");
            FspError::NTSTATUS(STATUS_ACCESS_DENIED)
        })?;
        let mut store = self.store.lock().unwrap();
        store.repos = repos;
        store.repos_loaded = true;
        Ok(())
    }

    fn ensure_branches_loaded(&self, owner: &str, repo: &str) -> Result<Vec<String>> {
        let key = (owner.to_lowercase(), repo.to_lowercase());
        if let Some(cached) = self.store.lock().unwrap().branches.get(&key) {
            return Ok(cached.iter().map(|b| b.name.clone()).collect());
        }
        let branches = self.client.list_branches(owner, repo).map_err(|e| {
            eprintln!("[gitduck] failed to list branches for {owner}/{repo}: {e}");
            FspError::NTSTATUS(STATUS_OBJECT_PATH_NOT_FOUND)
        })?;
        let names = branches.iter().map(|b| b.name.clone()).collect();
        self.store.lock().unwrap().branches.insert(key, branches);
        Ok(names)
    }

    fn ensure_tree_loaded(&self, owner: &str, repo: &str, branch: &str) -> Result<()> {
        let key = BranchKey {
            owner: owner.to_string(),
            repo: repo.to_string(),
            branch: branch.to_string(),
        };
        {
            let store = self.store.lock().unwrap();
            if let Some(cache) = store.trees.get(&key) {
                if cache.fetched_at.elapsed() < TREE_TTL
                    || store.pending_batches.contains_key(&key)
                {
                    return Ok(());
                }
            }
        }
        let items = self.client.fetch_tree(owner, repo, branch).map_err(|e| {
            eprintln!("[gitduck] failed to fetch tree for {owner}/{repo}@{branch}: {e}");
            FspError::NTSTATUS(STATUS_OBJECT_PATH_NOT_FOUND)
        })?;
        let mut store = self.store.lock().unwrap();
        store.trees.insert(key, BranchCache::from_tree(items));
        Ok(())
    }

    fn resolve_entry(&self, raw_path: &str) -> Option<(bool, u64)> {
        if is_ignored_path(raw_path) {
            let store = self.store.lock().unwrap();
            return store
                .noise_files
                .get(&norm_noise_key(raw_path))
                .map(|b| (false, b.len() as u64));
        }

        match self.parse_path(raw_path) {
            VirtualPath::Root => Some((true, 0)),
            VirtualPath::Account { owner } => {
                let _ = self.ensure_repos_loaded();
                let owners = self.store.lock().unwrap().owners();
                if owners.iter().any(|o| o.eq_ignore_ascii_case(&owner)) {
                    Some((true, 0))
                } else {
                    None
                }
            }
            VirtualPath::Repo { owner, repo } => {
                if self.ensure_repos_loaded().is_err() {
                    return None;
                }
                let store = self.store.lock().unwrap();
                if store.pending_new_repos.contains(&repo)
                    && owner.eq_ignore_ascii_case(&store.account_login)
                {
                    return Some((true, 0));
                }
                store
                    .repos
                    .iter()
                    .find(|r| {
                        r.owner.login.eq_ignore_ascii_case(&owner)
                            && r.name.eq_ignore_ascii_case(&repo)
                    })
                    .map(|_| (true, 0))
            }
            VirtualPath::BranchRoot {
                owner,
                repo,
                branch,
            } => {
                let branches = self.ensure_branches_loaded(&owner, &repo).ok()?;
                branches.iter().any(|b| b == &branch).then_some((true, 0))
            }
            VirtualPath::Entry {
                owner,
                repo,
                branch,
                rel_path,
            } => {
                self.ensure_tree_loaded(&owner, &repo, &branch).ok()?;
                let key = BranchKey {
                    owner,
                    repo,
                    branch,
                };
                let store = self.store.lock().unwrap();
                let tree = store.trees.get(&key)?;
                if tree.dirs.contains(&rel_path) {
                    return Some((true, 0));
                }
                if let Some(size) = tree.files.get(&rel_path) {
                    return Some((false, *size));
                }
                None
            }
        }
    }

    fn list_children(&self, raw_path: &str) -> Result<Vec<DirItem>> {
        match self.parse_path(raw_path) {
            VirtualPath::Root => {
                let _ = self.ensure_repos_loaded();
                let owners = self.store.lock().unwrap().owners();
                Ok(owners
                    .into_iter()
                    .map(|name| DirItem {
                        name,
                        is_dir: true,
                        size: 0,
                    })
                    .collect())
            }
            VirtualPath::Account { owner } => {
                self.ensure_repos_loaded()?;
                let store = self.store.lock().unwrap();
                let mut items: Vec<DirItem> = store
                    .repos
                    .iter()
                    .filter(|r| r.owner.login.eq_ignore_ascii_case(&owner))
                    .map(|r| DirItem {
                        name: r.name.clone(),
                        is_dir: true,
                        size: 0,
                    })
                    .collect();
                if owner.eq_ignore_ascii_case(&store.account_login) {
                    for pending in &store.pending_new_repos {
                        items.push(DirItem {
                            name: pending.clone(),
                            is_dir: true,
                            size: 0,
                        });
                    }
                }
                items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                Ok(items)
            }
            VirtualPath::Repo { owner, repo } => {
                let is_pending = self.store.lock().unwrap().pending_new_repos.contains(&repo);
                if is_pending {
                    return Ok(Vec::new());
                }
                let branches = self.ensure_branches_loaded(&owner, &repo)?;
                Ok(branches
                    .into_iter()
                    .map(|name| DirItem {
                        name,
                        is_dir: true,
                        size: 0,
                    })
                    .collect())
            }
            VirtualPath::BranchRoot {
                owner,
                repo,
                branch,
            } => {
                self.ensure_tree_loaded(&owner, &repo, &branch)?;
                let key = BranchKey {
                    owner,
                    repo,
                    branch,
                };
                let store = self.store.lock().unwrap();
                Ok(store
                    .trees
                    .get(&key)
                    .map(|t| t.list_direct_children(""))
                    .unwrap_or_default())
            }
            VirtualPath::Entry {
                owner,
                repo,
                branch,
                rel_path,
            } => {
                self.ensure_tree_loaded(&owner, &repo, &branch)?;
                let key = BranchKey {
                    owner,
                    repo,
                    branch,
                };
                let store = self.store.lock().unwrap();
                Ok(store
                    .trees
                    .get(&key)
                    .map(|t| t.list_direct_children(&rel_path))
                    .unwrap_or_default())
            }
        }
    }

    fn read_file_bytes(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        rel_path: &str,
    ) -> Result<Vec<u8>> {
        let key = BranchKey {
            owner: owner.to_string(),
            repo: repo.to_string(),
            branch: branch.to_string(),
        };
        if let Some(bytes) = self
            .store
            .lock()
            .unwrap()
            .trees
            .get(&key)
            .and_then(|t| t.content.get(rel_path))
            .cloned()
        {
            return Ok(bytes);
        }
        let bytes = self
            .client
            .fetch_file_bytes(owner, repo, branch, rel_path)
            .map_err(|e| {
                eprintln!("[gitduck] read failed {owner}/{repo}@{branch}/{rel_path}: {e}");
                FspError::NTSTATUS(STATUS_NO_SUCH_FILE)
            })?;
        if let Some(tree) = self.store.lock().unwrap().trees.get_mut(&key) {
            tree.content.insert(rel_path.to_string(), bytes.clone());
            tree.files.insert(rel_path.to_string(), bytes.len() as u64);
        }
        Ok(bytes)
    }

    fn promote_new_repo(&self, repo_name: &str) -> Result<()> {
        if !is_valid_repo_name(repo_name) {
            eprintln!("[gitduck] invalid repo name: {repo_name}");
            return Err(FspError::NTSTATUS(STATUS_INVALID_PARAMETER));
        }
        self.events
            .info(format!("Creating private repo '{repo_name}'..."));
        let created = self.client.create_private_repo(repo_name).map_err(|e| {
            self.events.error(e.clone());
            eprintln!("[gitduck] {e}");
            FspError::NTSTATUS(STATUS_ACCESS_DENIED)
        })?;
        self.events.success(format!(
            "Created private repo {}/{} ({})",
            created.owner.login, created.name, created.default_branch
        ));
        let mut store = self.store.lock().unwrap();
        store.repos.insert(0, created);
        Ok(())
    }
}

fn fill_file_info(info: &mut FileInfo, is_dir: bool, size: u64) {
    info.file_attributes = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_NORMAL
    };
    info.reparse_tag = 0;
    info.allocation_size = (size + 4095) & !4095;
    info.file_size = size;
    info.creation_time = 0;
    info.last_access_time = 0;
    info.last_write_time = 0;
    info.change_time = 0;
    info.index_number = 0;
    info.hard_links = 0;
    info.ea_size = 0;
}

fn norm_noise_key(path: &str) -> String {
    path.to_lowercase().replace('/', "\\")
}

fn flush_ready_batches(
    client: &GitHubClient,
    store: &Arc<Mutex<Store>>,
    events: &EventLog,
    force: bool,
) {
    let (batches, prefix) = {
        let Ok(mut s) = store.lock() else {
            return;
        };
        let p = s.commit_prefix.clone();
        (s.take_ready_batches(force), p)
    };

    for (key, changes) in batches {
        let summary = build_commit_message(&changes, &prefix);
        events.info(format!(
            "Syncing {} change(s) to {}/{}@{}...",
            changes.len(),
            key.owner,
            key.repo,
            key.branch
        ));
        match client.commit_batch(&key.owner, &key.repo, &key.branch, &changes, &summary) {
            Ok(sha) => {
                let short = if sha.len() >= 7 { &sha[..7] } else { &sha };
                events.success(format!("Committed {short}: {summary}"));
            }
            Err(err) if is_conflict_error(&err) => {
                if let Ok(mut s) = store.lock() {
                    s.conflicts.push((key.clone(), err.clone()));
                }
                events.error(format!(
                    "Conflict on {}/{}@{} (remote changed or protected; refresh trees before retrying): {err}",
                    key.owner, key.repo, key.branch
                ));
            }
            Err(err) => {
                // Requeue failed batch so transient network errors never silently lose user edits.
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

pub fn is_winfsp_installed() -> bool {
    find_winfsp_dll_path().is_some()
}

pub fn available_drive_letters() -> Vec<String> {
    let candidates = ["U:", "V:", "W:", "X:", "Y:", "Z:", "T:", "S:", "R:"];
    let mut free = Vec::new();
    for d in candidates {
        let probe = format!("{d}\\");
        if !std::path::Path::new(&probe).exists() {
            free.push(d.to_string());
        }
    }
    if free.is_empty() {
        free.push("U:".to_string());
    }
    free
}

fn find_winfsp_dll_path() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    let dll_name = if cfg!(target_arch = "x86_64") {
        "winfsp-x64.dll"
    } else if cfg!(target_arch = "aarch64") {
        "winfsp-a64.dll"
    } else {
        "winfsp-x86.dll"
    };

    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files (x86)\WinFsp\bin").join(dll_name),
        PathBuf::from(r"C:\Program Files\WinFsp\bin").join(dll_name),
    ];

    let sxs_root = PathBuf::from(r"C:\Program Files (x86)\WinFsp\SxS");
    if let Ok(entries) = std::fs::read_dir(&sxs_root) {
        let mut sxs_dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        sxs_dirs.sort();
        sxs_dirs.reverse();
        for dir in sxs_dirs {
            candidates.push(dir.join("bin").join(dll_name));
        }
    }

    candidates.into_iter().find(|p| p.exists())
}

pub fn preload_winfsp_dll() {
    let Some(candidate) = find_winfsp_dll_path() else {
        return;
    };
    let wide: Vec<u16> = candidate
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let _ = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
}

pub fn build_commit_message(changes: &[StagedChange], prefix: &str) -> String {
    let tag = if prefix.trim().is_empty() {
        "GITDUCK"
    } else {
        prefix.trim()
    };
    let mut puts = 0usize;
    let mut dels = 0usize;
    let mut single_name: Option<&str> = None;

    for ch in changes {
        match ch {
            StagedChange::PutFile { rel_path, .. } => {
                puts += 1;
                if changes.len() == 1 {
                    single_name = Some(rel_path.as_str());
                }
            }
            StagedChange::DeletePath { rel_path } => {
                dels += 1;
                if changes.len() == 1 {
                    single_name = Some(rel_path.as_str());
                }
            }
        }
    }

    if let Some(name) = single_name {
        if dels == 1 {
            return format!("Delete {name} via {tag}");
        }
        return format!("Update {name} via {tag}");
    }

    match (puts, dels) {
        (p, 0) => format!("Upload/update {p} files via {tag}"),
        (0, d) => format!("Delete {d} files via {tag}"),
        (p, d) => format!("Sync {p} updated, {d} deleted via {tag}"),
    }
}

impl FileSystemContext for GitDuckFs {
    type FileContext = GitDuckHandle;

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> Result<()> {
        out_volume_info.total_size = 100 * 1024 * 1024 * 1024; // Virtual 100 GB display
        out_volume_info.free_size = 50 * 1024 * 1024 * 1024;
        out_volume_info.set_volume_label("GITDUCK");
        Ok(())
    }

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> Result<FileSecurity> {
        let raw = file_name.to_string_lossy();
        let (is_dir, _size) = self
            .resolve_entry(&raw)
            .ok_or_else(|| FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: 0,
            attributes: if is_dir {
                FILE_ATTRIBUTE_DIRECTORY
            } else {
                FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_NORMAL
            },
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> Result<Self::FileContext> {
        let raw = file_name.to_string_lossy();
        let (is_dir, size) = self
            .resolve_entry(&raw)
            .ok_or_else(|| FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
        fill_file_info(file_info.as_mut(), is_dir, size);
        Ok(GitDuckHandle {
            path: raw,
            is_dir,
            write_buf: Mutex::new(None),
        })
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> Result<Self::FileContext> {
        let raw = file_name.to_string_lossy();
        let is_dir = (create_options & 0x0000_0001) != 0; // FILE_DIRECTORY_FILE

        // Trap Windows Explorer junk files locally so they never touch GitHub.
        if is_ignored_path(&raw) {
            if !is_dir {
                self.store
                    .lock()
                    .unwrap()
                    .noise_files
                    .insert(norm_noise_key(&raw), Vec::new());
            }
            fill_file_info(file_info.as_mut(), is_dir, 0);
            return Ok(GitDuckHandle {
                path: raw,
                is_dir,
                write_buf: Mutex::new(Some(Vec::new())),
            });
        }

        match self.parse_path(&raw) {
            VirtualPath::Repo { owner, repo } if is_dir => {
                let login = self.store.lock().unwrap().account_login.clone();
                if !owner.eq_ignore_ascii_case(&login) {
                    return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
                }
                if is_placeholder_folder_name(&repo) {
                    // Hold locally until Windows Explorer finishes renaming the new folder.
                    self.store.lock().unwrap().pending_new_repos.insert(repo);
                } else {
                    if self
                        .store
                        .lock()
                        .unwrap()
                        .repos
                        .iter()
                        .any(|r| r.name.eq_ignore_ascii_case(&repo))
                    {
                        return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_COLLISION));
                    }
                    self.promote_new_repo(&repo)?;
                }
                fill_file_info(file_info.as_mut(), true, 0);
                Ok(GitDuckHandle {
                    path: raw,
                    is_dir: true,
                    write_buf: Mutex::new(None),
                })
            }
            VirtualPath::Entry {
                owner,
                repo,
                branch,
                rel_path,
            } => {
                self.ensure_tree_loaded(&owner, &repo, &branch)?;
                let key = BranchKey {
                    owner,
                    repo,
                    branch,
                };
                if is_dir {
                    if let Some(tree) = self.store.lock().unwrap().trees.get_mut(&key) {
                        tree.dirs.insert(rel_path);
                    }
                    fill_file_info(file_info.as_mut(), true, 0);
                    Ok(GitDuckHandle {
                        path: raw,
                        is_dir: true,
                        write_buf: Mutex::new(None),
                    })
                } else {
                    self.store
                        .lock()
                        .unwrap()
                        .stage_put(key, rel_path, Vec::new());
                    fill_file_info(file_info.as_mut(), false, 0);
                    Ok(GitDuckHandle {
                        path: raw,
                        is_dir: false,
                        write_buf: Mutex::new(Some(Vec::new())),
                    })
                }
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    fn close(&self, _context: Self::FileContext) {}

    fn get_file_info(&self, context: &Self::FileContext, file_info: &mut FileInfo) -> Result<()> {
        let (is_dir, size) = self
            .resolve_entry(&context.path)
            .unwrap_or((context.is_dir, 0));
        fill_file_info(file_info, is_dir, size);
        Ok(())
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker<'_>,
        buffer: &mut [u8],
    ) -> Result<u32> {
        let mut cursor = 0u32;
        let items = self.list_children(&context.path)?;

        let mut all_entries = Vec::with_capacity(items.len() + 2);
        if context.path != "\\" && !context.path.is_empty() {
            all_entries.push(DirItem {
                name: ".".to_string(),
                is_dir: true,
                size: 0,
            });
            all_entries.push(DirItem {
                name: "..".to_string(),
                is_dir: true,
                size: 0,
            });
        }
        all_entries.extend(items);

        let marker_str = marker.inner_as_cstr().map(|s| s.to_string_lossy());
        let mut past_marker = marker_str.is_none();

        for item in all_entries {
            if !past_marker {
                if marker_str.as_deref() == Some(item.name.as_str()) {
                    past_marker = true;
                }
                continue;
            }
            let mut dir_info: DirInfo<255> = DirInfo::new();
            fill_file_info(dir_info.file_info_mut(), item.is_dir, item.size);
            if dir_info.set_name(&item.name).is_ok()
                && !dir_info.append_to_buffer(buffer, &mut cursor)
            {
                return Ok(cursor);
            }
        }
        DirInfo::<0>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    fn read(&self, context: &Self::FileContext, buffer: &mut [u8], offset: u64) -> Result<u32> {
        if context.is_dir {
            return Err(FspError::NTSTATUS(STATUS_INVALID_PARAMETER));
        }
        if is_ignored_path(&context.path) {
            let store = self.store.lock().unwrap();
            let Some(data) = store.noise_files.get(&norm_noise_key(&context.path)) else {
                return Ok(0);
            };
            let start = offset as usize;
            if start >= data.len() {
                return Ok(0);
            }
            let len = (data.len() - start).min(buffer.len());
            buffer[..len].copy_from_slice(&data[start..start + len]);
            return Ok(len as u32);
        }
        match self.parse_path(&context.path) {
            VirtualPath::Entry {
                owner,
                repo,
                branch,
                rel_path,
            } => {
                let data = self.read_file_bytes(&owner, &repo, &branch, &rel_path)?;
                let start = offset as usize;
                if start >= data.len() {
                    return Ok(0);
                }
                let len = (data.len() - start).min(buffer.len());
                buffer[..len].copy_from_slice(&data[start..start + len]);
                Ok(len as u32)
            }
            _ => Err(FspError::NTSTATUS(STATUS_NO_SUCH_FILE)),
        }
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        _write_to_end_of_file: bool,
        constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> Result<u32> {
        if context.is_dir {
            return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
        }

        if is_ignored_path(&context.path) {
            let mut store = self.store.lock().unwrap();
            let entry = store
                .noise_files
                .entry(norm_noise_key(&context.path))
                .or_default();
            let start = offset as usize;
            if !constrained_io && start + buffer.len() > entry.len() {
                entry.resize(start + buffer.len(), 0);
            }
            let copy_len = buffer.len().min(entry.len().saturating_sub(start));
            entry[start..start + copy_len].copy_from_slice(&buffer[..copy_len]);
            fill_file_info(file_info, false, entry.len() as u64);
            return Ok(copy_len as u32);
        }

        match self.parse_path(&context.path) {
            VirtualPath::Entry {
                owner,
                repo,
                branch,
                rel_path,
            } => {
                let mut current = self
                    .read_file_bytes(&owner, &repo, &branch, &rel_path)
                    .unwrap_or_default();
                let start = offset as usize;
                if !constrained_io && start + buffer.len() > current.len() {
                    current.resize(start + buffer.len(), 0);
                }
                let copy_len = buffer.len().min(current.len().saturating_sub(start));
                current[start..start + copy_len].copy_from_slice(&buffer[..copy_len]);
                let new_size = current.len() as u64;

                let key = BranchKey {
                    owner,
                    repo,
                    branch,
                };
                self.store.lock().unwrap().stage_put(key, rel_path, current);
                if let Ok(mut guard) = context.write_buf.lock() {
                    *guard = None;
                }
                fill_file_info(file_info, false, new_size);
                Ok(copy_len as u32)
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        if set_allocation_size {
            fill_file_info(file_info, context.is_dir, new_size);
            return Ok(());
        }
        if is_ignored_path(&context.path) {
            let mut store = self.store.lock().unwrap();
            let entry = store
                .noise_files
                .entry(norm_noise_key(&context.path))
                .or_default();
            entry.resize(new_size as usize, 0);
            fill_file_info(file_info, false, entry.len() as u64);
            return Ok(());
        }
        if let VirtualPath::Entry {
            owner,
            repo,
            branch,
            rel_path,
        } = self.parse_path(&context.path)
        {
            let mut current = self
                .read_file_bytes(&owner, &repo, &branch, &rel_path)
                .unwrap_or_default();
            current.resize(new_size as usize, 0);
            let key = BranchKey {
                owner,
                repo,
                branch,
            };
            self.store.lock().unwrap().stage_put(key, rel_path, current);
            fill_file_info(file_info, false, new_size);
        }
        Ok(())
    }

    fn flush(&self, _context: Option<&Self::FileContext>, _file_info: &mut FileInfo) -> Result<()> {
        Ok(())
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        delete_file: bool,
    ) -> Result<()> {
        if !delete_file {
            return Ok(());
        }
        let raw = file_name.to_string_lossy();
        if is_ignored_path(&raw) {
            return Ok(());
        }
        match self.parse_path(&raw) {
            VirtualPath::Repo { repo, .. } => {
                if self.store.lock().unwrap().pending_new_repos.contains(&repo) {
                    return Ok(());
                }
                // Protect real GitHub repos from accidental Explorer Delete.
                Err(FspError::NTSTATUS(STATUS_CANNOT_DELETE))
            }
            VirtualPath::Entry { .. } => {
                if context.is_dir {
                    let children = self.list_children(&raw)?;
                    if !children.is_empty() {
                        return Err(FspError::NTSTATUS(STATUS_DIRECTORY_NOT_EMPTY));
                    }
                }
                Ok(())
            }
            _ => Err(FspError::NTSTATUS(STATUS_CANNOT_DELETE)),
        }
    }

    fn cleanup(&self, context: &Self::FileContext, file_name: Option<&U16CStr>, flags: u32) {
        const FSP_CLEANUP_DELETE: u32 = 0x01;
        if (flags & FSP_CLEANUP_DELETE) == 0 {
            return;
        }
        let raw = file_name
            .map(|n| n.to_string_lossy())
            .unwrap_or_else(|| context.path.clone());

        if is_ignored_path(&raw) {
            self.store
                .lock()
                .unwrap()
                .noise_files
                .remove(&norm_noise_key(&raw));
            return;
        }

        match self.parse_path(&raw) {
            VirtualPath::Repo { repo, .. } => {
                self.store.lock().unwrap().pending_new_repos.remove(&repo);
            }
            VirtualPath::Entry {
                owner,
                repo,
                branch,
                rel_path,
            } => {
                let key = BranchKey {
                    owner,
                    repo,
                    branch,
                };
                self.store.lock().unwrap().stage_delete(key, rel_path);
            }
            _ => {}
        }
    }

    fn rename(
        &self,
        _context: &Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        _replace_if_exists: bool,
    ) -> Result<()> {
        let old_raw = file_name.to_string_lossy();
        let new_raw = new_file_name.to_string_lossy();

        // Special UX: renaming a placeholder "New Folder" / "新增資料夾" under U:\<account>\
        // promotes it into a real PRIVATE GitHub repository!
        if let (
            VirtualPath::Repo {
                owner: old_owner,
                repo: old_repo,
            },
            VirtualPath::Repo {
                owner: new_owner,
                repo: new_repo,
            },
        ) = (self.parse_path(&old_raw), self.parse_path(&new_raw))
        {
            if !old_owner.eq_ignore_ascii_case(&new_owner) {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
            }
            let was_pending = self
                .store
                .lock()
                .unwrap()
                .pending_new_repos
                .remove(&old_repo);
            if was_pending {
                if is_placeholder_folder_name(&new_repo) {
                    self.store.lock().unwrap().pending_new_repos.insert(new_repo);
                    return Ok(());
                }
                return self.promote_new_repo(&new_repo);
            }
            return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
        }

        if let (
            VirtualPath::Entry {
                owner: o1,
                repo: r1,
                branch: b1,
                rel_path: p1,
            },
            VirtualPath::Entry {
                owner: o2,
                repo: r2,
                branch: b2,
                rel_path: p2,
            },
        ) = (self.parse_path(&old_raw), self.parse_path(&new_raw))
        {
            if o1 != o2 || r1 != r2 || b1 != b2 {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
            }
            let bytes = self.read_file_bytes(&o1, &r1, &b1, &p1)?;
            let key = BranchKey {
                owner: o1,
                repo: r1,
                branch: b1,
            };
            let mut store = self.store.lock().unwrap();
            store.stage_delete(key.clone(), p1);
            store.stage_put(key, p2, bytes);
            return Ok(());
        }

        Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED))
    }
}
