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
    /// 远端 `--version` 第一行里报出的版本号；远端没有可执行文件或输出不可解析时为 `None`。
    pub reported_version: Option<String>,
    /// 远端那份二进制是否支持 `app-server attach`。
    ///
    /// `None` 表示「不知道」：远端没有可执行文件（`YI_ATTACH_OK=` 为空），或者
    /// 读到的是不含这条标记的旧探针输出（向后兼容）。只有 `Some(false)` 才是
    /// 「确定不兼容」，可以据此直接判死，不必等到拉起进程后才在退出码上发现。
    pub supports_attach: Option<bool>,
    pub tools: RemoteTools,
    pub prev_version: Option<String>,
}

/// 一次 SSH 往返同时探测远端平台、目标版本是否已安装、可用压缩/同步工具与最近旧版本。
///
/// **版本判断不再在远端 shell 里做**：原先的 `grep -Fq <version>` 会把 `0.1.3`
/// 误判成命中 `0.1.31`、把 `0.1.31-dev` 误判成命中 `0.1.31`。远端只负责吐出
/// `--version` 的第一行，精确比较交给 [`version_matches`]。
pub fn probe_command(version: &str) -> String {
    let bin = remote_binary_expr(version);
    let quoted_ver = sh_quote(version);
    // `app-server attach --help` 的退出码当成「这份二进制到底认不认 attach 子命令」
    // 的判据：同号旧包（装着 0.1.31 发布版但没有常驻 attach）版本号会命中，能力却
    // 缺一块。搭在同一趟 ssh 里问，省掉一次往返。
    format!(
        "echo YI_UNAME=$(uname -sm); \
         if [ -x \"{bin}\" ]; then \
           V=$(\"{bin}\" --version 2>/dev/null | head -n 1); \
           if \"{bin}\" app-server attach --help >/dev/null 2>&1; then A=1; else A=0; fi; \
         else \
           V=''; A=''; \
         fi; \
         echo \"YI_BIN_VERSION=$V\"; \
         echo \"YI_ATTACH_OK=$A\"; \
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

/// 从 `--version` 第一行里取出裸版本号。
///
/// `yi-agent --version` 走 clap 输出 `yi-agent <version>`（如 `yi-agent 0.1.31`
/// 或 `yi-agent 0.1.31-dev`）；也容忍裸版本（`0.1.31`）与 `v` 前缀（`v0.1.31`，
/// 仅当 `v` 后面是数字时才剥，免得把 `version` 这类词剥成 `ersion`）。
pub fn extract_reported_version(line: &str) -> Option<&str> {
    let mut parts = line.split_whitespace();
    let first = parts.next()?;
    let raw = if first == "yi-agent" {
        parts.next()?
    } else {
        first
    };
    let trimmed = raw
        .strip_prefix('v')
        .filter(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or(raw);
    (!trimmed.is_empty()).then_some(trimmed)
}

/// 精确全等比较：`0.1.3` 不匹配 `0.1.31`，`0.1.31-dev` 也不匹配 `0.1.31`。
pub fn version_matches(reported_line: &str, expected: &str) -> bool {
    extract_reported_version(reported_line) == Some(expected)
}

pub fn parse_probe(output: &str, expected_version: &str) -> Result<RemoteProbe, String> {
    let target = parse_arch(output)?;
    // 优先读新标记 `YI_BIN_VERSION=`；旧标记 `YI_VERSION_OK=` 只是过渡兼容
    // （老版本命令输出或既有单测），此时拿不到 reported_version。
    let (version_installed, reported_version) = match tagged(output, "YI_BIN_VERSION=") {
        Some(raw) => (
            version_matches(raw, expected_version),
            extract_reported_version(raw).map(str::to_string),
        ),
        None => (tagged(output, "YI_VERSION_OK=") == Some("1"), None),
    };
    let supports_attach = match tagged(output, "YI_ATTACH_OK=") {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    };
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
        reported_version,
        supports_attach,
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
        let probed = parse_probe(out, "0.1.30").unwrap();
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
        let probed = parse_probe(out, "0.1.30").unwrap();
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
        assert!(cmd.contains("YI_BIN_VERSION="), "{cmd}");
        assert!(cmd.contains("YI_TOOLS="), "{cmd}");
        assert!(cmd.contains("YI_PREV_VER="), "{cmd}");
        assert!(cmd.contains("0.1.30"), "{cmd}");
    }

    #[test]
    fn extract_reported_version_handles_clap_and_bare_formats() {
        assert_eq!(extract_reported_version("yi-agent 0.1.31"), Some("0.1.31"));
        assert_eq!(
            extract_reported_version("yi-agent 0.1.31-dev"),
            Some("0.1.31-dev")
        );
        assert_eq!(extract_reported_version("v0.1.31"), Some("0.1.31"));
        assert_eq!(extract_reported_version("0.1.31"), Some("0.1.31"));
        assert_eq!(extract_reported_version("   "), None);
    }

    #[test]
    fn version_matches_rejects_prefix_and_prerelease_skew() {
        assert!(version_matches("yi-agent 0.1.31", "0.1.31"));
        assert!(!version_matches("yi-agent 0.1.31", "0.1.3"));
        assert!(!version_matches("yi-agent 0.1.31-dev", "0.1.31"));
        assert!(!version_matches("", "0.1.31"));
    }

    #[test]
    fn parse_probe_checks_exact_reported_version() {
        let exact =
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_TOOLS=zstd\nYI_PREV_VER=\n";
        let probed = parse_probe(exact, "0.1.31").unwrap();
        assert!(probed.version_installed);
        assert_eq!(probed.reported_version.as_deref(), Some("0.1.31"));

        let dev = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31-dev\nYI_TOOLS=zstd\nYI_PREV_VER=\n";
        let probed_dev = parse_probe(dev, "0.1.31").unwrap();
        assert!(!probed_dev.version_installed);
        assert_eq!(probed_dev.reported_version.as_deref(), Some("0.1.31-dev"));

        let prefix =
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_TOOLS=\nYI_PREV_VER=\n";
        let probed_prefix = parse_probe(prefix, "0.1.3").unwrap();
        assert!(!probed_prefix.version_installed);
    }

    #[test]
    fn dev_expected_version_matches_only_exact_clean_commit() {
        let expected = "0.1.31-dev+797f59856";
        assert!(version_matches("yi-agent 0.1.31-dev+797f59856", expected));
        assert!(!version_matches("yi-agent 0.1.31", expected));
        assert!(!version_matches("yi-agent 0.1.31-dev+aaaaaaaaa", expected));
        assert!(!version_matches(
            "yi-agent 0.1.31-dev+797f59856-dirty",
            expected
        ));

        let output = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31-dev+797f59856-dirty\n";
        let probe = parse_probe(output, expected).unwrap();
        assert!(!probe.version_installed);
        assert_eq!(
            probe.reported_version.as_deref(),
            Some("0.1.31-dev+797f59856-dirty")
        );
    }

    /// 远端二进制缺失时探针输出空标记 `YI_BIN_VERSION=`，必须判成「没装」。
    /// 这条守的是缺失二进制的验收判据（spec §5），而不是提取函数的孤立行为。
    #[test]
    fn parse_probe_reports_missing_binary_as_not_installed() {
        let missing = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=\nYI_TOOLS=zstd\nYI_PREV_VER=\n";
        let probed = parse_probe(missing, "0.1.31").unwrap();
        assert!(!probed.version_installed);
        assert_eq!(probed.reported_version, None);
        assert!(probed.tools.zstd, "other probe fields still parse");
    }

    #[test]
    fn probe_command_checks_app_server_attach_support() {
        let cmd = probe_command("0.1.31");
        assert!(cmd.contains("app-server attach --help"));
        assert!(cmd.contains("YI_ATTACH_OK="));
    }

    #[test]
    fn parse_probe_reads_attach_capability_and_keeps_legacy_default() {
        let ok = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_ATTACH_OK=1\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(ok.supports_attach, Some(true));

        let unsupported = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_ATTACH_OK=0\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(unsupported.supports_attach, Some(false));

        let absent = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=\nYI_ATTACH_OK=\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(absent.supports_attach, None);

        let legacy = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(legacy.supports_attach, None);
    }
}
