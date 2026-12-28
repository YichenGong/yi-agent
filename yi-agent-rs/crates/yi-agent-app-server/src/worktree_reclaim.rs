//! 被驱动会话的 worktree 判定与删除。
//!
//! 判定只吃 git 事实：`decide` 读「是否在插件 worktree 领地 / 是否干净 / 分支状态」，
//! 分类抽成纯函数 `classify` 以便脱 git 单测。只服务带 `driver_ref` 的会话
//! （驱动方给了不透明句柄的那些）；普通会话的 cwd 是用户项目目录，任何情况都不删。
//!
//! 路径与分支的**约定落点**住在 [`crate::driver_worktree`]（含命名空间的归属裁定
//! 与理由）；本模块只消费它，不再自己拼字符串。

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A `git` command with the shared isolation flags
/// (null stdin, no terminal prompt, no pager, no console window).
fn git_command() -> Command {
    let mut cmd = Command::new("git");
    yi_agent_tools::worktree::configure_git_command(&mut cmd);
    cmd
}

/// 单条 git 子进程命令的超时上限。
///
/// 慢盘或损坏的 git 仓库可能让 `git status` / `git worktree remove` 永不返回；
/// 在阻塞线程上无限挂起会占住 blocking 线程池。超时后 kill 子进程并按保守
/// 口径返回：探针视为「未知」→ 分类落到 `Keep`（绝不误删），`remove` 报错。
const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(10);

/// 轮询 `try_wait` 的间隔：快命令通常第一轮就返回，无需睡满。
const GIT_CMD_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 运行一条 git 子进程命令，最多等待 `timeout`。
///
/// 超时会 kill + wait 子进程并返回 `None`（调用方把它当「未知」保守处理）。
/// stdout/stderr 由独立读线程抽干，避免大输出（例如大仓库的
/// `git status --porcelain` 或 `git worktree list`）写满管道把子进程堵在
/// 写端、永远等不到退出。
fn run_git_with_timeout(cmd: &mut Command, timeout: Duration) -> Option<Output> {
    use std::io::Read;

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(GIT_CMD_POLL_INTERVAL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    // 先判超时：超时路径的 stdout/stderr 会被直接丢弃，绝不能等在管道上的读线程。
    // `kill` 只杀掉直接子进程；若它派生的孙进程仍持有管道写端（hooks / fsmonitor /
    // filter 等），读线程的 `read_to_end` 会一直阻塞，join 它们会把超时变成无限挂起。
    let status = status?;
    // 正常退出：读线程随管道 EOF 收尾，等它们把输出抽完再返回。
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Some(Output {
        status,
        stdout,
        stderr,
    })
}

/// worktree slug：与插件 `worktree::slugify` 逐字一致。
///
/// 只保留 ASCII 字母数字（小写化），其余折叠为单个 `-`，首尾 `-` 去掉；
/// 全空时退化为 `card`。不一致会让宿主演化出与插件不同的分支名，
/// 从而把"已并入"误判为"分支缺失"（安全侧失败，但会漏删）。
///
/// 入参名随 meta 字段通用化；**算法与「全空退化为 `card`」的约定不变**（G2 才重写）。
pub fn slugify(driver_ref: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in driver_ref.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "card".to_string()
    } else {
        trimmed
    }
}

/// 项目默认分支：`origin/HEAD` 退化到 `main`（与插件 `merge::default_branch` 同口径）。
pub fn default_branch(project: &Path) -> String {
    let mut cmd = git_command();
    cmd.arg("-C")
        .arg(project)
        .args(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]);
    if let Some(out) = run_git_with_timeout(&mut cmd, GIT_CMD_TIMEOUT)
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(name) = text.strip_prefix("origin/")
            && !name.is_empty()
        {
            return name.to_string();
        }
    }
    "main".to_string()
}

/// 源分支相对默认分支的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchState {
    /// 源分支不存在：无法判定是否已并入。
    Missing,
    /// 存在且已并入默认分支。
    Merged,
    /// 存在但未并入。
    Unmerged,
}

/// 一次 worktree 回收的判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeReclaim {
    /// 不适用（普通会话）：不做任何 worktree 动作，响应也不带该字段。
    None,
    /// 可无损删除（干净且已并入）：无需确认，直接删。
    Delete { path: PathBuf },
    /// 确认后会永久丢弃内容：需两步确认。
    DestructiveDelete { path: PathBuf, reason: String },
    /// 即便 force 也不删（硬拒绝），需让用户知道工作被保留及原因。
    Keep { path: PathBuf, reason: String },
}

/// 纯分类：只吃布尔事实与分支状态，便于脱 git 单测。
///
/// 顺序即优先级：非驱动会话 → 先排除；不在插件 worktree 领地 → 硬保留；
/// 干净且已并入 → 可删；其余（脏/未并入/分支缺失）→ 破坏性。
pub fn classify(
    is_card_session: bool,
    under_driver_worktree_dir: bool,
    in_worktree_list: bool,
    dirty: bool,
    branch: BranchState,
    path: PathBuf,
) -> WorktreeReclaim {
    if !is_card_session {
        return WorktreeReclaim::None;
    }
    if !under_driver_worktree_dir || !in_worktree_list {
        return WorktreeReclaim::Keep {
            path,
            reason: "cwd 不是本项目登记在册的插件 worktree，拒绝删除".to_string(),
        };
    }
    if !dirty && branch == BranchState::Merged {
        return WorktreeReclaim::Delete { path };
    }
    let reason = if dirty {
        "worktree 有未提交改动，确认后将永久丢弃".to_string()
    } else if branch == BranchState::Missing {
        "源分支已不存在，无法确认已并入，确认后将永久丢弃".to_string()
    } else {
        "源分支未并入默认分支，确认后将永久丢弃".to_string()
    };
    WorktreeReclaim::DestructiveDelete { path, reason }
}

/// git 探针：判定一个被驱动会话的 worktree 该删、该确认、还是该留。
///
/// 入参名沿用通用元字段（旧名 `card_id`/`board_project`）：`driver_ref` 是驱动方给的
/// **不透明**句柄，宿主只按既有约定拿它推导分支名（见
/// [`crate::driver_worktree::branch_name`]），不解释它的含义。
pub fn decide(
    driver_ref: Option<&str>,
    driver_project: Option<&str>,
    cwd: &Path,
) -> WorktreeReclaim {
    let Some(driver_ref) = driver_ref.filter(|id| !id.is_empty()) else {
        return WorktreeReclaim::None;
    };
    let Some(project) = driver_project.filter(|p| !p.is_empty()) else {
        // 被驱动会话必然有项目根；缺失时无从判定，安全侧保留。
        return WorktreeReclaim::Keep {
            path: cwd.to_path_buf(),
            reason: "会话未记录所属项目根，拒绝删除".to_string(),
        };
    };
    let project_path = Path::new(project);
    let cwd_canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let worktree_dir = crate::driver_worktree::worktree_dir(project_path);
    let worktree_dir_canon = worktree_dir
        .canonicalize()
        .unwrap_or_else(|_| worktree_dir.clone());
    let under = cwd_canon.starts_with(&worktree_dir_canon);
    let in_list = worktree_list_contains(project_path, &cwd_canon);
    let dirty = !git_ok(cwd, &["status", "--porcelain"])
        .unwrap_or_default()
        .trim()
        .is_empty();
    let branch = crate::driver_worktree::branch_name(&slugify(driver_ref));
    let base = default_branch(project_path);
    let branch_state = if !git_ok(
        project_path,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_some()
    {
        BranchState::Missing
    } else if git_status_ok(
        project_path,
        &["merge-base", "--is-ancestor", &branch, &base],
    ) {
        BranchState::Merged
    } else {
        BranchState::Unmerged
    };
    classify(true, under, in_list, dirty, branch_state, cwd_canon)
}

/// 删除一块 worktree：`git -C <project> worktree remove [--force] <path>`。
pub fn remove(path: &Path, project: &Path, force: bool) -> Result<(), String> {
    let mut cmd = git_command();
    cmd.arg("-C").arg(project).args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg(path);
    let out = run_git_with_timeout(&mut cmd, GIT_CMD_TIMEOUT).ok_or_else(|| {
        format!(
            "git worktree remove failed or timed out after {}s",
            GIT_CMD_TIMEOUT.as_secs()
        )
    })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// `git -C <dir> <args>` 成功时返回 stdout（失败/未安装/超时 → None）。
fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = git_command();
    cmd.arg("-C").arg(dir).args(args);
    let out = run_git_with_timeout(&mut cmd, GIT_CMD_TIMEOUT)?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 只看退出码（不关心输出）。失败/未安装/超时 → false（保守，不误判为干净）。
fn git_status_ok(dir: &Path, args: &[&str]) -> bool {
    let mut cmd = git_command();
    cmd.arg("-C").arg(dir).args(args);
    run_git_with_timeout(&mut cmd, GIT_CMD_TIMEOUT)
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// `cwd` 是否出现在 `<project>` 的 `git worktree list --porcelain` 里。
fn worktree_list_contains(project: &Path, cwd: &Path) -> bool {
    let Some(text) = git_ok(project, &["worktree", "list", "--porcelain"]) else {
        return false;
    };
    let target = cwd.to_string_lossy();
    text.lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|listed| {
            let listed_path = Path::new(listed.trim());
            listed_path
                .canonicalize()
                .unwrap_or_else(|_| listed_path.to_path_buf())
                == Path::new(target.as_ref())
        })
}

#[cfg(test)]
mod tests {
    // 测试里用简名 `Reclaim` 指代 `WorktreeReclaim`，与 spec 措辞一致。
    use super::WorktreeReclaim as Reclaim;
    use super::*;

    /// 建一个真 git 仓库（main 分支，一次提交），返回其 canonical 路径。
    fn init_repo(dir: &Path) -> PathBuf {
        let run = |args: &[&str]| {
            assert!(
                git_command()
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "user.name", "t"]);
        // 与 Task 2 的 `git_project` 同一理由：真实项目的 `.yi-agent/` 是 gitignored 的，
        // 复刻它，判定才是按生产事实走（见 Task 2 里的详细说明）。
        std::fs::write(dir.join(".gitignore"), ".yi-agent/\n.worktrees/\n").unwrap();
        std::fs::write(dir.join("f.txt"), "hi").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "init"]);
        dir.canonicalize().unwrap()
    }

    /// 在插件 worktree 领地（`<project>/.worktrees/<ns>/<slug>`）建一块真
    /// worktree，分支取 [`crate::driver_worktree::branch_name`]。
    fn add_driver_worktree(project: &Path, card_id: &str) -> PathBuf {
        let slug = slugify(card_id);
        let path = crate::driver_worktree::worktree_dir(project).join(&slug);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let branch = crate::driver_worktree::branch_name(&slug);
        assert!(
            git_command()
                .arg("-C")
                .arg(project)
                .args(["worktree", "add", "-q"])
                .arg(&path)
                .args(["-b", &branch])
                .status()
                .unwrap()
                .success()
        );
        path
    }

    fn git(project: &Path, args: &[&str]) {
        assert!(
            git_command()
                .arg("-C")
                .arg(project)
                .args(args)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    }

    #[test]
    fn slugify_matches_the_plugin_rule() {
        // 必须与插件 `worktree::slugify` 逐字一致，否则"分支名"对不上。
        assert_eq!(slugify("card-1"), "card-1");
        assert_eq!(slugify("Card 2 foo/bar"), "card-2-foo-bar");
        assert_eq!(slugify("///"), "card");
    }

    /// `classify` 的最后一个参数是路径，分类本身不看它——给个占位即可。
    fn wt() -> PathBuf {
        PathBuf::from("/tmp/wt")
    }

    #[test]
    fn classify_prefers_no_reclaim_for_a_plain_session() {
        assert_eq!(
            classify(false, true, true, false, BranchState::Merged, wt()),
            Reclaim::None,
            "普通会话永不回收 worktree"
        );
    }

    #[test]
    fn classify_keeps_when_not_a_driver_worktree() {
        // 在 worktree list 里但不是看板 worktree 路径 → 硬保留。
        assert!(matches!(
            classify(true, false, true, false, BranchState::Merged, wt()),
            Reclaim::Keep { .. }
        ));
        // 在插件 worktree 目录下但 git 不认它是 worktree → 也硬保留。
        assert!(matches!(
            classify(true, true, false, false, BranchState::Merged, wt()),
            Reclaim::Keep { .. }
        ));
    }

    #[test]
    fn classify_deletes_silently_when_clean_and_merged() {
        assert!(matches!(
            classify(true, true, true, false, BranchState::Merged, wt()),
            Reclaim::Delete { .. }
        ));
    }

    #[test]
    fn classify_marks_dirty_or_unmerged_or_missing_as_destructive() {
        assert!(matches!(
            classify(true, true, true, true, BranchState::Merged, wt()),
            Reclaim::DestructiveDelete { .. }
        ));
        assert!(matches!(
            classify(true, true, true, false, BranchState::Unmerged, wt()),
            Reclaim::DestructiveDelete { .. }
        ));
        assert!(matches!(
            classify(true, true, true, false, BranchState::Missing, wt()),
            Reclaim::DestructiveDelete { .. }
        ));
    }

    /// 端到端（真 git）：干净且已并入 → 静默可删。
    #[test]
    fn decide_deletes_a_clean_merged_card_worktree() {
        let dir = tempfile::TempDir::new().unwrap();
        let project = init_repo(&dir.path().join("proj").tap_mkdir());
        let wt = add_driver_worktree(&project, "card-1");
        let p = project.to_string_lossy().to_string();
        let got = decide(Some("card-1"), Some(&p), &wt);
        assert!(matches!(got, Reclaim::Delete { .. }), "{got:?}");
    }

    /// 端到端：脏 worktree → 破坏性（需确认）。
    #[test]
    fn decide_flags_a_dirty_card_worktree() {
        let dir = tempfile::TempDir::new().unwrap();
        let project = init_repo(&dir.path().join("proj").tap_mkdir());
        let wt = add_driver_worktree(&project, "card-1");
        std::fs::write(wt.join("scratch.txt"), "wip").unwrap();
        let p = project.to_string_lossy().to_string();
        let got = decide(Some("card-1"), Some(&p), &wt);
        match got {
            Reclaim::DestructiveDelete { reason, .. } => {
                assert!(reason.contains("未提交"), "{reason}")
            }
            other => panic!("expected DestructiveDelete, got {other:?}"),
        }
    }

    /// 端到端：分支未并入 → 破坏性。
    #[test]
    fn decide_flags_an_unmerged_branch() {
        let dir = tempfile::TempDir::new().unwrap();
        let project = init_repo(&dir.path().join("proj").tap_mkdir());
        let wt = add_driver_worktree(&project, "card-1");
        // 分支上多一个未并入 main 的提交。
        std::fs::write(wt.join("more.txt"), "x").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", "wip"]);
        let p = project.to_string_lossy().to_string();
        match decide(Some("card-1"), Some(&p), &wt) {
            Reclaim::DestructiveDelete { reason, .. } => {
                assert!(reason.contains("未并入"), "{reason}")
            }
            other => panic!("expected DestructiveDelete, got {other:?}"),
        }
    }

    /// 端到端：普通会话（card_id=None）→ None。
    #[test]
    fn decide_returns_none_for_a_plain_session() {
        let dir = tempfile::TempDir::new().unwrap();
        let project = init_repo(&dir.path().join("proj").tap_mkdir());
        assert_eq!(
            decide(None, Some(&project.to_string_lossy()), &project),
            Reclaim::None
        );
    }

    /// `remove`：真删一块 worktree；再删一次失败（已不存在）。
    #[test]
    fn remove_deletes_a_linked_worktree() {
        let dir = tempfile::TempDir::new().unwrap();
        let project = init_repo(&dir.path().join("proj").tap_mkdir());
        let wt = add_driver_worktree(&project, "card-1");
        remove(&wt, &project, false).expect("clean removal succeeds");
        assert!(!wt.exists(), "worktree dir is gone");
        assert!(
            remove(&wt, &project, false).is_err(),
            "second removal fails"
        );
    }

    /// 小工具：把路径当目录建出来，便于链式表达式里构造 temp 子目录。
    trait TapMkdir {
        fn tap_mkdir(&self) -> PathBuf;
    }
    impl TapMkdir for Path {
        fn tap_mkdir(&self) -> PathBuf {
            std::fs::create_dir_all(self).unwrap();
            self.to_path_buf()
        }
    }

    /// 超时分支：慢命令必须在超时后被杀掉并返回 `None`，绝不能等它自己结束。
    ///
    /// 命令里用 `sleep 8; true` 而不是 `sleep 8`：`/bin/sh` 常会把后者 exec 优化成
    /// 直接跑 `sleep`，那样 `kill` 杀的就是 `sleep` 本身、管道立刻 EOF，测不出
    /// 「孙进程仍持有管道写端」时 join 读线程把超时拖成无限挂起的缺陷。
    #[cfg(unix)]
    #[test]
    fn run_git_with_timeout_returns_none_when_command_exceeds_deadline() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 8; true"]);
        let started = Instant::now();
        let out = run_git_with_timeout(&mut cmd, Duration::from_millis(200));
        assert!(
            out.is_none(),
            "a command exceeding the timeout must yield None"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "helper must return at the timeout without waiting on the grandchild holding the pipe; elapsed {:?}",
            started.elapsed()
        );
    }

    /// 正常分支：快命令的 stdout / 状态必须被完整收回（读线程处理不能丢输出）。
    #[test]
    fn run_git_with_timeout_collects_output_of_a_fast_command() {
        let mut cmd = git_command();
        cmd.arg("--version");
        let out = run_git_with_timeout(&mut cmd, Duration::from_secs(10))
            .expect("a fast git command must return output before the deadline");
        assert!(out.status.success(), "git --version must succeed");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("git version"),
            "unexpected `git --version` output: {text:?}"
        );
    }

    /// git 事实不可得时按保守口径分类：探针失败 → `in_worktree_list = false` → `Keep`，
    /// 绝不因为探针失败而误删 worktree。
    #[test]
    fn decide_keeps_a_card_worktree_when_git_facts_are_unavailable() {
        let dir = tempfile::TempDir::new().unwrap();
        // 非 git 仓库目录：所有 git 探针都会失败。
        let proj = dir.path().join("not-a-repo").tap_mkdir();
        let cwd = crate::driver_worktree::worktree_dir(&proj)
            .join("card-1")
            .tap_mkdir();
        let p = proj.to_string_lossy().to_string();
        let got = decide(Some("card-1"), Some(&p), &cwd);
        assert!(
            matches!(got, Reclaim::Keep { .. }),
            "unavailable git facts must be conservative Keep, got {got:?}"
        );
    }
}
