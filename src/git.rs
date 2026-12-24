use crate::model::WorkspaceEntry;
use openidea_plugin::{Error, host};

/// A resolved git action for one workspace entry.
pub enum Action {
    None,
    Worktree { args: Vec<String> },
    Checkout { args: Vec<String> },
}

/// Resolve an entry into an action.
///
/// `worktree_dir` is resolved by [`worktree_dir_abs`]: an absolute path, a
/// `<workspace>/<project>` pair under the plugin-owned workspaces root, or a
/// legacy bare name beside the project's parent. `~` is not supported —
/// [`run`](crate::git::run) does not invoke a shell, so git would treat
/// `~/foo` as a literal directory name rather than expanding it.
///
/// `base`, when `Some`, is the commit-ish a new branch starts from —
/// typically `origin/<default>` resolved by [`remote_default`], so the
/// worktree is built on the remote main branch rather than local HEAD.
/// `None` falls back to local HEAD (no start point passed to git).
pub fn plan(entry: &WorkspaceEntry, base: Option<&str>) -> Action {
    match (&entry.worktree_dir, &entry.branch) {
        (Some(rel), branch) => {
            let abs = worktree_dir_abs(rel, &entry.project_path);
            let args = match (branch, entry.create_branch) {
                (Some(b), true) => {
                    // `git worktree add -b <branch> <path> [<start-point>]`.
                    // With a base (origin/main) the new branch starts there;
                    // without it, from local HEAD.
                    let mut v = vec!["worktree".into(), "add".into(), "-b".into(), b.clone(), abs];
                    if let Some(base) = base {
                        v.push(base.into());
                    }
                    v
                }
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

/// Absolute path of the worktree dir.
///
/// `rel` is a workspace entry's stored dir string:
///
/// * starting with `/` → taken as an absolute path verbatim;
/// * containing `/` (e.g. `ws1/api`, the current format `<workspace>/<project>`)
///   → resolved under the plugin-owned [`workspaces_root`]
///   (`<workspaces_root>/ws1/api`), so every worktree lives under one
///   plugin-owned folder;
/// * a bare name with no `/` (e.g. `api-ws1`, the legacy format written beside
///   the project) → resolved against the project's own parent directory, so
///   pre-existing entries keep pointing where their worktree was created.
///
/// [`workspaces_root`]: crate::settings::workspaces_root
pub fn worktree_dir_abs(rel: &str, project_path: &str) -> String {
    match rel.starts_with('/') {
        true => rel.to_string(),
        false if rel.contains('/') => {
            format!("{}/{}", crate::settings::workspaces_root().trim_end_matches('/'), rel)
        }
        false => {
            let parent = project_path
                .trim_end_matches('/')
                .rsplit_once('/')
                .map(|(p, _)| p)
                .unwrap_or("");
            format!("{}/{}", parent.trim_end_matches('/'), rel)
        }
    }
}

/// Best-effort: refresh `origin` and resolve the remote's default branch as
/// `origin/<name>` (e.g. `origin/main`), so a new worktree branch starts from
/// the remote main branch rather than local HEAD.
///
/// Runs `git -C <path> fetch origin` (network; failure ignored — a repo with
/// no remote or an offline host just falls back), then `git -C <path>
/// symbolic-ref --short refs/remotes/origin/HEAD`, which prints
/// `origin/<default>`. Either step failing (no remote, unset HEAD, git error)
/// returns `None` and the caller builds the worktree from local HEAD instead.
///
/// Progress and cancellation ride the same `task` as the worktree step.
pub fn remote_default(project_path: &str, task: &host::Task) -> Option<String> {
    // Fetch is best-effort: a missing remote or an offline host is not a
    // fatal error for creating the worktree — we just start from local HEAD.
    let _ = run_args(project_path, &["fetch".into(), "origin".into()], task, true);
    let out = run_args(
        project_path,
        &["symbolic-ref".into(), "--short".into(), "refs/remotes/origin/HEAD".into()],
        task,
        true,
    )
    .ok()?;
    if out.status != Some(0) {
        return None;
    }
    let line = out.stdout.trim();
    if line.is_empty() || !line.starts_with("origin/") {
        return None;
    }
    Some(line.to_string())
}

/// Run one `git -C <project_path> <args…>` invocation, reporting it to `task`
/// unless `silent`. Returns the raw [`ProcessOutput`] so callers can read the
/// default-branch name from stdout.
fn run_args(
    project_path: &str,
    plan_args: &[String],
    task: &host::Task,
    silent: bool,
) -> Result<openidea_plugin::ProcessOutput, Error> {
    let mut args = vec!["-C".to_string(), project_path.to_string()];
    args.extend(plan_args.iter().cloned());
    if !silent {
        task.report(0, None, Some(&format!("git {}", args.join(" "))));
        if task.is_cancelled() {
            return Err(Error::Cancelled);
        }
    }
    host::run_process("git", &args, None)
}

/// Delete one entry's on-disk artifacts: `git worktree remove --force <abs>`
/// for a worktree entry (removes the whole worktree folder and its files plus
/// git's worktree metadata), then `git branch -D <branch>` when the entry
/// created its branch (create_branch). An open-mode entry has no artifacts
/// and returns `Ok(())` without running git.
///
/// A `worktree remove` whose stderr says the path is not a working tree
/// counts as success — the folder was already gone (deleted by hand, or the
/// project moved). Any other non-zero status fails so the caller keeps the
/// workspace record and lets the user retry.
///
/// `branch -D` runs only when worktree removal succeeded (or was a no-op):
/// a half-deleted entry (folder gone, branch kept) is safer than the
/// reverse.
pub fn delete(entry: &WorkspaceEntry, project_path: &str, task: &host::Task) -> Result<(), Error> {
    if let Some(rel) = &entry.worktree_dir {
        let abs = worktree_dir_abs(rel, project_path);
        let out = run_args(
            project_path,
            &["worktree".into(), "remove".into(), "--force".into(), abs],
            task,
            false,
        )?;
        if out.status != Some(0) {
            let stderr = out.stderr.trim().to_lowercase();
            let not_a_worktree = stderr.contains("not a working tree")
                || stderr.contains("is not a working tree")
                || stderr.contains("does not exist");
            if !not_a_worktree {
                let raw = out.stderr.trim();
                return Err(Error::Failed(if raw.is_empty() {
                    format!("git worktree remove failed (status {:?})", out.status)
                } else {
                    raw.to_string()
                }));
            }
        }
        if entry.create_branch {
            if let Some(b) = &entry.branch {
                let out = run_args(project_path, &["branch".into(), "-D".into(), b.clone()], task, false)?;
                if out.status != Some(0) {
                    let raw = out.stderr.trim();
                    return Err(Error::Failed(if raw.is_empty() {
                        format!("git branch -D {} failed (status {:?})", b, out.status)
                    } else {
                        raw.to_string()
                    }));
                }
            }
        }
    }
    Ok(())
}

/// Run an action via `git` with `git -C <project_path>`, so the command
/// targets the entry's own repository regardless of which project window is
/// open. `host::run_process` runs in the plugin's data directory; `-C` points
/// git at the right repo. Reports progress to `task`.
///
/// This works for any project path — including ones added via `pick_directory`
/// that are not open in the IDE and therefore have no `Project` handle. The
/// only capability checked is `process:git` (argv is not capability-gated).
pub fn run(action: &Action, project_path: &str, task: &host::Task) -> Result<(), Error> {
    let plan_args: Vec<String> = match action {
        Action::None => return Ok(()),
        Action::Worktree { args } | Action::Checkout { args } => args.clone(),
    };
    let out = run_args(project_path, &plan_args, task, false)?;
    if out.status == Some(0) {
        Ok(())
    } else {
        let stderr = out.stderr.trim();
        Err(Error::Failed(if stderr.is_empty() {
            format!("git {} failed (status {:?})", plan_args.join(" "), out.status)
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
    fn worktree_new_branch_from_head() {
        // No base: -b <branch> <dir> (starts from local HEAD).
        let e = entry(Some("a-ws1"), Some("feat/x"), true);
        let Action::Worktree { args } = plan(&e, None) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "-b", "feat/x", "/p/a-ws1"]);
    }

    #[test]
    fn worktree_new_branch_from_origin_main() {
        // Base present: -b <branch> <dir> origin/main (starts from remote main).
        let e = entry(Some("a-ws1"), Some("feat/x"), true);
        let Action::Worktree { args } = plan(&e, Some("origin/main")) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "-b", "feat/x", "/p/a-ws1", "origin/main"]);
    }

    #[test]
    fn worktree_existing_branch() {
        let e = entry(Some("a-ws1"), Some("main"), false);
        let Action::Worktree { args } = plan(&e, None) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "/p/a-ws1", "main"]);
    }

    #[test]
    fn worktree_no_branch() {
        let e = entry(Some("a-ws1"), None, false);
        let Action::Worktree { args } = plan(&e, None) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "/p/a-ws1"]);
    }

    #[test]
    fn worktree_absolute_dir_kept() {
        let e = entry(Some("/abs/dir"), Some("b"), true);
        let Action::Worktree { args } = plan(&e, None) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "-b", "b", "/abs/dir"]);
    }

    #[test]
    fn worktree_two_level_dir_under_workspaces_root() {
        // Current format `<workspace>/<project>`: resolved under the
        // plugin-owned workspaces root, independent of the project's location.
        let e = entry(Some("ws1/api"), Some("feat/x"), true);
        let Action::Worktree { args } = plan(&e, None) else { panic!() };
        let expected = format!("{}/ws1/api", crate::settings::workspaces_root());
        assert_eq!(args, vec!["worktree", "add", "-b", "feat/x", &expected]);
    }

    #[test]
    fn worktree_legacy_bare_dir_stays_beside_project() {
        // Legacy bare names (no `/`) keep resolving against the project's
        // parent, so pre-existing entries still point at their worktree.
        let e = entry(Some("api-ws1"), Some("main"), false);
        let Action::Worktree { args } = plan(&e, None) else { panic!() };
        assert_eq!(args, vec!["worktree", "add", "/p/api-ws1", "main"]);
    }

    #[test]
    fn worktree_dir_abs_two_level_and_legacy() {
        // Direct resolution: two-level under the workspaces root, bare name
        // beside the project, absolute kept verbatim.
        let root = crate::settings::workspaces_root();
        assert_eq!(worktree_dir_abs("ws1/api", "/p/a"), format!("{root}/ws1/api"));
        assert_eq!(worktree_dir_abs("a-ws1", "/p/a"), "/p/a-ws1");
        assert_eq!(worktree_dir_abs("/abs/dir", "/p/a"), "/abs/dir");
    }

    #[test]
    fn checkout_create() {
        let e = entry(None, Some("b"), true);
        let Action::Checkout { args } = plan(&e, None) else { panic!() };
        assert_eq!(args, vec!["checkout", "-b", "b"]);
    }

    #[test]
    fn checkout_existing() {
        let e = entry(None, Some("b"), false);
        let Action::Checkout { args } = plan(&e, None) else { panic!() };
        assert_eq!(args, vec!["checkout", "b"]);
    }

    #[test]
    fn no_op_when_nothing_configured() {
        let e = entry(None, None, false);
        assert!(matches!(plan(&e, None), Action::None));
    }

    #[test]
    fn run_invokes_git_with_c_flag_and_no_cwd() {
        // host::run_process runs in the plugin data dir (cwd=None); `-C` points
        // git at the entry's repo. The mock records cwd as None and args as
        // ["-C", project_path, ...plan_args].
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: args.join(" "), stderr: String::new() })
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = entry(Some("a-ws1"), Some("feat/x"), true);
        let action = plan(&e, None);
        run(&action, "/p/a", &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].program, "git");
        assert_eq!(runs[0].args, vec!["-C", "/p/a", "worktree", "add", "-b", "feat/x", "/p/a-ws1"]);
        assert_eq!(runs[0].cwd, None, "host::run_process has no cwd");
    }

    #[test]
    fn run_returns_failed_on_nonzero() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(128), stdout: String::new(), stderr: "bad".into() })
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let action = plan(&entry(Some("a-ws1"), Some("feat/x"), true), None);
        let err = run(&action, "/p/a", &task).unwrap_err();
        assert!(matches!(err, Error::Failed(m) if m == "bad"));
    }

    #[test]
    fn run_for_pick_added_path_not_open_in_ide() {
        // The whole point of the -C rewrite: a project path with no Project
        // handle (not open in the IDE) still runs git correctly. The mock has
        // no project root set; run only needs process:git.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: args.join(" "), stderr: String::new() })
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = entry(Some("api-ws1"), None, false);
        let action = plan(&e, None);
        run(&action, "/Users/x/manual/api", &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs[0].args[0..2], vec!["-C".to_string(), "/Users/x/manual/api".to_string()]);
    }

    #[test]
    fn remote_default_runs_fetch_then_symbolic_ref() {
        // fetch (status 0) then symbolic-ref prints "origin/main".
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("fetch") {
                Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
            } else if joined.contains("symbolic-ref") {
                Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: "origin/main\n".into(), stderr: String::new() })
            } else {
                panic!("unexpected git call: {joined}")
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        assert_eq!(remote_default("/p/a", &task), Some("origin/main".to_string()));
        let calls = _m.process_runs();
        // fetch then symbolic-ref, in that order.
        let fetch = calls.iter().position(|c| c.args.contains(&"fetch".to_string())).unwrap();
        let symref = calls.iter().position(|c| c.args.contains(&"symbolic-ref".to_string())).unwrap();
        assert!(fetch < symref);
        assert_eq!(calls[fetch].args[0..2], vec!["-C".to_string(), "/p/a".to_string()]);
    }

    #[test]
    fn remote_default_falls_back_when_all_git_fails() {
        // fetch fails (no remote) and symbolic-ref errors → None.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(1), stdout: String::new(), stderr: "no remote".into() })
        });
        let task = openidea_plugin::host::begin_task("t", false);
        assert_eq!(remote_default("/p/a", &task), None);
    }

    #[test]
    fn remote_default_rejects_non_origin_output() {
        // symbolic-ref returning `main` (not `origin/main`) → None, so callers
        // never pass a local branch name as an origin start point.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: if joined.contains("symbolic-ref") { "main\n".into() } else { String::new() },
                stderr: String::new(),
            })
        });
        let task = openidea_plugin::host::begin_task("t", false);
        assert_eq!(remote_default("/p/a", &task), None);
    }

    fn delete_entry(worktree: Option<&str>, branch: Option<&str>, create: bool) -> WorkspaceEntry {
        WorkspaceEntry {
            project_path: "/p/a".into(),
            worktree_dir: worktree.map(String::from),
            branch: branch.map(String::from),
            create_branch: create,
        }
    }

    fn ok_git(joined: &str) -> openidea_plugin::ProcessOutput {
        let _ = joined;
        openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() }
    }

    #[test]
    fn delete_worktree_entry_runs_remove_then_branch_d() {
        // Worktree entry with a created branch: worktree remove --force, then
        // branch -D, both via -C against the entry's repo.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| Ok(ok_git(&args.join(" "))));
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("a-ws1"), Some("feat/x"), true);
        delete(&e, "/p/a", &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].args, vec!["-C", "/p/a", "worktree", "remove", "--force", "/p/a-ws1"]);
        assert_eq!(runs[1].args, vec!["-C", "/p/a", "branch", "-D", "feat/x"]);
    }

    #[test]
    fn delete_open_entry_runs_nothing() {
        // Open mode: no worktree, no artifacts — delete is a no-op.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| Ok(ok_git(&args.join(" "))));
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(None, None, false);
        delete(&e, "/p/a", &task).unwrap();
        assert!(_m.process_runs().is_empty());
    }

    #[test]
    fn delete_worktree_without_created_branch_skips_branch_d() {
        // create_branch=false (checked out an existing branch): the branch is
        // not ours to delete — only worktree remove runs.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| Ok(ok_git(&args.join(" "))));
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("a-ws1"), Some("main"), false);
        delete(&e, "/p/a", &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 1);
        assert!(runs[0].args.contains(&"remove".to_string()));
        assert!(!runs.iter().any(|r| r.args.contains(&"branch".to_string())));
    }

    #[test]
    fn delete_missing_worktree_counts_as_success() {
        // "is not a working tree" / "does not exist" stderr: the folder is
        // already gone — success, and the branch (created with -b) still gets
        // deleted.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("worktree remove") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(128),
                    stdout: String::new(),
                    stderr: "fatal: '/p/a-ws1' does not exist".into(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("a-ws1"), Some("feat/x"), true);
        delete(&e, "/p/a", &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 2, "branch -D still ran after the tolerated removal");
    }

    #[test]
    fn delete_real_git_failure_stops_and_reports() {
        // A genuine failure (dirty worktree, permission error) is an error and
        // must not delete the branch.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("worktree remove") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "fatal: permission denied".into(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("a-ws1"), Some("feat/x"), true);
        let err = delete(&e, "/p/a", &task).unwrap_err();
        assert!(matches!(err, Error::Failed(m) if m.contains("permission denied")));
        assert!(!_m.process_runs().iter().any(|r| r.args.contains(&"branch".to_string())));
    }
}
