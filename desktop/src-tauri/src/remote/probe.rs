//! 探测远端平台、目标版本是否已安装、可用压缩/同步工具与最近旧版本。
//!
//! **一次 ssh 往返**问完：每次往返几百毫秒到几秒，串行问会让「首次连接」多等
//! 好几秒。原先分开的架构探测、版本探测、工具探测都合并进这一条命令。
//!
//! 输出用 `YI_` 前缀标记，解析时**按标记找、不按行号**：远端 shell 的
//! motd / 升级提示会混进 stdout，按行号解析在别人机器上必定错位。

use crate::remote::arch::normalize_target;
use crate::remote::argv::remote_binary_expr;
use crate::remote::install::sh_quote;
use crate::remote::profile::version_is_safe;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sha256Tool {
    Sha256Sum,
    Shasum,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteTools {
    pub zstd: bool,
    pub xz: bool,
    pub rsync: bool,
    pub sha256: Option<Sha256Tool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteProbe {
    pub target: &'static str,
    pub version_installed: bool,
    pub tools: RemoteTools,
    pub prev_version: Option<String>,
}

/// 一次 SSH 往返同时探测远端平台、目标版本是否已安装、可用压缩/同步工具与最近旧版本。
pub fn probe_command(version: &str) -> String {
    let bin = remote_binary_expr(version);
    let quoted_ver = sh_quote(version);
    format!(
        "echo YI_UNAME=$(uname -sm); \
         if [ -x \"{bin}\" ] && \"{bin}\" --version 2>/dev/null | grep -Fq {quoted_ver}; then \
           echo YI_VERSION_OK=1; \
         else \
           echo YI_VERSION_OK=0; \
         fi; \
         T=''; \
         for c in zstd xz rsync sha256sum shasum; do \
           command -v \"$c\" >/dev/null 2>&1 && T=\"${{T:+$T,}}$c\"; \
         done; \
         echo \"YI_TOOLS=$T\"; \
         PREV=''; \
         if [ -d \"$HOME/.yi-agent/bin\" ]; then \
           for d in $(ls -1t \"$HOME/.yi-agent/bin\" 2>/dev/null); do \
             if [ \"$d\" != {quoted_ver} ] && [ -x \"$HOME/.yi-agent/bin/$d/yi-agent\" ]; then \
               PREV=\"$d\"; break; \
             fi; \
           done; \
         fi; \
         echo \"YI_PREV_VER=$PREV\""
    )
}

pub fn parse_probe(output: &str) -> Result<RemoteProbe, String> {
    let target = parse_arch(output)?;
    let version_installed = tagged(output, "YI_VERSION_OK=") == Some("1");
    let tools_raw = tagged(output, "YI_TOOLS=").unwrap_or("");
    let mut tools = RemoteTools::default();
    for item in tools_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match item {
            "zstd" => tools.zstd = true,
            "xz" => tools.xz = true,
            "rsync" => tools.rsync = true,
            "sha256sum" => tools.sha256 = Some(Sha256Tool::Sha256Sum),
            "shasum" if tools.sha256.is_none() => tools.sha256 = Some(Sha256Tool::Shasum),
            _ => {}
        }
    }
    let prev_version = tagged(output, "YI_PREV_VER=")
        .filter(|v| !v.is_empty() && version_is_safe(v))
        .map(str::to_string);
    Ok(RemoteProbe {
        target,
        version_installed,
        tools,
        prev_version,
    })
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
    fn the_probe_command_is_single_line_without_nested_ssh() {
        let command = probe_command("0.1.30");
        assert!(command.contains("uname -sm"), "{command}");
        // 一次 ssh 往返：命令本身不能再嵌套 ssh。
        assert!(!command.contains("ssh "), "{command}");
        // 换行会让 ssh 后面的参数被远端 shell 当成多条命令，行为不可控。
        assert!(!command.contains('\n'), "{command}");
    }

    #[test]
    fn parse_probe_extracts_arch_version_tools_and_prev_version() {
        let out = "\
Welcome to Ubuntu 24.04 LTS
YI_UNAME=Linux x86_64
YI_VERSION_OK=0
YI_TOOLS=zstd,rsync,sha256sum
YI_PREV_VER=0.1.29
";
        let probed = parse_probe(out).unwrap();
        assert_eq!(probed.target, "x86_64-unknown-linux-gnu");
        assert!(!probed.version_installed);
        assert!(probed.tools.zstd);
        assert!(!probed.tools.xz);
        assert!(probed.tools.rsync);
        assert_eq!(probed.tools.sha256, Some(Sha256Tool::Sha256Sum));
        assert_eq!(probed.prev_version.as_deref(), Some("0.1.29"));
    }

    #[test]
    fn parse_probe_handles_installed_version_and_empty_optional_fields() {
        let out = "YI_UNAME=Darwin arm64\nYI_VERSION_OK=1\nYI_TOOLS=shasum\nYI_PREV_VER=\n";
        let probed = parse_probe(out).unwrap();
        assert_eq!(probed.target, "aarch64-apple-darwin");
        assert!(probed.version_installed);
        assert_eq!(probed.tools.sha256, Some(Sha256Tool::Shasum));
        assert_eq!(probed.prev_version, None);
    }

    #[test]
    fn probe_command_is_single_line_and_checks_version_tools_and_prev() {
        let cmd = probe_command("0.1.30");
        assert!(!cmd.contains('\n'), "{cmd}");
        assert!(cmd.contains("YI_UNAME="), "{cmd}");
        assert!(cmd.contains("YI_VERSION_OK="), "{cmd}");
        assert!(cmd.contains("YI_TOOLS="), "{cmd}");
        assert!(cmd.contains("YI_PREV_VER="), "{cmd}");
        assert!(cmd.contains("0.1.30"), "{cmd}");
    }
}
