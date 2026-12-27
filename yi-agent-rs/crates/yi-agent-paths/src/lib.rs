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

fn is_windows_absolute_path(raw: &OsStr) -> bool {
    let s = raw.to_string_lossy();
    let bytes = s.as_bytes();
    let has_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc = s.starts_with("\\\\") || s.starts_with("//");
    has_drive || is_unc
}

pub fn os_home_from_for_platform(
    is_windows: bool,
    home: Option<&OsStr>,
    userprofile: Option<&OsStr>,
    homedrive: Option<&OsStr>,
    homepath: Option<&OsStr>,
) -> Option<PathBuf> {
    if is_windows {
        if let Some(val) = non_blank_os(home)
            && is_windows_absolute_path(val)
        {
            return Some(PathBuf::from(val));
        }
        if let Some(val) = non_blank_os(userprofile) {
            return Some(PathBuf::from(val));
        }
        if let (Some(drive), Some(path)) = (non_blank_os(homedrive), non_blank_os(homepath)) {
            let mut combined = OsString::from(drive);
            combined.push(path);
            return Some(PathBuf::from(combined));
        }
        return non_blank_os(home).map(PathBuf::from);
    }
    if let Some(val) = non_blank_os(home) {
        return Some(PathBuf::from(val));
    }
    if let Some(val) = non_blank_os(userprofile) {
        return Some(PathBuf::from(val));
    }
    if let (Some(drive), Some(path)) = (non_blank_os(homedrive), non_blank_os(homepath)) {
        let mut combined = OsString::from(drive);
        combined.push(path);
        return Some(PathBuf::from(combined));
    }
    None
}

pub fn os_home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME");
    let userprofile = std::env::var_os("USERPROFILE");
    let homedrive = std::env::var_os("HOMEDRIVE");
    let homepath = std::env::var_os("HOMEPATH");
    os_home_from_for_platform(
        cfg!(windows),
        home.as_deref(),
        userprofile.as_deref(),
        homedrive.as_deref(),
        homepath.as_deref(),
    )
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

/// Strip Windows extended-length verbatim prefixes (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share` -> `\\server\share`) while preserving device paths
/// such as `\\?\Volume{...}`.
pub fn strip_verbatim_prefix_str(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        // Compare by bytes so a non-ASCII character near the boundary cannot
        // slice across a UTF-8 char boundary and panic.
        if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"UNC\\") {
            return format!(r"\\{}", &rest[4..]);
        }
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_string();
        }
    }
    s.to_string()
}

/// Strip Windows verbatim prefix from a `Path` if present.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if !raw.starts_with(r"\\?\") {
        return path.to_path_buf();
    }
    PathBuf::from(strip_verbatim_prefix_str(&raw))
}

/// `std::fs::canonicalize` with Windows `\\?\` verbatim prefix stripped so the
/// resulting path is safe for persistence, display, and `cmd.exe`/tool `cwd`.
pub fn canonicalize_clean(path: &Path) -> std::io::Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    Ok(strip_verbatim_prefix(&canonical))
}

pub mod fs_atomic;
pub mod process_util;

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
    fn os_home_falls_back_to_userprofile_then_homedrive_homepath() {
        assert_eq!(
            os_home_from_for_platform(
                false,
                Some(OsStr::new("/home/alice")),
                Some(OsStr::new(r"C:\Users\alice")),
                None,
                None,
            ),
            Some(PathBuf::from("/home/alice"))
        );
        assert_eq!(
            os_home_from_for_platform(false, None, Some(OsStr::new(r"C:\Users\alice")), None, None),
            Some(PathBuf::from(r"C:\Users\alice"))
        );
        assert_eq!(
            os_home_from_for_platform(
                false,
                Some(OsStr::new("   ")),
                None,
                Some(OsStr::new("C:")),
                Some(OsStr::new(r"\Users\alice")),
            ),
            Some(PathBuf::from(r"C:\Users\alice"))
        );
        assert_eq!(
            os_home_from_for_platform(false, None, None, Some(OsStr::new("C:")), None),
            None
        );
    }

    #[test]
    fn os_home_on_windows_ignores_git_bash_posix_home() {
        assert_eq!(
            os_home_from_for_platform(
                true,
                Some(OsStr::new("/c/Users/alice")),
                Some(OsStr::new(r"C:\Users\alice")),
                None,
                None,
            ),
            Some(PathBuf::from(r"C:\Users\alice"))
        );
    }

    #[test]
    fn os_home_on_windows_keeps_windows_absolute_home() {
        assert_eq!(
            os_home_from_for_platform(
                true,
                Some(OsStr::new(r"D:\custom-home")),
                Some(OsStr::new(r"C:\Users\alice")),
                None,
                None,
            ),
            Some(PathBuf::from(r"D:\custom-home"))
        );
    }

    #[test]
    fn os_home_on_windows_keeps_unc_home() {
        assert_eq!(
            os_home_from_for_platform(
                true,
                Some(OsStr::new(r"\\server\share\alice")),
                Some(OsStr::new(r"C:\Users\alice")),
                None,
                None,
            ),
            Some(PathBuf::from(r"\\server\share\alice"))
        );
    }

    #[test]
    fn os_home_on_unix_keeps_posix_home() {
        assert_eq!(
            os_home_from_for_platform(
                false,
                Some(OsStr::new("/home/alice")),
                Some(OsStr::new(r"C:\Users\alice")),
                None,
                None,
            ),
            Some(PathBuf::from("/home/alice"))
        );
    }

    #[test]
    fn strip_verbatim_prefix_handles_drive_unc_and_device_paths() {
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\C:\Users\alice\repo"),
            r"C:\Users\alice\repo"
        );
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\UNC\server\share\dir"),
            r"\\server\share\dir"
        );
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\unc\server\share\dir"),
            r"\\server\share\dir"
        );
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\Volume{1234}\foo"),
            r"\\?\Volume{1234}\foo"
        );
        assert_eq!(strip_verbatim_prefix_str("/tmp/foo"), "/tmp/foo");
    }

    #[test]
    fn strip_verbatim_prefix_str_does_not_panic_on_multibyte_rest() {
        assert_eq!(strip_verbatim_prefix_str(r"\\?\abc€"), r"\\?\abc€");
        assert_eq!(strip_verbatim_prefix_str(r"\\?\aa€"), r"\\?\aa€");
    }

    #[test]
    fn canonicalize_clean_yields_absolute_clean_path() {
        let dir = std::env::temp_dir();
        let cleaned = canonicalize_clean(&dir).expect("canonicalize temp dir");
        assert!(cleaned.is_absolute());
        let raw = cleaned.to_string_lossy();
        assert!(!raw.starts_with(r"\\?\"), "verbatim prefix leaked: {raw}");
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
