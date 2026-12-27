//! 合并执行引擎：把 source 合进 base。
//!
//! **在 base 被检出的 worktree 里执行**（若 base 正是项目主检出的分支，就在主检出里合），
//! 因此主检出不会因为「base 没检出」而被切换/污染——这正是 CLAUDE.md 里
//! 「回 main 做 git merge --no-ff」的人工约定。base 未被任何 worktree 检出时，
//! 才另建一个专用 worktree，用完移除。

use std::path::{Path, PathBuf};
use std::process::Command;

use yi_agent_kanban_core::card_id::slug;

/// A `git` command with the shared isolation flags
/// (null stdin, no terminal prompt, no pager, no console window).
fn git_command() -> Command {
    let mut cmd = Command::new("git");
    yi_agent_paths::process_util::configure_git_command(&mut cmd);
    cmd
}

#[derive(Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    Conflict,
    GitError(String),
}

pub struct BaseWorktree {
    pub path: PathBuf,
    /// 这个 worktree 是本引擎新建的（用完可移除）；主检出复用时为 false。
    pub created: bool,
}

pub fn default_branch(project_root: &Path) -> String {
    let out = git_command()
        .arg("-C")
        .arg(project_root)
        .args(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .output();
    if let Ok(out) = out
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

/// `source` 是否已并入 `base`（即 base 是 source 的祖先，或两者相等）。
pub fn branch_merged_into(project_root: &Path, source: &str, base: &str) -> bool {
    git_command()
        .arg("-C")
        .arg(project_root)
        .args(["merge-base", "--is-ancestor", source, base])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn source_branch_exists(project_root: &Path, source: &str) -> bool {
    git_command()
        .arg("-C")
        .arg(project_root)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{source}"),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// base 已被检出的 worktree 路径（通常是主检出）。
fn worktree_for_branch(project_root: &Path, base: &str) -> Option<PathBuf> {
    let out = git_command()
        .arg("-C")
        .arg(project_root)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut current: Option<PathBuf> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(path));
        } else if line == format!("branch refs/heads/{base}") {
            return current;
        }
    }
    None
}

/// 定位（或创建）执行合并的 worktree。创建失败视为配置问题（base 名写错等），返错误。
pub fn prepare(project_root: &Path, base: &str) -> Result<BaseWorktree, String> {
    if let Some(path) = worktree_for_branch(project_root, base) {
        return Ok(BaseWorktree {
            path,
            created: false,
        });
    }
    let path = project_root
        .join(".worktrees")
        .join("kanban-merge")
        .join(slug(base));
    if path.join(".git").exists() {
        return Ok(BaseWorktree {
            path,
            created: true,
        });
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let out = git_command()
        .arg("-C")
        .arg(project_root)
        .args(["worktree", "add"])
        .arg(&path)
        .arg(base)
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "could not check out base '{base}': {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(BaseWorktree {
        path,
        created: true,
    })
}

pub fn run(wt: &Path, source: &str, base: &str) -> MergeOutcome {
    let message = format!("merge {source} into {base} (kanban)");
    let out = git_command()
        .arg("-C")
        .arg(wt)
        .args(["merge", "--no-ff", source, "-m", &message])
        .output();
    let out = match out {
        Ok(out) => out,
        Err(error) => return MergeOutcome::GitError(format!("could not run git: {error}")),
    };
    if out.status.success() {
        return MergeOutcome::Merged;
    }
    // 失败：有未合并路径 = 冲突；一律先 abort 复原，保持 base worktree 干净可重试。
    let unmerged = git_command()
        .arg("-C")
        .arg(wt)
        .args(["diff", "--name-only", "--diff-filter=U"])
        .output()
        .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false);
    let _ = git_command()
        .arg("-C")
        .arg(wt)
        .args(["merge", "--abort"])
        .output();
    if unmerged {
        MergeOutcome::Conflict
    } else {
        MergeOutcome::GitError(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// 只移除本引擎创建的 worktree；复用主检出时绝不动它。
pub fn cleanup(wt: &BaseWorktree) {
    if !wt.created {
        return;
    }
    let _ = git_command()
        .arg("-C")
        .arg(&wt.path)
        .args(["worktree", "remove", "--force"])
        .arg(&wt.path)
        .output();
}

/// 主仓库是否正在执行 git 写入，或停在未完成事务（merge/rebase/cherry-pick/
/// revert）里。
///
/// 这是「重启后能不能自动放门」的关键判据之一：会话没了不等于目标树一致，
/// 只有主仓库确实没有未完成的 git 事务时，自动收敛才是安全的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetGitState {
    Clean,
    InProgress(Vec<&'static str>),
}

/// 「正在写入 / 停在事务中途」的标记。前四个覆盖 merge、rebase、cherry-pick、
/// revert，`index.lock` 覆盖任何正在写索引的 git 进程。
const IN_PROGRESS_GIT_MARKERS: [&str; 7] = [
    "index.lock",
    "MERGE_HEAD",
    "REBASE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

/// 只读检查主仓库 `.git` 目录是否存在进行中的事务标记。
///
/// 用 `rev-parse --git-dir` 解析而不是直接拼 `project_root/.git`：后者在
/// worktree / 子模块里是**指针文件**，拼出来的路径根本没有那些标记，于是
/// 「不干净」会被误判成「干净」。探测失败一律返回 `Err`，调用方必须保守
/// 视为不安全——宁可让人确认一次，也不能在可能在写树的 git 进程旁边放门。
///
/// 刻意**不**看 `git status` 是否干净：用户临时笔记、未跟踪文件都不代表合并
/// 出了事，把它们当阻塞只会制造噪音。
pub fn check_target_git_clean(project_root: &Path) -> Result<TargetGitState, String> {
    let out = git_command()
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--git-dir"])
        .output()
        .map_err(|error| {
            format!(
                "failed to probe git dir in {}: {error}",
                project_root.display()
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "git rev-parse --git-dir failed in {}: {stderr}",
            project_root.display()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return Err(format!(
            "git rev-parse --git-dir returned empty output in {}",
            project_root.display()
        ));
    }
    let git_dir = {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            project_root.join(path)
        }
    };
    let found: Vec<&'static str> = IN_PROGRESS_GIT_MARKERS
        .into_iter()
        .filter(|marker| git_dir.join(marker).exists())
        .collect();
    if found.is_empty() {
        Ok(TargetGitState::Clean)
    } else {
        Ok(TargetGitState::InProgress(found))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(dir: &Path) {
        let git = |args: &[&str]| {
            assert!(
                git_command()
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "b@t"]);
        git(&["config", "user.name", "B"]);
        std::fs::write(dir.join("f.txt"), "base\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-qm", "seed"]);
    }

    /// base worktree 是否干净（`git status --porcelain` 有输出即脏）。
    ///
    /// 它是**测试专用**的：生产代码里没有任何调用点——合并的前置校验（base 脏）
    /// 已随「合并在会话里由模型执行」一并删除（spec D11），故这里不再对外暴露。
    /// 留着它只为下面两条断言：合并/冲突中止之后 base worktree 必须干净可重试。
    fn is_dirty(wt: &Path) -> bool {
        git_command()
            .arg("-C")
            .arg(wt)
            .args(["status", "--porcelain"])
            .output()
            .map(|out| !String::from_utf8_lossy(&out.stdout).trim().is_empty())
            .unwrap_or(true)
    }

    #[test]
    fn a_clean_merge_moves_the_base_and_leaves_it_clean() {
        let dir = tempfile::tempdir().unwrap();
        repo(dir.path());
        let git = |args: &[&str]| {
            assert!(
                git_command()
                    .arg("-C")
                    .arg(dir.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["checkout", "-qb", "feat/x"]);
        std::fs::write(dir.path().join("x.txt"), "x\n").unwrap();
        git(&["add", "x.txt"]);
        git(&["commit", "-qm", "feat"]);
        git(&["checkout", "-q", "main"]);
        assert!(source_branch_exists(dir.path(), "feat/x"));

        let base = prepare(dir.path(), "main").unwrap();
        assert_eq!(run(&base.path, "feat/x", "main"), MergeOutcome::Merged);
        assert!(
            dir.path().join("x.txt").exists(),
            "base worktree got the file"
        );
        assert!(
            !is_dirty(&base.path),
            "the base worktree is clean after merging"
        );
        cleanup(&base);
    }

    #[test]
    fn a_conflict_is_aborted_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        repo(dir.path());
        let git = |args: &[&str]| {
            assert!(
                git_command()
                    .arg("-C")
                    .arg(dir.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["checkout", "-qb", "feat/c"]);
        std::fs::write(dir.path().join("f.txt"), "one\n").unwrap();
        git(&["commit", "-qam", "c"]);
        git(&["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("f.txt"), "two\n").unwrap();
        git(&["commit", "-qam", "m"]);

        let base = prepare(dir.path(), "main").unwrap();
        assert_eq!(run(&base.path, "feat/c", "main"), MergeOutcome::Conflict);
        assert!(
            !is_dirty(&base.path),
            "conflict must be aborted, not left half-merged"
        );
        cleanup(&base);
    }

    #[test]
    fn a_missing_source_branch_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        repo(dir.path());
        assert!(!source_branch_exists(dir.path(), "kanban/nope"));
    }

    /// 主仓库 git 干净判据：非 git 目录必须报错（保守视为不安全），干净仓库返回
    /// `Clean`，七种「有事务在进行 / 正在写入」的标记各自被识别出来。
    #[test]
    fn target_git_clean_reports_clean_in_progress_markers_and_non_git_error() {
        let dir = tempfile::tempdir().unwrap();
        // Non-git directory must return Err (conservatively unsafe).
        assert!(check_target_git_clean(dir.path()).is_err());

        // Initialize a real git repo.
        assert!(
            git_command()
                .arg("-C")
                .arg(dir.path())
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            check_target_git_clean(dir.path()).unwrap(),
            TargetGitState::Clean
        );

        let git_dir = dir.path().join(".git");
        for marker in [
            "index.lock",
            "MERGE_HEAD",
            "REBASE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
        ] {
            let path = git_dir.join(marker);
            std::fs::write(&path, b"marker").unwrap();
            assert_eq!(
                check_target_git_clean(dir.path()).unwrap(),
                TargetGitState::InProgress(vec![marker]),
                "marker {marker} must be detected"
            );
            std::fs::remove_file(&path).unwrap();
        }
        for dir_marker in ["rebase-merge", "rebase-apply"] {
            let path = git_dir.join(dir_marker);
            std::fs::create_dir(&path).unwrap();
            assert_eq!(
                check_target_git_clean(dir.path()).unwrap(),
                TargetGitState::InProgress(vec![dir_marker]),
                "dir marker {dir_marker} must be detected"
            );
            std::fs::remove_dir(&path).unwrap();
        }
        assert_eq!(
            check_target_git_clean(dir.path()).unwrap(),
            TargetGitState::Clean
        );
    }
}
