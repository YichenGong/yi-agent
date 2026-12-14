//! Instance home resolution shared by every component.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub const INSTANCE_DIR_NAME: &str = ".yi-agent";
pub const ENV_INSTANCE_HOME: &str = "YI_AGENT_INSTANCE_HOME";
pub const ENV_HOME_OVERRIDE: &str = "YI_AGENT_HOME";

fn non_blank_os(value: Option<&OsStr>) -> Option<&OsStr> {
    let val = value?;
    if val.is_empty() {
        return None;
    }
    if let Some(s) = val.to_str()
        && s.trim().is_empty()
    {
        return None;
    }
    Some(val)
}

fn non_blank_path(value: Option<&Path>) -> Option<&Path> {
    let p = value?;
    non_blank_os(Some(p.as_os_str())).map(|_| p)
}

pub fn os_home() -> Option<PathBuf> {
    let val: OsString = std::env::var_os("HOME")?;
    non_blank_os(Some(val.as_os_str())).map(PathBuf::from)
}

pub fn instance_home_from_env(
    override_value: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = non_blank_os(override_value) {
        let path = PathBuf::from(raw);
        if path.file_name() == Some(OsStr::new(INSTANCE_DIR_NAME)) {
            return Some(path);
        }
        return Some(path.join(INSTANCE_DIR_NAME));
    }
    non_blank_path(home).map(|h| h.join(INSTANCE_DIR_NAME))
}

pub fn instance_home_from_values(
    instance_home: Option<&OsStr>,
    override_value: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = non_blank_os(instance_home) {
        return Some(PathBuf::from(raw));
    }
    instance_home_from_env(override_value, home)
}

pub fn instance_home() -> Option<PathBuf> {
    let override_val = std::env::var_os(ENV_HOME_OVERRIDE);
    let home = os_home();
    instance_home_from_env(override_val.as_deref(), home.as_deref())
}

pub fn instance_home_for_sockets() -> Option<PathBuf> {
    let inst = std::env::var_os(ENV_INSTANCE_HOME);
    let override_val = std::env::var_os(ENV_HOME_OVERRIDE);
    let home = os_home();
    instance_home_from_values(inst.as_deref(), override_val.as_deref(), home.as_deref())
}

pub fn home_join(rel: impl AsRef<Path>) -> Option<PathBuf> {
    instance_home().map(|dir| dir.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_when_no_env_or_home() {
        assert_eq!(instance_home_from_env(None, None), None);
        assert_eq!(instance_home_from_values(None, None, None), None);
    }

    #[test]
    fn home_only_appends_dot_yi_agent() {
        assert_eq!(
            instance_home_from_env(None, Some(Path::new("/Users/me"))),
            Some(PathBuf::from("/Users/me/.yi-agent"))
        );
    }

    #[test]
    fn override_without_suffix_appends_dot_yi_agent() {
        assert_eq!(
            instance_home_from_env(Some(OsStr::new("/tmp/dev-a")), Some(Path::new("/Users/me"))),
            Some(PathBuf::from("/tmp/dev-a/.yi-agent"))
        );
    }

    #[test]
    fn override_with_suffix_is_kept_as_is() {
        assert_eq!(
            instance_home_from_env(Some(OsStr::new("/tmp/dev-a/.yi-agent")), None),
            Some(PathBuf::from("/tmp/dev-a/.yi-agent"))
        );
    }

    #[test]
    fn empty_or_whitespace_override_falls_back_to_home() {
        for value in ["", "   \t\n"] {
            assert_eq!(
                instance_home_from_env(Some(OsStr::new(value)), Some(Path::new("/Users/me"))),
                Some(PathBuf::from("/Users/me/.yi-agent")),
                "override {value:?} must be treated as unset"
            );
        }
    }

    #[test]
    fn three_source_instance_home_wins_verbatim_without_suffix() {
        assert_eq!(
            instance_home_from_values(
                Some(OsStr::new("/tmp/instance")),
                Some(OsStr::new("/tmp/dev-a")),
                Some(Path::new("/Users/me")),
            ),
            Some(PathBuf::from("/tmp/instance"))
        );
    }

    #[test]
    fn three_source_whitespace_instance_home_falls_back_to_override() {
        assert_eq!(
            instance_home_from_values(
                Some(OsStr::new("  \t")),
                Some(OsStr::new("/tmp/dev-a")),
                Some(Path::new("/Users/me")),
            ),
            Some(PathBuf::from("/tmp/dev-a/.yi-agent"))
        );
    }

    #[test]
    fn three_source_whitespace_all_falls_back_to_home() {
        assert_eq!(
            instance_home_from_values(
                Some(OsStr::new("   ")),
                Some(OsStr::new("\t\n")),
                Some(Path::new("/Users/me")),
            ),
            Some(PathBuf::from("/Users/me/.yi-agent"))
        );
    }
}
