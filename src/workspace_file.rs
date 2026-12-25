//! OpenIdea multi-project workspace folders.
//!
//! A real OpenIdea workspace is a directory that lives *outside* its linked
//! projects and contains `.openidea/workspace.json`:
//!
//! ```json
//! { "version": 1, "name": "工作区示例", "projects": ["/abs/a", "/abs/b"] }
//! ```
//!
//! Opening that directory (`host::open_project`) loads every listed folder in
//! one window. The plugin stores each workspace at
//! `<workspaces_root>/<name>/`, with worktrees as `<name>/<project>` beside
//! the manifest.

use crate::model::WorkspaceEntry;
use openidea_plugin::{Error, host};
use serde::Serialize;

/// Manifest path relative to a workspace folder, as OpenIdea itself writes it.
pub const MANIFEST: &str = ".openidea/workspace.json";

/// On-disk OpenIdea workspace document (`version` is always 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Manifest {
    version: u32,
    name: String,
    projects: Vec<String>,
}

/// Validate one path component used as a directory name under a trusted root.
///
/// Workspace display names and project folder names are chosen by the user
/// (or come from paths on disk), so they must never introduce path
/// separators, traversal components, or control characters.
pub fn safe_segment(raw: &str, what: &str) -> Result<String, Error> {
    let segment = raw.trim();
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err(Error::Invalid(format!("{what} is not a valid folder name")));
    }
    if segment.contains(['/', '\\', '\0']) || segment.chars().any(|c| c.is_control()) {
        return Err(Error::Invalid(format!(
            "{what} must not contain path separators or control characters"
        )));
    }
    Ok(segment.to_string())
}

/// The one validated folder identifier used for a workspace's manifest and
/// all of its worktrees.
pub fn workspace_folder(name: &str) -> Result<String, Error> {
    safe_segment(name, "workspace name")
}

/// Key used to detect directory aliases on case-insensitive filesystems.
/// Workspace folder identifiers are compared case-insensitively so two
/// records cannot share the same directory by differing only in case.
pub fn folder_key(folder: &str) -> String {
    folder.to_lowercase()
}

/// The validated folder identifier used for a project's worktree.
pub fn project_folder(project_path: &str) -> Result<String, Error> {
    let base = crate::ui::basename(project_path.trim_end_matches('/'));
    safe_segment(&base, "project folder name")
}

/// Whether `path` is strictly inside `root` and has no empty, `.` or `..`
/// components after the root prefix.
pub fn is_within(root: &str, path: &str) -> bool {
    let root = root.trim_end_matches('/');
    let Some(rest) = path.strip_prefix(root).and_then(|r| r.strip_prefix('/')) else {
        return false;
    };
    !rest.is_empty() && !rest.split('/').any(|c| c.is_empty() || c == "." || c == "..")
}

/// Absolute workspace folder: `<workspaces_root>/<validated folder>`.
#[cfg(test)]
pub fn workspace_dir(name: &str) -> Result<String, Error> {
    workspace_dir_for_folder(&workspace_folder(name)?)
}

/// Absolute workspace folder for an already validated folder identifier.
pub fn workspace_dir_for_folder(folder: &str) -> Result<String, Error> {
    let folder = safe_segment(folder, "workspace folder")?;
    let root = crate::settings::workspaces_root();
    let dir = format!("{}/{}", root.trim_end_matches('/'), folder);
    if !is_within(&root, &dir) {
        return Err(Error::Invalid(format!("refusing workspace directory outside the root: {dir}")));
    }
    Ok(dir)
}

/// Absolute path of `.openidea/workspace.json` inside a workspace folder.
pub fn manifest_path_for_folder(folder: &str) -> Result<String, Error> {
    Ok(format!("{}/{}", workspace_dir_for_folder(folder)?, MANIFEST))
}

/// Absolute path of `.openidea/workspace.json` inside [`workspace_dir`].
#[cfg(test)]
pub fn manifest_path(name: &str) -> Result<String, Error> {
    manifest_path_for_folder(&workspace_folder(name)?)
}

/// Directory OpenIdea should list for one entry: the worktree when the entry
/// created one, otherwise the original project folder.
pub fn entry_root(entry: &WorkspaceEntry) -> String {
    entry
        .worktree_dir
        .as_deref()
        .map(|rel| crate::git::worktree_dir_abs(rel, &entry.project_path))
        .unwrap_or_else(|| entry.project_path.clone())
}

/// Create `<folder>/.openidea/` and write `workspace.json` listing every
/// successful entry's open path. `display_name` is the user-visible workspace
/// name; the path comes from the persistent `folder` identifier. Overwrites an
/// existing manifest so a retry or a later open can refresh the project list.
pub fn write_manifest(folder: &str, display_name: &str, entries: &[WorkspaceEntry]) -> Result<(), Error> {
    let folder = safe_segment(folder, "workspace folder")?;
    let dir = workspace_dir_for_folder(&folder)?;
    mkdir_p(&format!("{dir}/.openidea"))?;
    let manifest = Manifest {
        version: 1,
        name: display_name.trim().to_string(),
        projects: entries.iter().map(entry_root).collect(),
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| Error::Failed(e.to_string()))?;
    host::fs::write_file(&manifest_path_for_folder(&folder)?, &format!("{json}\n"))
}

/// Remove only the plugin-owned manifest and then the `.openidea` and
/// workspace directories if they are empty. Missing paths are success. This
/// never deletes recursively: any worktree or file not already removed is
/// left in place, and a shared/non-empty workspace directory is preserved.
///
/// [`workspaces_root`]: crate::settings::workspaces_root
pub fn remove_workspace_files(folder: &str) -> Result<(), Error> {
    let folder = safe_segment(folder, "workspace folder")?;
    let dir = workspace_dir_for_folder(&folder)?;
    let root = crate::settings::workspaces_root();
    if !is_within(&root, &dir) {
        return Err(Error::Invalid(format!("refusing to remove {dir}")));
    }
    let manifest = manifest_path_for_folder(&folder)?;
    let out = host::run_process("rm", &["-f".into(), manifest], None)?;
    if out.status != Some(0) {
        let stderr = out.stderr.trim();
        return Err(Error::Failed(if stderr.is_empty() {
            format!("rm -f {folder}/{MANIFEST} failed (status {:?})", out.status)
        } else {
            stderr.to_string()
        }));
    }
    // `rm -d` only removes an empty directory. Non-empty directories (for
    // example a directory shared by another record or one holding unrelated
    // files) are intentionally left in place.
    let _ = host::run_process("rm", &["-d".into(), format!("{dir}/.openidea")], None)?;
    let _ = host::run_process("rm", &["-d".into(), dir], None)?;
    Ok(())
}

/// `mkdir -p <path>`. The plugin fs API can write files but cannot create
/// directories, so the approved `mkdir` program fills that gap.
fn mkdir_p(path: &str) -> Result<(), Error> {
    let out = host::run_process("mkdir", &["-p".into(), path.into()], None)?;
    if out.status == Some(0) {
        Ok(())
    } else {
        let stderr = out.stderr.trim();
        Err(Error::Failed(if stderr.is_empty() {
            format!("mkdir -p {path} failed (status {:?})", out.status)
        } else {
            stderr.to_string()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WorkspaceEntry;
    use openidea_plugin::mock::MockHost;

    fn wt(path: &str, dir: &str) -> WorkspaceEntry {
        WorkspaceEntry {
            project_path: path.into(),
            worktree_dir: Some(dir.into()),
            branch: Some("b".into()),
            create_branch: true,
        }
    }

    fn open_entry(path: &str) -> WorkspaceEntry {
        WorkspaceEntry {
            project_path: path.into(),
            worktree_dir: None,
            branch: None,
            create_branch: false,
        }
    }

    fn ok_out() -> openidea_plugin::ProcessOutput {
        openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() }
    }

    fn install(ws_name: &str) -> MockHost {
        let root = crate::settings::workspaces_root();
        let write_root = format!("fs.write:{root}");
        let read_root = format!("fs.read:{root}");
        let write_meta = format!("fs.write:{root}/{ws_name}/.openidea");
        let mock = MockHost::install().with_capabilities(&[
            "process:mkdir",
            "process:rm",
            "storage",
            write_root.as_str(),
            read_root.as_str(),
            write_meta.as_str(),
        ]);
        mock.on_process("mkdir", |_, _| Ok(ok_out()));
        mock.on_process("rm", |_, _| Ok(ok_out()));
        mock
    }

    #[test]
    fn workspace_folder_rejects_traversal_and_separators() {
        assert!(workspace_folder("  api/ws  ").is_err());
        assert!(workspace_folder(r"a\b").is_err());
        assert!(workspace_folder("..").is_err());
        assert!(workspace_folder(".").is_err());
        assert!(workspace_folder("").is_err());
        assert!(workspace_folder("ok\nname").is_err());
        assert_eq!(workspace_folder("  api ws  ").unwrap(), "api ws");
    }

    #[test]
    fn workspace_paths_stay_under_root() {
        let root = crate::settings::workspaces_root();
        let ws = workspace_dir("ws").unwrap();
        assert!(is_within(&root, &ws));
        assert!(is_within(&root, &manifest_path("ws").unwrap()));
        assert!(!is_within(&root, &format!("{root}/../outside")));
        assert!(!is_within(&root, &format!("{root}/ws/../other")));
        assert!(!is_within(&root, &root));
    }

    #[test]
    fn entry_root_prefers_worktree_dir() {
        let root = crate::settings::workspaces_root();
        assert_eq!(entry_root(&wt("/r/a", "ws/a")), format!("{root}/ws/a"));
        assert_eq!(entry_root(&open_entry("/r/b")), "/r/b");
    }

    #[test]
    fn write_manifest_matches_openidea_workspace_json() {
        // Same shape as File › New Workspace and the Desktop example:
        // version 1, display name, absolute project paths.
        let _m = install("ws-folder");
        write_manifest("ws-folder", "ws", &[wt("/r/a", "ws/a"), open_entry("/r/b")]).unwrap();
        let text = host::fs::read_file(&manifest_path_for_folder("ws-folder").unwrap()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["name"], "ws");
        let projects: Vec<&str> = v["projects"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
        let wt_dir = format!("{}/ws/a", crate::settings::workspaces_root());
        assert_eq!(projects, vec![wt_dir.as_str(), "/r/b"]);
        let mkdirs = _m.process_runs();
        assert!(
            mkdirs.iter().any(|r| r.program == "mkdir" && r.args.iter().any(|a| a.ends_with("/ws-folder/.openidea")))
        );
        assert!(manifest_path_for_folder("ws-folder").unwrap().contains("/ws-folder/"));
    }

    #[test]
    fn write_manifest_rejects_dot_names() {
        let _m = install("ws");
        assert!(write_manifest("..", "display", &[]).is_err());
        assert!(write_manifest(".", "display", &[]).is_err());
        assert!(write_manifest("   ", "display", &[]).is_err());
    }

    #[test]
    fn remove_workspace_files_only_removes_manifest_and_empty_dirs() {
        let _m = install("ws");
        remove_workspace_files("ws").unwrap();
        let runs = _m.process_runs();
        let rms: Vec<_> = runs.iter().filter(|r| r.program == "rm").map(|r| r.args.clone()).collect();
        let dir = workspace_dir("ws").unwrap();
        assert_eq!(
            rms,
            vec![
                vec!["-f".to_string(), format!("{dir}/{MANIFEST}")],
                vec!["-d".to_string(), format!("{dir}/.openidea")],
                vec!["-d".to_string(), dir],
            ],
            "only the owned manifest and empty dirs are removed; no recursive rm"
        );
        assert!(!rms.iter().any(|args| args.contains(&"-rf".to_string()) || args.contains(&"-r".to_string())));
    }

    #[test]
    fn remove_workspace_files_refuses_empty_name() {
        let _m = install("ws");
        assert!(remove_workspace_files("").is_err());
        assert!(remove_workspace_files("..").is_err());
        assert!(remove_workspace_files("../outside").is_err());
        assert!(_m.process_runs().is_empty());
    }

    #[test]
    fn folder_key_folds_case_for_collision_checks() {
        assert_eq!(folder_key("Foo"), folder_key("foo"));
        assert_eq!(folder_key("FOO"), folder_key("foo"));
        assert_ne!(folder_key("foo"), folder_key("bar"));
    }
}
