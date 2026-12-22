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
    /// The scan root the project came from; a relative `worktree_dir`
    /// resolves against this (each project's worktree lands beside it).
    pub root: String,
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
    /// The scan root a project lives under: its parent directory.
    fn root_of(project_path: &str) -> String {
        match project_path.rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => parent.to_string(),
            _ => String::new(),
        }
    }

    pub fn from_projects(name: &str, projects: &[Project]) -> Self {
        let rows = projects
            .iter()
            .map(|p| DraftRow {
                project: p.clone(),
                root: Self::root_of(&p.path),
                worktree: true,
                worktree_dir: format!("{}-{}", p.name, name),
                branch: String::new(),
                create_branch: false,
            })
            .collect();
        Self { name: name.to_string(), rows }
    }

    /// Fill every row's branch and mark it for creation.
    pub fn set_batch_branch(&mut self, branch: &str) {
        for r in &mut self.rows {
            r.branch = branch.to_string();
            r.create_branch = true;
        }
    }
}

impl DraftRow {
    pub fn to_entry(&self) -> WorkspaceEntry {
        let worktree_dir = self.worktree.then(|| self.worktree_dir.clone());
        let branch = (!self.branch.is_empty()).then(|| self.branch.clone());
        WorkspaceEntry {
            project_path: self.project.path.clone(),
            worktree_dir,
            branch,
            create_branch: self.create_branch,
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
        let d = WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]);
        assert_eq!(d.rows.len(), 2);
        assert!(d.rows.iter().all(|r| r.worktree && !r.create_branch && r.branch.is_empty()));
        assert_eq!(d.rows[0].worktree_dir, "a-ws");
    }

    #[test]
    fn row_root_is_the_project_parent() {
        // Multi-root: each row's root is derived from its own project path,
        // so projects from different scan roots resolve their worktrees
        // independently.
        let projects = vec![
            Project { path: "/r1/api".into(), name: "api".into() },
            Project { path: "/r2/web".into(), name: "web".into() },
        ];
        let d = WorkspaceDraft::from_projects("ws", &projects);
        assert_eq!(d.rows[0].root, "/r1");
        assert_eq!(d.rows[1].root, "/r2");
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
        assert_eq!(e.worktree_dir, None);
        assert_eq!(e.branch, None);
        assert!(!e.create_branch);
    }

    #[test]
    fn to_entry_keeps_values_when_set() {
        let mut d = WorkspaceDraft::from_projects("ws", &[proj("a")]);
        d.rows[0].branch = "feat/y".into();
        d.rows[0].create_branch = true;
        let e = d.rows[0].to_entry();
        assert_eq!(e.worktree_dir.as_deref(), Some("a-ws"));
        assert_eq!(e.branch.as_deref(), Some("feat/y"));
        assert!(e.create_branch);
    }
}
