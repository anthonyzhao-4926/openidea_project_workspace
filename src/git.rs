use crate::model::WorkspaceEntry;
use crate::workspace_file;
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

/// Recover the original project path and checked-out branch of a worktree
/// directory from `git worktree list --porcelain`.
///
/// Used when rebuilding a workspace record from its on-disk manifest (which
/// only contains project paths). The manifest path alone does not tell us
/// which source repository a worktree belongs to or which branch it is on.
/// Returns `None` when git cannot be queried, the output cannot be parsed, or
/// `worktree_abs` is the main working tree rather than a linked worktree.
pub fn recover_worktree_origin(worktree_abs: &str) -> Option<(String, Option<String>)> {
    let args = vec![
        "-C".to_string(),
        worktree_abs.to_string(),
        "worktree".to_string(),
        "list".to_string(),
        "--porcelain".to_string(),
    ];
    let out = host::run_process("git", &args, None).ok()?;
    if out.status != Some(0) {
        return None;
    }
    parse_worktree_origin(&out.stdout, worktree_abs)
}

fn parse_worktree_origin(stdout: &str, worktree_abs: &str) -> Option<(String, Option<String>)> {
    let normalized = stdout.replace("\r\n", "\n");
    let target = worktree_abs.trim_end_matches('/');
    let blocks: Vec<&str> = normalized.split("\n\n").filter(|b| !b.trim().is_empty()).collect();
    let first = *blocks.first()?;
    let project_path = first
        .lines()
        .find_map(|line| line.strip_prefix("worktree "))
        .map(|p| p.trim().trim_end_matches('/'))
        .filter(|p| !p.is_empty())?;
    if project_path == target {
        return None;
    }
    let mut branch = None;
    for block in blocks.iter().skip(1) {
        let path = block
            .lines()
            .find_map(|line| line.strip_prefix("worktree "))
            .map(|p| p.trim().trim_end_matches('/'));
        if path == Some(target) {
            branch = block
                .lines()
                .find_map(|line| line.strip_prefix("branch "))
                .and_then(|b| b.trim().strip_prefix("refs/heads/"))
                .map(str::to_string);
            break;
        }
    }
    Some((project_path.to_string(), branch))
}

/// Absolute path of the worktree the plugin creates for `project_path` in
/// `workspace_folder`: `<workspaces_root>/<workspace_folder>/<project_folder>`.
/// Both segments are validated and the result is checked to stay under the
/// workspaces root before any filesystem or Git operation.
pub fn owned_worktree_abs(workspace_folder: &str, project_path: &str) -> Result<String, Error> {
    let ws = workspace_file::safe_segment(workspace_folder, "workspace folder")?;
    let project = workspace_file::project_folder(project_path)?;
    let root = crate::settings::workspaces_root();
    let abs = format!("{}/{}/{}", root.trim_end_matches('/'), ws, project);
    if !workspace_file::is_within(&root, &abs) {
        return Err(Error::Invalid(format!("worktree path escapes the workspaces root: {abs}")));
    }
    Ok(abs)
}

/// Resolve a *recorded* `worktree_dir` only when it is exactly the worktree
/// owned by `workspace_folder` for `project_path`. Anything else (an absolute
/// path, a traversal attempt, or a worktree belonging to another workspace)
/// is refused before Git touches it.
pub fn recorded_worktree_abs(
    rel: &str,
    project_path: &str,
    workspace_folder: &str,
) -> Result<String, Error> {
    let ws = workspace_file::safe_segment(workspace_folder, "workspace folder")?;
    let project = workspace_file::project_folder(project_path)?;
    let expected_rel = format!("{ws}/{project}");
    if rel != expected_rel {
        return Err(Error::Invalid(format!(
            "refusing worktree '{rel}' that is not owned by workspace '{ws}'"
        )));
    }
    owned_worktree_abs(&ws, project_path)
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

/// A worktree that would lose local files if force-removed, with the
/// `git status --porcelain` lines describing them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirtyWorktree {
    pub abs: String,
    pub entries: Vec<String>,
}

impl DirtyWorktree {
    /// The affected paths, capped at `max` entries plus a total count.
    pub fn lines(&self, max: usize) -> Vec<String> {
        let total = self.entries.len();
        let mut lines: Vec<String> = self
            .entries
            .iter()
            .take(max)
            .map(|line| line.trim().to_string())
            .collect();
        if total > max {
            lines.push(format!("… ({} files total)", total));
        }
        lines
    }

    pub fn summary(&self, max: usize) -> String {
        self.lines(max).join("; ")
    }
}

/// Maximum number of unique commits listed for one branch in confirmations
/// and error messages. `truncated` records that more commits exist.
const MAX_UNIQUE_BRANCH_COMMITS: usize = 10;

/// A plugin-created branch with commits that are not reachable from any other
/// retained ref (branch, remote-tracking branch, tag or stash). Deleting the
/// branch would leave those commits unreachable, so callers must list them and
/// get explicit confirmation before removing the branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchWithUniqueCommits {
    pub branch: String,
    pub commits: Vec<String>,
    pub truncated: bool,
}

impl BranchWithUniqueCommits {
    /// Commit lines (short hash + subject), ending with a truncation marker
    /// when more commits exist than were returned.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = self.commits.clone();
        if self.truncated {
            lines.push("… (more commits)".to_string());
        }
        lines
    }

    pub fn summary(&self) -> String {
        self.lines().join("; ")
    }
}

/// Commits reachable only from a worktree's detached HEAD (not from any
/// retained branch, remote-tracking branch, tag or stash). Removing the
/// worktree deletes its HEAD/reflog, so callers must list these commits and
/// get explicit confirmation, or keep the worktree in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedHeadWithUniqueCommits {
    pub commits: Vec<String>,
    pub truncated: bool,
}

impl DetachedHeadWithUniqueCommits {
    pub fn lines(&self) -> Vec<String> {
        let mut lines = self.commits.clone();
        if self.truncated {
            lines.push("… (more commits)".to_string());
        }
        lines
    }

    pub fn summary(&self) -> String {
        self.lines().join("; ")
    }
}

/// Check whether deleting `branch` would make commits unreachable. Runs
/// `git rev-list --oneline` for the branch excluding itself and every branch
/// in `branches_being_deleted`, so commits still reachable from any retained
/// branch, remote-tracking branch, tag or stash do not count. Retained refs
/// are enumerated explicitly with `git for-each-ref` rather than `--all`:
/// `--all` also walks a linked worktree's HEAD, which would make the branch
/// checked out in the worktree being removed look "reachable" from itself.
/// Returns `Ok(None)` when the branch is already missing or has no unique
/// commits, `Ok(Some(..))` when deleting it would hide commits, and `Err`
/// when Git cannot be queried — callers must keep the branch/worktree in
/// place on error.
pub fn inspect_branch_unique_commits(
    project_path: &str,
    branch: &str,
    branches_being_deleted: &[String],
    task: &host::Task,
) -> Result<Option<BranchWithUniqueCommits>, Error> {
    let refname = format!("refs/heads/{branch}");
    let exists = run_args(
        project_path,
        &[
            "rev-parse".into(),
            "--verify".into(),
            "--quiet".into(),
            refname.clone(),
        ],
        task,
        true,
    )?;
    match exists.status {
        Some(0) => {}
        Some(1) => return Ok(None),
        other => {
            let stderr = exists.stderr.trim();
            return Err(Error::Failed(format!(
                "cannot inspect branch '{branch}' before removal; left its worktree and branch in place: {}",
                if stderr.is_empty() {
                    format!("git rev-parse failed (status {other:?})")
                } else {
                    stderr.to_string()
                }
            )));
        }
    }
    let refs_out = run_args(
        project_path,
        &["for-each-ref".into(), "--format=%(refname)".into()],
        task,
        true,
    )?;
    if refs_out.status != Some(0) {
        let stderr = refs_out.stderr.trim();
        return Err(Error::Failed(format!(
            "cannot inspect refs before removing branch '{branch}'; left its worktree and branch in place: {}",
            if stderr.is_empty() {
                format!("git for-each-ref failed (status {:?})", refs_out.status)
            } else {
                stderr.to_string()
            }
        )));
    }
    let mut excluded: std::collections::HashSet<String> = branches_being_deleted
        .iter()
        .map(|b| format!("refs/heads/{b}"))
        .collect();
    excluded.insert(format!("refs/heads/{branch}"));
    let retained_refs: Vec<String> = refs_out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !excluded.contains(*l))
        .map(str::to_string)
        .collect();
    let mut args: Vec<String> = vec![
        "rev-list".into(),
        "--oneline".into(),
        format!("--max-count={}", MAX_UNIQUE_BRANCH_COMMITS + 1),
        refname,
    ];
    if !retained_refs.is_empty() {
        args.push("--not".into());
        args.extend(retained_refs);
    }
    let out = run_args(project_path, &args, task, true)?;
    if out.status != Some(0) {
        let stderr = out.stderr.trim();
        return Err(Error::Failed(format!(
            "cannot inspect commits of branch '{branch}' before removal; left its worktree and branch in place: {}",
            if stderr.is_empty() {
                format!("git rev-list failed (status {:?})", out.status)
            } else {
                stderr.to_string()
            }
        )));
    }
    let lines: Vec<String> = out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if lines.is_empty() {
        return Ok(None);
    }
    let truncated = lines.len() > MAX_UNIQUE_BRANCH_COMMITS;
    let commits = lines.into_iter().take(MAX_UNIQUE_BRANCH_COMMITS).collect();
    Ok(Some(BranchWithUniqueCommits { branch: branch.to_string(), commits, truncated }))
}

/// Check whether a worktree's detached HEAD has commits not reachable from
/// any retained ref (other local branches, remote-tracking refs, tags,
/// stashes; refs of branches being deleted in the same operation are not
/// retained). `Ok(None)` means the worktree is attached to a branch, has no
/// HEAD commit, is missing, or has no unique commits. `Err` means inspection
/// failed and callers must keep the worktree in place.
pub fn inspect_detached_head_unique_commits(
    entry: &WorkspaceEntry,
    project_path: &str,
    workspace_folder: &str,
    branches_being_deleted: &[String],
    task: &host::Task,
) -> Result<Option<DetachedHeadWithUniqueCommits>, Error> {
    let Some(rel) = &entry.worktree_dir else {
        return Ok(None);
    };
    let abs = recorded_worktree_abs(rel, project_path, workspace_folder)?;
    detached_head_unique_commits(&abs, project_path, branches_being_deleted, task)
}

fn detached_head_unique_commits(
    worktree_abs: &str,
    project_path: &str,
    branches_being_deleted: &[String],
    task: &host::Task,
) -> Result<Option<DetachedHeadWithUniqueCommits>, Error> {
    let sym = run_args(
        worktree_abs,
        &["symbolic-ref".into(), "-q".into(), "--short".into(), "HEAD".into()],
        task,
        true,
    )?;
    match sym.status {
        Some(0) => return Ok(None),
        Some(1) => {}
        other => {
            let stderr = sym.stderr.trim();
            let lower = stderr.to_lowercase();
            if lower.contains("cannot change to")
                || lower.contains("no such file or directory")
                || lower.contains("does not exist")
            {
                return Ok(None);
            }
            return Err(Error::Failed(format!(
                "cannot inspect HEAD of worktree '{worktree_abs}' before removal; left it in place: {}",
                if stderr.is_empty() {
                    format!("git symbolic-ref failed (status {other:?})")
                } else {
                    stderr.to_string()
                }
            )));
        }
    }
    let head = run_args(
        worktree_abs,
        &[
            "rev-parse".into(),
            "--verify".into(),
            "--quiet".into(),
            "HEAD".into(),
        ],
        task,
        true,
    )?;
    match head.status {
        Some(0) => {}
        Some(1) => return Ok(None),
        other => {
            let stderr = head.stderr.trim();
            let lower = stderr.to_lowercase();
            if lower.contains("cannot change to")
                || lower.contains("no such file or directory")
                || lower.contains("does not exist")
            {
                return Ok(None);
            }
            return Err(Error::Failed(format!(
                "cannot inspect detached HEAD of worktree '{worktree_abs}' before removal; left it in place: {}",
                if stderr.is_empty() {
                    format!("git rev-parse failed (status {other:?})")
                } else {
                    stderr.to_string()
                }
            )));
        }
    }
    let refs_out = run_args(
        project_path,
        &["for-each-ref".into(), "--format=%(refname)".into()],
        task,
        true,
    )?;
    if refs_out.status != Some(0) {
        let stderr = refs_out.stderr.trim();
        return Err(Error::Failed(format!(
            "cannot inspect refs before removing detached HEAD in worktree '{worktree_abs}'; left it in place: {}",
            if stderr.is_empty() {
                format!("git for-each-ref failed (status {:?})", refs_out.status)
            } else {
                stderr.to_string()
            }
        )));
    }
    let excluded: std::collections::HashSet<String> = branches_being_deleted
        .iter()
        .map(|b| format!("refs/heads/{b}"))
        .collect();
    let retained_refs: Vec<String> = refs_out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !excluded.contains(*l))
        .map(str::to_string)
        .collect();
    let mut args: Vec<String> = vec![
        "rev-list".into(),
        "--oneline".into(),
        format!("--max-count={}", MAX_UNIQUE_BRANCH_COMMITS + 1),
        "HEAD".into(),
    ];
    if !retained_refs.is_empty() {
        args.push("--not".into());
        args.extend(retained_refs);
    }
    let out = run_args(worktree_abs, &args, task, true)?;
    if out.status != Some(0) {
        let stderr = out.stderr.trim();
        return Err(Error::Failed(format!(
            "cannot inspect commits of detached HEAD in worktree '{worktree_abs}' before removal; left it in place: {}",
            if stderr.is_empty() {
                format!("git rev-list failed (status {:?})", out.status)
            } else {
                stderr.to_string()
            }
        )));
    }
    let lines: Vec<String> = out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if lines.is_empty() {
        return Ok(None);
    }
    let truncated = lines.len() > MAX_UNIQUE_BRANCH_COMMITS;
    let commits = lines.into_iter().take(MAX_UNIQUE_BRANCH_COMMITS).collect();
    Ok(Some(DetachedHeadWithUniqueCommits { commits, truncated }))
}

/// Inspect one entry's worktree for uncommitted changes, untracked files, or
/// Git-ignored local files. Returns `None` for an open-mode entry, a clean
/// worktree, or a missing worktree directory; `Err` when ownership or status
/// cannot be verified.
pub fn inspect_dirty(
    entry: &WorkspaceEntry,
    project_path: &str,
    workspace_folder: &str,
    task: &host::Task,
) -> Result<Option<DirtyWorktree>, Error> {
    let Some(rel) = &entry.worktree_dir else {
        return Ok(None);
    };
    let abs = recorded_worktree_abs(rel, project_path, workspace_folder)?;
    ensure_no_initialized_submodules(&abs, task)?;
    dirty_worktree_at(&abs, task)
}

/// Delete one entry's on-disk artifacts: first verify the worktree has no
/// uncommitted changes, untracked files, or ignored local files (unless the
/// user explicitly confirmed `force`), and that a created branch has no
/// commits that would become unreachable when deleted (unless confirmed
/// `force`), then `git worktree remove --force <abs>` for a worktree entry
/// (removes the worktree folder plus git's worktree metadata), then `git
/// branch -D <branch>` when the entry created its branch (create_branch). An
/// open-mode entry has no artifacts and returns `Ok(())` without running git.
///
/// The recorded worktree must be the exact path owned by
/// `workspace_folder` for `project_path`; any other recorded path is refused
/// without running Git.
///
/// A `worktree remove` whose stderr says the path is not a working tree
/// counts as success — the folder was already gone (deleted by hand, or the
/// project moved). Any other non-zero status fails so the caller keeps the
/// workspace record and lets the user retry.
///
/// `branch -D` runs only when worktree removal succeeded (or was a no-op):
/// a half-deleted entry (folder gone, branch kept) is safer than the
/// reverse. If `-D` reports the branch is still checked out in another
/// worktree, that worktree is left in place and the error reports where it
/// is. The main working tree is never removed.
#[cfg(test)]
pub fn delete(
    entry: &WorkspaceEntry,
    project_path: &str,
    workspace_folder: &str,
    task: &host::Task,
) -> Result<(), Error> {
    delete_with_force(entry, project_path, workspace_folder, false, task)
}

/// [`delete`] with an explicit `force` flag. Callers must only pass `force =
/// true` after showing the user the dirty paths returned by [`inspect_dirty`]
/// and receiving explicit confirmation.
pub fn delete_with_force(
    entry: &WorkspaceEntry,
    project_path: &str,
    workspace_folder: &str,
    force: bool,
    task: &host::Task,
) -> Result<(), Error> {
    if let Some(rel) = &entry.worktree_dir {
        let abs = recorded_worktree_abs(rel, project_path, workspace_folder)?;
        // Conservative submodule guard: never remove a worktree containing
        // initialized submodules, because their own ignored/untracked files
        // are not visible from the top-level status check. Refuse even when
        // `force` is set so no local files inside a submodule are lost.
        ensure_no_initialized_submodules(&abs, task)?;
        if !force {
            if let Some(dirty) = dirty_worktree_at(&abs, task)? {
                return Err(Error::Failed(format!(
                    "worktree '{abs}' has uncommitted changes, untracked files, or ignored local files ({}); left it in place. Commit, stash, remove or relocate those files first.",
                    dirty.summary(5)
                )));
            }
            if entry.create_branch {
                if let Some(b) = &entry.branch {
                    if let Some(unique) =
                        inspect_branch_unique_commits(project_path, b, &[b.clone()], task)?
                    {
                        return Err(Error::Failed(format!(
                            "branch '{b}' has commits not reachable from any other branch or tag ({}); left its worktree and branch in place. Push, merge or remove the branch manually first.",
                            unique.summary()
                        )));
                    }
                }
            }
            let deleted_branches: Vec<String> = if entry.create_branch {
                entry.branch.iter().cloned().collect()
            } else {
                Vec::new()
            };
            if let Some(unique) = inspect_detached_head_unique_commits(
                entry,
                project_path,
                workspace_folder,
                &deleted_branches,
                task,
            )? {
                return Err(Error::Failed(format!(
                    "worktree '{abs}' is on a detached HEAD with commits not reachable from any other branch or tag ({}); left it in place. Create a branch to keep them, or remove it manually first.",
                    unique.summary()
                )));
            }
        }
        remove_worktree(project_path, &abs, task)?;
        if entry.create_branch {
            if let Some(b) = &entry.branch {
                delete_created_branch(project_path, b, task)?;
            }
        }
    }
    Ok(())
}

/// Refuse to clean a worktree that contains any initialized Git submodule.
/// The top-level `git status --ignored` does not descend into submodules, so
/// their local files cannot be reported safely; callers keep the worktree in
/// place and ask the user to handle it manually. A missing worktree directory
/// is tolerated so cleanup of an already-removed worktree still works.
fn ensure_no_initialized_submodules(abs: &str, task: &host::Task) -> Result<(), Error> {
    let out = run_args(
        abs,
        &["submodule".into(), "status".into(), "--recursive".into()],
        task,
        true,
    )?;
    if out.status == Some(0) {
        let submodules = parse_initialized_submodules(&out.stdout);
        if submodules.is_empty() {
            return Ok(());
        }
        return Err(Error::Failed(format!(
            "worktree '{abs}' contains initialized submodule(s) ({}); left it in place. Clean up or remove the worktree manually in Git first.",
            submodules.join(", ")
        )));
    }
    let stderr = out.stderr.trim();
    let lower = stderr.to_lowercase();
    if lower.contains("cannot change to")
        || lower.contains("no such file or directory")
        || lower.contains("does not exist")
    {
        return Ok(());
    }
    Err(Error::Failed(format!(
        "cannot inspect submodules of worktree '{abs}' before removal; left it in place: {}",
        if stderr.is_empty() {
            format!("git submodule status failed (status {:?})", out.status)
        } else {
            stderr.to_string()
        }
    )))
}

/// Parse `git submodule status --recursive` output and return the relative
/// paths of initialized submodules (`-` marks an uninitialized submodule).
fn parse_initialized_submodules(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|raw| {
            let line = raw.trim_end_matches(['\r', '\n']);
            if line.trim().is_empty() {
                return None;
            }
            let status = line.as_bytes()[0] as char;
            if status == '-' {
                return None;
            }
            let rest = &line[1..];
            let (sha, after) = rest.split_once(' ')?;
            if sha.is_empty() {
                return None;
            }
            let mut path_part = after.trim_start();
            if path_part.ends_with(')') {
                if let Some((path, _)) = path_part.rsplit_once(" (") {
                    path_part = path;
                }
            }
            let path = path_part.trim_end();
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

/// Inspect a worktree for uncommitted changes, untracked files, or Git-ignored
/// local files. Ignored files are included because `worktree remove --force`
/// would delete them too (for example local `.env` files). A missing worktree
/// directory is tolerated so cleanup of an already-removed worktree still
/// works.
fn dirty_worktree_at(abs: &str, task: &host::Task) -> Result<Option<DirtyWorktree>, Error> {
    let out = run_args(
        abs,
        &[
            "status".into(),
            "--porcelain".into(),
            "--untracked-files=normal".into(),
            "--ignored=traditional".into(),
        ],
        task,
        true,
    )?;
    if out.status == Some(0) {
        let entries: Vec<String> = out
            .stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect();
        if entries.is_empty() {
            return Ok(None);
        }
        return Ok(Some(DirtyWorktree { abs: abs.to_string(), entries }));
    }
    let stderr = out.stderr.trim();
    let lower = stderr.to_lowercase();
    if lower.contains("cannot change to")
        || lower.contains("no such file or directory")
        || lower.contains("does not exist")
    {
        return Ok(None);
    }
    Err(Error::Failed(format!(
        "cannot inspect worktree '{abs}' before removal; left it in place: {}",
        if stderr.is_empty() { format!("git status failed (status {:?})", out.status) } else { stderr.to_string() }
    )))
}

/// `git worktree remove --force <path>`. Missing / not-a-worktree is success.
fn remove_worktree(project_path: &str, abs: &str, task: &host::Task) -> Result<(), Error> {
    let out = run_args(
        project_path,
        &["worktree".into(), "remove".into(), "--force".into(), abs.into()],
        task,
        false,
    )?;
    if out.status == Some(0) {
        return Ok(());
    }
    let stderr = out.stderr.trim().to_lowercase();
    let not_a_worktree = stderr.contains("not a working tree")
        || stderr.contains("is not a working tree")
        || stderr.contains("does not exist");
    if not_a_worktree {
        return Ok(());
    }
    let raw = out.stderr.trim();
    Err(Error::Failed(if raw.is_empty() {
        format!("git worktree remove failed (status {:?})", out.status)
    } else {
        raw.to_string()
    }))
}

/// True when git reports the branch is already gone, so deleting it is a
/// no-op success (the removal must stay idempotent: a workspace entry can be
/// removed even if its branch was deleted by hand earlier).
fn branch_missing(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("not found") || lower.contains("no such branch") || lower.contains("does not exist")
}

/// `git branch -D <branch>`. A missing branch counts as success. When git
/// refuses because another linked worktree still holds the branch, leave
/// that worktree in place (it is not necessarily owned by this workspace)
/// and report why the branch could not be removed.
fn delete_created_branch(project_path: &str, branch: &str, task: &host::Task) -> Result<(), Error> {
    let out = run_args(project_path, &["branch".into(), "-D".into(), branch.into()], task, false)?;
    if out.status == Some(0) {
        return Ok(());
    }
    let raw = out.stderr.trim();
    if branch_missing(raw) {
        return Ok(());
    }
    if raw.to_lowercase().contains("used by worktree") {
        let actual = linked_worktree_for_branch(project_path, branch, task)?;
        let detail = actual.map(|p| format!(" at {p}")).unwrap_or_default();
        return Err(Error::Failed(format!(
            "branch '{branch}' is checked out in another worktree{detail}; left that worktree in place. Remove it or switch its branch, then retry."
        )));
    }
    Err(Error::Failed(if raw.is_empty() {
        format!("git branch -D {branch} failed (status {:?})", out.status)
    } else {
        raw.to_string()
    }))
}

/// Path of the linked worktree that currently has `branch` checked out.
/// The first `git worktree list --porcelain` record is the main tree and is
/// ignored so a delete never removes the original project.
fn linked_worktree_for_branch(project_path: &str, branch: &str, task: &host::Task) -> Result<Option<String>, Error> {
    let out = run_args(project_path, &["worktree".into(), "list".into(), "--porcelain".into()], task, true)?;
    if out.status != Some(0) {
        return Ok(None);
    }
    Ok(parse_linked_worktree_for_branch(&out.stdout, branch))
}

fn parse_linked_worktree_for_branch(stdout: &str, branch: &str) -> Option<String> {
    let want = format!("refs/heads/{branch}");
    let mut blocks = stdout.split("\n\n");
    let _main = blocks.next();
    for block in blocks {
        let mut path = None;
        let mut held = None;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p.to_string());
            } else if let Some(b) = line.strip_prefix("branch ") {
                held = Some(b);
            }
        }
        if held == Some(want.as_str()) {
            return path;
        }
    }
    None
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
        _m.on_process("git", move |args, _| {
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

    fn owned_ws_a() -> String {
        format!("{}/ws/a", crate::settings::workspaces_root())
    }

    #[test]
    fn delete_worktree_entry_runs_remove_then_branch_d() {
        // Worktree entry with a created branch: worktree remove --force, then
        // branch -D, both via -C against the entry's repo.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("for-each-ref") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "refs/heads/main\n".into(),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        delete(&e, "/p/a", "ws", &task).unwrap();
        let runs = _m.process_runs();
        let owned = owned_ws_a();
        assert_eq!(runs.len(), 8);
        assert_eq!(runs[0].args, vec!["-C", &owned, "submodule", "status", "--recursive"]);
        assert_eq!(
            runs[1].args,
            vec!["-C", &owned, "status", "--porcelain", "--untracked-files=normal", "--ignored=traditional"]
        );
        assert_eq!(
            runs[2].args,
            vec!["-C", "/p/a", "rev-parse", "--verify", "--quiet", "refs/heads/feat/x"]
        );
        assert_eq!(
            runs[3].args,
            vec!["-C", "/p/a", "for-each-ref", "--format=%(refname)"]
        );
        assert_eq!(
            runs[4].args,
            vec![
                "-C",
                "/p/a",
                "rev-list",
                "--oneline",
                "--max-count=11",
                "refs/heads/feat/x",
                "--not",
                "refs/heads/main"
            ]
        );
        assert_eq!(
            runs[5].args,
            vec!["-C", &owned, "symbolic-ref", "-q", "--short", "HEAD"]
        );
        assert_eq!(runs[6].args, vec!["-C", "/p/a", "worktree", "remove", "--force", &owned]);
        assert_eq!(runs[7].args, vec!["-C", "/p/a", "branch", "-D", "feat/x"]);
    }

    #[test]
    fn delete_open_entry_runs_nothing() {
        // Open mode: no worktree, no artifacts — delete is a no-op.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| Ok(ok_git(&args.join(" "))));
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(None, None, false);
        delete(&e, "/p/a", "ws", &task).unwrap();
        assert!(_m.process_runs().is_empty());
    }

    #[test]
    fn delete_worktree_without_created_branch_skips_branch_d() {
        // create_branch=false (checked out an existing branch): the branch is
        // not ours to delete — only worktree remove runs.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| Ok(ok_git(&args.join(" "))));
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("main"), false);
        delete(&e, "/p/a", "ws", &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 4, "submodule guard, status check, HEAD check then worktree remove");
        assert!(runs.iter().any(|r| r.args.contains(&"remove".to_string())));
        assert!(!runs.iter().any(|r| r.args.contains(&"branch".to_string())));
    }

    #[test]
    fn delete_missing_worktree_counts_as_success() {
        // "is not a working tree" / "does not exist" stderr: the folder is
        // already gone — success, and the branch (created with -b) still gets
        // deleted.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        let owned = owned_ws_a();
        _m.on_process("git", move |args, _| {
            let joined = args.join(" ");
            if joined.contains("worktree remove") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(128),
                    stdout: String::new(),
                    stderr: format!("fatal: '{owned}' does not exist"),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        delete(&e, "/p/a", "ws", &task).unwrap();
        let runs = _m.process_runs();
        assert_eq!(
            runs.len(),
            8,
            "submodule guard, status check, branch safety check, HEAD check, tolerated removal, then branch -D"
        );
        assert!(runs.iter().any(|r| r.args.contains(&"branch".to_string())));
    }

    #[test]
    fn inspect_branch_unique_commits_lists_commits_and_excludes_deleted_branches() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("rev-parse") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "0123456789abcdef\n".into(),
                    stderr: String::new(),
                })
            } else if joined.contains("for-each-ref") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "refs/heads/main\nrefs/heads/feat/x\nrefs/heads/feat/y\nrefs/remotes/origin/main\n"
                        .into(),
                    stderr: String::new(),
                })
            } else if joined.contains("rev-list") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 first commit\ndef5678 second commit\n".into(),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let unique = inspect_branch_unique_commits(
            "/p/a",
            "feat/x",
            &["feat/y".to_string(), "feat/x".to_string()],
            &task,
        )
        .unwrap()
        .unwrap();
        assert_eq!(unique.branch, "feat/x");
        assert_eq!(unique.commits, vec!["abc1234 first commit", "def5678 second commit"]);
        assert!(!unique.truncated);
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 3);
        assert_eq!(
            runs[2].args,
            vec![
                "-C",
                "/p/a",
                "rev-list",
                "--oneline",
                "--max-count=11",
                "refs/heads/feat/x",
                "--not",
                "refs/heads/main",
                "refs/remotes/origin/main"
            ],
            "deleted branches are excluded and retained refs are passed explicitly (no --all)"
        );
        assert!(!runs[2].args.iter().any(|a| a == "--all"));
    }

    #[test]
    fn inspect_branch_unique_commits_truncates_long_lists() {
        let stdout: String = (1..=11).map(|i| format!("c{i:06} subject {i}\n")).collect();
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", move |args, _| {
            let joined = args.join(" ");
            if joined.contains("rev-list") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: stdout.clone(),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let unique = inspect_branch_unique_commits("/p/a", "feat/x", &[], &task).unwrap().unwrap();
        assert_eq!(unique.commits.len(), 10);
        assert!(unique.truncated);
        assert_eq!(unique.lines().last().map(String::as_str), Some("… (more commits)"));
    }

    #[test]
    fn inspect_branch_unique_commits_treats_missing_branch_as_safe() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: String::new(),
            })
        });
        let task = openidea_plugin::host::begin_task("t", false);
        assert_eq!(
            inspect_branch_unique_commits("/p/a", "gone", &[], &task).unwrap(),
            None
        );
        assert_eq!(_m.process_runs().len(), 1, "no rev-list runs for a missing branch");
    }

    #[test]
    fn inspect_branch_unique_commits_errors_when_git_fails() {
        for fail_on in ["rev-parse", "for-each-ref", "rev-list"] {
            let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
            _m.on_process("git", move |args, _| {
                let joined = args.join(" ");
                if joined.contains(fail_on) {
                    Ok(openidea_plugin::ProcessOutput {
                        status: Some(128),
                        stdout: String::new(),
                        stderr: "fatal: repository corrupt".into(),
                    })
                } else {
                    Ok(ok_git(&joined))
                }
            });
            let task = openidea_plugin::host::begin_task("t", false);
            let err = inspect_branch_unique_commits("/p/a", "feat/x", &[], &task).unwrap_err();
            assert!(
                matches!(&err, Error::Failed(m) if m.contains("cannot inspect") && m.contains("feat/x")),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn inspect_detached_head_unique_commits_lists_commits_from_head() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("symbolic-ref") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            } else if joined.contains("rev-parse") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "0123456789abcdef\n".into(),
                    stderr: String::new(),
                })
            } else if joined.contains("for-each-ref") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "refs/heads/main\nrefs/heads/feat/x\nrefs/tags/v1\n".into(),
                    stderr: String::new(),
                })
            } else if joined.contains("rev-list") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 detached work\ndef5678 follow-up\n".into(),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let heads = inspect_detached_head_unique_commits(&e, "/p/a", "ws", &["feat/x".to_string()], &task)
            .unwrap()
            .unwrap();
        assert_eq!(heads.commits, vec!["abc1234 detached work", "def5678 follow-up"]);
        assert!(!heads.truncated);
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 4);
        let owned = owned_ws_a();
        assert_eq!(
            runs[0].args,
            vec!["-C", &owned, "symbolic-ref", "-q", "--short", "HEAD"]
        );
        assert_eq!(
            runs[1].args,
            vec!["-C", &owned, "rev-parse", "--verify", "--quiet", "HEAD"]
        );
        assert_eq!(runs[2].args, vec!["-C", "/p/a", "for-each-ref", "--format=%(refname)"]);
        assert_eq!(
            runs[3].args,
            vec![
                "-C",
                &owned,
                "rev-list",
                "--oneline",
                "--max-count=11",
                "HEAD",
                "--not",
                "refs/heads/main",
                "refs/tags/v1"
            ],
            "the branch being deleted is excluded and retained refs are passed explicitly"
        );
    }

    #[test]
    fn inspect_detached_head_ignores_attached_worktree() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: "feat/x\n".into(),
                stderr: String::new(),
            })
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        assert_eq!(
            inspect_detached_head_unique_commits(&e, "/p/a", "ws", &[], &task).unwrap(),
            None
        );
        assert_eq!(_m.process_runs().len(), 1, "an attached branch needs only the symbolic-ref check");
    }

    #[test]
    fn inspect_detached_head_reports_failures() {
        for fail_on in ["symbolic-ref", "rev-parse", "for-each-ref", "rev-list"] {
            let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
            _m.on_process("git", move |args, _| {
                let joined = args.join(" ");
                if joined.contains("symbolic-ref") && fail_on != "symbolic-ref" {
                    return Ok(openidea_plugin::ProcessOutput {
                        status: Some(1),
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                if joined.contains(fail_on) {
                    return Ok(openidea_plugin::ProcessOutput {
                        status: Some(128),
                        stdout: String::new(),
                        stderr: "fatal: repository corrupt".into(),
                    });
                }
                Ok(ok_git(&joined))
            });
            let task = openidea_plugin::host::begin_task("t", false);
            let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
            let err = inspect_detached_head_unique_commits(&e, "/p/a", "ws", &[], &task).unwrap_err();
            assert!(
                matches!(&err, Error::Failed(m) if m.contains("cannot inspect")),
                "fail_on {fail_on}: unexpected error {err}"
            );
        }
    }

    #[test]
    fn delete_refuses_detached_head_with_unique_commits_without_confirmation() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("symbolic-ref") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            } else if joined.contains("for-each-ref") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "refs/heads/main\n".into(),
                    stderr: String::new(),
                })
            } else if joined.contains("rev-list") {
                if args.contains(&"HEAD".to_string()) {
                    Ok(openidea_plugin::ProcessOutput {
                        status: Some(0),
                        stdout: "abc1234 detached local work\n".into(),
                        stderr: String::new(),
                    })
                } else {
                    Ok(ok_git(&joined))
                }
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let err = delete(&e, "/p/a", "ws", &task).unwrap_err();
        assert!(
            matches!(&err, Error::Failed(m) if m.contains("detached HEAD")
                && m.contains("abc1234 detached local work")
                && m.contains("left it in place")),
            "unexpected error: {err}"
        );
        let runs = _m.process_runs();
        assert!(
            !runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())),
            "neither worktree nor branch is removed without confirmation"
        );
    }

    #[test]
    fn delete_refuses_branch_with_unique_commits_without_confirmation() {
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("rev-list") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 local work not pushed\n".into(),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let err = delete(&e, "/p/a", "ws", &task).unwrap_err();
        assert!(
            matches!(&err, Error::Failed(m) if m.contains("branch 'feat/x'")
                && m.contains("abc1234 local work not pushed")
                && m.contains("left its worktree and branch in place")),
            "unexpected error: {err}"
        );
        let runs = _m.process_runs();
        assert!(
            !runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())),
            "neither worktree nor branch is removed without confirmation"
        );
    }

    #[test]
    fn delete_refuses_worktree_with_uncommitted_or_untracked_changes() {
        // Default safety: a dirty worktree is never force-removed. Report the
        // affected paths and leave both the worktree and its branch in place.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                Ok(ok_git(&joined))
            } else if joined.contains("status") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: " M src/main.rs\n?? notes.txt\n".into(),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let err = delete(&e, "/p/a", "ws", &task).unwrap_err();
        assert!(
            matches!(&err, Error::Failed(m) if m.contains("uncommitted changes")
                && m.contains("src/main.rs") && m.contains("notes.txt")),
            "unexpected error: {err}"
        );
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 2, "submodule guard then status inspection ran");
        assert_eq!(runs[0].args[2..], ["submodule".to_string(), "status".to_string(), "--recursive".to_string()]);
        assert!(runs[1].args.contains(&"status".to_string()));
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())));
    }

    #[test]
    fn delete_with_force_skips_status_check() {
        // Force deletion is only used after the caller listed the dirty paths
        // and got explicit confirmation, so it goes straight to removal.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| Ok(ok_git(&args.join(" "))));
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        delete_with_force(&e, "/p/a", "ws", true, &task).unwrap();
        let runs = _m.process_runs();
        let owned = owned_ws_a();
        assert_eq!(runs.len(), 3, "submodule guard, then force remove worktree and branch without a dirty status check");
        assert_eq!(runs[0].args, vec!["-C", &owned, "submodule", "status", "--recursive"]);
        assert_eq!(runs[1].args, vec!["-C", "/p/a", "worktree", "remove", "--force", &owned]);
        assert_eq!(runs[2].args, vec!["-C", "/p/a", "branch", "-D", "feat/x"]);
        assert!(!runs.iter().any(|r| r.args.contains(&"--porcelain".to_string())));
    }

    #[test]
    fn delete_refuses_worktree_with_ignored_local_files() {
        // Ignored files (e.g. local env settings) are not shown by plain
        // `git status --untracked-files=normal`, but `worktree remove --force`
        // would delete them; the status check includes them and refuses.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                Ok(ok_git(&joined))
            } else if joined.contains("status") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "!! .env.local\n!! config/local.toml\n".into(),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let err = delete(&e, "/p/a", "ws", &task).unwrap_err();
        assert!(
            matches!(&err, Error::Failed(m) if m.contains("ignored local files")
                && m.contains(".env.local") && m.contains("config/local.toml")),
            "unexpected error: {err}"
        );
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 2, "submodule guard then status inspection ran");
        assert!(
            runs[1].args.contains(&"--ignored=traditional".to_string()),
            "status check must include ignored files"
        );
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())));
    }

    #[test]
    fn delete_missing_branch_counts_as_success() {
        // The worktree was removed, but the branch is already gone (deleted by
        // hand earlier): git says "branch 'x' not found" — treat as success so
        // the workspace entry can be removed.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("branch -D") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "error: branch 'feature/ai_tool' not found".into(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feature/ai_tool"), true);
        delete(&e, "/p/a", "ws", &task).unwrap();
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
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let err = delete(&e, "/p/a", "ws", &task).unwrap_err();
        assert!(matches!(err, Error::Failed(m) if m.contains("permission denied")));
        assert!(!_m.process_runs().iter().any(|r| r.args.contains(&"branch".to_string())));
    }

    #[test]
    fn delete_refuses_worktree_outside_workspace() {
        // A recorded worktree that escapes the workspace folder or points to
        // an absolute path is refused before any Git command runs.
        for rel in ["../outside", "/abs/path", "other/a", "ws/../a", "ws/a/b"] {
            let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
            _m.on_process("git", |args, _| Ok(ok_git(&args.join(" "))));
            let task = openidea_plugin::host::begin_task("t", false);
            let e = delete_entry(Some(rel), Some("feat/x"), true);
            assert!(delete(&e, "/p/a", "ws", &task).is_err(), "{rel} should be refused");
            assert!(_m.process_runs().is_empty(), "{rel} must not run Git");
        }
    }

    #[test]
    fn parse_initialized_submodules_skips_uninitialized() {
        let stdout = "\
 76e562cd38ce5a0ffff6de7a7468821f8ea5ed64 libs/foo (heads/master)
-1111111111111111111111111111111111111111 libs/uninitialized
U2222222222222222222222222222222222222222 libs/conflict
 3333333333333333333333333333333333333333 libs/nested/inner
";
        assert_eq!(
            parse_initialized_submodules(stdout),
            vec!["libs/foo", "libs/conflict", "libs/nested/inner"]
        );
        assert!(parse_initialized_submodules("").is_empty());
        assert!(
            parse_initialized_submodules("-1111111111111111111111111111111111111111 libs/foo\n").is_empty()
        );
    }

    #[test]
    fn delete_refuses_worktree_with_initialized_submodule() {
        // Conservative guard: a worktree containing an initialized submodule
        // is never cleaned automatically, not even with force, because the
        // submodule's own ignored files cannot be surfaced by top-level status.
        for force in [false, true] {
            let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
            let owned = owned_ws_a();
            _m.on_process("git", move |args, _| {
                let joined = args.join(" ");
                if joined.contains("submodule status") {
                    Ok(openidea_plugin::ProcessOutput {
                        status: Some(0),
                        stdout: format!(
                            " 76e562cd38ce5a0ffff6de7a7468821f8ea5ed64 libs/foo (heads/master)\n"
                        ),
                        stderr: String::new(),
                    })
                } else {
                    Ok(ok_git(&joined))
                }
            });
            let task = openidea_plugin::host::begin_task("t", false);
            let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
            let err = delete_with_force(&e, "/p/a", "ws", force, &task).unwrap_err();
            assert!(
                matches!(&err, Error::Failed(m) if m.contains("initialized submodule") && m.contains("libs/foo")),
                "unexpected error: {err}"
            );
            let runs = _m.process_runs();
            assert_eq!(runs.len(), 1, "only the submodule inspection ran");
            assert_eq!(runs[0].args, vec!["-C", &owned, "submodule", "status", "--recursive"]);
            assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())));
        }
    }

    #[test]
    fn delete_refuses_when_submodules_cannot_be_inspected() {
        // Any failure to inspect submodules keeps the worktree in place.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(128),
                    stdout: String::new(),
                    stderr: "fatal: unable to read submodule configuration".into(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let err = delete_with_force(&e, "/p/a", "ws", true, &task).unwrap_err();
        assert!(
            matches!(&err, Error::Failed(m) if m.contains("cannot inspect submodules")),
            "unexpected error: {err}"
        );
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 1);
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())));
    }

    #[test]
    fn parse_linked_worktree_skips_main_and_finds_branch() {
        let stdout = "\
worktree /p/a
HEAD abc
branch refs/heads/main

worktree /p/a/~/code_project/.project_workspaces/ws/a
HEAD def
branch refs/heads/feat/x
";
        assert_eq!(
            parse_linked_worktree_for_branch(stdout, "feat/x").as_deref(),
            Some("/p/a/~/code_project/.project_workspaces/ws/a")
        );
        assert_eq!(parse_linked_worktree_for_branch(stdout, "main"), None, "main tree is never a delete target");
    }

    #[test]
    fn parse_worktree_origin_finds_source_repo_and_branch() {
        let stdout = "\
worktree /p/a
HEAD abc
branch refs/heads/main

worktree /root/ws/a
HEAD def
branch refs/heads/feat/x
";
        assert_eq!(
            parse_worktree_origin(stdout, "/root/ws/a/"),
            Some(("/p/a".into(), Some("feat/x".into())))
        );
        assert_eq!(
            parse_worktree_origin(&stdout.replace('\n', "\r\n"), "/root/ws/a"),
            Some(("/p/a".into(), Some("feat/x".into()))),
            "CRLF output is parsed too"
        );
        assert_eq!(
            parse_worktree_origin(
                "worktree /p/a\nHEAD abc\nbranch refs/heads/main\n\nworktree /root/ws/a\nHEAD def\ndetached\n",
                "/root/ws/a"
            ),
            Some(("/p/a".into(), None)),
            "detached worktree has no branch"
        );
        assert_eq!(parse_worktree_origin("worktree /root/ws/a\nHEAD abc\n", "/root/ws/a"), None);
        assert_eq!(parse_worktree_origin("", "/root/ws/a"), None);
    }

    #[test]
    fn delete_leaves_separate_worktree_holding_the_branch() {
        // The branch is checked out in another linked worktree not owned by
        // this workspace. Deletion must leave that worktree untouched and
        // report why the branch could not be removed.
        let _m = openidea_plugin::mock::MockHost::install().with_capabilities(&["process:git"]);
        let leftover = "/elsewhere/separate-worktree";
        _m.on_process("git", move |args, _| {
            let joined = args.join(" ");
            if joined.contains("worktree remove") {
                Ok(ok_git(&joined))
            } else if joined.contains("branch -D") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: format!("error: cannot delete branch 'feat/x' used by worktree at '{leftover}'"),
                })
            } else if joined.contains("worktree list") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: format!(
                        "worktree /p/a\nHEAD abc\nbranch refs/heads/main\n\nworktree {leftover}\nHEAD def\nbranch refs/heads/feat/x\n"
                    ),
                    stderr: String::new(),
                })
            } else {
                Ok(ok_git(&joined))
            }
        });
        let task = openidea_plugin::host::begin_task("t", false);
        let e = delete_entry(Some("ws/a"), Some("feat/x"), true);
        let err = delete(&e, "/p/a", "ws", &task).unwrap_err();
        assert!(
            matches!(&err, Error::Failed(m) if m.contains("checked out in another worktree") && m.contains(leftover)),
            "unexpected error: {err}"
        );
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&leftover.to_string())), "separate worktree is left in place");
        assert_eq!(
            runs.iter().filter(|r| r.args.contains(&"-D".to_string())).count(),
            1,
            "branch -D is not retried after refusing to remove another worktree"
        );
    }
}
