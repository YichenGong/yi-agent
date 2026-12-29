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

const MAX_OUTPUT_ENTRIES: usize = 200;
const MAX_OUTPUT_BYTES: usize = 32 * 1024;
const TRUNCATION_NOTICE: &str =
    "[truncated: narrow path, glob, or pattern; use files_with_matches or count]\n";
const DEADLINE_NOTICE: &str =
    "[scan stopped after 10s: narrow path or glob, some matches were not reached]\n";

pub struct GrepTool {
    ctx: Arc<ToolsContext>,
}

impl GrepTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        Self { ctx }
    }
}

#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    output_mode: Option<OutputMode>,
    #[serde(default)]
    context: Option<usize>,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
enum OutputMode {
    #[default]
    Content,
    FilesWithMatches,
    Count,
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents with regex. Modes: content, files_with_matches, count."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regex pattern" },
                "path": { "type": "string", "description": "File or directory, default root (the session working directory)" },
                "glob": { "type": "string", "description": "Filter files by glob, e.g. *.rs" },
                "output_mode": {
                    "type": "string",
                    "enum": ["content", "files_with_matches", "count"],
                    "default": "content"
                },
                "context": { "type": "integer", "description": "Lines of context around matches, default 0" }
            },
            "required": ["pattern"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: GrepArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolsError::ArgsParse(e).into(),
        };

        let re = match regex::Regex::new(&args.pattern) {
            Ok(r) => r,
            Err(e) => return ToolsError::Regex(e).into(),
        };

        // `~/` 必须先展开：展开后 `~/...` 是绝对路径，走「绝对值按原样解释」
        // 的分支，而不再拼主根。
        let expanded_path = args.path.as_deref().map(crate::fs::path_util::expand_tilde);
        // 绝对路径按原样解释（可落在根集任一根内）；相对路径一律拼**主根**。
        let base = match expanded_path.as_deref() {
            Some(p) if Path::new(p).is_absolute() => PathBuf::from(p),
            Some(p) => self.ctx.root().join(p),
            None => self.ctx.root().to_path_buf(),
        };

        let glob_pattern = match args.glob.as_ref().map(|g| glob::Pattern::new(g)) {
            Some(Ok(p)) => Some(p),
            Some(Err(e)) => return ToolsError::Glob(e).into(),
            None => None,
        };

        let mode = args.output_mode.unwrap_or_default();
        let context = args.context.unwrap_or(0);

        // The walk is synchronous and can touch thousands of files. Running it
        // on a tokio worker would park that thread for the whole scan and slow
        // down every other tool call in the same turn.
        let base_for_scan = base.clone();
        // 扫描过滤（read_roots）：工作区 + 只读根，根外路径一律跳过。
        // 展示（display_roots）：只相对**可写根**报相对路径；只读根内的命中
        // 退回绝对路径，模型才能把该路径原样回传给 `read`。
        let read_roots = self.ctx.read_roots();
        let display_roots = self.ctx.roots().to_vec();
        let glob_for_scan = glob_pattern.clone();

        let joined = tokio::task::spawn_blocking(move || {
            // Design §4.9: the 10 s bound must be taken *and* enforced inside
            // this closure. Taking it before `spawn_blocking` would charge the
            // queueing delay to the scan budget, so a saturated blocking pool
            // could report truncation after less than 10 s of real work. Do not
            // hoist this back out of the closure.
            let deadline = walk::deadline_from_now();
            grep_search(
                &base_for_scan,
                &re,
                glob_for_scan.as_ref(),
                mode,
                context,
                &read_roots,
                &display_roots,
                Some(deadline),
            )
        })
        .await;

        match joined {
            Ok(Ok((output, _timed_out))) => {
                if output.is_empty() {
                    ToolResult::text("no matches")
                } else {
                    ToolResult::text(output)
                }
            }
            Ok(Err(e)) => e.into(),
            Err(e) => ToolResult::error(format!("grep worker failed: {e}")),
        }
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

/// 一次文件读取的解码结果。
enum DecodedContent {
    /// 可搜索文本（UTF-8，或按 UTF-16 BOM 解码后的文本）。
    Text(String),
    /// 二进制（前缀含 NUL 且无 UTF-16 BOM）：静默跳过，不计入编码提示。
    Binary,
    /// 看起来是文本但不是合法 UTF-8（如 GBK）：计入 `skipped_non_utf8`。
    NonUtf8,
}

/// 二进制判定只看文件前缀这么多字节：读到这里没有 NUL 就按文本处理，
/// 不必为一张 10 MB 的 PNG 先把整个文件读进内存再发现它是二进制。
const BINARY_SNIFF_BYTES: usize = 1024;

/// 文件前缀（最多 [`BINARY_SNIFF_BYTES`] 字节）的分类。
enum PrefixKind {
    /// 无 UTF-16 BOM 且含 NUL：图片/编译产物，静默跳过且不读完剩余内容。
    Binary,
    /// 带 UTF-16 BOM，按给定字节序解码（必须先于二进制判定：ASCII 在 UTF-16
    /// 里天然带 NUL）。
    Utf16 { big_endian: bool },
    /// 既不是二进制也不是 UTF-16：按 UTF-8 解码整个文件。
    Other,
}

fn classify_prefix(prefix: &[u8]) -> PrefixKind {
    if prefix.starts_with(&[0xFF, 0xFE]) {
        return PrefixKind::Utf16 { big_endian: false };
    }
    if prefix.starts_with(&[0xFE, 0xFF]) {
        return PrefixKind::Utf16 { big_endian: true };
    }
    if prefix.contains(&0) {
        return PrefixKind::Binary;
    }
    PrefixKind::Other
}

/// 把原始字节解码成可搜索文本。
///
/// 规则：
/// 1. UTF-16LE/BE BOM（`FF FE` / `FE FF`）先解码——PowerShell `>` 重定向的默认
///    产物，其中 ASCII 字符天然带 NUL，必须先于二进制判定。
/// 2. 前缀 1024 字节含 NUL ⇒ 二进制（图片/编译产物），跳过且不算编码问题。
/// 3. 其余按 UTF-8 解码；失败则算非 UTF-8 文本（GBK 等），由调用方汇总提示。
fn decode_for_search(bytes: &[u8]) -> DecodedContent {
    let prefix = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    match classify_prefix(prefix) {
        PrefixKind::Utf16 { big_endian: false } => {
            DecodedContent::Text(decode_utf16(&bytes[2..], u16::from_le_bytes))
        }
        PrefixKind::Utf16 { big_endian: true } => {
            DecodedContent::Text(decode_utf16(&bytes[2..], u16::from_be_bytes))
        }
        PrefixKind::Binary => DecodedContent::Binary,
        PrefixKind::Other => match std::str::from_utf8(bytes) {
            Ok(text) => DecodedContent::Text(text.to_string()),
            Err(_) => DecodedContent::NonUtf8,
        },
    }
}

fn decode_utf16(bytes: &[u8], to_u16: fn([u8; 2]) -> u16) -> String {
    let units: Vec<u16> = (0..bytes.len() / 2)
        .map(|i| to_u16([bytes[2 * i], bytes[2 * i + 1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// 读文件并解码成可搜索内容。
///
/// 二进制文件只读前缀 [`BINARY_SNIFF_BYTES`] 字节就跳过，不把整个产物读进内存；
/// 其余文件才继续读剩余部分再做 UTF-8 / UTF-16 解码。读失败返回 `None`（跳过）。
fn read_for_search(path: &Path) -> Option<DecodedContent> {
    use std::io::Read;

    let mut file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(BINARY_SNIFF_BYTES);
    let mut chunk = [0u8; BINARY_SNIFF_BYTES];
    while bytes.len() < BINARY_SNIFF_BYTES {
        let n = file.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    if matches!(classify_prefix(&bytes), PrefixKind::Binary) {
        return Some(DecodedContent::Binary);
    }
    if file.read_to_end(&mut bytes).is_err() {
        return None;
    }
    Some(decode_for_search(&bytes))
}

/// 非 UTF-8 跳过的提示文本；`skipped == 0` 时为空串（无事发生就不打扰）。
fn non_utf8_notice(skipped: usize) -> String {
    if skipped == 0 {
        return String::new();
    }
    format!(
        "[notice: skipped_non_utf8={skipped} non-UTF-8 file(s) could not be decoded; convert to UTF-8 to search them]\n"
    )
}

/// [`non_utf8_notice`] 的字节上界：计数取 `usize::MAX` 时的长度。
fn non_utf8_notice_max_len() -> usize {
    non_utf8_notice(usize::MAX).len()
}

/// The number of bytes available to rendered entries.
///
/// The reserved tail covers all three notices: entry-count truncation and
/// deadline truncation are independent and can appear together, and the
/// non-UTF-8 skip notice is appended after the loop without any budget check.
/// Reserving fewer than all three lets a full result exceed `MAX_OUTPUT_BYTES`.
fn content_budget() -> usize {
    MAX_OUTPUT_BYTES - TRUNCATION_NOTICE.len() - DEADLINE_NOTICE.len() - non_utf8_notice_max_len()
}

/// Appends one rendered result line only when both context-safety budgets allow it.
fn append_entry(output: &mut String, entry_count: &mut usize, entry: String) -> bool {
    if *entry_count >= MAX_OUTPUT_ENTRIES || output.len() + entry.len() > content_budget() {
        return false;
    }

    output.push_str(&entry);
    *entry_count += 1;
    true
}

// 签名按 brief 固定为 (base, re, glob_filter, mode, context, read_roots,
// display_roots, deadline)；与 `glob.rs::scan` 同口径：read_roots 决定命中
// 过滤，display_roots 决定相对/绝对展示。8 个参数是有意为之，不合并成结构体。
#[allow(clippy::too_many_arguments)]
fn grep_search(
    base: &Path,
    re: &regex::Regex,
    glob_filter: Option<&glob::Pattern>,
    mode: OutputMode,
    context: usize,
    read_roots: &[PathBuf],
    display_roots: &[PathBuf],
    deadline: Option<Instant>,
) -> Result<(String, bool), ToolsError> {
    let mut output = String::new();
    let mut found_any = false;
    let mut entry_count = 0;
    let mut truncated = false;
    let mut skipped_non_utf8 = 0usize;

    // 根包含性必须在**规范路径**上判定：`path` 可以是相对路径（如 `../outside`），
    // 词法前缀会因为 `..` 而看起来落在根内；根集与命中路径也可能一侧走了符号链接
    // （macOS 的 `/var` → `/private/var`）。与 `glob.rs::scan` 同一口径。
    let canonical_read_roots = crate::fs::path_util::canonicalize_roots(read_roots);

    let walked = walk::walk_with_deadline(base, walk::FILES, deadline);
    let timed_out = matches!(walked.truncated, walk::Truncated::Deadline);

    'walk: for path in walked.paths.iter() {
        let path = path.as_path();

        // 根包含性过滤：根集之外（含 symlink 逃逸）的路径一律跳过，绝不读出内容。
        let canonical_path = crate::fs::path_util::canonicalize_for_containment(path);
        if !crate::fs::path_util::contained_in_any(&canonical_path, &canonical_read_roots) {
            continue;
        }

        // Apply glob filter (matches file name).
        if let Some(pat) = glob_filter {
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !pat.matches(file_name) {
                continue;
            }
        }

        let content = match read_for_search(path) {
            Some(DecodedContent::Text(c)) => c,
            Some(DecodedContent::Binary) | None => continue,
            Some(DecodedContent::NonUtf8) => {
                skipped_non_utf8 += 1;
                continue;
            }
        };

        let lines: Vec<&str> = content.lines().collect();
        let mut file_matches: Vec<(usize, &str)> = Vec::new();

        for (i, line) in lines.iter().enumerate() {
            if re.is_match(line) {
                file_matches.push((i, *line));
            }
        }

        if file_matches.is_empty() {
            continue;
        }
        found_any = true;

        // 命中哪个可写根就相对哪个根报，避免副根的匹配被报成主根下的路径；
        // 可写根都不含它时退回绝对路径——只读根内的命中正是这种情况：报绝对
        // 路径，模型才能原样回传给 `read`（相对化后会错拼主根）。
        let rel = crate::context::relative_to_roots(display_roots, path)
            .unwrap_or_else(|| crate::fs::path_util::display_path(path));
        let shown = rel.as_str();

        match mode {
            OutputMode::Content => {
                for (i, line) in &file_matches {
                    if !append_entry(
                        &mut output,
                        &mut entry_count,
                        format!("{}:{}:{}\n", shown, i + 1, line),
                    ) {
                        truncated = true;
                        break 'walk;
                    }
                    if context > 0 {
                        let start = i.saturating_sub(context);
                        let end = (i + context + 1).min(lines.len());
                        for (j, context_line) in lines.iter().enumerate().take(end).skip(start) {
                            if j != *i
                                && !append_entry(
                                    &mut output,
                                    &mut entry_count,
                                    format!("{}-{}:{}\n", shown, j + 1, context_line),
                                )
                            {
                                truncated = true;
                                break 'walk;
                            }
                        }
                    }
                }
            }
            OutputMode::FilesWithMatches => {
                if !append_entry(&mut output, &mut entry_count, format!("{}\n", shown)) {
                    truncated = true;
                    break;
                }
            }
            OutputMode::Count => {
                if !append_entry(
                    &mut output,
                    &mut entry_count,
                    format!("{}:{}\n", shown, file_matches.len()),
                ) {
                    truncated = true;
                    break;
                }
            }
        }
    }

    if truncated {
        output.push_str(TRUNCATION_NOTICE);
    }
    if timed_out {
        output.push_str(DEADLINE_NOTICE);
    }

    // 非 UTF-8 文本文件不得静默丢弃：扫到过就明确告知跳过了多少，
    // 否则用户会把「解码失败」误读为「不存在匹配」。
    let non_utf8 = non_utf8_notice(skipped_non_utf8);

    if !found_any {
        // 即使一条都没找到，只要扫描被 deadline 截断或跳过了非 UTF-8 文件，
        // 也必须说明，否则 "no matches" 会被误读为「确实没有」。
        Ok(if !non_utf8.is_empty() || timed_out {
            let mut notice = String::new();
            if timed_out {
                notice.push_str(DEADLINE_NOTICE);
            }
            notice.push_str(&non_utf8);
            (notice, timed_out)
        } else {
            (String::new(), false)
        })
    } else {
        output.push_str(&non_utf8);
        Ok((output, timed_out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_tool(tmp: &TempDir) -> GrepTool {
        GrepTool::new(Arc::new(ToolsContext::new(tmp.path().to_path_buf())))
    }

    fn setup_sample_tree(tmp: &TempDir) {
        fs::create_dir(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/a.rs"), "fn foo() {}\nfn bar() {}\n").unwrap();
        fs::write(tmp.path().join("src/b.rs"), "fn foo() {}\nfn baz() {}\n").unwrap();
        fs::write(tmp.path().join("README.md"), "# foo\nhello\n").unwrap();
    }

    fn text_result(result: &ToolResult) -> &str {
        match &result.content[0] {
            yi_agent_core::ContentBlock::Text(text) => text,
            _ => panic!("expected a text result"),
        }
    }

    #[tokio::test]
    async fn grep_content_mode() {
        let tmp = TempDir::new().unwrap();
        setup_sample_tree(&tmp);
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"pattern": "fn foo"})).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("src/a.rs:1:fn foo"));
            assert!(s.contains("src/b.rs:1:fn foo"));
        }
    }

    #[tokio::test]
    async fn grep_files_mode() {
        let tmp = TempDir::new().unwrap();
        setup_sample_tree(&tmp);
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({
                "pattern": "fn foo",
                "output_mode": "files_with_matches"
            }))
            .await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("src/a.rs"));
            assert!(s.contains("src/b.rs"));
            assert!(!s.contains("README.md"));
        }
    }

    #[tokio::test]
    async fn grep_count_mode() {
        let tmp = TempDir::new().unwrap();
        setup_sample_tree(&tmp);
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({
                "pattern": "fn foo",
                "output_mode": "count"
            }))
            .await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            // a.rs has 1 match, b.rs has 1 match
            assert!(s.contains("src/a.rs:1"));
            assert!(s.contains("src/b.rs:1"));
        }
    }

    #[tokio::test]
    async fn grep_glob_filter() {
        let tmp = TempDir::new().unwrap();
        setup_sample_tree(&tmp);
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({
                "pattern": "foo",
                "glob": "*.rs"
            }))
            .await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("src/a.rs"));
            assert!(s.contains("src/b.rs"));
            assert!(!s.contains("README.md"));
        }
    }

    #[tokio::test]
    async fn grep_no_matches() {
        let tmp = TempDir::new().unwrap();
        setup_sample_tree(&tmp);
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"pattern": "nonexistent_pattern"}))
            .await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert_eq!(s, "no matches");
        }
    }

    #[tokio::test]
    async fn grep_reports_relative_path_against_the_matching_root() {
        let primary = TempDir::new().unwrap();
        let secondary = TempDir::new().unwrap();
        fs::write(secondary.path().join("sib.rs"), "fn main() {}\n").unwrap();
        let ctx = Arc::new(ToolsContext::with_roots(vec![
            primary.path().to_path_buf(),
            secondary.path().to_path_buf(),
        ]));
        let tool = GrepTool::new(ctx);
        let result = tool
            .call(serde_json::json!({
                "pattern": "fn main",
                "path": secondary.path().to_string_lossy(),
                "output_mode": "files_with_matches",
            }))
            .await;
        assert!(!result.is_error);
        // 必须相对**命中的那个根**（secondary）报路径，而不是绝对路径、
        // 也不是相对主根。等值断言才拦得住"退回旧行为"的回归。
        assert_eq!(text_result(&result), "sib.rs\n");
    }

    #[tokio::test]
    async fn grep_files_mode_truncates_many_matching_files() {
        let tmp = TempDir::new().unwrap();
        for index in 0..201 {
            fs::write(tmp.path().join(format!("match-{index}.txt")), "needle\n").unwrap();
        }
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({
                "pattern": "needle",
                "glob": "*.txt",
                "output_mode": "files_with_matches"
            }))
            .await;

        let text = text_result(&result);
        assert!(text.contains("[truncated:"));
        assert!(text.len() <= MAX_OUTPUT_BYTES);
    }

    #[tokio::test]
    async fn grep_content_mode_truncates_large_matching_output() {
        let tmp = TempDir::new().unwrap();
        let large_line = format!("needle {}", "x".repeat(20_000));
        fs::write(
            tmp.path().join("large.txt"),
            format!("{large_line}\n{large_line}\n"),
        )
        .unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "needle"})).await;

        let text = text_result(&result);
        assert!(text.contains("[truncated:"));
        assert!(text.len() <= MAX_OUTPUT_BYTES);
    }

    #[tokio::test]
    async fn grep_skips_gitignored_build_output() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join(".gitignore"), "target/\n").unwrap();
        fs::create_dir(tmp.path().join("target")).unwrap();
        fs::write(tmp.path().join("target/generated.rs"), "needle\n").unwrap();
        fs::write(tmp.path().join("src.rs"), "needle\n").unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({"pattern": "needle", "output_mode": "files_with_matches"}))
            .await;

        let text = text_result(&result);
        assert!(
            text.contains("src.rs"),
            "the real source file must still match, got: {text}"
        );
        assert!(
            !text.contains("target/generated.rs"),
            "gitignored build output must be skipped, got: {text}"
        );
    }

    #[tokio::test]
    async fn grep_finds_matches_inside_dot_directories() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join(".github/workflows")).unwrap();
        fs::write(
            tmp.path().join(".github/workflows/ci.yml"),
            "run: cargo test\n",
        )
        .unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({"pattern": "cargo test", "output_mode": "files_with_matches"}))
            .await;

        let text = text_result(&result);
        assert!(
            text.contains(".github/workflows/ci.yml"),
            "hidden(false) keeps dot directories searchable, got: {text}"
        );
    }

    #[tokio::test]
    async fn grep_reports_deadline_truncation() {
        let tmp = TempDir::new().unwrap();
        for i in 0..200 {
            fs::write(tmp.path().join(format!("f{i}.txt")), "needle\n").unwrap();
        }
        let tool = make_tool(&tmp);

        // 正常 deadline 下不得 panic、不得误报截断。
        // 真正的「过期 deadline」路径由下面的同步测试精确覆盖。
        let result = tool
            .call(serde_json::json!({"pattern": "needle", "output_mode": "files_with_matches"}))
            .await;
        let text = text_result(&result);
        assert!(!result.is_error);
        assert!(
            !text.contains("[scan stopped after 10s:"),
            "a 200-file walk must finish well inside 10s, got: {text}"
        );
    }

    #[test]
    fn grep_reports_deadline_truncation_with_expired_deadline() {
        let tmp = TempDir::new().unwrap();
        for i in 0..200 {
            fs::write(tmp.path().join(format!("f{i}.txt")), "needle\n").unwrap();
        }
        let re = regex::Regex::new("needle").unwrap();

        let (output, timed_out) = grep_search(
            tmp.path(),
            &re,
            None,
            OutputMode::FilesWithMatches,
            0,
            &[tmp.path().to_path_buf()],
            &[tmp.path().to_path_buf()],
            // `Instant` 由模块顶部的 `use std::time::Instant` 带入；
            // `Duration` 这里用全路径，避免测试模块再加一行 import。
            Some(
                Instant::now()
                    .checked_sub(std::time::Duration::from_secs(1))
                    .expect("clock is at least 1s past boot"),
            ),
        )
        .unwrap();

        assert!(
            timed_out,
            "an expired deadline must be reported to the caller"
        );
        assert!(
            output.contains("[scan stopped after 10s:"),
            "the user must be told the scan was cut short, got: {output}"
        );
    }

    /// 三条提示互相独立、可以同时出现，且同时出现时仍不得越过输出预算。
    ///
    /// 这是纯算术测试，不依赖计时也不依赖贪心填充：预算函数预留的尾部必须
    /// 同时覆盖「条目截断」「deadline 截断」「非 UTF-8 跳过」三条提示——
    /// 前两条在循环结束后无条件追加，最后一条也是循环后追加且没有独立检查。
    ///
    /// 不能靠「过期 deadline + 大量匹配」构造：deadline 在遍历第一项之前就
    /// 过期时 walker 一条路径都不返回，因此根本不产生条目截断（实测确认，
    /// 那样的测试只能覆盖到其中一条提示）。
    #[test]
    fn all_notices_fit_inside_the_output_budget() {
        let budget = content_budget();

        // 一整块内容用满预算，再补上生产代码在循环结束后无条件追加的三条提示。
        let total = budget
            + TRUNCATION_NOTICE.len()
            + DEADLINE_NOTICE.len()
            + non_utf8_notice(usize::MAX).len();

        assert_eq!(
            total, MAX_OUTPUT_BYTES,
            "the reserved tail must cover all three notices exactly, \
             otherwise a full result overflows or wastes budget"
        );
        assert!(
            total <= MAX_OUTPUT_BYTES,
            "content plus all notices must fit in {MAX_OUTPUT_BYTES} bytes, got {total}"
        );
        assert!(
            non_utf8_notice_max_len() >= non_utf8_notice(1).len(),
            "the reserved length must be an upper bound for real skip counts"
        );
    }

    /// 二进制检测只看前缀：NUL 出现在 1024 字节之后不影响「按文本搜索」的判定，
    /// 而前缀里就有 NUL 的文件必须在读完整个文件之前被跳过。
    #[test]
    fn prefix_classification_drives_the_binary_shortcut() {
        assert!(matches!(
            classify_prefix(&[b'a', 0, b'b']),
            PrefixKind::Binary
        ));
        assert!(matches!(
            classify_prefix(&[0xFF, 0xFE, 0, 0]),
            PrefixKind::Utf16 { big_endian: false }
        ));
        assert!(matches!(
            classify_prefix(&[0xFE, 0xFF, 0, 0]),
            PrefixKind::Utf16 { big_endian: true }
        ));
        assert!(matches!(classify_prefix(b"plain text"), PrefixKind::Other));
    }

    /// 带 NUL 的文件在 `read_for_search` 里只读前缀就返回 `Binary`。
    #[test]
    fn read_for_search_skips_binary_after_the_prefix() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("blob.bin");
        let mut bytes = b"needle".to_vec();
        bytes.resize(64 * 1024, b'x');
        bytes[16] = 0;
        fs::write(&path, &bytes).unwrap();

        assert!(matches!(
            read_for_search(&path),
            Some(DecodedContent::Binary)
        ));
    }

    /// 前缀 1024 字节里没有 NUL、后面才出现 NUL 的文件按文本处理（与旧语义一致）。
    #[test]
    fn read_for_search_treats_late_nul_as_text() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("late-nul.txt");
        let mut bytes = vec![b'a'; BINARY_SNIFF_BYTES];
        bytes.extend_from_slice(b"needle\0tail");
        fs::write(&path, &bytes).unwrap();

        assert!(matches!(
            read_for_search(&path),
            Some(DecodedContent::Text(_))
        ));
    }

    // ---- 编码:UTF-16 BOM 可搜 / 非 UTF-8 不静默丢弃 ----

    /// UTF-16LE BOM(`FF FE`)文件:PowerShell `>` 重定向的默认产物。
    /// 必须能按文本搜索,而不是被当成二进制静默跳过。
    #[tokio::test]
    async fn grep_searches_utf16le_bom_files() {
        let tmp = TempDir::new().unwrap();
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "hello needle world\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(tmp.path().join("win.ps1.txt"), bytes).unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({"pattern": "needle", "output_mode": "files_with_matches"}))
            .await;

        let text = text_result(&result);
        assert!(
            text.contains("win.ps1.txt"),
            "UTF-16LE BOM file must be searchable, got: {text:?}"
        );
    }

    #[tokio::test]
    async fn grep_searches_utf16be_bom_files() {
        let tmp = TempDir::new().unwrap();
        let mut bytes = vec![0xFE, 0xFF];
        for unit in "hello needle world\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        fs::write(tmp.path().join("be.txt"), bytes).unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({"pattern": "needle", "output_mode": "files_with_matches"}))
            .await;

        assert!(
            text_result(&result).contains("be.txt"),
            "UTF-16BE BOM file must be searchable, got: {result:?}"
        );
    }

    /// 非 UTF-8(GBK 等)文本文件不得静默丢弃:若扫到过这类文件,结果里要
    /// 明确告知跳过了多少个,否则用户会以为「不存在匹配」。
    #[tokio::test]
    async fn grep_reports_skipped_non_utf8_files() {
        let tmp = TempDir::new().unwrap();
        // "错" 的 GBK 编码字节,不是合法 UTF-8,但也不是二进制(无 NUL)。
        fs::write(tmp.path().join("gbk.txt"), b"\xb4\xed\xce\xf3\n").unwrap();
        fs::write(tmp.path().join("plain.txt"), "needle\n").unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({"pattern": "needle", "output_mode": "files_with_matches"}))
            .await;

        let text = text_result(&result);
        assert!(text.contains("plain.txt"), "got: {text}");
        assert!(
            text.contains("skipped_non_utf8=1"),
            "must report the non-UTF-8 file it skipped, got: {text:?}"
        );
    }

    /// 纯二进制(含 NUL)仍按二进制跳过,不计入 `skipped_non_utf8`——
    /// 那是图片/编译产物,不是编码问题。
    #[tokio::test]
    async fn grep_binary_files_are_not_counted_as_non_utf8() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("blob.bin"), b"needle\x00\xff\xfe").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "needle"})).await;

        let text = text_result(&result);
        assert!(
            !text.contains("skipped_non_utf8"),
            "binary must not be reported as an encoding skip, got: {text:?}"
        );
    }

    /// 干净的 UTF-8 仓库不追加任何编码提示:无事发生就不打扰。
    #[tokio::test]
    async fn grep_does_not_emit_non_utf8_notice_when_all_files_decode() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("ok.txt"), "needle\n").unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"pattern": "needle"})).await;

        let text = text_result(&result);
        assert!(
            !text.contains("skipped_non_utf8"),
            "all-UTF-8 tree must not carry the notice, got: {text:?}"
        );
    }

    // ---- read_only_roots 接入 / 根包含性校验 / `~/` 展开 ----

    /// `grep` 之前不做根包含性校验：传根外目录（绝对或 `../outside`）会直接读出
    /// 根外内容。现在必须一律返回 `no matches` 且不泄漏任何内容。
    #[tokio::test]
    async fn grep_rejects_matches_outside_all_roots() {
        let parent = TempDir::new().unwrap();
        let root = parent.path().join("root");
        let outside = parent.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("leak.txt"), "OUTSIDE_NEEDLE\n").unwrap();

        let tool = GrepTool::new(Arc::new(ToolsContext::new(root)));

        // 绝对路径指向根外目录。
        let abs = tool
            .call(serde_json::json!({
                "pattern": "OUTSIDE_NEEDLE",
                "path": outside.to_string_lossy(),
            }))
            .await;
        assert!(!abs.is_error, "got: {abs:?}");
        assert_eq!(
            text_result(&abs),
            "no matches",
            "an out-of-root absolute `path` must not leak matches"
        );
        assert!(!text_result(&abs).contains("OUTSIDE_NEEDLE"));

        // 绝对路径指向根外**文件**。
        let abs_file = tool
            .call(serde_json::json!({
                "pattern": "OUTSIDE_NEEDLE",
                "path": outside.join("leak.txt").to_string_lossy(),
            }))
            .await;
        assert_eq!(
            text_result(&abs_file),
            "no matches",
            "an out-of-root file `path` must not leak matches"
        );

        // 相对 `../outside` 经词法规范化后落在根外。
        let rel = tool
            .call(serde_json::json!({
                "pattern": "OUTSIDE_NEEDLE",
                "path": "../outside",
            }))
            .await;
        assert!(!rel.is_error, "got: {rel:?}");
        assert_eq!(
            text_result(&rel),
            "no matches",
            "`../outside` must not leak matches"
        );
    }

    /// 只读根内的命中报**绝对路径**（模型可原样回传给 `read`）；只读根内指向
    /// 根外的 symlink 仍被跳过。
    #[cfg(unix)]
    #[tokio::test]
    async fn grep_searches_read_only_root_and_reports_absolute_path() {
        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(skills.path().join("ref.md"), "skill needle\n").unwrap();
        fs::write(
            outside.path().join("secret.txt"),
            "skill needle in secret\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            skills.path().join("escape.txt"),
        )
        .unwrap();

        let ctx = Arc::new(
            ToolsContext::with_roots(vec![primary.path().to_path_buf()])
                .with_read_only_roots(vec![skills.path().to_path_buf()]),
        );
        let tool = GrepTool::new(ctx);

        // 传规范路径，使 walker 命中路径与期望的规范绝对路径逐字一致。
        let skills_root = skills.path().canonicalize().unwrap();
        let result = tool
            .call(serde_json::json!({
                "pattern": "skill needle",
                "path": skills_root.to_string_lossy(),
                "output_mode": "files_with_matches",
            }))
            .await;
        let text = text_result(&result);
        assert!(!result.is_error, "got: {text}");
        let expected = format!("{}\n", skills_root.join("ref.md").to_string_lossy());
        assert_eq!(
            text, expected,
            "read-only-root hit must be shown as its absolute path; escaping symlink must be skipped"
        );
        assert!(
            !text.contains("escape.txt") && !text.contains("secret.txt"),
            "symlink escape must not leak, got: {text}"
        );
    }

    /// `~/` 必须先展开：工作区里故意放一个字面 `~` 目录。若 `~/` 未展开，
    /// `path` 会指向工作区里的字面目录并搜出匹配；展开了则指向真实 home 下的
    /// 不存在目录，结果必为 `no matches`。
    #[tokio::test]
    async fn grep_expands_tilde_in_path() {
        let Some(home) = yi_agent_paths::os_home() else {
            return; // 无 HOME 时 `~/` 不展开，这条断言不适用。
        };
        let dir_name = ".yi-agent-tools-tilde-grep-nonexistent";
        assert!(
            !home.join(dir_name).exists(),
            "test home subdir must not exist: {}",
            home.join(dir_name).display()
        );

        let tmp = TempDir::new().unwrap();
        let literal_tilde = tmp.path().join("~").join(dir_name);
        fs::create_dir_all(&literal_tilde).unwrap();
        fs::write(literal_tilde.join("needle.txt"), "TILDE_NEEDLE\n").unwrap();

        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({
                "pattern": "TILDE_NEEDLE",
                "path": format!("~/{dir_name}"),
            }))
            .await;

        let text = text_result(&result);
        assert_eq!(
            text, "no matches",
            "`~/` must expand to $HOME, not search a literal `~` dir in the workspace: {text}"
        );
    }
}
