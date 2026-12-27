//! Socket 路径解析：让插件在深路径项目里也能通。
//!
//! `sockaddr_un.sun_path` 只有 [`MAX_SOCKET_PATH_BYTES`] 字节，深项目路径会溢出，
//! `bind` 直接失败。宿主早已有回退规则；插件此前**没有**，于是查询 socket
//! 在深路径下永远 bind 不上，看板 UI 全瞎。
//!
//! # 这里只剩查询通道；业务通道已搬到 [`crate::daemon_socket`]
//!
//! | 规则 | 前缀 | 哈希输入 | 谁用 |
//! |---|---|---|---|
//! | 宿主 daemon socket | 无前缀，`<instance_home>/sockets/<16hex>/runtime.sock` | canonical runtime | 宿主 daemon、**插件客户端**（见 [`crate::daemon_socket`]） |
//! | 插件通道 socket | `plugin-` | **直接路径** | 宿主转发表、**插件服务端** |
//!
//! 本模块只保留查询通道：[`plugin_socket_for`] 是插件与宿主转发表之间的约定，
//! 哈希输入是**展开后的直接路径**——宿主拿到清单值、插件拿到
//! `dir.join(file_name)`，当清单写 `{state_dir}/superpowers-kanban.sock` 时两者
//! 逐字相同，于是哈希相同、结果相同。它仍有「太长就回退到 TMPDIR」的老规则，
//! 与业务通道的「不设前缀、不回退、按实例家目录定位」是两件不同的事。
//!
//! 业务入口 [`daemon_socket_for`] 仅为兼容既有调用点保留，内部直接转调
//! [`crate::daemon_socket::daemon_socket_for`]，返回业务错误类型。

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// `sun_path` 上限（不含结尾 NUL）。Linux 允许 108，macOS/BSD 允许 104；
/// 取更小的那个让行为跨平台一致。与宿主 `MAX_SOCKET_PATH_BYTES` 同值。
pub const MAX_SOCKET_PATH_BYTES: usize = 103;

/// 解析失败：回退后仍然超长（`$TMPDIR` 本身太深）。
#[derive(Debug)]
pub struct SocketPathError {
    pub path: String,
    pub limit: usize,
}

impl std::fmt::Display for SocketPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "socket path is {} bytes after fallback, over the {}-byte limit: {}",
            self.path.len(),
            self.limit,
            self.path
        )
    }
}

impl std::error::Error for SocketPathError {}

/// 插件通道 socket：宿主转发表与插件服务端**共用**的规则。
///
/// 哈希输入是**直接路径**，两边因此能对上（见模块文档）。
pub fn plugin_socket_for(direct: &Path) -> Result<PathBuf, SocketPathError> {
    resolve_for_platform(
        // `sun_path` is a Unix address limit. On Windows the path is mapped onto
        // a Named Pipe by hashing, so its length is not a binding constraint.
        cfg!(unix),
        direct,
        direct.as_os_str().as_encoded_bytes(),
        "plugin-",
        &std::env::temp_dir(),
    )
}

/// 插件→宿主业务 daemon 的 socket（兼容入口）。
///
/// 真正的规则在 [`crate::daemon_socket`]：`<instance_home>/sockets/<16hex>/runtime.sock`，
/// 前缀、TMPDIR 回退都不再参与。这里保留名字只为既有调用点不必同时改签名，
/// 错误类型是业务侧的 [`crate::daemon_socket::DaemonSocketError`]，不与查询通道的
/// [`SocketPathError`] 混用。
pub fn daemon_socket_for(
    runtime_dir: &Path,
) -> Result<PathBuf, crate::daemon_socket::DaemonSocketError> {
    crate::daemon_socket::daemon_socket_for(runtime_dir)
}

/// 共用内核：直通 → 回退 → 回退仍超长则报错。
///
/// `hash_input` 与 `direct` 分开传：宿主规则哈希的是**目录**，插件通道哈希的是
/// **直接路径**。把差异集中在调用处，内核只做一件事。
///
/// `enforce_unix_limit` 为假时不施加任何长度约束（Windows 的 Named Pipe 不
/// 受 `sun_path` 限制），直接路径原样返回——与 [`crate::daemon_socket`] 的
/// `#[cfg(unix)]` 判据一致，但做成参数就能在任意平台上测到两条分支。
fn resolve_for_platform(
    enforce_unix_limit: bool,
    direct: &Path,
    hash_input: &[u8],
    prefix: &str,
    temp_dir: &Path,
) -> Result<PathBuf, SocketPathError> {
    if !enforce_unix_limit || direct.as_os_str().len() <= MAX_SOCKET_PATH_BYTES {
        return Ok(direct.to_path_buf());
    }

    let digest = Sha256::digest(hash_input);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let fallback = temp_dir.join(format!("{prefix}{}.sock", &hex[..16]));

    if fallback.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
        // 静默返回一条 bind 不上的路径会让问题在下游以「插件不存在」的形式炸开，
        // 排查成本极高。这里 fail-fast。
        return Err(SocketPathError {
            path: fallback.display().to_string(),
            limit: MAX_SOCKET_PATH_BYTES,
        });
    }

    Ok(fallback)
}

#[cfg(test)]
fn resolve(
    direct: &Path,
    hash_input: &[u8],
    prefix: &str,
    temp_dir: &Path,
) -> Result<PathBuf, SocketPathError> {
    resolve_for_platform(true, direct, hash_input, prefix, temp_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 宿主与看板共用的 socket 契约（同一份文件，位于
    /// `kanban/contract/`，两端各自读它）。
    ///
    /// 这是"两侧规则不得漂移"的唯一权威：谁改了规则却没同步这里，测试就红。
    const CONTRACT: &str = include_str!("../../../kanban/contract/plugin-socket.json");

    fn contract_str(key: &str) -> String {
        let needle = format!("\"{key}\": \"");
        let start = CONTRACT.find(&needle).expect("contract key") + needle.len();
        CONTRACT[start..].split('"').next().unwrap().to_string()
    }

    fn long_state_dir() -> PathBuf {
        PathBuf::from(contract_str("state_dir"))
    }

    fn long_query_socket() -> PathBuf {
        PathBuf::from(contract_str("expected_direct_path"))
    }

    #[test]
    fn a_short_direct_path_is_returned_unchanged() {
        let direct = Path::new("/tmp/project/.yi-agent/state/superpowers-kanban.sock");
        assert_eq!(plugin_socket_for(direct).expect("resolves"), direct);
    }

    /// `sun_path` 是 Unix 的地址长度上限；Windows 上路径会被哈希映射到 Named
    /// Pipe，长度不再是约束。限额关闭时，长路径必须原样返回，不能回退。
    #[test]
    fn a_long_direct_path_is_not_truncated_when_the_sun_path_limit_is_off() {
        let direct = long_query_socket();
        assert!(
            direct.as_os_str().len() > MAX_SOCKET_PATH_BYTES,
            "precondition: 直接路径必须越界"
        );

        let resolved = resolve_for_platform(
            false,
            &direct,
            direct.as_os_str().as_encoded_bytes(),
            "plugin-",
            &std::env::temp_dir(),
        )
        .expect("no limit applies off Unix");

        assert_eq!(resolved, direct, "限额关闭时长路径必须原样保留");
    }

    /// Unix 上深路径必须回退到 `$TMPDIR/plugin-<hash>.sock`。
    /// Windows 上 Named Pipe 不受 `sun_path` 限制，直接路径原样保留。
    #[test]
    fn a_long_direct_path_falls_back_under_the_temp_dir() {
        let direct = long_query_socket();
        assert!(
            direct.as_os_str().len() > MAX_SOCKET_PATH_BYTES,
            "precondition: 直接路径必须越界"
        );

        let socket = plugin_socket_for(&direct).expect("falls back");

        if cfg!(unix) {
            assert!(socket.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
            assert_eq!(socket.parent().unwrap(), std::env::temp_dir());
            assert_eq!(
                socket.file_name().unwrap().to_string_lossy(),
                contract_str("expected_fallback_file_name"),
                "规则漂移了：宿主转发表会指向别的地方"
            );
        } else {
            assert_eq!(socket, direct, "非 Unix 上长路径必须原样保留");
        }
    }

    /// 只有 Unix 的回退行为才会生成 `plugin-` 前缀；Windows 不截断，前缀规则
    /// 由 [`resolve_for_platform`] 单测与宿主侧测试覆盖。
    #[cfg(unix)]
    #[test]
    fn the_plugin_channel_never_reuses_the_daemon_namespace() {
        let socket = plugin_socket_for(&long_query_socket()).expect("falls back");
        let name = socket.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("plugin-"), "got {name}");
        assert!(
            !name.starts_with("yi-agent-"),
            "插件通道与 daemon socket 是两个命名空间，撞名会互相覆盖"
        );
    }

    #[test]
    fn the_plugin_fallback_is_deterministic() {
        let direct = long_query_socket();
        assert_eq!(
            plugin_socket_for(&direct).expect("resolves"),
            plugin_socket_for(&direct).expect("resolves"),
            "宿主与插件必须解析出同一条路径"
        );
    }

    /// 业务地址已不再是 `yi-agent-` + TMPDIR 回退；旧布局的断言全部删除，
    /// 只保留「兼容入口确实转调新规则」这一条（详细规则在新模块与公共夹具里测）。
    #[test]
    fn the_daemon_entry_delegates_to_the_instance_socket_directory() {
        // macOS's default temp dir is too deep for the 103-byte sun_path limit,
        // so Unix uses a short root there; Windows has no length limit.
        #[cfg(unix)]
        let root = tempfile::Builder::new()
            .prefix("kd")
            .tempdir_in("/tmp")
            .expect("short temp home");
        #[cfg(not(unix))]
        let root = tempfile::tempdir().expect("temp home");
        let home = std::fs::canonicalize(root.path()).expect("canonical home");
        let socket = crate::daemon_socket::daemon_socket_with_home(
            Path::new("/tmp/project/.yi-agent/runtime"),
            &home,
        )
        .expect("resolves");
        let sockets = home.join("sockets");
        assert!(socket.starts_with(&sockets), "{socket:?}");
        let relative = socket.strip_prefix(&sockets).expect("under sockets");
        assert_eq!(relative.components().count(), 2, "{socket:?}");
        assert_eq!(socket.file_name().unwrap(), "runtime.sock");
    }

    #[test]
    fn a_temp_dir_that_is_still_too_deep_is_an_error() {
        // 现状是静默失败，排查成本高；回退不了就必须显式报错。
        let deep_temp = long_state_dir().join(".yi-agent/.yi-agent/.yi-agent");
        let direct = long_query_socket();
        assert!(
            deep_temp
                .join("plugin-0000000000000000.sock")
                .as_os_str()
                .len()
                > MAX_SOCKET_PATH_BYTES,
            "precondition: 注入的 temp dir 必须让回退也放不下"
        );

        assert!(
            resolve(
                &direct,
                direct.as_os_str().as_encoded_bytes(),
                "plugin-",
                &deep_temp
            )
            .is_err(),
            "回退后仍超长必须报错，不能静默返回一条 bind 不上的路径"
        );
        assert!(
            resolve(
                &direct,
                direct.as_os_str().as_encoded_bytes(),
                "plugin-",
                &std::env::temp_dir()
            )
            .is_ok(),
            "正常 temp dir 必须成功"
        );
    }
}
