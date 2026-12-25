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
    /// Remove a manually-added project from the list (does not delete files).
    Remove { path: String },
    /// Begin a new workspace draft — opens the create-workspace dialog.
    NewWorkspace,
    /// The Add Project hint dialog was confirmed. `dont_show_again` is the
    /// checkbox state ("后续不再提示"); when true the hint is suppressed from
    /// now on, then the original Add Project flow proceeds.
    AddHintContinue { dont_show_again: bool },
    /// The Add Project hint dialog was cancelled. When `dont_show_again` is
    /// true the hint is suppressed even though no project was added.
    AddHintCancel { dont_show_again: bool },
    /// Edit a saved workspace — opens the edit-workspace dialog.
    WsEdit { name: String },
    /// Refresh.
    Refresh,
    /// Persist whether project rows show the full path after the name.
    ShowPath { on: bool },
    /// Open a saved workspace folder (OpenIdea multi-project workspace).
    WsOpen { name: String },
    /// Delete a saved workspace: removes its worktree folders, created
    /// branches, and the persisted record. `ws-delete-confirm` is the same
    /// after the user confirms the prompt.
    WsDelete { name: String, confirmed: bool },
    // -- create-workspace dialog --
    /// The dialog page loaded and wants the project list to render.
    Ready,
    /// Create the workspace with the given name and entries. `open` requests
    /// that the OpenIdea workspace folder be opened after create.
    Create { name: String, open: bool, entries: Vec<CreateEntry> },
    /// Save edits to an existing workspace. `original_name` is the name when
    /// the dialog opened; `name` may differ if the user renamed it.
    Update { original_name: String, name: String, open: bool, entries: Vec<CreateEntry> },
}

impl Message {
    /// Decode a JSON message string from an HTML surface into a [`Message`].
    pub fn decode(raw: &str) -> Option<Message> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let obj = v.as_object()?;
        match obj.get("t")?.as_str()? {
            "open" => Some(Message::Open { path: str_field(obj, "path") }),
            "add" => Some(Message::Add),
            "remove" => Some(Message::Remove { path: str_field(obj, "path") }),
            "new-workspace" => Some(Message::NewWorkspace),
            "hint-continue" => Some(Message::AddHintContinue {
                dont_show_again: obj.get("dontShowAgain").and_then(|v| v.as_bool()).unwrap_or(false),
            }),
            "hint-cancel" => Some(Message::AddHintCancel {
                dont_show_again: obj.get("dontShowAgain").and_then(|v| v.as_bool()).unwrap_or(false),
            }),
            "ws-edit" => Some(Message::WsEdit { name: str_field(obj, "name") }),
            "refresh" => Some(Message::Refresh),
            "show-path" => Some(Message::ShowPath { on: obj.get("on").and_then(|v| v.as_bool()).unwrap_or(false) }),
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
            "update" => {
                let original_name = str_field(obj, "originalName");
                let name = str_field(obj, "name");
                let open = obj.get("open").and_then(|o| o.as_bool()).unwrap_or(false);
                let entries = obj
                    .get("entries")
                    .and_then(|e| e.as_array())
                    .map(|a| a.iter().filter_map(decode_entry).collect())
                    .unwrap_or_default();
                Some(Message::Update { original_name, name, open, entries })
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
// Projects view HTML

/// Shared `<style>` + `<script>` emitted once per frame. The frame HTML is
/// only regenerated on structural changes (rescan, add, workspace create /
/// delete) via `host::refresh_view`; in-frame interactions (expand/collapse,
/// filter typing) are handled by the page's own JS over the embedded
/// `PM_DATA`, so the filter input keeps its focus and the tree never
/// flickers on expand/collapse.
fn head() -> &'static str {
    r##"<style>
*{box-sizing:border-box;font-family:var(--openidea-font-ui,system-ui,-apple-system,sans-serif);font-size:var(--openidea-font-size,13px)}
body{margin:0;padding:6px}
.pm-tbtn{display:inline-flex;align-items:center;justify-content:center;width:26px;height:26px;border:none;background:transparent;color:var(--openidea-fg-muted,#888);border-radius:var(--openidea-radius-control,6px);cursor:pointer}
.pm-tbtn:hover{background:var(--openidea-bg-hover,#393b40);color:var(--openidea-fg-strong,#fff)}
.pm-tbtn svg{width:16px;height:16px}
.pm-filter{margin:0 0 6px;height:var(--openidea-h-field,28px);position:relative;display:flex;align-items:center;background:var(--openidea-bg-input,#1e1f22);border:1px solid var(--openidea-border-button,#4a4d52);border-radius:var(--openidea-radius-control,6px);color:var(--openidea-fg);padding:0 10px 0 28px}
.pm-filter input{flex:1;background:transparent;border:none;outline:none;color:var(--openidea-fg);font:inherit;text-transform:none}
.pm-filter svg{position:absolute;left:8px;width:14px;height:14px;color:var(--openidea-fg-faint,#7a7d81)}
.pm-group{font-weight:600;padding:6px 6px 3px;display:flex;align-items:center;gap:4px;color:var(--openidea-fg-strong,#fff)}
.pm-group .btns{margin-left:auto;display:inline-flex;align-items:center;gap:2px}
.pm-row{display:flex;align-items:center;gap:6px;height:var(--openidea-list-row-height,24px);padding:0 8px;border-radius:4px;cursor:default;color:var(--openidea-fg)}
.pm-row.click{cursor:pointer}
.pm-row.click:hover{background:var(--openidea-bg-hover,#393b40)}
.pm-chev{width:12px;flex:none;color:var(--openidea-fg-faint,#888);font-size:10px;text-align:center;cursor:pointer;border:none;background:transparent;padding:0;color:var(--openidea-fg-faint,#888)}
.pm-chev:hover{color:var(--openidea-fg-strong,#fff)}
.pm-ico{width:15px;height:15px;flex:none;display:inline-flex;align-items:center;justify-content:center;color:var(--openidea-fg-muted,#bcbec4)}
.pm-ico svg{width:14px;height:14px}
.pm-ws-ico{color:var(--openidea-accent,#3574f0)}
.pm-name{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pm-row.with-path .pm-name{flex:0 1 auto}
.pm-path{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;text-align:left;color:var(--openidea-fg-faint,#7a7d81);font-size:11px}
.pm-switch{width:28px;height:16px;flex:none;border:none;border-radius:8px;padding:0;position:relative;cursor:pointer;background:var(--openidea-border-button,#4a4d52)}
.pm-switch.on{background:var(--openidea-accent,#3574f0)}
.pm-switch .knob{position:absolute;top:2px;left:2px;width:12px;height:12px;border-radius:50%;background:#fff}
.pm-switch.on .knob{left:14px}
.pm-sep{height:0;border:none;border-top:1px solid var(--openidea-border,#3c3f44);margin:10px 6px 6px}
.pm-del,.pm-edit{visibility:hidden;display:inline-flex;align-items:center;justify-content:center;width:18px;height:18px;flex:none;border:none;background:transparent;color:var(--openidea-fg-faint,#888);border-radius:var(--openidea-radius-control,6px);cursor:pointer;padding:0}
.pm-row.click:hover .pm-del,.pm-row.click:hover .pm-edit{visibility:visible}
.pm-del.always{visibility:visible}
.pm-del:hover{background:var(--openidea-bg-hover,#393b40);color:var(--openidea-danger,#e06c75)}
.pm-edit:hover{background:var(--openidea-bg-hover,#393b40);color:var(--openidea-fg-strong,#fff)}
.pm-del svg,.pm-edit svg{width:13px;height:13px}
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
var ICO_REFRESH='<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4"><path d="M13.5 8a5.5 5.5 0 1 1-1.6-3.9M13.5 2.5v3h-3"/></svg>';
var ICO_PLUS='<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"><path d="M8 3v10M3 8h10"/></svg>';
var ICO_EDIT='<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M11.2 2.8 13.2 4.8 6.2 11.8H4.2v-2z"/><path d="M9.8 4.2 11.8 6.2"/></svg>';
var PM_DATA={workspaces:[],projects:[],showPath:false};
var PM_OPEN={};               // workspace index → expanded (page-local, not persisted)
var PM_SHOW_PATH=false;       // project rows show the full path after the name
function pmSetData(d){PM_DATA=d;PM_OPEN={};PM_SHOW_PATH=!!d.showPath;pmRender();}
function pmTogglePath(){PM_SHOW_PATH=!PM_SHOW_PATH;pm("show-path",{on:PM_SHOW_PATH});pmRender();}
function pmRender(){
  var f=document.getElementById("pm-filter").value.trim().toLowerCase();
  var fOn=f.length>0;
  var html="";
  var wsHtml="",wsCount=0;
  PM_DATA.workspaces.forEach(function(ws,wi){
    var nameHit=!fOn||ws.name.toLowerCase().includes(f);
    var kids=ws.children.filter(function(k){return !fOn||nameHit||k.toLowerCase().includes(f);});
    if(fOn&&!nameHit&&kids.length===0)return;
    wsCount++;
    var open=fOn||!!PM_OPEN[wi];
    wsHtml+='<div class="pm-row pm-child click" data-act="ws-open" data-i="'+wi+'" title="打开工作区">'
      +'<button type="button" class="pm-chev" data-act="ws-toggle" data-i="'+wi+'">'+(open?"▾":"▸")+'</button>'
      +'<span class="pm-ico pm-ws-ico">'+ICO_STACK+'</span>'
      +'<span class="pm-name">'+pmEsc(ws.name)+'</span>'
      +'<button type="button" class="pm-edit" title="编辑工作区" data-act="ws-edit" data-i="'+wi+'">'+ICO_EDIT+'</button>'
      +'<button type="button" class="pm-del" title="删除工作区（删除 worktree 文件夹及创建的分支）" data-act="ws-delete" data-i="'+wi+'">'+ICO_TRASH+'</button>'
      +'</div>';
    // Children are always rendered (hidden when collapsed), so toggling only
    // flips display — no DOM rebuild, no flicker.
    wsHtml+='<div class="pm-kids" id="pm-kids-'+wi+'" style="display:'+(open?"block":"none")+'">'
      +kids.map(function(k){return '<div class="pm-row pm-child2"><span class="pm-ico">'+ICO_FOLDER+'</span><span class="pm-name">'+pmEsc(k)+'</span></div>';}).join("")
      +'</div>';
  });
  html+='<div class="pm-group">Workspaces<span class="btns"><button type="button" class="pm-tbtn" title="New Workspace" data-act="new-workspace">'+ICO_STACK+'</button></span></div>'+wsHtml;
  var projHtml="";
  var projects=PM_DATA.projects.map(function(p,i){return {p:p,i:i};}).filter(function(x){return !fOn||x.p.path.toLowerCase().includes(f);});
  projects.forEach(function(x){
    var p=x.p, pi=x.i;
    var path=p.path;
    var name=path.split("/").pop();
    projHtml+='<div class="pm-row pm-child click'+(PM_SHOW_PATH?' with-path':'')+'" data-act="open" data-i="'+pi+'" title="'+pmEsc(path)+'">'
      +'<span class="pm-ico">'+ICO_FOLDER+'</span><span class="pm-name">'+pmEsc(name)+'</span>'
      +(PM_SHOW_PATH?'<span class="pm-path">'+pmEsc(path)+'</span>':'')
      +(p.removable?'<button type="button" class="pm-del always" title="从列表移除" data-act="remove" data-i="'+pi+'">'+ICO_TRASH+'</button>':'')
      +'</div>';
  });
  html+='<div class="pm-sep"></div><div class="pm-group">Projects<span class="btns"><button type="button" class="pm-switch'+(PM_SHOW_PATH?' on':'')+'" role="switch" aria-checked="'+(PM_SHOW_PATH?'true':'false')+'" title="显示项目路径" data-act="toggle-path"><span class="knob"></span></button><button type="button" class="pm-tbtn" title="Refresh" data-act="refresh">'+ICO_REFRESH+'</button><button type="button" class="pm-tbtn" title="Add Project" data-act="add">'+ICO_PLUS+'</button></span></div>'+projHtml;
  if(fOn&&wsCount===0&&projects.length===0)html+='<div class="pm-empty">No matches.</div>';
  var list=document.getElementById("pm-list");
  list.innerHTML=html;
  list.onclick=pmClick;
}
function pmClick(ev){
  var el=ev.target&&ev.target.closest?ev.target.closest("[data-act]"):null;
  if(!el||!el.closest("#pm-list"))return;
  var act=el.getAttribute("data-act");
  var i=el.hasAttribute("data-i")?parseInt(el.getAttribute("data-i"),10):-1;
  var ws=i>=0?PM_DATA.workspaces[i]:null;
  var proj=i>=0?PM_DATA.projects[i]:null;
  if(act==="ws-toggle"){pmToggle(i);return;}
  if(act==="ws-open"&&ws){pm("ws-open",{name:ws.name});return;}
  if(act==="ws-edit"&&ws){pm("ws-edit",{name:ws.name});return;}
  if(act==="ws-delete"&&ws){pm("ws-delete",{name:ws.name});return;}
  if(act==="open"&&proj){pm("open",{path:proj.path});return;}
  if(act==="remove"&&proj){pm("remove",{path:proj.path});return;}
  if(act==="toggle-path"){pmTogglePath();return;}
  if(act==="refresh"){pm("refresh");return;}
  if(act==="add"){pm("add");return;}
  if(act==="new-workspace"){pm("new-workspace");return;}
}
function pmToggle(i){
  var kids=document.getElementById("pm-kids-"+i);
  if(!kids)return;
  var chev=kids.previousElementSibling.querySelector(".pm-chev");
  var open=PM_OPEN[i]=!PM_OPEN[i];
  kids.style.display=open?"block":"none";
  if(chev)chev.textContent=open?"▾":"▸";
}
function pmEsc(s){return String(s).replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;").replace(/"/g,"&quot;").replace(/'/g,"&#39;");}
</script>
"##
}

/// Render the projects view: a shared filter box and an empty list container.
/// The list itself is built client-side by `pmRender()` from `PM_DATA`
/// embedded in the script tag — the two group headers (Workspaces / Projects)
/// always render with their action buttons (New Workspace / Refresh / Add
/// Project) right-aligned in the header row, and expand/collapse and filter
/// typing stay in the page (no `refresh_view`, no focus loss, no flicker).
/// Structural changes (rescan, add, workspace create/delete) regenerate this
/// frame.
///
/// `workspaces` are the saved workspaces; `projects` is the full (unfiltered)
/// project list — filtering happens in the page. `removable` is the set of
/// paths that were added by hand and are not in the current scan; those rows
/// get a remove button. `show_path` is the persisted Projects-header switch:
/// when on, each project row shows its full path immediately after the name.
pub fn render_projects_html(
    workspaces: &[Workspace],
    projects: &[Project],
    removable: &std::collections::HashSet<String>,
    show_path: bool,
) -> String {
    // PM_DATA: workspace children are basenames of each entry's project path
    // (display-only); projects carry the full path (the page takes the
    // basename) and whether the row can be removed from the list.
    let ws_json: Vec<serde_json::Value> = workspaces
        .iter()
        .map(|ws| {
            let kids: Vec<String> = ws.entries.iter().map(|e| basename(&e.project_path)).collect();
            serde_json::json!({ "name": ws.name, "children": kids })
        })
        .collect();
    let proj_json: Vec<serde_json::Value> = projects
        .iter()
        .map(|p| serde_json::json!({ "path": p.path, "removable": removable.contains(&p.path) }))
        .collect();
    let data = serde_json::json!({ "workspaces": ws_json, "projects": proj_json, "showPath": show_path });

    format!(
        "{}<div class=\"pm-filter\"><svg viewBox=\"0 0 16 16\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\"><circle cx=\"7\" cy=\"7\" r=\"4.5\"/><path d=\"M10.5 10.5 14 14\"/></svg><input id=\"pm-filter\" placeholder=\"Filter workspaces & projects…\" oninput=\"pmRender()\" autocomplete=\"off\" autocorrect=\"off\" autocapitalize=\"none\" spellcheck=\"false\"/></div><div id=\"pm-list\"></div><script>pmSetData({});pmRender()</script>",
        head(),
        script_json(&data)
    )
}

/// JSON embedded in a `<script>` tag: `<`, `>` and `&` are escaped so a
/// folder name containing `</script>` or HTML entities cannot break out of
/// the script element.
fn script_json(value: &serde_json::Value) -> String {
    value
        .to_string()
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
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
        assert_eq!(Message::decode(r#"{"t":"remove","path":"/opt/x"}"#), Some(Message::Remove { path: "/opt/x".into() }));
        assert_eq!(Message::decode(r#"{"t":"new-workspace"}"#), Some(Message::NewWorkspace));
        assert_eq!(
            Message::decode(r#"{"t":"hint-continue","dontShowAgain":true}"#),
            Some(Message::AddHintContinue { dont_show_again: true })
        );
        assert_eq!(
            Message::decode(r#"{"t":"hint-continue"}"#),
            Some(Message::AddHintContinue { dont_show_again: false })
        );
        assert_eq!(
            Message::decode(r#"{"t":"hint-cancel","dontShowAgain":true}"#),
            Some(Message::AddHintCancel { dont_show_again: true })
        );
        assert_eq!(
            Message::decode(r#"{"t":"hint-cancel"}"#),
            Some(Message::AddHintCancel { dont_show_again: false })
        );
        assert_eq!(Message::decode(r#"{"t":"ws-edit","name":"ws1"}"#), Some(Message::WsEdit { name: "ws1".into() }));
        assert_eq!(Message::decode(r#"{"t":"refresh"}"#), Some(Message::Refresh));
        assert_eq!(Message::decode(r#"{"t":"show-path","on":true}"#), Some(Message::ShowPath { on: true }));
        assert_eq!(Message::decode(r#"{"t":"show-path"}"#), Some(Message::ShowPath { on: false }));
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
        assert_eq!(
            Message::decode(r#"{"t":"update","originalName":"ws","name":"ws2","open":false,"entries":[{"path":"/r/a","name":"a","worktree":true,"branch":"a-ws"}]}"#),
            Some(Message::Update {
                original_name: "ws".into(),
                name: "ws2".into(),
                open: false,
                entries: vec![CreateEntry { path: "/r/a".into(), name: "a".into(), worktree: true, branch: "a-ws".into() }],
            })
        );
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
    fn render_projects_no_top_toolbar_buttons_in_group_headers() {
        // 顶部 toolbar 已删除;三个按钮作为 JS 模板随分组标题生成;
        // 数量徽标 (.ct) 不再出现;两个分组常驻。
        let html = render_projects_html(&[], &[], &std::collections::HashSet::new(), false);
        assert!(!html.contains("pm-toolbar"), "no top toolbar");
        assert!(!html.contains("pm-spacer"), "no spacer");
        assert!(!html.contains("class=\"ct\""), "no count badges");
        // Buttons carry data-act attributes; a delegated click handler reads
        // them and dispatches messages with values from PM_DATA, never from
        // inline JavaScript in attributes.
        assert!(html.contains("data-act=\"refresh\""), "refresh action in JS");
        assert!(html.contains("data-act=\"add\""), "add action in JS");
        assert!(html.contains("data-act=\"new-workspace\""), "new-workspace action in JS");
        assert!(html.contains("data-act=\"ws-edit\""), "workspace rows post an edit message");
        assert!(!html.contains("onclick=\""), "no inline click handlers with embedded paths/names");
        assert!(html.contains("编辑工作区"), "edit button title on workspace rows");
        assert!(html.contains("pm-sep"), "divider between Workspaces and Projects");
        assert!(!html.contains("pm-badge"), "no project-count badge on workspace rows");
        assert!(!html.contains("打开 ↗"), "no open hint on workspace hover");
    }

    #[test]
    fn render_projects_groups_persist_when_empty() {
        // 即使两个列表都为空,分组标题与按钮模板也必须出现(JS 渲染)。
        let html = render_projects_html(&[], &[], &std::collections::HashSet::new(), false);
        assert!(html.contains("Workspaces"), "Workspaces header always present");
        assert!(html.contains("Projects"), "Projects header always present");
    }

    #[test]
    fn render_projects_embeds_data_and_lets_page_render() {
        // The frame is a skeleton: toolbar + filter input + empty list
        // container; the tree itself is built by pmRender() from PM_DATA.
        let ws = Workspace {
            name: "ws1".into(),
            folder: "ws1".into(),
            created_at: 0,
            entries: vec![WorkspaceEntry { project_path: "/r/a".into(), worktree_dir: None, branch: None, create_branch: false }],
        };
        let html = render_projects_html(&[ws], &[p("/r/b")], &std::collections::HashSet::new(), false);
        assert!(html.contains("id=\"pm-list\""), "empty list container");
        assert!(html.contains("pmSetData("), "data embedded for the page");
        assert!(html.contains("\"name\":\"ws1\""), "workspace name in data");
        assert!(html.contains("\"children\":[\"a\"]"), "children are entry basenames");
        assert!(html.contains("\"path\":\"/r/b\""), "project paths in data");
        assert!(html.contains("\"removable\":false"), "scanned projects are not removable");
        assert!(html.contains("oninput=\"pmRender()\""), "filter renders locally, no message");
        assert!(html.contains("pmToggle("), "expand/collapse is page-local");
        assert!(!html.contains("ws-expand"), "no expand round-trip");
        assert!(html.contains("data-act=\"remove\""), "manual rows post a remove message");
    }

    #[test]
    fn render_projects_marks_manual_paths_removable() {
        let mut removable = std::collections::HashSet::new();
        removable.insert("/opt/other".into());
        let html = render_projects_html(&[], &[p("/opt/other")], &removable, false);
        assert!(html.contains("\"path\":\"/opt/other\""), "manual path in data");
        assert!(html.contains("\"removable\":true"), "manual-only projects can be removed");
        assert!(html.contains("从列表移除"), "remove button title in the row template");
        assert!(html.contains("pm-del always"), "manual-project trash stays visible");
        assert!(html.contains(".pm-del.always{visibility:visible}"), "always-visible trash style");
    }

    #[test]
    fn filter_input_disables_autocapitalize_and_spellcheck() {
        let html = render_projects_html(&[], &[], &std::collections::HashSet::new(), false);
        assert!(html.contains("autocapitalize=\"none\""), "filter does not auto-capitalize");
        assert!(html.contains("autocorrect=\"off\""), "filter does not autocorrect");
        assert!(html.contains("spellcheck=\"false\""), "filter does not spellcheck");
        assert!(html.contains("autocomplete=\"off\""), "filter does not autocomplete");
    }

    #[test]
    fn projects_header_has_path_switch_and_embeds_show_path() {
        let html = render_projects_html(&[], &[p("/r/b")], &std::collections::HashSet::new(), true);
        assert!(html.contains("pm-switch"), "Projects header has a path switch");
        assert!(html.contains("pmTogglePath("), "switch toggles path display in the page");
        assert!(html.contains("\"showPath\":true"), "persisted show-path flag is embedded");
        assert!(html.contains("pm-path"), "row template can render the path after the name");
        assert!(html.contains(".pm-row.with-path .pm-name{flex:0 1 auto}"), "name does not stretch when path is shown");
        assert!(html.contains("text-align:left"), "path is left-aligned after the name");
        assert!(html.contains("show-path"), "toggle persists via a plugin message");
    }

    #[test]
    fn add_project_hint_page_defaults_unchecked() {
        let html = include_str!("../web/add_project_hint.html");
        assert!(html.contains("将项目放到 <code>~/code_project</code> 下可以自动扫描列出"));
        assert!(html.contains("后续不再提示"));
        assert!(
            html.contains(r#"<input type="checkbox" id="dontShowAgain">"#),
            "checkbox has no checked attribute by default"
        );
        assert!(html.contains("hint-continue"), "confirm posts the hint-continue message");
        assert!(html.contains("hint-cancel"), "cancel posts the hint-cancel message");
    }

    #[test]
    fn edit_workspace_page_locks_existing_branches_and_defaults_new_rows() {
        let html = include_str!("../web/create_workspace.html");
        assert!(html.contains("存量项目分支名不可修改"), "locked branch tooltip");
        assert!(html.contains("const locked = !!r.locked;"), "rows know whether they are locked");
        assert!(html.contains("input.disabled = off;"), "open rows disable the branch input");
        assert!(html.contains("input.readOnly = true;"), "existing branches stay visible but read-only");
        assert!(html.contains("input.setAttribute('aria-readonly', 'true')"), "aria-readonly marks locked branches");
        assert!(html.contains("input.value = r.branch;"), "locked rows still render their saved branch name");
        assert!(html.contains("if (rows[i].locked) return;"), "locked rows ignore edits");
        assert!(html.contains("mode.disabled = locked;"), "locked rows cannot toggle worktree mode");
        assert!(html.contains("已填写新分支名，不可切换模式"), "locked mode button tooltip");
        assert!(html.contains("EDIT_ORIGINAL ? DEFAULT_BRANCH : ''"), "new rows take the previous branch");
        assert!(
            html.contains("DEFAULT_BRANCH = typeof m.edit.defaultBranch === 'string'"),
            "edit init reads the previous new branch name"
        );
        assert!(html.contains("r.worktree && !r.locked"), "batch apply skips locked rows");
        assert!(html.contains("batch.readOnly = true;"), "batch branch input is read-only in edit mode");
        assert!(html.contains("document.getElementById('batchApplyBtn').disabled = true;"), "batch apply is disabled in edit mode");
        assert!(!html.contains("onclick=\"pick("), "project paths are not interpolated into inline handlers");
        assert!(html.contains("addEventListener('click', () => pick(p.path))"), "project rows bind click listeners");
        assert!(html.contains("row.addEventListener('click', () => pick(p.path))"), "workspace rows bind click listeners");
        assert!(html.contains("textContent = p.name"), "project names are rendered as text");
    }

    #[test]
    fn projects_page_data_escapes_script_breaking_names() {
        // A folder name containing `</script>` must stay inside the JSON
        // string in the page script.
        let p = Project {
            path: "/r/</script><script>alert(1)</script>".into(),
            name: "x".into(),
        };
        let html = render_projects_html(&[], &[p], &std::collections::HashSet::new(), false);
        assert!(html.contains("\\u003c/script\\u003e"), "angle brackets are escaped in embedded JSON");
        assert!(!html.contains("</script><script>alert(1)"), "no script tag breakout");
    }
}
