/// The single scan root: `~/code_project`, expanded to an absolute path.
///
/// The manifest declares `fs.read:~/code_project`; the sandbox expands `~`
/// against the user's home when matching the grant, so scanning the expanded
/// absolute path is covered. We expand here (rather than passing `~/code_project`
/// literally to `read_dir`) so that scanned child paths are absolute — `git -C`
/// does not expand `~`, and string-path dedup against pick-added (absolute)
/// projects would otherwise miss. If the home directory cannot be resolved
/// from the environment, `~` is left literal; the scan then fails with a clear
/// permission error the UI surfaces.
pub fn scan_root() -> String {
    match home_dir() {
        Some(home) => format!("{home}/code_project"),
        None => "~/code_project".to_string(),
    }
}

/// The plugin-owned root where workspace worktrees live, one subfolder per
/// workspace instance: `<root>/<workspace>/<project>`. A dot-prefixed name so
/// the scanner (which skips hidden entries) never lists it as a project.
pub fn workspaces_root() -> String {
    match home_dir() {
        Some(home) => format!("{home}/code_project/.project_workspaces"),
        None => "~/code_project/.project_workspaces".to_string(),
    }
}

/// The user's home directory from `HOME`, falling back to `USERPROFILE` for
/// Windows. `None` if neither env var is readable.
fn home_dir() -> Option<String> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_root_is_home_code_project() {
        // The root is the expanded home + /code_project, so scanned child paths
        // are absolute and match pick-added paths during merge dedup.
        let expected = match std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            Ok(home) => format!("{home}/code_project"),
            Err(_) => "~/code_project".to_string(),
        };
        assert_eq!(scan_root(), expected);
    }

    #[test]
    fn workspaces_root_is_hidden_dir_under_scan_root() {
        // The worktree root sits under the scan root as a dot-prefixed folder,
        // so the scanner never lists it as a project.
        let expected = match std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            Ok(home) => format!("{home}/code_project/.project_workspaces"),
            Err(_) => "~/code_project/.project_workspaces".to_string(),
        };
        assert_eq!(workspaces_root(), expected);
        assert!(workspaces_root().starts_with(&scan_root()));
    }
}
