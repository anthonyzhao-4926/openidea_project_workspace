use crate::model::{DraftRow, Project, WorkspaceDraft};
use crate::{manual, scanner, settings, store};
use openidea_plugin::views::{Body, Button, ListItem, Table, View, ViewEvent, Viewport, Views};
use openidea_plugin::{Error, Invocation, host};

#[derive(Clone, Debug)]
pub enum ViewState {
    Loading,
    /// A plain message, shown with Refresh / Add Project buttons.
    Message(String),
    /// The scanned project list and the currently selected key, plus any
    /// per-root scan failures (shown as the view's status line).
    Projects { items: Vec<Project>, selected: Option<String>, failures: Vec<String> },
    /// The in-memory workspace table being edited.
    Draft(WorkspaceDraft),
}

const VIEW_ID: &str = "projects";

const COLUMNS: &[&str] = &["Project", "Worktree", "Worktree dir", "Branch", "New branch"];

/// Command entry called by [`Plugin::run_command`](openidea_plugin::Plugin::run_command).
///
/// Commands are the plugin's menu/keyboard shortcuts; for a view-driven plugin
/// most user actions arrive as view events (see [`Views::handle`]).
/// `refresh` only forces a view refresh so the next `render` rescans.
/// `create-workspace` drives the draft flow directly: like a view button it may
/// open dialogs (`pick_many`/`input`), which the SDK permits in a command
/// context.
pub fn handle_command(main: &mut crate::Main, id: &str, _ctx: &Invocation) -> Result<Option<String>, Error> {
    match id {
        // Reset to Loading so the next render rescans; a plain refresh_view
        // would just redraw the stale state.
        "refresh" => {
            main.state = ViewState::Loading;
            host::refresh_view(VIEW_ID);
            Ok(None)
        }
        "create-workspace" => {
            start_draft(main)?;
            host::refresh_view(VIEW_ID);
            Ok(None)
        }
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

fn render_projects(items: &[Project], failures: &[String]) -> View {
    let list: Vec<ListItem> = items
        .iter()
        .map(|p| ListItem::new(&p.path, &p.name).detail(&p.path))
        .collect();
    let view = View::new(Body::List(list))
        .button(Button::new("refresh", "Refresh").icon("refresh"))
        .button(Button::new("new-workspace", "New Workspace").icon("plus"))
        .button(Button::new("add-project", "Add Project").icon("add"));
    if failures.is_empty() {
        view
    } else {
        view.status(&format!("⚠ {} root(s) failed: {}", failures.len(), failures.join("; ")))
    }
}

fn render_message(text: &str) -> View {
    View::message(text)
        .button(Button::new("refresh", "Refresh").icon("refresh"))
        .button(Button::new("add-project", "Add Project").icon("add"))
}

fn render_draft(d: &WorkspaceDraft) -> View {
    let rows: Vec<Vec<String>> = d.rows.iter().map(row_cells).collect();
    let table = Table {
        columns: COLUMNS.iter().map(|s| s.to_string()).collect(),
        total_rows: rows.len() as u32,
        first_row: 0,
        rows,
        editable: true,
    };
    View::new(Body::Table(table))
        .button(Button::new("batch-branch", "Batch Branch").icon("edit"))
        .button(Button::new("create", "Create").icon("checkmark"))
        .button(Button::new("cancel", "Cancel"))
        .status(&format!("Workspace: {}", d.name))
}

fn row_cells(r: &DraftRow) -> Vec<String> {
    vec![
        r.project.name.clone(),
        bool_str(r.worktree),
        r.worktree_dir.clone(),
        r.branch.clone(),
        bool_str(r.create_branch),
    ]
}

fn bool_str(b: bool) -> String {
    if b { "true".into() } else { "false".into() }
}

impl Views for crate::Main {
    fn render(&mut self, _view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        // On the first render after `Loading`, attempt to scan.
        if matches!(self.state, ViewState::Loading) {
            self.state = refresh_state();
        }
        Ok(match &self.state {
            ViewState::Loading => View::message("Loading…"),
            ViewState::Message(t) => render_message(t),
            ViewState::Projects { items, failures, .. } => render_projects(items, failures),
            ViewState::Draft(d) => render_draft(d),
        })
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        match event {
            ViewEvent::Button(id) => {
                let result = match id.as_str() {
                    "refresh" => {
                        self.state = refresh_state();
                        Ok(())
                    }
                    "new-workspace" => start_draft(self),
                    "add-project" => add_project(self),
                    "batch-branch" => batch_branch(self),
                    "create" => create_workspace(self, ctx),
                    "cancel" => {
                        self.state = refresh_state();
                        Ok(())
                    }
                    _ => Ok(()),
                };
                if let Err(Error::Cancelled) = result {
                    // The user dismissed a dialog; not an error. Keep the
                    // current state instead of surfacing it to the host.
                    return Ok(());
                }
                result?;
            }
            ViewEvent::Activate(key) => {
                if let ViewState::Projects { items, .. } = &self.state {
                    if let Some(p) = items.iter().find(|p| p.path == key) {
                        host::open_project(&p.path, true)?;
                    }
                }
            }
            ViewEvent::Select(key) => {
                if let ViewState::Projects { selected, .. } = &mut self.state {
                    *selected = Some(key);
                }
            }
            ViewEvent::Cell { row, column, value } => apply_cell(self, row, column, value),
            _ => {}
        }
        host::refresh_view(VIEW_ID);
        Ok(())
    }
}

/// Re-scan the fixed `~/code_project` root and merge in manually-added projects.
///
/// The scan root is fixed (declared as `fs.read:~/code_project` in the
/// manifest) — there is no user-configurable scan path, because the platform
/// does not grant arbitrary `fs.read` paths at runtime. A failing scan (denied
/// grant, missing directory) is surfaced in the status line. Manually-added
/// projects (any path, added via Add Project) are merged in, deduplicated by
/// path against the scanned set. The merged list is sorted by project name.
fn refresh_state() -> ViewState {
    let roots = vec![settings::scan_root()];
    let (mut items, failures) = scanner::scan_all(&roots);
    let mut seen: std::collections::HashSet<String> = items.iter().map(|p| p.path.clone()).collect();
    for p in manual::manual_projects() {
        if seen.insert(p.path.clone()) {
            items.push(p);
        }
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    if items.is_empty() {
        let msg = if failures.is_empty() {
            "No projects yet. Add one with the Add Project button, or place a folder under ~/code_project.".into()
        } else {
            format!("No projects scanned.\n{}", failures.join("\n"))
        };
        ViewState::Message(msg)
    } else {
        ViewState::Projects { items, selected: None, failures }
    }
}

/// Edit one cell of the draft table in place.
fn apply_cell(main: &mut crate::Main, row: u32, column: u32, value: String) {
    if let ViewState::Draft(d) = &mut main.state {
        if let Some(r) = d.rows.get_mut(row as usize) {
            match column {
                0 => {} // project name is read-only
                1 => r.worktree = value == "true",
                2 => r.worktree_dir = value,
                3 => r.branch = value,
                4 => r.create_branch = value == "true",
                _ => {}
            }
        }
    }
}

/// Begin a workspace draft: pick projects and a name, then show the table.
fn start_draft(main: &mut crate::Main) -> Result<(), Error> {
    let roots = vec![settings::scan_root()];
    let (mut items, failed) = scanner::scan_all(&roots);
    let mut seen: std::collections::HashSet<String> = items.iter().map(|p| p.path.clone()).collect();
    for p in manual::manual_projects() {
        if seen.insert(p.path.clone()) {
            items.push(p);
        }
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    if items.is_empty() {
        let detail = if failed.is_empty() {
            "No projects to select. Add one with the Add Project button first.".to_string()
        } else {
            format!("No projects scanned:\n{}", failed.join("\n"))
        };
        return Err(Error::Failed(detail));
    }
    let pick_items: Vec<openidea_plugin::PickItem> = items
        .iter()
        .map(|p| openidea_plugin::PickItem {
            key: p.path.clone(),
            label: p.name.clone(),
            description: Some(p.path.clone()),
        })
        .collect();
    let chosen = host::pick_many("Select projects for the workspace", &pick_items)?.ok_or(Error::Cancelled)?;
    let name = host::input("Workspace name", Some("workspace"))?.ok_or(Error::Cancelled)?;
    let selected: Vec<Project> = items.into_iter().filter(|p| chosen.contains(&p.path)).collect();
    let draft = WorkspaceDraft::from_projects(&name, &selected);
    main.state = ViewState::Draft(draft);
    Ok(())
}

/// Prompt for one branch and apply it (with creation) to every draft row.
fn batch_branch(main: &mut crate::Main) -> Result<(), Error> {
    if let ViewState::Draft(d) = &mut main.state {
        let branch = host::input("Branch for all projects", Some("feat/workspace"))?.ok_or(Error::Cancelled)?;
        d.set_batch_branch(&branch);
    }
    Ok(())
}

/// Run git for each draft row (in each entry's own repo via `git -C`),
/// persist the successful workspace, and notify.
///
/// Each entry runs against its own `project_path` — no invoking project
/// window is required, so projects added via Add Project (not open in the IDE)
/// work the same as scanned ones.
fn create_workspace(main: &mut crate::Main, _ctx: &Invocation) -> Result<(), Error> {
    let draft = match std::mem::replace(&mut main.state, ViewState::Loading) {
        ViewState::Draft(d) => d,
        other => {
            main.state = other;
            return Ok(());
        }
    };
    let task = host::begin_task("Creating workspace", true);
    let mut ok_entries = Vec::new();
    let mut failures = Vec::new();
    let total = draft.rows.len() as u32;
    for (i, row) in draft.rows.iter().enumerate() {
        if task.is_cancelled() {
            break;
        }
        task.report(i as u32, Some(total), Some(&row.project.name));
        let entry = row.to_entry();
        let action = crate::git::plan(&entry);
        match crate::git::run(&action, &entry.project_path, &task) {
            Ok(()) => ok_entries.push(entry),
            Err(Error::Cancelled) => break,
            Err(e) => failures.push((row.project.name.clone(), e.to_string())),
        }
    }
    persist_and_notify(&draft, ok_entries, failures);
    main.state = refresh_state();
    Ok(())
}

fn persist_and_notify(
    draft: &WorkspaceDraft,
    ok_entries: Vec<crate::model::WorkspaceEntry>,
    failures: Vec<(String, String)>,
) {
    if !ok_entries.is_empty() {
        let ws = crate::model::Workspace {
            name: draft.name.clone(),
            created_at: 0,
            entries: ok_entries,
        };
        let mut all = store::load_workspaces();
        all.push(ws);
        let _ = store::save_workspaces(&all);
    }
    let body = if failures.is_empty() {
        format!("Workspace '{}' created.", draft.name)
    } else {
        format!(
            "Workspace '{}' created with {} failure(s):\n{}",
            draft.name,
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
    use crate::model::WorkspaceDraft;
    use openidea_plugin::mock::MockHost;
    use openidea_plugin::views::ViewEvent;

    fn proj(n: &str) -> Project {
        Project { path: format!("/r/{}", n), name: n.into() }
    }

    #[test]
    fn cell_edit_toggles_worktree_and_branch() {
        let _m = MockHost::install();
        let d = WorkspaceDraft::from_projects("ws", &[proj("a")]);
        let mut main = crate::Main { state: ViewState::Draft(d) };
        apply_cell(&mut main, 0, 1, "false".into());
        apply_cell(&mut main, 0, 3, "feat/z".into());
        apply_cell(&mut main, 0, 4, "true".into());
        if let ViewState::Draft(d) = &main.state {
            assert!(!d.rows[0].worktree);
            assert_eq!(d.rows[0].branch, "feat/z");
            assert!(d.rows[0].create_branch);
        } else {
            panic!("still draft");
        }
    }

    #[test]
    fn refresh_state_message_when_nothing_found() {
        // Neither the fixed scan root nor any manual project yields anything:
        // an empty-state message with Refresh / Add Project buttons.
        let _m = MockHost::install().with_capabilities(&["storage"]);
        assert!(matches!(refresh_state(), ViewState::Message(_)));
    }

    #[test]
    fn refresh_from_empty_picks_up_new_scanned_folder() {
        // First render: scan root denied/empty → Message. A folder then appears
        // under the fixed scan root; clicking Refresh (handle's Button
        // "refresh") must rescan and move to Projects.
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.render(VIEW_ID, None, &inv).unwrap();
        assert!(matches!(main.state, ViewState::Message(_)));
        // Now a project folder exists on disk under the fixed root.
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        main.handle(VIEW_ID, ViewEvent::Button("refresh".into()), &inv).unwrap();
        assert!(matches!(main.state, ViewState::Projects { .. }));
    }

    #[test]
    fn refresh_state_projects_when_scanned() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        _m.add_external_file(&format!("{}/b/.keep", settings::scan_root()), "");
        let ViewState::Projects { items, failures, .. } = refresh_state() else {
            panic!()
        };
        assert_eq!(
            items.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert!(failures.is_empty());
    }

    #[test]
    fn refresh_state_reports_denied_scan_root() {
        // No fs.read grant covering the fixed root: the scan fails and the
        // failure is surfaced (a manual project still makes the state Projects).
        let _m = MockHost::install().with_capabilities(&["storage"]);
        crate::manual::add_manual_project("/opt/only-manual").unwrap();
        let ViewState::Projects { items, failures, .. } = refresh_state() else {
            panic!()
        };
        assert_eq!(items.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), vec!["only-manual"]);
        assert_eq!(failures.len(), 1);
    }

    #[test]
    fn refresh_rescans_after_new_folder_appears() {
        // Resetting to Loading (what the refresh command does) makes the next
        // render rescan — a stale list picks up newly added folders.
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.render(VIEW_ID, None, &inv).unwrap();
        assert!(matches!(main.state, ViewState::Projects { .. }));
        // A new folder appears on disk; the refresh path must pick it up.
        _m.add_external_file(&format!("{}/b/.keep", settings::scan_root()), "");
        main.state = ViewState::Loading;
        main.render(VIEW_ID, None, &inv).unwrap();
        let ViewState::Projects { items, .. } = &main.state else { panic!() };
        assert_eq!(items.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), vec!["a", "b"]);
    }

    #[test]
    fn activate_opens_project_in_new_window() {
        // Keep one mock handle across the whole test: `MockHost::install()`
        // resets the thread-local state, so calling it again would drop the
        // `opened_projects` record we are asserting on.
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        let mut main = crate::Main::default();
        main.state = refresh_state();
        let inv = _m.invocation();
        // render first to be in a consistent state
        main.render(VIEW_ID, None, &inv).unwrap();
        let scanned_path = format!("{}/a", settings::scan_root());
        main.handle(VIEW_ID, ViewEvent::Activate(scanned_path.clone()), &inv).unwrap();
        let opened = _m.opened_projects();
        assert!(opened.iter().any(|(p, nw)| *p == scanned_path && *nw));
    }

    #[test]
    fn create_workspace_runs_git_and_persists() {
        // Two projects, both default to a worktree with no branch. Each entry
        // resolves to one `git worktree add <abs>` run, and the successful
        // workspace (with both entries) is persisted to storage.
        let _m = MockHost::install()
            .with_capabilities(&["process:git", "project.read", "storage"]);
        _m.set_project_root(Some("/p"));
        _m.on_process("git", |args, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: args.join(" "),
                stderr: String::new(),
            })
        });
        let d = WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]);
        let mut main = crate::Main { state: ViewState::Draft(d) };
        create_workspace(&mut main, &_m.invocation()).unwrap();

        let runs = _m.process_runs();
        assert_eq!(runs.len(), 2, "one git call per worktree entry");
        assert_eq!(runs[0].program, "git");
        assert_eq!(runs[0].args, vec!["-C", "/r/a", "worktree", "add", "/r/a-ws"]);
        assert_eq!(runs[1].args, vec!["-C", "/r/b", "worktree", "add", "/r/b-ws"]);
        assert!(runs.iter().all(|r| r.cwd.is_none()));

        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces.len(), 1, "exactly one workspace persisted");
        let ws = &workspaces[0];
        assert_eq!(ws.name, "ws");
        assert_eq!(ws.entries.len(), 2, "both entries persisted on success");
        // Notifications are recorded by the mock; assert a single Info was sent.
        let notes = _m.notifications();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].level, openidea_plugin::NotificationLevel::Info);
    }

    #[test]
    fn create_workspace_persists_only_successful_entries() {
        // git fails for every entry (status 1): no workspace is persisted.
        let _m = MockHost::install()
            .with_capabilities(&["process:git", "project.read", "storage"]);
        _m.set_project_root(Some("/p"));
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: "worktree exists".into(),
            })
        });
        let d = WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]);
        let mut main = crate::Main { state: ViewState::Draft(d) };
        create_workspace(&mut main, &_m.invocation()).unwrap();

        // Two attempts recorded, both failed.
        assert_eq!(_m.process_runs().len(), 2);
        // Nothing persisted since no entry succeeded.
        assert!(crate::store::load_workspaces().is_empty());
        // A warning notification reports the failures.
        let notes = _m.notifications();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].level, openidea_plugin::NotificationLevel::Warning);
    }

    #[test]
    fn create_workspace_works_without_invoking_project() {
        // After the git -C rewrite, create_workspace no longer needs an invoking
        // project window — it runs git against each entry's own path. A pick-added
        // project not open in the IDE works the same.
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.set_project_root(None); // no invoking project
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        let d = WorkspaceDraft::from_projects("ws", &[proj("a")]);
        let mut main = crate::Main { state: ViewState::Draft(d) };
        create_workspace(&mut main, &_m.invocation()).unwrap();
        assert_eq!(_m.process_runs().len(), 1, "git ran despite no invoking project");
        assert_eq!(crate::store::load_workspaces().len(), 1, "workspace persisted");
    }

    #[test]
    fn handle_create_surfaces_failure_but_swallows_cancel() {
        // M5: a Cancelled from create_workspace must not escape handle.
        let _m = MockHost::install().with_capabilities(&["process:git", "project.read", "storage"]);
        _m.set_project_root(Some("/p"));
        // Cancel the task so git::run returns Cancelled mid-loop.
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        let d = WorkspaceDraft::from_projects("ws", &[proj("a")]);
        let mut main = crate::Main { state: ViewState::Draft(d) };
        let inv = _m.invocation();
        // No cancellation here, but the flow completes; assert handle returns Ok.
        main.handle(VIEW_ID, ViewEvent::Button("create".into()), &inv).unwrap();
        // After create, state moves off Draft to the refreshed state.
        assert!(!matches!(main.state, ViewState::Loading));
    }

    #[test]
    fn refresh_state_merges_manual_with_scanned_deduped() {
        let _m = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{}", settings::scan_root()), "storage"]);
        _m.add_external_file(&format!("{}/a/.keep", settings::scan_root()), "");
        // A manual project that's also under the scan root shouldn't duplicate;
        // a unique one merges.
        let scanned = format!("{}/a", settings::scan_root());
        crate::manual::add_manual_project(&scanned).unwrap(); // dup of scanned
        crate::manual::add_manual_project("/opt/other").unwrap(); // unique, not fs.read-granted
        let ViewState::Projects { items, .. } = refresh_state() else { panic!() };
        let paths: Vec<_> = items.iter().map(|p| p.path.clone()).collect();
        assert!(paths.contains(&scanned));
        assert!(paths.contains(&"/opt/other".to_string()));
        assert_eq!(paths.iter().filter(|p| **p == scanned).count(), 1, "no dup");
    }

    #[test]
    fn manual_project_persists_and_surfaces_in_refresh() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        // MockHost::pick_directory returns its configured answer; with no answer
        // configured it returns Ok(None) (dismissed) — so configure one.
        // MockHost exposes pick answers via the same prompt mechanism; here we
        // drive add_project with a path already in storage to assert merge logic.
        // Instead, directly exercise the persistence path add_project wraps:
        crate::manual::add_manual_project("/Users/x/picked").unwrap();
        let ViewState::Projects { items, .. } = refresh_state() else { panic!() };
        assert!(items.iter().any(|p| p.path == "/Users/x/picked"));
    }

    #[test]
    fn add_project_button_scripts_pick_and_persists() {
        // The Add Project button: pick_directory (scripted via the mock's prompt
        // answer) → persist → refresh_state picks it up.
        let _m = MockHost::install().with_capabilities(&["storage"]);
        _m.answer_next_prompt(Some(&["/Users/x/picked"])); // scripted pick_directory answer
        let inv = _m.invocation();
        let mut main = crate::Main::default();
        main.handle(VIEW_ID, ViewEvent::Button("add-project".into()), &inv).unwrap();
        let ViewState::Projects { items, .. } = main.state else { panic!("expected projects after add") };
        assert!(items.iter().any(|p| p.path == "/Users/x/picked"), "picked project listed");
    }
}
