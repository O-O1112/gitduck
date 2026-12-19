use std::process::Command;

/// Resolves a GitHub token without ever hardcoding credentials.
/// Priority: GITHUB_TOKEN env var -> `gh auth token`.
pub fn resolve_github_token() -> Result<String, String> {
    if let Ok(token) = std::env::var("GITHUB_TOKEN") {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    let output = Command::new("gh")
        .args(["auth", "token"])
        .output()
        .map_err(|_| {
            "GitHub token not found. Set GITHUB_TOKEN or sign in with GitHub CLI (`gh auth login`)."
                .to_string()
        })?;

    if output.status.success() {
        let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !token.is_empty() {
            return Ok(token);
        }
    }

    Err("GitHub CLI is not authenticated. Run `gh auth login` or set GITHUB_TOKEN.".to_string())
}
