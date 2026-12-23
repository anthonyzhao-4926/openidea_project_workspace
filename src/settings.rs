use openidea_plugin::host;

/// The configured scan roots, trimmed, tilde-expanded, without empty entries,
/// deduplicated.
///
/// Reads the `projectsRoots` array setting. Malformed JSON or a non-array
/// value yields an empty list. A leading `~/` (or an exact `~`) is expanded
/// against `HOME` (or `USERPROFILE` on Windows) so that `~`-spelled roots
/// match pick-added absolute paths during the merge dedup and so `git -C`
/// receives an absolute path (git itself does not expand `~`). If neither env
/// var is readable (possible in the wasm host) the root is kept unchanged —
/// the scan will then fail with a clear permission error the UI surfaces
/// per-root; we do not error or drop the root here. Dedup happens AFTER
/// expansion, so a config listing both `~/code_project` and
/// `/Users/x/code_project` collapses to one root.
pub fn projects_roots() -> Vec<String> {
    let roots = match host::setting("projectsRoots") {
        Some(json) => serde_json::from_str::<Vec<String>>(&json).unwrap_or_default(),
        None => Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    roots
        .into_iter()
        .map(|s| expand_tilde(s.trim()))
        .filter(|s| !s.is_empty())
        .filter(|s| seen.insert(s.clone()))
        .collect()
}

/// Expand a leading `~/` (or exact `~`) to the user's home directory.
///
/// Returns the string unchanged when there is no tilde to expand, or when the
/// home directory cannot be resolved from the environment.
fn expand_tilde(s: &str) -> String {
    if s == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return format!("{home}/{rest}");
        }
    }
    s.to_string()
}

/// The user's home directory from `HOME`, falling back to `USERPROFILE` for
/// Windows. `None` if neither env var is readable.
fn home_dir() -> Option<String> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn empty_when_unset() {
        let _m = MockHost::install();
        assert!(projects_roots().is_empty());
    }

    #[test]
    fn reads_array_setting() {
        let mock = MockHost::install();
        mock.set_setting("projectsRoots", r#"["/a", "/b"]"#);
        assert_eq!(projects_roots(), vec!["/a".to_string(), "/b".to_string()]);
    }

    #[test]
    fn trims_and_dedups_and_drops_empty() {
        let mock = MockHost::install();
        mock.set_setting("projectsRoots", r#"[" /a ", "", "/a", "  "] "#);
        assert_eq!(projects_roots(), vec!["/a".to_string()]);
    }

    #[test]
    fn malformed_array_yields_empty() {
        let mock = MockHost::install();
        mock.set_setting("projectsRoots", r#""just a string""#);
        assert!(projects_roots().is_empty());
    }

    #[test]
    fn expands_tilde_root() {
        // A leading ~/ is expanded against the real home (HOME, or USERPROFILE
        // on Windows). Compute the expected value the same way the impl does.
        let mock = MockHost::install();
        mock.set_setting("projectsRoots", r#"["~/code_project"]"#);
        let expected = format!(
            "{}/code_project",
            std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap()
        );
        assert_eq!(projects_roots(), vec![expected]);
    }

    #[test]
    fn dedups_after_expansion() {
        // A tilde-spelled root and its expanded absolute form collapse to one
        // entry once expansion runs before dedup.
        let mock = MockHost::install();
        let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap();
        // serde_json handles home paths with characters needing escaping
        // (e.g. backslashes in a Windows USERPROFILE).
        let raw = serde_json::json!([
            "~/code_project",
            format!("{}/code_project", home)
        ])
        .to_string();
        mock.set_setting("projectsRoots", &raw);
        let roots = projects_roots();
        assert_eq!(roots.len(), 1, "tilde and absolute form dedup to one root: {:?}", roots);
        assert_eq!(roots[0], format!("{}/code_project", home));
    }
}
