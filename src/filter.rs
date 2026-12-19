/// Returns true for OS/Explorer noise files that should never be committed to GitHub.
pub fn is_ignored_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(
        lower.as_str(),
        "desktop.ini"
            | "thumbs.db"
            | "ehthumbs.db"
            | "autorun.inf"
            | ".ds_store"
            | "icon\r"
            | ".git"
            | "$recycle.bin"
            | "system volume information"
    ) || lower.starts_with("~$")
        || lower.ends_with(".tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".swp")
        || lower.ends_with(".swo")
}

/// Returns true if any path segment is ignored Windows Explorer metadata.
pub fn is_ignored_path(rel_path: &str) -> bool {
    rel_path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .any(is_ignored_name)
}

/// Detects temporary placeholder folder names Windows Explorer creates on "New Folder"
/// before the user finishes typing the actual repository name.
pub fn is_placeholder_folder_name(name: &str) -> bool {
    let trimmed = name.trim();
    let lower = trimmed.to_lowercase();
    lower == "new folder"
        || lower.starts_with("new folder (")
        || trimmed == "新增資料夾"
        || trimmed.starts_with("新增資料夾 (")
}

/// Validates a GitHub repository name before calling POST /user/repos.
pub fn is_valid_repo_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 100 {
        return false;
    }
    if trimmed == "." || trimmed == ".." {
        return false;
    }
    trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_windows_explorer_noise() {
        assert!(is_ignored_name("desktop.ini"));
        assert!(is_ignored_name("Thumbs.db"));
        assert!(is_ignored_name("~$report.docx"));
        assert!(is_ignored_name("upload.tmp"));
        assert!(is_ignored_path("docs/sub/desktop.ini"));
        assert!(!is_ignored_name("README.md"));
        assert!(!is_ignored_path("src/main.rs"));
    }

    #[test]
    fn detects_new_folder_placeholders() {
        assert!(is_placeholder_folder_name("New Folder"));
        assert!(is_placeholder_folder_name("New folder (2)"));
        assert!(is_placeholder_folder_name("新增資料夾"));
        assert!(is_placeholder_folder_name("新增資料夾 (3)"));
        assert!(!is_placeholder_folder_name("my-awesome-repo"));
    }

    #[test]
    fn validates_github_repo_names() {
        assert!(is_valid_repo_name("gitduck"));
        assert!(is_valid_repo_name("my_repo-2.0"));
        assert!(!is_valid_repo_name("新增資料夾"));
        assert!(!is_valid_repo_name("bad name with spaces"));
        assert!(!is_valid_repo_name(""));
    }
}
