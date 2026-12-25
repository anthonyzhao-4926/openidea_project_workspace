use crate::model::Workspace;
use openidea_plugin::{Error, host};

const KEY: &str = "workspaces";
const SHOW_PATH_KEY: &str = "show-project-path";

pub fn load_workspaces() -> Vec<Workspace> {
    match host::storage::get(KEY) {
        Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub fn save_workspaces(workspaces: &[Workspace]) -> Result<(), Error> {
    let json = serde_json::to_string(workspaces).map_err(|e| Error::Failed(e.to_string()))?;
    host::storage::set(KEY, &json)
}

/// Whether project rows show the full path after the name. Defaults to off.
pub fn show_project_path() -> bool {
    matches!(host::storage::get(SHOW_PATH_KEY), Ok(Some(v)) if v == "1" || v == "true")
}

pub fn set_show_project_path(on: bool) -> Result<(), Error> {
    host::storage::set(SHOW_PATH_KEY, if on { "1" } else { "0" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WorkspaceEntry;
    use openidea_plugin::mock::MockHost;

    fn sample() -> Workspace {
        Workspace {
            name: "ws1".into(),
            created_at: 1700000000,
            entries: vec![WorkspaceEntry {
                project_path: "/p/a".into(),
                worktree_dir: Some("a-ws1".into()),
                branch: Some("feat/x".into()),
                create_branch: true,
            }],
        }
    }

    #[test]
    fn save_then_load_round_trips() {
        let _m = MockHost::install();
        let ws = vec![sample()];
        save_workspaces(&ws).unwrap();
        assert_eq!(load_workspaces(), ws);
    }

    #[test]
    fn corrupt_json_yields_empty() {
        let _m = MockHost::install();
        host::storage::set(KEY, "not json").unwrap();
        assert!(load_workspaces().is_empty());
    }

    #[test]
    fn missing_key_yields_empty() {
        let _m = MockHost::install();
        let _ = host::storage::delete(KEY);
        assert!(load_workspaces().is_empty());
    }

    #[test]
    fn show_project_path_defaults_off_and_round_trips() {
        let _m = MockHost::install();
        let _ = host::storage::delete(SHOW_PATH_KEY);
        assert!(!show_project_path(), "path display starts hidden");
        set_show_project_path(true).unwrap();
        assert!(show_project_path());
        set_show_project_path(false).unwrap();
        assert!(!show_project_path());
    }
}
