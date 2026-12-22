use crate::model::WorkspaceEntry;
use openidea_plugin::{Error, Project, host};

/// A resolved git action for one workspace entry.
pub enum Action {
    None,
    Worktree { args: Vec<String> },
    Checkout { args: Vec<String> },
}

/// Resolve an entry into an action.
///
/// `worktree_dir` must be an absolute path (starting with `/`) or a path
/// relative to the project's own parent directory — the worktree for
/// `~/work/api` with dir `api-ws1` lands at `~/work/api-ws1`, so a worktree
/// stays beside its project under any set of scan roots. `~` is not
/// supported — [`run`](crate::git::run) does not invoke a shell, so git
/// would treat `~/foo` as a literal directory name rather than expanding it.
pub fn plan(entry: &WorkspaceEntry) -> Action {
    match (&entry.worktree_dir, &entry.branch) {
        (Some(rel), branch) => {
            let abs = match rel.starts_with('/') {
                true => rel.to_string(),
                false => {
                    let parent = entry
                        .project_path
                        .trim_end_matches('/')
                        .rsplit_once('/')
                        .map(|(p, _)| p)
                        .unwrap_or("");
                    format!("{}/{}", parent.trim_end_matches('/'), rel)
                }
            };
            let args = match (branch, entry.create_branch) {
                (Some(b), true) => vec!["worktree".into(), "add".into(), "-b".into(), b.clone(), abs],
                (Some(b), false) => vec!["worktree".into(), "add".into(), abs, b.clone()],
                (None, _) => vec!["worktree".into(), "add".into(), abs],
            };
            Action::Worktree { args }
        }
        (None, Some(b)) => {
            let args = if entry.create_branch {
                vec!["checkout".into(), "-b".into(), b.clone()]
            } else {
                vec!["checkout".into(), b.clone()]
            };
            Action::Checkout { args }
        }
        (None, None) => Action::None,
    }
}

/// Run an action via `git` in `project`'s root. Reports progress to `task`.
pub fn run(action: &Action, project: &Project, task: &host::Task) -> Result<(), Error> {
    let args: Vec<String> = match action {
        Action::None => return Ok(()),
        Action::Worktree { args } | Action::Checkout { args } => args.clone(),
    };
    task.report(0, None, Some(&format!("git {}", args.join(" "))));
    if task.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let out = project.run_process("git", &args, None)?;
    if out.status == Some(0) {
        Ok(())
    } else {
        let stderr = out.stderr.trim();
        Err(Error::Failed(if stderr.is_empty() {
            format!("git {} failed (status {:?})", args.join(" "), out.status)
        } else {
            stderr.to_string()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(worktree: Option<&str>, branch: Option<&str>, create: bool) -> WorkspaceEntry {
        WorkspaceEntry {
            project_path: "/p/a".into(),
            worktree_dir: worktree.map(String::from),
            branch: branch.map(String::from),
            create_branch: create,
        }
    }

    #[test]
    fn worktree_new_branch() {
        let e = entry(Some("a-ws1"), Some("feat/x"), true);
        let Action::Worktree { args } = plan(&e) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "-b", "feat/x", "/p/a-ws1"]);
    }

    #[test]
    fn worktree_existing_branch() {
        let e = entry(Some("a-ws1"), Some("main"), false);
        let Action::Worktree { args } = plan(&e) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "/p/a-ws1", "main"]);
    }

    #[test]
    fn worktree_no_branch() {
        let e = entry(Some("a-ws1"), None, false);
        let Action::Worktree { args } = plan(&e) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "/p/a-ws1"]);
    }

    #[test]
    fn worktree_absolute_dir_kept() {
        let e = entry(Some("/abs/dir"), Some("b"), true);
        let Action::Worktree { args } = plan(&e) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "-b", "b", "/abs/dir"]);
    }

    #[test]
    fn checkout_create() {
        let e = entry(None, Some("b"), true);
        let Action::Checkout { args } = plan(&e) else { panic!() };
        assert_eq!(args, vec!["checkout", "-b", "b"]);
    }

    #[test]
    fn checkout_existing() {
        let e = entry(None, Some("b"), false);
        let Action::Checkout { args } = plan(&e) else { panic!() };
        assert_eq!(args, vec!["checkout", "b"]);
    }

    #[test]
    fn no_op_when_nothing_configured() {
        let e = entry(None, None, false);
        assert!(matches!(plan(&e), Action::None));
    }

    #[test]
    fn run_invokes_git_and_succeeds_on_zero_status() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git", "project.read"]);
        _m.set_project_root(Some("/p"));
        _m.on_process("git", |args, _| {
            // echo args back so the test can inspect via process_runs
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: args.join(" "), stderr: String::new() })
        });
        let project = _m.invocation().project().expect("project");
        let task = openidea_plugin::host::begin_task("t", false);
        let e = entry(Some("a-ws1"), Some("feat/x"), true);
        let action = plan(&e);
        run(&action, &project, &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].args, vec!["worktree", "add", "-b", "feat/x", "/p/a-ws1"]);
        assert_eq!(runs[0].cwd.as_deref(), Some("/p"));
    }

    #[test]
    fn run_returns_failed_on_nonzero() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git", "project.read"]);
        _m.set_project_root(Some("/p"));
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(128), stdout: String::new(), stderr: "bad".into() })
        });
        let project = _m.invocation().project().expect("project");
        let task = openidea_plugin::host::begin_task("t", false);
        let action = plan(&entry(Some("a-ws1"), Some("feat/x"), true));
        let err = run(&action, &project, &task).unwrap_err();
        assert!(matches!(err, Error::Failed(m) if m == "bad"));
    }
}
