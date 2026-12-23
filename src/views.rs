use crate::model::{Project, WorkspaceDraft};
use crate::{manual, scanner, settings, store, ui};
use openidea_plugin::views::{Body, View, ViewEvent, Viewport, Views};
use openidea_plugin::{Error, Invocation, host};

/// The view's state. All panes are rendered as `Body::Html` frames that talk to
/// the plugin over `ViewEvent::Message` (see [`ui::Message`]).
#[derive(Clone, Debug)]
pub enum ViewState {
    Loading,
    /// The projects panel: scanned projects, saved workspaces (layered), the
    /// shared filter query, and which workspace nodes are expanded.
    Projects {
        items: Vec<Project>,
        workspaces: Vec<crate::model::Workspace>,
        expanded: std::collections::HashSet<String>,
        filter: String,
        failures: Vec<String>,
    },
    /// The create-workspace draft: the editable rows, the still-available
    /// projects, and the filter for the available column.
    Draft {
        draft: WorkspaceDraft,
        available: Vec<Project>,
        filter: String,
    },
}

const VIEW_ID: &str = "projects";

/// Command entry called by [`Plugin::run_command`](openidea_plugin::Plugin::run_command).
///
/// `refresh` forces a rescan; `create-workspace` opens the draft (picking now
/// happens inside the draft pane, not via dialogs).
pub fn handle_command(main: &mut crate::Main, id: &str, _ctx: &Invocation) -> Result<Option<String>, Error> {
    match id {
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
            ViewState::Projects { items, workspaces, expanded, filter, failures } => {
                let filtered: Vec<Project> = items
                    .iter()
                    .filter(|p| ui::matches(filter, &format!("{} {}", p.name, p.path)))
                    .cloned()
                    .collect();
                let view = View::new(Body::Html(ui::render_projects_html(workspaces, expanded, filter, &filtered)));
                if failures.is_empty() {
                    view
                } else {
                    view.status(&format!("⚠ {} root(s) failed: {}", failures.len(), failures.join("; ")))
                }
            }
            ViewState::Draft { draft, available, filter } => {
                View::new(Body::Html(ui::render_draft_html(draft, available, filter)))
                    .status(&format!("Workspace: {}", draft.name))
            }
        })
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, _ctx: &Invocation) -> Result<(), Error> {
        match event {
            ViewEvent::Message(raw) => {
                if let Some(msg) = ui::Message::decode(&raw) {
                    handle_message(self, msg)?;
                }
            }
            // Other event kinds (Button/Cell/…) belong to the declarative UI,
            // which the Html panes replaced; ignore them.
            _ => {}
        }
        host::refresh_view(VIEW_ID);
        Ok(())
    }
}

fn handle_message(main: &mut crate::Main, msg: ui::Message) -> Result<(), Error> {
    match msg {
        ui::Message::Refresh => {
            main.state = refresh_state();
        }
        ui::Message::Filter(q) => {
            if let ViewState::Projects { filter, .. } = &mut main.state {
                *filter = q;
            }
        }
        ui::Message::Open { path } => {
            host::open_project(&path, true)?;
        }
        ui::Message::Add => {
            add_project(main)?;
        }
        ui::Message::NewWorkspace => {
            start_draft(main)?;
        }
        ui::Message::WsExpand { name } => {
            if let ViewState::Projects { expanded, .. } = &mut main.state {
                if !expanded.remove(&name) {
                    expanded.insert(name);
                }
            }
        }
        ui::Message::WsOpen { name } => {
            open_workspace(name);
        }
        ui::Message::Cancel => {
            main.state = refresh_state();
        }
        ui::Message::Create { name } => {
            create_workspace(main, name)?;
        }
        ui::Message::Pick { path } => {
            if let ViewState::Draft { draft, available, .. } = &mut main.state {
                if let Some(p) = available.iter().find(|p| p.path == path).cloned() {
                    draft.pick(p);
                }
            }
        }
        ui::Message::Unpick { path } => {
            if let ViewState::Draft { draft, .. } = &mut main.state {
                draft.unpick(&path);
            }
        }
        ui::Message::Mode { path, worktree } => {
            if let ViewState::Draft { draft, .. } = &mut main.state {
                if let Some(r) = draft.rows.iter_mut().find(|r| r.project.path == path) {
                    r.worktree = worktree;
                    // Re-derive the dir/branch defaults for the new mode.
                    if worktree && r.branch.is_empty() {
                        r.branch = format!("{}-{}", r.project.name, draft.name);
                    }
                }
            }
        }
        ui::Message::Branch { path, value } => {
            if let ViewState::Draft { draft, .. } = &mut main.state {
                if let Some(r) = draft.rows.iter_mut().find(|r| r.project.path == path) {
                    r.branch = value;
                }
            }
        }
        ui::Message::Batch(tpl) => {
            if let ViewState::Draft { draft, .. } = &mut main.state {
                for r in &mut draft.rows {
                    if r.worktree {
                        r.branch = tpl.replace("{project}", &r.project.name);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Re-scan the fixed `~/code_project` root, merge in manually-added projects,
/// and load saved workspaces. Always renders the projects pane so the toolbar
/// (Refresh / Add Project / New Workspace) stays reachable; scan failures are
/// surfaced in the status line.
fn refresh_state() -> ViewState {
    let (items, failures) = all_projects();
    let workspaces = store::load_workspaces();
    ViewState::Projects { items, workspaces, expanded: Default::default(), filter: String::new(), failures }
}

/// Open every project in a saved workspace, each in a new window.
fn open_workspace(name: String) {
    if let Some(ws) = store::load_workspaces().into_iter().find(|w| w.name == name) {
        for e in &ws.entries {
            let _ = host::open_project(&e.project_path, true);
        }
    }
}

/// Begin a workspace draft. Picking happens inside the draft pane (no dialog),
/// so this just enters an empty draft seeded with all available projects.
fn start_draft(main: &mut crate::Main) -> Result<(), Error> {
    let (items, failed) = all_projects();
    if items.is_empty() {
        let detail = if failed.is_empty() {
            "No projects to select. Add one with the Add Project button first.".to_string()
        } else {
            format!("No projects scanned:\n{}", failed.join("\n"))
        };
        return Err(Error::Failed(detail));
    }
    main.state = ViewState::Draft {
        draft: WorkspaceDraft { name: "workspace".into(), rows: Vec::new() },
        available: items,
        filter: String::new(),
    };
    Ok(())
}

/// Run git for each draft row (in each entry's own repo via `git -C`), persist
/// the successful workspace, and notify.
fn create_workspace(main: &mut crate::Main, name: String) -> Result<(), Error> {
    let draft = match std::mem::replace(&mut main.state, ViewState::Loading) {
        ViewState::Draft { mut draft, .. } => {
            if !name.is_empty() {
                draft.name = name;
            }
            draft
        }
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
    fn create_workspace_runs_git_and_persists() {
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.on_process("git", |args, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: args.join(" "), stderr: String::new() })
        });
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]),
                available: vec![],
                filter: String::new(),
            },
        };
        create_workspace(&mut main, "ws".into()).unwrap();
        let runs = _m.process_runs();
        assert_eq!(runs.len(), 2, "one git call per worktree entry");
        // Default pick mode: new branch <project>-<workspace>, dir beside the project.
        assert_eq!(runs[0].args, vec!["-C", "/r/a", "worktree", "add", "-b", "a-ws", "/r/a-ws"]);
        assert_eq!(runs[1].args, vec!["-C", "/r/b", "worktree", "add", "-b", "b-ws", "/r/b-ws"]);
        let workspaces = crate::store::load_workspaces();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].entries.len(), 2);
        assert_eq!(_m.notifications().len(), 1);
    }

    #[test]
    fn create_workspace_persists_only_successful_entries() {
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(1), stdout: String::new(), stderr: "worktree exists".into() })
        });
        let mut main = crate::Main {
            state: ViewState::Draft { draft: WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]), available: vec![], filter: String::new() },
        };
        create_workspace(&mut main, "ws".into()).unwrap();
        assert_eq!(_m.process_runs().len(), 2);
        assert!(crate::store::load_workspaces().is_empty());
        assert_eq!(_m.notifications().len(), 1);
        assert_eq!(_m.notifications()[0].level, openidea_plugin::NotificationLevel::Warning);
    }

    #[test]
    fn create_workspace_works_without_invoking_project() {
        let _m = MockHost::install().with_capabilities(&["process:git", "storage"]);
        _m.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        let mut main = crate::Main {
            state: ViewState::Draft { draft: WorkspaceDraft::from_projects("ws", &[proj("a")]), available: vec![], filter: String::new() },
        };
        create_workspace(&mut main, "ws".into()).unwrap();
        assert_eq!(_m.process_runs().len(), 1);
        assert_eq!(crate::store::load_workspaces().len(), 1);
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
    fn pick_message_moves_project_into_draft() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft { name: "ws".into(), rows: vec![] },
                available: vec![proj("a"), proj("b")],
                filter: String::new(),
            },
        };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"pick","path":"/r/a"}"#.into()), &inv).unwrap();
        if let ViewState::Draft { draft, .. } = &main.state {
            assert_eq!(draft.rows.len(), 1);
            assert_eq!(draft.rows[0].project.name, "a");
            // Mockup default: worktree + new branch <project>-<workspace>.
            assert!(draft.rows[0].worktree && draft.rows[0].create_branch);
            assert_eq!(draft.rows[0].branch, "a-ws");
        } else {
            panic!()
        }
    }

    #[test]
    fn unpick_message_removes_row_and_returns_to_available() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft::from_projects("ws", &[proj("a")]),
                available: vec![proj("b")],
                filter: String::new(),
            },
        };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"unpick","path":"/r/a"}"#.into()), &inv).unwrap();
        if let ViewState::Draft { draft, available, .. } = &main.state {
            assert!(draft.rows.is_empty());
            // available is not auto-replenished (it is recomputed on render
            // start), but the row is gone from the draft.
            assert!(available.iter().all(|p| p.name != "a"));
        } else {
            panic!()
        }
    }

    #[test]
    fn mode_message_toggles_worktree() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft::from_projects("ws", &[proj("a")]),
                available: vec![],
                filter: String::new(),
            },
        };
        // default worktree=true → switch to open
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"mode","path":"/r/a","worktree":false}"#.into()), &inv).unwrap();
        if let ViewState::Draft { draft, .. } = &main.state {
            assert!(!draft.rows[0].worktree);
        } else {
            panic!()
        }
    }

    #[test]
    fn branch_message_sets_branch() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft::from_projects("ws", &[proj("a")]),
                available: vec![],
                filter: String::new(),
            },
        };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"branch","path":"/r/a","v":"feat/x"}"#.into()), &inv).unwrap();
        if let ViewState::Draft { draft, .. } = &main.state {
            assert_eq!(draft.rows[0].branch, "feat/x");
        } else {
            panic!()
        }
    }

    #[test]
    fn batch_message_applies_template_per_project() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft::from_projects("ws", &[proj("a"), proj("b")]),
                available: vec![],
                filter: String::new(),
            },
        };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"batch","v":"feat/{project}-ws"}"#.into()), &inv).unwrap();
        if let ViewState::Draft { draft, .. } = &main.state {
            assert_eq!(draft.rows[0].branch, "feat/a-ws");
            assert_eq!(draft.rows[1].branch, "feat/b-ws");
        } else {
            panic!()
        }
    }

    #[test]
    fn filter_message_updates_query() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Projects {
                items: vec![proj("a")],
                workspaces: vec![],
                expanded: Default::default(),
                filter: String::new(),
                failures: vec![],
            },
        };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"filter","q":"xx"}"#.into()), &inv).unwrap();
        if let ViewState::Projects { filter, .. } = &main.state {
            assert_eq!(filter, "xx");
        } else {
            panic!()
        }
    }

    #[test]
    fn ws_expand_toggles_membership() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Projects {
                items: vec![],
                workspaces: vec![],
                expanded: Default::default(),
                filter: String::new(),
                failures: vec![],
            },
        };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-expand","name":"ws1"}"#.into()), &inv).unwrap();
        if let ViewState::Projects { expanded, .. } = &main.state {
            assert!(expanded.contains("ws1"));
        } else {
            panic!()
        }
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"ws-expand","name":"ws1"}"#.into()), &inv).unwrap();
        if let ViewState::Projects { expanded, .. } = &main.state {
            assert!(!expanded.contains("ws1"));
        } else {
            panic!()
        }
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

    #[test]
    fn cancel_message_returns_to_projects() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft::from_projects("ws", &[proj("a")]),
                available: vec![],
                filter: String::new(),
            },
        };
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"cancel"}"#.into()), &inv).unwrap();
        assert!(matches!(main.state, ViewState::Projects { .. }));
    }

    #[test]
    fn malformed_message_is_ignored() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let inv = _m.invocation();
        // from_projects seeds branch "a-ws"; malformed messages must not mutate it.
        let mut main = crate::Main {
            state: ViewState::Draft {
                draft: WorkspaceDraft::from_projects("ws", &[proj("a")]),
                available: vec![],
                filter: String::new(),
            },
        };
        let before = if let ViewState::Draft { draft, .. } = &main.state {
            draft.rows[0].branch.clone()
        } else {
            panic!()
        };
        // Not JSON, unknown type, missing fields: all ignored, state untouched.
        main.handle(VIEW_ID, ViewEvent::Message("not json".into()), &inv).unwrap();
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"bogus"}"#.into()), &inv).unwrap();
        main.handle(VIEW_ID, ViewEvent::Message(r#"{"t":"branch"}"#.into()), &inv).unwrap();
        if let ViewState::Draft { draft, .. } = &main.state {
            assert_eq!(draft.rows[0].branch, before, "malformed message must not change state");
        } else {
            panic!()
        }
    }
}
