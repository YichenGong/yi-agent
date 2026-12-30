use std::path::{Path, PathBuf};
use std::process::Command;

use yi_agent_kanban_core::card::CardId;

/// A `git` command with the shared isolation flags
/// (null stdin, no terminal prompt, no pager, no console window).
fn git_command() -> Command {
    let mut cmd = Command::new("git");
    yi_agent_paths::process_util::configure_git_command(&mut cmd);
    cmd
}

#[derive(Debug)]
pub enum WorktreeError {
    /// `git worktree add` 退出码非零。
    GitFailed(String),
    /// 无法启动 git（未安装等）。
    Spawn(std::io::Error),
}

impl std::fmt::Display for WorktreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorktreeError::GitFailed(message) => write!(f, "git worktree add failed: {message}"),
            WorktreeError::Spawn(error) => write!(f, "could not run git: {error}"),
        }
    }
}

impl std::error::Error for WorktreeError {}

/// 分支名与目录名都要求是文件系统友好的：只保留 ASCII 字母数字和 `-`，
/// 其余字符折叠为 `-`。卡号本身通常是 `card-1` 这类，slug 主要防意外字符。
pub fn slugify(id: &CardId) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in id.0.chars() {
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

/// 插件预建的隔离 worktree 落点：`<project>/.worktrees/kanban/<slug>`。
pub fn worktree_path(project_root: &Path, id: &CardId) -> PathBuf {
    project_root
        .join(".worktrees")
        .join("kanban")
        .join(slugify(id))
}

/// 若该 worktree 已存在则直接返回（幂等：重启后不重复建）；否则
/// `git worktree add <path> -b <branch>`。**纯本地操作，不消耗模型调用。**
pub fn ensure_worktree(
    project_root: &Path,
    id: &CardId,
    branch: &str,
) -> Result<PathBuf, WorktreeError> {
    let path = worktree_path(project_root, id);
    if path.join(".git").exists() {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(WorktreeError::Spawn)?;
    }
    let output = git_command()
        .arg("-C")
        .arg(project_root)
        .arg("worktree")
        .arg("add")
        .arg(&path)
        .arg("-b")
        .arg(branch)
        .output()
        .map_err(WorktreeError::Spawn)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(WorktreeError::GitFailed(stderr.trim().to_string()));
    }
    Ok(path)
}

/// 把主检出里的未入库 spec/plan 同步进新建的 worktree。
///
/// `git worktree add` 只检出 `HEAD` 里的已跟踪文件；当 spec/plan 只在主检出以
/// 未跟踪文件存在时（`CLAUDE.md` 禁止直接在 `main` 上提交，这种情况很常见），
/// 卡片会话在 worktree 里会读不到它们，只好报「只在主检出的未跟踪文件里」。
/// 这里把每个文档按相对路径复制进去——**绝不覆盖** worktree 里已存在的文件
///（无论是 `HEAD` 跟踪的，还是会话已经改过的），源文件不存在时静默跳过。
pub fn sync_card_docs_into_worktree(
    project_root: &Path,
    worktree: &Path,
    spec_path: &Path,
    plan_path: &Path,
) -> Result<(), WorktreeError> {
    for doc_path in [spec_path, plan_path] {
        let Some(rel) = resolve_relative_to_project(project_root, doc_path) else {
            continue;
        };
        let src = project_root.join(&rel);
        let dst = worktree.join(&rel);
        if dst.exists() {
            continue;
        }
        if !src.is_file() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(WorktreeError::Spawn)?;
        }
        std::fs::copy(&src, &dst).map_err(WorktreeError::Spawn)?;
    }
    Ok(())
}

/// 把卡片记录的文档路径映射成 worktree 内的相对路径。
///
/// 只改写「绝对路径且落在 `project_root` 之下」的输入（主检出绝对路径会让
/// 会话在 worktree 里读不到）；相对路径与外部绝对路径原样返回，保持 100%
/// 向后兼容。
pub fn worktree_relative_doc_path(project_root: &Path, doc_path: &Path) -> String {
    if doc_path.is_absolute()
        && let Some(rel) = resolve_relative_to_project(project_root, doc_path)
    {
        return rel.display().to_string();
    }
    doc_path.display().to_string()
}

/// 把文档路径归一成 `project_root` 之下的安全相对路径。
///
/// - 空路径 → `None`。
/// - 相对路径：拒绝任何 `ParentDir`/`RootDir`/`Prefix`，只保留 `Normal`
///   分量组成干净路径（为空则 `None`）。
/// - 绝对路径：先 `strip_prefix(project_root)`；失败时（例如 macOS 上
///   `/var` 与 `/private/var` 的符号链接差异）对两者 `canonicalize` 后再
///   `strip_prefix`。结果不得含 `ParentDir` 且必须非空，否则 `None`。
fn resolve_relative_to_project(project_root: &Path, doc_path: &Path) -> Option<PathBuf> {
    use std::path::Component;

    if doc_path.as_os_str().is_empty() {
        return None;
    }
    if doc_path.is_absolute() {
        let stripped = doc_path
            .strip_prefix(project_root)
            .map(Path::to_path_buf)
            .ok()
            .or_else(|| {
                let root = std::fs::canonicalize(project_root).ok()?;
                let doc = std::fs::canonicalize(doc_path).ok()?;
                doc.strip_prefix(&root).map(Path::to_path_buf).ok()
            })?;
        if stripped.as_os_str().is_empty()
            || stripped
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return None;
        }
        return Some(stripped);
    }
    let mut cleaned = PathBuf::new();
    for component in doc_path.components() {
        match component {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
            Component::Normal(part) => cleaned.push(part),
            Component::CurDir => {}
        }
    }
    if cleaned.as_os_str().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_keeps_letters_digits_and_collapses_the_rest() {
        assert_eq!(slugify(&CardId::new("card-1")), "card-1");
        assert_eq!(slugify(&CardId::new("Card 2 foo/bar")), "card-2-foo-bar");
        assert_eq!(
            slugify(&CardId::new("///")),
            "card",
            "never collapses to empty"
        );
    }

    #[test]
    fn the_worktree_lives_under_the_project_root() {
        assert_eq!(
            worktree_path(Path::new("/proj"), &CardId::new("card-1")),
            PathBuf::from("/proj/.worktrees/kanban/card-1")
        );
    }

    #[test]
    fn ensure_worktree_creates_a_real_git_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let status = git_command()
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "board@example.test"]);
        git(&["config", "user.name", "Board Test"]);
        std::fs::write(root.join("README.md"), "seed\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-q", "-m", "seed"]);

        let id = CardId::new("card-1");
        let path = ensure_worktree(root, &id, "kanban/card-1-demo").unwrap();
        assert!(path.join(".git").exists(), "a real worktree was created");

        // 幂等：第二次调用不再建，直接返回同一路径。
        let again = ensure_worktree(root, &id, "kanban/card-1-demo").unwrap();
        assert_eq!(again, path);
    }

    fn seed_git_repo(root: &Path) {
        let git = |args: &[&str]| {
            let status = git_command()
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "board@example.test"]);
        git(&["config", "user.name", "Board Test"]);
        std::fs::write(root.join("README.md"), "seed\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-q", "-m", "seed"]);
    }

    #[test]
    fn sync_copies_untracked_relative_spec_and_plan_into_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        seed_git_repo(root);
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/spec.md"), "spec body\n").unwrap();
        std::fs::write(root.join("docs/plan.md"), "plan body\n").unwrap();
        let wt = ensure_worktree(root, &CardId::new("card-1"), "kanban/card-1-sync").unwrap();

        sync_card_docs_into_worktree(
            root,
            &wt,
            Path::new("docs/spec.md"),
            Path::new("docs/plan.md"),
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(wt.join("docs/spec.md")).unwrap(),
            "spec body\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("docs/plan.md")).unwrap(),
            "plan body\n"
        );
    }

    #[test]
    fn sync_maps_absolute_paths_inside_the_project_and_reports_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        seed_git_repo(root);
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/spec.md"), "spec body\n").unwrap();
        std::fs::write(root.join("docs/plan.md"), "plan body\n").unwrap();
        let abs_spec = root.join("docs/spec.md");
        let abs_plan = root.join("docs/plan.md");
        let wt = ensure_worktree(root, &CardId::new("card-2"), "kanban/card-2-sync").unwrap();

        sync_card_docs_into_worktree(root, &wt, &abs_spec, &abs_plan).unwrap();

        assert_eq!(
            std::fs::read_to_string(wt.join("docs/spec.md")).unwrap(),
            "spec body\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("docs/plan.md")).unwrap(),
            "plan body\n"
        );
        assert_eq!(worktree_relative_doc_path(root, &abs_spec), "docs/spec.md");
        assert_eq!(worktree_relative_doc_path(root, &abs_plan), "docs/plan.md");
        assert_eq!(
            worktree_relative_doc_path(root, Path::new("docs/spec.md")),
            "docs/spec.md",
            "relative paths stay verbatim"
        );
    }

    #[test]
    fn sync_never_overwrites_existing_files_in_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        seed_git_repo(root);
        std::fs::create_dir_all(root.join("docs")).unwrap();
        // The spec is committed in HEAD; the plan is modified inside the new worktree.
        std::fs::write(root.join("docs/spec.md"), "committed spec\n").unwrap();
        let git = |args: &[&str]| {
            let status = git_command()
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["add", "docs/spec.md"]);
        git(&["commit", "-q", "-m", "commit spec"]);
        std::fs::write(root.join("docs/plan.md"), "fresh plan\n").unwrap();
        let wt = ensure_worktree(root, &CardId::new("card-3"), "kanban/card-3-sync").unwrap();
        std::fs::write(wt.join("docs/plan.md"), "edited in worktree\n").unwrap();

        sync_card_docs_into_worktree(
            root,
            &wt,
            Path::new("docs/spec.md"),
            Path::new("docs/plan.md"),
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(wt.join("docs/spec.md")).unwrap(),
            "committed spec\n",
            "committed files must not be overwritten"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("docs/plan.md")).unwrap(),
            "edited in worktree\n",
            "edited files must not be overwritten"
        );
    }

    #[test]
    fn sync_ignores_parent_traversal_and_external_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let root = parent.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        seed_git_repo(&root);
        std::fs::write(parent.join("outside-spec.md"), "outside\n").unwrap();
        let outside = parent.join("outside-plan.md");
        std::fs::write(&outside, "outside\n").unwrap();
        let wt = ensure_worktree(&root, &CardId::new("card-4"), "kanban/card-4-sync").unwrap();

        sync_card_docs_into_worktree(&root, &wt, Path::new("../outside-spec.md"), &outside)
            .unwrap();

        assert!(!wt.join("../outside-spec.md").exists());
        assert!(!wt.join("outside-spec.md").exists());
        assert!(!wt.join("outside-plan.md").exists());
        assert_eq!(
            std::fs::read_to_string(parent.join("outside-spec.md")).unwrap(),
            "outside\n",
            "the source outside the project is untouched"
        );
        assert_eq!(
            worktree_relative_doc_path(&root, &outside),
            outside.display().to_string(),
            "external absolute paths stay unchanged"
        );
    }

    #[test]
    fn sync_silently_skips_missing_source_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        seed_git_repo(root);
        let wt = ensure_worktree(root, &CardId::new("card-5"), "kanban/card-5-sync").unwrap();

        sync_card_docs_into_worktree(
            root,
            &wt,
            Path::new("docs/missing-spec.md"),
            Path::new("docs/missing-plan.md"),
        )
        .unwrap();

        assert!(!wt.join("docs/missing-spec.md").exists());
        assert!(!wt.join("docs/missing-plan.md").exists());
    }
}
