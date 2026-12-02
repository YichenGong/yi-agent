//! 探测远端架构。
//!
//! **一次 ssh 往返**问完：每次往返几百毫秒到几秒，串行问会让「首次连接」多等
//! 好几秒。v2 只关心架构——解压降级分支（远端有没有 tar / gzip）已删除，
//! 因为现在只支持在远端用 `tar -xzf`，而那三条发布 target 都是完整系统。
//!
//! 输出用 `YI_` 前缀标记，解析时**按标记找、不按行号**：远端 shell 的
//! motd / 升级提示会混进 stdout，按行号解析在别人机器上必定错位。

use crate::remote::arch::normalize_target;

/// 问远端 `uname -sm`。
pub fn probe_command() -> &'static str {
    "echo YI_UNAME=$(uname -sm)"
}

fn tagged<'a>(output: &'a str, tag: &str) -> Option<&'a str> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix(tag))
        .map(str::trim)
}

/// 解析探测输出，返回受支持的 target triple。
///
/// 不支持的架构在**这里**就失败：等下载 404 才报错，用户看到的是「网络失败」，
/// 而真正的原因是这台机器根本没有预编译产物。
pub fn parse_arch(output: &str) -> Result<&'static str, String> {
    let uname = tagged(output, "YI_UNAME=")
        .ok_or_else(|| format!("the remote probe printed no YI_UNAME line:\n{output}"))?;
    normalize_target(uname).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_x86_64_is_detected() {
        assert_eq!(
            parse_arch("YI_UNAME=Linux x86_64\n").unwrap(),
            "x86_64-unknown-linux-gnu"
        );
    }

    #[test]
    fn macos_arm64_is_detected() {
        assert_eq!(
            parse_arch("YI_UNAME=Darwin arm64\n").unwrap(),
            "aarch64-apple-darwin"
        );
    }

    /// 远端 motd / 警告会混进输出：解析必须按标记找。
    #[test]
    fn parsing_ignores_noise_lines() {
        assert_eq!(
            parse_arch("warning: something happened\nYI_UNAME=Linux x86_64\n").unwrap(),
            "x86_64-unknown-linux-gnu"
        );
    }

    #[test]
    fn unsupported_arch_fails_at_probe_time() {
        let err = parse_arch("YI_UNAME=Linux aarch64\n").unwrap_err();
        assert!(err.contains("aarch64"), "{err}");
    }

    #[test]
    fn a_missing_marker_is_an_error_not_a_default() {
        let err = parse_arch("Linux x86_64 without a tag\n").unwrap_err();
        assert!(err.contains("YI_UNAME"), "{err}");
    }

    #[test]
    fn the_probe_command_asks_uname_only() {
        let command = probe_command();
        assert!(command.contains("uname -sm"), "{command}");
        // 一次 ssh 往返：命令本身不能再嵌套 ssh。
        assert!(!command.contains("ssh "), "{command}");
        // 换行会让 ssh 后面的参数被远端 shell 当成多条命令，行为不可控。
        assert!(!command.contains('\n'), "{command}");
    }
}
