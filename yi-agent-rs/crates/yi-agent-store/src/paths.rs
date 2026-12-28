//! 宿主路径的唯一解析点。
//!
//! 稳定版与开发版靠 `YI_AGENT_HOME` 切分实例边界；未设置时退化为
//! `$HOME/.yi-agent`，与历史布局逐字一致。
//!
//! `.yi-agent` 后缀规则本身在 [`yi_agent_paths`]，本模块只做转发与派生，
//! 不再有第二份实现可供漂移。

use std::path::{Path, PathBuf};

/// 真实宿主目录，仅供 launchd 等必须落在真实 HOME 的位置使用。
pub fn os_home() -> Option<PathBuf> {
    yi_agent_paths::os_home()
}

/// 实例状态根。`YI_AGENT_HOME` 优先，否则 `$HOME/.yi-agent`。
///
/// **归一化**：覆盖值若不以 `.yi-agent` 结尾，会自动补上。这条不变量让所有
/// 消费者都能安全地拼 `.yi-agent/...`（例如 `skill_rpc::roots`），不会出现
/// `<id>/.yi-agent/.yi-agent/skills` 这种双重嵌套。
pub fn instance_home() -> Option<PathBuf> {
    yi_agent_paths::instance_home()
}

/// `<instance_home>` 的父目录，即「像一个 HOME 的目录」。
///
/// `skill_rpc::roots` 会在传入目录后拼 `.yi-agent/skills`；传本函数的返回值即可
/// 得到与 [`skills_dir`] 一致的用户技能根。
pub fn instance_root() -> Option<PathBuf> {
    instance_home().and_then(|home| home.parent().map(Path::to_path_buf))
}

/// 用户技能根。`YI_AGENT_SKILLS_DIR` 优先，否则 `<instance_home>/skills`。
pub fn skills_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("YI_AGENT_SKILLS_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    instance_home().map(|home| home.join("skills"))
}

/// 会话日志根。始终随实例走，便于按实例排障。
pub fn trace_dir() -> Option<PathBuf> {
    instance_home().map(|home| home.join("trace"))
}

/// `<instance_home>/<relative>`。
pub fn home_join(instance_relative: &str) -> Option<PathBuf> {
    yi_agent_paths::home_join(instance_relative)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn from<S: AsRef<OsStr> + ?Sized>(
        override_value: Option<&S>,
        home: Option<&Path>,
    ) -> Option<PathBuf> {
        crate::scope::instance_home_from_env(override_value.map(AsRef::as_ref), home)
    }

    /// `paths` only forwards to `scope::instance_home_from_env`; the suffix
    /// rules themselves are covered exhaustively in `scope.rs`. One
    /// representative delegation check keeps the forwarding honest.
    #[test]
    fn delegates_instance_home_rules_to_scope() {
        let home = Some(Path::new("/Users/me"));
        let cases: [(Option<&OsStr>, Option<&Path>, Option<&Path>); 3] = [
            (
                Some(OsStr::new("/tmp/dev-a")),
                home,
                Some(Path::new("/tmp/dev-a/.yi-agent")),
            ),
            (
                Some(OsStr::new("/tmp/dev-a/.yi-agent")),
                None,
                Some(Path::new("/tmp/dev-a/.yi-agent")),
            ),
            (None, None, None),
        ];
        for (override_value, home, expected) in cases {
            let want = crate::scope::instance_home_from_env(override_value, home);
            assert_eq!(
                from(override_value, home),
                want,
                "paths::tests::from must delegate verbatim to scope for {override_value:?}/{home:?}"
            );
            assert_eq!(
                want.as_deref(),
                expected,
                "scope's rule changed for {override_value:?}/{home:?}"
            );
        }
    }
}
