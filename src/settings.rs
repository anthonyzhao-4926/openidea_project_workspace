use openidea_plugin::host;

/// The configured scan root, or `None` when unset/empty.
pub fn projects_root() -> Option<String> {
    host::setting_string("projectsRoot")
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn none_when_unset() {
        let _m = MockHost::install();
        assert!(projects_root().is_none());
    }

    #[test]
    fn reads_set_value() {
        let mock = MockHost::install();
        mock.set_setting("projectsRoot", "\"/Users/me/projects\"");
        assert_eq!(projects_root().as_deref(), Some("/Users/me/projects"));
    }

    #[test]
    fn empty_string_is_none() {
        let mock = MockHost::install();
        mock.set_setting("projectsRoot", "\"   \"");
        assert!(projects_root().is_none());
    }
}
