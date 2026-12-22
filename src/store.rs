use crate::model::Workspace;
use openidea_plugin::{Error, host};

const KEY: &str = "workspaces";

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
}
