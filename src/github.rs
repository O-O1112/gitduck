use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone)]
pub struct GitHubClient {
    http: Client,
    token: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GhUser {
    pub login: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GhRepo {
    pub name: String,
    pub owner: GhUser,
    pub default_branch: String,
    pub private: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GhBranch {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GhTreeItem {
    pub path: String,
    #[serde(rename = "type")]
    pub item_type: String,
    pub size: Option<u64>,
}

#[derive(Deserialize)]
struct GhTreeResponse {
    tree: Vec<GhTreeItem>,
}

#[derive(Deserialize)]
struct RefResponse {
    object: RefObject,
}

#[derive(Deserialize)]
struct RefObject {
    sha: String,
}

#[derive(Deserialize)]
struct CommitResponse {
    tree: RefObject,
}

#[derive(Deserialize)]
struct BlobResponse {
    sha: String,
}

#[derive(Deserialize)]
struct CreateTreeResponse {
    sha: String,
}

#[derive(Deserialize)]
struct CreateCommitResponse {
    sha: String,
}

#[derive(Serialize)]
struct CreateRepoBody<'a> {
    name: &'a str,
    private: bool,
    auto_init: bool,
}

#[derive(Serialize)]
struct CreateBlobBody<'a> {
    content: &'a str,
    encoding: &'a str,
}

#[derive(Serialize)]
struct TreeEntryBody {
    path: String,
    mode: String,
    #[serde(rename = "type")]
    entry_type: String,
    sha: Option<String>,
}

#[derive(Serialize)]
struct CreateTreeBody {
    base_tree: String,
    tree: Vec<TreeEntryBody>,
}

#[derive(Serialize)]
struct CreateCommitBody<'a> {
    message: &'a str,
    tree: &'a str,
    parents: Vec<&'a str>,
}

#[derive(Serialize)]
struct UpdateRefBody<'a> {
    sha: &'a str,
    force: bool,
}

pub fn is_conflict_error(err: &str) -> bool {
    let lower = err.to_lowercase();
    lower.contains("409")
        || lower.contains("422")
        || lower.contains("fast forward")
        || lower.contains("not a fast-forward")
        || lower.contains("protected branch")
}

#[derive(Debug, Clone)]
pub enum StagedChange {
    PutFile { rel_path: String, bytes: Vec<u8> },
    DeletePath { rel_path: String },
}

impl GitHubClient {
    pub fn new(token: String) -> Result<Self, String> {
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;
        Ok(Self { http, token })
    }

    fn req_get(&self, url: &str) -> reqwest::blocking::RequestBuilder {
        self.http
            .get(url)
            .header(USER_AGENT, "gitduck/0.1")
            .header(ACCEPT, "application/vnd.github+json")
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
    }

    fn req_post(&self, url: &str) -> reqwest::blocking::RequestBuilder {
        self.http
            .post(url)
            .header(USER_AGENT, "gitduck/0.1")
            .header(ACCEPT, "application/vnd.github+json")
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
    }

    fn req_patch(&self, url: &str) -> reqwest::blocking::RequestBuilder {
        self.http
            .patch(url)
            .header(USER_AGENT, "gitduck/0.1")
            .header(ACCEPT, "application/vnd.github+json")
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
    }

    pub fn current_user(&self) -> Result<GhUser, String> {
        let resp = self
            .req_get("https://api.github.com/user")
            .send()
            .map_err(|e| format!("GitHub /user request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("GitHub /user returned HTTP {}", resp.status()));
        }
        resp.json().map_err(|e| format!("Parse /user failed: {e}"))
    }

    pub fn list_repos(&self) -> Result<Vec<GhRepo>, String> {
        let mut all = Vec::new();
        for page in 1..=5 {
            let url = format!(
                "https://api.github.com/user/repos?per_page=100&page={page}&sort=updated&affiliation=owner,organization_member"
            );
            let resp = self
                .req_get(&url)
                .send()
                .map_err(|e| format!("GitHub /user/repos request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "GitHub /user/repos returned HTTP {}",
                    resp.status()
                ));
            }
            let batch: Vec<GhRepo> = resp
                .json()
                .map_err(|e| format!("Parse /user/repos failed: {e}"))?;
            let count = batch.len();
            all.extend(batch);
            if count < 100 {
                break;
            }
        }
        Ok(all)
    }

    pub fn list_branches(&self, owner: &str, repo: &str) -> Result<Vec<GhBranch>, String> {
        let url = format!("https://api.github.com/repos/{owner}/{repo}/branches?per_page=100");
        let resp = self
            .req_get(&url)
            .send()
            .map_err(|e| format!("List branches failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("List branches returned HTTP {}", resp.status()));
        }
        resp.json()
            .map_err(|e| format!("Parse branches failed: {e}"))
    }

    pub fn fetch_tree(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<Vec<GhTreeItem>, String> {
        let url = format!(
            "https://api.github.com/repos/{owner}/{repo}/git/trees/{branch}?recursive=1"
        );
        let resp = self
            .req_get(&url)
            .send()
            .map_err(|e| format!("Fetch tree failed: {e}"))?;
        if resp.status().as_u16() == 409 {
            // Empty repository has no commits yet.
            return Ok(Vec::new());
        }
        if !resp.status().is_success() {
            return Err(format!("Fetch tree returned HTTP {}", resp.status()));
        }
        let parsed: GhTreeResponse = resp.json().map_err(|e| format!("Parse tree failed: {e}"))?;
        Ok(parsed
            .tree
            .into_iter()
            .filter(|i| i.item_type == "blob" || i.item_type == "tree")
            .collect())
    }

    pub fn fetch_file_bytes(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        rel_path: &str,
    ) -> Result<Vec<u8>, String> {
        let url = format!(
            "https://api.github.com/repos/{owner}/{repo}/contents/{rel_path}?ref={branch}"
        );
        let resp = self
            .http
            .get(&url)
            .header(USER_AGENT, "gitduck/0.1")
            .header(ACCEPT, "application/vnd.github.raw+json")
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .send()
            .map_err(|e| format!("Fetch file failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Fetch file returned HTTP {}", resp.status()));
        }
        resp.bytes()
            .map(|b| b.to_vec())
            .map_err(|e| format!("Read file body failed: {e}"))
    }

    pub fn create_private_repo(&self, name: &str) -> Result<GhRepo, String> {
        let body = CreateRepoBody {
            name,
            private: true,
            auto_init: true,
        };
        let resp = self
            .req_post("https://api.github.com/user/repos")
            .json(&body)
            .send()
            .map_err(|e| format!("Create repo request failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().unwrap_or_default();
            return Err(format!("Create private repo '{name}' failed (HTTP {status}): {detail}"));
        }
        resp.json()
            .map_err(|e| format!("Parse created repo failed: {e}"))
    }

    /// Commits all staged additions, updates, and deletions in ONE atomic commit via Git Data API.
    pub fn commit_batch(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        changes: &[StagedChange],
        message: &str,
    ) -> Result<String, String> {
        if changes.is_empty() {
            return Ok(String::new());
        }

        let ref_url =
            format!("https://api.github.com/repos/{owner}/{repo}/git/ref/heads/{branch}");
        let ref_resp: RefResponse = self
            .req_get(&ref_url)
            .send()
            .map_err(|e| format!("Read branch ref failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("Read branch ref HTTP error: {e}"))?
            .json()
            .map_err(|e| format!("Parse branch ref failed: {e}"))?;
        let head_sha = ref_resp.object.sha;

        let commit_url =
            format!("https://api.github.com/repos/{owner}/{repo}/git/commits/{head_sha}");
        let commit_resp: CommitResponse = self
            .req_get(&commit_url)
            .send()
            .map_err(|e| format!("Read HEAD commit failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("Read HEAD commit HTTP error: {e}"))?
            .json()
            .map_err(|e| format!("Parse HEAD commit failed: {e}"))?;
        let base_tree = commit_resp.tree.sha;

        let mut tree_entries = Vec::with_capacity(changes.len());
        for change in changes {
            match change {
                StagedChange::PutFile { rel_path, bytes } => {
                    let encoded = BASE64.encode(bytes);
                    let blob_url =
                        format!("https://api.github.com/repos/{owner}/{repo}/git/blobs");
                    let blob_resp: BlobResponse = self
                        .req_post(&blob_url)
                        .json(&CreateBlobBody {
                            content: &encoded,
                            encoding: "base64",
                        })
                        .send()
                        .map_err(|e| format!("Create blob failed for {rel_path}: {e}"))?
                        .error_for_status()
                        .map_err(|e| format!("Create blob HTTP error for {rel_path}: {e}"))?
                        .json()
                        .map_err(|e| format!("Parse blob response failed: {e}"))?;
                    tree_entries.push(TreeEntryBody {
                        path: rel_path.clone(),
                        mode: "100644".to_string(),
                        entry_type: "blob".to_string(),
                        sha: Some(blob_resp.sha),
                    });
                }
                StagedChange::DeletePath { rel_path } => {
                    tree_entries.push(TreeEntryBody {
                        path: rel_path.clone(),
                        mode: "100644".to_string(),
                        entry_type: "blob".to_string(),
                        sha: None,
                    });
                }
            }
        }

        let create_tree_url = format!("https://api.github.com/repos/{owner}/{repo}/git/trees");
        let new_tree: CreateTreeResponse = self
            .req_post(&create_tree_url)
            .json(&CreateTreeBody {
                base_tree,
                tree: tree_entries,
            })
            .send()
            .map_err(|e| format!("Create tree failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("Create tree HTTP error: {e}"))?
            .json()
            .map_err(|e| format!("Parse tree response failed: {e}"))?;

        let create_commit_url =
            format!("https://api.github.com/repos/{owner}/{repo}/git/commits");
        let new_commit: CreateCommitResponse = self
            .req_post(&create_commit_url)
            .json(&CreateCommitBody {
                message,
                tree: &new_tree.sha,
                parents: vec![&head_sha],
            })
            .send()
            .map_err(|e| format!("Create commit failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("Create commit HTTP error: {e}"))?
            .json()
            .map_err(|e| format!("Parse commit response failed: {e}"))?;

        let update_ref_url =
            format!("https://api.github.com/repos/{owner}/{repo}/git/refs/heads/{branch}");
        self.req_patch(&update_ref_url)
            .json(&UpdateRefBody {
                sha: &new_commit.sha,
                force: false,
            })
            .send()
            .map_err(|e| format!("Update branch ref failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("Update branch ref HTTP error: {e}"))?;

        Ok(new_commit.sha)
    }
}
