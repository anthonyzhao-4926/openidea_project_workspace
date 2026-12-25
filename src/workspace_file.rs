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

/// Folder name derived from the workspace display name: path separators
/// become `_` so the instance stays one directory under [`workspaces_root`].
///
/// [`workspaces_root`]: crate::settings::workspaces_root
pub fn folder_name(name: &str) -> String {
    name.trim().replace(['/', '\\', '\0'], "_")
}

/// Absolute workspace folder: `<workspaces_root>/<folder_name>`.
pub fn workspace_dir(name: &str) -> String {
    format!(
        "{}/{}",
        crate::settings::workspaces_root().trim_end_matches('/'),
        folder_name(name)
    )
}

/// Absolute path of `.openidea/workspace.json` inside [`workspace_dir`].
pub fn manifest_path(name: &str) -> String {
    format!("{}/{}", workspace_dir(name), MANIFEST)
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

/// Create `<workspace>/.openidea/` and write `workspace.json` listing every
/// successful entry's open path. Overwrites an existing manifest so a retry
/// or a later open can refresh the project list.
pub fn write_manifest(name: &str, entries: &[WorkspaceEntry]) -> Result<(), Error> {
    let folder = folder_name(name);
    if folder.is_empty() || folder == "." || folder == ".." {
        return Err(Error::Invalid("workspace name is not a usable folder name".into()));
    }
    let dir = workspace_dir(name);
    mkdir_p(&format!("{dir}/.openidea"))?;
    let manifest = Manifest {
        version: 1,
        name: name.trim().to_string(),
        projects: entries.iter().map(entry_root).collect(),
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| Error::Failed(e.to_string()))?;
    host::fs::write_file(&manifest_path(name), &format!("{json}\n"))
}

/// Remove the workspace folder (manifest + leftover files) after its
/// worktrees have been taken down. Missing folder is success. The path must
/// sit strictly under [`workspaces_root`] so a bad name cannot wipe the root.
///
/// [`workspaces_root`]: crate::settings::workspaces_root
pub fn remove_workspace_dir(name: &str) -> Result<(), Error> {
    let folder = folder_name(name);
    if folder.is_empty() || folder == "." || folder == ".." {
        return Err(Error::Invalid("refusing to remove workspace folder".into()));
    }
    let root = crate::settings::workspaces_root();
    let dir = workspace_dir(name);
    let prefix = format!("{}/", root.trim_end_matches('/'));
    if dir == root.trim_end_matches('/') || !dir.starts_with(&prefix) {
        return Err(Error::Invalid(format!("refusing to remove {dir}")));
    }
    let out = host::run_process("rm", &["-rf".into(), dir.clone()], None)?;
    if out.status == Some(0) {
        Ok(())
    } else {
        let stderr = out.stderr.trim();
        Err(Error::Failed(if stderr.is_empty() {
            format!("rm -rf {dir} failed (status {:?})", out.status)
        } else {
            stderr.to_string()
        }))
    }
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
    fn folder_name_replaces_separators() {
        assert_eq!(folder_name("  api/ws  "), "api_ws");
        assert_eq!(folder_name(r"a\b"), "a_b");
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
        let _m = install("ws");
        write_manifest("ws", &[wt("/r/a", "ws/a"), open_entry("/r/b")]).unwrap();
        let text = host::fs::read_file(&manifest_path("ws")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["name"], "ws");
        let projects: Vec<&str> = v["projects"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
        let wt_dir = format!("{}/ws/a", crate::settings::workspaces_root());
        assert_eq!(projects, vec![wt_dir.as_str(), "/r/b"]);
        let mkdirs = _m.process_runs();
        assert!(mkdirs.iter().any(|r| r.program == "mkdir" && r.args.iter().any(|a| a.ends_with("/ws/.openidea"))));
    }

    #[test]
    fn write_manifest_rejects_dot_names() {
        let _m = install("ws");
        assert!(write_manifest("..", &[]).is_err());
        assert!(write_manifest(".", &[]).is_err());
        assert!(write_manifest("   ", &[]).is_err());
    }

    #[test]
    fn remove_workspace_dir_runs_rm_rf_under_root() {
        let _m = install("ws");
        remove_workspace_dir("ws").unwrap();
        let runs = _m.process_runs();
        let rm = runs.iter().find(|r| r.program == "rm").unwrap();
        assert_eq!(rm.args, vec!["-rf", &workspace_dir("ws")]);
    }

    #[test]
    fn remove_workspace_dir_refuses_empty_name() {
        let _m = install("ws");
        assert!(remove_workspace_dir("").is_err());
        assert!(remove_workspace_dir("..").is_err());
        assert!(_m.process_runs().is_empty());
    }
}
