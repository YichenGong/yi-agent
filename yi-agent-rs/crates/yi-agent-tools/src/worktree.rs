use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

/// Configure a `git` subprocess for non-interactive, windowless execution.
///
/// Sets `stdin(Stdio::null())`, `GIT_TERMINAL_PROMPT=0`, `GIT_PAGER=cat` and
/// `CREATE_NO_WINDOW` on Windows (delegated to
/// [`yi_agent_paths::process_util::configure_git_command`]).
pub fn configure_git_command(cmd: &mut std::process::Command) {
    yi_agent_paths::process_util::configure_git_command(cmd);
}

/// Tokio counterpart of [`configure_git_command`].
pub fn configure_tokio_git_command(cmd: &mut tokio::process::Command) {
    configure_git_command(cmd.as_std_mut());
}

/// A `std::process::Command` for `git` with the shared isolation flags applied.
fn git_command() -> Command {
    let mut cmd = Command::new("git");
    configure_git_command(&mut cmd);
    cmd
}

#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error(
        "parent worktree is dirty: {path} — a coding root needs a clean checkout; \
         commit or stash the changes first"
    )]
    DirtyParent { path: PathBuf },
    #[error("parent worktree is detached: {path}")]
    DetachedParent { path: PathBuf },
    #[error("child worktree path reuses its parent: {path}")]
    ParentPathReuse { path: PathBuf },
    #[error("worktree path already exists: {path}")]
    ExistingWorktreePath { path: PathBuf },
    #[error("worktree branch already exists: {branch}")]
    ExistingBranch { branch: String },
    #[error("child worktree is dirty: {path}")]
    DirtyChild { path: PathBuf },
    #[error("child worktree is dirty: {path}{dirty_summary}")]
    DirtyWorkdir {
        path: PathBuf,
        dirty_summary: String,
    },
    #[error("child delivery has no commits beyond its recorded base {base}")]
    EmptyDelivery { base: String },
    #[error("child delivery has no commits beyond its recorded base {base}")]
    NoCommitsBeyond { path: PathBuf, base: String },
    #[error("reviewed child HEAD {reviewed} changed to {current}")]
    ReviewedHeadChanged { reviewed: String, current: String },
    #[error("parent base commit is not available: {base}")]
    UnknownBase { base: String },
    #[error("recorded base {base} is not the current parent HEAD {head}")]
    BaseIsNotParentHead { base: String, head: String },
    #[error("child branch must merge into recorded parent {expected}, not {actual}")]
    WrongParentBranch { expected: String, actual: String },
    #[error("child branch {branch} has not been merged into {parent}")]
    ChildNotMerged { branch: String, parent: String },
    #[error("git command failed: {message}")]
    Git { message: String },
}

#[derive(Debug, Default)]
pub struct WorktreeService;

/// The facts a workdir reports about its own delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkdirDelivery {
    pub branch: String,
    pub base_commit: String,
    pub head_commit: String,
    pub clean: bool,
}

impl WorktreeService {
    pub fn new() -> Self {
        Self
    }

    /// Reads a workdir's delivery facts with plain git probes.
    ///
    /// Unlike worktree orchestration, this requires nothing of the directory
    /// beyond being a git checkout: the parent may have created it by any means.
    /// An uncommitted change is [`WorktreeError::DirtyWorkdir`] and a HEAD equal
    /// to `base` is [`WorktreeError::NoCommitsBeyond`]; those are the only two
    /// conditions a delivery cannot be reviewed with.
    pub fn inspect_workdir(
        &self,
        workdir: &Path,
        base: &str,
    ) -> Result<WorkdirDelivery, WorktreeError> {
        let head_commit = git(workdir, &["rev-parse", "HEAD"])?.trim().to_owned();
        let porcelain = git(workdir, &["status", "--porcelain"])?;
        if !porcelain.trim().is_empty() {
            return Err(WorktreeError::DirtyWorkdir {
                path: workdir.to_path_buf(),
                dirty_summary: format_dirty_summary(&porcelain),
            });
        }
        if head_commit == base {
            return Err(WorktreeError::NoCommitsBeyond {
                path: workdir.to_path_buf(),
                base: base.to_owned(),
            });
        }
        Ok(WorkdirDelivery {
            branch: current_branch(workdir).unwrap_or_default(),
            base_commit: base.to_owned(),
            head_commit,
            clean: true,
        })
    }

    /// Marks a repo-relative path as git-ignored through `.git/info/exclude`.
    ///
    /// The runtime lives inside the project (`<workdir>/.yi-agent/`) and
    /// therefore dirties the checkout the moment the daemon creates it. Git
    /// worktree provisioning refuses a dirty parent, so the tool would defeat
    /// its own precondition on the first delegation. Ignoring the path in the
    /// shared, untracked `info/exclude` file removes the self-inflicted dirt
    /// without touching the user's `.gitignore` or any tracked file.
    ///
    /// The entry is anchored at the repository root, so a workdir that is a
    /// subdirectory of its repository resolves to a nested pattern rather than
    /// a wrong top-level one. A path outside the repository, or an
    /// already-listed one, is a no-op.
    pub fn ignore_inside_repository(
        &self,
        repository_root: &Path,
        target: &Path,
    ) -> Result<(), WorktreeError> {
        let root = canonicalize_deepest_existing(repository_root);
        let resolved_target = canonicalize_deepest_existing(target);
        let Some(relative) = strip_prefix_for_platform(&resolved_target, &root, cfg!(windows))
        else {
            return Ok(());
        };
        let Some(entry) = repository_relative_ignore_entry(&relative) else {
            return Ok(());
        };
        append_exclude_entry(&root, &entry)
    }

    /// Marks an absolute path as ignored in whichever repository contains it.
    ///
    /// Unlike [`Self::ignore_inside_repository`], this does not assume the
    /// caller already knows the repository root: it resolves the root with git
    /// first, so a workdir nested below the repository top level still yields a
    /// correctly anchored pattern. A path outside any repository is a no-op, so
    /// a non-git workdir never fails and never creates stray files.
    pub fn ignore_project_path(&self, target: &Path) -> Result<(), WorktreeError> {
        let Some(root) = self.containing_worktree_root(target)? else {
            return Ok(());
        };
        self.ignore_inside_repository(&root, target)
    }

    /// Resolves the worktree root that owns `path`, or `None` when `path` is not
    /// inside any git repository.
    ///
    /// `path` is typically the not-yet-created `<workdir>/.yi-agent`, so git is
    /// invoked from the deepest existing ancestor rather than from `path`
    /// itself: spawning a process in a missing directory fails outright.
    fn containing_worktree_root(&self, path: &Path) -> Result<Option<PathBuf>, WorktreeError> {
        let working_directory = deepest_existing_directory(path);
        let output = git_command()
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&working_directory)
            .output()
            .map_err(|error| WorktreeError::Git {
                message: error.to_string(),
            })?;
        if !output.status.success() {
            return Ok(None);
        }
        let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if root.is_empty() {
            return Ok(None);
        }
        Ok(Some(PathBuf::from(root)))
    }
}

fn current_branch(workdir: &Path) -> Result<String, WorktreeError> {
    let branch = git(workdir, &["branch", "--show-current"])?
        .trim()
        .to_owned();
    if branch.is_empty() {
        return Err(WorktreeError::DetachedParent {
            path: workdir.to_path_buf(),
        });
    }
    Ok(branch)
}

/// Normalizes a repo-relative path into a rooted `.git/info/exclude` entry.
///
/// A directory entry ends in `/` so git treats the directory itself as
/// ignored, matching the existing `/.worktrees/` convention. Returns `None`
/// for an empty relative path, which has no meaningful ignore entry.
fn repository_relative_ignore_entry(relative: &Path) -> Option<String> {
    if relative.as_os_str().is_empty() {
        return None;
    }
    let normalized = relative.to_string_lossy().replace('\\', "/");
    let mut entry = format!("/{normalized}");
    if !entry.ends_with('/') {
        entry.push('/');
    }
    Some(entry)
}

/// Strips `root` from `path`, comparing components case-insensitively when
/// `windows` is true.
///
/// Windows filesystems are case-insensitive but `Path::strip_prefix` compares
/// bytes exactly: a repository canonicalized with one casing (`C:\Repo`) and a
/// target spelled with another (`c:\repo\packages\app`) would fail to strip and
/// silently skip writing the `.git/info/exclude` entry. `windows` is a plain
/// parameter so the Windows branch is testable on every host. That branch
/// also splits on both `/` and `\`, so reported paths mixing separators still
/// match; the non-Windows branch delegates to `Path::strip_prefix` unchanged.
fn strip_prefix_for_platform(path: &Path, root: &Path, windows: bool) -> Option<PathBuf> {
    if !windows {
        return path.strip_prefix(root).ok().map(Path::to_path_buf);
    }
    let path_components = windows_components(path);
    let root_components = windows_components(root);
    if root_components.len() > path_components.len() {
        return None;
    }
    let matches = root_components
        .iter()
        .zip(path_components.iter())
        .all(|(root_part, path_part)| root_part.to_lowercase() == path_part.to_lowercase());
    if !matches {
        return None;
    }
    let mut relative = PathBuf::new();
    for component in &path_components[root_components.len()..] {
        relative.push(component);
    }
    Some(relative)
}

/// Splits `path` into components treating both `/` and `\` as separators.
///
/// `Path::components` only recognizes the host platform's separator, so a
/// Windows-shaped path inspected on Unix (`c:\repo\app`) would be one component.
fn windows_components(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['/', '\\'])
        .filter(|component| !component.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Walks up from `path` until an existing directory is found.
///
/// The best parent for spawning `git` when the target itself may not exist yet.
/// Falls back to the original path when nothing along the chain exists.
fn deepest_existing_directory(path: &Path) -> PathBuf {
    let mut candidate = path.to_path_buf();
    loop {
        if candidate.is_dir() {
            return candidate;
        }
        if !candidate.pop() {
            return path.to_path_buf();
        }
    }
}

/// Resolves symlinks as far as the path actually exists, then re-appends the
/// remaining components.
///
/// macOS exposes temporary directories through a `/var` symlink to
/// `/private/var`, and a state directory that does not exist yet cannot be
/// canonicalized at all. Resolving the deepest existing ancestor gives both the
/// repository root and the not-yet-created target a common, comparable form, so
/// a legitimate in-repo path is never misread as "outside the repository".
fn canonicalize_deepest_existing(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut remainder: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::canonicalize(&existing) {
            Ok(resolved) => {
                // Windows `canonicalize` yields `\\?\C:\...`; left unstripped it
                // never matches the caller's plain root/target paths and would
                // read every in-repo path as "outside the repository".
                let mut resolved = yi_agent_paths::strip_verbatim_prefix(&resolved);
                for component in remainder.iter().rev() {
                    resolved.push(component);
                }
                return resolved;
            }
            Err(_) => match existing.file_name() {
                Some(name) => remainder.push(name.to_os_string()),
                None => return path.to_path_buf(),
            },
        }
        if !existing.pop() {
            return path.to_path_buf();
        }
    }
}

/// Appends one entry to the repository's shared `.git/info/exclude` if absent.
///
/// Writing into `info/exclude` keeps the ignore untracked: it never modifies a
/// user-authored `.gitignore` nor any tracked file in the checkout. The path is
/// resolved with `git rev-parse --git-path info/exclude` rather than
/// `--git-dir`, because a linked worktree has its own gitdir while git reads the
/// exclude file from the shared common dir.
fn append_exclude_entry(repository_root: &Path, entry: &str) -> Result<(), WorktreeError> {
    let exclude_path = git(
        repository_root,
        &["rev-parse", "--git-path", "info/exclude"],
    )?;
    let exclude_path = resolve_git_exclude_path(repository_root, &exclude_path);
    if let Some(info_dir) = exclude_path.parent() {
        std::fs::create_dir_all(info_dir).map_err(|error| WorktreeError::Git {
            message: error.to_string(),
        })?;
    }
    let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == entry) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(entry);
    updated.push('\n');
    std::fs::write(exclude_path, updated).map_err(|error| WorktreeError::Git {
        message: error.to_string(),
    })
}

/// Resolves the path git reported for `info/exclude` into a usable filesystem path.
///
/// Git prints paths with `/` separators; mapping them to the platform separator
/// keeps the path valid on Windows. A relative report (a normal repository
/// prints `.git/info/exclude`) is joined onto `repository_root`, which is
/// already verbatim-prefix free.
fn resolve_git_exclude_path(repository_root: &Path, reported: &str) -> PathBuf {
    let normalized: String = reported
        .trim()
        .chars()
        .map(|c| {
            if c == '/' {
                std::path::MAIN_SEPARATOR
            } else {
                c
            }
        })
        .collect();
    let exclude_path = yi_agent_paths::strip_verbatim_prefix(Path::new(&normalized));
    if exclude_path.is_absolute() {
        exclude_path
    } else {
        repository_root.join(exclude_path)
    }
}

/// The most dirty entries listed in [`WorktreeError::DirtyWorkdir`]'s summary.
const MAX_DIRTY_SUMMARY_ENTRIES: usize = 5;

/// Summarizes `git status --porcelain` lines for a dirty-workdir diagnostic.
///
/// Lists up to [`MAX_DIRTY_SUMMARY_ENTRIES`] entries as `"; uncommitted: ..."`
/// so the stable prefix `child worktree is dirty: {path}` stays verbatim, and
/// appends `" (+N more)"` when the listing is truncated.
fn format_dirty_summary(porcelain: &str) -> String {
    let entries: Vec<&str> = porcelain
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.trim().is_empty())
        .collect();
    if entries.is_empty() {
        return String::new();
    }
    let shown: Vec<&str> = entries
        .iter()
        .take(MAX_DIRTY_SUMMARY_ENTRIES)
        .copied()
        .collect();
    let remaining = entries.len().saturating_sub(MAX_DIRTY_SUMMARY_ENTRIES);
    if remaining > 0 {
        format!("; uncommitted: {} (+{remaining} more)", shown.join(", "))
    } else {
        format!("; uncommitted: {}", shown.join(", "))
    }
}

fn git(workdir: &Path, args: &[&str]) -> Result<String, WorktreeError> {
    let output = git_command()
        .args(args)
        .current_dir(workdir)
        .output()
        .map_err(|error| WorktreeError::Git {
            message: error.to_string(),
        })?;
    if !output.status.success() {
        return Err(WorktreeError::Git {
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_relative_ignore_entry_converts_backslashes_to_forward_slashes() {
        assert_eq!(
            repository_relative_ignore_entry(Path::new(r"packages\app\.yi-agent")),
            Some("/packages/app/.yi-agent/".to_string())
        );
    }

    #[test]
    fn strip_prefix_case_insensitive_windows() {
        // Built from components so the expected path uses the host separator:
        // on Windows the result is `packages\app`, on Unix `packages/app`.
        let expected = Path::new("packages").join("app");
        assert_eq!(
            strip_prefix_for_platform(
                Path::new(r"c:\repo\packages\app"),
                Path::new(r"C:\Repo"),
                true,
            ),
            Some(expected)
        );
    }

    #[test]
    fn strip_prefix_windows_rejects_partial_component_match() {
        // `c:\repository` must not be treated as living under `C:\Repo`.
        assert_eq!(
            strip_prefix_for_platform(Path::new(r"c:\repository\app"), Path::new(r"C:\Repo"), true,),
            None
        );
    }

    #[test]
    fn resolve_git_exclude_path_joins_relative_reports() {
        let root = Path::new("/repo");
        assert_eq!(
            resolve_git_exclude_path(root, ".git/info/exclude\n"),
            root.join(".git").join("info").join("exclude")
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolve_git_exclude_path_strips_verbatim_prefix_from_absolute_report() {
        assert_eq!(
            resolve_git_exclude_path(Path::new(r"C:\repo"), r"\\?\C:\repo\.git\info\exclude"),
            PathBuf::from(r"C:\repo\.git\info\exclude")
        );
    }

    #[test]
    fn strip_prefix_non_windows_stays_case_sensitive() {
        assert_eq!(
            strip_prefix_for_platform(Path::new("/repo/app"), Path::new("/Repo"), false),
            None
        );
        assert_eq!(
            strip_prefix_for_platform(Path::new("/repo/app"), Path::new("/repo"), false),
            Some(PathBuf::from("app"))
        );
    }
}
