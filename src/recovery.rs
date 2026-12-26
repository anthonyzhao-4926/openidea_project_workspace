//! Rebuild workspace records from the plugin-owned workspace folders on disk.
//!
//! Workspace records normally live in plugin `storage`, but reinstalling the
//! plugin (or updating it with a fresh data directory) can drop that store
//! while `<workspaces_root>/<folder>/.openidea/workspace.json` remains on
//! disk. Scanning those manifests lets historical workspaces reappear instead
//! of vanishing until they are recreated by hand.

use crate::model::{Workspace, WorkspaceEntry};
use crate::workspace_file;
use crate::workspace_file::BranchMetadata;
use openidea_plugin::{FileKind, host};
use std::collections::HashSet;

/// Scan the workspaces root for OpenIdea workspace folders that are not
/// already represented in `existing` and have complete
/// `.project_workspace/branch.json` metadata. Folders without that metadata
/// are skipped rather than recovered partially.
///
/// Matching is by folder identifier (case-insensitive) and display name, so
/// records that are already stored — including an intentionally deleted
/// workspace whose manifest has been removed — are never duplicated or
/// resurrected. Results are returned in folder-name order.
pub fn recover_workspaces(existing: &[Workspace]) -> Vec<Workspace> {
    let root = crate::settings::workspaces_root();
    let Ok(entries) = host::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut folders: Vec<String> = entries
        .into_iter()
        .filter(|e| e.kind == FileKind::Directory)
        .map(|e| e.name)
        .filter(|name| {
            !name.starts_with('.')
                && workspace_file::safe_segment(name, "workspace folder").is_ok()
        })
        .collect();
    folders.sort();

    let mut known_folders: HashSet<String> = existing
        .iter()
        .filter_map(|w| w.effective_folder().ok())
        .map(|folder| workspace_file::folder_key(&folder))
        .collect();
    let mut known_names: HashSet<String> = existing
        .iter()
        .map(|w| workspace_file::folder_key(w.name.trim()))
        .collect();
    let mut recovered = Vec::new();

    for folder in folders {
        let folder_id = workspace_file::folder_key(&folder);
        if known_folders.contains(&folder_id) {
            continue;
        }
        let Ok(manifest) = workspace_file::read_manifest(&folder) else {
            continue;
        };
        if manifest.version != 1 {
            continue;
        }
        let mut name = manifest.name.trim().to_string();
        if name.is_empty() {
            name = folder.clone();
        }
        let name_key = workspace_file::folder_key(&name);
        if known_names.contains(&name_key) {
            continue;
        }
        let Ok(Some(metadata)) = workspace_file::read_branch_metadata(&folder) else {
            continue;
        };
        let entries = recover_entries(&folder, &manifest.projects, &metadata);
        known_folders.insert(folder_id);
        known_names.insert(name_key);
        recovered.push(Workspace {
            name,
            folder,
            created_at: 0,
            entries,
        });
    }
    recovered
}

fn recover_entries(
    folder: &str,
    projects: &[String],
    metadata: &BranchMetadata,
) -> Vec<WorkspaceEntry> {
    let mut recorded: std::collections::HashMap<String, WorkspaceEntry> = std::collections::HashMap::new();
    for entry in &metadata.entries {
        if metadata_entry_valid(folder, entry) {
            recorded.insert(workspace_file::entry_root(entry), entry.clone());
        }
    }
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for raw in projects {
        let path = raw.trim().trim_end_matches('/');
        if path.is_empty() {
            continue;
        }
        let entry = match recorded.get(path) {
            Some(stored) => recover_recorded_entry(folder, path, stored),
            None => match owned_worktree_project(folder, path) {
                Some(project) => recover_worktree_entry(folder, &project, path),
                None => WorkspaceEntry {
                    project_path: path.to_string(),
                    worktree_dir: None,
                    branch: None,
                    create_branch: false,
                },
            },
        };
        if seen.insert(entry.project_path.clone()) {
            entries.push(entry);
        }
    }
    entries
}

/// Validate a `.project_workspace/branch.json` entry against this workspace
/// folder before trusting it during recovery. Worktree paths must name a
/// worktree directly owned by this workspace, and branch creation records
/// must be internally consistent.
fn metadata_entry_valid(folder: &str, entry: &WorkspaceEntry) -> bool {
    let project_path = entry.project_path.trim().trim_end_matches('/');
    if project_path.is_empty() {
        return false;
    }
    match entry.worktree_dir.as_deref() {
        None => entry.branch.is_none() && !entry.create_branch,
        Some(rel) => {
            let Some(project) = rel.strip_prefix(&format!("{folder}/")) else {
                return false;
            };
            if project.is_empty() || project.contains('/') || project.contains('\\') {
                return false;
            }
            if workspace_file::safe_segment(project, "project folder").ok().as_deref() != Some(project) {
                return false;
            }
            if workspace_file::project_folder(project_path).ok().as_deref() != Some(project) {
                return false;
            }
            if entry.create_branch
                && entry.branch.as_deref().map(str::trim).filter(|b| !b.is_empty()).is_none()
            {
                return false;
            }
            true
        }
    }
}

/// Restore an entry from reliable metadata. If git can verify the current
/// branch, use the live source repo/branch and allow automatic branch deletion
/// only when the stored creation record still matches both; otherwise keep
/// the branch (`create_branch: false`).
fn recover_recorded_entry(_folder: &str, path: &str, stored: &WorkspaceEntry) -> WorkspaceEntry {
    let Some(rel) = stored.worktree_dir.as_deref() else {
        return WorkspaceEntry {
            project_path: path.to_string(),
            worktree_dir: None,
            branch: None,
            create_branch: false,
        };
    };
    let stored_project = stored.project_path.trim().trim_end_matches('/').to_string();
    let mut entry = WorkspaceEntry {
        project_path: stored_project.clone(),
        worktree_dir: Some(rel.to_string()),
        branch: stored.branch.clone(),
        create_branch: stored.create_branch,
    };
    match crate::git::recover_worktree_origin(path) {
        Some((git_project, git_branch)) => {
            let same_repo = git_project.trim_end_matches('/') == stored_project;
            let same_branch = git_branch.is_some() && git_branch == stored.branch;
            entry.project_path = git_project;
            entry.branch = git_branch;
            entry.create_branch = stored.create_branch && same_repo && same_branch;
        }
        None => {
            // Current branch/repository cannot be verified: restore the
            // metadata for display, but never auto-delete the branch.
            entry.create_branch = false;
        }
    }
    entry
}

/// The project folder name when `path` is a direct worktree child of this
/// workspace's own folder (`<workspaces_root>/<folder>/<project>`).
fn owned_worktree_project(folder: &str, path: &str) -> Option<String> {
    let dir = workspace_file::workspace_dir_for_folder(folder).ok()?;
    let rest = path.strip_prefix(dir.trim_end_matches('/'))?.strip_prefix('/')?;
    if rest.is_empty() || rest.contains('/') || rest.contains('\\') {
        return None;
    }
    let project = workspace_file::safe_segment(rest, "project folder").ok()?;
    (project == rest).then_some(project)
}

/// Rebuild a worktree entry. The manifest only records the worktree folder,
/// so git supplies the source repository path and current branch. If git
/// cannot answer (worktree missing, git unavailable), keep the path openable
/// as a plain project rather than dropping the entry. Without reliable
/// metadata we cannot prove the plugin created the branch, so preserve it
/// (`create_branch: false`).
fn recover_worktree_entry(folder: &str, project: &str, worktree_abs: &str) -> WorkspaceEntry {
    let rel = format!("{folder}/{project}");
    match crate::git::recover_worktree_origin(worktree_abs) {
        Some((project_path, branch)) => WorkspaceEntry {
            project_path,
            worktree_dir: Some(rel),
            create_branch: false,
            branch,
        },
        None => WorkspaceEntry {
            project_path: worktree_abs.to_string(),
            worktree_dir: None,
            branch: None,
            create_branch: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::ProcessOutput;
    use openidea_plugin::mock::MockHost;

    fn manifest_json(name: &str, projects: &[String]) -> String {
        serde_json::json!({
            "version": 1,
            "name": name,
            "projects": projects,
        })
        .to_string()
    }

    fn install_with_manifests(manifests: &[(&str, &str, &[String])]) -> MockHost {
        let root = crate::settings::workspaces_root();
        let read_root = format!("fs.read:{root}");
        let mock = MockHost::install().with_capabilities(&[read_root.as_str(), "storage", "process:git"]);
        for (folder, name, projects) in manifests {
            let path = format!("{root}/{folder}/.openidea/workspace.json");
            mock.add_external_file(&path, &manifest_json(name, projects));
        }
        mock
    }

    fn ok_git(stdout: &str) -> ProcessOutput {
        ProcessOutput {
            status: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    #[test]
    fn recovers_open_workspace_from_disk_manifest() {
        let _m = install_with_manifests(&[(
            "ws-folder",
            "历史工作区",
            &["/r/a".to_string(), "/r/b".to_string()],
        )]);
        add_branch_metadata(
            &_m,
            "ws-folder",
            &[
                WorkspaceEntry {
                    project_path: "/r/a".into(),
                    worktree_dir: None,
                    branch: None,
                    create_branch: false,
                },
                WorkspaceEntry {
                    project_path: "/r/b".into(),
                    worktree_dir: None,
                    branch: None,
                    create_branch: false,
                },
            ],
        );
        let got = recover_workspaces(&[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "历史工作区");
        assert_eq!(got[0].folder, "ws-folder");
        assert_eq!(
            got[0].entries,
            vec![
                WorkspaceEntry {
                    project_path: "/r/a".into(),
                    worktree_dir: None,
                    branch: None,
                    create_branch: false,
                },
                WorkspaceEntry {
                    project_path: "/r/b".into(),
                    worktree_dir: None,
                    branch: None,
                    create_branch: false,
                },
            ]
        );
    }

    #[test]
    fn skips_workspace_without_branch_metadata() {
        // A workspace can only be recovered when its complete branch
        // metadata exists; a manifest alone is not enough.
        let _m = install_with_manifests(&[(
            "ws-folder",
            "历史工作区",
            &["/r/a".to_string()],
        )]);
        assert!(recover_workspaces(&[]).is_empty());
    }

    #[test]
    fn recovers_worktree_entry_with_source_repo_and_branch() {
        let root = crate::settings::workspaces_root();
        let wt = format!("{root}/ws-folder/a");
        let _m = install_with_manifests(&[("ws-folder", "ws", &[wt.clone()])]);
        add_branch_metadata(
            &_m,
            "ws-folder",
            &[WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("feat/x".into()),
                create_branch: false,
            }],
        );
        let list = format!(
            "worktree /r/a\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/main\n\n\
             worktree {wt}\nHEAD 2222222222222222222222222222222222222222\nbranch refs/heads/feat/x\n\n"
        );
        _m.on_process("git", move |args, _| {
            assert_eq!(
                args,
                &[
                    "-C".to_string(),
                    wt.clone(),
                    "worktree".to_string(),
                    "list".to_string(),
                    "--porcelain".to_string(),
                ]
            );
            Ok(ok_git(&list))
        });
        let got = recover_workspaces(&[]);
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].entries,
            vec![WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("feat/x".into()),
                create_branch: false,
            }]
        );
    }

    fn branch_metadata_json(entries: &[WorkspaceEntry]) -> String {
        serde_json::to_string(&workspace_file::BranchMetadata {
            version: 1,
            entries: entries.to_vec(),
        })
        .unwrap()
    }

    fn add_branch_metadata(mock: &MockHost, folder: &str, entries: &[WorkspaceEntry]) {
        let path = format!(
            "{}/{}/{}",
            crate::settings::workspaces_root(),
            folder,
            workspace_file::BRANCH_METADATA
        );
        mock.add_external_file(&path, &branch_metadata_json(entries));
    }

    #[test]
    fn recovers_recorded_branch_ownership_when_current_branch_matches() {
        let root = crate::settings::workspaces_root();
        let wt = format!("{root}/ws-folder/a");
        let _m = install_with_manifests(&[("ws-folder", "ws", &[wt.clone()])]);
        add_branch_metadata(
            &_m,
            "ws-folder",
            &[WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("feat/x".into()),
                create_branch: true,
            }],
        );
        let list = format!(
            "worktree /r/a\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/main\n\n\
             worktree {wt}\nHEAD 2222222222222222222222222222222222222222\nbranch refs/heads/feat/x\n\n"
        );
        _m.on_process("git", move |_, _| Ok(ok_git(&list)));
        let got = recover_workspaces(&[]);
        assert_eq!(
            got[0].entries,
            vec![WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("feat/x".into()),
                create_branch: true,
            }],
            "matching branch metadata preserves the reliable creation record"
        );
    }

    #[test]
    fn recovers_recorded_entry_without_branch_delete_when_branch_differs() {
        let root = crate::settings::workspaces_root();
        let wt = format!("{root}/ws-folder/a");
        let _m = install_with_manifests(&[("ws-folder", "ws", &[wt.clone()])]);
        add_branch_metadata(
            &_m,
            "ws-folder",
            &[WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("feat/x".into()),
                create_branch: true,
            }],
        );
        let list = format!(
            "worktree /r/a\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/main\n\n\
             worktree {wt}\nHEAD 2222222222222222222222222222222222222222\nbranch refs/heads/other\n\n"
        );
        _m.on_process("git", move |_, _| Ok(ok_git(&list)));
        let got = recover_workspaces(&[]);
        assert_eq!(
            got[0].entries,
            vec![WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("other".into()),
                create_branch: false,
            }],
            "a different current branch must never be auto-deleted"
        );
    }

    #[test]
    fn recovers_recorded_entry_with_branch_preserved_when_git_unavailable() {
        let root = crate::settings::workspaces_root();
        let wt = format!("{root}/ws-folder/a");
        let _m = install_with_manifests(&[("ws-folder", "ws", &[wt])]);
        add_branch_metadata(
            &_m,
            "ws-folder",
            &[WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("feat/x".into()),
                create_branch: true,
            }],
        );
        _m.on_process("git", |_, _| {
            Ok(ProcessOutput {
                status: Some(128),
                stdout: String::new(),
                stderr: "fatal: not a git repository".into(),
            })
        });
        let got = recover_workspaces(&[]);
        assert_eq!(
            got[0].entries,
            vec![WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: Some("ws-folder/a".into()),
                branch: Some("feat/x".into()),
                create_branch: false,
            }],
            "unverifiable git state restores metadata but preserves the branch"
        );
    }

    #[test]
    fn worktree_git_failure_falls_back_to_open_path() {
        let root = crate::settings::workspaces_root();
        let wt = format!("{root}/ws-folder/a");
        let _m = install_with_manifests(&[("ws-folder", "ws", &[wt.clone()])]);
        // Metadata exists but does not list this worktree entry, so the
        // git-based fallback runs and degrades to a plain project when git
        // cannot read the worktree.
        add_branch_metadata(&_m, "ws-folder", &[]);
        _m.on_process("git", |_, _| {
            Ok(ProcessOutput {
                status: Some(128),
                stdout: String::new(),
                stderr: "fatal: not a git repository".into(),
            })
        });
        let got = recover_workspaces(&[]);
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].entries,
            vec![WorkspaceEntry {
                project_path: wt,
                worktree_dir: None,
                branch: None,
                create_branch: false,
            }]
        );
    }

    #[test]
    fn skips_folders_already_represented_and_name_collisions() {
        let root = crate::settings::workspaces_root();
        let existing = vec![
            Workspace {
                name: "existing".into(),
                folder: "ws-existing".into(),
                created_at: 0,
                entries: vec![],
            },
            Workspace {
                name: "taken".into(),
                folder: "ws-taken-folder".into(),
                created_at: 0,
                entries: vec![],
            },
        ];
        let _m = install_with_manifests(&[
            ("ws-existing", "renamed-on-disk", &["/r/a".to_string()]),
            ("ws-other", "taken", &["/r/b".to_string()]),
            ("ws-new", "fresh", &[format!("{root}/ws-new/a")]),
        ]);
        add_branch_metadata(
            &_m,
            "ws-new",
            &[WorkspaceEntry {
                project_path: format!("{root}/ws-new/a"),
                worktree_dir: None,
                branch: None,
                create_branch: false,
            }],
        );
        let list = format!(
            "worktree /r/a\nHEAD 1\nbranch refs/heads/main\n\n\
             worktree {root}/ws-new/a\nHEAD 2\nbranch refs/heads/fresh\n\n"
        );
        _m.on_process("git", move |_, _| {
            Ok(ok_git(&list))
        });
        let got = recover_workspaces(&existing);
        assert_eq!(got.len(), 1, "only the unrepresented, non-colliding folder is recovered");
        assert_eq!(got[0].folder, "ws-new");
        assert_eq!(got[0].name, "fresh");
    }

    #[test]
    fn ignores_hidden_folders_and_invalid_manifests() {
        let root = crate::settings::workspaces_root();
        let read_root = format!("fs.read:{root}");
        let _m = MockHost::install().with_capabilities(&[read_root.as_str(), "storage", "process:git"]);
        _m.add_external_file(&format!("{root}/.openidea-owner-probe-x/.openidea/workspace.json"), "{}");
        _m.add_external_file(
            &format!("{root}/broken/.openidea/workspace.json"),
            "not json",
        );
        _m.add_external_file(
            &format!("{root}/future/.openidea/workspace.json"),
            &serde_json::json!({"version": 2, "name": "future", "projects": []}).to_string(),
        );
        _m.add_external_file(
            &format!("{root}/valid/.openidea/workspace.json"),
            &manifest_json("valid", &["/r/a".to_string()]),
        );
        add_branch_metadata(
            &_m,
            "valid",
            &[WorkspaceEntry {
                project_path: "/r/a".into(),
                worktree_dir: None,
                branch: None,
                create_branch: false,
            }],
        );
        let got = recover_workspaces(&[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].folder, "valid");
    }

    #[test]
    fn store_load_merges_disk_workspaces_even_with_existing_storage() {
        let root = crate::settings::workspaces_root();
        let read_root = format!("fs.read:{root}");
        let random = "ws-random123";
        let _m = MockHost::install().with_capabilities(&[
            read_root.as_str(),
            "storage",
            "process:git",
        ]);
        // Storage has one current workspace (as after an overwrite install)
        // and one empty/older state; the disk has another historical folder.
        crate::store::save_workspaces(&[Workspace {
            name: "current".into(),
            folder: "ws-current".into(),
            created_at: 0,
            entries: vec![],
        }])
        .unwrap();
        _m.add_external_file(
            &format!("{root}/ws-current/.openidea/workspace.json"),
            &manifest_json("current", &["/r/a".to_string()]),
        );
        _m.add_external_file(
            &format!("{root}/{random}/.openidea/workspace.json"),
            &manifest_json("历史", &["/r/b".to_string()]),
        );
        add_branch_metadata(
            &_m,
            random,
            &[WorkspaceEntry {
                project_path: "/r/b".into(),
                worktree_dir: None,
                branch: None,
                create_branch: false,
            }],
        );
        let got = crate::store::load_workspaces();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "current", "existing stored record is kept");
        assert_eq!(got[1].name, "历史", "historical workspace is recovered and listed");
        assert_eq!(got[1].folder, random);
        let stored = crate::store::load_workspaces();
        assert_eq!(stored.len(), 2, "recovered workspace is persisted");
    }
}
