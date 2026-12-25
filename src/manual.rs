use crate::model::Project;
use openidea_plugin::{Error, host};

const KEY: &str = "manual-projects";

/// Read the user's manually-added projects, deduplicated by path.
pub fn manual_projects() -> Vec<Project> {
    match host::storage::get(KEY) {
        Ok(Some(json)) => {
            let mut v: Vec<Project> = serde_json::from_str(&json).unwrap_or_default();
            let mut seen = std::collections::HashSet::new();
            v.retain(|p| seen.insert(p.path.clone()));
            v
        }
        _ => Vec::new(),
    }
}

/// Persist the full manual-projects list.
pub fn save_manual_projects(projects: &[Project]) -> Result<(), Error> {
    let json = serde_json::to_string(projects).map_err(|e| Error::Failed(e.to_string()))?;
    host::storage::set(KEY, &json)
}

/// Add one project by absolute path (name = last path segment), deduplicated
/// and idempotent: adding an existing path is a no-op success.
pub fn add_manual_project(path: &str) -> Result<(), Error> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let name = trimmed
        .trim_end_matches('/')
        .rsplit_once('/')
        .map(|(_, n)| n)
        .unwrap_or(trimmed)
        .to_string();
    let mut all = manual_projects();
    let p = Project { path: trimmed.to_string(), name };
    if !all.iter().any(|e| e.path == p.path) {
        all.push(p);
        save_manual_projects(&all)?;
    }
    Ok(())
}

/// Drop one manually-added project by path. Missing path is a no-op success.
/// Does not touch the folder on disk — only the persisted list.
pub fn remove_manual_project(path: &str) -> Result<(), Error> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut all = manual_projects();
    let before = all.len();
    all.retain(|p| p.path != trimmed);
    if all.len() != before {
        save_manual_projects(&all)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_when_unset() {
        let _m = openidea_plugin::mock::MockHost::install();
        assert!(manual_projects().is_empty());
    }

    #[test]
    fn add_then_read_round_trips() {
        let _m = openidea_plugin::mock::MockHost::install();
        add_manual_project("/Users/x/code_project/api").unwrap();
        add_manual_project("/opt/other/cli").unwrap();
        let got = manual_projects();
        assert_eq!(
            got.iter().map(|p| p.path.clone()).collect::<Vec<_>>(),
            vec!["/Users/x/code_project/api".to_string(), "/opt/other/cli".to_string()]
        );
        assert_eq!(got[0].name, "api");
        assert_eq!(got[1].name, "cli");
    }

    #[test]
    fn add_is_idempotent_for_duplicate_path() {
        let _m = openidea_plugin::mock::MockHost::install();
        add_manual_project("/x/a").unwrap();
        add_manual_project("/x/a").unwrap();
        assert_eq!(manual_projects().len(), 1);
    }

    #[test]
    fn remove_drops_matching_path_only() {
        let _m = openidea_plugin::mock::MockHost::install();
        add_manual_project("/x/a").unwrap();
        add_manual_project("/x/b").unwrap();
        remove_manual_project("/x/a").unwrap();
        let got = manual_projects();
        assert_eq!(got.iter().map(|p| p.path.clone()).collect::<Vec<_>>(), vec!["/x/b".to_string()]);
    }

    #[test]
    fn remove_missing_path_is_noop() {
        let _m = openidea_plugin::mock::MockHost::install();
        add_manual_project("/x/a").unwrap();
        remove_manual_project("/x/missing").unwrap();
        assert_eq!(manual_projects().len(), 1);
    }

    #[test]
    fn corrupt_json_yields_empty() {
        let _m = openidea_plugin::mock::MockHost::install();
        host::storage::set(KEY, "not json").unwrap();
        assert!(manual_projects().is_empty());
    }
}
