//! HTML rendering and the message protocol between the plugin's HTML
//! surfaces and the plugin.
//!
//! Two HTML surfaces talk to the plugin:
//!
//! * the **projects view** — an inline [`Body::Html`] frame (toolbar, shared
//!   filter, layered Workspaces/Projects tree);
//! * the **create-workspace dialog** — a modal `[[contributes.dialogs]]` page
//!   (`web/create_workspace.html`) that owns all editing state and posts the
//!   final payload on Create.
//!
//! Both call `openidea.postMessage(json)`; the plugin decodes here, mutates
//! state, and `refresh_view`s. The dialog's messages arrive with `view` set to
//! the dialog id and are routed in [`crate::views`].

use crate::model::{CreateEntry, Project, Workspace};

// ---------------------------------------------------------------------------
// Messages

/// An incoming message from an HTML surface, decoded from JSON.
///
/// Malformed JSON or unknown message types yield `None`; the plugin ignores
/// them rather than erroring (a buggy page must not crash the view).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    // -- projects view --
    /// Open a project (from the projects tree) in a new window.
    Open { path: String },
    /// Add a project (pick directory).
    Add,
    /// Begin a new workspace draft — opens the create-workspace dialog.
    NewWorkspace,
    /// Refresh.
    Refresh,
    /// Open every project in a saved workspace.
    WsOpen { name: String },
    /// Delete a saved workspace: removes its worktree folders, created
    /// branches, and the persisted record. `ws-delete-confirm` is the same
    /// after the user confirms the prompt.
    WsDelete { name: String, confirmed: bool },
    // -- create-workspace dialog --
    /// The dialog page loaded and wants the project list to render.
    Ready,
    /// Create the workspace with the given name and entries. `open` requests
    /// that each successful entry's directory be opened after create.
    Create { name: String, open: bool, entries: Vec<CreateEntry> },
}

impl Message {
    /// Decode a JSON message string from an HTML surface into a [`Message`].
    pub fn decode(raw: &str) -> Option<Message> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let obj = v.as_object()?;
        match obj.get("t")?.as_str()? {
            "open" => Some(Message::Open { path: str_field(obj, "path") }),
            "add" => Some(Message::Add),
            "new-workspace" => Some(Message::NewWorkspace),
            "refresh" => Some(Message::Refresh),
            "ws-open" => Some(Message::WsOpen { name: str_field(obj, "name") }),
            "ws-delete" => Some(Message::WsDelete { name: str_field(obj, "name"), confirmed: false }),
            "ws-delete-confirm" => Some(Message::WsDelete { name: str_field(obj, "name"), confirmed: true }),
            "ready" => Some(Message::Ready),
            "create" => {
                let name = str_field(obj, "name");
                let open = obj.get("open").and_then(|o| o.as_bool()).unwrap_or(false);
                let entries = obj
                    .get("entries")
                    .and_then(|e| e.as_array())
                    .map(|a| a.iter().filter_map(decode_entry).collect())
                    .unwrap_or_default();
                Some(Message::Create { name, open, entries })
            }
            _ => None,
        }
    }
}

fn decode_entry(v: &serde_json::Value) -> Option<CreateEntry> {
    let o = v.as_object()?;
    Some(CreateEntry {
        path: o.get("path")?.as_str()?.to_string(),
        name: o.get("name")?.as_str()?.to_string(),
        worktree: o.get("worktree").and_then(|w| w.as_bool()).unwrap_or(true),
        branch: o.get("branch").and_then(|b| b.as_str()).unwrap_or("").to_string(),
    })
}

fn str_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    obj.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

// ---------------------------------------------------------------------------
// Inline SVG icons

/// Circle-arrow icon — Refresh.
const ICO_REFRESH: &str = r#"<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4"><path d="M13.5 8a5.5 5.5 0 1 1-1.6-3.9M13.5 2.5v3h-3"/></svg>"#;

/// Stack/layers icon — the "New Workspace" toolbar button (a workspace is a
/// stack of projects). The tree row uses the same shape, inlined as a JS
/// constant inside `head()`'s script.
const ICO_STACK: &str = r#"<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M8 2 14 5.5 8 9 2 5.5z"/><path d="M2 8.5 8 12l6-3.5M2 11.5 8 15l6-3.5"/></svg>"#;

/// Plus icon — Add Project.
const ICO_PLUS: &str = r#"<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"><path d="M8 3v10M3 8h10"/></svg>"#;

// ---------------------------------------------------------------------------
// Projects view HTML

/// Shared `<style>` + `<script>` emitted once per frame. The frame HTML is
/// only regenerated on structural changes (rescan, add, workspace create /
/// delete) via `host::refresh_view`; in-frame interactions (expand/collapse,
/// filter typing) are handled by the page's own JS over the embedded
/// `PM_DATA`, so the filter input keeps its focus and the tree never
/// flickers on expand/collapse.
fn head() -> &'static str {
    r#"<style>
*{box-sizing:border-box;font-family:var(--openidea-font-ui,system-ui,-apple-system,sans-serif);font-size:var(--openidea-font-size,13px)}
body{margin:0;padding:6px}
.pm-toolbar{display:flex;align-items:center;gap:2px;margin-bottom:6px}
.pm-tbtn{display:inline-flex;align-items:center;justify-content:center;width:26px;height:26px;border:none;background:transparent;color:var(--openidea-fg-muted,#888);border-radius:var(--openidea-radius-control,6px);cursor:pointer}
.pm-tbtn:hover{background:var(--openidea-bg-hover,#393b40);color:var(--openidea-fg-strong,#fff)}
.pm-tbtn svg{width:16px;height:16px}
.pm-spacer{flex:1}
.pm-filter{margin:0 0 6px;height:var(--openidea-h-field,28px);position:relative;display:flex;align-items:center;background:var(--openidea-bg-input,#1e1f22);border:1px solid var(--openidea-border-button,#4a4d52);border-radius:var(--openidea-radius-control,6px);color:var(--openidea-fg);padding:0 10px 0 28px}
.pm-filter input{flex:1;background:transparent;border:none;outline:none;color:var(--openidea-fg);font:inherit}
.pm-filter svg{position:absolute;left:8px;width:14px;height:14px;color:var(--openidea-fg-faint,#7a7d81)}
.pm-group{font-weight:600;padding:6px 6px 3px;display:flex;align-items:center;gap:4px;color:var(--openidea-fg-strong,#fff)}
.pm-group .ct{color:var(--openidea-fg-faint,#888);font-weight:400;margin-left:4px;font-size:11px}
.pm-row{display:flex;align-items:center;gap:6px;height:var(--openidea-list-row-height,24px);padding:0 8px;border-radius:4px;cursor:default;color:var(--openidea-fg)}
.pm-row.click{cursor:pointer}
.pm-row.click:hover{background:var(--openidea-bg-hover,#393b40)}
.pm-chev{width:12px;flex:none;color:var(--openidea-fg-faint,#888);font-size:10px;text-align:center;cursor:pointer;border:none;background:transparent;padding:0;color:var(--openidea-fg-faint,#888)}
.pm-chev:hover{color:var(--openidea-fg-strong,#fff)}
.pm-ico{width:15px;height:15px;flex:none;display:inline-flex;align-items:center;justify-content:center;color:var(--openidea-fg-muted,#bcbec4)}
.pm-ico svg{width:14px;height:14px}
.pm-ws-ico{color:var(--openidea-accent,#3574f0)}
.pm-name{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pm-badge{color:var(--openidea-fg-faint,#888);font-size:11px;flex:none}
.pm-open{visibility:hidden;color:var(--openidea-fg-faint,#888);font-size:11px;flex:none}
.pm-row.click:hover .pm-open{visibility:visible}
.pm-del{visibility:hidden;display:inline-flex;align-items:center;justify-content:center;width:18px;height:18px;flex:none;border:none;background:transparent;color:var(--openidea-fg-faint,#888);border-radius:var(--openidea-radius-control,6px);cursor:pointer;padding:0}
.pm-row.click:hover .pm-del{visibility:visible}
.pm-del:hover{background:var(--openidea-bg-hover,#393b40);color:var(--openidea-danger,#e06c75)}
.pm-del svg{width:13px;height:13px}
.pm-child{padding-left:22px}
.pm-child2{padding-left:42px;opacity:.7}
.pm-child2:hover{background:transparent}
.pm-empty{color:var(--openidea-fg-faint,#888);padding:14px 10px;text-align:center;font-size:12px}
</style>
<script>
function pm(t,extra){var m={t:t};for(var k in extra)m[k]=extra[k];openidea.postMessage(JSON.stringify(m));}
var ICO_FOLDER='<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M2 4.5c0-.6.4-1 1-1h3l1.5 1.5H13c.6 0 1 .4 1 1V11c0 .6-.4 1-1 1H3c-.6 0-1-.4-1-1z"/></svg>';
var ICO_STACK='<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M8 2 14 5.5 8 9 2 5.5z"/><path d="M2 8.5 8 12l6-3.5M2 11.5 8 15l6-3.5"/></svg>';
var ICO_TRASH='<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5 5.2 13c.03.55.45 1 1 1h3.6c.55 0 .97-.45 1-1l.7-8.5M6.5 7v4.5M9.5 7v4.5"/></svg>';
var PM_DATA={workspaces:[],projects:[]};
var PM_OPEN={};               // workspace name → expanded (page-local, not persisted)
function pmSetData(d){PM_DATA=d;PM_OPEN={};pmRender();}
function pmRender(){
  var f=document.getElementById("pm-filter").value.trim().toLowerCase();
  var fOn=f.length>0;
  var html="";
  var wsHtml="",wsCount=0;
  PM_DATA.workspaces.forEach(function(ws){
    var nameHit=!fOn||ws.name.toLowerCase().includes(f);
    var kids=ws.children.filter(function(k){return !fOn||nameHit||k.toLowerCase().includes(f);});
    if(fOn&&!nameHit&&kids.length===0)return;
    wsCount++;
    var open=fOn||!!PM_OPEN[ws.name];
    wsHtml+='<div class="pm-row pm-child click" onclick="pm(\'ws-open\',{name:\''+pmJs(ws.name)+'\'})" title="打开工作区">'
      +'<button class="pm-chev" onclick="event.stopPropagation();pmToggle(\''+pmJs(ws.name)+'\')">'+(open?"▾":"▸")+'</button>'
      +'<span class="pm-ico pm-ws-ico">'+ICO_STACK+'</span>'
      +'<span class="pm-name">'+pmEsc(ws.name)+'</span>'
      +'<span class="pm-badge">'+ws.children.length+'</span>'
      +'<button class="pm-del" title="删除工作区（删除 worktree 文件夹及创建的分支）" onclick="event.stopPropagation();pm(\'ws-delete\',{name:\''+pmJs(ws.name)+'\'})">'+ICO_TRASH+'</button>'
      +'<span class="pm-open">打开 ↗</span></div>';
    // Children are always rendered (hidden when collapsed), so toggling only
    // flips display — no DOM rebuild, no flicker.
    wsHtml+='<div class="pm-kids" id="pm-kids-'+pmAttr(ws.name)+'" style="display:'+(open?"block":"none")+'">'
      +kids.map(function(k){return '<div class="pm-row pm-child2"><span class="pm-ico">'+ICO_FOLDER+'</span><span class="pm-name">'+pmEsc(k)+'</span></div>';}).join("")
      +'</div>';
  });
  if(wsCount>0)html+='<div class="pm-group">Workspaces<span class="ct">'+wsCount+'</span></div>'+wsHtml;
  var projHtml="";
  var projects=PM_DATA.projects.filter(function(p){return !fOn||p.toLowerCase().includes(f);});
  projects.forEach(function(path){
    var name=path.split("/").pop();
    projHtml+='<div class="pm-row pm-child click" onclick="pm(\'open\',{path:\''+pmJs(path)+'\'})" title="打开项目">'
      +'<span class="pm-ico">'+ICO_FOLDER+'</span><span class="pm-name">'+pmEsc(name)+'</span></div>';
  });
  if(projects.length>0){
    if(wsCount>0)html+='<div style="height:6px"></div>';
    html+='<div class="pm-group">Projects<span class="ct">'+projects.length+'</span></div>'+projHtml;
  }
  if(wsCount===0&&projects.length===0)html='<div class="pm-empty">No matches. Add a project with Add Project, or place a folder under ~/code_project.</div>';
  document.getElementById("pm-list").innerHTML=html;
}
function pmToggle(name){
  var kids=document.getElementById("pm-kids-"+pmAttr(name));
  var chev=kids.previousElementSibling.querySelector(".pm-chev");
  var open=PM_OPEN[name]=!PM_OPEN[name];
  kids.style.display=open?"block":"none";
  chev.textContent=open?"▾":"▸";
}
function pmEsc(s){return String(s).replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;").replace(/"/g,"&quot;").replace(/'/g,"&#39;");}
function pmAttr(s){return String(s).replace(/[^a-zA-Z0-9_-]/g,function(c){return "x"+c.charCodeAt(0).toString(16);});}
function pmJs(s){return String(s).replace(/\\/g,"\\\\").replace(/'/g,"\\'");}
</script>
"#
}

/// Render the projects view: an icon-only toolbar (Refresh / Add Project /
/// New Workspace), a shared filter box, and an empty list container. The list
/// itself is built client-side by `pmRender()` from `PM_DATA` embedded in the
/// script tag — expand/collapse and filter typing stay in the page (no
/// `refresh_view`, no focus loss, no flicker). Structural changes (rescan,
/// add, workspace create/delete) regenerate this frame.
///
/// `workspaces` are the saved workspaces; `projects` is the full (unfiltered)
/// project list — filtering happens in the page.
pub fn render_projects_html(workspaces: &[Workspace], projects: &[Project]) -> String {
    // PM_DATA: workspace children are basenames of each entry's project path
    // (display-only); projects are full paths (the page takes the basename).
    let ws_json: Vec<serde_json::Value> = workspaces
        .iter()
        .map(|ws| {
            let kids: Vec<String> = ws.entries.iter().map(|e| basename(&e.project_path)).collect();
            serde_json::json!({ "name": ws.name, "children": kids })
        })
        .collect();
    let proj_paths: Vec<String> = projects.iter().map(|p| p.path.clone()).collect();
    let data = serde_json::json!({ "workspaces": ws_json, "projects": proj_paths });

    format!(
        "{}<div class=\"pm-toolbar\"><button class=\"pm-tbtn\" title=\"Refresh\" onclick=\"pm('refresh')\">{}</button><span class=\"pm-spacer\"></span><button class=\"pm-tbtn\" title=\"New Workspace\" onclick=\"pm('new-workspace')\">{}</button><button class=\"pm-tbtn\" title=\"Add Project\" onclick=\"pm('add')\">{}</button></div><div class=\"pm-filter\"><svg viewBox=\"0 0 16 16\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\"><circle cx=\"7\" cy=\"7\" r=\"4.5\"/><path d=\"M10.5 10.5 14 14\"/></svg><input id=\"pm-filter\" placeholder=\"Filter workspaces & projects…\" oninput=\"pmRender()\"/></div><div id=\"pm-list\"></div><script>pmSetData({});pmRender()</script>",
        head(), ICO_REFRESH, ICO_STACK, ICO_PLUS, data
    )
}

/// `basename` of a path (last segment), for display-only workspace children.
pub fn basename(path: &str) -> String {
    path.trim_end_matches('/').rsplit_once('/').map(|(_, n)| n).unwrap_or(path).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CreateEntry, WorkspaceEntry};

    fn p(path: &str) -> Project {
        let name = basename(path);
        Project { path: path.into(), name }
    }

    #[test]
    fn decode_projects_messages() {
        assert_eq!(Message::decode(r#"{"t":"open","path":"/a"}"#), Some(Message::Open { path: "/a".into() }));
        assert_eq!(Message::decode(r#"{"t":"add"}"#), Some(Message::Add));
        assert_eq!(Message::decode(r#"{"t":"new-workspace"}"#), Some(Message::NewWorkspace));
        assert_eq!(Message::decode(r#"{"t":"refresh"}"#), Some(Message::Refresh));
        assert_eq!(Message::decode(r#"{"t":"ws-open","name":"ws1"}"#), Some(Message::WsOpen { name: "ws1".into() }));
        assert_eq!(
            Message::decode(r#"{"t":"ws-delete","name":"ws1"}"#),
            Some(Message::WsDelete { name: "ws1".into(), confirmed: false })
        );
        assert_eq!(
            Message::decode(r#"{"t":"ws-delete-confirm","name":"ws1"}"#),
            Some(Message::WsDelete { name: "ws1".into(), confirmed: true })
        );
        assert_eq!(Message::decode(r#"{"t":"ready"}"#), Some(Message::Ready));
    }

    #[test]
    fn decode_create_with_entries() {
        let raw = r#"{"t":"create","name":"ws","open":true,"entries":[{"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"},{"path":"/r/b","name":"b","worktree":false,"branch":""}]}"#;
        assert_eq!(
            Message::decode(raw),
            Some(Message::Create {
                name: "ws".into(),
                open: true,
                entries: vec![
                    CreateEntry { path: "/r/a".into(), name: "a".into(), worktree: true, branch: "a-ws".into() },
                    CreateEntry { path: "/r/b".into(), name: "b".into(), worktree: false, branch: "".into() },
                ],
            })
        );
    }

    #[test]
    fn decode_create_missing_entries_is_empty() {
        // A create with no entries array (or no `open` field) decodes to an
        // empty list / open=false, not None.
        assert_eq!(Message::decode(r#"{"t":"create","name":"ws"}"#), Some(Message::Create { name: "ws".into(), open: false, entries: vec![] }));
    }

    #[test]
    fn decode_entry_defaults_worktree_true() {
        // An entry missing "worktree" defaults to true (the dialog's default mode).
        let raw = r#"{"t":"create","name":"ws","entries":[{"path":"/r/a","name":"a","branch":"a-ws"}]}"#;
        let Some(Message::Create { entries, .. }) = Message::decode(raw) else { panic!() };
        assert!(entries[0].worktree);
    }

    #[test]
    fn decode_malformed_returns_none() {
        assert_eq!(Message::decode("not json"), None);
        assert_eq!(Message::decode(r#"{"t":"unknown"}"#), None);
        // A create with no name field decodes to an empty name; the handler
        // validates (name and entries must be non-empty) rather than decode.
        assert_eq!(
            Message::decode(r#"{"t":"create"}"#),
            Some(Message::Create { name: String::new(), open: false, entries: vec![] })
        );
    }

    #[test]
    fn render_projects_toolbar_is_icon_only() {
        // The toolbar must render icon buttons, not text labels, and New
        // Workspace is not a primary (blue) button.
        let html = render_projects_html(&[], &[p("/r/b")]);
        assert!(html.contains("pm-tbtn"), "icon button class present");
        assert!(html.contains("title=\"Refresh\"") && html.contains("title=\"New Workspace\"") && html.contains("title=\"Add Project\""));
        assert!(!html.contains(">Refresh<") && !html.contains(">New Workspace<") && !html.contains(">Add Project<"), "no text labels");
        assert!(!html.contains("primary"), "no primary styling");
    }

    #[test]
    fn render_projects_embeds_data_and_lets_page_render() {
        // The frame is a skeleton: toolbar + filter input + empty list
        // container; the tree itself is built by pmRender() from PM_DATA.
        let ws = Workspace {
            name: "ws1".into(),
            created_at: 0,
            entries: vec![WorkspaceEntry { project_path: "/r/a".into(), worktree_dir: None, branch: None, create_branch: false }],
        };
        let html = render_projects_html(&[ws], &[p("/r/b")]);
        assert!(html.contains("id=\"pm-list\""), "empty list container");
        assert!(html.contains("pmSetData("), "data embedded for the page");
        assert!(html.contains("\"name\":\"ws1\""), "workspace name in data");
        assert!(html.contains("\"children\":[\"a\"]"), "children are entry basenames");
        assert!(html.contains("\"projects\":[\"/r/b\"]"), "project paths in data");
        assert!(html.contains("oninput=\"pmRender()\""), "filter renders locally, no message");
        assert!(html.contains("pmToggle("), "expand/collapse is page-local");
        assert!(!html.contains("ws-expand"), "no expand round-trip");
    }
}
