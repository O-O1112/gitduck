use crate::github::{GhBranch, GhRepo, GhTreeItem, StagedChange};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

pub const DEBOUNCE_WINDOW: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualPath {
    Root,
    Account {
        owner: String,
    },
    Repo {
        owner: String,
        repo: String,
    },
    BranchRoot {
        owner: String,
        repo: String,
        branch: String,
    },
    Entry {
        owner: String,
        repo: String,
        branch: String,
        rel_path: String,
    },
}

impl VirtualPath {
    pub fn parse(raw: &str) -> Self {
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
            [owner, repo] => VirtualPath::Repo {
                owner: (*owner).to_string(),
                repo: (*repo).to_string(),
            },
            [owner, repo, branch] => VirtualPath::BranchRoot {
                owner: (*owner).to_string(),
                repo: (*repo).to_string(),
                branch: (*branch).to_string(),
            },
            [owner, repo, branch, rest @ ..] => VirtualPath::Entry {
                owner: (*owner).to_string(),
                repo: (*repo).to_string(),
                branch: (*branch).to_string(),
                rel_path: rest.join("/"),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BranchKey {
    pub owner: String,
    pub repo: String,
    pub branch: String,
}

#[derive(Debug, Clone)]
pub struct DirItem {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct BranchCache {
    pub dirs: BTreeSet<String>,
    pub files: BTreeMap<String, u64>,
    pub content: HashMap<String, Vec<u8>>,
    pub fetched_at: Instant,
}

impl BranchCache {
    pub fn from_tree(items: Vec<GhTreeItem>) -> Self {
        let mut dirs = BTreeSet::new();
        let mut files = BTreeMap::new();
        for item in items {
            if item.item_type == "tree" {
                dirs.insert(item.path);
            } else {
                files.insert(item.path, item.size.unwrap_or(0));
            }
        }
        Self {
            dirs,
            files,
            content: HashMap::new(),
            fetched_at: Instant::now(),
        }
    }

    pub fn list_direct_children(&self, prefix: &str) -> Vec<DirItem> {
        let norm_prefix = prefix.trim_matches('/');
        let mut seen_dirs = BTreeSet::new();
        let mut items = Vec::new();

        for d in &self.dirs {
            if let Some(child) = direct_child_name(d, norm_prefix) {
                if seen_dirs.insert(child.to_string()) {
                    items.push(DirItem {
                        name: child.to_string(),
                        is_dir: true,
                        size: 0,
                    });
                }
            }
        }

        for (f, size) in &self.files {
            let rest = if norm_prefix.is_empty() {
                f.as_str()
            } else {
                match f.strip_prefix(norm_prefix).and_then(|r| r.strip_prefix('/')) {
                    Some(r) => r,
                    None => continue,
                }
            };
            if !rest.is_empty() && !rest.contains('/') {
                items.push(DirItem {
                    name: rest.to_string(),
                    is_dir: false,
                    size: *size,
                });
            }
        }

        items.sort_by(|a, b| match (a.is_dir, b.is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        });
        items
    }
}

fn direct_child_name<'a>(full: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        full.split('/').next()
    } else {
        let rest = full.strip_prefix(prefix)?.strip_prefix('/')?;
        rest.split('/').next()
    }
}

#[derive(Debug)]
pub struct PendingBatch {
    pub changes: HashMap<String, StagedChange>,
    pub last_touch: Instant,
}

#[derive(Debug)]
pub struct Store {
    pub account_login: String,
    pub repos: Vec<GhRepo>,
    pub repos_loaded: bool,
    pub pending_new_repos: BTreeSet<String>,
    pub branches: HashMap<(String, String), Vec<GhBranch>>,
    pub trees: HashMap<BranchKey, BranchCache>,
    pub pending_batches: HashMap<BranchKey, PendingBatch>,
    pub conflicts: Vec<(BranchKey, String)>,
    pub commit_prefix: String,
    /// Local-only storage for Windows Explorer noise files (desktop.ini, ~$*, *.tmp).
    pub noise_files: HashMap<String, Vec<u8>>,
}

impl Store {
    pub fn new(account_login: String) -> Self {
        Self {
            account_login,
            repos: Vec::new(),
            repos_loaded: false,
            pending_new_repos: BTreeSet::new(),
            branches: HashMap::new(),
            trees: HashMap::new(),
            pending_batches: HashMap::new(),
            conflicts: Vec::new(),
            commit_prefix: "GITDUCK".to_string(),
            noise_files: HashMap::new(),
        }
    }

    pub fn owners(&self) -> Vec<String> {
        let mut set: BTreeMap<String, String> = BTreeMap::new();
        set.insert(self.account_login.to_lowercase(), self.account_login.clone());
        for repo in &self.repos {
            let key = repo.owner.login.to_lowercase();
            set.entry(key).or_insert_with(|| repo.owner.login.clone());
        }
        let mut list: Vec<String> = set.into_values().collect();
        list.sort_by(|a, b| {
            let a_self = a.eq_ignore_ascii_case(&self.account_login);
            let b_self = b.eq_ignore_ascii_case(&self.account_login);
            match (a_self, b_self) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.to_lowercase().cmp(&b.to_lowercase()),
            }
        });
        list
    }

    pub fn clear_tree_cache(&mut self) {
        let pending_keys: BTreeSet<BranchKey> = self.pending_batches.keys().cloned().collect();
        self.trees.retain(|k, _| pending_keys.contains(k));
        self.branches.clear();
        self.conflicts.clear();
    }

    pub fn stage_put(&mut self, key: BranchKey, rel_path: String, bytes: Vec<u8>) {
        if let Some(tree) = self.trees.get_mut(&key) {
            tree.files.insert(rel_path.clone(), bytes.len() as u64);
            tree.content.insert(rel_path.clone(), bytes.clone());
            // Ensure parent directories exist in the cached tree.
            let mut cur = String::new();
            let parts: Vec<&str> = rel_path.split('/').collect();
            for p in &parts[..parts.len().saturating_sub(1)] {
                if !cur.is_empty() {
                    cur.push('/');
                }
                cur.push_str(p);
                tree.dirs.insert(cur.clone());
            }
        }
        let batch = self
            .pending_batches
            .entry(key)
            .or_insert_with(|| PendingBatch {
                changes: HashMap::new(),
                last_touch: Instant::now(),
            });
        batch
            .changes
            .insert(rel_path.clone(), StagedChange::PutFile { rel_path, bytes });
        batch.last_touch = Instant::now();
    }

    pub fn stage_delete(&mut self, key: BranchKey, rel_path: String) {
        if let Some(tree) = self.trees.get_mut(&key) {
            tree.files.remove(&rel_path);
            tree.content.remove(&rel_path);
            tree.dirs.remove(&rel_path);
        }
        let batch = self
            .pending_batches
            .entry(key)
            .or_insert_with(|| PendingBatch {
                changes: HashMap::new(),
                last_touch: Instant::now(),
            });
        batch
            .changes
            .insert(rel_path.clone(), StagedChange::DeletePath { rel_path });
        batch.last_touch = Instant::now();
    }

    pub fn requeue_batch(&mut self, key: BranchKey, changes: Vec<StagedChange>) {
        if changes.is_empty() {
            return;
        }
        let batch = self
            .pending_batches
            .entry(key)
            .or_insert_with(|| PendingBatch {
                changes: HashMap::new(),
                last_touch: Instant::now(),
            });
        // Preserve newer edits if the user kept editing while the commit was in flight.
        for ch in changes {
            let rel = match &ch {
                StagedChange::PutFile { rel_path, .. } => rel_path.clone(),
                StagedChange::DeletePath { rel_path } => rel_path.clone(),
            };
            batch.changes.entry(rel).or_insert(ch);
        }
        // Delay automatic retry slightly by resetting last_touch.
        batch.last_touch = Instant::now();
    }

    pub fn pending_change_count(&self) -> usize {
        self.pending_batches.values().map(|b| b.changes.len()).sum()
    }

    pub fn take_ready_batches(&mut self, force: bool) -> Vec<(BranchKey, Vec<StagedChange>)> {
        let ready_keys: Vec<BranchKey> = self
            .pending_batches
            .iter()
            .filter(|(_, b)| force || b.last_touch.elapsed() >= DEBOUNCE_WINDOW)
            .map(|(k, _)| k.clone())
            .collect();

        let mut out = Vec::new();
        for key in ready_keys {
            if let Some(batch) = self.pending_batches.remove(&key) {
                let changes: Vec<StagedChange> = batch.changes.into_values().collect();
                if !changes.is_empty() {
                    out.push((key, changes));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_virtual_paths_cleanly() {
        assert_eq!(VirtualPath::parse("\\"), VirtualPath::Root);
        assert_eq!(
            VirtualPath::parse("\\alice"),
            VirtualPath::Account {
                owner: "alice".into()
            }
        );
        assert_eq!(
            VirtualPath::parse("\\alice\\gitduck"),
            VirtualPath::Repo {
                owner: "alice".into(),
                repo: "gitduck".into()
            }
        );
        assert_eq!(
            VirtualPath::parse("\\alice\\gitduck\\main"),
            VirtualPath::BranchRoot {
                owner: "alice".into(),
                repo: "gitduck".into(),
                branch: "main".into()
            }
        );
        assert_eq!(
            VirtualPath::parse("\\alice\\gitduck\\main\\src\\main.rs"),
            VirtualPath::Entry {
                owner: "alice".into(),
                repo: "gitduck".into(),
                branch: "main".into(),
                rel_path: "src/main.rs".into()
            }
        );
    }

    #[test]
    fn list_direct_children_does_not_leak_nested_files_to_root() {
        let items = vec![
            GhTreeItem {
                path: ".github".into(),
                item_type: "tree".into(),
                size: None,
            },
            GhTreeItem {
                path: ".github/workflows".into(),
                item_type: "tree".into(),
                size: None,
            },
            GhTreeItem {
                path: ".github/workflows/ci.yml".into(),
                item_type: "blob".into(),
                size: Some(120),
            },
            GhTreeItem {
                path: ".github/CODEOWNERS".into(),
                item_type: "blob".into(),
                size: Some(50),
            },
            GhTreeItem {
                path: "README.md".into(),
                item_type: "blob".into(),
                size: Some(42),
            },
        ];
        let cache = BranchCache::from_tree(items);
        let root = cache.list_direct_children("");
        assert_eq!(root.len(), 2);
        assert_eq!(root[0].name, ".github");
        assert!(root[0].is_dir);
        assert_eq!(root[1].name, "README.md");
        assert!(!root[1].is_dir);

        let gh_dir = cache.list_direct_children(".github");
        assert_eq!(gh_dir.len(), 2);
        assert_eq!(gh_dir[0].name, "workflows");
        assert!(gh_dir[0].is_dir);
        assert_eq!(gh_dir[1].name, "CODEOWNERS");
        assert!(!gh_dir[1].is_dir);
    }

    #[test]
    fn requeue_batch_preserves_newer_edits() {
        let mut store = Store::new("alice".into());
        let key = BranchKey {
            owner: "alice".into(),
            repo: "demo".into(),
            branch: "main".into(),
        };
        store.stage_put(key.clone(), "a.txt".into(), b"new".to_vec());
        store.requeue_batch(
            key.clone(),
            vec![
                StagedChange::PutFile {
                    rel_path: "a.txt".into(),
                    bytes: b"old".to_vec(),
                },
                StagedChange::PutFile {
                    rel_path: "b.txt".into(),
                    bytes: b"failed".to_vec(),
                },
            ],
        );
        assert_eq!(store.pending_change_count(), 2);
        let ready = store.take_ready_batches(true);
        let map: HashMap<String, Vec<u8>> = ready[0]
            .1
            .iter()
            .filter_map(|c| match c {
                StagedChange::PutFile { rel_path, bytes } => Some((rel_path.clone(), bytes.clone())),
                StagedChange::DeletePath { .. } => None,
            })
            .collect();
        assert_eq!(map.get("a.txt").map(|v| v.as_slice()), Some(b"new".as_slice()));
        assert_eq!(map.get("b.txt").map(|v| v.as_slice()), Some(b"failed".as_slice()));
    }

    #[test]
    fn owners_lists_personal_account_first_then_orgs() {
        let mut store = Store::new("alice".into());
        store.repos = vec![
            GhRepo {
                name: "a".into(),
                owner: crate::github::GhUser { login: "zeta-org".into() },
                default_branch: "main".into(),
                private: false,
            },
            GhRepo {
                name: "b".into(),
                owner: crate::github::GhUser { login: "alpha-org".into() },
                default_branch: "main".into(),
                private: true,
            },
            GhRepo {
                name: "c".into(),
                owner: crate::github::GhUser { login: "alice".into() },
                default_branch: "main".into(),
                private: false,
            },
        ];
        assert_eq!(store.owners(), vec!["alice", "alpha-org", "zeta-org"]);
    }

    #[test]
    fn batch_commit_coalesces_changes() {
        let mut store = Store::new("alice".into());
        let key = BranchKey {
            owner: "alice".into(),
            repo: "demo".into(),
            branch: "main".into(),
        };
        store.stage_put(key.clone(), "a.txt".into(), b"1".to_vec());
        store.stage_put(key.clone(), "a.txt".into(), b"2".to_vec());
        store.stage_put(key.clone(), "b.txt".into(), b"3".to_vec());

        // Not elapsed yet when force=false.
        assert!(store.take_ready_batches(false).is_empty());

        let ready = store.take_ready_batches(true);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].1.len(), 2);
    }
}
