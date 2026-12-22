use openidea_plugin::host;

/// The configured scan roots, deduplicated and without empty entries.
///
/// Reads the `projectsRoots` array setting; falls back to the legacy
/// single-string `projectsRoot` when the array is unset or empty, so a
/// configuration made before multi-root support survives the upgrade.
pub fn projects_roots() -> Vec<String> {
    let mut roots = match host::setting("projectsRoots") {
        Some(json) => serde_json::from_str::<Vec<String>>(&json).unwrap_or_default(),
        None => Vec::new(),
    };
    if roots.is_empty() {
        if let Some(legacy) = host::setting_string("projectsRoot") {
            roots.push(legacy);
        }
    }
    let mut seen = std::collections::HashSet::new();
    roots
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .filter(|s| seen.insert(s.clone()))
        .collect()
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
    fn falls_back_to_legacy_single_root() {
        let mock = MockHost::install();
        mock.set_setting("projectsRoot", "\"/legacy\"");
        assert_eq!(projects_roots(), vec!["/legacy".to_string()]);
    }

    #[test]
    fn array_takes_precedence_over_legacy() {
        let mock = MockHost::install();
        mock.set_setting("projectsRoots", r#"["/new"]"#);
        mock.set_setting("projectsRoot", "\"/legacy\"");
        assert_eq!(projects_roots(), vec!["/new".to_string()]);
    }
}
