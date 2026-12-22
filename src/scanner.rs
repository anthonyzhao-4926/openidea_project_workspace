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
}
