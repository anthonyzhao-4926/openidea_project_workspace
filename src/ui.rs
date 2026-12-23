//! HTML body rendering and the message protocol between the view's inline
//! `Body::Html` frame and the plugin.
//!
//! The declarative bodies (`List`/`Table`) cannot express a shared filter box,
//! a collapsible (layered) workspace tree, or a two-column check picker, so the
//! projects panel and the workspace draft are rendered as HTML frames. A frame
//! calls `openidea.postMessage(json)` for every user action; the plugin decodes
//! it here and mutates state, then `refresh_view` re-renders the whole frame.

use crate::model::{DraftRow, Project, Workspace, WorkspaceDraft};

/// An incoming message from the HTML frame, decoded from JSON.
///
/// Malformed JSON or unknown message types yield `None`; the plugin ignores
/// them rather than erroring (a buggy frame must not crash the view).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Filter text changed in the shared search box (projects panel).
    Filter(String),
    /// A draft row's branch-name input changed.
    Branch { path: String, value: String },
    /// A draft row's mode toggle changed: `worktree` (create worktree + new
    /// branch) vs `open` (open the original project as-is).
    Mode { path: String, worktree: bool },
    /// Pick a project from the available column (adds it to the draft).
    Pick { path: String },
    /// Remove a project from the draft (✕ on a selected row).
    Unpick { path: String },
    /// Batch-apply a branch template (`{project}` substituted per row) to every
    /// worktree-mode row.
    Batch(String),
    /// Create the workspace with the given name.
    Create { name: String },
    /// Cancel the draft.
    Cancel,
    /// Open a project (from the projects panel) in a new window.
    Open { path: String },
    /// Add a project (pick directory).
    Add,
    /// Begin a new workspace draft.
    NewWorkspace,
    /// Refresh.
    Refresh,
    /// Expand/collapse a saved workspace in the layered tree.
    WsExpand { name: String },
    /// Open every project in a saved workspace.
    WsOpen { name: String },
}

impl Message {
    /// Decode a JSON message string from the frame into a [`Message`].
    pub fn decode(raw: &str) -> Option<Message> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let obj = v.as_object()?;
        match obj.get("t")?.as_str()? {
            "filter" => Some(Message::Filter(str_field(obj, "q"))),
            "branch" => Some(Message::Branch { path: str_field(obj, "path"), value: str_field(obj, "v") }),
            "mode" => Some(Message::Mode { path: str_field(obj, "path"), worktree: bool_field(obj, "worktree") }),
            "pick" => Some(Message::Pick { path: str_field(obj, "path") }),
            "unpick" => Some(Message::Unpick { path: str_field(obj, "path") }),
            "batch" => Some(Message::Batch(str_field(obj, "v"))),
            "create" => Some(Message::Create { name: str_field(obj, "name") }),
            "cancel" => Some(Message::Cancel),
            "open" => Some(Message::Open { path: str_field(obj, "path") }),
            "add" => Some(Message::Add),
            "new-workspace" => Some(Message::NewWorkspace),
            "refresh" => Some(Message::Refresh),
            "ws-expand" => Some(Message::WsExpand { name: str_field(obj, "name") }),
            "ws-open" => Some(Message::WsOpen { name: str_field(obj, "name") }),
            _ => None,
        }
    }
}

fn str_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    obj.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

fn bool_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    obj.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// HTML-escape a string for safe interpolation into the frame.
pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Case-insensitive substring match used by the shared filter box.
pub fn matches(query: &str, haystack: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || haystack.to_lowercase().contains(&q)
}

// ---------------------------------------------------------------------------
// Inline SVG icons

/// Branches graph icon — the "create worktree + new branch" mode.
const ICO_BRANCH: &str = r#"<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><circle cx="4.5" cy="8" r="1.7"/><circle cx="11.5" cy="4" r="1.7"/><circle cx="11.5" cy="12" r="1.7"/><path d="M6.1 7.4 9.9 4.6M6.1 8.6l3.8 2.8"/></svg>"#;

/// Folder icon — the "open original project" mode.
const ICO_FOLDER: &str = r#"<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M2 4.5c0-.6.4-1 1-1h3l1.5 1.5H13c.6 0 1 .4 1 1V11c0 .6-.4 1-1 1H3c-.6 0-1-.4-1-1z"/></svg>"#;

/// Stack/layers icon — a saved workspace node in the tree.
const ICO_STACK: &str = r#"<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M8 2 14 5.5 8 9 2 5.5z"/><path d="M2 8.5 8 12l6-3.5M2 11.5 8 15l6-3.5"/></svg>"#;

// ---------------------------------------------------------------------------
// HTML rendering

/// Shared `<style>` + `<script>` emitted once per frame. The frame is
/// re-rendered (full innerHTML swap) on every state change via
/// `host::refresh_view`; the filter input keeps focus because the script
/// refocuses it by id after a `filter` round-trip.
fn head() -> &'static str {
    r#"<style>
*{box-sizing:border-box;font-family:system-ui,-apple-system,sans-serif;font-size:13px}
body{margin:0;padding:6px}
.pm-filter{width:100%;height:26px;padding:0 8px 0 26px;border:1px solid var(--ide-border,#bbb);border-radius:6px;background:var(--ide-input,#fff);color:inherit;position:relative}
.pm-filter input{width:100%;height:100%;border:none;outline:none;background:transparent;color:inherit;font:inherit}
.pm-filter svg{position:absolute;left:7px;top:6px;width:14px;height:14px;opacity:.5}
.pm-group{font-weight:600;padding:6px 6px 3px;display:flex;align-items:center;gap:4px}
.pm-group .ct{color:var(--ide-fg-faint,#888);font-weight:400;margin-left:4px;font-size:11px}
.pm-row{display:flex;align-items:center;gap:6px;height:24px;padding:0 8px;border-radius:4px;cursor:default}
.pm-row.click{cursor:pointer}
.pm-row.click:hover{background:var(--ide-hover,#eef)}
.pm-chev{width:12px;flex:none;color:var(--ide-fg-faint,#888);font-size:10px;text-align:center;cursor:pointer;border:none;background:transparent;padding:0}
.pm-chev:hover{color:inherit}
.pm-ico{width:15px;height:15px;flex:none;display:inline-flex;align-items:center;justify-content:center}
.pm-ico svg{width:14px;height:14px}
.pm-name{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pm-badge{color:var(--ide-fg-faint,#888);font-size:11px;flex:none}
.pm-open{visibility:hidden;color:var(--ide-fg-faint,#888);font-size:11px;flex:none}
.pm-row.click:hover .pm-open{visibility:visible}
.pm-child{padding-left:22px}
.pm-child2{padding-left:42px;opacity:.7}
.pm-toolbar{display:flex;gap:6px;margin-bottom:6px}
.pm-btn{height:26px;padding:0 12px;border:1px solid var(--ide-border,#bbb);border-radius:6px;background:var(--ide-btn,#fff);color:inherit;cursor:pointer;font:inherit}
.pm-btn:hover{background:var(--ide-hover,#eef)}
.pm-btn.primary{background:var(--ide-accent,#3574f0);color:#fff;border-color:transparent}
.pm-btn:disabled{opacity:.5;cursor:not-allowed}
.pm-cols{display:flex;gap:8px;height:340px}
.pm-col{flex:1;min-width:0;display:flex;flex-direction:column;border:1px solid var(--ide-border,#bbb);border-radius:6px}
.pm-col-h{padding:6px 10px;font-weight:600;border-bottom:1px solid var(--ide-border,#bbb);display:flex;align-items:center;gap:6px}
.pm-col-h .ct{color:var(--ide-fg-faint,#888);font-weight:400;margin-left:auto;font-size:11px}
.pm-list{flex:1;overflow-y:auto;padding:4px}
.pm-pick{display:flex;align-items:center;gap:8px;height:28px;padding:0 10px;border-radius:4px;cursor:pointer}
.pm-pick:hover{background:var(--ide-hover,#eef)}
.pm-pick .chk{width:15px;height:15px;border:1.5px solid var(--ide-fg-faint,#888);border-radius:3px;flex:none}
.pm-pick:hover .chk{border-color:var(--ide-accent,#3574f0);background:var(--ide-accent,#3574f0)}
.pm-ritem{display:flex;align-items:center;gap:8px;height:34px;padding:0 8px 0 10px;border-radius:4px}
.pm-ritem:hover{background:var(--ide-hover,#eef)}
.pm-ritem .nm{flex:none;width:150px;min-width:60px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pm-mode{flex:none;width:22px;height:22px;border-radius:4px;border:1px solid transparent;background:transparent;color:var(--ide-fg-faint,#888);cursor:pointer;display:inline-flex;align-items:center;justify-content:center}
.pm-mode:hover{border-color:var(--ide-border,#bbb);background:var(--ide-btn,#fff)}
.pm-mode.on{color:var(--ide-accent,#3574f0)}
.pm-mode svg{width:15px;height:15px}
.pm-branch{flex:1;min-width:120px;height:24px;border:1px solid var(--ide-border,#bbb);border-radius:4px;background:var(--ide-input,#fff);color:inherit;padding:0 8px;font:inherit;font-size:12px;outline:none}
.pm-branch:focus{border-color:var(--ide-accent,#3574f0)}
.pm-branch:disabled{opacity:.35}
.pm-rm{flex:none;width:20px;height:20px;border:none;background:transparent;color:var(--ide-fg-faint,#888);border-radius:4px;cursor:pointer;font-size:12px}
.pm-rm:hover{background:var(--ide-hover,#eef);color:inherit}
.pm-batch{display:flex;align-items:center;gap:8px;padding:8px;border-bottom:1px solid var(--ide-border,#bbb)}
.pm-batch input{flex:1;height:26px;border:1px solid var(--ide-border,#bbb);border-radius:6px;background:var(--ide-input,#fff);color:inherit;padding:0 8px;font:inherit}
.pm-batch input:focus{border-color:var(--ide-accent,#3574f0)}
.pm-name-row{display:flex;align-items:center;gap:10px;padding:10px}
.pm-name-row label{color:var(--ide-fg-faint,#888);white-space:nowrap}
.pm-name-row input{height:26px;flex:1;max-width:280px;border:1px solid var(--ide-border,#bbb);border-radius:6px;background:var(--ide-input,#fff);color:inherit;padding:0 8px;font:inherit}
.pm-name-row input:focus{border-color:var(--ide-accent,#3574f0)}
.pm-empty{color:var(--ide-fg-faint,#888);padding:24px 10px;text-align:center;font-size:12px}
</style>
<script>
function pm(t,extra){var m={t:t};for(var k in extra)m[k]=extra[k];openidea.postMessage(JSON.stringify(m));}
var pmFocus=false,pmCaret=0;
function pmSaveFocus(){var e=document.getElementById("pm-filter");if(document.activeElement&&document.activeElement.id==="pm-filter"){pmFocus=true;pmCaret=e.selectionStart;}}
function pmRestoreFocus(){if(pmFocus){var e=document.getElementById("pm-filter");if(e){e.focus();try{e.setSelectionRange(pmCaret,pmCaret)}catch(_){}}pmFocus=false;}}
</script>
"#
}

/// Render the projects panel: a shared filter box, then a layered tree of
/// Workspaces (collapsible, children display-only) and Projects (click to open).
///
/// `workspaces` are the saved workspaces; `expanded` names which workspace node
/// is open; `filter` is the current query (echoed in the box); `projects` is the
/// full project list (already filtered by the caller for the Projects group,
/// but Workspaces children are filtered here against the query).
pub fn render_projects_html(
    workspaces: &[Workspace],
    expanded: &std::collections::HashSet<String>,
    filter: &str,
    projects: &[Project],
) -> String {
    let f = filter.trim().to_lowercase();
    let f_on = !f.is_empty();
    let hit = |s: &str| s.to_lowercase().contains(&f);

    // Workspaces group: a workspace shows if its name matches (then all its
    // children) or any child matches (then only matching children, forced open).
    let mut ws_html = String::new();
    let mut ws_count = 0;
    for ws in workspaces {
        let name_hit = !f_on || hit(&ws.name);
        let kids: Vec<&str> = ws
            .entries
            .iter()
            .map(|e| e.project_path.as_str())
            .filter(|p| !f_on || name_hit || hit(&basename(p)))
            .collect();
        if f_on && !name_hit && kids.is_empty() {
            continue;
        }
        ws_count += 1;
        let open = if f_on { true } else { expanded.contains(&ws.name) };
        ws_html.push_str(&format!(
            "<div class=\"pm-row pm-child click\" onclick=\"pm('ws-open',{{name:'{}'}})\"><button class=\"pm-chev\" onclick=\"event.stopPropagation();pm('ws-expand',{{name:'{}'}})\">{}</button><span class=\"pm-ico\">{}</span><span class=\"pm-name\">{}</span><span class=\"pm-badge\">{}</span><span class=\"pm-open\">打开 ↗</span></div>",
            esc(&ws.name), esc(&ws.name), if open { "▾" } else { "▸" }, ICO_STACK, esc(&ws.name), ws.entries.len()
        ));
        if open {
            for k in &kids {
                ws_html.push_str(&format!(
                    "<div class=\"pm-row pm-child2\"><span class=\"pm-ico\">{}</span><span class=\"pm-name\">{}</span></div>",
                    ICO_FOLDER, esc(&basename(k))
                ));
            }
        }
    }

    // Projects group (already filtered by the caller).
    let mut proj_html = String::new();
    for p in projects {
        proj_html.push_str(&format!(
            "<div class=\"pm-row pm-child click\" onclick=\"pm('open',{{path:'{}'}})\"><span class=\"pm-ico\">{}</span><span class=\"pm-name\">{}</span></div>",
            esc(&p.path), ICO_FOLDER, esc(&p.name)
        ));
    }

    let groups = if ws_count == 0 && projects.is_empty() {
        String::from("<div class=\"pm-empty\">No matches. Add a project with Add Project, or place a folder under ~/code_project.</div>")
    } else {
        let mut s = String::new();
        if ws_count > 0 {
            s.push_str(&format!("<div class=\"pm-group\">Workspaces<span class=\"ct\">{}</span></div>{}", ws_count, ws_html));
        }
        if !projects.is_empty() {
            if ws_count > 0 {
                s.push_str("<div style=\"height:6px\"></div>");
            }
            s.push_str(&format!("<div class=\"pm-group\">Projects<span class=\"ct\">{}</span></div>{}", projects.len(), proj_html));
        }
        s
    };

    format!(
        "{}<div class=\"pm-toolbar\"><button class=\"pm-btn\" onclick=\"pm('refresh')\">Refresh</button><button class=\"pm-btn\" onclick=\"pm('add')\">Add Project</button><button class=\"pm-btn primary\" onclick=\"pm('new-workspace')\">New Workspace</button></div><div class=\"pm-filter\" style=\"position:relative\"><svg viewBox=\"0 0 16 16\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\"><circle cx=\"7\" cy=\"7\" r=\"4.5\"/><path d=\"M10.5 10.5 14 14\"/></svg><input id=\"pm-filter\" placeholder=\"Filter workspaces & projects…\" value=\"{}\" oninput=\"pmSaveFocus();pm('filter',{{q:this.value}})\"/></div>{}<script>pmRestoreFocus()</script>",
        head(), esc(filter), groups
    )
}

/// Render the workspace draft as a two-column picker: left = available projects
/// (click to pick → moves to right), right = selected rows each with a mode
/// toggle (branch graph vs folder) and a branch-name input.
pub fn render_draft_html(d: &WorkspaceDraft, available: &[Project], filter: &str) -> String {
    let selected: std::collections::HashSet<&str> = d.rows.iter().map(|r| r.project.path.as_str()).collect();
    let f = filter.trim().to_lowercase();

    // Left column: not-yet-selected projects, filtered.
    let mut left = String::new();
    let avail: Vec<&Project> = available
        .iter()
        .filter(|p| !selected.contains(p.path.as_str()) && (f.is_empty() || p.name.to_lowercase().contains(&f) || p.path.to_lowercase().contains(&f)))
        .collect();
    if avail.is_empty() {
        left.push_str("<div class=\"pm-empty\">No projects to add.</div>");
    } else {
        for p in &avail {
            left.push_str(&format!(
                "<div class=\"pm-pick\" onclick=\"pm('pick',{{path:'{}'}})\"><span class=\"chk\"></span><span class=\"pm-name\">{}</span></div>",
                esc(&p.path), esc(&p.name)
            ));
        }
    }

    // Right column: selected rows.
    let mut right = String::new();
    if d.rows.is_empty() {
        right.push_str("<div class=\"pm-empty\">Pick projects from the left to build your workspace.</div>");
    } else {
        for r in &d.rows {
            right.push_str(&row_html(r));
        }
    }

    format!(
        "{}<div class=\"pm-name-row\"><label>Workspace name</label><input value=\"{}\" id=\"pm-wsname\"/></div><div class=\"pm-cols\"><div class=\"pm-col\"><div class=\"pm-col-h\">Available projects<span class=\"ct\">{}</span></div><div class=\"pm-list\">{}</div></div><div class=\"pm-col\"><div class=\"pm-col-h\">Selected for workspace<span class=\"ct\">{}</span></div><div class=\"pm-batch\"><input id=\"pm-batch\" placeholder=\"批量分支名（支持 {{project}} 占位）\"/><button class=\"pm-btn\" onclick=\"pm('batch',{{v:document.getElementById('pm-batch').value}})\">应用到全部</button></div><div class=\"pm-list\">{}</div></div></div><div style=\"display:flex;gap:8px;justify-content:flex-end;padding:8px\"><button class=\"pm-btn\" onclick=\"pm('cancel')\">Cancel</button><button class=\"pm-btn primary\" onclick=\"pm('create',{{name:document.getElementById('pm-wsname').value}})\">Create</button></div>",
        head(), esc(&d.name), avail.len(), left, d.rows.len(), right
    )
}

fn row_html(r: &DraftRow) -> String {
    let mode_icon = if r.worktree { ICO_BRANCH } else { ICO_FOLDER };
    let mode_title = if r.worktree {
        "创建 worktree + 新分支（点击改为直接打开）"
    } else {
        "直接打开原项目（点击改为创建 worktree + 新分支）"
    };
    format!(
        "<div class=\"pm-ritem\"><span class=\"nm\" title=\"{}\">{}</span><button class=\"pm-mode {}\" title=\"{}\" onclick=\"pm('mode',{{path:'{}',worktree:{}}})\">{}</button><input class=\"pm-branch\" value=\"{}\" placeholder=\"新分支名\" {} oninput=\"pm('branch',{{path:'{}',v:this.value}})\"/><button class=\"pm-rm\" title=\"移回左侧\" onclick=\"pm('unpick',{{path:'{}'}})\">✕</button></div>",
        esc(&r.project.name), esc(&r.project.name),
        if r.worktree { "on" } else { "" }, mode_title, esc(&r.project.path), !r.worktree, mode_icon,
        esc(&r.branch), if r.worktree { "" } else { "disabled" }, esc(&r.project.path),
        esc(&r.project.path),
    )
}

/// `basename` of a path (last segment), for display-only workspace children.
pub fn basename(path: &str) -> String {
    path.trim_end_matches('/').rsplit_once('/').map(|(_, n)| n).unwrap_or(path).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Project, WorkspaceEntry};

    fn p(path: &str) -> Project {
        let name = basename(path);
        Project { path: path.into(), name }
    }

    #[test]
    fn decode_filter() {
        assert_eq!(Message::decode(r#"{"t":"filter","q":"foo"}"#), Some(Message::Filter("foo".into())));
    }
    #[test]
    fn decode_branch() {
        assert_eq!(
            Message::decode(r#"{"t":"branch","path":"/a","v":"feat/x"}"#),
            Some(Message::Branch { path: "/a".into(), value: "feat/x".into() })
        );
    }
    #[test]
    fn decode_mode() {
        assert_eq!(
            Message::decode(r#"{"t":"mode","path":"/a","worktree":false}"#),
            Some(Message::Mode { path: "/a".into(), worktree: false })
        );
    }
    #[test]
    fn decode_pick_unpick() {
        assert_eq!(Message::decode(r#"{"t":"pick","path":"/a"}"#), Some(Message::Pick { path: "/a".into() }));
        assert_eq!(Message::decode(r#"{"t":"unpick","path":"/a"}"#), Some(Message::Unpick { path: "/a".into() }));
    }
    #[test]
    fn decode_batch_create() {
        assert_eq!(Message::decode(r#"{"t":"batch","v":"feat/{project}"}"#), Some(Message::Batch("feat/{project}".into())));
        assert_eq!(Message::decode(r#"{"t":"create","name":"ws1"}"#), Some(Message::Create { name: "ws1".into() }));
    }
    #[test]
    fn decode_simple() {
        assert_eq!(Message::decode(r#"{"t":"open","path":"/x"}"#), Some(Message::Open { path: "/x".into() }));
        assert_eq!(Message::decode(r#"{"t":"add"}"#), Some(Message::Add));
        assert_eq!(Message::decode(r#"{"t":"new-workspace"}"#), Some(Message::NewWorkspace));
        assert_eq!(Message::decode(r#"{"t":"refresh"}"#), Some(Message::Refresh));
        assert_eq!(Message::decode(r#"{"t":"cancel"}"#), Some(Message::Cancel));
    }
    #[test]
    fn decode_ws() {
        assert_eq!(Message::decode(r#"{"t":"ws-expand","name":"ws1"}"#), Some(Message::WsExpand { name: "ws1".into() }));
        assert_eq!(Message::decode(r#"{"t":"ws-open","name":"ws1"}"#), Some(Message::WsOpen { name: "ws1".into() }));
    }
    #[test]
    fn decode_malformed_returns_none() {
        assert_eq!(Message::decode("not json"), None);
        assert_eq!(Message::decode(r#"{"t":"unknown"}"#), None);
    }
    #[test]
    fn matches_case_insensitive_substring() {
        assert!(matches("API", "/Users/x/API-server"));
        assert!(matches("", "anything"));
        assert!(!matches("zzz", "api"));
    }
    #[test]
    fn esc_escapes_special() {
        assert_eq!(esc("a<b>&\"c"), "a&lt;b&gt;&amp;&quot;c");
    }
    #[test]
    fn render_projects_layered_with_filter() {
        let ws = Workspace {
            name: "ws1".into(),
            created_at: 0,
            entries: vec![WorkspaceEntry { project_path: "/r/a".into(), worktree_dir: None, branch: None, create_branch: false }],
        };
        let expanded = std::collections::HashSet::new();
        // No filter: workspace collapsed (▸), child hidden.
        let html = render_projects_html(&[ws.clone()], &expanded, "", &[p("/r/b")]);
        assert!(html.contains("▸") && !html.contains("basename(/r/a)"));
        assert!(html.contains("ws1") && html.contains("/r/b"));
        // Filter matches a child: workspace forced open (▾), child shown.
        let html = render_projects_html(&[ws], &expanded, "a", &[p("/r/b")]);
        assert!(html.contains("▾"));
        assert!(html.contains("a</span>")); // basename of /r/a is "a"
    }
    #[test]
    fn render_draft_shows_available_and_selected() {
        let avail = vec![p("/r/a"), p("/r/b")];
        let d = WorkspaceDraft::from_projects("ws", &[p("/r/a")]);
        let html = render_draft_html(&d, &avail, "");
        // /r/b is available (pick), /r/a is in selected (mode/branch).
        assert!(html.contains("pm('pick',{path:'/r/b'}"));
        assert!(html.contains("pm('branch',{path:'/r/a'"));
    }
}
