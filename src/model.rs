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
    /// Unix seconds. Set by the caller (passed in, since the SDK forbids
    /// `SystemTime::now()` in WASM — the build host stamps it).
    pub created_at: u64,
    pub entries: Vec<WorkspaceEntry>,
}
