use openidea_plugin::host;

/// The configured scan roots, trimmed, without empty entries, deduplicated.
///
/// Reads the `projectsRoots` array setting. Malformed JSON or a non-array
/// value yields an empty list.
pub fn projects_roots() -> Vec<String> {
    let roots = match host::setting("projectsRoots") {
        Some(json) => serde_json::from_str::<Vec<String>>(&json).unwrap_or_default(),
        None => Vec::new(),
    };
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
}
