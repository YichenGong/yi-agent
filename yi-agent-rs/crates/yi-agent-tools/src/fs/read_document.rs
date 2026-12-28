//! `read_document`: 读取工作区内的文档（PDF / DOCX / HTML / 纯文本）。
//!
//! 两条实测结论约束实现（见 `docs/research/2026-10-07-pdf-text-extraction-spike.md`）：
//!
//! 1. **中文 PDF 必须修字符**。生产工具把字形映到 Unicode 部首码位（如 `⻓` U+2ED3
//!    而非 `长` U+957F），裸抽取器原样还原，`contains("收入构成")` 会系统性失效。
//!    修复需 **NFKC + UCD `EquivalentUnifiedIdeograph` 映射**两步：NFKC 只折叠康熙
//!    部首区（U+2F00–U+2FDF），不折叠 CJK 部首补充区（U+2E80–U+2EFF）。
//! 2. **空抽取必须显式识别**。扫描件（无文本层）抽取不报错、只返回空串，绝不能把
//!    空串交给 agent。

use crate::context::ToolsContext;
use crate::error::ToolsError;
use crate::fs::path_util::resolve_and_check_roots;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

/// 文档文件大小上限（与附件上限无关，防止工具读到超大文件）。
const MAX_DOCUMENT_BYTES: u64 = 50 * 1024 * 1024;

/// UCD 等价表：部首码位 -> 统一汉字。spike 证明必需（见模块文档）。
const EQUIV_TABLE: &str = include_str!("unicode/EquivalentUnifiedIdeograph.txt");

/// 返回正文的字符上限，超出则截断并说明。
const DEFAULT_MAX_CHARS: usize = 100_000;
const MAX_CHARS_ENV: &str = "YI_AGENT_READ_DOCUMENT_MAX_CHARS";

/// 单次文档读取与解析的默认超时（秒）。
const DEFAULT_EXTRACT_TIMEOUT_SECS: u64 = 60;
const TIMEOUT_SECS_ENV: &str = "YI_AGENT_READ_DOCUMENT_TIMEOUT_SECS";

pub struct ReadDocumentTool {
    ctx: Arc<ToolsContext>,
    max_chars: usize,
    timeout: std::time::Duration,
}

impl ReadDocumentTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        Self {
            ctx,
            max_chars: resolve_max_chars(),
            timeout: resolve_extract_timeout(),
        }
    }

    pub fn with_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

fn parse_timeout_secs(raw: Option<&str>) -> std::time::Duration {
    let secs = raw
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_EXTRACT_TIMEOUT_SECS);
    std::time::Duration::from_secs(secs)
}

fn resolve_extract_timeout() -> std::time::Duration {
    let raw = std::env::var(TIMEOUT_SECS_ENV).ok();
    parse_timeout_secs(raw.as_deref())
}

fn resolve_max_chars() -> usize {
    match std::env::var(MAX_CHARS_ENV) {
        Ok(raw) => raw
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_MAX_CHARS),
        Err(_) => DEFAULT_MAX_CHARS,
    }
}

/// 解析一个十六进制码位（UCD 表里的 token）。
fn parse_hex(token: &str) -> Option<u32> {
    u32::from_str_radix(token.trim(), 16).ok()
}

/// 解析 UCD `EquivalentUnifiedIdeograph.txt` 的行：`SRC ; DST  # comment`，源码位可为
/// 区间形式 `SRC..SRC2`。
///
/// **区间行必须展开**：表里有 5 条（`2E8C..2E8D ; 5C0F` 等），
/// `u32::from_str_radix("2E8C..2E8D", 16)` 是 `Err`，只处理单码位形式会静默丢弃整段
/// 映射；而这些码位 NFKC 并不折叠（各自 fold 到自身），缺陷会原样进入 agent 输出，
/// 与 `⻓` U+2ED3 属同一类问题。
fn equivalence_table() -> &'static HashMap<char, char> {
    use std::sync::OnceLock;
    static TABLE: OnceLock<HashMap<char, char>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut m = HashMap::new();
        for line in EQUIV_TABLE.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let main = line.split('#').next().unwrap_or("");
            let mut parts = main.split(';').map(str::trim);
            let (Some(src), Some(dst)) = (parts.next(), parts.next()) else {
                continue;
            };
            let Some(dst) = parse_hex(dst).and_then(char::from_u32) else {
                continue;
            };
            match src.split_once("..") {
                // 区间行：`src` 到 `src2` 的每个码位都映射到同一个目标码位。
                Some((a, b)) => {
                    let (Some(a), Some(b)) = (parse_hex(a), parse_hex(b)) else {
                        continue;
                    };
                    for code in a..=b {
                        if let Some(src) = char::from_u32(code) {
                            m.insert(src, dst);
                        }
                    }
                }
                None => {
                    if let Some(src) = parse_hex(src).and_then(char::from_u32) {
                        m.insert(src, dst);
                    }
                }
            }
        }
        m
    })
}

/// NFKC 之后再映射部首码位。
///
/// **两步都要**：NFKC 只折叠康熙部首区（U+2F00–U+2FDF），不折叠 CJK 部首补充区
/// （U+2E80–U+2EFF，`⻓` U+2ED3 / `⻚` U+2EDA / `⻛` U+2EDB 都在这里）。spike
/// 实测：只用 NFKC 残留 5 个字符，两者合用后归零。
pub(crate) fn repair_cjk(text: &str) -> String {
    let table = equivalence_table();
    text.nfkc().map(|c| *table.get(&c).unwrap_or(&c)).collect()
}

#[derive(Deserialize)]
struct Args {
    path: String,
    /// `"3"` 或 `"1-5"`；仅 PDF 有效。
    #[serde(default)]
    pages: Option<String>,
    /// 工作表名称；仅电子表格有效。
    #[serde(default)]
    sheet: Option<String>,
    /// `"1-100"` 或 `"50"`；仅电子表格有效。
    #[serde(default)]
    rows: Option<String>,
}

/// 解析 `pages` 参数（1-based，闭区间）。非法值返回 `None`。
fn parse_pages(spec: &str) -> Option<(u32, u32)> {
    let spec = spec.trim();
    if let Some((a, b)) = spec.split_once('-') {
        let a = a.trim().parse::<u32>().ok()?;
        let b = b.trim().parse::<u32>().ok()?;
        if a >= 1 && b >= a {
            return Some((a, b));
        }
        return None;
    }
    let n = spec.parse::<u32>().ok()?;
    if n >= 1 { Some((n, n)) } else { None }
}

/// 抽取 PDF 文本层。返回 `(正文, 是否抽到任何非空白文本)`。
///
/// 单页切片走 `lopdf`：`pdf-extract` 没有按页 API（spike §2.4）。
fn extract_pdf(bytes: &[u8], pages: Option<(u32, u32)>) -> Result<(String, bool), ToolsError> {
    let doc = lopdf::Document::load_mem(bytes)
        .map_err(|e| ToolsError::DocumentParse(format!("pdf load failed: {e}")))?;
    let page_count = doc.get_pages().len() as u32;
    if page_count == 0 {
        return Ok((String::new(), false));
    }
    let (from, to) = pages.unwrap_or((1, page_count));
    if from > page_count {
        return Err(ToolsError::DocumentParse(format!(
            "pdf has {page_count} page(s); page {from} does not exist"
        )));
    }

    let mut out = String::new();
    let mut any_text = false;
    for n in from..=to.min(page_count) {
        let page_bytes = single_page_pdf(&doc, n)?;
        let text = catch_pdf_extract_panic(n, || pdf_extract::extract_text_from_mem(&page_bytes))?;
        let text = repair_cjk(&text);
        if !text.trim().is_empty() {
            any_text = true;
        }
        out.push_str(&format!("\n--- page {n} ---\n"));
        out.push_str(text.trim_end());
        out.push('\n');
    }
    Ok((out, any_text))
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

fn catch_pdf_extract_panic<F>(page_num: u32, f: F) -> Result<String, ToolsError>
where
    F: FnOnce() -> Result<String, pdf_extract::OutputError>,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(e)) => Err(ToolsError::DocumentParse(format!(
            "pdf extract failed: {e}"
        ))),
        Err(payload) => Err(ToolsError::DocumentParse(format!(
            "pdf extract panicked on page {page_num}: {}",
            panic_payload_message(&*payload)
        ))),
    }
}

/// 复制全部对象 + 新建单页 Catalog/Pages，得到只含第 `n` 页的 PDF。
fn single_page_pdf(doc: &lopdf::Document, n: u32) -> Result<Vec<u8>, ToolsError> {
    use lopdf::{Object, dictionary};
    let page_id = *doc
        .get_pages()
        .get(&n)
        .ok_or_else(|| ToolsError::DocumentParse(format!("pdf has no page {n}")))?;

    let mut out = lopdf::Document::with_version("1.5");
    for (id, obj) in doc.objects.iter() {
        out.objects.insert(*id, obj.clone());
    }
    let max_id = doc.objects.keys().map(|(num, _)| *num).max().unwrap_or(0);
    let pages_id = (max_id + 1, 0u16);
    let catalog_id = (max_id + 2, 0u16);
    out.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }),
    );
    out.objects.insert(
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
        }),
    );
    // PDF 1.5 下 `save_to` 会在 `max_id + 1` 处写 XRef Stream；`with_version("1.5")`
    // 的 `max_id` 是 0，不回填就会覆写已有对象（例如 `1 0 obj` 的 `/Font` 字典）。
    out.max_id = catalog_id.0;
    out.trailer.set("Root", Object::Reference(catalog_id));
    let mut buf = Vec::new();
    out.save_to(&mut buf)
        .map_err(|e| ToolsError::DocumentParse(format!("pdf save failed: {e}")))?;
    Ok(buf)
}

/// DOCX -> markdown。标题走 `<w:pStyle w:val="Heading1">`，表格输出 markdown 表。
///
/// **两个实测陷阱**（spike §4）：
/// 1. `<w:pStyle .../>` 是自闭合标签，quick-xml 发 `Event::Empty` 而非
///    `Start`；只接 `Start` 会静默丢掉全部标题层级。
/// 2. quick-xml 0.38 用 `BytesText::xml_content()`，`unescape()` 已移除。
fn extract_docx(bytes: &[u8]) -> Result<String, ToolsError> {
    use quick_xml::Reader;
    use quick_xml::events::Event;
    use std::io::Read;

    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| ToolsError::DocumentParse(format!("docx zip failed: {e}")))?;
    let mut xml = String::new();
    zip.by_name("word/document.xml")
        .map_err(|e| ToolsError::DocumentParse(format!("docx missing document.xml: {e}")))?
        .read_to_string(&mut xml)
        .map_err(|e| ToolsError::DocumentParse(format!("docx xml read failed: {e}")))?;

    fn style_val(e: &quick_xml::events::BytesStart) -> Option<String> {
        e.attributes().flatten().find_map(|a| {
            (a.key.as_ref() == b"w:val").then(|| String::from_utf8_lossy(&a.value).into_owned())
        })
    }

    fn heading_level(style: &str) -> Option<usize> {
        if !style.to_ascii_lowercase().contains("heading") {
            return None;
        }
        let digits: String = style
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        digits.parse::<usize>().ok().filter(|n| *n > 0)
    }

    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);
    let mut out = String::new();
    let (mut in_text, mut in_cell) = (false, false);
    let (mut run, mut para) = (String::new(), String::new());
    let mut para_style: Option<String> = None;
    let (mut cells, mut cell) = (Vec::<String>::new(), String::new());
    let mut table_row = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"w:p" => {
                    para.clear();
                    para_style = None;
                }
                b"w:pStyle" => para_style = style_val(&e),
                b"w:t" => {
                    in_text = true;
                    run.clear();
                }
                b"w:tbl" => table_row = 0,
                b"w:tr" => cells.clear(),
                b"w:tc" => {
                    in_cell = true;
                    cell.clear();
                }
                _ => {}
            },
            // 自闭合标签（`<w:pStyle .../>`）走这里，不能漏。
            Ok(Event::Empty(e)) if e.name().as_ref() == b"w:pStyle" => {
                para_style = style_val(&e);
            }
            Ok(Event::Text(t)) if in_text => {
                run.push_str(&t.xml_content().unwrap_or_default());
            }
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"w:t" => {
                    in_text = false;
                    para.push_str(&run);
                    if in_cell {
                        cell.push_str(&run);
                    }
                }
                b"w:p" => {
                    if !in_cell {
                        let line = para.trim();
                        if !line.is_empty() {
                            match para_style.as_deref().and_then(heading_level) {
                                Some(level) => {
                                    out.push_str(&"#".repeat(level.min(6)));
                                    out.push(' ');
                                    out.push_str(line);
                                }
                                None => out.push_str(line),
                            }
                            out.push_str("\n\n");
                        }
                    }
                }
                b"w:tc" => {
                    in_cell = false;
                    cells.push(std::mem::take(&mut cell).trim().to_string());
                }
                b"w:tr" => {
                    if !cells.is_empty() {
                        out.push_str("| ");
                        out.push_str(&cells.join(" | "));
                        out.push_str(" |\n");
                        if table_row == 0 {
                            out.push('|');
                            for _ in &cells {
                                out.push_str(" --- |");
                            }
                            out.push('\n');
                        }
                        table_row += 1;
                    }
                    cells.clear();
                }
                b"w:tbl" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(ToolsError::DocumentParse(format!("docx xml failed: {e}"))),
            _ => {}
        }
    }
    Ok(out)
}

#[async_trait]
impl Tool for ReadDocumentTool {
    fn name(&self) -> &str {
        "read_document"
    }

    fn description(&self) -> &str {
        "Read a document in the workspace and return its text: PDF (text layer \
         only), DOCX (headings and tables kept as markdown), HTML, spreadsheets \
         (.xlsx, .xls, .xlsm, .xlsb, .ods), or plain text. `pages` (e.g. \"3\" or \
         \"1-5\") selects PDF pages. For spreadsheets, `sheet` picks a worksheet \
         by name, `rows` (e.g. \"50\" or \"1-100\") selects a 1-based row range, \
         and by default only the first 200 rows per sheet are shown as a Markdown \
         preview. Formulas return their cached values; formulas are not \
         recalculated. Scanned PDFs without a text layer are reported as such \
         instead of returning empty text."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Relative or absolute path to a document within root" },
                "pages": { "type": "string", "description": "PDF pages to read, e.g. \"3\" or \"1-5\". Omit for all pages." },
                "sheet": { "type": "string", "description": "Worksheet name to read; spreadsheets only. Omit to preview every sheet." },
                "rows": { "type": "string", "description": "Spreadsheet rows to read (1-based), e.g. \"50\" or \"1-100\". Omit for the first 200 rows per sheet." }
            },
            "required": ["path"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: Args = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolsError::ArgsParse(e).into(),
        };
        let read_roots = self.ctx.read_roots();
        let resolved = match resolve_and_check_roots(&read_roots, &args.path) {
            Ok(p) => p,
            Err(e) => return e.into(),
        };
        let pages = match args.pages.as_deref() {
            Some(spec) => match parse_pages(spec) {
                Some(r) => Some(r),
                None => {
                    return ToolResult::error(format!(
                        "invalid pages spec {spec:?}: use \"3\" or \"1-5\""
                    ));
                }
            },
            None => None,
        };
        let rows = match args.rows.as_deref() {
            Some(spec) => match parse_pages(spec) {
                Some(r) => Some(r),
                None => {
                    return ToolResult::error(format!(
                        "invalid rows spec {spec:?}: use \"50\" or \"1-100\""
                    ));
                }
            },
            None => None,
        };

        match self
            .extract(&resolved, pages, args.sheet.as_deref(), rows)
            .await
        {
            Ok(text) => ToolResult::text(text),
            Err(e) => e.into(),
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

impl ReadDocumentTool {
    async fn extract(
        &self,
        path: &Path,
        pages: Option<(u32, u32)>,
        sheet: Option<&str>,
        rows: Option<(u32, u32)>,
    ) -> Result<String, ToolsError> {
        let path = path.to_path_buf();
        let sheet = sheet.map(str::to_owned);
        let max_chars = self.max_chars;
        run_blocking_with_timeout(self.timeout, move || {
            extract_sync(&path, pages, sheet.as_deref(), rows, max_chars)
        })
        .await
    }
}

async fn run_blocking_with_timeout<F>(
    timeout: std::time::Duration,
    work: F,
) -> Result<String, ToolsError>
where
    F: FnOnce() -> Result<String, ToolsError> + Send + 'static,
{
    let handle = tokio::task::spawn_blocking(work);
    match tokio::time::timeout(timeout, handle).await {
        Ok(Ok(res)) => res,
        Ok(Err(join_err)) => Err(ToolsError::DocumentParse(format!(
            "document parse task failed: {join_err}"
        ))),
        Err(_elapsed) => Err(ToolsError::DocumentTimeout {
            seconds: timeout.as_secs().max(1),
        }),
    }
}

fn extract_sync(
    path: &Path,
    pages: Option<(u32, u32)>,
    sheet: Option<&str>,
    rows: Option<(u32, u32)>,
    max_chars: usize,
) -> Result<String, ToolsError> {
    let size = std::fs::metadata(path).map_err(ToolsError::Io)?.len();
    if size > MAX_DOCUMENT_BYTES {
        return Err(ToolsError::DocumentTooLarge {
            size,
            max: MAX_DOCUMENT_BYTES,
        });
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = read_bounded(path, MAX_DOCUMENT_BYTES as usize)?;
    read_document_body(
        &bytes,
        &path.display().to_string(),
        &ext,
        pages,
        sheet,
        rows,
        max_chars,
    )
}

/// Read at most `limit` bytes, failing when the file is larger.
///
/// The `take(limit + 1)` shape is what makes this a check of the *actual* bytes
/// rather than of a `metadata` length that can change between the two calls
/// (spec §5.4: "不能仅信预先 metadata").
pub fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, ToolsError> {
    use std::io::Read;

    let file = std::fs::File::open(path).map_err(ToolsError::Io)?;
    let mut buffer = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut buffer)
        .map_err(ToolsError::Io)?;
    if buffer.len() > limit {
        return Err(ToolsError::DocumentTooLarge {
            size: buffer.len() as u64,
            max: limit as u64,
        });
    }
    Ok(buffer)
}

/// Shared core: parse and format, with `pages` and `rows` already validated.
fn read_document_body(
    bytes: &[u8],
    display_name: &str,
    ext: &str,
    pages: Option<(u32, u32)>,
    sheet: Option<&str>,
    rows: Option<(u32, u32)>,
    max_chars: usize,
) -> Result<String, ToolsError> {
    let (text, any_text) = match ext {
        "pdf" => extract_pdf(bytes, pages)?,
        "docx" => (extract_docx(bytes)?, true),
        "html" | "htm" => {
            let raw = String::from_utf8_lossy(bytes);
            (html2md::parse_html(&raw), true)
        }
        "xlsx" | "xls" | "xlsm" | "xlsb" | "ods" => (
            crate::fs::spreadsheet::extract_spreadsheet(bytes, sheet, rows)?,
            true,
        ),
        _ => {
            let raw = String::from_utf8(bytes.to_vec()).map_err(|_| {
                ToolsError::DocumentParse(format!(
                    "{display_name} is not a UTF-8 text document; supported: pdf, docx, html, xlsx, xls, xlsm, xlsb, ods, txt, md, csv"
                ))
            })?;
            (raw, true)
        }
    };

    if !any_text {
        return Ok(format!(
            "read {display_name}: no text layer found (无文本层，疑似扫描件); \
             PDF rendering/OCR is not supported"
        ));
    }

    let mut body = text;
    let total = body.chars().count();
    if total > max_chars {
        body = body.chars().take(max_chars).collect();
        body.push_str(&format!(
            "\n[truncated: showed {max_chars} of {total} chars; narrow with `pages` or read a smaller range]"
        ));
    }
    Ok(format!("read {display_name} ({total} chars)\n{body}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn tool(tmp: &TempDir) -> ReadDocumentTool {
        ReadDocumentTool::new(Arc::new(ToolsContext::new(tmp.path().to_path_buf())))
    }

    /// fixture 目录：优先用 `YI_FIXTURE_DIR` 覆盖，否则回退到仓库内的默认位置。
    ///
    /// 环境变量是为 `cargo-mutants` 准备的：它只把 crate 树复制到
    /// `target/mutants/<name>/` 再编译，而默认路径里的 `../../../docs` 会穿出
    /// crate 目录，在复制树里必定 NotFound。变异测试时注入绝对路径即可。
    /// 文档样例目录。
    ///
    /// 默认是仓库内路径。`cargo-mutants` 会把源码树复制到
    /// `target/mutants/<name>/` 且不带仓库根的 `docs/`，那里默认路径不存在，
    /// 因此允许 `YI_FIXTURE_DIR` 覆盖（`just mutants` 传入绝对路径）。
    ///
    /// 覆盖值指向不存在的目录时**回退到默认路径**而不是直接用它：
    /// 复制树里某个测试设置了但在别的 crate 目录下解析出的相对路径可能失效，
    /// 静默变成「7 个测试因找不到样例而失败」比回退更难排查（实测过）。
    fn fixture_dir() -> std::path::PathBuf {
        let default = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/research/fixtures/2026-10-07-document-samples");
        match std::env::var_os("YI_FIXTURE_DIR") {
            Some(dir) if std::path::Path::new(&dir).is_dir() => std::path::PathBuf::from(dir),
            _ => default,
        }
    }

    fn fixture(name: &str) -> std::path::PathBuf {
        fixture_dir().join(name)
    }

    #[test]
    fn repair_folds_radical_codepoints_and_expands_ucd_ranges_to_han() {
        // 这三个码位来自 spike 实测：PDF 的 ToUnicode CMap 把字形映到部首区。
        assert_eq!(repair_cjk("增⻓"), "增长"); // U+2ED3 -> U+957F
        assert_eq!(repair_cjk("第⼆⻚"), "第二页"); // U+2F02/U+2EDA -> U+4E8C/U+9875
        assert_eq!(repair_cjk("⻛险"), "风险"); // U+2EDB -> U+98CE
        assert_eq!(repair_cjk("季度经营分析报告"), "季度经营分析报告");
        // UCD 表的区间行（`SRC..SRC2 ; DST`）必须展开成逐个码位；这些码位 NFKC 不折叠，
        // 漏掉就会原样进入 agent 输出（与 `⻓` U+2ED3 同一缺陷类）。
        // 下面是 5 条区间行各自的端点。
        assert_eq!(repair_cjk("\u{2E8C}"), "\u{5C0F}"); // 2E8C..2E8D ; 5C0F
        assert_eq!(repair_cjk("\u{2E8D}"), "\u{5C0F}");
        assert_eq!(repair_cjk("\u{2EA4}"), "\u{722B}"); // 2EA4..2EA5 ; 722B
        assert_eq!(repair_cjk("\u{2EA5}"), "\u{722B}");
        assert_eq!(repair_cjk("\u{2EBE}"), "\u{8279}"); // 2EBE..2EC0 ; 8279
        assert_eq!(repair_cjk("\u{2EC0}"), "\u{8279}");
        assert_eq!(repair_cjk("\u{2ECC}"), "\u{8FB6}"); // 2ECC..2ECE ; 8FB6
        assert_eq!(repair_cjk("\u{2ECE}"), "\u{8FB6}");
        assert_eq!(repair_cjk("\u{31D2}"), "\u{4E3F}"); // 31D2..31D3 ; 4E3F
        assert_eq!(repair_cjk("\u{31D3}"), "\u{4E3F}");
    }

    #[test]
    fn parses_page_specs() {
        assert_eq!(parse_pages("3"), Some((3, 3)));
        assert_eq!(parse_pages("1-5"), Some((1, 5)));
        assert_eq!(parse_pages(" 2 "), Some((2, 2)));
        // 非法：0、倒序、空、非数字。
        assert_eq!(parse_pages("0"), None);
        assert_eq!(parse_pages("5-1"), None);
        assert_eq!(parse_pages(""), None);
        assert_eq!(parse_pages("abc"), None);
    }

    #[tokio::test]
    async fn reads_a_pdf_and_reports_missing_text_layer() {
        let tmp = TempDir::new().unwrap();
        // 纯图 PDF（无字体、无文本层）——必须在 fixtures 里，避免测试依赖网络。
        let bytes = std::fs::read(fixture("scanned.pdf")).unwrap();
        std::fs::write(tmp.path().join("scanned.pdf"), &bytes).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "scanned.pdf" }))
            .await;
        let text = format!("{result:?}");
        assert!(
            text.contains("扫描") || text.contains("文本层"),
            "empty text layer must be reported, got: {text}"
        );
    }

    #[tokio::test]
    async fn reads_a_chinese_pdf_with_fixed_characters() {
        let tmp = TempDir::new().unwrap();
        std::fs::copy(fixture("cn-report.pdf"), tmp.path().join("cn-report.pdf")).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "cn-report.pdf" }))
            .await;
        let text = format!("{result:?}");
        assert!(text.contains("收入构成"), "missing 收入构成: {text}");
        assert!(text.contains("3280"), "missing table cell: {text}");
    }

    #[tokio::test]
    async fn pages_selects_only_that_page() {
        let tmp = TempDir::new().unwrap();
        std::fs::copy(fixture("cn-report.pdf"), tmp.path().join("cn-report.pdf")).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "cn-report.pdf", "pages": "2" }))
            .await;
        let text = format!("{result:?}");
        assert!(text.contains("风险提示"), "page 2 content missing: {text}");
        assert!(!text.contains("收入构成"), "page 1 content leaked: {text}");
    }

    #[tokio::test]
    async fn rejects_out_of_range_and_invalid_pages_specs() {
        let tmp = TempDir::new().unwrap();
        std::fs::copy(fixture("cn-report.pdf"), tmp.path().join("cn-report.pdf")).unwrap();

        // 越界页必须报错，不能伪装成「扫描件」。
        let beyond = tool(&tmp)
            .call(serde_json::json!({ "path": "cn-report.pdf", "pages": "99" }))
            .await;
        let beyond_text = format!("{beyond:?}");
        assert!(
            beyond_text.contains("does not exist"),
            "out-of-range page: got: {beyond_text}"
        );
        assert!(
            !beyond_text.contains("扫描"),
            "out-of-range page must not look like a scan: {beyond_text}"
        );

        let invalid = tool(&tmp)
            .call(serde_json::json!({ "path": "cn-report.pdf", "pages": "9-2" }))
            .await;
        let invalid_text = format!("{invalid:?}");
        assert!(
            invalid_text.contains("invalid pages spec"),
            "invalid pages spec: got: {invalid_text}"
        );
    }

    #[tokio::test]
    async fn truncates_long_documents_and_says_so() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("long.txt"), "甲".repeat(50)).unwrap();
        let tool = ReadDocumentTool {
            ctx: Arc::new(ToolsContext::new(tmp.path().to_path_buf())),
            max_chars: 10,
            timeout: std::time::Duration::from_secs(60),
        };

        let result = tool.call(serde_json::json!({ "path": "long.txt" })).await;
        let text = format!("{result:?}");
        assert!(text.contains("truncated"), "got: {text}");
        assert!(text.contains("showed 10 of 50"), "got: {text}");
    }

    #[tokio::test]
    async fn rejects_a_path_outside_root() {
        let tmp = TempDir::new().unwrap();
        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "/etc/passwd" }))
            .await;
        let text = format!("{result:?}");
        assert!(text.contains("escapes root"), "got: {text}");
    }

    #[tokio::test]
    async fn read_document_allows_file_inside_read_only_root_but_rejects_escape() {
        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        std::fs::write(skills.path().join("ref.md"), "# 技能参考\n正文内容\n").unwrap();
        std::fs::write(outside.path().join("secret.txt"), "TOP_SECRET_MARKER\n").unwrap();

        let tool = ReadDocumentTool::new(Arc::new(
            ToolsContext::with_roots(vec![primary.path().to_path_buf()])
                .with_read_only_roots(vec![skills.path().to_path_buf()]),
        ));

        let ok = tool
            .call(serde_json::json!({ "path": skills.path().join("ref.md").to_string_lossy() }))
            .await;
        let ok_text = format!("{ok:?}");
        assert!(
            !ok.is_error,
            "read_document must allow files inside read_only_roots: {ok_text}"
        );
        assert!(ok_text.contains("正文内容"), "got: {ok_text}");

        let escaped = tool
            .call(
                serde_json::json!({ "path": outside.path().join("secret.txt").to_string_lossy() }),
            )
            .await;
        assert!(
            escaped.is_error,
            "read_document must reject paths outside all roots: {escaped:?}"
        );
        let escaped_text = format!("{escaped:?}");
        assert!(escaped_text.contains("escapes root"), "got: {escaped_text}");
        assert!(!escaped_text.contains("TOP_SECRET_MARKER"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_document_rejects_symlink_inside_read_only_root_pointing_outside() {
        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "TOP_SECRET_MARKER\n").unwrap();
        let link = skills.path().join("escape.txt");
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), &link).unwrap();

        let tool = ReadDocumentTool::new(Arc::new(
            ToolsContext::with_roots(vec![primary.path().to_path_buf()])
                .with_read_only_roots(vec![skills.path().to_path_buf()]),
        ));
        let result = tool
            .call(serde_json::json!({ "path": link.to_string_lossy() }))
            .await;
        let text = format!("{result:?}");
        assert!(result.is_error, "escaping symlink must be rejected: {text}");
        assert!(text.contains("escapes root"), "got: {text}");
        assert!(!text.contains("TOP_SECRET_MARKER"), "got: {text}");
    }

    /// spike §4 陷阱 1 + 2 的回归测试：自闭合 `<w:pStyle .../>` 必须产出标题层级。
    #[tokio::test]
    async fn reads_docx_keeping_headings_and_tables() {
        let tmp = TempDir::new().unwrap();
        std::fs::copy(fixture("cn-report.docx"), tmp.path().join("cn-report.docx")).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "cn-report.docx" }))
            .await;
        let text = format!("{result:?}");
        assert!(text.contains("# 季度经营分析报告"), "h1 lost: {text}");
        assert!(text.contains("## 一、收入构成"), "h2 lost: {text}");
        assert!(
            text.contains("| 地区 | 收入（万元） | 同比增长 |"),
            "table header lost: {text}"
        );
        assert!(
            text.contains("| --- | --- | --- |"),
            "table rule lost: {text}"
        );
        assert!(
            text.contains("| 华东 | 3280 | 15.2% |"),
            "table row lost: {text}"
        );
    }

    #[tokio::test]
    async fn reads_html_as_markdown() {
        let tmp = TempDir::new().unwrap();
        std::fs::copy(fixture("report.html"), tmp.path().join("report.html")).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "report.html" }))
            .await;
        let text = format!("{result:?}");
        assert!(text.contains("收入构成"), "html body missing: {text}");
    }

    #[tokio::test]
    async fn reads_plain_text() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("note.md"), "# 标题\n正文").unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "note.md" }))
            .await;
        assert!(
            matches!(&result.content[0], yi_agent_core::ContentBlock::Text(t) if t.contains("正文"))
        );
        assert!(!result.is_error);
    }

    #[tokio::test]
    async fn reports_non_utf8_text_document() {
        let tmp = TempDir::new().unwrap();
        // 0xFF 不在合法 UTF-8 中；无扩展名路径走纯文本分支。
        std::fs::write(tmp.path().join("blob.txt"), [0xff, 0xfe, 0x00]).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "blob.txt" }))
            .await;
        let text = format!("{result:?}");
        assert!(text.contains("not a UTF-8 text document"), "got: {text}");
    }

    #[test]
    fn name_metadata_and_schema_expose_sheet_and_rows() {
        let tmp = TempDir::new().unwrap();
        let tool = tool(&tmp);
        assert_eq!(tool.name(), "read_document");
        let meta = tool.metadata();
        assert!(meta.read_only);
        assert!(!meta.requires_confirmation);
        assert_eq!(meta.source, ToolSource::Builtin);
        let schema = tool.schema();
        let props = schema["properties"].as_object().expect("properties object");
        let sheet = props.get("sheet").expect("missing sheet property");
        assert_eq!(sheet["type"], "string");
        let rows = props.get("rows").expect("missing rows property");
        assert_eq!(rows["type"], "string");
    }

    // ---- spreadsheet (Task 2) fixture ----

    /// 构造最小合法 `.xlsx`：单 sheet `Sheet1`，3 行 2 列。
    fn build_budget_xlsx() -> Vec<u8> {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let sheet_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>项目</t></is></c>
      <c r="B1" t="inlineStr"><is><t>金额</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>服务器</t></is></c>
      <c r="B2"><v>4200</v></c>
    </row>
    <row r="3">
      <c r="A3" t="inlineStr"><is><t>合计</t></is></c>
      <c r="B3"><f>SUM(B2:B2)</f><v>4200</v></c>
    </row>
  </sheetData>
</worksheet>"#;

        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();

            zip.start_file("[Content_Types].xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
            )
            .unwrap();

            zip.start_file("_rels/.rels", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            )
            .unwrap();

            zip.start_file("xl/workbook.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
          xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Sheet1" sheetId="1" r:id="rId1"/>
  </sheets>
</workbook>"#,
            )
            .unwrap();

            zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#,
            )
            .unwrap();

            zip.start_file("xl/styles.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <cellXfs count="1"><xf numFmtId="0"/></cellXfs>
</styleSheet>"#,
            )
            .unwrap();

            zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            zip.write_all(sheet_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[tokio::test]
    async fn reads_an_xlsx_via_read_document_tool() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("budget.xlsx"), build_budget_xlsx()).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "budget.xlsx" }))
            .await;
        assert!(!result.is_error, "unexpected error: {result:?}");
        let text = format!("{result:?}");
        assert!(text.contains("Sheets (1):"), "directory missing: {text}");
        assert!(text.contains("- Sheet1 (3 rows x 2 cols)"), "{text}");
        assert!(text.contains("| 项目 | 金额 |"), "table header: {text}");
        assert!(text.contains("| 服务器 | 4200 |"), "table row: {text}");
    }

    #[tokio::test]
    async fn passes_sheet_and_rows_to_spreadsheet() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("budget.xlsx"), build_budget_xlsx()).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "budget.xlsx", "sheet": "Sheet1", "rows": "2-2" }))
            .await;
        assert!(!result.is_error, "unexpected error: {result:?}");
        let text = format!("{result:?}");
        assert!(
            text.contains("header row 1 repeated"),
            "header must be repeated: {text}"
        );
        assert!(text.contains("| 项目 | 金额 |"), "header missing: {text}");
        assert!(text.contains("| 服务器 | 4200 |"), "row 2 missing: {text}");
        assert!(!text.contains("合计"), "row 3 must not leak: {text}");
    }

    #[tokio::test]
    async fn rejects_invalid_rows_spec() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("budget.xlsx"), build_budget_xlsx()).unwrap();

        let result = tool(&tmp)
            .call(serde_json::json!({ "path": "budget.xlsx", "rows": "5-1" }))
            .await;
        assert!(result.is_error, "invalid rows spec must be an error");
        let text = format!("{result:?}");
        assert!(text.contains("invalid rows spec"), "got: {text}");
    }

    #[test]
    fn builtin_registration_includes_read_document() {
        let tmp = TempDir::new().unwrap();
        let mut registry = yi_agent_core::ToolRegistry::new();
        crate::register_builtin_tools(&mut registry, tmp.path().to_path_buf());
        assert!(
            registry.get("read_document").is_some(),
            "read_document must be registered for every builtin tool set"
        );
    }

    /// 回归测试：`single_page_pdf` 保存时 XRef Stream 不能覆写已有的 `1 0 obj`。
    ///
    /// PDF 1.5 下 `save_to` 在 `max_id + 1` 处写 XRef Stream；而
    /// `Document::with_version("1.5")` 的 `max_id` 是 0，若不回填 `max_id`，
    /// `1 0 obj`（此例是 `/Font` 资源字典）会被覆写成 `Object::Stream(_)`。
    #[test]
    fn single_page_pdf_preserves_object_1_font_dictionary_and_extracts_text() {
        use lopdf::{Object, Stream, dictionary};

        let mut doc = lopdf::Document::with_version("1.5");
        let font_id = (1, 0u16);
        let page_id = (2, 0u16);
        let pages_id = (3, 0u16);
        let catalog_id = (4, 0u16);
        let content_id = (5, 0u16);

        // 1 0 obj 显式是 `/Font` 资源字典（`/F1` -> Helvetica Type1）。
        doc.objects.insert(
            font_id,
            Object::Dictionary(dictionary! {
                "F1" => Object::Dictionary(dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Helvetica",
                }),
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => Object::Reference(pages_id),
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => Object::Dictionary(dictionary! {
                    "Font" => Object::Reference(font_id),
                }),
                "Contents" => Object::Reference(content_id),
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        doc.objects.insert(
            catalog_id,
            Object::Dictionary(dictionary! {
                "Type" => "Catalog",
                "Pages" => Object::Reference(pages_id),
            }),
        );
        doc.objects.insert(
            content_id,
            Object::Stream(Stream::new(
                dictionary! {},
                b"BT /F1 12 Tf 72 720 Td (Hello Object One) Tj ET".to_vec(),
            )),
        );
        doc.trailer.set("Root", Object::Reference(catalog_id));
        doc.max_id = content_id.0;

        let mut pdf_bytes = Vec::new();
        doc.save_to(&mut pdf_bytes).unwrap();

        let page_bytes = single_page_pdf(&doc, 1).unwrap();
        let reloaded = lopdf::Document::load_mem(&page_bytes).unwrap();
        assert!(
            matches!(reloaded.get_object(font_id), Ok(Object::Dictionary(_))),
            "1 0 obj must stay a dictionary, got: {:?}",
            reloaded.get_object(font_id)
        );

        let (text, any_text) = extract_pdf(&pdf_bytes, None).unwrap();
        assert!(any_text, "extracted text layer must be detected");
        assert!(
            text.contains("Hello Object One"),
            "extracted text missing: {text}"
        );
    }

    /// pdf-extract 在畸形 PDF 上会 panic；必须转成 `DocumentParse` 错误而不是让进程崩溃。
    #[test]
    fn run_pdf_extract_catches_panic_as_document_parse_error() {
        let result = catch_pdf_extract_panic(3, || panic!("boom"));
        match result {
            Err(ToolsError::DocumentParse(msg)) => {
                assert!(msg.contains("3"), "message must include page number: {msg}");
                assert!(msg.contains("boom"), "message must include payload: {msg}");
            }
            other => panic!("expected DocumentParse error, got: {other:?}"),
        }
    }

    #[test]
    fn parse_timeout_secs_uses_default_on_missing_or_invalid_values() {
        assert_eq!(parse_timeout_secs(None), std::time::Duration::from_secs(60));
        assert_eq!(
            parse_timeout_secs(Some("")),
            std::time::Duration::from_secs(60)
        );
        assert_eq!(
            parse_timeout_secs(Some("0")),
            std::time::Duration::from_secs(60)
        );
        assert_eq!(
            parse_timeout_secs(Some("abc")),
            std::time::Duration::from_secs(60)
        );
        assert_eq!(
            parse_timeout_secs(Some(" 120 ")),
            std::time::Duration::from_secs(120)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn run_blocking_with_timeout_does_not_block_async_worker() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let other_task_completed = Arc::new(AtomicBool::new(false));
        let flag = other_task_completed.clone();

        let other = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            flag.store(true, Ordering::SeqCst);
        });

        let result = run_blocking_with_timeout(std::time::Duration::from_secs(5), || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            Ok("done".to_string())
        })
        .await;

        // Check the flag before awaiting `other`: on a current_thread runtime this can only be
        // set if the sibling task was polled while `run_blocking_with_timeout` was still in
        // flight. If extraction blocked the worker synchronously, the flag would still be false
        // here (awaiting `other` afterwards would hide that regression).
        assert!(
            other_task_completed.load(Ordering::SeqCst),
            "sibling async task must make progress while document extraction blocks"
        );
        other.await.unwrap();
        assert_eq!(result.unwrap(), "done");
    }

    #[tokio::test]
    async fn run_blocking_with_timeout_returns_document_timeout_error() {
        let err = run_blocking_with_timeout(std::time::Duration::from_millis(50), || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            Ok("too late".to_string())
        })
        .await
        .expect_err("slow extraction must time out");

        match &err {
            ToolsError::DocumentTimeout { seconds } => {
                assert_eq!(*seconds, 1);
            }
            other => panic!("expected DocumentTimeout, got: {other:?}"),
        }
        let tool_res: ToolResult = err.into();
        assert!(tool_res.is_error);
        assert!(
            matches!(
                tool_res.content.first(),
                Some(yi_agent_core::ContentBlock::Text(t)) if t.contains("document parse timed out after 1s")
            ),
            "unexpected tool result content: {:?}",
            tool_res.content
        );
    }

    #[tokio::test]
    async fn run_blocking_with_timeout_turns_join_panic_into_document_parse_error() {
        let err = run_blocking_with_timeout(
            std::time::Duration::from_secs(5),
            || -> Result<String, ToolsError> {
                panic!("worker boom");
            },
        )
        .await
        .expect_err("panicking blocking task must become DocumentParse error");

        match err {
            ToolsError::DocumentParse(msg) => {
                assert!(
                    msg.contains("document parse task failed"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected DocumentParse, got: {other:?}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn run_blocking_with_timeout_can_be_cancelled_promptly() {
        let started = std::time::Instant::now();
        let outcome = tokio::select! {
            _ = run_blocking_with_timeout(std::time::Duration::from_secs(5), || {
                std::thread::sleep(std::time::Duration::from_millis(500));
                Ok("slow".to_string())
            }) => "completed",
            _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => "cancelled",
        };
        assert_eq!(outcome, "cancelled");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "cancellation should not wait for blocking extraction; elapsed={:?}",
            started.elapsed()
        );
    }
}
