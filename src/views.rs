use crate::model::{CreateEntry, Project};
use crate::{manual, scanner, settings, store, ui, workspace_file};
use openidea_plugin::views::{Body, View, ViewEvent, Viewport, Views};
use openidea_plugin::{Error, Invocation, host};

/// The view's state. The projects panel is an inline `Body::Html` frame that
/// talks to the plugin over `ViewEvent::Message` (see [`ui::Message`]); the
/// create-workspace draft lives entirely in the dialog page's JS. In-frame
/// interactions (expand/collapse, filter typing) never round-trip — the page
/// handles them locally over embedded data, so there is no expanded/filter
/// state here.
#[derive(Clone, Debug)]
pub enum ViewState {
    Loading,
    /// The projects panel: scanned projects, saved workspaces, scan failures.
    Projects {
        items: Vec<Project>,
        workspaces: Vec<crate::model::Workspace>,
        failures: Vec<String>,
    },
}

const VIEW_ID: &str = "projects";

/// The modal create-workspace dialog, declared in `plugin.toml` as
/// `[[contributes.dialogs]]` with `web = "web/create_workspace.html"`. Its
/// page messages arrive in [`Views::handle`] with `view` set to this id, and
/// closing it (Cancel, Escape, title-bar ✕) delivers `ViewEvent::closed()`.
const DIALOG_ID: &str = "create-workspace-dialog";

/// Same page as create, opened from a workspace row's edit button. `ready`
/// is answered with the saved workspace so the form is prefilled.
const EDIT_DIALOG_ID: &str = "edit-workspace-dialog";

/// Modal shown before the directory picker until the user ticks
/// "后续不再提示". Remembers where the Add Project click came from so the
/// picker continues in the right surface.
const HINT_DIALOG_ID: &str = "add-project-hint-dialog";

/// The surface that requested Add Project while the hint dialog is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingAdd {
    /// The projects pane's Add Project button.
    Pane,
    /// The Add Project button inside the create / edit workspace dialog.
    Dialog(String),
}

/// Command entry called by [`Plugin::run_command`](openidea_plugin::Plugin::run_command).
///
/// `refresh` forces a rescan; `create-workspace` opens the dialog;
/// `reset-add-project-hint` re-enables the Add Project hint dialog.
pub fn handle_command(main: &mut crate::Main, id: &str, _ctx: &Invocation) -> Result<Option<String>, Error> {
    match id {
        "refresh" => {
            main.state = ViewState::Loading;
            host::refresh_view(VIEW_ID);
            Ok(None)
        }
        "create-workspace" => {
            main.editing_workspace = None;
            open_dialog(DIALOG_ID)?;
            Ok(None)
        }
        "reset-add-project-hint" => {
            store::set_add_project_hint_dismissed(false)?;
            Ok(Some("Add Project hint enabled again.".into()))
        }
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

/// Collect all known projects (scanned + manually added, deduplicated by path,
/// sorted by name) and the scan failures.
fn all_projects() -> (Vec<Project>, Vec<String>) {
    let roots = vec![settings::scan_root()];
    let (mut items, failures) = scanner::scan_all(&roots);
    let mut seen: std::collections::HashSet<String> = items.iter().map(|p| p.path.clone()).collect();
    for p in manual::manual_projects() {
        if seen.insert(p.path.clone()) {
            items.push(p);
        }
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    (items, failures)
}

impl Views for crate::Main {
    fn render(&mut self, _view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        if matches!(self.state, ViewState::Loading) {
            self.state = refresh_state();
        }
        Ok(match &self.state {
            ViewState::Loading => View::message("Loading…"),
            ViewState::Projects { items, workspaces, failures } => {
                let removable = removable_manual_paths();
                let view = View::new(Body::Html(ui::render_projects_html(
                    workspaces,
                    items,
                    &removable,
                    store::show_project_path(),
                )));
                if failures.is_empty() {
                    view
                } else {
                    view.status(&format!("⚠ {} root(s) failed: {}", failures.len(), failures.join("; ")))
                }
            }
        })
    }

    fn handle(&mut self, view: &str, event: ViewEvent, _ctx: &Invocation) -> Result<(), Error> {
        if view == HINT_DIALOG_ID {
            return handle_hint_dialog_event(self, event);
        }
        if view == DIALOG_ID || view == EDIT_DIALOG_ID {
            return handle_dialog_event(self, view, event);
        }
        let mut refresh = true;
        match event {
            ViewEvent::Message(raw) => {
                if let Some(msg) = ui::Message::decode(&raw) {
                    // The path switch updates the page immediately; skip the
                    // full re-render so the filter text and expand state stay.
                    if matches!(msg, ui::Message::ShowPath { .. }) {
                        refresh = false;
                    }
                    handle_message(self, msg)?;
                }
            }
            // Other event kinds (Button/Cell/…) belong to the declarative UI,
            // which the Html pane replaced; ignore them.
            _ => {}
        }
        if refresh {
            host::refresh_view(VIEW_ID);
        }
        Ok(())
    }
}

/// Events of the create / edit workspace dialog. The page owns the draft
/// state; the plugin answers `ready` with the project list (and, in edit
/// mode, the saved workspace) and runs the final `create` / `update`
/// payload. `ready` / close leave the projects pane alone; a successful
/// create or update refreshes the pane.
fn handle_dialog_event(main: &mut crate::Main, view: &str, event: ViewEvent) -> Result<(), Error> {
    match event {
        ViewEvent::Message(raw) => {
            if let Some(msg) = ui::Message::decode(&raw) {
                match msg {
                    ui::Message::Ready => {
                        host::post_view_message(view, &dialog_init_payload(main, None).to_string())?;
                    }
                    ui::Message::Create { name, open, entries } => {
                        let entries = resolve_dialog_entries(None, entries);
                        create_workspace(main, name, open, entries)?;
                        // The projects pane still shows the pre-create list
                        // until the host re-renders it from the new state.
                        host::refresh_view(VIEW_ID);
                    }
                    ui::Message::Update { original_name, name, open, entries } => {
                        let entries = resolve_dialog_entries(Some(&original_name), entries);
                        update_workspace(main, original_name, name, open, entries)?;
                        host::refresh_view(VIEW_ID);
                    }
                    ui::Message::Add => {
                        if store::add_project_hint_dismissed() {
                            add_project_from_dialog(main, view)?;
                        } else {
                            main.pending_add = Some(PendingAdd::Dialog(view.to_string()));
                            open_dialog(HINT_DIALOG_ID)?;
                        }
                    }
                    // Projects-pane-only messages are not dialog business;
                    // ignore them instead of acting on a stale frame.
                    _ => {}
                }
            }
        }
        // Closed by Cancel, Escape or the title-bar ✕: the page owned the
        // draft, so there is nothing to clean up.
        _ => {
            main.editing_workspace = None;
        }
    }
    Ok(())
}

/// Events of the Add Project hint dialog. Confirming proceeds with the
/// directory pick (and suppresses future hints when the box was ticked);
/// closing via Cancel / Escape / ✕ leaves the setting untouched. The pending
/// source is kept on close so a stray close cannot cancel a confirm that
/// arrives after it; the next Add Project click overwrites it.
fn handle_hint_dialog_event(main: &mut crate::Main, event: ViewEvent) -> Result<(), Error> {
    if let ViewEvent::Message(raw) = event {
        match ui::Message::decode(&raw) {
            Some(ui::Message::AddHintContinue { dont_show_again }) => {
                if dont_show_again {
                    store::set_add_project_hint_dismissed(true)?;
                }
                match main.pending_add.take() {
                    Some(PendingAdd::Pane) => {
                        add_project(main)?;
                        host::refresh_view(VIEW_ID);
                    }
                    Some(PendingAdd::Dialog(view)) => {
                        add_project_from_dialog(main, &view)?;
                    }
                    None => {}
                }
            }
            Some(ui::Message::AddHintCancel { dont_show_again }) => {
                if dont_show_again {
                    store::set_add_project_hint_dismissed(true)?;
                }
                main.pending_add = None;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Init payload for the create / edit dialog. Edit mode includes the saved
/// workspace so the page can prefill name, membership, mode, and branch.
fn dialog_init_payload(main: &crate::Main, select: Option<&str>) -> serde_json::Value {
    let (items, _failures) = all_projects();
    let workspaces = store::load_workspaces();
    let editing = main.editing_workspace.as_deref().and_then(|name| workspaces.iter().find(|w| w.name == name));
    let names: Vec<String> = workspaces
        .iter()
        .map(|w| w.name.clone())
        .filter(|n| editing.map(|ws| n != &ws.name).unwrap_or(true))
        .collect();
    let mut payload = serde_json::json!({ "t": "init", "projects": items, "workspaceNames": names });
    if let Some(ws) = editing {
        let entries: Vec<serde_json::Value> = ws
            .entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "path": e.project_path,
                    "name": ui::basename(&e.project_path),
                    "worktree": e.worktree_dir.is_some(),
                    "branch": e.branch.clone().unwrap_or_default(),
                })
            })
            .collect();
        payload["edit"] = serde_json::json!({
            "name": ws.name,
            "defaultBranch": previous_branch(&ws.entries),
            "entries": entries,
        });
    }
    if let Some(path) = select {
        payload["select"] = serde_json::Value::String(path.to_string());
    }
    payload
}

/// Resolve dialog entries against the plugin's known project list.
///
/// The page submits project paths; only paths that match a currently known
/// project (scanned, manually added, or already in the edited workspace) are
/// accepted, and the project folder name always comes from the known list —
/// never from the page payload. Unknown paths are ignored before any Git or
/// filesystem work runs.
fn resolve_dialog_entries(original_name: Option<&str>, entries: Vec<CreateEntry>) -> Vec<CreateEntry> {
    let (projects, _failures) = all_projects();
    let mut known: std::collections::HashMap<String, String> = projects
        .into_iter()
        .filter_map(|p| workspace_file::project_folder(&p.path).ok().map(|name| (p.path, name)))
        .collect();
    if let Some(name) = original_name {
        if let Some(ws) = store::load_workspaces().into_iter().find(|w| w.name == name) {
            for entry in ws.entries {
                if let Ok(folder) = workspace_file::project_folder(&entry.project_path) {
                    known.entry(entry.project_path).or_insert(folder);
                }
            }
        }
    }
    entries
        .into_iter()
        .filter_map(|mut ce| {
            let folder = known.get(&ce.path)?;
            ce.name = folder.clone();
            Some(ce)
        })
        .collect()
}

/// Whether another saved workspace resolves to the same actual directory on
/// the filesystem (case-insensitive names, Unicode normalization aliases,
/// symlinks, …). `Err` means ownership could not be verified; callers must
/// treat that conservatively.
fn folder_shared_with_other(
    all: &[crate::model::Workspace],
    exclude_name: Option<&str>,
    folder: &str,
) -> Result<bool, Error> {
    let dir = workspace_file::workspace_dir_for_folder(folder)?;
    for w in all.iter().filter(|w| Some(w.name.as_str()) != exclude_name) {
        let other = w.effective_folder()?;
        let other_dir = workspace_file::workspace_dir_for_folder(&other)?;
        if workspace_file::dirs_alias(&dir, &other_dir)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether another saved workspace has the same display name under
/// case-insensitive comparison.
fn workspace_name_taken(
    all: &[crate::model::Workspace],
    exclude_name: Option<&str>,
    name: &str,
) -> bool {
    let key = workspace_file::folder_key(name.trim());
    all.iter()
        .filter(|w| Some(w.name.as_str()) != exclude_name)
        .any(|w| workspace_file::folder_key(&w.name) == key)
}

/// If another saved workspace references the same worktree path (ignoring
/// case, as on a case-insensitive filesystem), return its name.
fn worktree_shared_with_other(
    all: &[crate::model::Workspace],
    ws_name: &str,
    entry: &crate::model::WorkspaceEntry,
) -> Option<String> {
    let rel = entry.worktree_dir.as_deref()?;
    let abs = crate::git::worktree_dir_abs(rel, &entry.project_path);
    let key = workspace_file::folder_key(&abs);
    for w in all.iter().filter(|w| w.name != ws_name) {
        for e in &w.entries {
            let Some(other_rel) = e.worktree_dir.as_deref() else { continue };
            let other_abs = crate::git::worktree_dir_abs(other_rel, &e.project_path);
            if workspace_file::folder_key(&other_abs) == key {
                return Some(w.name.clone());
            }
        }
    }
    None
}

/// Delete one entry only after confirming no other saved workspace shares its
/// worktree path. Shared or ambiguous artifacts are left untouched.
fn delete_entry_owned(
    all: &[crate::model::Workspace],
    ws_name: &str,
    ws_folder: &str,
    entry: &crate::model::WorkspaceEntry,
    force: bool,
    task: &host::Task,
) -> Result<(), Error> {
    if let Some(other) = worktree_shared_with_other(all, ws_name, entry) {
        let rel = entry.worktree_dir.as_deref().unwrap_or("");
        return Err(Error::Invalid(format!(
            "worktree '{rel}' is also referenced by workspace '{other}'; left it in place"
        )));
    }
    crate::git::delete_with_force(entry, &entry.project_path, ws_folder, force, task)
}

/// Format dirty worktrees and their affected paths for a confirmation dialog
/// or notification.
fn format_dirty_details(dirty: &[(String, crate::git::DirtyWorktree)]) -> String {
    dirty
        .iter()
        .map(|(project, d)| format!("• {}: {}", ui::basename(project), d.summary(20)))
        .collect::<Vec<_>>()
        .join("\n")
}

type BranchRisk = (String, crate::git::BranchWithUniqueCommits);
type DetachedHeadRisk = (String, crate::git::DetachedHeadWithUniqueCommits);

/// Format plugin-created branches that contain commits not reachable from any
/// other retained ref, listing the branch and its unique commits.
fn format_branch_details(branches: &[BranchRisk]) -> String {
    branches
        .iter()
        .map(|(project, risk)| {
            let heading = if risk.truncated {
                format!(
                    "• {}: branch '{}' has more than {} commits not reachable from any other branch or tag:",
                    ui::basename(project),
                    risk.branch,
                    risk.commits.len()
                )
            } else {
                format!(
                    "• {}: branch '{}' has {} commit(s) not reachable from any other branch or tag:",
                    ui::basename(project),
                    risk.branch,
                    risk.commits.len()
                )
            };
            let mut lines = vec![heading];
            for commit in risk.lines() {
                lines.push(format!("  - {commit}"));
            }
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Format detached HEAD worktrees with commits not reachable from any other
/// retained ref.
fn format_detached_head_details(heads: &[DetachedHeadRisk]) -> String {
    heads
        .iter()
        .map(|(project, risk)| {
            let count = risk.commits.len();
            let heading = if risk.truncated {
                format!(
                    "• {}: detached HEAD has more than {count} commit(s) not reachable from any other branch or tag:",
                    ui::basename(project)
                )
            } else {
                format!(
                    "• {}: detached HEAD has {count} commit(s) not reachable from any other branch or tag:",
                    ui::basename(project)
                )
            };
            let mut lines = vec![heading];
            for commit in risk.lines() {
                lines.push(format!("  - {commit}"));
            }
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Ask the user to explicitly confirm force-removing dirty worktrees and/or
/// deleting plugin-created branches with unique commits after listing every
/// affected worktree, branch and commit. Cancelling leaves all worktrees,
/// branches and records untouched.
fn force_remove_dialog(
    operation: &str,
    dirty: &[(String, crate::git::DirtyWorktree)],
    branches: &[BranchRisk],
    detached_heads: &[DetachedHeadRisk],
) -> (&'static str, String) {
    let mut sections = Vec::new();
    if !dirty.is_empty() {
        let noun = if dirty.len() == 1 { "worktree" } else { "worktrees" };
        sections.push(format!(
            "{} {noun} with uncommitted changes, untracked files, or ignored local files:\n{}",
            dirty.len(),
            format_dirty_details(dirty)
        ));
    }
    if !branches.is_empty() {
        let noun = if branches.len() == 1 { "branch" } else { "branches" };
        sections.push(format!(
            "{} plugin-created {noun} with commits not reachable from any other branch or tag:\n{}",
            branches.len(),
            format_branch_details(branches)
        ));
    }
    if !detached_heads.is_empty() {
        let noun = if detached_heads.len() == 1 {
            "detached HEAD"
        } else {
            "detached HEADs"
        };
        sections.push(format!(
            "{} {noun} with commits not reachable from any other branch or tag:\n{}",
            detached_heads.len(),
            format_detached_head_details(detached_heads)
        ));
    }
    let title = match (dirty.is_empty(), branches.is_empty(), detached_heads.is_empty()) {
        (false, true, true) => "Force remove worktrees",
        (true, false, true) => "Delete branches with unique commits",
        (true, true, false) => "Remove detached HEAD with unique commits",
        (true, false, false) => "Remove branches and detached HEAD with unique commits",
        _ => "Remove worktrees and delete branches",
    };
    let intro = match (dirty.is_empty(), branches.is_empty(), detached_heads.is_empty()) {
        (false, true, true) => format!("{operation} will permanently delete the following local work:"),
        (true, false, true) => format!(
            "{operation} will permanently delete the following branches and their unique commits:"
        ),
        (true, true, false) => format!(
            "{operation} will permanently delete the following detached HEAD worktrees and their unique commits:"
        ),
        _ => format!(
            "{operation} will permanently delete the following worktrees and branches with local work:"
        ),
    };
    (
        title,
        format!(
            "{intro}\n\n{}\n\nThis cannot be undone. Continue?",
            sections.join("\n\n")
        ),
    )
}

fn confirm_force_remove(
    operation: &str,
    dirty: &[(String, crate::git::DirtyWorktree)],
    branches: &[BranchRisk],
    detached_heads: &[DetachedHeadRisk],
) -> Result<bool, Error> {
    let (title, body) = force_remove_dialog(operation, dirty, branches, detached_heads);
    host::confirm(title, &body)
}

fn cancel_force_notice(
    operation: &str,
    dirty: &[(String, crate::git::DirtyWorktree)],
    branches: &[BranchRisk],
    detached_heads: &[DetachedHeadRisk],
) -> String {
    let mut parts = vec![format!(
        "{operation} was cancelled: removal was not confirmed."
    )];
    if !dirty.is_empty() {
        parts.push(format!(
            "The following worktree(s) with uncommitted changes, untracked files, or ignored local files were left in place:\n{}",
            format_dirty_details(dirty)
        ));
    }
    if !branches.is_empty() {
        parts.push(format!(
            "The following branch(es) with commits not reachable from other branches or tags were kept:\n{}",
            format_branch_details(branches)
        ));
    }
    if !detached_heads.is_empty() {
        parts.push(format!(
            "The following detached HEAD worktree(s) with unique commits were kept:\n{}",
            format_detached_head_details(detached_heads)
        ));
    }
    parts.join("\n")
}

/// Inspect entries that are about to be deleted. Shared worktrees and
/// ownership/status/branch-inspection errors are reported as failures; dirty
/// worktrees and created branches with unique commits are returned so the
/// caller can ask for one explicit confirmation before mutating anything.
fn collect_cleanup_risks(
    all: &[crate::model::Workspace],
    ws_name: &str,
    ws_folder: &str,
    entries: &[crate::model::WorkspaceEntry],
    task: &host::Task,
) -> (
    Vec<(String, crate::git::DirtyWorktree)>,
    Vec<BranchRisk>,
    Vec<DetachedHeadRisk>,
    Vec<(String, String)>,
) {
    // Branches deleted by this same operation in each source repository must
    // not be treated as retained refs when checking reachability.
    let mut deleted_branches: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for entry in entries {
        if entry.worktree_dir.is_some() && entry.create_branch {
            if let Some(branch) = &entry.branch {
                let list = deleted_branches
                    .entry(entry.project_path.clone())
                    .or_default();
                if !list.iter().any(|b| b == branch) {
                    list.push(branch.clone());
                }
            }
        }
    }
    let mut dirty = Vec::new();
    let mut branches = Vec::new();
    let mut detached_heads = Vec::new();
    let mut failures = Vec::new();
    for entry in entries {
        if let Some(other) = worktree_shared_with_other(all, ws_name, entry) {
            let rel = entry.worktree_dir.as_deref().unwrap_or("");
            failures.push((
                ui::basename(&entry.project_path),
                format!("worktree '{rel}' is also referenced by workspace '{other}'; left it in place"),
            ));
            continue;
        }
        match crate::git::inspect_dirty(entry, &entry.project_path, ws_folder, task) {
            Ok(Some(d)) => dirty.push((entry.project_path.clone(), d)),
            Ok(None) => {}
            Err(err) => {
                failures.push((ui::basename(&entry.project_path), err.to_string()));
                continue;
            }
        }
        let excluded: &[String] = deleted_branches
            .get(&entry.project_path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if entry.worktree_dir.is_some() && entry.create_branch {
            if let Some(branch) = &entry.branch {
                match crate::git::inspect_branch_unique_commits(
                    &entry.project_path,
                    branch,
                    excluded,
                    task,
                ) {
                    Ok(Some(risk)) => branches.push((entry.project_path.clone(), risk)),
                    Ok(None) => {}
                    Err(err) => failures.push((ui::basename(&entry.project_path), err.to_string())),
                }
            }
        }
        match crate::git::inspect_detached_head_unique_commits(
            entry,
            &entry.project_path,
            ws_folder,
            excluded,
            task,
        ) {
            Ok(Some(risk)) => detached_heads.push((entry.project_path.clone(), risk)),
            Ok(None) => {}
            Err(err) => failures.push((ui::basename(&entry.project_path), err.to_string())),
        }
    }
    (dirty, branches, detached_heads, failures)
}

fn handle_message(main: &mut crate::Main, msg: ui::Message) -> Result<(), Error> {
    match msg {
        ui::Message::Refresh => {
            main.state = refresh_state();
        }
        ui::Message::Open { path } => {
            host::open_project(&path, true)?;
        }
        ui::Message::Add => {
            if store::add_project_hint_dismissed() {
                add_project(main)?;
            } else {
                main.pending_add = Some(PendingAdd::Pane);
                open_dialog(HINT_DIALOG_ID)?;
            }
        }
        ui::Message::Remove { path } => {
            remove_manual_project(main, &path)?;
        }
        ui::Message::NewWorkspace => {
            main.editing_workspace = None;
            open_dialog(DIALOG_ID)?;
        }
        ui::Message::WsEdit { name } => {
            main.editing_workspace = Some(name);
            open_dialog(EDIT_DIALOG_ID)?;
        }
        ui::Message::WsOpen { name } => {
            open_workspace(name);
        }
        ui::Message::WsDelete { name, confirmed } => {
            if confirmed {
                delete_workspace(main, name)?;
            } else {
                confirm_delete(main, name)?;
            }
        }
        ui::Message::ShowPath { on } => {
            store::set_show_project_path(on)?;
        }
        // Filter typing and expand/collapse never reach the plugin: the page
        // handles them locally over embedded data. Dialog-only messages have
        // no meaning on the projects pane.
        ui::Message::Ready
        | ui::Message::Create { .. }
        | ui::Message::Update { .. }
        | ui::Message::AddHintContinue { .. }
        | ui::Message::AddHintCancel { .. } => {}
    }
    Ok(())
}

/// Open a workspace dialog in the invoking window. The page requests
/// the project list itself (`ready` → `init`).
fn open_dialog(id: &str) -> Result<(), Error> {
    host::reveal_view(id)
}

/// Re-scan the fixed `~/code_project` root, merge in manually-added projects,
/// and load saved workspaces. Always renders the projects pane so the toolbar
/// stays reachable; scan failures are surfaced in the status line.
fn refresh_state() -> ViewState {
    let (items, failures) = all_projects();
    let workspaces = store::load_workspaces();
    ViewState::Projects { items, workspaces, failures }
}

/// Open a saved workspace as a real OpenIdea workspace: rewrite
/// `.openidea/workspace.json` from the stored entries (so older records
/// become openable folders), then `open_project` that folder in a new window.
/// If the manifest cannot be written, fall back to opening each entry's
/// directory so the user still gets the projects.
fn open_workspace(name: String) {
    let all = store::load_workspaces();
    let Some(ws) = all.iter().find(|w| w.name == name).cloned() else {
        return;
    };
    if let Ok(folder) = ws.effective_folder() {
        match folder_shared_with_other(&all, Some(&ws.name), &folder) {
            Ok(false) => {
                if workspace_file::write_manifest(&folder, &ws.name, &ws.entries).is_ok() {
                    if let Ok(dir) = workspace_file::workspace_dir_for_folder(&folder) {
                        let _ = host::open_project(&dir, true);
                        return;
                    }
                }
            }
            Ok(true) => {
                host::notify(
                    openidea_plugin::NotificationLevel::Warning,
                    "Project Workspace",
                    &format!(
                        "Workspace folder '{folder}' resolves to the same directory as another workspace; opened its projects without overwriting the shared workspace manifest."
                    ),
                );
            }
            Err(err) => {
                host::notify(
                    openidea_plugin::NotificationLevel::Warning,
                    "Project Workspace",
                    &format!(
                        "Could not verify ownership of workspace folder '{folder}' ({err}); opened its projects without overwriting the workspace manifest."
                    ),
                );
            }
        }
    }
    for e in &ws.entries {
        let dir = workspace_file::entry_root(e);
        let _ = host::open_project(&dir, true);
    }
}

/// Ask the user to confirm deleting a workspace, then run the deletion.
/// The deleted workspace's worktree folders (with all their files) and the
/// branches created by `-b` are removed too — irreversible — so a native
/// confirm gate runs first. `host::confirm` returning `false` (dismissed /
/// "No") is silent.
fn confirm_delete(main: &mut crate::Main, name: String) -> Result<(), Error> {
    let all = store::load_workspaces();
    if let Some(ws) = all.iter().find(|w| w.name == name) {
        if let Ok(folder) = ws.effective_folder() {
            match folder_shared_with_other(&all, Some(&ws.name), &folder) {
                Ok(false) => {}
                Ok(true) => {
                    host::notify(
                        openidea_plugin::NotificationLevel::Warning,
                        "Project Workspace",
                        &format!(
                            "Cannot delete workspace '{name}': its folder '{folder}' resolves to the same directory as another workspace. Its manifest and worktrees were left in place."
                        ),
                    );
                    return Ok(());
                }
                Err(err) => {
                    host::notify(
                        openidea_plugin::NotificationLevel::Warning,
                        "Project Workspace",
                        &format!(
                            "Cannot delete workspace '{name}': could not verify ownership of folder '{folder}' ({err}). Its manifest and worktrees were left in place."
                        ),
                    );
                    return Ok(());
                }
            }
        }
    }
    let ok = host::confirm(
        "Delete workspace",
        &format!(
            "Delete workspace '{name}'?\n\nThis removes its worktree folders (all files inside), \
             the branches it created with -b, the OpenIdea workspace files, and the saved record. \
             This cannot be undone."
        ),
    )?;
    if ok {
        delete_workspace(main, name)?;
    }
    Ok(())
}

/// Delete a saved workspace: run `git worktree remove --force` + `git branch
/// -D` for each worktree entry (open-mode entries have no artifacts), remove
/// the OpenIdea workspace folder, drop the workspace from storage, notify,
/// and refresh. Entries whose git step fails are reported; a workspace with
/// any failure keeps its record so the user can retry. Storage is removed
/// only when every entry succeeded (or had no artifacts), so a
/// partially-deleted workspace stays visible.
fn delete_workspace(main: &mut crate::Main, name: String) -> Result<(), Error> {
    let mut all = store::load_workspaces();
    let Some(ws) = all.iter().find(|w| w.name == name).cloned() else {
        // Already gone (double click, stale pane): nothing to do.
        main.state = refresh_state();
        return Ok(());
    };
    let task = host::begin_task("Deleting workspace", true);
    let total = ws.entries.len() as u32;
    let mut failures = Vec::new();
    let mut all_ok = true;
    let ws_folder = match ws.effective_folder() {
        Ok(folder) => folder,
        Err(err) => {
            failures.push((ws.name.clone(), err.to_string()));
            all_ok = false;
            String::new()
        }
    };
    let exclusive = if ws_folder.is_empty() {
        false
    } else {
        match folder_shared_with_other(&all, Some(&ws.name), &ws_folder) {
            Ok(false) => true,
            Ok(true) => {
                failures.push((
                    ws_folder.clone(),
                    "workspace folder resolves to the same directory as another workspace; manifest and worktrees left in place".into(),
                ));
                false
            }
            Err(err) => {
                failures.push((
                    ws_folder.clone(),
                    format!("could not verify workspace folder ownership: {err}; manifest and worktrees left in place"),
                ));
                false
            }
        }
    };
    let mut force_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    if exclusive {
        let (dirty, branch_risks, detached_head_risks, preflight_failures) =
            collect_cleanup_risks(&all, &ws.name, &ws_folder, &ws.entries, &task);
        if !preflight_failures.is_empty() {
            failures.extend(preflight_failures);
            all_ok = false;
        } else if !dirty.is_empty() || !branch_risks.is_empty() || !detached_head_risks.is_empty() {
            let operation = format!("Deleting workspace '{name}'");
            if !confirm_force_remove(&operation, &dirty, &branch_risks, &detached_head_risks)? {
                host::notify(
                    openidea_plugin::NotificationLevel::Warning,
                    "Project Workspace",
                    &cancel_force_notice(&operation, &dirty, &branch_risks, &detached_head_risks),
                );
                main.state = refresh_state();
                return Ok(());
            }
            for (project, _) in &dirty {
                force_paths.insert(project.clone());
            }
            for (project, _) in &branch_risks {
                force_paths.insert(project.clone());
            }
            for (project, _) in &detached_head_risks {
                force_paths.insert(project.clone());
            }
        }
    }
    if exclusive && all_ok {
        for (i, e) in ws.entries.iter().enumerate() {
            if task.is_cancelled() {
                all_ok = false;
                break;
            }
            task.report(i as u32, Some(total), Some(&e.project_path));
            if let Err(err) = delete_entry_owned(
                &all,
                &ws.name,
                &ws_folder,
                e,
                force_paths.contains(&e.project_path),
                &task,
            ) {
                if matches!(err, Error::Cancelled) {
                    all_ok = false;
                    break;
                }
                failures.push((e.project_path.clone(), err.to_string()));
                all_ok = false;
            }
        }
    } else {
        all_ok = false;
    }
    if all_ok {
        if let Err(rm_err) = workspace_file::remove_workspace_files(&ws_folder) {
            failures.push((
                workspace_file::workspace_dir_for_folder(&ws_folder)
                    .unwrap_or_else(|_| format!("workspace '{name}'")),
                rm_err.to_string(),
            ));
            all_ok = false;
        }
    }
    if all_ok {
        all.retain(|w| w.name != name);
        let _ = store::save_workspaces(&all);
    }
    notify_delete_result(&name, &failures);
    main.state = refresh_state();
    Ok(())
}

/// Notify the outcome of a delete. All clear → info; any failure → warning
/// listing the entries that could not be cleaned (the workspace record was
/// kept so the user can retry).
fn notify_delete_result(name: &str, failures: &[(String, String)]) {
    let (body, level) = if failures.is_empty() {
        (
            format!("Workspace '{name}' deleted."),
            openidea_plugin::NotificationLevel::Info,
        )
    } else {
        (
            format!(
                "Workspace '{name}' could not be fully deleted ({} failure(s), record kept):\n{}",
                failures.len(),
                failures.iter().map(|(n, e)| format!("• {n}: {e}")).collect::<Vec<_>>().join("\n")
            ),
            openidea_plugin::NotificationLevel::Warning,
        )
    };
    host::notify(level, "Project Workspace", &body);
}

/// Run git for each dialog entry (in its own repo via `git -C`), write an
/// OpenIdea workspace folder (`.openidea/workspace.json`), persist the
/// successful workspace, notify, and — when `open` is set ("保存并打开") —
/// open that workspace folder in a new window.
///
/// Worktree-mode entries require a branch name; an empty one is rejected as a
/// failure (the dialog disables its buttons, so this only guards against a
/// buggy page). The branch starts from `origin/<default>` (the remote main
/// branch, resolved best-effort per project); when the remote cannot be
/// resolved the branch starts from local HEAD instead. Open-mode entries run
/// no git at all.
fn create_workspace(main: &mut crate::Main, name: String, open: bool, entries: Vec<CreateEntry>) -> Result<(), Error> {
    let name = name.trim().to_string();
    if name.is_empty() || entries.is_empty() {
        return Ok(());
    }
    if let Err(err) = workspace_file::workspace_folder(&name) {
        host::notify(
            openidea_plugin::NotificationLevel::Warning,
            "Project Workspace",
            &format!("Cannot create workspace '{name}': {err}"),
        );
        main.state = refresh_state();
        return Ok(());
    }
    let all = store::load_workspaces();
    if workspace_name_taken(&all, None, &name) {
        host::notify(
            openidea_plugin::NotificationLevel::Warning,
            "Project Workspace",
            &format!("Workspace '{name}' already exists (workspace names are compared case-insensitively)."),
        );
        main.state = refresh_state();
        return Ok(());
    }
    // New workspaces get a random ASCII folder id independent of the display
    // name; verify on the actual filesystem that it collides with no record.
    let mut ws_folder = workspace_file::new_folder_id();
    let mut unique = false;
    for _ in 0..8 {
        match folder_shared_with_other(&all, None, &ws_folder) {
            Ok(false) => {
                unique = true;
                break;
            }
            Ok(true) => {
                ws_folder = workspace_file::new_folder_id();
            }
            Err(err) => {
                host::notify(
                    openidea_plugin::NotificationLevel::Warning,
                    "Project Workspace",
                    &format!("Cannot verify a unique workspace folder: {err}"),
                );
                main.state = refresh_state();
                return Ok(());
            }
        }
    }
    if !unique {
        host::notify(
            openidea_plugin::NotificationLevel::Warning,
            "Project Workspace",
            &format!("Cannot create workspace '{name}': could not allocate a unique folder identifier."),
        );
        main.state = refresh_state();
        return Ok(());
    }
    let task = host::begin_task("Creating workspace", true);
    let mut ok_entries = Vec::new();
    let mut failures = Vec::new();
    let total = entries.len() as u32;
    for (i, ce) in entries.iter().enumerate() {
        if task.is_cancelled() {
            break;
        }
        task.report(i as u32, Some(total), Some(&ce.name));
        match apply_dialog_entry(&ws_folder, ce, &task) {
            Ok(entry) => ok_entries.push(entry),
            Err(Error::Cancelled) => break,
            Err(e) => failures.push((ce.name.clone(), e.to_string())),
        }
    }
    persist_and_notify(&name, &ws_folder, open, ok_entries, failures);
    main.state = refresh_state();
    Ok(())
}

/// Turn one dialog row into a persisted entry, running git for worktree mode.
fn apply_dialog_entry(
    ws_folder: &str,
    ce: &CreateEntry,
    task: &host::Task,
) -> Result<crate::model::WorkspaceEntry, Error> {
    if ce.worktree && ce.branch.trim().is_empty() {
        return Err(Error::Invalid("branch name is required for worktree mode".into()));
    }
    let mut ce = ce.clone();
    ce.branch = ce.branch.trim().to_string();
    let entry = ce.to_entry(ws_folder)?;
    if let Some(rel) = entry.worktree_dir.as_deref() {
        // Verify containment and ownership before Git sees the destination.
        crate::git::recorded_worktree_abs(rel, &entry.project_path, ws_folder)?;
    }
    // `origin/<default>` matters only for a brand-new branch; other shapes
    // start from whatever git picks by itself.
    let base = if entry.create_branch {
        crate::git::remote_default(&entry.project_path, task)
    } else {
        None
    };
    let action = crate::git::plan(&entry, base.as_deref());
    crate::git::run(&action, &entry.project_path, task)?;
    Ok(entry)
}

/// Whether a saved entry still matches the dialog row (same project, mode,
/// and worktree branch). Unchanged rows skip git on update.
fn entry_matches_dialog(old: &crate::model::WorkspaceEntry, ce: &CreateEntry) -> bool {
    if old.project_path != ce.path {
        return false;
    }
    match (old.worktree_dir.is_some(), ce.worktree) {
        (false, false) => true,
        (true, true) => old.branch.as_deref().unwrap_or("") == ce.branch.trim(),
        _ => false,
    }
}

/// The branch name prefilled for projects newly added while editing a
/// workspace: the last saved branch name among its existing entries.
fn previous_branch(entries: &[crate::model::WorkspaceEntry]) -> String {
    entries
        .iter()
        .filter_map(|e| e.branch.as_deref())
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .last()
        .unwrap_or("")
        .to_string()
}

/// Existing workspace projects that already have a new branch name keep both
/// the worktree mode and the branch name when editing: even if a dialog
/// payload sends a different branch or switches the mode, the saved values
/// win.
fn keep_existing_branch(old: &crate::model::WorkspaceEntry, ce: &CreateEntry) -> CreateEntry {
    let mut next = ce.clone();
    if let Some(old_branch) = old.branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        if old.worktree_dir.is_some() {
            next.worktree = true;
        }
        next.branch = old_branch.to_string();
    }
    next
}

/// Apply dialog edits to a saved workspace: drop removed rows (and their
/// worktrees), create newly added or reconfigured rows, and update the
/// display name. The persistent workspace folder (and therefore every
/// worktree path) stays unchanged across a rename.
fn update_workspace(
    main: &mut crate::Main,
    original_name: String,
    name: String,
    open: bool,
    entries: Vec<CreateEntry>,
) -> Result<(), Error> {
    main.editing_workspace = None;
    let name = name.trim().to_string();
    if original_name.is_empty() || name.is_empty() || entries.is_empty() {
        return Ok(());
    }
    if let Err(err) = workspace_file::workspace_folder(&name) {
        host::notify(
            openidea_plugin::NotificationLevel::Warning,
            "Project Workspace",
            &format!("Cannot rename workspace to '{name}': {err}"),
        );
        main.state = refresh_state();
        return Ok(());
    }
    let mut all = store::load_workspaces();
    let Some(old) = all.iter().find(|w| w.name == original_name).cloned() else {
        return Ok(());
    };
    let stable_folder = match old.effective_folder() {
        Ok(folder) => folder,
        Err(err) => {
            host::notify(
                openidea_plugin::NotificationLevel::Warning,
                "Project Workspace",
                &format!("Cannot update workspace '{original_name}': {err}"),
            );
            main.state = refresh_state();
            return Ok(());
        }
    };
    match folder_shared_with_other(&all, Some(&old.name), &stable_folder) {
        Ok(false) => {}
        Ok(true) => {
            host::notify(
                openidea_plugin::NotificationLevel::Warning,
                "Project Workspace",
                &format!(
                    "Cannot update workspace '{original_name}': its folder '{stable_folder}' resolves to the same directory as another workspace. Its manifest and worktrees were left in place."
                ),
            );
            main.state = refresh_state();
            return Ok(());
        }
        Err(err) => {
            host::notify(
                openidea_plugin::NotificationLevel::Warning,
                "Project Workspace",
                &format!(
                    "Cannot update workspace '{original_name}': could not verify ownership of folder '{stable_folder}' ({err}). Its manifest and worktrees were left in place."
                ),
            );
            main.state = refresh_state();
            return Ok(());
        }
    }
    if name != original_name {
        if workspace_name_taken(&all, Some(&original_name), &name) {
            host::notify(
                openidea_plugin::NotificationLevel::Warning,
                "Project Workspace",
                &format!("Workspace '{name}' already exists."),
            );
            return Ok(());
        }
    }

    let task = host::begin_task("Updating workspace", true);
    let removal_entries: Vec<crate::model::WorkspaceEntry> = old
        .entries
        .iter()
        .filter(|old_entry| match entries.iter().find(|ce| ce.path == old_entry.project_path) {
            None => true,
            Some(ce) => !entry_matches_dialog(old_entry, &keep_existing_branch(old_entry, ce)),
        })
        .cloned()
        .collect();
    let (dirty, branch_risks, detached_head_risks, preflight_failures) =
        collect_cleanup_risks(&all, &old.name, &stable_folder, &removal_entries, &task);
    if !preflight_failures.is_empty() {
        let details = preflight_failures
            .iter()
            .map(|(n, e)| format!("• {n}: {e}"))
            .collect::<Vec<_>>()
            .join("\n");
        host::notify(
            openidea_plugin::NotificationLevel::Warning,
            "Project Workspace",
            &format!(
                "Workspace '{original_name}' was not updated; nothing was changed because some worktrees could not be cleaned up:\n{details}"
            ),
        );
        main.state = refresh_state();
        return Ok(());
    }
    let mut force_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    if !dirty.is_empty() || !branch_risks.is_empty() || !detached_head_risks.is_empty() {
        let operation = format!("Updating workspace '{original_name}'");
        if !confirm_force_remove(&operation, &dirty, &branch_risks, &detached_head_risks)? {
            host::notify(
                openidea_plugin::NotificationLevel::Warning,
                "Project Workspace",
                &cancel_force_notice(&operation, &dirty, &branch_risks, &detached_head_risks),
            );
            main.state = refresh_state();
            return Ok(());
        }
        for (project, _) in &dirty {
            force_paths.insert(project.clone());
        }
        for (project, _) in &branch_risks {
            force_paths.insert(project.clone());
        }
        for (project, _) in &detached_head_risks {
            force_paths.insert(project.clone());
        }
    }
    let mut next_entries = Vec::new();
    let mut failures = Vec::new();
    let total = (old.entries.len() + entries.len()) as u32;
    let mut step = 0u32;

    for old_entry in &old.entries {
        if task.is_cancelled() {
            break;
        }
        task.report(step, Some(total), Some(&old_entry.project_path));
        step += 1;
        let wanted = entries
            .iter()
            .find(|ce| ce.path == old_entry.project_path)
            .map(|ce| keep_existing_branch(old_entry, ce));
        match wanted {
            None => match delete_entry_owned(
                &all,
                &old.name,
                &stable_folder,
                old_entry,
                force_paths.contains(&old_entry.project_path),
                &task,
            ) {
                Ok(()) => {}
                Err(Error::Cancelled) => {
                    next_entries.push(old_entry.clone());
                    break;
                }
                Err(e) => {
                    failures.push((ui::basename(&old_entry.project_path), e.to_string()));
                    next_entries.push(old_entry.clone());
                }
            },
            Some(ce) if entry_matches_dialog(old_entry, &ce) => {
                next_entries.push(old_entry.clone());
            }
            Some(ce) => match delete_entry_owned(
                &all,
                &old.name,
                &stable_folder,
                old_entry,
                force_paths.contains(&old_entry.project_path),
                &task,
            ) {
                Ok(()) => match apply_dialog_entry(&stable_folder, &ce, &task) {
                    Ok(entry) => next_entries.push(entry),
                    Err(Error::Cancelled) => break,
                    Err(e) => failures.push((ce.name.clone(), e.to_string())),
                },
                Err(Error::Cancelled) => {
                    next_entries.push(old_entry.clone());
                    break;
                }
                Err(e) => {
                    failures.push((ce.name.clone(), e.to_string()));
                    next_entries.push(old_entry.clone());
                }
            },
        }
    }

    for ce in &entries {
        if task.is_cancelled() {
            break;
        }
        if old.entries.iter().any(|e| e.project_path == ce.path) {
            continue;
        }
        task.report(step, Some(total), Some(&ce.name));
        step += 1;
        match apply_dialog_entry(&stable_folder, ce, &task) {
            Ok(entry) => next_entries.push(entry),
            Err(Error::Cancelled) => break,
            Err(e) => failures.push((ce.name.clone(), e.to_string())),
        }
    }

    let final_name = name.clone();

    if next_entries.is_empty() {
        host::notify(
            openidea_plugin::NotificationLevel::Warning,
            "Project Workspace",
            &format!("Workspace '{original_name}' was not updated: no projects remain."),
        );
        main.state = refresh_state();
        return Ok(());
    }

    if let Some(slot) = all.iter_mut().find(|w| w.name == original_name) {
        slot.name = final_name.clone();
        slot.folder = stable_folder.clone();
        slot.entries = next_entries.clone();
    }
    let _ = store::save_workspaces(&all);

    let wrote_manifest = match workspace_file::write_manifest(&stable_folder, &final_name, &next_entries) {
        Ok(()) => true,
        Err(write_err) => {
            host::notify(
                openidea_plugin::NotificationLevel::Warning,
                "Project Workspace",
                &format!(
                    "Workspace '{final_name}' was saved, but writing .openidea/workspace.json failed: {write_err}"
                ),
            );
            false
        }
    };
    if open {
        if wrote_manifest {
            if let Ok(dir) = workspace_file::workspace_dir_for_folder(&stable_folder) {
                let _ = host::open_project(&dir, true);
            }
        } else {
            for e in &next_entries {
                let _ = host::open_project(&workspace_file::entry_root(e), true);
            }
        }
    }

    let body = if failures.is_empty() {
        format!("Workspace '{final_name}' updated.")
    } else {
        format!(
            "Workspace '{final_name}' updated with {} failure(s):\n{}",
            failures.len(),
            failures.iter().map(|(n, e)| format!("• {n}: {e}")).collect::<Vec<_>>().join("\n")
        )
    };
    host::notify(
        if failures.is_empty() {
            openidea_plugin::NotificationLevel::Info
        } else {
            openidea_plugin::NotificationLevel::Warning
        },
        "Project Workspace",
        &body,
    );
    main.state = refresh_state();
    Ok(())
}

fn persist_and_notify(
    name: &str,
    folder: &str,
    open: bool,
    ok_entries: Vec<crate::model::WorkspaceEntry>,
    failures: Vec<(String, String)>,
) {
    if !ok_entries.is_empty() {
        let ws = crate::model::Workspace {
            name: name.to_string(),
            folder: folder.to_string(),
            created_at: 0,
            entries: ok_entries,
        };
        let mut all = store::load_workspaces();
        all.push(ws.clone());
        let _ = store::save_workspaces(&all);
        let wrote_manifest = match workspace_file::write_manifest(folder, name, &ws.entries) {
            Ok(()) => true,
            Err(write_err) => {
                host::notify(
                    openidea_plugin::NotificationLevel::Warning,
                    "Project Workspace",
                    &format!(
                        "Workspace '{name}' was saved, but writing .openidea/workspace.json failed: {write_err}"
                    ),
                );
                false
            }
        };
        if open {
            // Prefer the workspace folder so OpenIdea loads every linked
            // project in one window. Fall back to per-entry opens when the
            // manifest could not be written.
            if wrote_manifest {
                if let Ok(dir) = workspace_file::workspace_dir_for_folder(folder) {
                    let _ = host::open_project(&dir, true);
                }
            } else {
                for e in &ws.entries {
                    let _ = host::open_project(&workspace_file::entry_root(e), true);
                }
            }
        }
    }
    let body = if failures.is_empty() {
        format!("Workspace '{name}' created.")
    } else {
        format!(
            "Workspace '{name}' created with {} failure(s):\n{}",
            failures.len(),
            failures
                .iter()
                .map(|(n, e)| format!("• {n}: {e}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    let level = if failures.is_empty() {
        openidea_plugin::NotificationLevel::Info
    } else {
        openidea_plugin::NotificationLevel::Warning
    };
    host::notify(level, "Project Workspace", &body);
}

/// Paths that appear only because the user added them via Add Project.
/// A path that is also in the current scan stays listed after a manual
/// remove, so it is not marked removable.
fn removable_manual_paths() -> std::collections::HashSet<String> {
    let (scanned, _) = scanner::scan_all(&[settings::scan_root()]);
    let scanned: std::collections::HashSet<String> = scanned.into_iter().map(|p| p.path).collect();
    manual::manual_projects()
        .into_iter()
        .map(|p| p.path)
        .filter(|path| !scanned.contains(path))
        .collect()
}

/// Drop a manually-added project from storage and refresh the pane.
/// Scanned-only paths are ignored so a stale frame cannot hide a scanned
/// project. Files on disk are left untouched.
fn remove_manual_project(main: &mut crate::Main, path: &str) -> Result<(), Error> {
    let path = path.trim();
    if path.is_empty() {
        return Ok(());
    }
    if !removable_manual_paths().contains(path) {
        return Ok(());
    }
    manual::remove_manual_project(path)?;
    main.state = refresh_state();
    Ok(())
}

/// Pick one directory and add it as a manually-added project.
///
/// `pick_directory` opens the native OS dialog and needs no `fs.read` grant —
/// the user's choice is trusted. The path is persisted so it survives across
/// sessions. Dismissing the dialog (`Ok(None)`) is silent.
fn add_project(main: &mut crate::Main) -> Result<(), Error> {
    let path = host::pick_directory("Pick a project folder", None)?;
    if let Some(p) = path {
        manual::add_manual_project(&p)?;
        main.state = refresh_state();
    }
    Ok(())
}

/// Same pick-and-persist as the Projects pane `+`, then refresh that pane and
/// send the dialog an updated project list with `select` set so the page
/// auto-checks the folder the user just added.
fn add_project_from_dialog(main: &mut crate::Main, view: &str) -> Result<(), Error> {
    let path = host::pick_directory("Pick a project folder", None)?;
    let Some(p) = path else {
        return Ok(());
    };
    let picked = p.trim().trim_end_matches('/').to_string();
    if picked.is_empty() {
        return Ok(());
    }
    manual::add_manual_project(&picked)?;
    main.state = refresh_state();
    host::refresh_view(VIEW_ID);
    host::post_view_message(view, &dialog_init_payload(main, Some(&picked)).to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;
    use openidea_plugin::views::ViewEvent;

    fn proj(n: &str) -> Project {
        Project { path: format!("/r/{}", n), name: n.into() }
    }

    fn ok_proc() -> openidea_plugin::ProcessOutput {
        openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() }
    }

    /// Host grants for creating / opening / deleting an OpenIdea workspace
    /// folder. The mock treats a directory as existing only when a grant names
    /// it or a file lives under it, so `fs.write` is granted on the manifest
    /// directory as well as the workspaces root. `fs.read` is scoped to the
    /// manifest directory (not the workspaces root) so tests that delete a
    /// workspace are not affected by the mock's no-op `rm` leaving the
    /// manifest file behind for recovery scanning.
    fn install_workspace_host(ws_name: &str) -> MockHost {
        crate::workspace_file::set_test_folder_id(Some(ws_name.to_string()));
        let root = crate::settings::workspaces_root();
        let write_root = format!("fs.write:{root}");
        let read_meta = format!("fs.read:{root}/{ws_name}/.openidea");
        let write_meta = format!("fs.write:{root}/{ws_name}/.openidea");
        let write_branch = format!("fs.write:{root}/{ws_name}/.project_workspace");
        let mock = MockHost::install().with_capabilities(&[
            "process:git",
            "process:mkdir",
            "process:rm",
            "storage",
            write_root.as_str(),
            read_meta.as_str(),
            write_meta.as_str(),
            write_branch.as_str(),
        ]);
        mock.on_process("mkdir", |_, _| Ok(ok_proc()));
        mock.on_process("rm", |_, _| Ok(ok_proc()));
        mock
    }

    fn norm_case(path: &str) -> String {
        path.to_lowercase()
    }

    fn norm_nfc(path: &str) -> String {
        path.to_lowercase().replace("e\u{301}", "\u{e9}")
    }

    /// Host grants plus a tiny stateful directory mock whose keys pass through
    /// `norm`, so tests can simulate case-insensitive or normalization-alias
    /// filesystems for `mkdir`/`rm -d` probes.
    fn install_workspace_host_normalized(ws_name: &str, norm: fn(&str) -> String) -> MockHost {
        crate::workspace_file::set_test_folder_id(Some(ws_name.to_string()));
        let root = crate::settings::workspaces_root();
        let write_root = format!("fs.write:{root}");
        let read_meta = format!("fs.read:{root}/{ws_name}/.openidea");
        let write_meta = format!("fs.write:{root}/{ws_name}/.openidea");
        let write_branch = format!("fs.write:{root}/{ws_name}/.project_workspace");
        let mock = MockHost::install().with_capabilities(&[
            "process:git",
            "process:mkdir",
            "process:rm",
            "storage",
            write_root.as_str(),
            read_meta.as_str(),
            write_meta.as_str(),
            write_branch.as_str(),
        ]);
        let dirs: std::rc::Rc<std::cell::RefCell<std::collections::HashSet<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashSet::new()));
        let mk_dirs = dirs.clone();
        mock.on_process("mkdir", move |args, _| {
            let path = args.last().cloned().unwrap_or_default();
            if args.first().map(String::as_str) == Some("-p") {
                mk_dirs.borrow_mut().insert(norm(&path));
                return Ok(ok_proc());
            }
            let key = norm(&path);
            if !mk_dirs.borrow_mut().insert(key) {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: format!("mkdir: {path}: File exists"),
                });
            }
            Ok(ok_proc())
        });
        mock.on_process("rm", move |args, _| {
            if args.first().map(String::as_str) == Some("-d") {
                if let Some(path) = args.last() {
                    dirs.borrow_mut().remove(&norm(path));
                }
            }
            Ok(ok_proc())
        });
        mock
    }

    fn read_manifest(ws_name: &str) -> serde_json::Value {
        let text = host::fs::read_file(&crate::workspace_file::manifest_path(ws_name).unwrap()).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn known_projects(paths: &[&str]) {
        for path in paths {
            crate::manual::add_manual_project(path).unwrap();
        }
    }

    #[test]
    fn refresh_state_message_when_nothing_found() {
        // No projects and no workspaces: still a Projects pane (toolbar
        // reachable) but items/workspaces empty.
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let s = refresh_state();
        assert!(matches!(s, ViewState::Projects { ref items, ref workspaces, .. } if items.is_empty() && workspaces.is_empty()));
    }

    #[test]
    fn refresh_from_empty_picks_up_new_scanned_folder() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.render(VIEW_ID, None, &inv).unwrap();
        assert!(matches!(&main.state, ViewState::Projects { items, .. } if items.is_empty()));
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"refresh"}"#.into()), &inv).unwrap();
        assert!(matches!(&main.state, ViewState::Projects { items, .. } if !items.is_empty()));
    }

    #[test]
    fn refresh_state_projects_when_scanned() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        _m.add_external_file(&format!("{}/b/.keep", settings::scan_root()), "");
        let ViewState::Projects { items, failures, .. } = refresh_state() else { panic!() };
        assert_eq!(items.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert!(failures.is_empty());
    }

    #[test]
    fn refresh_state_reports_denied_scan_root() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        crate::manual::add_manual_project("/opt/only-manual").unwrap();
        let ViewState::Projects { items, failures, .. } = refresh_state() else { panic!() };
        assert_eq!(items.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), vec!["only-manual"]);
        assert_eq!(failures.len(), 1);
    }

    #[test]
    fn refresh_rescans_after_new_folder_appears() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.render(VIEW_ID, None, &inv).unwrap();
        _m.add_external_file(&format!("{}/b/.keep", settings::scan_root()), "");
        main.state = ViewState::Loading;
        main.render(VIEW_ID, None, &inv).unwrap();
        let ViewState::Projects { items, .. } = &main.state else { panic!() };
        assert_eq!(items.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), vec!["a", "b"]);
    }

    #[test]
    fn open_message_opens_project_in_new_window() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        let mut main = crate::Main::default();
        main.state = refresh_state();
        let inv = _m.invocation();
        main.render(VIEW_ID, None, &inv).unwrap();
        let scanned_path = format!("{}/a", settings::scan_root());
        main.handle(VIEW_ID, ViewEvent::Message(format!(r#"{{"t":"open","path":"{}"}}"#, scanned_path)), &inv).unwrap();
        let opened = _m.opened_projects();
        assert!(opened.iter().any(|(p, nw)| *p == scanned_path && *nw));
    }

    #[test]
    fn new_workspace_message_reveals_dialog() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"new-workspace"}"#.into()), &inv).unwrap();
        assert!(_m.revealed_views().iter().any(|v| v == DIALOG_ID), "dialog revealed");
        // The projects pane is untouched (still Projects, no refresh churn).
        assert!(matches!(main.state, ViewState::Projects { .. }));
    }

    #[test]
    fn dialog_ready_gets_project_list() {
        // The dialog page asks for data on load; the plugin answers with the
        // full project list plus the saved workspace names (the page disables
        // its Create button on a duplicate name — front-end pre-check).
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        let mut all = crate::store::load_workspaces();
        all.push(crate::model::Workspace { name: "ws1".into(), folder: "ws1".into(), created_at: 0, entries: vec![] });
        let _ = crate::store::save_workspaces(&all);
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.handle(DIALOG_ID, ViewEvent::Message(r#"{"t":"ready"}"#.into()), &inv).unwrap();
        let msgs = _m.view_messages();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].0, DIALOG_ID);
        let v: serde_json::Value = serde_json::from_str(&msgs[0].1).unwrap();
        assert_eq!(v["t"], "init");
        assert_eq!(v["projects"][0]["name"], "a");
        assert_eq!(v["projects"][0]["path"], format!("{}/a", settings::scan_root()));
        assert_eq!(v["workspaceNames"][0], "ws1", "saved names for the duplicate check");
        assert!(
            !_m.refreshed_views().iter().any(|v| v == VIEW_ID),
            "ready only feeds the dialog; the projects pane did not change"
        );
    }

    #[test]
    fn dialog_add_picks_persists_and_asks_page_to_select() {
        // The Available-projects + button uses the same pick flow as the
        // Projects pane: persist the folder, refresh the pane, and tell the
        // dialog to auto-check the new path.
        let _m = MockHost::install().with_capabilities(&["storage"]);
        store::set_add_project_hint_dismissed(true).unwrap();
        _m.answer_next_prompt(Some(&["/Users/x/picked"]));
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(DIALOG_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        assert!(crate::manual::manual_projects().iter().any(|p| p.path == "/Users/x/picked"));
        let ViewState::Projects { items, .. } = &main.state else { panic!() };
        assert!(items.iter().any(|p| p.path == "/Users/x/picked"), "Projects pane state includes the new folder");
        assert!(_m.refreshed_views().iter().any(|v| v == VIEW_ID), "Projects pane refreshed");
        let msgs = _m.view_messages();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].0, DIALOG_ID);
        let v: serde_json::Value = serde_json::from_str(&msgs[0].1).unwrap();
        assert_eq!(v["t"], "init");
        assert_eq!(v["select"], "/Users/x/picked");
        assert!(v["projects"].as_array().unwrap().iter().any(|p| p["path"] == "/Users/x/picked"));
    }

    #[test]
    fn dialog_add_cancel_is_silent() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        store::set_add_project_hint_dismissed(true).unwrap();
        _m.answer_next_prompt(None);
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(DIALOG_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        assert!(crate::manual::manual_projects().is_empty());
        assert!(_m.view_messages().is_empty());
        assert!(_m.refreshed_views().is_empty());
    }

    #[test]
    fn dialog_create_runs_git_from_origin_main_and_persists() {
        // Two worktree entries: each runs fetch (ignored result), resolves
        // origin/main, then `worktree add -b <branch> <dir> origin/main`.
        let _m = install_workspace_host("ws");
        known_projects(&["/r/a", "/r/b"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: if joined.contains("symbolic-ref") { "origin/main\n".into() } else { String::new() },
                stderr: String::new(),
            })
        });
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"ws","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"},
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();

        let runs = _m.process_runs();
        let worktree_adds: Vec<_> = runs.iter().filter(|r| r.args.contains(&"add".to_string())).collect();
        assert_eq!(worktree_adds.len(), 1, "only the worktree entry runs worktree add");
        let expected_dir = format!("{}/ws/a", crate::settings::workspaces_root());
        assert_eq!(
            worktree_adds[0].args,
            vec!["-C", "/r/a", "worktree", "add", "-b", "a-ws", &expected_dir, "origin/main"],
            "new branch starts from the remote main branch; dir under the workspaces root"
        );
        assert!(runs.iter().any(|r| r.args.contains(&"fetch".to_string())), "fetch ran before add");

        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].name, "ws");
        assert_eq!(workspaces[0].folder, "ws", "new workspace stores a persistent folder identifier");
        assert_eq!(workspaces[0].entries.len(), 2, "both entries persisted (open entry has no git work)");
        let open_entry = workspaces[0].entries.iter().find(|e| e.project_path == "/r/b").unwrap();
        assert_eq!(open_entry.worktree_dir, None, "open mode stores no worktree");
        let manifest = read_manifest("ws");
        assert_eq!(manifest["version"], 1);
        assert_eq!(manifest["name"], "ws");
        let projects: Vec<&str> =
            manifest["projects"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
        assert_eq!(projects, vec![expected_dir.as_str(), "/r/b"], "workspace.json lists worktree + open paths");
        assert_eq!(_m.notifications().len(), 1);
        assert!(_m.opened_projects().is_empty(), "open=false does not open anything");
        assert!(
            _m.refreshed_views().iter().any(|v| v == VIEW_ID),
            "creating a workspace must refresh the projects pane so the new item appears"
        );
        assert!(
            matches!(&main.state, ViewState::Projects { workspaces, .. } if workspaces.iter().any(|w| w.name == "ws")),
            "in-memory state includes the new workspace"
        );
    }

    #[test]
    fn dialog_create_open_true_opens_workspace_folder() {
        // "保存并打开": open the OpenIdea workspace folder once, so every
        // linked project loads in that window.
        let _m = install_workspace_host("ws");
        known_projects(&["/r/a", "/r/b"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: if joined.contains("symbolic-ref") { "origin/main\n".into() } else { String::new() },
                stderr: String::new(),
            })
        });
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"ws","open":true,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"},
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let opened = _m.opened_projects();
        let expected_dir = crate::workspace_file::workspace_dir("ws").unwrap();
        assert_eq!(opened.len(), 1, "the workspace folder opens once");
        assert_eq!(opened[0].0, expected_dir);
        assert!(opened[0].1, "workspace opens in a new window");
        assert!(
            opened[0].0.starts_with('/'),
            "open_project rejects a leading ~; every opened path must be absolute"
        );
        assert!(
            !expected_dir.contains("/~/") && !expected_dir.starts_with("~/"),
            "workspace dir must not keep a literal ~"
        );
    }

    #[test]
    fn dialog_create_rejects_empty_branch_worktree_rows() {
        // A worktree row with an empty branch name fails without running git
        // (the dialog disables its buttons, so this only guards a buggy page);
        // open-mode rows in the same payload still work.
        let _m = install_workspace_host("ws");
        known_projects(&["/r/a", "/r/b"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"ws","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":""},
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"add".to_string())), "no worktree add for the empty-branch row");
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces.len(), 1, "the open-mode entry is still saved");
        assert_eq!(workspaces[0].entries.len(), 1);
        assert_eq!(workspaces[0].entries[0].project_path, "/r/b");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
    }

    #[test]
    fn dialog_create_falls_back_to_local_head_without_remote() {
        // fetch and symbolic-ref both fail: the branch starts from local HEAD
        // (no start-point argument).
        let _m = install_workspace_host("ws");
        known_projects(&["/r/a"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(1), stdout: String::new(), stderr: "no remote".into() })
        });
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"ws","open":false,"entries":[{"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        let add = runs.iter().find(|r| r.args.contains(&"add".to_string())).unwrap();
        let expected_dir = format!("{}/ws/a", crate::settings::workspaces_root());
        assert_eq!(add.args, vec!["-C", "/r/a", "worktree", "add", "-b", "a-ws", &expected_dir]);
    }

    #[test]
    fn dialog_create_failure_persists_nothing_and_warns() {
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        known_projects(&["/r/a", "/r/b"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(1), stdout: String::new(), stderr: "worktree exists".into() })
        });
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"ws","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"},
            {"path":"/r/b","name":"b","worktree":true,"branch":"b-ws"}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        assert_eq!(_m.process_runs().len(), 2 * 3, "per entry: fetch + symbolic-ref + add");
        assert!(crate::store::load_workspaces().is_empty(), "nothing persisted on failure");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
    }

    #[test]
    fn dialog_create_with_no_name_or_entries_is_ignored() {
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        let mut main = crate::Main::default();
        main.handle(DIALOG_ID, ViewEvent::Message(r#"{"t":"create","name":"","entries":[]}"#.into()), &_m.invocation()).unwrap();
        assert!(_m.process_runs().is_empty());
        assert!(_m.notifications().is_empty());
    }

    #[test]
    fn dialog_create_only_accepts_known_projects_and_uses_known_names() {
        // Unknown paths from the page are ignored, and the worktree folder
        // name comes from the plugin's known project list even if the page
        // sends a traversal name.
        let _m = install_workspace_host("ws");
        known_projects(&["/r/a"]);
        git_ok(&_m);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"ws","open":false,"entries":[
            {"path":"/r/a","name":"../../evil","worktree":true,"branch":"a-ws"},
            {"path":"/etc/passwd","name":"passwd","worktree":true,"branch":"evil"}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let adds: Vec<_> = _m.process_runs().into_iter().filter(|r| r.args.contains(&"add".to_string())).collect();
        assert_eq!(adds.len(), 1, "unknown project path is ignored");
        let expected_dir = format!("{}/ws/a", crate::settings::workspaces_root());
        assert_eq!(adds[0].args, vec!["-C", "/r/a", "worktree", "add", "-b", "a-ws", &expected_dir, "origin/main"]);
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 1);
        assert_eq!(workspaces[0].entries[0].worktree_dir.as_deref(), Some("ws/a"));
    }

    #[test]
    fn dialog_create_rejects_traversal_workspace_name() {
        let _m = install_workspace_host("ws");
        known_projects(&["/r/a"]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"../escape","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        assert!(_m.process_runs().is_empty(), "invalid workspace name must not run Git");
        assert!(crate::store::load_workspaces().is_empty());
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
    }

    #[test]
    fn dialog_create_rejects_case_insensitive_duplicate_workspace() {
        // On a case-insensitive filesystem "Foo" and "foo" would be the same
        // directory. Rust must reject the duplicate before running Git.
        let _m = MockHost::install().with_capabilities(&["storage"]);
        known_projects(&["/r/a"]);
        seed_workspace("Foo", vec![open_entry("/r/a")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"foo","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        assert!(_m.process_runs().is_empty(), "duplicate folder must not run Git");
        assert_eq!(crate::store::load_workspaces().len(), 1, "no second record is persisted");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("case-insensitively"));
    }

    #[test]
    fn dialog_create_uses_random_folder_id_independent_of_display_name() {
        let folder = "ws-0123456789abcdef0123456789abcdef";
        crate::workspace_file::set_test_folder_id(Some(folder.into()));
        let root = crate::settings::workspaces_root();
        let write_root = format!("fs.write:{root}");
        let read_root = format!("fs.read:{root}");
        let write_meta = format!("fs.write:{root}/{folder}/.openidea");
        let write_branch = format!("fs.write:{root}/{folder}/.project_workspace");
        let _m = MockHost::install().with_capabilities(&[
            "process:git",
            "process:mkdir",
            "process:rm",
            "storage",
            write_root.as_str(),
            read_root.as_str(),
            write_meta.as_str(),
            write_branch.as_str(),
        ]);
        _m.on_process("mkdir", |_, _| Ok(ok_proc()));
        _m.on_process("rm", |_, _| Ok(ok_proc()));
        known_projects(&["/r/a"]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"create","name":"My Workspace","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":false,"branch":""}]}"#;
        main.handle(DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].name, "My Workspace");
        assert_eq!(workspaces[0].folder, folder, "folder id is independent of the display name");
        let manifest = read_manifest(folder);
        assert_eq!(manifest["name"], "My Workspace");
        assert!(
            crate::workspace_file::workspace_dir_for_folder(folder).unwrap().ends_with(folder),
            "manifest lives under the random folder id, not the display name"
        );
        crate::workspace_file::set_test_folder_id(None);
    }

    #[test]
    fn dialog_update_rejects_traversal_rename() {
        let _m = install_workspace_host("ws");
        git_ok(&_m);
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"../escape","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        assert!(!_m.process_runs().iter().any(|r| r.program == "git"), "invalid rename must not run Git");
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].name, "ws");
        assert_eq!(workspaces[0].entries[0].worktree_dir.as_deref(), Some("ws/a"));
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
    }

    #[test]
    fn dialog_closed_event_is_ignored() {
        // Cancel/Escape close the dialog; the page owned the draft, so a
        // closed event is a no-op.
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(DIALOG_ID, ViewEvent::Other { kind: "closed".into(), data: "{}".into() }, &_m.invocation()).unwrap();
        assert!(matches!(main.state, ViewState::Projects { .. }));
    }

    fn seed_workspace(name: &str, entries: Vec<crate::model::WorkspaceEntry>) {
        let mut all = crate::store::load_workspaces();
        all.push(crate::model::Workspace { name: name.into(), folder: name.into(), created_at: 0, entries });
        crate::store::save_workspaces(&all).unwrap();
    }

    fn git_ok(mock: &MockHost) {
        mock.on_process("git", |args, _| {
            let joined = args.join(" ");
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: if joined.contains("symbolic-ref") { "origin/main\n".into() } else { String::new() },
                stderr: String::new(),
            })
        });
    }

    #[test]
    fn ws_edit_reveals_edit_dialog() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        seed_workspace("ws1", vec![]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-edit","name":"ws1"}"#.into()), &inv).unwrap();
        assert_eq!(main.editing_workspace.as_deref(), Some("ws1"));
        assert!(_m.revealed_views().iter().any(|v| v == EDIT_DIALOG_ID), "edit dialog revealed");
    }

    #[test]
    fn edit_dialog_ready_prefills_saved_workspace() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        seed_workspace(
            "ws1",
            vec![crate::model::WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws1/a".into()),
                branch: Some("a-ws".into()),
                create_branch: true,
            }],
        );
        let inv = _m.invocation();
        let mut main =
            crate::Main { state: refresh_state(), editing_workspace: Some("ws1".into()), ..Default::default() };
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(r#"{"t":"ready"}"#.into()), &inv).unwrap();
        let msgs = _m.view_messages();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].0, EDIT_DIALOG_ID);
        let v: serde_json::Value = serde_json::from_str(&msgs[0].1).unwrap();
        assert_eq!(v["t"], "init");
        assert_eq!(v["edit"]["name"], "ws1");
        assert_eq!(v["edit"]["entries"][0]["path"], "/r/a");
        assert_eq!(v["edit"]["entries"][0]["worktree"], true);
        assert_eq!(v["edit"]["entries"][0]["branch"], "a-ws");
        assert_eq!(v["edit"]["defaultBranch"], "a-ws", "previous branch prefills newly added rows");
        assert!(
            v["workspaceNames"].as_array().unwrap().iter().all(|n| n != "ws1"),
            "current name is excluded from the duplicate check so keeping it is allowed"
        );
    }

    #[test]
    fn edit_dialog_ready_default_branch_is_last_saved_branch() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        seed_workspace(
            "ws1",
            vec![
                open_entry("/r/b"),
                wt_entry("/r/a", "ws1/a", "feat/old"),
                wt_entry("/r/c", "ws1/c", "feat/last"),
            ],
        );
        let inv = _m.invocation();
        let mut main =
            crate::Main { state: refresh_state(), editing_workspace: Some("ws1".into()), ..Default::default() };
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(r#"{"t":"ready"}"#.into()), &inv).unwrap();
        let msgs = _m.view_messages();
        let v: serde_json::Value = serde_json::from_str(&msgs[0].1).unwrap();
        assert_eq!(v["edit"]["defaultBranch"], "feat/last");
    }

    #[test]
    fn dialog_update_adds_new_worktree_and_keeps_unchanged() {
        let _m = install_workspace_host("ws");
        known_projects(&["/r/b"]);
        git_ok(&_m);
        seed_workspace(
            "ws",
            vec![crate::model::WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws/a".into()),
                branch: Some("a-ws".into()),
                create_branch: true,
            }],
        );
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"},
            {"path":"/r/b","name":"b","worktree":true,"branch":"b-ws"}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let adds: Vec<_> = _m.process_runs().into_iter().filter(|r| r.args.contains(&"add".to_string())).collect();
        assert_eq!(adds.len(), 1, "only the new project runs worktree add");
        assert!(adds[0].args.contains(&"/r/b".to_string()));
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2);
        assert!(workspaces[0].entries.iter().any(|e| e.project_path == "/r/b"));
    }

    #[test]
    fn dialog_update_ignores_branch_change_for_existing_project() {
        // Existing projects' branch names are immutable: a changed branch in
        // the update payload is ignored (saved branch wins, no git work), while
        // a newly added project keeps its own branch.
        let _m = install_workspace_host("ws");
        known_projects(&["/r/b"]);
        git_ok(&_m);
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"hacked-name"},
            {"path":"/r/b","name":"b","worktree":true,"branch":"b-new"}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(
            !runs.iter().any(|r| r.args.contains(&"remove".to_string())),
            "existing worktree is not removed for a rejected branch change"
        );
        let adds: Vec<_> = runs.iter().filter(|r| r.args.contains(&"add".to_string())).collect();
        assert_eq!(adds.len(), 1, "only the newly added project runs worktree add");
        assert!(adds[0].args.contains(&"/r/b".to_string()));
        assert!(adds[0].args.contains(&"b-new".to_string()));
        let workspaces = crate::store::load_workspaces();
        let a = workspaces[0].entries.iter().find(|e| e.project_path == "/r/a").unwrap();
        assert_eq!(a.branch.as_deref(), Some("a-ws"), "existing branch name is kept");
        assert_eq!(a.worktree_dir.as_deref(), Some("ws/a"));
        let b = workspaces[0].entries.iter().find(|e| e.project_path == "/r/b").unwrap();
        assert_eq!(b.branch.as_deref(), Some("b-new"), "new project branch is accepted");
    }

    #[test]
    fn dialog_update_ignores_mode_switch_for_existing_branch_project() {
        // A project that already has a new branch name is locked to worktree
        // mode: switching it to open mode in a payload is ignored and its
        // worktree/branch are kept.
        let _m = install_workspace_host("ws");
        git_ok(&_m);
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        assert!(
            !_m.process_runs().iter().any(|r| r.program == "git"),
            "no git cleanup or recreation for a rejected mode switch"
        );
        let workspaces = crate::store::load_workspaces();
        let a = &workspaces[0].entries[0];
        assert_eq!(a.worktree_dir.as_deref(), Some("ws/a"), "existing worktree mode is kept");
        assert_eq!(a.branch.as_deref(), Some("a-ws"), "existing branch name is kept");
    }

    #[test]
    fn dialog_update_removes_dropped_worktree() {
        let _m = install_workspace_host("ws");
        git_ok(&_m);
        seed_workspace(
            "ws",
            vec![
                crate::model::WorkspaceEntry {
                    project_path: "/r/a".into(),
                    worktree_dir: Some("ws/a".into()),
                    branch: Some("a-ws".into()),
                    create_branch: true,
                },
                crate::model::WorkspaceEntry {
                    project_path: "/r/b".into(),
                    worktree_dir: None,
                    branch: None,
                    create_branch: false,
                },
            ],
        );
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(
            runs.iter().any(|r| r.args.contains(&"remove".to_string()) && r.args.contains(&"/r/a".to_string())),
            "dropped worktree entry is removed"
        );
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 1);
        assert_eq!(workspaces[0].entries[0].project_path, "/r/b");
    }

    #[test]
    fn dialog_update_refuses_to_drop_worktree_with_uncommitted_changes() {
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() });
            }
            if joined.contains("status") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: " M dirty.txt\n?? untracked.txt\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: if joined.contains("symbolic-ref") { "origin/main\n".into() } else { String::new() },
                stderr: String::new(),
            })
        });
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string())), "dirty worktree is not removed");
        assert!(!runs.iter().any(|r| r.args.contains(&"-D".to_string())), "its branch is not deleted");
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2, "the dirty project is kept in the workspace");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(body.contains("uncommitted changes") && body.contains("dirty.txt") && body.contains("untracked.txt"));
    }

    #[test]
    fn dialog_update_refuses_to_drop_worktree_with_ignored_local_files() {
        // A worktree containing only Git-ignored files (for example a local
        // env config) must also be kept when editing removes the project.
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() });
            }
            if joined.contains("status") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "!! .env.local\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: if joined.contains("symbolic-ref") { "origin/main\n".into() } else { String::new() },
                stderr: String::new(),
            })
        });
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string())), "worktree with ignored file is not removed");
        assert!(!runs.iter().any(|r| r.args.contains(&"-D".to_string())), "its branch is not deleted");
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2, "the project with ignored local files is kept in the workspace");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(body.contains("ignored local files") && body.contains(".env.local"));
    }

    #[test]
    fn dialog_update_force_removes_dirty_worktree_after_confirmation() {
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() });
            }
            if joined.contains("status") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: " M dirty.txt\n?? untracked.txt\n!! .env.local\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        _m.answer_next_prompt(Some(&[])); // explicit force confirmation → yes
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(
            runs.iter().any(|r| r.args.contains(&"remove".to_string()) && r.args.contains(&"/r/a".to_string())),
            "confirmed dirty worktree is force-removed"
        );
        assert!(runs.iter().any(|r| r.args.contains(&"-D".to_string())), "its branch is deleted");
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 1);
        assert_eq!(workspaces[0].entries[0].project_path, "/r/b");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Info);
    }

    #[test]
    fn dialog_update_asks_before_deleting_branch_with_unique_commits_and_cancel_keeps_it() {
        // A clean worktree can still contain commits that exist only on its
        // plugin-created branch. Removing it must ask first and list the branch
        // and commits; cancelling keeps the worktree, branch and record intact.
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("for-each-ref") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "refs/heads/main\n".into(),
                    stderr: String::new(),
                });
            }
            if joined.contains("rev-list") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 local work not pushed\ndef5678 second local commit\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(ok_proc())
        });
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        _m.answer_next_prompt(None); // branch confirmation → cancel
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(
            !runs.iter().any(|r| r.args.contains(&"remove".to_string())),
            "worktree is kept when branch deletion is not confirmed"
        );
        assert!(
            !runs.iter().any(|r| r.args.contains(&"-D".to_string())),
            "branch with unique commits is kept"
        );
        let rev_list = runs.iter().find(|r| r.args.contains(&"rev-list".to_string())).unwrap();
        let not_at = rev_list.args.iter().position(|a| a == "--not");
        assert!(
            not_at.is_some()
                && rev_list.args.get(not_at.unwrap() + 1).map(String::as_str) == Some("refs/heads/main")
                && !rev_list.args.contains(&"--all".to_string())
                && rev_list.args.iter().filter(|a| *a == "refs/heads/a-ws").count() == 1,
            "the branch being deleted is excluded and retained refs are passed explicitly: {:?}",
            rev_list.args
        );
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2, "both projects remain in the workspace");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(
            body.contains("was cancelled")
                && body.contains("a-ws")
                && body.contains("abc1234 local work not pushed")
                && body.contains("def5678 second local commit"),
            "cancellation notice must list the kept branch and its commits: {body}"
        );
    }

    #[test]
    fn dialog_update_deletes_branch_with_unique_commits_after_confirmation() {
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("rev-list") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 local work not pushed\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(ok_proc())
        });
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        _m.answer_next_prompt(Some(&[])); // branch confirmation → continue
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(
            runs.iter().any(|r| r.args.contains(&"remove".to_string()) && r.args.contains(&"/r/a".to_string())),
            "confirmed worktree is removed"
        );
        assert!(
            runs.iter().any(|r| r.args.contains(&"-D".to_string()) && r.args.contains(&"a-ws".to_string())),
            "confirmed branch with unique commits is deleted"
        );
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 1);
        assert_eq!(workspaces[0].entries[0].project_path, "/r/b");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Info);
    }

    #[test]
    fn dialog_update_keeps_branch_and_worktree_when_branch_check_fails() {
        // If Git cannot determine whether the branch has unique commits, keep
        // everything in place rather than risking unreachable local commits.
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("rev-list") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(128),
                    stdout: String::new(),
                    stderr: "fatal: unable to read branch history".into(),
                });
            }
            Ok(ok_proc())
        });
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string())));
        assert!(!runs.iter().any(|r| r.args.contains(&"-D".to_string())));
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2, "workspace is unchanged when inspection fails");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(
            body.contains("cannot inspect commits of branch") && body.contains("a-ws"),
            "failure notice must name the branch that could not be inspected: {body}"
        );
    }

    fn detached_head_git_mock(args: &[String], fail_head_check: bool) -> openidea_plugin::ProcessOutput {
        let joined = args.join(" ");
        if fail_head_check && joined.contains("symbolic-ref") {
            return openidea_plugin::ProcessOutput {
                status: Some(128),
                stdout: String::new(),
                stderr: "fatal: cannot inspect detached head".into(),
            };
        }
        if joined.contains("submodule status") || joined.contains("status") {
            return ok_proc();
        }
        if joined.contains("symbolic-ref") {
            return openidea_plugin::ProcessOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: String::new(),
            };
        }
        if joined.contains("for-each-ref") {
            return openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: "refs/heads/main\n".into(),
                stderr: String::new(),
            };
        }
        if joined.contains("rev-list") {
            if args.contains(&"HEAD".to_string()) {
                return openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 detached work\ndef5678 follow-up\n".into(),
                    stderr: String::new(),
                };
            }
            return ok_proc();
        }
        ok_proc()
    }

    #[test]
    fn dialog_update_asks_before_removing_detached_head_with_unique_commits() {
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| Ok(detached_head_git_mock(args, false)));
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        _m.answer_next_prompt(None); // detached HEAD confirmation → cancel
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(
            !runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())),
            "detached HEAD worktree and branch are kept when confirmation is cancelled"
        );
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2, "workspace is unchanged after cancel");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(
            body.contains("was cancelled")
                && body.contains("detached HEAD")
                && body.contains("abc1234 detached work")
                && body.contains("def5678 follow-up"),
            "cancellation notice must list the kept detached HEAD commits: {body}"
        );
    }

    #[test]
    fn dialog_update_removes_detached_head_after_confirmation() {
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| Ok(detached_head_git_mock(args, false)));
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        _m.answer_next_prompt(Some(&[])); // detached HEAD confirmation → continue
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(
            runs.iter().any(|r| r.args.contains(&"remove".to_string()) && r.args.contains(&"/r/a".to_string())),
            "confirmed detached HEAD worktree is removed"
        );
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 1);
        assert_eq!(workspaces[0].entries[0].project_path, "/r/b");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Info);
    }

    #[test]
    fn dialog_update_keeps_worktree_when_detached_head_check_fails() {
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| Ok(detached_head_git_mock(args, true)));
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())));
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2, "workspace is unchanged when HEAD inspection fails");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("cannot inspect HEAD"));
    }

    #[test]
    fn dialog_update_refuses_to_drop_worktree_with_initialized_submodule() {
        // Conservative submodule policy: the worktree is kept even when the
        // clean-worktree removal path would otherwise run.
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: " 76e562cd38ce5a0ffff6de7a7468821f8ea5ed64 libs/foo (heads/master)\n".into(),
                    stderr: String::new(),
                });
            }
            if joined.contains("status") {
                return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() });
            }
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_workspace("ws", vec![wt_entry("/r/a", "ws/a", "a-ws"), open_entry("/r/b")]);
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string())), "submodule worktree is kept");
        assert!(!runs.iter().any(|r| r.args.contains(&"-D".to_string())));
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 2, "the project with a submodule is kept in the workspace");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(body.contains("initialized submodule") && body.contains("libs/foo"));
    }

    #[test]
    fn dialog_update_removal_succeeds_when_branch_already_missing() {
        // Removing an entry whose worktree is gone and whose branch was
        // already deleted must succeed: the workspace drops the project and
        // persists without treating the missing branch as a failure.
        let _m = install_workspace_host("ws");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("branch -D") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "error: branch 'feature/ai_tool' not found".into(),
                })
            } else {
                Ok(ok_proc())
            }
        });
        seed_workspace(
            "ws",
            vec![
                wt_entry("/r/a", "ws/a", "feature/ai_tool"),
                open_entry("/r/b"),
            ],
        );
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws","open":false,"entries":[
            {"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].entries.len(), 1, "removed project is dropped from the workspace");
        assert_eq!(workspaces[0].entries[0].project_path, "/r/b");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(
            _m.notifications()[0].level,
            openidea_plugin::NotificationLevel::Info,
            "missing branch is not reported as a failure"
        );
    }

    #[test]
    fn dialog_update_rename_moves_worktrees() {
        let root = crate::settings::workspaces_root();
        let write_root = format!("fs.write:{root}");
        let read_root = format!("fs.read:{root}");
        let write_old = format!("fs.write:{root}/ws/.openidea");
        let write_branch = format!("fs.write:{root}/ws/.project_workspace");
        let _m = MockHost::install().with_capabilities(&[
            "process:git",
            "process:mkdir",
            "process:rm",
            "storage",
            write_root.as_str(),
            read_root.as_str(),
            write_old.as_str(),
            write_branch.as_str(),
        ]);
        _m.on_process("mkdir", |_, _| Ok(ok_proc()));
        _m.on_process("rm", |_, _| Ok(ok_proc()));
        git_ok(&_m);
        seed_workspace(
            "ws",
            vec![crate::model::WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws/a".into()),
                branch: Some("a-ws".into()),
                create_branch: true,
            }],
        );
        let mut main = crate::Main::default();
        let payload = r#"{"t":"update","originalName":"ws","name":"ws2","open":false,"entries":[
            {"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"}]}"#;
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload.into()), &_m.invocation()).unwrap();
        let moves: Vec<_> = _m.process_runs().into_iter().filter(|r| r.args.contains(&"move".to_string())).collect();
        assert!(moves.is_empty(), "rename keeps the persistent folder and never moves worktrees");
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces[0].name, "ws2");
        assert_eq!(workspaces[0].folder, "ws");
        assert_eq!(workspaces[0].entries[0].worktree_dir.as_deref(), Some("ws/a"));
        let manifest = read_manifest("ws");
        assert_eq!(manifest["name"], "ws2");
    }

    #[test]
    fn refresh_state_merges_manual_with_scanned_deduped() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        let scanned = format!("{}/a", settings::scan_root());
        crate::manual::add_manual_project(&scanned).unwrap();
        crate::manual::add_manual_project("/opt/other").unwrap();
        let ViewState::Projects { items, .. } = refresh_state() else { panic!() };
        let paths: Vec<_> = items.iter().map(|p| p.path.clone()).collect();
        assert!(paths.contains(&scanned));
        assert!(paths.contains(&"/opt/other".to_string()));
        assert_eq!(paths.iter().filter(|p| **p == scanned).count(), 1);
    }

    #[test]
    fn add_project_button_scripts_pick_and_persists() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        store::set_add_project_hint_dismissed(true).unwrap();
        _m.answer_next_prompt(Some(&["/Users/x/picked"]));
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        let ViewState::Projects { items, .. } = &main.state else { panic!() };
        assert!(items.iter().any(|p| p.path == "/Users/x/picked"));
    }

    #[test]
    fn add_project_shows_hint_then_continues_and_dismisses() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        _m.answer_next_prompt(Some(&["/Users/x/picked"]));
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };

        // First click: hint opens, no picker yet, nothing persisted.
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        assert!(_m.revealed_views().iter().any(|v| v == HINT_DIALOG_ID), "hint dialog revealed");
        assert_eq!(main.pending_add, Some(PendingAdd::Pane));
        assert!(crate::manual::manual_projects().is_empty(), "no pick before confirming");
        assert!(!store::add_project_hint_dismissed());

        // Confirm with the box ticked: persist dismissal and run the picker.
        main.handle(
            HINT_DIALOG_ID,
            ViewEvent::Message(r#"{"t":"hint-continue","dontShowAgain":true}"#.into()),
            &inv,
        )
        .unwrap();
        assert!(store::add_project_hint_dismissed(), "checkbox persists the dismissal");
        assert!(crate::manual::manual_projects().iter().any(|p| p.path == "/Users/x/picked"));
        assert!(_m.refreshed_views().iter().any(|v| v == VIEW_ID), "pane refreshed after add");
        assert_eq!(main.pending_add, None);

        // Later click skips the hint and picks directly.
        let before = _m.revealed_views().iter().filter(|v| *v == HINT_DIALOG_ID).count();
        _m.answer_next_prompt(Some(&["/Users/x/second"]));
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        let after = _m.revealed_views().iter().filter(|v| *v == HINT_DIALOG_ID).count();
        assert_eq!(before, after, "dismissed hint does not reopen");
        assert!(crate::manual::manual_projects().iter().any(|p| p.path == "/Users/x/second"));
    }

    #[test]
    fn hint_continue_without_checkbox_keeps_hint_enabled() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        _m.answer_next_prompt(Some(&["/Users/x/picked"]));
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        main.handle(
            HINT_DIALOG_ID,
            ViewEvent::Message(r#"{"t":"hint-continue","dontShowAgain":false}"#.into()),
            &inv,
        )
        .unwrap();
        assert!(!store::add_project_hint_dismissed(), "unchecked box keeps prompting");
        assert!(crate::manual::manual_projects().iter().any(|p| p.path == "/Users/x/picked"));
    }

    #[test]
    fn hint_cancel_with_checkbox_dismisses_without_adding() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        _m.answer_next_prompt(Some(&["/Users/x/picked"]));
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        main.handle(
            HINT_DIALOG_ID,
            ViewEvent::Message(r#"{"t":"hint-cancel","dontShowAgain":true}"#.into()),
            &inv,
        )
        .unwrap();
        assert!(store::add_project_hint_dismissed(), "cancel button also persists the checkbox");
        assert!(crate::manual::manual_projects().is_empty(), "cancel does not add a project");
        assert_eq!(main.pending_add, None);
    }

    #[test]
    fn hint_cancel_without_checkbox_keeps_hint_enabled() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        main.handle(
            HINT_DIALOG_ID,
            ViewEvent::Message(r#"{"t":"hint-cancel","dontShowAgain":false}"#.into()),
            &inv,
        )
        .unwrap();
        assert!(!store::add_project_hint_dismissed(), "unchecked cancel keeps prompting");
        assert_eq!(main.pending_add, None);
    }

    #[test]
    fn reset_add_project_hint_command_reenables_hint() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        store::set_add_project_hint_dismissed(true).unwrap();
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        let result = handle_command(&mut main, "reset-add-project-hint", &inv).unwrap();
        assert!(result.is_some(), "command confirms the reset");
        assert!(!store::add_project_hint_dismissed(), "hint is enabled again");
    }

    #[test]
    fn dialog_add_shows_hint_and_resumes_in_that_dialog() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        _m.answer_next_prompt(Some(&["/Users/x/picked"]));
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(DIALOG_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        assert!(_m.revealed_views().iter().any(|v| v == HINT_DIALOG_ID));
        assert_eq!(main.pending_add, Some(PendingAdd::Dialog(DIALOG_ID.into())));
        assert!(_m.view_messages().is_empty(), "create dialog is not updated before confirm");

        main.handle(
            HINT_DIALOG_ID,
            ViewEvent::Message(r#"{"t":"hint-continue","dontShowAgain":false}"#.into()),
            &inv,
        )
        .unwrap();
        assert!(crate::manual::manual_projects().iter().any(|p| p.path == "/Users/x/picked"));
        let msgs = _m.view_messages();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].0, DIALOG_ID);
        let v: serde_json::Value = serde_json::from_str(&msgs[0].1).unwrap();
        assert_eq!(v["t"], "init");
        assert_eq!(v["select"], "/Users/x/picked");
    }

    #[test]
    fn remove_manual_project_drops_it_from_list_and_storage() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        crate::manual::add_manual_project("/opt/other").unwrap();
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"remove","path":"/opt/other"}"#.into()), &inv).unwrap();
        assert!(crate::manual::manual_projects().is_empty(), "manual record removed");
        let ViewState::Projects { items, .. } = &main.state else { panic!() };
        assert!(!items.iter().any(|p| p.path == "/opt/other"), "pane list no longer includes the removed path");
    }

    #[test]
    fn remove_scanned_project_is_ignored() {
        // A scanned folder is not removable: even if it was also added by
        // hand, dropping the manual record would leave it in the list.
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        let scanned = format!("{}/a", settings::scan_root());
        crate::manual::add_manual_project(&scanned).unwrap();
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        main.handle(
            VIEW_ID,
            ViewEvent::Message(format!(r#"{{"t":"remove","path":"{}"}}"#, scanned)),
            &inv,
        )
        .unwrap();
        assert!(
            crate::manual::manual_projects().iter().any(|p| p.path == scanned),
            "scanned path is not removed from manual storage"
        );
        let ViewState::Projects { items, .. } = &main.state else { panic!() };
        assert!(items.iter().any(|p| p.path == scanned), "scanned project stays in the list");
    }

    #[test]
    fn filter_and_expand_messages_are_not_decoded() {
        // Filter typing and expand/collapse never reach the plugin: the page
        // handles them locally, so those message types no longer decode.
        assert_eq!(ui::Message::decode(r#"{"t":"filter","q":"xx"}"#), None);
        assert_eq!(ui::Message::decode(r#"{"t":"ws-expand","name":"ws1"}"#), None);
    }

    #[test]
    fn show_path_toggle_persists_without_changing_pane_state() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: refresh_state(), ..Default::default() };
        assert!(!store::show_project_path());
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"show-path","on":true}"#.into()), &inv).unwrap();
        assert!(store::show_project_path(), "path switch persists on");
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"show-path","on":false}"#.into()), &inv).unwrap();
        assert!(!store::show_project_path(), "path switch persists off");
        assert!(matches!(main.state, ViewState::Projects { .. }));
    }

    #[test]
    fn ws_open_opens_workspace_folder() {
        let _m = install_workspace_host("ws1");
        // seed a saved workspace
        let mut all = crate::store::load_workspaces();
        all.push(crate::model::Workspace {
            name: "ws1".into(),
            folder: "ws1".into(),
            created_at: 0,
            entries: vec![
                crate::model::WorkspaceEntry { project_path: "/r/a".into(), worktree_dir: None, branch: None, create_branch: false },
                crate::model::WorkspaceEntry { project_path: "/r/b".into(), worktree_dir: None, branch: None, create_branch: false },
            ],
        });
        let _ = crate::store::save_workspaces(&all);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-open","name":"ws1"}"#.into()), &inv).unwrap();
        let opened = _m.opened_projects();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, crate::workspace_file::workspace_dir("ws1").unwrap());
        assert!(opened[0].1);
        let manifest = read_manifest("ws1");
        assert_eq!(manifest["version"], 1);
        assert_eq!(manifest["projects"][0], "/r/a");
        assert_eq!(manifest["projects"][1], "/r/b");
    }

    fn seed_ws(entries: Vec<crate::model::WorkspaceEntry>) {
        let mut all = crate::store::load_workspaces();
        all.push(crate::model::Workspace { name: "ws1".into(), folder: "ws1".into(), created_at: 0, entries });
        let _ = crate::store::save_workspaces(&all);
    }

    fn wt_entry(path: &str, dir: &str, branch: &str) -> crate::model::WorkspaceEntry {
        crate::model::WorkspaceEntry {
            project_path: path.into(),
            worktree_dir: Some(dir.into()),
            branch: Some(branch.into()),
            create_branch: true,
        }
    }

    fn open_entry(path: &str) -> crate::model::WorkspaceEntry {
        crate::model::WorkspaceEntry { project_path: path.into(), worktree_dir: None, branch: None, create_branch: false }
    }

    #[test]
    fn ws_delete_confirm_false_runs_no_git_and_keeps_record() {
        // User declines the confirm dialog: no git runs, record stays.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(None); // confirm → false
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        assert!(_m.process_runs().is_empty(), "no git ran");
        assert_eq!(crate::store::load_workspaces().len(), 1, "record kept");
        assert!(_m.notifications().is_empty(), "decline is silent");
    }

    #[test]
    fn ws_delete_confirmed_removes_worktrees_branches_and_record() {
        // Confirm → per worktree entry: worktree remove --force + branch -D,
        // then the record is gone and an info notification is posted.
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws"), open_entry("/r/b")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        let removes: Vec<_> = runs.iter().filter(|r| r.args.contains(&"remove".to_string())).collect();
        let branches: Vec<_> = runs.iter().filter(|r| r.args.contains(&"branch".to_string())).collect();
        assert_eq!(removes.len(), 1, "only the worktree entry removes");
        let owned = format!("{}/ws1/a", crate::settings::workspaces_root());
        assert_eq!(removes[0].args, vec!["-C", "/r/a", "worktree", "remove", "--force", &owned]);
        assert_eq!(branches.len(), 1);
        assert_eq!(branches[0].args, vec!["-C", "/r/a", "branch", "-D", "a-ws"]);
        let dir = crate::workspace_file::workspace_dir("ws1").unwrap();
        let rms: Vec<_> = runs.iter().filter(|r| r.program == "rm").map(|r| r.args.clone()).collect();
        assert!(
            rms.contains(&vec!["-f".to_string(), format!("{dir}/.openidea/workspace.json")]),
            "only the owned manifest is removed"
        );
        assert!(rms.contains(&vec!["-d".to_string(), format!("{dir}/.openidea")]));
        assert!(rms.contains(&vec!["-d".to_string(), dir.clone()]));
        assert!(
            !rms.iter().any(|args| args.contains(&"-rf".to_string()) || args.contains(&"-r".to_string())),
            "workspace cleanup must never recursively delete the directory"
        );
        assert!(crate::store::load_workspaces().is_empty(), "record removed");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Info);
    }

    #[test]
    fn ws_delete_failure_keeps_record_and_warns() {
        // worktree remove fails with a genuine error: the record is kept so
        // the user can retry, and a warning lists the failing entry.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            let status = if joined.contains("worktree remove") { Some(1) } else { Some(0) };
            Ok(openidea_plugin::ProcessOutput {
                status,
                stdout: String::new(),
                stderr: if status == Some(1) { "fatal: permission denied".into() } else { String::new() },
            })
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        assert_eq!(crate::store::load_workspaces().len(), 1, "record kept on failure");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("permission denied"));
    }

    #[test]
    fn ws_delete_missing_worktree_still_removes_record() {
        // The folder is already gone (stderr says so): treated as success —
        // branch -D still runs and the record is removed.
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("worktree remove") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(128),
                    stdout: String::new(),
                    stderr: "fatal: not a working tree".into(),
                })
            } else {
                Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
            }
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(runs.iter().any(|r| r.args.contains(&"branch".to_string())), "branch -D still ran");
        assert!(crate::store::load_workspaces().is_empty(), "record removed");
    }

    #[test]
    fn ws_delete_refuses_unowned_worktree() {
        // A recorded path outside the workspace's own folder must not be
        // removed; the workspace record is kept and a warning reports it.
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_ws(vec![wt_entry("/r/a", "a-ws1", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        assert!(
            !_m.process_runs().iter().any(|r| r.program == "git"),
            "unowned recorded worktree must not reach Git"
        );
        assert_eq!(crate::store::load_workspaces().len(), 1, "record kept when cleanup is refused");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
    }

    #[test]
    fn ws_delete_refuses_dirty_worktree_and_keeps_record() {
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() });
            }
            if joined.contains("status") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "?? WIP.txt\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string())));
        assert_eq!(crate::store::load_workspaces().len(), 1, "record kept while dirty worktree remains");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("WIP.txt"));
    }

    #[test]
    fn ws_delete_refuses_worktree_with_only_ignored_files() {
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() });
            }
            if joined.contains("status") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "!! .env.local\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string())));
        assert_eq!(crate::store::load_workspaces().len(), 1, "record kept while ignored files remain");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(body.contains("ignored local files") && body.contains(".env.local"));
    }

    #[test]
    fn ws_delete_force_removes_dirty_worktree_after_confirmation() {
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("submodule status") {
                return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() });
            }
            if joined.contains("status") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "!! .env.local\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // delete confirmation → true
        _m.answer_next_prompt(Some(&[])); // explicit force confirmation → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(runs.iter().any(|r| r.args.contains(&"remove".to_string())), "confirmed dirty worktree is removed");
        assert!(runs.iter().any(|r| r.args.contains(&"-D".to_string())), "its branch is deleted");
        assert!(crate::store::load_workspaces().is_empty(), "record removed after confirmed force cleanup");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Info);
    }

    #[test]
    fn ws_delete_asks_before_deleting_branch_with_unique_commits_and_cancel_keeps_it() {
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("rev-list") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 local work not pushed\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(ok_proc())
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws"), open_entry("/r/b")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // delete workspace confirmation → true
        _m.answer_next_prompt(None); // branch confirmation → cancel
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string())));
        assert!(!runs.iter().any(|r| r.args.contains(&"-D".to_string())));
        assert_eq!(crate::store::load_workspaces().len(), 1, "record kept when branch deletion is cancelled");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(
            body.contains("was cancelled")
                && body.contains("a-ws")
                && body.contains("abc1234 local work not pushed"),
            "cancellation notice must list the kept branch and commits: {body}"
        );
    }

    #[test]
    fn ws_delete_asks_before_removing_detached_head_with_unique_commits_and_cancel_keeps_it() {
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |args, _| Ok(detached_head_git_mock(args, false)));
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws"), open_entry("/r/b")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // delete workspace confirmation → true
        _m.answer_next_prompt(None); // detached HEAD confirmation → cancel
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.args.contains(&"remove".to_string()) || r.args.contains(&"-D".to_string())));
        assert_eq!(crate::store::load_workspaces().len(), 1, "record kept when detached HEAD removal is cancelled");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        let body = &_m.notifications()[0].body;
        assert!(
            body.contains("was cancelled")
                && body.contains("detached HEAD")
                && body.contains("abc1234 detached work"),
            "cancellation notice must list the kept detached HEAD commits: {body}"
        );
    }

    #[test]
    fn ws_delete_removes_branch_with_unique_commits_after_confirmation() {
        let _m = install_workspace_host("ws1");
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("rev-list") {
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: "abc1234 local work not pushed\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(ok_proc())
        });
        seed_ws(vec![wt_entry("/r/a", "ws1/a", "a-ws"), open_entry("/r/b")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        _m.answer_next_prompt(Some(&[])); // delete workspace confirmation → true
        _m.answer_next_prompt(Some(&[])); // branch confirmation → continue
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(runs.iter().any(|r| r.args.contains(&"remove".to_string())));
        assert!(runs.iter().any(|r| r.args.contains(&"-D".to_string())));
        assert!(crate::store::load_workspaces().is_empty(), "record removed after confirmed deletion");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Info);
    }

    #[test]
    fn ws_delete_shared_case_alias_preserves_directory_and_records() {
        // Two legacy records differing only in case share one directory on a
        // case-insensitive filesystem. Ownership cannot be confirmed
        // exclusive, so deleting one preserves the manifest, the worktrees and
        // both records.
        let _m = install_workspace_host_normalized("Foo", norm_case);
        git_ok(&_m);
        seed_workspace("Foo", vec![wt_entry("/r/a", "Foo/a", "a-ws")]);
        seed_workspace("foo", vec![wt_entry("/r/b", "foo/b", "b-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"Foo"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(!runs.iter().any(|r| r.program == "git"), "shared folder worktrees must not reach Git");
        assert!(
            !runs.iter().any(|r| r.program == "rm" && r.args.contains(&"-f".to_string())),
            "shared workspace manifest is preserved"
        );
        let left = crate::store::load_workspaces();
        assert_eq!(left.len(), 2);
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("same directory as another workspace"));
        assert!(_m.notifications()[0].body.contains("left in place"));
    }

    #[test]
    fn ws_delete_refuses_unicode_normalization_alias() {
        // NFC "Café" and NFD "Cafe\u{301}" are different strings but resolve to
        // the same directory on macOS. Ownership is verified on the actual
        // filesystem, not by lowercasing strings.
        let nfc = "Caf\u{e9}";
        let nfd = "Cafe\u{301}";
        let _m = install_workspace_host_normalized(nfc, norm_nfc);
        git_ok(&_m);
        seed_workspace(nfc, vec![wt_entry("/r/a", &format!("{nfc}/a"), "a-ws")]);
        seed_workspace(nfd, vec![wt_entry("/r/b", &format!("{nfd}/b"), "b-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        let msg = serde_json::json!({"t":"ws-delete","name":nfc}).to_string();
        main.handle(VIEW_ID, ViewEvent::Message(msg), &inv).unwrap();
        assert!(!_m.process_runs().iter().any(|r| r.program == "git"), "shared worktree must not reach Git");
        assert_eq!(crate::store::load_workspaces().len(), 2, "records kept when folders alias");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("resolves to the same directory as another workspace"));
    }

    #[test]
    fn ws_update_refuses_unicode_normalization_alias() {
        // Editing a legacy workspace whose folder aliases another record must
        // not rewrite the shared manifest or touch its worktrees.
        let nfc = "Caf\u{e9}";
        let nfd = "Cafe\u{301}";
        let _m = install_workspace_host_normalized(nfc, norm_nfc);
        git_ok(&_m);
        seed_workspace(nfc, vec![open_entry("/r/a")]);
        seed_workspace(nfd, vec![open_entry("/r/b")]);
        let mut main = crate::Main::default();
        let payload = serde_json::json!({
            "t":"update", "originalName":nfc, "name":nfc, "open":false,
            "entries":[{"path":"/r/a","name":"a","worktree":false,"branch":""}]
        })
        .to_string();
        main.handle(EDIT_DIALOG_ID, ViewEvent::Message(payload), &_m.invocation()).unwrap();
        assert!(!_m.process_runs().iter().any(|r| r.program == "git"), "aliased folder must not run Git");
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("resolves to the same directory as another workspace"));
        assert!(_m.notifications()[0].body.contains("left in place"));
    }

    #[test]
    fn ws_open_with_aliased_folder_does_not_overwrite_shared_manifest() {
        let nfc = "Caf\u{e9}";
        let nfd = "Cafe\u{301}";
        crate::workspace_file::set_test_folder_id(None);
        let _m = MockHost::install().with_capabilities(&["process:mkdir", "process:rm", "storage"]);
        let dirs: std::rc::Rc<std::cell::RefCell<std::collections::HashSet<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashSet::new()));
        let mk = dirs.clone();
        _m.on_process("mkdir", move |args, _| {
            let path = args.last().cloned().unwrap_or_default();
            if args.first().map(String::as_str) == Some("-p") {
                mk.borrow_mut().insert(norm_nfc(&path));
                return Ok(ok_proc());
            }
            if mk.borrow_mut().insert(norm_nfc(&path)) {
                Ok(ok_proc())
            } else {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: format!("mkdir: {path}: File exists"),
                })
            }
        });
        let rm = dirs.clone();
        _m.on_process("rm", move |args, _| {
            if args.first().map(String::as_str) == Some("-d") {
                if let Some(p) = args.last() {
                    rm.borrow_mut().remove(&norm_nfc(p));
                }
            }
            Ok(ok_proc())
        });
        seed_workspace(nfc, vec![open_entry("/r/a")]);
        seed_workspace(nfd, vec![open_entry("/r/b")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        let msg = serde_json::json!({"t":"ws-open","name":nfc}).to_string();
        main.handle(VIEW_ID, ViewEvent::Message(msg), &inv).unwrap();
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
        assert!(_m.notifications()[0].body.contains("without overwriting the shared workspace manifest"));
        assert!(
            _m.opened_projects().iter().any(|(p, new_window)| p == "/r/a" && *new_window),
            "falls back to opening entries individually"
        );
        assert!(
            host::fs::read_file(
                &format!("{}/.openidea/workspace.json", crate::workspace_file::workspace_dir_for_folder(nfc).unwrap())
            )
            .is_err(),
            "shared manifest was not written"
        );
    }

    #[test]
    fn ws_delete_unknown_name_is_silent_noop() {
        // Deleting a name that no longer exists (stale pane / double click)
        // does nothing and posts no notification.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.answer_next_prompt(Some(&[])); // confirm → true
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading, ..Default::default() };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"nope"}"#.into()), &inv).unwrap();
        assert!(_m.process_runs().is_empty());
        assert!(_m.notifications().is_empty());
    }

    #[test]
    fn dirty_details_show_only_project_name_and_status_lines() {
        let dirty = vec![(
            "/Users/me/code_project/test-project-1".to_string(),
            crate::git::DirtyWorktree {
                abs: "/Users/me/code_project/.project_workspaces/ws-05aadc6c/test-project-1".into(),
                entries: vec![" M README.md".into(), "!! .env.local".into()],
            },
        )];
        let text = format_dirty_details(&dirty);
        assert_eq!(text, "• test-project-1: M README.md; !! .env.local");
        assert!(!text.contains("/Users/"), "full paths are omitted from the dirty summary");
    }

    #[test]
    fn force_remove_dialog_lists_unique_branches_and_commits() {
        let branches = vec![(
            "/Users/me/code_project/test-project-1".to_string(),
            crate::git::BranchWithUniqueCommits {
                branch: "a-ws".into(),
                commits: vec!["abc1234 local work".into(), "def5678 follow-up".into()],
                truncated: false,
            },
        )];
        let (title, body) = force_remove_dialog("Updating workspace 'ws'", &[], &branches, &[]);
        assert_eq!(title, "Delete branches with unique commits");
        assert!(body.contains("a-ws"));
        assert!(body.contains("abc1234 local work"));
        assert!(body.contains("def5678 follow-up"));
        assert!(body.contains("permanently delete"));
        assert!(!body.contains("/Users/"), "full paths are omitted from the branch summary");
        assert!(body.contains("test-project-1"));
    }

    #[test]
    fn force_remove_dialog_lists_detached_head_commits() {
        let heads = vec![(
            "/Users/me/code_project/test-project-1".to_string(),
            crate::git::DetachedHeadWithUniqueCommits {
                commits: vec!["abc1234 detached work".into(), "def5678 follow-up".into()],
                truncated: false,
            },
        )];
        let (title, body) = force_remove_dialog("Updating workspace 'ws'", &[], &[], &heads);
        assert_eq!(title, "Remove detached HEAD with unique commits");
        assert!(body.contains("detached HEAD"));
        assert!(body.contains("abc1234 detached work"));
        assert!(body.contains("def5678 follow-up"));
        assert!(body.contains("test-project-1"));
        assert!(!body.contains("/Users/"), "full paths are omitted from the detached HEAD summary");
    }

    #[test]
    fn malformed_message_is_ignored() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Projects {
                items: vec![proj("a")],
                workspaces: vec![],
                failures: vec![],
            },
            ..Default::default()
        };
        // Not JSON, unknown type: all ignored, state untouched.
        main.handle(VIEW_ID, ViewEvent::Message("not json".into()), &inv).unwrap();
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"bogus"}"#.into()), &inv).unwrap();
        main.handle(DIALOG_ID, ViewEvent::Message(r#"{"t":"ws-open","name":"x"}"#.into()), &inv).unwrap();
        if let ViewState::Projects { items, .. } = &main.state {
            assert_eq!(items.len(), 1, "malformed message must not change state");
        } else {
            panic!()
        }
        // The pane-only message routed to the dialog handler did not open anything.
        assert!(_m.opened_projects().is_empty());
    }
}
