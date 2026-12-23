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

/// An editable row in the create-workspace table (UI-facing, not persisted).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftRow {
    pub project: Project,
    pub worktree: bool,
    pub worktree_dir: String,
    pub branch: String,
    pub create_branch: bool,
}

/// The in-memory workspace being edited in the view.
#[derive(Clone, Debug)]
pub struct WorkspaceDraft {
    pub name: String,
    pub rows: Vec<DraftRow>,
}

impl WorkspaceDraft {
    /// Seed a draft from an already-chosen project set. Each row defaults to
    /// worktree mode with a new branch `<project>-<workspace>` (the same
    /// defaults as [`Self::pick`]).
    pub fn from_projects(name: &str, projects: &[Project]) -> Self {
        let mut d = Self { name: name.to_string(), rows: Vec::new() };
        for p in projects {
            d.pick(p.clone());
        }
        d
    }

    /// Fill every row's branch and mark it for creation.
    pub fn set_batch_branch(&mut self, branch: &str) {
        for r in &mut self.rows {
            r.branch = branch.to_string();
            r.create_branch = true;
        }
    }

    /// Add a project to the draft (from the available column). Defaults to
    /// worktree mode with `<project>-<workspace>` as the new branch. A no-op if
    /// the project is already picked.
    pub fn pick(&mut self, p: Project) {
        if self.rows.iter().any(|r| r.project.path == p.path) {
            return;
        }
        let name = self.name.clone();
        self.rows.push(DraftRow {
            branch: format!("{}-{}", p.name, name),
            project: p,
            worktree: true,
            worktree_dir: String::new(),
            create_branch: true,
        });
        self.recompute_dirs();
    }

    /// Remove a project from the draft (✕). A no-op if absent.
    pub fn unpick(&mut self, path: &str) {
        self.rows.retain(|r| r.project.path != path);
        self.recompute_dirs();
    }

    /// Fill each worktree-mode row's `worktree_dir` as `<project>-<workspace>`
    /// (open-mode rows keep it empty; they don't create a worktree).
    fn recompute_dirs(&mut self) {
        for r in &mut self.rows {
            r.worktree_dir = if r.worktree {
                format!("{}-{}", r.project.name, self.name)
            } else {
                String::new()
            };
        }
    }
}

impl DraftRow {
    pub fn to_entry(&self) -> WorkspaceEntry {
        // Open mode (`worktree == false`) touches no git at all: the original
        // project is opened as-is, regardless of any branch text typed before
        // the mode was switched.
        if !self.worktree {
            return WorkspaceEntry {
                project_path: self.project.path.clone(),
                worktree_dir: None,
                branch: None,
                create_branch: false,
            };
        }
        let branch = (!self.branch.is_empty()).then(|| self.branch.clone());
        let create_branch = self.create_branch && branch.is_some();
        WorkspaceEntry {
            project_path: self.project.path.clone(),
            worktree_dir: Some(self.worktree_dir.clone()),
            branch,
            create_branch,
        }
    }
}

#[cfg(test)]
mod draft_tests {
    use super::*;

    fn proj(name: &str) -> Project {
        Project { path: format!("/r/{}", name), name: name.into() }
    }

    #[test]
    fn defaults_match_spec() {
        // Mockup default: worktree mode, new branch <project>-<workspace>.
        let d = WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]);
        assert_eq!(d.rows.len(), 2);
        assert!(d.rows.iter().all(|r| r.worktree && r.create_branch));
        assert_eq!(d.rows[0].branch, "a-ws");
        assert_eq!(d.rows[0].worktree_dir, "a-ws");
    }

    #[test]
    fn batch_branch_sets_all() {
        let mut d = WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]);
        d.set_batch_branch("feat/x");
        assert!(d.rows.iter().all(|r| r.branch == "feat/x" && r.create_branch));
    }

    #[test]
    fn to_entry_drops_empty_branch_and_disabled_worktree() {
        let mut d = WorkspaceDraft::from_projects("ws", &[proj("a")]);
        d.rows[0].worktree = false;
        let e = d.rows[0].to_entry();
        // Open mode: no worktree, no branch — open the original project as-is.
        assert_eq!(e.worktree_dir, None);
        assert_eq!(e.branch, None);
        assert!(!e.create_branch);
    }

    #[test]
    fn to_entry_keeps_values_when_set() {
        let d = WorkspaceDraft::from_projects("ws", &[proj("a")]);
        let e = d.rows[0].to_entry();
        assert_eq!(e.worktree_dir.as_deref(), Some("a-ws"));
        assert_eq!(e.branch.as_deref(), Some("a-ws"));
        assert!(e.create_branch);
    }

    #[test]
    fn pick_is_idempotent_and_unpick_removes() {
        let mut d = WorkspaceDraft { name: "ws".into(), rows: Vec::new() };
        d.pick(proj("a"));
        d.pick(proj("a")); // dup ignored
        assert_eq!(d.rows.len(), 1);
        d.unpick("/r/a");
        assert!(d.rows.is_empty());
    }
}
