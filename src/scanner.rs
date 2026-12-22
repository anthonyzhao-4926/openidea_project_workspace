use crate::model::Project;
use openidea_plugin::{Error, FileKind, host};

/// Scan one level of `root`, returning subdirectories as projects.
///
/// Non-directories, names starting with `.`, and the special `.openidea`
/// folder are skipped. Results are sorted by `name`.
pub fn scan_projects(root: &str) -> Result<Vec<Project>, Error> {
    let entries = host::fs::read_dir(root)?;
    let mut projects = Vec::new();
    for e in entries {
        if e.kind != FileKind::Directory {
            continue;
        }
        if e.name.starts_with('.') || e.name == ".openidea" {
            continue;
        }
        let path = format!("{}/{}", root.trim_end_matches('/'), e.name);
        projects.push(Project { path, name: e.name });
    }
    projects.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(projects)
}

/// Scan every configured root and merge the results.
///
/// Projects are deduplicated by absolute path (a project visible under two
/// roots appears once). A root that fails to scan (missing directory, denied
/// grant) is skipped and reported in the returned `failed` list — one bad
/// root must not hide the projects of the healthy ones. The merged list is
/// sorted by project name.
pub fn scan_all(roots: &[String]) -> (Vec<Project>, Vec<String>) {
    let mut projects: Vec<Project> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut failed = Vec::new();
    for root in roots {
        match scan_projects(root) {
            Ok(items) => {
                for p in items {
                    if seen.insert(p.path.clone()) {
                        projects.push(p);
                    }
                }
            }
            Err(e) => failed.push(format!("{root}: {e}")),
        }
    }
    projects.sort_by(|a, b| a.name.cmp(&b.name));
    (projects, failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    fn setup(root: &str, names: &[&str]) -> MockHost {
        let mock = MockHost::install().with_capabilities(&["fs.read:/proj", "storage"]);
        for n in names {
            // MockHost infers a child's kind from the registered external path:
            // only when the path has a separator beyond the first segment is
            // that segment judged a Directory. Registering a file one level
            // deeper (`{root}/{name}/.keep`) makes `{name}` a directory.
            mock.add_external_file(&format!("{}/{}/.keep", root, n), "");
        }
        mock
    }

    #[test]
    fn lists_only_directories_sorted() {
        let _m = setup("/proj", &["b", "a", "c"]);
        let got = scan_projects("/proj").unwrap();
        assert_eq!(
            got.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
        assert!(got.iter().all(|p| p.path.starts_with("/proj/")));
    }

    #[test]
    fn skips_hidden_and_openidea() {
        let _m = setup("/proj", &[".git", ".cache", ".openidea", "real"]);
        let got = scan_projects("/proj").unwrap();
        assert_eq!(
            got.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
            vec!["real"]
        );
    }

    #[test]
    fn denied_when_unauthorized() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        // No fs.read grant covering /elsewhere
        let err = scan_projects("/elsewhere").unwrap_err();
        assert!(matches!(err, Error::Denied(_)));
    }

    #[test]
    fn scan_all_merges_roots_deduped_and_sorted() {
        let mock = MockHost::install().with_capabilities(&["fs.read:/r1", "fs.read:/r2", "storage"]);
        for n in ["b", "a"] {
            mock.add_external_file(&format!("/r1/{}/.keep", n), "");
        }
        mock.add_external_file("/r2/c/.keep", "");
        let (projects, failed) = scan_all(&["/r1".into(), "/r2".into()]);
        assert_eq!(
            projects.iter().map(|p| p.path.clone()).collect::<Vec<_>>(),
            vec!["/r1/a", "/r1/b", "/r2/c"]
        );
        assert!(failed.is_empty());
    }

    #[test]
    fn scan_all_dedups_identical_project_paths() {
        // The same root listed twice yields each project path once.
        let mock = MockHost::install().with_capabilities(&["fs.read:/r1", "storage"]);
        for n in ["b", "a"] {
            mock.add_external_file(&format!("/r1/{}/.keep", n), "");
        }
        let (projects, failed) = scan_all(&["/r1".into(), "/r1".into()]);
        assert_eq!(
            projects.iter().map(|p| p.path.clone()).collect::<Vec<_>>(),
            vec!["/r1/a", "/r1/b"]
        );
        assert!(failed.is_empty());
    }

    #[test]
    fn scan_all_reports_failed_roots_but_keeps_healthy_ones() {
        let mock = MockHost::install().with_capabilities(&["fs.read:/ok", "storage"]);
        mock.add_external_file("/ok/x/.keep", "");
        let (projects, failed) = scan_all(&["/ok".into(), "/denied".into()]);
        assert_eq!(projects.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), vec!["x"]);
        assert_eq!(failed.len(), 1);
        assert!(failed[0].starts_with("/denied"));
    }

    #[test]
    fn scan_all_with_no_roots_yields_empty() {
        let _m = MockHost::install().with_capabilities(&["storage"]);
        let (projects, failed) = scan_all(&[]);
        assert!(projects.is_empty());
        assert!(failed.is_empty());
    }
}
