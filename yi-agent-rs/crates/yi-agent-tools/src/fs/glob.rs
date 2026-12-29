use crate::context::ToolsContext;
use crate::error::ToolsError;
use crate::fs::walk;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

const UNBOUNDED_ROOT_GLOB_WARNING: &str = "[warning: unbounded recursive glob at repository root] \
prefer rg --files, a targeted directory, or a file-type constrained pattern; avoid heavy directories such as .git/, target/, node_modules/, and .worktrees/.";

const DEADLINE_NOTICE: &str =
    "[scan stopped after 10s: narrow path or glob, some matches were not reached]";

/// Matching options that reproduce `glob::glob()`'s component-by-component
/// expansion.
///
/// `require_literal_separator: true` is load-bearing: with the default
/// (`false`), `*` crosses `/`, so `{"pattern": "*.rs"}` would return every
/// `.rs` in the tree instead of the root-level ones.
///
/// `require_literal_leading_dot: false` keeps the previous behaviour, where
/// `*` also matched dot-files such as `.gitignore`.
pub(crate) const MATCH: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: !cfg!(windows),
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

pub struct GlobTool {
    ctx: Arc<ToolsContext>,
}

impl GlobTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        Self { ctx }
    }
}

#[derive(Deserialize)]
struct GlobArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Find files matching a glob pattern (supports ** for recursive). Returns paths relative to root."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob pattern, supports ** for recursive" },
                "path": { "type": "string", "description": "Base directory, default root (the session working directory)" }
            },
            "required": ["pattern"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: GlobArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolsError::ArgsParse(e).into(),
        };

        // `~/` 必须先展开：展开后 `~/...` 是绝对路径，会走下面「绝对值按原样解释」
        // 的分支，而不再拼主根（否则会在工作区里找字面 `~` 目录）。
        let expanded_pattern = crate::fs::path_util::expand_tilde(&args.pattern);
        let expanded_path = args.path.as_deref().map(crate::fs::path_util::expand_tilde);

        let warn_unbounded_root_glob =
            is_unbounded_root_recursive_scan(expanded_path.as_deref(), &expanded_pattern);
        // 绝对路径按原样解释（可落在根集任一根内）；相对路径一律拼**主根**。
        let base = match expanded_path.as_deref() {
            Some(p) if Path::new(p).is_absolute() => PathBuf::from(p),
            Some(p) => self.ctx.root().join(p),
            None => self.ctx.root().to_path_buf(),
        };

        // `Pattern::join` semantics: an absolute pattern replaces the base
        // entirely, so a pattern outside `base` is legal. We therefore walk
        // from the pattern's static prefix when it is absolute, and from
        // `base` otherwise.
        let pattern = match glob::Pattern::new(&expanded_pattern) {
            Ok(p) => p,
            Err(e) => return ToolsError::Glob(e).into(),
        };
        // `glob::Pattern` has no `is_absolute()`; the raw pattern is the only
        // reliable source for this bit.
        let pattern_is_absolute = Path::new(&expanded_pattern).is_absolute();

        let walk_base = if pattern_is_absolute {
            static_prefix(&expanded_pattern).unwrap_or_else(|| base.clone())
        } else {
            base.clone()
        };

        // 命中过滤（read_roots）：工作区 + 只读根都可命中。
        // 展示（display_roots）：只相对**可写根**报相对路径；只读根内的命中
        // 退回绝对路径，模型才能把该路径原样回传给 `read`（否则会错拼主根）。
        let read_roots = self.ctx.read_roots();
        let display_roots = self.ctx.roots().to_vec();
        let walk_base_for_scan = walk_base.clone();
        let pattern_for_scan = pattern.clone();

        let joined = tokio::task::spawn_blocking(move || {
            // Design §4.9: the 10 s bound must be taken *and* enforced inside
            // this closure. Taking it before `spawn_blocking` would charge the
            // queueing delay to the scan budget, so a saturated blocking pool
            // could report truncation after less than 10 s of real work. Do not
            // hoist this back out of the closure.
            let deadline = walk::deadline_from_now();
            let (paths, timed_out) = scan(
                &walk_base_for_scan,
                &pattern_for_scan,
                &read_roots,
                Some(deadline),
            );
            let shown: Vec<String> = paths
                .iter()
                .map(|path| {
                    crate::context::relative_to_roots(&display_roots, path)
                        .unwrap_or_else(|| crate::fs::path_util::display_path(path))
                })
                .collect();
            (shown, timed_out)
        })
        .await;

        let (mut matches, timed_out) = match joined {
            Ok(v) => v,
            Err(e) => return ToolResult::error(format!("glob worker failed: {e}")),
        };
        matches.sort();

        render_result(warn_unbounded_root_glob, &matches, timed_out)
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: false,
            read_only: true,
            version: None,
        }
    }
}

fn is_unbounded_root_recursive_scan(path: Option<&str>, pattern: &str) -> bool {
    // Normalize `\` to `/` so a Windows-spelled `.\` or `**\*` hits the same
    // guard as the POSIX spelling.
    let normalize = |raw: &str| raw.trim().replace('\\', "/");
    let root_path = match path.map(normalize).filter(|p| !p.is_empty()) {
        None => true,
        Some(p) if p == "." || p == "./" => true,
        Some(_) => false,
    };

    root_path && normalize(pattern) == "**/*"
}

/// The literal directory prefix of `pattern`, up to the first component that
/// contains a wildcard. `None` when the pattern is not absolute or the first
/// component already has a wildcard.
fn static_prefix(pattern: &str) -> Option<PathBuf> {
    let path = Path::new(pattern);
    if !path.is_absolute() {
        return None;
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        let as_str = component.as_os_str().to_string_lossy();
        if as_str.contains(['*', '?', '[']) {
            break;
        }
        prefix.push(component);
    }
    if prefix.as_os_str().is_empty() {
        None
    } else {
        Some(prefix)
    }
}

/// Match `pattern` against every entry under `base`.
///
/// Returns the matched paths **as the walker produced them** (absolute), plus
/// whether the deadline cut the walk short. Turning them into display paths is
/// the caller's job: only it has the root set.
///
/// Uses `MATCH_TARGETS`, not `FILES`: the `glob()` this replaces returned
/// directories as matches. 命中结果逐条做根包含性过滤：`path` 或绝对 pattern
/// 可以指向根集之外，但结果绝不能把根外文件报回来。
fn scan(
    base: &Path,
    pattern: &glob::Pattern,
    roots: &[PathBuf],
    deadline: Option<Instant>,
) -> (Vec<PathBuf>, bool) {
    // 根包含性必须在**规范路径**上判定：`path` 可以是相对路径（如 `../outside`），
    // 词法前缀会因为 `..` 而看起来落在根内；根集与 base 也可能一侧走了符号链接
    // （macOS 的 `/var` → `/private/var`），不统一 canonicalize 就会把根内命中
    // 误判成逃逸。
    let roots = crate::fs::path_util::canonicalize_roots(roots);
    // 只 canonicalize 一次 base 再拼回相对后缀：命中路径是 walker 在 base 下按
    // 字面组件拼出来的（`follow_links` 关闭，子目录/文件都不会是链接跳转），
    // 这样既消除了 `..` 与符号链接差异，也不必对每个命中各做一次 syscall。
    // 匹配本身仍用调用方传入的原始 `base`/`path`，保持绝对 pattern 的既有语义。
    let canonical_base = crate::fs::path_util::canonicalize_for_containment(base);
    let contained = |path: &Path| -> bool {
        let candidate = match path.strip_prefix(base) {
            Ok(rel) => canonical_base.join(rel),
            Err(_) => crate::fs::path_util::canonicalize_for_containment(path),
        };
        crate::fs::path_util::contained_in_any(&candidate, &roots)
    };

    let walked = walk::walk_with_deadline(base, walk::MATCH_TARGETS, deadline);
    let timed_out = matches!(walked.truncated, walk::Truncated::Deadline);
    // `glob::Pattern` has no `is_absolute()`, but it does keep the original
    // text, which is enough to recover the bit.
    let pattern_is_absolute = Path::new(pattern.as_str()).is_absolute();

    let mut matches: Vec<PathBuf> = Vec::new();
    for path in walked.paths {
        if !contained(&path) {
            continue;
        }
        // Absolute patterns match the absolute path; relative ones are matched
        // component-by-component against the path relative to `base`.
        let matched = if pattern_is_absolute {
            pattern.matches_path_with(&path, MATCH)
        } else {
            let rel = path.strip_prefix(base).unwrap_or(&path);
            pattern.matches_path_with(rel, MATCH)
        };
        if matched {
            matches.push(path);
        }
    }
    (matches, timed_out)
}

/// Assemble the tool output.
///
/// A deadline-truncated scan must never fall through to "no matches": that
/// would present an incomplete scan as a definitive empty answer.
fn render_result(
    warn_unbounded_root_glob: bool,
    matches: &[String],
    timed_out: bool,
) -> ToolResult {
    let mut lines = Vec::new();
    if warn_unbounded_root_glob {
        lines.push(UNBOUNDED_ROOT_GLOB_WARNING.to_string());
    }
    if timed_out {
        lines.push(DEADLINE_NOTICE.to_string());
    }

    if matches.is_empty() {
        if !timed_out {
            lines.push("no matches".to_string());
        }
    } else {
        lines.extend(matches.iter().cloned());
    }

    ToolResult::text(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_tool(tmp: &TempDir) -> GlobTool {
        GlobTool::new(Arc::new(ToolsContext::new(tmp.path().to_path_buf())))
    }

    fn text_result(result: &ToolResult) -> &str {
        match &result.content[0] {
            yi_agent_core::ContentBlock::Text(text) => text,
            _ => panic!("expected a text result"),
        }
    }

    #[tokio::test]
    async fn glob_recursive_rs_files() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "fn main(){}").unwrap();
        fs::write(tmp.path().join("src/lib.rs"), "").unwrap();
        fs::write(tmp.path().join("README.md"), "#").unwrap();

        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"pattern": "**/*.rs"})).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("src/main.rs"));
            assert!(s.contains("src/lib.rs"));
            assert!(!s.contains("README.md"));
        }
    }

    #[tokio::test]
    async fn glob_no_matches() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"pattern": "**/*.py"})).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert_eq!(s, "no matches");
        }
    }

    #[tokio::test]
    async fn glob_warns_on_unbounded_root_recursive_scan() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("README.md"), "#").unwrap();

        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": ".", "pattern": "**/*"}))
            .await;

        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("[warning: unbounded recursive glob at repository root]"));
            assert!(s.contains("prefer rg --files"));
            assert!(s.contains("README.md"));
        }
    }

    #[tokio::test]
    async fn glob_reports_relative_path_against_the_matching_root() {
        let primary = TempDir::new().unwrap();
        let secondary = TempDir::new().unwrap();
        fs::write(secondary.path().join("sib.rs"), "fn main() {}").unwrap();
        let ctx = Arc::new(ToolsContext::with_roots(vec![
            primary.path().to_path_buf(),
            secondary.path().to_path_buf(),
        ]));
        let tool = GlobTool::new(ctx);
        let result = tool
            .call(serde_json::json!({
                "pattern": "sib.rs",
                "path": secondary.path().to_string_lossy(),
            }))
            .await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            // 必须相对**命中的那个根**（secondary）报路径，而不是绝对路径、
            // 也不是相对主根。等值断言才拦得住"退回旧行为"的回归。
            assert_eq!(s, "sib.rs");
        }
    }

    #[tokio::test]
    async fn glob_single_star_does_not_cross_directories() {
        // 与 glob() 的逐段展开一致：`*.rs` 只匹配根级。
        // 若 require_literal_separator 误设 false，这里会多出 src/main.rs。
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "fn main(){}").unwrap();
        fs::write(tmp.path().join("top.rs"), "").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "*.rs"})).await;

        let text = text_result(&result);
        assert!(
            text.contains("top.rs"),
            "root-level file must match, got: {text}"
        );
        assert!(
            !text.contains("src/main.rs"),
            "`*` must not cross `/`, got: {text}"
        );
    }

    #[tokio::test]
    async fn glob_double_star_matches_at_any_depth() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("a/b/c")).unwrap();
        fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
        fs::write(tmp.path().join("a/b/c/Cargo.toml"), "").unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({"pattern": "**/Cargo.toml"}))
            .await;

        let text = text_result(&result);
        // Line equality, not `contains`: `contains("Cargo.toml")` is already
        // satisfied by the deep `a/b/c/Cargo.toml`, so it would keep passing
        // even if zero-depth matching broke.
        assert!(
            text.lines().any(|line| line == "Cargo.toml"),
            "zero depth must match, got: {text}"
        );
        assert!(
            text.contains("a/b/c/Cargo.toml"),
            "deep match must appear, got: {text}"
        );
    }

    #[tokio::test]
    async fn glob_still_matches_dot_files() {
        // require_literal_leading_dot: false 保持现行为：* 能命中 .gitignore。
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join(".gitignore"), "target/\n").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "*"})).await;

        let text = text_result(&result);
        assert!(
            text.contains(".gitignore"),
            "dot files must still match, got: {text}"
        );
    }

    #[tokio::test]
    async fn glob_skips_gitignored_build_output() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join(".gitignore"), "target/\n").unwrap();
        fs::create_dir(tmp.path().join("target")).unwrap();
        fs::write(tmp.path().join("target/out.rs"), "").unwrap();
        fs::write(tmp.path().join("src.rs"), "").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "**/*.rs"})).await;

        let text = text_result(&result);
        assert!(text.contains("src.rs"), "got: {text}");
        assert!(!text.contains("target/out.rs"), "got: {text}");
    }

    #[tokio::test]
    async fn glob_finds_matches_inside_dot_directories() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join(".github/workflows")).unwrap();
        fs::write(tmp.path().join(".github/workflows/ci.yml"), "").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "**/*.yml"})).await;

        let text = text_result(&result);
        assert!(
            text.contains(".github/workflows/ci.yml"),
            "hidden(false) keeps dot directories searchable, got: {text}"
        );
    }

    #[tokio::test]
    async fn glob_resolves_absolute_patterns() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "").unwrap();
        let tool = make_tool(&tmp);

        let pattern = format!("{}/src/*.rs", tmp.path().to_string_lossy());
        let result = tool.call(serde_json::json!({"pattern": pattern})).await;

        let text = text_result(&result);
        assert!(
            text.contains("src/main.rs"),
            "absolute patterns must work, got: {text}"
        );
    }

    /// `glob()` 也把目录当匹配返回；若有人把 walker 换成 `walk::FILES`，
    /// `src` 就会静默消失。这条断言专门钉住 `MATCH_TARGETS`。
    #[tokio::test]
    async fn glob_matches_directories_as_well_as_files() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "**/*"})).await;

        let text = text_result(&result);
        assert!(text.contains("src/main.rs"), "got: {text}");
        assert!(
            text.lines().any(|line| line == "src"),
            "directories are matches too (MATCH_TARGETS), got: {text}"
        );
    }

    /// 截断时的输出契约：既要告诉用户「扫到 10 s 就停了」，也不能再说
    /// 「no matches」——那会让一次被提前终止的扫描伪装成「确实没有」。
    #[test]
    fn glob_output_reports_truncation_without_claiming_no_matches() {
        let empty_and_cut_short = render_result(false, &[], true);
        let text = text_result(&empty_and_cut_short);
        assert!(
            text.contains("scan stopped after 10s"),
            "truncation must be reported, got: {text}"
        );
        assert!(
            !text.contains("no matches"),
            "a cut-short scan must not claim there were no matches, got: {text}"
        );

        let truly_empty = text_result(&render_result(false, &[], false)).to_string();
        assert_eq!(truly_empty, "no matches");

        let with_hits = render_result(false, &["a.rs".to_string()], true);
        let text = text_result(&with_hits);
        assert!(
            text.contains("a.rs"),
            "partial results must still be shown, got: {text}"
        );
        assert!(
            text.contains("scan stopped after 10s"),
            "partial results must carry the truncation notice, got: {text}"
        );
    }

    #[test]
    fn glob_reports_deadline_truncation() {
        let tmp = TempDir::new().unwrap();
        for i in 0..200 {
            fs::write(tmp.path().join(format!("f{i}.rs")), "").unwrap();
        }
        let pattern = glob::Pattern::new("**/*.rs").unwrap();

        let (matches, timed_out) = scan(
            tmp.path(),
            &pattern,
            &[tmp.path().to_path_buf()],
            // `Instant` 由模块顶部的 `use std::time::Instant` 带入；
            // `Duration` 这里用全路径，避免测试模块再加一行 import。
            Some(
                Instant::now()
                    .checked_sub(std::time::Duration::from_secs(1))
                    .expect("clock is at least 1s past boot"),
            ),
        );

        assert!(timed_out, "expired deadline must be reported");
        assert!(
            matches.is_empty(),
            "expired deadline must not collect paths, got {matches:?}"
        );
    }

    // ---- Windows 路径 / glob 安全 ----

    #[test]
    fn unbounded_root_recursive_scan_detects_windows_backslashes() {
        assert!(is_unbounded_root_recursive_scan(Some(r".\"), "**/*"));
        assert!(is_unbounded_root_recursive_scan(None, r"**\*"));
    }

    #[test]
    fn match_options_are_case_insensitive_only_on_windows() {
        assert_eq!(
            MATCH.case_sensitive,
            !cfg!(windows),
            "Windows 文件系统大小写不敏感,glob 匹配必须跟随"
        );
        const { assert!(MATCH.require_literal_separator) };
    }

    #[test]
    fn match_targets_does_not_follow_symlinks() {
        // Windows junction / 符号链接会把遍历带出根之外并可能成环;
        // glob 与 grep 统一不跟随链接。
        const { assert!(!walk::MATCH_TARGETS.follow_links) };
        const { assert!(!walk::FILES.follow_links) };
    }

    /// 根内链接指向根外文件时:不跟随,所以链接目标与链接本身都不得出现在结果里。
    #[cfg(unix)]
    #[tokio::test]
    async fn glob_does_not_report_symlinks_that_escape_the_root() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("secret.rs"), "").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.rs"),
            tmp.path().join("escape.rs"),
        )
        .unwrap();
        fs::write(tmp.path().join("inside.rs"), "").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "**/*.rs"})).await;

        let text = text_result(&result);
        assert!(text.contains("inside.rs"), "got: {text}");
        assert!(
            !text.contains("secret.rs") && !text.contains("escape.rs"),
            "escaping symlink must be filtered out, got: {text}"
        );
    }

    /// `path` 本身在根集之外(例如 `/etc`)时,任何命中都必须被根包含性过滤掉——
    /// 之前的实现会照样把根外文件报成绝对路径。
    #[tokio::test]
    async fn glob_filters_out_matches_outside_the_roots() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("leak.rs"), "").unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({
                "pattern": "*.rs",
                "path": outside.path().to_string_lossy()
            }))
            .await;

        let text = text_result(&result);
        assert!(
            !text.contains("leak.rs"),
            "matches outside the root set must be filtered out, got: {text}"
        );
    }

    /// 相对 `path` 里的 `..`（`../outside`）必须在**规范路径**上判定包含性：
    /// 词法前缀（`<root>/../outside/...`）看起来仍以 `<root>` 开头，但解析后
    /// 落在根集之外，任何命中都不得返回。
    #[tokio::test]
    async fn glob_rejects_parent_dir_path_escapes_the_root() {
        let parent = TempDir::new().unwrap();
        let root = parent.path().join("root");
        let outside = parent.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("leak.rs"), "").unwrap();
        fs::write(root.join("inside.rs"), "").unwrap();

        let tool = GlobTool::new(Arc::new(ToolsContext::new(root.clone())));
        let result = tool
            .call(serde_json::json!({"pattern": "*.rs", "path": "../outside"}))
            .await;

        let text = text_result(&result);
        assert!(!result.is_error);
        assert!(
            !text.contains("leak.rs"),
            "`../outside` must not leak out-of-root matches, got: {text}"
        );
        assert_eq!(
            text, "no matches",
            "nothing inside root matches `*.rs` at ../outside"
        );
    }

    /// 根集与 `path` 一侧走符号链接、另一侧走真实路径时不得误拒根内命中。
    #[cfg(unix)]
    #[tokio::test]
    async fn glob_accepts_matches_when_root_is_given_via_symlink() {
        let real = TempDir::new().unwrap();
        fs::write(real.path().join("ok.rs"), "").unwrap();
        let holder = TempDir::new().unwrap();
        let link = holder.path().join("link");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();

        let ctx = Arc::new(ToolsContext::with_roots(vec![link]));
        let tool = GlobTool::new(ctx);
        let result = tool
            .call(serde_json::json!({
                "pattern": "*.rs",
                "path": real.path().to_string_lossy()
            }))
            .await;

        let text = text_result(&result);
        assert!(
            text.contains("ok.rs"),
            "a symlinked root must still contain the real path, got: {text}"
        );
    }

    #[test]
    fn scan_filters_paths_outside_the_roots() {
        let inside = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(inside.path().join("ok.rs"), "").unwrap();
        fs::write(outside.path().join("leak.rs"), "").unwrap();
        let pattern = glob::Pattern::new("*.rs").unwrap();
        let roots = vec![inside.path().to_path_buf()];

        // 以根外目录为 base 扫描:即使命中也不得返回。
        let (leaked, _) = scan(outside.path(), &pattern, &roots, None);
        assert!(
            !leaked.iter().any(|p| p.ends_with("leak.rs")),
            "root-outside hits must be filtered out, got {leaked:?}"
        );

        // 以根内目录为 base:命中保留。
        let (kept, _) = scan(inside.path(), &pattern, &roots, None);
        assert!(
            kept.iter().any(|p| p.ends_with("ok.rs")),
            "root-internal hit must survive, got {kept:?}"
        );
    }

    // ---- read_only_roots 接入 / `~/` 展开 ----

    /// 只读根内的命中必须报**绝对路径**（模型可原样回传给 `read`）；只读根不在
    /// `display_roots`（可写根）里，所以相对化必然失败并退回 `display_path`。
    /// 工作区内的命中仍保持相对路径。
    #[tokio::test]
    async fn glob_matches_read_only_root_and_reports_absolute_path() {
        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        fs::write(primary.path().join("local.md"), "# local").unwrap();
        fs::write(skills.path().join("ref.md"), "# skill ref").unwrap();

        let ctx = Arc::new(
            ToolsContext::with_roots(vec![primary.path().to_path_buf()])
                .with_read_only_roots(vec![skills.path().to_path_buf()]),
        );
        let tool = GlobTool::new(ctx);

        // 传规范路径（macOS 上 TempDir 的 `/var` 是 `/private/var` 的链接），
        // 这样 walker 产出的命中路径与期望的规范绝对路径逐字一致。
        let skills_root = skills.path().canonicalize().unwrap();
        let result = tool
            .call(serde_json::json!({
                "pattern": "*.md",
                "path": skills_root.to_string_lossy(),
            }))
            .await;
        let text = text_result(&result);
        assert!(!result.is_error, "got: {text}");
        let expected_abs = skills_root.join("ref.md").to_string_lossy().to_string();
        assert!(
            text.lines().any(|line| line == expected_abs),
            "read-only-root match must be reported as an absolute path, got: {text}"
        );

        // 工作区内的命中仍是相对路径。
        let workspace = tool.call(serde_json::json!({"pattern": "*.md"})).await;
        let workspace_text = text_result(&workspace);
        assert!(
            workspace_text.lines().any(|line| line == "local.md"),
            "workspace match must stay relative, got: {workspace_text}"
        );
        assert!(
            !workspace_text.contains(&*primary.path().to_string_lossy()),
            "workspace match must not be absolute, got: {workspace_text}"
        );
    }

    /// `~/` 必须先展开：工作区里故意放一个字面 `~` 目录。若 `~/` 未展开，
    /// 相对 pattern 会命中这个字面目录并输出 `~/...`；展开了则 pattern 变成
    /// 绝对路径，指向真实 home 下的不存在目录，结果必为 `no matches`。
    #[tokio::test]
    async fn glob_expands_tilde_in_pattern() {
        let Some(home) = yi_agent_paths::os_home() else {
            return; // 无 HOME 时 `~/` 不展开，这条断言不适用。
        };
        let dir_name = ".yi-agent-tools-tilde-glob-nonexistent";
        assert!(
            !home.join(dir_name).exists(),
            "test home subdir must not exist: {}",
            home.join(dir_name).display()
        );

        let tmp = TempDir::new().unwrap();
        let literal_tilde = tmp.path().join("~").join(dir_name);
        fs::create_dir_all(&literal_tilde).unwrap();
        fs::write(literal_tilde.join("ref.md"), "# literal tilde").unwrap();

        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"pattern": format!("~/{dir_name}/*.md")}))
            .await;

        let text = text_result(&result);
        assert_eq!(
            text, "no matches",
            "`~/` must expand to $HOME, not match a literal `~` dir in the workspace: {text}"
        );
    }
}
