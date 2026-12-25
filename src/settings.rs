/// The single scan root: `~/code_project`, expanded to an absolute path.
///
/// The manifest declares `fs.read:~/code_project`; the sandbox expands `~`
/// against the user's home when matching the grant, so scanning the expanded
/// absolute path is covered. We expand here (rather than passing `~/code_project`
/// literally to `read_dir`) so that scanned child paths are absolute — `git -C`
/// does not expand `~`, and string-path dedup against pick-added (absolute)
/// projects would otherwise miss.
///
/// WASM plugins have no process environment, so `HOME` is empty at runtime.
/// [`home_dir`] then recovers the home prefix from `fs.plugin-dir`, which the
/// host always returns as an absolute path under the user's data directory.
pub fn scan_root() -> String {
    match home_dir() {
        Some(home) => format!("{home}/code_project"),
        None => "~/code_project".to_string(),
    }
}

/// The plugin-owned root where OpenIdea workspace folders live, one folder
/// per workspace: `<root>/<workspace>/` holds `.openidea/workspace.json` and
/// the worktrees `<workspace>/<project>`. A dot-prefixed name so the scanner
/// (which skips hidden entries) never lists it as a project.
///
/// Always an absolute path when home can be resolved: `git worktree add` and
/// `host::open_project` both reject a leading `~`.
pub fn workspaces_root() -> String {
    match home_dir() {
        Some(home) => format!("{home}/code_project/.project_workspaces"),
        None => "~/code_project/.project_workspaces".to_string(),
    }
}

/// The user's home directory.
///
/// Native tests read `HOME` / `USERPROFILE`. The IDE's WASM runtime exposes
/// neither (`WasiCtx` is built with no env), so a missing env falls back to
/// the absolute [`plugin_dir`](openidea_plugin::host::fs::plugin_dir) path.
fn home_dir() -> Option<String> {
    env_home().or_else(home_from_plugin_dir)
}

fn env_home() -> Option<String> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .filter(|s| is_absolute_path(s))
}

fn home_from_plugin_dir() -> Option<String> {
    let dir = openidea_plugin::host::fs::plugin_dir().ok()?;
    home_from_data_path(&dir)
}

/// Recover `<home>` from a host data path that lives under the user's home.
///
/// Matches the IDE's standard data locations (`…/Library/Application Support/…`,
/// `…/.local/share/…`, `…/AppData/…`) and, as a fallback, the `/Users/<name>`
/// or `/home/<name>` prefix. Returns `None` for paths that are not under a
/// recognisable home (the mock plugin dir, a relocated data root).
pub(crate) fn home_from_data_path(path: &str) -> Option<String> {
    const MARKERS: &[&str] = &[
        "/Library/Application Support/",
        "/.local/share/",
        "\\AppData\\Roaming\\",
        "\\AppData\\Local\\",
        "/AppData/Roaming/",
        "/AppData/Local/",
    ];
    for marker in MARKERS {
        if let Some(i) = path.find(marker) {
            let home = path[..i].trim_end_matches(['/', '\\']);
            if is_absolute_path(home) {
                return Some(home.to_string());
            }
        }
    }
    unix_home_prefix(path)
}

fn unix_home_prefix(path: &str) -> Option<String> {
    for prefix in ["/Users/", "/home/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let user = rest.split(['/', '\\']).next().filter(|s| !s.is_empty())?;
            return Some(format!("{prefix}{user}"));
        }
    }
    None
}

fn is_absolute_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let b = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (b.first().is_some_and(u8::is_ascii_alphabetic)
            && b.get(1) == Some(&b':')
            && matches!(b.get(2), Some(b'/' | b'\\')))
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
        assert!(!scan_root().starts_with('~'), "scan root must be absolute for git -C / open_project");
    }

    #[test]
    fn workspaces_root_is_hidden_dir_under_scan_root() {
        // The workspace root sits under the scan root as a dot-prefixed folder,
        // so the scanner never lists it as a project.
        let expected = match std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            Ok(home) => format!("{home}/code_project/.project_workspaces"),
            Err(_) => "~/code_project/.project_workspaces".to_string(),
        };
        assert_eq!(workspaces_root(), expected);
        assert!(workspaces_root().starts_with(&scan_root()));
        assert!(
            !workspaces_root().starts_with('~'),
            "git worktree add and open_project need an absolute workspaces root"
        );
    }

    #[test]
    fn home_from_macos_plugin_dir() {
        // WASM has no HOME; plugin-dir is the absolute path the host hands out.
        let dir = "/Users/admin/Library/Application Support/ai.l0ng.openidea/plugins/.data/anthonyzhao.project-workspace/files";
        assert_eq!(home_from_data_path(dir).as_deref(), Some("/Users/admin"));
    }

    #[test]
    fn home_from_linux_plugin_dir() {
        let dir = "/home/bob/.local/share/ai.l0ng.openidea/plugins/.data/anthonyzhao.project-workspace/files";
        assert_eq!(home_from_data_path(dir).as_deref(), Some("/home/bob"));
    }

    #[test]
    fn home_from_windows_plugin_dir() {
        let dir = r"C:\Users\bob\AppData\Roaming\ai.l0ng.openidea\plugins\.data\anthonyzhao.project-workspace\files";
        assert_eq!(home_from_data_path(dir).as_deref(), Some(r"C:\Users\bob"));
    }

    #[test]
    fn home_from_mock_plugin_dir_is_none() {
        // The mock host's plugin dir is not under a real home; tests keep HOME.
        assert_eq!(home_from_data_path("/openidea/plugin-data/mock/files"), None);
    }
}
