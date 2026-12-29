//! 壳与 sidecar 的构建类型必须一致——这张判据表目前只由本测试消费。
//!
//! 复用 `tests/support/build_kind_agreement.rs` 的**同一份**代码（`#[path]` 包含，不复制），
//! 否则判据一改两边就会漂移。该模块目前没有生产调用方（打包期探针随托管
//! 运行时控制面移除而删除），这里就是它唯一的消费者，见模块头注释。
//!
//! 背景：这两个二进制是独立构建的，而**功能开关由各自进程独立判定**。桌面壳
//! 是 release 时 `yi_agent_flags` 把所有开关钉成关（`setup` 因此不建灵动岛
//! 窗口），随包的 sidecar 若是 dev，它在 `flags/list` 里报到的是「已开启」。
//! 前端据此上报模型，落进「没有窗口」那一支被丢弃——用户看到「开关开着、任务
//! 在跑、岛有时候出现有时候不出现」。实测安装包就是这个组合。

#[path = "support/build_kind_agreement.rs"]
mod build_kind_agreement;

use build_kind_agreement::{mismatched_gates, BuildKind};

#[test]
fn a_release_shell_shipping_a_dev_sidecar_is_flagged() {
    let shell = BuildKind::from_shell_kind("release");
    let sidecar = BuildKind::from_display_version("0.1.15-dev+2e184631");
    assert!(
        mismatched_gates(shell, sidecar),
        "the exact shipping combination must be caught: a release shell with a dev sidecar \
         silently reports island flags as enabled while the shell keeps them off"
    );
}

#[test]
fn a_dev_shell_shipping_a_release_sidecar_is_flagged() {
    assert!(mismatched_gates(
        BuildKind::from_shell_kind("dev"),
        BuildKind::from_display_version("0.1.15"),
    ));
}

#[test]
fn a_consistent_dev_bundle_is_not_flagged() {
    assert!(!mismatched_gates(
        BuildKind::from_shell_kind("dev"),
        BuildKind::from_display_version("0.1.15-dev+abc1234"),
    ));
}

#[test]
fn a_consistent_release_bundle_is_not_flagged() {
    assert!(!mismatched_gates(
        BuildKind::from_shell_kind("release"),
        BuildKind::from_display_version("0.1.15"),
    ));
}

/// 无 git 的打包（`+nogit`）与 release 一样过不了 dev 硬闸，两者配在一起不该报警。
#[test]
fn nogit_and_release_agree_because_both_fail_closed() {
    assert!(!mismatched_gates(
        BuildKind::from_shell_kind("release"),
        BuildKind::from_display_version("0.1.15+nogit"),
    ));
    assert!(!mismatched_gates(
        BuildKind::from_shell_kind("nogit"),
        BuildKind::from_display_version("0.1.15"),
    ));
}
