use openidea_plugin::Error;
use serde::{Deserialize, Serialize};

/// A folder scanned as a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Absolute path of the folder.
    pub path: String,
    /// Folder name.
    pub name: String,
}

/// One project's configuration inside a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    /// Absolute path of the source project folder.
    pub project_path: String,
    /// Relative dir under the scan root where a worktree is created;
    /// `None` means operate in place (no worktree).
    pub worktree_dir: Option<String>,
    /// Branch to switch to; `None` leaves the branch untouched.
    pub branch: Option<String>,
    /// When `branch` is `Some`, create it if it doesn't exist.
    pub create_branch: bool,
}

/// A named collection of project entries, persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub name: String,
    /// Persistent directory identifier under the workspaces root. It is chosen
    /// once when the workspace is created and does not change when the
    /// workspace is renamed. Empty on records saved by older versions; those
    /// fall back to the validated workspace name.
    #[serde(default)]
    pub folder: String,
    /// Unix seconds. Set by the caller (passed in, since the SDK forbids
    /// `SystemTime::now()` in WASM — the build host stamps it).
    pub created_at: u64,
    pub entries: Vec<WorkspaceEntry>,
}

impl Workspace {
    /// The validated directory identifier for this workspace.
    pub fn effective_folder(&self) -> Result<String, Error> {
        if self.folder.trim().is_empty() {
            crate::workspace_file::workspace_folder(&self.name)
        } else {
            crate::workspace_file::safe_segment(&self.folder, "workspace folder")
        }
    }
}

/// One row of the create-workspace dialog payload, posted by the dialog page
/// when the user clicks Create. The page owns all editing state; the plugin
/// only receives this final list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateEntry {
    /// Absolute project path.
    pub path: String,
    /// Project (folder) name — used to derive the worktree dir.
    pub name: String,
    /// `true` = create a worktree beside the project and switch to a new
    /// branch started from `origin/<default>` (the remote main branch).
    /// `false` = open the original project as-is, no git work.
    pub worktree: bool,
    /// New branch name for worktree mode — required (the dialog disables its
    /// buttons while any worktree row has an empty branch). Ignored when
    /// `worktree == false`.
    pub branch: String,
}

impl CreateEntry {
    /// Resolve a dialog entry into the persisted [`WorkspaceEntry`].
    ///
    /// Worktree mode: the worktree dir is the two-level relative path
    /// `<workspace>/<project>` (resolved under the plugin-owned workspaces
    /// root by [`crate::git::worktree_dir_abs`]), and the branch starts from
    /// `origin/<default>` (the remote main branch, resolved by the caller).
    /// Open mode touches no git: no worktree, no branch — the original project
    /// opens as-is.
    ///
    /// `create_branch` is always true in worktree mode; an empty `branch` is a
    /// dialog bug — [`crate::views::create_workspace`] rejects empty-branch
    /// worktree rows as failures before reaching here.
    pub fn to_entry(&self, ws_folder: &str) -> Result<WorkspaceEntry, Error> {
        if !self.worktree {
            return Ok(WorkspaceEntry {
                project_path: self.path.clone(),
                worktree_dir: None,
                branch: None,
                create_branch: false,
            });
        }
        let ws = crate::workspace_file::safe_segment(ws_folder, "workspace folder")?;
        let project = crate::workspace_file::safe_segment(&self.name, "project folder")?;
        let dir = format!("{ws}/{project}");
        let root = crate::settings::workspaces_root();
        let abs = format!("{}/{}", root.trim_end_matches('/'), dir);
        if !crate::workspace_file::is_within(&root, &abs) {
            return Err(Error::Invalid(format!("worktree path escapes the workspaces root: {abs}")));
        }
        Ok(WorkspaceEntry {
            project_path: self.path.clone(),
            worktree_dir: Some(dir),
            branch: Some(self.branch.clone()),
            create_branch: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ce(name: &str, worktree: bool, branch: &str) -> CreateEntry {
        CreateEntry { path: format!("/r/{name}"), name: name.into(), worktree, branch: branch.into() }
    }

    #[test]
    fn worktree_entry_dir_and_branch() {
        let e = ce("a", true, "a-ws").to_entry("ws").unwrap();
        // Two-level dir `<workspace>/<project>`; resolved under the plugin's
        // workspaces root by git::worktree_dir_abs.
        assert_eq!(e.worktree_dir.as_deref(), Some("ws/a"));
        assert_eq!(e.branch.as_deref(), Some("a-ws"));
        assert!(e.create_branch);
    }

    #[test]
    fn worktree_empty_branch_still_creates() {
        let e = ce("a", true, "").to_entry("ws").unwrap();
        // Worktree mode always creates a branch; an empty branch name is a
        // dialog bug rejected in views::create_workspace before this point.
        assert_eq!(e.worktree_dir.as_deref(), Some("ws/a"));
        assert_eq!(e.branch.as_deref(), Some(""));
        assert!(e.create_branch);
    }

    #[test]
    fn open_entry_is_git_free() {
        // Mode "open": original project opens as-is — no worktree, no branch.
        let e = ce("a", false, "ignored").to_entry("ws").unwrap();
        assert_eq!(e.worktree_dir, None);
        assert_eq!(e.branch, None);
        assert!(!e.create_branch);
    }

    #[test]
    fn worktree_entry_rejects_traversal_names() {
        assert!(ce("../../evil", true, "b").to_entry("ws").is_err());
        assert!(ce("a/b", true, "b").to_entry("ws").is_err());
        assert!(ce("a", true, "b").to_entry("../ws").is_err());
    }

    #[test]
    fn workspace_effective_folder_falls_back_for_legacy_records() {
        let legacy = Workspace { name: "ws".into(), folder: String::new(), created_at: 0, entries: vec![] };
        assert_eq!(legacy.effective_folder().unwrap(), "ws");
        let renamed = Workspace { name: "new name".into(), folder: "ws".into(), created_at: 0, entries: vec![] };
        assert_eq!(renamed.effective_folder().unwrap(), "ws");
        let invalid = Workspace { name: "ws".into(), folder: "../escape".into(), created_at: 0, entries: vec![] };
        assert!(invalid.effective_folder().is_err());
    }
}
