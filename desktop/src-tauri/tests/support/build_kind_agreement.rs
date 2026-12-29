// Shell/sidecar build-kind agreement.
//
// **目前没有生产调用方。** 托管运行时控制面移除（phase 2）删掉了打包期的
// `warn_on_build_kind_mismatch` 探针——它依赖壳自己读 sidecar 的
// `--version`，而那套身份探测随控制面一起删除。这张表仍然成立：release 壳
// 配 dev sidecar 会让前端以为开关已开、壳却没有窗口可落。所以判据保留在这里，
// 由 `tests/build_kind_agreement.rs` 通过 `#[path = "support/build_kind_agreement.rs"]` 包含同一份代码来钉住；
// 等发布链重建构建类型门禁时再接回生产路径，不要另抄一份。
//
// Why this matters enough to have its own module: the two binaries are built
// independently, and **each process evaluates feature flags on its own**. The
// desktop shell's `yi_agent_flags::is_enabled` hard-gates every flag to `false`
// unless the shell itself is a `dev` build, while the frontend's flag value
// comes from the sidecar's `flags/list`. If a `release` shell ships with a
// `dev` sidecar, the frontend sees `dynamic_island: true` and reports models
// that the shell then has nowhere to show — "the island sometimes appears,
// sometimes not".

/// Where a build identifier stands relative to the flags hard gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildKind {
    /// A bare version number (`0.1.15`): the flags gate keeps everything off.
    Release,
    /// `-dev+<sha>`: the gate is open, flags follow `flags.json`.
    Dev,
    /// `+nogit`: built without git metadata. Treated like release by the gate.
    NoGit,
}

impl BuildKind {
    /// Whether this build kind can have a flag switched on at all.
    pub fn flags_can_be_enabled(self) -> bool {
        matches!(self, BuildKind::Dev)
    }

    /// Classify a `--version` string as printed by the sidecar.
    ///
    /// Matches `yi-agent/build.rs`'s three states: `release` is a bare version,
    /// `dev` carries `-dev`, and a checkout without git carries `+nogit`.
    pub fn from_display_version(version: &str) -> Self {
        if version.contains("+nogit") {
            BuildKind::NoGit
        } else if version.contains("-dev") {
            BuildKind::Dev
        } else {
            BuildKind::Release
        }
    }

    /// Classify the value `build.rs` itself computed for the shell.
    pub fn from_shell_kind(kind: &str) -> Self {
        match kind {
            "dev" => BuildKind::Dev,
            "nogit" => BuildKind::NoGit,
            _ => BuildKind::Release,
        }
    }
}

/// `true` when the shell and its bundled sidecar disagree about whether
/// experimental flags can be on.
///
/// Only the **gate** matters, not the label: `release` + `nogit` are both
/// fail-closed, so a shell that can't open the gate paired with a sidecar that
/// also can't is a consistent bundle even though the strings differ.
pub fn mismatched_gates(shell: BuildKind, sidecar: BuildKind) -> bool {
    shell.flags_can_be_enabled() != sidecar.flags_can_be_enabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_version_is_a_release_build() {
        assert_eq!(
            BuildKind::from_display_version("0.1.15"),
            BuildKind::Release
        );
        assert!(!BuildKind::from_display_version("0.1.15").flags_can_be_enabled());
    }

    #[test]
    fn a_dev_version_can_have_flags_enabled() {
        let kind = BuildKind::from_display_version("0.1.15-dev+2e184631");
        assert_eq!(kind, BuildKind::Dev);
        assert!(kind.flags_can_be_enabled());
    }

    #[test]
    fn a_nogit_version_is_fail_closed_like_release() {
        let kind = BuildKind::from_display_version("0.1.15+nogit");
        assert_eq!(kind, BuildKind::NoGit);
        assert!(!kind.flags_can_be_enabled());
    }

    #[test]
    fn the_shell_kind_string_maps_like_the_flags_crate() {
        assert_eq!(BuildKind::from_shell_kind("dev"), BuildKind::Dev);
        assert_eq!(BuildKind::from_shell_kind("nogit"), BuildKind::NoGit);
        assert_eq!(BuildKind::from_shell_kind("release"), BuildKind::Release);
        // 未知值按 release：与 `yi-agent-flags` 的 fail-closed 兜底一致。
        assert_eq!(BuildKind::from_shell_kind(""), BuildKind::Release);
    }

    /// 实测撞上的那种组合：release 壳 + dev sidecar。
    #[test]
    fn a_release_shell_with_a_dev_sidecar_is_a_mismatch() {
        assert!(mismatched_gates(
            BuildKind::Release,
            BuildKind::from_display_version("0.1.15-dev+2e184631"),
        ));
    }

    /// 反向同样要报：dev 壳配 release sidecar 时，前端会把「关」当权威值。
    #[test]
    fn a_dev_shell_with_a_release_sidecar_is_a_mismatch() {
        assert!(mismatched_gates(
            BuildKind::Dev,
            BuildKind::from_display_version("0.1.15"),
        ));
    }

    #[test]
    fn matching_gates_are_not_a_mismatch() {
        assert!(!mismatched_gates(
            BuildKind::Release,
            BuildKind::from_display_version("0.1.15")
        ));
        assert!(!mismatched_gates(
            BuildKind::Dev,
            BuildKind::from_display_version("0.1.15-dev+abc1234")
        ));
    }

    /// release 与 nogit 字符串不同、闸门一致，不该报（否则每次无 git 打包都刷警告）。
    #[test]
    fn release_and_nogit_both_fail_closed_so_they_agree() {
        assert!(!mismatched_gates(BuildKind::Release, BuildKind::NoGit));
    }
}
