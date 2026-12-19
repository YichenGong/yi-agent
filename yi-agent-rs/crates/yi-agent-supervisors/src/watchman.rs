//! 历史遗留 macOS LaunchAgent 的清理。
//!
//! 「后台值守（开机自启）」功能已整体移除，本模块只负责一件事：把老机器上曾经
//! 装过的两个 LaunchAgent（`ai.yi-agent.resident-daemon-watchman` 与更早的
//! `ai.yi-agent.board-watchman`）静默清掉。
//!
//! 老 plist 的 `ProgramArguments` 指向已删除的子命令 `yi-agent resident watch`，
//! 故它每次登录都会拉起一个**立刻失败的**进程——用户看不见、也修不好。bootout
//! 并删掉 plist 是唯一能让老机器收敛的地方。
//!
//! 常态是幂等的：两个 plist 都不存在时只做两次 `stat` 就返回，绝不调用 `launchctl`。
//! launchctl 调用经 `_with` 变体注入，测试不需要真的动 launchd。

use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(target_os = "macos")]
use yi_agent_store::deadline::Deadline;

/// 通用化之后的 LaunchAgent 标签（现已不再安装，仅用于清理）。
pub const LABEL: &str = "ai.yi-agent.resident-daemon-watchman";

/// 通用化之前的标签（看板时代的名字），同样只用于清理。
///
/// 值本身是**磁盘/系统上的既成事实**：改一个字面量就等于改掉要清理的对象。
pub const LEGACY_LABEL: &str = "ai.yi-agent.board-watchman";

/// 本次清理调用的总预算。一次卡死的 `launchctl` 不能拖住启动路径。
#[cfg(target_os = "macos")]
const CLEANUP_BUDGET: Duration = Duration::from_secs(5);

pub fn plist_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

/// 通用化之前的 plist 路径。只用于清理。
pub fn legacy_plist_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LEGACY_LABEL}.plist"))
}

/// 清理两个历史 LaunchAgent。
///
/// 只在 macOS 上存在 LaunchAgent；其它平台是空操作，恒返回 `Ok(false)`。
#[cfg(not(target_os = "macos"))]
pub fn cleanup_legacy_launch_agents(_home: &Path) -> Result<bool, String> {
    Ok(false)
}

/// 清理两个历史 LaunchAgent（macOS）。
///
/// 返回 `Ok(true)` 表示至少执行了一次清理（删了 plist），`Ok(false)` 表示两个
/// plist 都不存在、什么都没做。有界的 `launchctl` 调用由 [`Deadline`] 兜底；
/// 单个标签的失败不阻断另一个标签。
#[cfg(target_os = "macos")]
pub fn cleanup_legacy_launch_agents(home: &Path) -> Result<bool, String> {
    let deadline = Deadline::after(CLEANUP_BUDGET);
    let launchctl = PathBuf::from("launchctl");
    cleanup_legacy_launch_agents_with(home, &mut |args| {
        if deadline.is_expired() {
            return Err(format!(
                "launchctl {} skipped: cleanup budget expired",
                args.join(" ")
            ));
        }
        run_bounded(&launchctl, args, &deadline)
    })
}

/// 注入版清理：`launchctl` 由调用方给出，测试用闭包记录调用而不碰真实 launchd。
///
/// 幂等快速路径：两个 plist 都不存在时直接返回 `Ok(false)`，绝不调用 `launchctl`。
/// 只要任一存在就逐个处理：先 `bootout`（失败视为正常，例如本就未加载），再删
/// plist（`NotFound` 视为成功）。任一 plist 删除失败记一个错误，但不跳过另一个。
#[cfg(target_os = "macos")]
pub fn cleanup_legacy_launch_agents_with(
    home: &Path,
    launchctl: &mut dyn FnMut(&[String]) -> Result<(), String>,
) -> Result<bool, String> {
    let entries = [
        (LABEL, plist_path(home)),
        (LEGACY_LABEL, legacy_plist_path(home)),
    ];
    if entries.iter().all(|(_, path)| !path.exists()) {
        return Ok(false);
    }

    let mut cleaned = false;
    let mut first_err: Option<String> = None;

    for (label, path) in entries {
        if !path.exists() {
            continue;
        }
        cleaned = true;
        let _ = launchctl(&["bootout".into(), format!("{}/{label}", uid_domain())]);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                if first_err.is_none() {
                    first_err = Some(format!("could not remove {}: {error}", path.display()));
                }
            }
        }
    }

    match first_err {
        Some(error) => Err(error),
        None => Ok(cleaned),
    }
}

#[cfg(target_os = "macos")]
fn uid_domain() -> String {
    format!("gui/{}", unsafe { libc::getuid() })
}

/// How often an over-budget `launchctl` child is re-checked.
#[cfg(target_os = "macos")]
const LAUNCHCTL_POLL: Duration = Duration::from_millis(20);

/// Run `command args` under `deadline`, killing the child if it overruns.
///
/// `Command::status` blocks for as long as the child lives, which is the wrong
/// primitive for a startup path: one wedged `launchctl` would stall it for as long
/// as the child lives. Spawning and polling keeps the *call* bounded.
///
/// What is deliberately **not** claimed: that launchd did not act. Killing the
/// child stops us from waiting, it does not undo a `bootout` the child may already
/// have performed. So an overrun is reported as unknown rather than pretending the
/// world is clean.
#[cfg(target_os = "macos")]
fn run_bounded(command: &Path, args: &[String], deadline: &Deadline) -> Result<(), String> {
    let mut child = std::process::Command::new(command)
        .args(args)
        .spawn()
        .map_err(|error| format!("could not run {}: {error}", command.display()))?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "{} {} failed: {status}",
                        command.display(),
                        args.join(" ")
                    ))
                };
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for launchctl: {error}"));
            }
        }
        if deadline.is_expired() {
            // Only *this* child: killing anything broader would take down a real
            // launchd interaction another thread owns.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "launchctl {} did not answer within the budget; whether launchd acted is unknown",
                args.join(" ")
            ));
        }
        std::thread::sleep(deadline.clamp(LAUNCHCTL_POLL));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// 写一个占位 plist，只为让 `.exists()` 为真。
    fn write_plist(home: &Path, path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("plist for {}", home.display())).unwrap();
    }

    /// 常态路径：两个 plist 都不存在时，绝不调用 `launchctl`。
    #[test]
    fn cleanup_is_a_noop_when_no_plists_exist() {
        let dir = tempfile::tempdir().unwrap();
        let mut calls: Vec<Vec<String>> = Vec::new();

        let outcome = cleanup_legacy_launch_agents_with(dir.path(), &mut |args| {
            calls.push(args.to_vec());
            Ok(())
        })
        .unwrap();

        assert!(!outcome, "nothing existed, so nothing was cleaned");
        assert!(
            calls.is_empty(),
            "a clean machine must never invoke launchctl: {calls:?}"
        );
    }

    /// 两个 plist 都在时，两个标签都要 `bootout`，两个文件都要删。
    #[test]
    fn cleanup_removes_current_and_legacy_plists() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_plist(home, &plist_path(home));
        write_plist(home, &legacy_plist_path(home));

        let mut calls: Vec<Vec<String>> = Vec::new();
        let outcome = cleanup_legacy_launch_agents_with(home, &mut |args| {
            calls.push(args.to_vec());
            Ok(())
        })
        .unwrap();

        assert!(outcome, "both plists existed, so cleanup happened");
        assert!(!plist_path(home).exists(), "the current plist must be gone");
        assert!(
            !legacy_plist_path(home).exists(),
            "the legacy plist must be gone"
        );
        assert_eq!(calls.len(), 2, "one bootout per present plist: {calls:?}");
        assert!(
            calls
                .iter()
                .all(|args| args[0] == "bootout" && args.len() == 2),
            "every call must be a bootout with a service target: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|args| args[1].ends_with(LABEL) && !args[1].ends_with(LEGACY_LABEL)),
            "the current label must be booted out: {calls:?}"
        );
        assert!(
            calls.iter().any(|args| args[1].ends_with(LEGACY_LABEL)),
            "the legacy label must be booted out: {calls:?}"
        );
    }

    /// 只有旧 plist 存在时，只对旧标签 bootout、只删旧文件。
    #[test]
    fn cleanup_removes_only_present_plist() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_plist(home, &legacy_plist_path(home));

        let mut calls: Vec<Vec<String>> = Vec::new();
        let outcome = cleanup_legacy_launch_agents_with(home, &mut |args| {
            calls.push(args.to_vec());
            Ok(())
        })
        .unwrap();

        assert!(outcome, "the legacy plist existed, so cleanup happened");
        assert!(
            !legacy_plist_path(home).exists(),
            "the legacy plist must be gone"
        );
        assert_eq!(
            calls.len(),
            1,
            "only the legacy label is touched: {calls:?}"
        );
        assert!(
            calls[0][1].ends_with(LEGACY_LABEL),
            "the legacy label is booted out: {calls:?}"
        );
    }

    /// `bootout` 失败（例如服务本就未加载）不能让 plist 留在磁盘上。
    #[test]
    fn cleanup_still_removes_plist_when_bootout_fails() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_plist(home, &plist_path(home));

        let outcome =
            cleanup_legacy_launch_agents_with(home, &mut |_args| Err("not loaded".to_string()))
                .unwrap();

        assert!(
            outcome,
            "a present plist counts as cleaned even if bootout failed"
        );
        assert!(
            !plist_path(home).exists(),
            "the plist must be removed even when bootout fails"
        );
    }

    /// A slow `launchctl` must not hold cleanup forever: proven against a *real*
    /// child process (`sleep`) rather than a mock, because the defect being guarded
    /// against lives in the blocking wait that a fake cannot exhibit.
    #[test]
    fn cleanup_launchctl_obeys_deadline() {
        let deadline = Deadline::after(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let outcome = run_bounded(Path::new("/bin/sleep"), &["30".to_string()], &deadline);
        let elapsed = started.elapsed();

        assert!(
            outcome.is_err(),
            "an over-budget launchctl must be reported, not treated as success"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "cleanup must abandon the child instead of waiting it out: {elapsed:?}"
        );
        let error = outcome.unwrap_err();
        assert!(
            error.contains("budget") || error.contains("unknown"),
            "the error must say the budget ran out and that launchd's state is unknown: {error}"
        );
    }

    /// The positive witness: a `launchctl` that answers within budget succeeds, so
    /// the deadline is not treated as "always fail".
    #[test]
    fn cleanup_launchctl_within_deadline_succeeds() {
        let deadline = Deadline::after(Duration::from_secs(5));
        let outcome = run_bounded(Path::new("/usr/bin/true"), &[], &deadline);
        assert!(
            outcome.is_ok(),
            "a quick launchctl must succeed: {outcome:?}"
        );
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod non_macos_tests {
    use super::*;

    /// 非 macOS 没有 launchd：即使目录里存在同名 plist 也什么都不做，
    /// 更不能删掉用户文件。
    #[test]
    fn cleanup_is_a_noop_off_macos() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = plist_path(home);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "plist").unwrap();

        let outcome = cleanup_legacy_launch_agents(home).unwrap();

        assert!(!outcome, "off macOS there is no LaunchAgent to clean");
        assert!(path.exists(), "off macOS the file must be left untouched");
    }
}
