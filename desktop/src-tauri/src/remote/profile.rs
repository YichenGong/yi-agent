//! `ProfileKey` 与 server 字段校验、id 生成、版本对齐。
//!
//! 字符集约束来自 spec：`id` 会被用作事件名后缀与槽位名，`host` 会被拼进 ssh
//! 命令行。两者都必须是白名单校验，而不是「看起来没问题就放过去」。

use serde::{Deserialize, Serialize};
use std::fmt;

/// 本机桌面壳对齐的 yi-agent CLI 版本。
///
/// **必须与 `tauri.conf.json` 的 `version` 一致**（由下面的
/// `default_binary_version_matches_tauri_conf` 断言守住）。之所以不能只留一处：
/// 2026-12-05 真机调试时这里停在 `0.1.19`，而仓库已到 `0.1.20`；后果不是「旧一点」
/// 那么无害——`fs/listDir` 是 0.1.20 才发布的，默认版本落后会让远端目录选择器
/// 直接 `method not found`，而 UI 上只表现为「浏览目录失败」。
/// 用户没有显式填写 `binary_version` 时，远端就装这个版本。
///
/// 它是发版 bump 的**第 7 个版本投影点**（另外 6 个由 `sync-ios-version.sh` 与
/// 两份 lockfile 覆盖）。漏掉它的形态是 `just ci` 全绿、CI 的 `ci-push` 在最后
/// 一步 `desktop-rust-check` 才红——因为该测试不在 Rust workspace 里。
pub const DEFAULT_BINARY_VERSION: &str = "0.1.31";

/// 一个进程槽的键。本地是唯一的内建槽位，远端的名字来自 `remote.json` 的
/// server id。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProfileKey {
    Local,
    Remote(String),
}

impl ProfileKey {
    /// 事件名后缀与槽位名都用它。本地固定 `local`。
    pub fn as_str(&self) -> &str {
        match self {
            ProfileKey::Local => "local",
            ProfileKey::Remote(id) => id,
        }
    }
}

/// 拼 ssh 参数与校验 payload 时可能出现的输入错误。
///
/// v2 只剩三种：id、host、version 都直接进命令行或远端路径。
#[derive(Debug, PartialEq, Eq)]
pub enum ProfileError {
    Id(String),
    Host(String),
    Version(String),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProfileError::Id(v) => {
                write!(f, "server id `{v}` must match ^[a-z0-9][a-z0-9-]{{0,31}}$")
            }
            ProfileError::Host(v) => write!(
                f,
                "host `{v}` must look like `user@host` with no shell metacharacters"
            ),
            ProfileError::Version(v) => write!(
                f,
                "binary version `{v}` may only contain letters, digits and . _ - (no `..`)"
            ),
        }
    }
}

/// 一台远端服务器。`workspaces` 是用户在这台机器上添加过的远端工作区目录
/// （只在本机 `remote.json` 里记账，由 `remote_workspace_add/remove` 维护；
/// 远端 `workspaces.json` 仍归远端 app-server 管）。旧文件缺这个字段时按空列表读。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServer {
    pub id: String,
    pub label: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspaces: Vec<String>,
}

/// 未配置或空白时对齐本机版本。
pub fn resolve_binary_version(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| DEFAULT_BINARY_VERSION.to_string())
}

/// 远端二进制的通道与版本描述：严格区分 `release` 与 `dev`，防止 dev 桌面端
/// 静默回退去下载不兼容的 GitHub Release。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteChannel {
    /// 正式版（或用户在 `remote.json` 里显式覆盖的 `binary_version`）。
    Release { version: String },
    /// 开发版：锁定当前桌面端编译时的已提交 commit SHA，绝不走 GitHub Release 下载。
    Dev {
        /// 安全的目录段（不含 `+`），如 `0.1.31-dev-797f59856`。
        dir_key: String,
        /// 远端 `yi-agent --version` 必须精确匹配的字符串，如 `0.1.31-dev+797f59856`。
        expected_version: String,
        /// 编译时短 commit SHA。
        git_sha: Option<String>,
        /// 当前桌面端二进制自身是否构建自脏工作区。
        desktop_dirty: bool,
    },
}

impl RemoteChannel {
    pub fn dir_key(&self) -> &str {
        match self {
            RemoteChannel::Release { version } => version,
            RemoteChannel::Dev { dir_key, .. } => dir_key,
        }
    }

    pub fn expected_version(&self) -> &str {
        match self {
            RemoteChannel::Release { version } => version,
            RemoteChannel::Dev {
                expected_version, ..
            } => expected_version,
        }
    }

    pub fn is_dev(&self) -> bool {
        matches!(self, RemoteChannel::Dev { .. })
    }
}

pub fn resolve_remote_channel(
    configured: Option<&str>,
    build_kind: &str,
    wrapper_version: &str,
    git_sha: Option<&str>,
    desktop_dirty: bool,
) -> RemoteChannel {
    if let Some(explicit) = configured.map(str::trim).filter(|v| !v.is_empty()) {
        return RemoteChannel::Release {
            version: explicit.to_string(),
        };
    }
    if build_kind != "dev" {
        return RemoteChannel::Release {
            version: DEFAULT_BINARY_VERSION.to_string(),
        };
    }
    match git_sha.map(str::trim).filter(|v| !v.is_empty()) {
        Some(sha) => RemoteChannel::Dev {
            dir_key: format!("{wrapper_version}-dev-{sha}"),
            expected_version: format!("{wrapper_version}-dev+{sha}"),
            git_sha: Some(sha.to_string()),
            desktop_dirty,
        },
        None => RemoteChannel::Dev {
            dir_key: format!("{wrapper_version}-dev-nogit"),
            expected_version: format!("{wrapper_version}+nogit"),
            git_sha: None,
            desktop_dirty,
        },
    }
}

pub fn resolve_server_channel(configured: Option<&str>) -> RemoteChannel {
    let sha = option_env!("YI_AGENT_DEV_GIT_SHA").filter(|v| !v.is_empty());
    let dirty = option_env!("YI_AGENT_DEV_GIT_DIRTY") == Some("1");
    resolve_remote_channel(
        configured,
        env!("YI_AGENT_BUILD_KIND"),
        env!("YI_AGENT_WRAPPER_VERSION"),
        sha,
        dirty,
    )
}

/// `user@host` 或 `host`，字符集与 spec 一致。前导 `-` 会被 ssh 当成选项。
pub(crate) fn host_is_safe(raw: &str) -> bool {
    if raw.is_empty() || raw.starts_with('-') {
        return false;
    }
    raw.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
}

/// 版本号进入远端路径与下载 URL：只允许安全字符，且禁止 `..` 跳出目录。
pub(crate) fn version_is_safe(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.contains("..")
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn validate_profile_id(id: &str) -> Result<(), ProfileError> {
    if id.is_empty() || id.len() > 32 {
        return Err(ProfileError::Id(id.to_string()));
    }
    for (index, ch) in id.chars().enumerate() {
        let ok = if index == 0 {
            ch.is_ascii_lowercase() || ch.is_ascii_digit()
        } else {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'
        };
        if !ok {
            return Err(ProfileError::Id(id.to_string()));
        }
    }
    Ok(())
}

/// 由展示名/主机名生成一个合法且不冲突的 server id。
///
/// 规则：小写、非 `[a-z0-9]` 替 `-`、合并连续 `-`、去首尾 `-`、截断至 28 字符；
/// 为空或恰好是保留字 `local` 时用 `server`；若与 `existing` 冲突则追加
/// `-2`、`-3`……
pub fn generate_server_id(seed: &str, existing: &[String]) -> String {
    let mut base: String = seed
        .to_lowercase()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let mut base = base.trim_matches('-').to_string();
    if base.is_empty() || base == "local" {
        base = "server".to_string();
    }
    if base.len() > 28 {
        base.truncate(28);
        base = base.trim_matches('-').to_string();
        if base.is_empty() {
            base = "server".to_string();
        }
    }
    let taken = |candidate: &str| existing.iter().any(|id| id == candidate);
    if !taken(&base) && validate_profile_id(&base).is_ok() {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let mut candidate = format!("{base}-{suffix}");
        if candidate.len() > 32 {
            // 拼上后缀后必须仍然合法：按超出的长度从 base 末尾截掉。
            let excess = candidate.len() - 32;
            let keep = base.len().saturating_sub(excess);
            candidate = format!("{}-{suffix}", &base[..keep]);
        }
        if !taken(&candidate) && validate_profile_id(&candidate).is_ok() {
            return candidate;
        }
        suffix += 1;
        if suffix > 1_000_000 {
            // 理论上走不到；给一个必然合法的兜底而不是死循环。
            return "server-999999".to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_key_local_is_the_literal_local() {
        assert_eq!(ProfileKey::Local.as_str(), "local");
    }

    #[test]
    fn profile_key_remote_is_the_id() {
        assert_eq!(ProfileKey::Remote("prod-gpu".into()).as_str(), "prod-gpu");
    }

    #[test]
    fn profile_id_accepts_lowercase_digits_and_dash() {
        for ok in ["a", "prod-gpu", "a1-b2", "z9"] {
            assert!(validate_profile_id(ok).is_ok(), "`{ok}` should be accepted");
        }
    }

    #[test]
    fn profile_id_rejects_uppercase_and_underscore_and_empty() {
        for bad in ["", "Proj", "proj_foo", "-proj", "proj foo", "proj.foo"] {
            assert!(
                validate_profile_id(bad).is_err(),
                "`{bad}` should be rejected"
            );
        }
    }

    #[test]
    fn profile_id_rejects_more_than_32_chars() {
        let long = "a".repeat(33);
        assert!(validate_profile_id(&long).is_err());
        let exactly = "a".repeat(32);
        assert!(validate_profile_id(&exactly).is_ok());
    }

    #[test]
    fn generate_server_id_normalizes_case_and_separators() {
        assert_eq!(generate_server_id("GPU Server 1", &[]), "gpu-server-1");
        assert_eq!(generate_server_id("  --prod--gpu--  ", &[]), "prod-gpu");
    }

    #[test]
    fn generate_server_id_falls_back_to_server_for_empty_or_local() {
        assert_eq!(generate_server_id("", &[]), "server");
        assert_eq!(generate_server_id("local", &[]), "server");
        assert_eq!(generate_server_id("!!!", &[]), "server");
    }

    #[test]
    fn generate_server_id_deduplicates_against_existing() {
        let existing = vec!["prod-gpu".to_string(), "prod-gpu-2".to_string()];
        assert_eq!(generate_server_id("prod-gpu", &existing), "prod-gpu-3");
    }

    #[test]
    fn generate_server_id_truncates_to_28_chars_and_stays_valid() {
        let seed = "a".repeat(80);
        let id = generate_server_id(&seed, &[]);
        assert!(id.len() <= 28, "{id}");
        assert!(validate_profile_id(&id).is_ok(), "{id}");
    }

    #[test]
    fn resolve_binary_version_defaults_when_blank() {
        assert_eq!(
            resolve_binary_version(None),
            DEFAULT_BINARY_VERSION.to_string()
        );
        assert_eq!(
            resolve_binary_version(Some("  ")),
            DEFAULT_BINARY_VERSION.to_string()
        );
        assert_eq!(resolve_binary_version(Some("0.2.0")), "0.2.0".to_string());
    }

    #[test]
    fn resolve_remote_channel_release_uses_default_version() {
        let ch = resolve_remote_channel(None, "release", "0.1.31", Some("797f59856"), false);
        assert_eq!(
            ch,
            RemoteChannel::Release {
                version: DEFAULT_BINARY_VERSION.to_string(),
            }
        );
        assert!(!ch.is_dev());
        assert_eq!(ch.dir_key(), DEFAULT_BINARY_VERSION);
        assert_eq!(ch.expected_version(), DEFAULT_BINARY_VERSION);
        assert!(version_is_safe(ch.dir_key()));
    }

    #[test]
    fn resolve_remote_channel_dev_with_sha_builds_safe_dir_key_and_expected_version() {
        let ch = resolve_remote_channel(None, "dev", "0.1.31", Some("797f59856"), false);
        assert_eq!(
            ch,
            RemoteChannel::Dev {
                dir_key: "0.1.31-dev-797f59856".to_string(),
                expected_version: "0.1.31-dev+797f59856".to_string(),
                git_sha: Some("797f59856".to_string()),
                desktop_dirty: false,
            }
        );
        assert!(ch.is_dev());
        assert!(version_is_safe(ch.dir_key()));
        assert!(ch.dir_key().starts_with(|c: char| c.is_ascii_digit()));
    }

    #[test]
    fn resolve_remote_channel_dev_without_sha_uses_nogit() {
        let ch = resolve_remote_channel(None, "dev", "0.1.31", None, true);
        assert_eq!(
            ch,
            RemoteChannel::Dev {
                dir_key: "0.1.31-dev-nogit".to_string(),
                expected_version: "0.1.31+nogit".to_string(),
                git_sha: None,
                desktop_dirty: true,
            }
        );
        assert!(version_is_safe(ch.dir_key()));
    }

    #[test]
    fn resolve_remote_channel_explicit_override_beats_dev_mode() {
        let ch =
            resolve_remote_channel(Some(" 0.1.30 "), "dev", "0.1.31", Some("797f59856"), false);
        assert_eq!(
            ch,
            RemoteChannel::Release {
                version: "0.1.30".to_string(),
            }
        );
        assert!(!ch.is_dev());
    }

    /// 防的是默认远端版本落后于真实发布：常量必须与 `tauri.conf.json` 同源，
    /// 那是 release 脚本改版本号的地方。2026-12-05 真机调试时它停在 `0.1.19`
    /// 而仓库已到 `0.1.20`，导致远端 `fs/listDir`（0.1.20 才发布）直接
    /// `method not found`。
    #[test]
    fn default_binary_version_matches_tauri_conf() {
        let raw = include_str!("../../tauri.conf.json");
        let config: serde_json::Value = serde_json::from_str(raw).expect("valid tauri.conf.json");
        assert_eq!(
            config["version"].as_str(),
            Some(DEFAULT_BINARY_VERSION),
            "DEFAULT_BINARY_VERSION drifted from tauri.conf.json; update it together"
        );
    }

    #[test]
    fn host_is_safe_rejects_shell_metacharacters_and_leading_dash() {
        for bad in ["dev@host;id", "dev host", "-oProxyCommand=evil", ""] {
            assert!(!host_is_safe(bad), "`{bad}` must be rejected");
        }
        for ok in ["dev@10.0.0.5", "host", "user@host.local", "a_b-c"] {
            assert!(host_is_safe(ok), "`{ok}` should be accepted");
        }
    }

    #[test]
    fn version_is_safe_rejects_dotdot_and_metacharacters() {
        for bad in ["..", "1/2", "1 2", "1;2", ""] {
            assert!(!version_is_safe(bad), "`{bad}` must be rejected");
        }
        for ok in ["0.1.19", "0.2.0-rc1", "v1_2"] {
            assert!(version_is_safe(ok), "`{ok}` should be accepted");
        }
    }
}
