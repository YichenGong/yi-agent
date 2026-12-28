use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Shared context for all builtin tools.
///
/// `roots` is the session's root set: `roots[0]` is the primary root and is the
/// base for every relative path; later entries are linked roots the session may
/// also read and write. `cwd` persists across BashTool calls and is always
/// relative to the primary root.
pub struct ToolsContext {
    roots: Vec<PathBuf>,
    /// Additional read-only roots outside the writable workspace root set
    /// (e.g. the user skills directory).
    read_only_roots: Vec<PathBuf>,
    cwd: Mutex<PathBuf>,
    /// 注入给 shell 子进程的环境变量（如当前会话的 thread id）。默认空集，
    /// 此时子进程行为与今天完全一致。
    session_env: Vec<(String, String)>,
}

impl ToolsContext {
    /// Single-root constructor. Equivalent to [`Self::with_roots`] with one root.
    pub fn new(root: PathBuf) -> Self {
        Self::with_roots(vec![root])
    }

    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self::with_roots_and_env(roots, Vec::new())
    }

    /// 同 [`Self::with_roots`]，但额外带上注入 shell 子进程的环境变量。
    pub fn with_roots_and_env(roots: Vec<PathBuf>, session_env: Vec<(String, String)>) -> Self {
        let cwd = roots.first().cloned().unwrap_or_default();
        Self {
            roots,
            read_only_roots: Vec::new(),
            cwd: Mutex::new(cwd),
            session_env,
        }
    }

    /// 注入给 shell 子进程的环境变量（默认空）。
    pub fn session_env(&self) -> &[(String, String)] {
        &self.session_env
    }

    /// The primary root: the base for relative paths and for `cwd`.
    pub fn root(&self) -> &Path {
        self.roots
            .first()
            .map(PathBuf::as_path)
            .unwrap_or(Path::new(""))
    }

    /// The whole root set, primary first.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Attach additional read-only roots (e.g. user skills directory).
    /// Read tools accept paths inside `roots` or `read_only_roots`; write/edit
    /// tools strictly stay within `roots`.
    pub fn with_read_only_roots(mut self, read_only_roots: Vec<PathBuf>) -> Self {
        self.read_only_roots = read_only_roots;
        self
    }

    /// Additional read-only roots outside the writable workspace root set.
    pub fn read_only_roots(&self) -> &[PathBuf] {
        &self.read_only_roots
    }

    /// Combined root set for read-only FS tools: writable `roots` first (so
    /// `read_roots()[0]` is always the primary root for relative paths),
    /// followed by `read_only_roots`.
    pub fn read_roots(&self) -> Vec<PathBuf> {
        let mut combined = Vec::with_capacity(self.roots.len() + self.read_only_roots.len());
        combined.extend(self.roots.iter().cloned());
        combined.extend(self.read_only_roots.iter().cloned());
        combined
    }

    /// `path` expressed relative to whichever root contains it; `None` when it
    /// is outside every root. Used by glob/grep so reported matches stay relative
    /// to the root they actually came from.
    pub fn relative_to_roots(&self, path: &Path) -> Option<String> {
        relative_to_roots(&self.roots, path)
    }

    pub fn cwd(&self) -> PathBuf {
        self.cwd.lock().unwrap().clone()
    }

    pub fn set_cwd(&self, path: PathBuf) {
        *self.cwd.lock().unwrap() = path;
    }
}

/// 自由函数版 [`ToolsContext::relative_to_roots`]：只收根集切片，供拿不到
/// `ToolsContext` 的调用方（如 `grep_search`）复用同一套"命中哪个根就相对哪个根"
/// 的规则，避免规则在两处各写一遍后走样。
///
/// 先试精确前缀（保留原始大小写）；失败时按 [`normalize_key_for_compare`]
/// 的键做包含判定（Windows 盘符/大小写/分隔符差异），命中后仍从**原始路径**
/// 截取相对部分，避免把规范化用的小写写进结果。
pub(crate) fn relative_to_roots(roots: &[PathBuf], path: &Path) -> Option<String> {
    if let Some(rel) = roots.iter().find_map(|root| path.strip_prefix(root).ok()) {
        return Some(rel.to_string_lossy().to_string());
    }
    let key = crate::fs::path_util::normalize_key_for_compare(path);
    for root in roots {
        let root_key = crate::fs::path_util::normalize_key_for_compare(root);
        let Ok(rel) = key.strip_prefix(&root_key) else {
            continue;
        };
        let rel_components = rel.components().count();
        let total = path.components().count();
        let rel_orig: PathBuf = path
            .components()
            .skip(total.saturating_sub(rel_components))
            .collect();
        return Some(rel_orig.to_string_lossy().to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_initializes_cwd_and_empty_session_env_and_set_cwd_updates_it() {
        let ctx = ToolsContext::new(PathBuf::from("/tmp/foo"));
        assert_eq!(ctx.root(), Path::new("/tmp/foo"));
        assert_eq!(ctx.cwd(), PathBuf::from("/tmp/foo"));
        assert!(ctx.session_env().is_empty());
        ctx.set_cwd(PathBuf::from("/tmp/bar"));
        assert_eq!(ctx.cwd(), PathBuf::from("/tmp/bar"));
        // root unchanged
        assert_eq!(ctx.root(), Path::new("/tmp/foo"));
    }

    #[test]
    fn with_roots_keeps_primary_first_and_shares_paths() {
        let ctx = ToolsContext::with_roots(vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
        assert_eq!(ctx.root(), Path::new("/tmp/a"));
        assert_eq!(
            ctx.roots(),
            &[PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert_eq!(ctx.cwd(), PathBuf::from("/tmp/a"));
    }

    #[test]
    fn relative_to_roots_reports_the_matching_root() {
        let ctx = ToolsContext::with_roots(vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
        assert_eq!(
            ctx.relative_to_roots(Path::new("/tmp/b/src/main.rs")),
            Some("src/main.rs".to_string())
        );
        assert_eq!(ctx.relative_to_roots(Path::new("/tmp/elsewhere/x")), None);
    }

    #[test]
    fn a_context_carries_its_session_env() {
        let ctx = ToolsContext::with_roots_and_env(
            vec![PathBuf::from("/tmp/foo")],
            vec![("YI_AGENT_THREAD_ID".to_string(), "thread-abc".to_string())],
        );
        assert_eq!(
            ctx.session_env(),
            &[("YI_AGENT_THREAD_ID".to_string(), "thread-abc".to_string())]
        );
    }

    #[test]
    fn with_read_only_roots_keeps_writable_roots_separate_and_primary_first() {
        let ctx = ToolsContext::with_roots(vec![
            PathBuf::from("/tmp/primary"),
            PathBuf::from("/tmp/linked"),
        ])
        .with_read_only_roots(vec![PathBuf::from("/tmp/skills")]);
        assert_eq!(ctx.root(), Path::new("/tmp/primary"));
        assert_eq!(
            ctx.roots(),
            &[PathBuf::from("/tmp/primary"), PathBuf::from("/tmp/linked")]
        );
        assert_eq!(ctx.read_only_roots(), &[PathBuf::from("/tmp/skills")]);
        assert_eq!(
            ctx.read_roots(),
            vec![
                PathBuf::from("/tmp/primary"),
                PathBuf::from("/tmp/linked"),
                PathBuf::from("/tmp/skills"),
            ]
        );
    }
}
