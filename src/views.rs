use crate::model::{CreateEntry, Project};
use crate::{manual, scanner, settings, store, ui};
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

/// Command entry called by [`Plugin::run_command`](openidea_plugin::Plugin::run_command).
///
/// `refresh` forces a rescan; `create-workspace` opens the dialog.
pub fn handle_command(main: &mut crate::Main, id: &str, _ctx: &Invocation) -> Result<Option<String>, Error> {
    match id {
        "refresh" => {
            main.state = ViewState::Loading;
            host::refresh_view(VIEW_ID);
            Ok(None)
        }
        "create-workspace" => {
            open_dialog()?;
            Ok(None)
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
                let view = View::new(Body::Html(ui::render_projects_html(workspaces, items)));
                if failures.is_empty() {
                    view
                } else {
                    view.status(&format!("⚠ {} root(s) failed: {}", failures.len(), failures.join("; ")))
                }
            }
        })
    }

    fn handle(&mut self, view: &str, event: ViewEvent, _ctx: &Invocation) -> Result<(), Error> {
        if view == DIALOG_ID {
            return handle_dialog_event(self, event);
        }
        match event {
            ViewEvent::Message(raw) => {
                if let Some(msg) = ui::Message::decode(&raw) {
                    handle_message(self, msg)?;
                }
            }
            // Other event kinds (Button/Cell/…) belong to the declarative UI,
            // which the Html pane replaced; ignore them.
            _ => {}
        }
        host::refresh_view(VIEW_ID);
        Ok(())
    }
}

/// Events of the create-workspace dialog. The page owns the draft state; the
/// plugin only answers `ready` with the project list and runs the final
/// `create` payload. Dialog messages must not `refresh_view(VIEW_ID)` — the
/// projects pane did not change.
fn handle_dialog_event(main: &mut crate::Main, event: ViewEvent) -> Result<(), Error> {
    match event {
        ViewEvent::Message(raw) => {
            if let Some(msg) = ui::Message::decode(&raw) {
                match msg {
                    ui::Message::Ready => {
                        let (items, _failures) = all_projects();
                        let names: Vec<String> = crate::store::load_workspaces().into_iter().map(|w| w.name).collect();
                        let payload = serde_json::json!({ "t": "init", "projects": items, "workspaceNames": names });
                        host::post_view_message(DIALOG_ID, &payload.to_string())?;
                    }
                    ui::Message::Create { name, open, entries } => {
                        create_workspace(main, name, open, entries)?;
                    }
                    // Projects-pane-only messages are not dialog business;
                    // ignore them instead of acting on a stale frame.
                    _ => {}
                }
            }
        }
        // Closed by Cancel, Escape or the title-bar ✕: the page owned the
        // draft, so there is nothing to clean up.
        _ => {}
    }
    Ok(())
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
            add_project(main)?;
        }
        ui::Message::NewWorkspace => {
            open_dialog()?;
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
        // Filter typing and expand/collapse never reach the plugin: the page
        // handles them locally over embedded data. Dialog-only messages have
        // no meaning on the projects pane.
        ui::Message::Ready | ui::Message::Create { .. } => {}
    }
    Ok(())
}

/// Open the create-workspace dialog in the invoking window. The page requests
/// the project list itself (`ready` → `init`), so no state is staged here.
fn open_dialog() -> Result<(), Error> {
    host::reveal_view(DIALOG_ID)
}

/// Re-scan the fixed `~/code_project` root, merge in manually-added projects,
/// and load saved workspaces. Always renders the projects pane so the toolbar
/// stays reachable; scan failures are surfaced in the status line.
fn refresh_state() -> ViewState {
    let (items, failures) = all_projects();
    let workspaces = store::load_workspaces();
    ViewState::Projects { items, workspaces, failures }
}

/// Open every project in a saved workspace, each in a new window.
fn open_workspace(name: String) {
    if let Some(ws) = store::load_workspaces().into_iter().find(|w| w.name == name) {
        for e in &ws.entries {
            let _ = host::open_project(&e.project_path, true);
        }
    }
}

/// Ask the user to confirm deleting a workspace, then run the deletion.
/// The deleted workspace's worktree folders (with all their files) and the
/// branches created by `-b` are removed too — irreversible — so a native
/// confirm gate runs first. `host::confirm` returning `false` (dismissed /
/// "No") is silent.
fn confirm_delete(main: &mut crate::Main, name: String) -> Result<(), Error> {
    let ok = host::confirm(
        "Delete workspace",
        &format!(
            "Delete workspace '{name}'?\n\nThis removes its worktree folders (all files inside), \
             the branches it created with -b, and the saved record. This cannot be undone."
        ),
    )?;
    if ok {
        delete_workspace(main, name)?;
    }
    Ok(())
}

/// Delete a saved workspace: run `git worktree remove --force` + `git branch
/// -D` for each worktree entry (open-mode entries have no artifacts), drop the
/// workspace from storage, notify, and refresh. Entries whose git step fails
/// are reported; a workspace with any failure keeps its record so the user can
/// retry. Storage is removed only when every entry succeeded (or had no
/// artifacts), so a partially-deleted workspace stays visible.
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
    for (i, e) in ws.entries.iter().enumerate() {
        if task.is_cancelled() {
            all_ok = false;
            break;
        }
        task.report(i as u32, Some(total), Some(&e.project_path));
        if let Err(err) = crate::git::delete(e, &e.project_path, &task) {
            if matches!(err, Error::Cancelled) {
                all_ok = false;
                break;
            }
            failures.push((e.project_path.clone(), err.to_string()));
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
    host::notify(level, "Project Manager", &body);
}

/// Run git for each dialog entry (in its own repo via `git -C`), persist the
/// successful workspace, notify, and — when `open` is set ("保存并打开") —
/// open each successful entry's directory (the worktree dir in worktree mode,
/// the original project otherwise) in its own window.
///
/// Worktree-mode entries require a branch name; an empty one is rejected as a
/// failure (the dialog disables its buttons, so this only guards against a
/// buggy page). The branch starts from `origin/<default>` (the remote main
/// branch, resolved best-effort per project); when the remote cannot be
/// resolved the branch starts from local HEAD instead. Open-mode entries run
/// no git at all.
fn create_workspace(main: &mut crate::Main, name: String, open: bool, entries: Vec<CreateEntry>) -> Result<(), Error> {
    if name.is_empty() || entries.is_empty() {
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
        if ce.worktree && ce.branch.trim().is_empty() {
            failures.push((ce.name.clone(), "branch name is required for worktree mode".into()));
            continue;
        }
        let entry = ce.to_entry(&name);
        // `origin/<default>` matters only for a brand-new branch; other shapes
        // start from whatever git picks by itself.
        let base = if entry.create_branch {
            crate::git::remote_default(&entry.project_path, &task)
        } else {
            None
        };
        let action = crate::git::plan(&entry, base.as_deref());
        match crate::git::run(&action, &entry.project_path, &task) {
            Ok(()) => ok_entries.push(entry),
            Err(Error::Cancelled) => break,
            Err(e) => failures.push((ce.name.clone(), e.to_string())),
        }
    }
    persist_and_notify(&name, open, ok_entries, failures);
    main.state = refresh_state();
    Ok(())
}

fn persist_and_notify(
    name: &str,
    open: bool,
    ok_entries: Vec<crate::model::WorkspaceEntry>,
    failures: Vec<(String, String)>,
) {
    if !ok_entries.is_empty() {
        let ws = crate::model::Workspace {
            name: name.to_string(),
            created_at: 0,
            entries: ok_entries,
        };
        let mut all = store::load_workspaces();
        all.push(ws.clone());
        let _ = store::save_workspaces(&all);
        if open {
            for e in &ws.entries {
                // Worktree mode opens the new worktree dir; open mode opens the
                // original project. Failures to open don't undo the save.
                let dir = e
                    .worktree_dir
                    .as_deref()
                    .map(|rel| crate::git::worktree_dir_abs(rel, &e.project_path))
                    .unwrap_or_else(|| e.project_path.clone());
                let _ = host::open_project(&dir, true);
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
    host::notify(level, "Project Manager", &body);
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

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;
    use openidea_plugin::views::ViewEvent;

    fn proj(n: &str) -> Project {
        Project { path: format!("/r/{}", n), name: n.into() }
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
        let mut main = crate::Main { state: refresh_state() };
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
        all.push(crate::model::Workspace { name: "ws1".into(), created_at: 0, entries: vec![] });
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
    }

    #[test]
    fn dialog_create_runs_git_from_origin_main_and_persists() {
        // Two worktree entries: each runs fetch (ignored result), resolves
        // origin/main, then `worktree add -b <branch> <dir> origin/main`.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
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
        assert_eq!(workspaces[0].entries.len(), 2, "both entries persisted (open entry has no git work)");
        let open_entry = workspaces[0].entries.iter().find(|e| e.project_path == "/r/b").unwrap();
        assert_eq!(open_entry.worktree_dir, None, "open mode stores no worktree");
        assert_eq!(_m.notifications().len(), 1);
        assert!(_m.opened_projects().is_empty(), "open=false does not open anything");
    }

    #[test]
    fn dialog_create_open_true_opens_worktree_dirs() {
        // "保存并打开": each successful worktree entry opens its worktree dir
        // (under the workspaces root), each open-mode entry opens the original path.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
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
        assert_eq!(opened.len(), 2, "both entries open in new windows");
        let expected_dir = format!("{}/ws/a", crate::settings::workspaces_root());
        assert!(opened.iter().any(|(p, _)| *p == expected_dir), "worktree dir opened");
        assert!(opened.iter().any(|(p, _)| p == "/r/b"), "original project opened");
        assert!(opened.iter().all(|(_, nw)| *nw), "each in a new window");
    }

    #[test]
    fn dialog_create_rejects_empty_branch_worktree_rows() {
        // A worktree row with an empty branch name fails without running git
        // (the dialog disables its buttons, so this only guards a buggy page);
        // open-mode rows in the same payload still work.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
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
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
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
    fn dialog_closed_event_is_ignored() {
        // Cancel/Escape close the dialog; the page owned the draft, so a
        // closed event is a no-op.
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let mut main = crate::Main { state: refresh_state() };
        main.handle(DIALOG_ID, ViewEvent::Other { kind: "closed".into(), data: "{}".into() }, &_m.invocation()).unwrap();
        assert!(matches!(main.state, ViewState::Projects { .. }));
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
        _m.answer_next_prompt(Some(&["/Users/x/picked"]));
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"add"}"#.into()), &inv).unwrap();
        let ViewState::Projects { items, .. } = &main.state else { panic!() };
        assert!(items.iter().any(|p| p.path == "/Users/x/picked"));
    }

    #[test]
    fn filter_and_expand_messages_are_not_decoded() {
        // Filter typing and expand/collapse never reach the plugin: the page
        // handles them locally, so those message types no longer decode.
        assert_eq!(ui::Message::decode(r#"{"t":"filter","q":"xx"}"#), None);
        assert_eq!(ui::Message::decode(r#"{"t":"ws-expand","name":"ws1"}"#), None);
    }

    #[test]
    fn ws_open_opens_each_entry() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        // seed a saved workspace
        let mut all = crate::store::load_workspaces();
        all.push(crate::model::Workspace {
            name: "ws1".into(),
            created_at: 0,
            entries: vec![
                crate::model::WorkspaceEntry { project_path: "/r/a".into(), worktree_dir: None, branch: None, create_branch: false },
                crate::model::WorkspaceEntry { project_path: "/r/b".into(), worktree_dir: None, branch: None, create_branch: false },
            ],
        });
        let _ = crate::store::save_workspaces(&all);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-open","name":"ws1"}"#.into()), &inv).unwrap();
        let opened = _m.opened_projects();
        assert_eq!(opened.len(), 2);
        assert!(opened.iter().all(|(_, nw)| *nw));
    }

    fn seed_ws(entries: Vec<crate::model::WorkspaceEntry>) {
        let mut all = crate::store::load_workspaces();
        all.push(crate::model::Workspace { name: "ws1".into(), created_at: 0, entries });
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
        seed_ws(vec![wt_entry("/r/a", "a-ws1", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading };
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
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        seed_ws(vec![wt_entry("/r/a", "a-ws1", "a-ws"), open_entry("/r/b")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        let removes: Vec<_> = runs.iter().filter(|r| r.args.contains(&"remove".to_string())).collect();
        let branches: Vec<_> = runs.iter().filter(|r| r.args.contains(&"branch".to_string())).collect();
        assert_eq!(removes.len(), 1, "only the worktree entry removes");
        assert_eq!(removes[0].args, vec!["-C", "/r/a", "worktree", "remove", "--force", "/r/a-ws1"]);
        assert_eq!(branches.len(), 1);
        assert_eq!(branches[0].args, vec!["-C", "/r/a", "branch", "-D", "a-ws"]);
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
        seed_ws(vec![wt_entry("/r/a", "a-ws1", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading };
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
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.on_process("git", |args, _| {
            let joined = args.join(" ");
            if joined.contains("worktree remove") {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(128),
                    stdout: String::new(),
                    stderr: "fatal: '/r/a-ws1' is not a working tree".into(),
                })
            } else {
                Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
            }
        });
        seed_ws(vec![wt_entry("/r/a", "a-ws1", "a-ws")]);
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading };
        _m.answer_next_prompt(Some(&[])); // confirm → true
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"ws1"}"#.into()), &inv).unwrap();
        let runs = _m.process_runs();
        assert!(runs.iter().any(|r| r.args.contains(&"branch".to_string())), "branch -D still ran");
        assert!(crate::store::load_workspaces().is_empty(), "record removed");
    }

    #[test]
    fn ws_delete_unknown_name_is_silent_noop() {
        // Deleting a name that no longer exists (stale pane / double click)
        // does nothing and posts no notification.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.answer_next_prompt(Some(&[])); // confirm → true
        let inv = _m.invocation();
        let mut main = crate::Main { state: ViewState::Loading };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-delete","name":"nope"}"#.into()), &inv).unwrap();
        assert!(_m.process_runs().is_empty());
        assert!(_m.notifications().is_empty());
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
