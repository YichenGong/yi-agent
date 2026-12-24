# Spreadsheet (`read_document`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add read-only spreadsheet parsing (`.xlsx`, `.xls`, `.xlsm`, `.xlsb`, `.ods`) to `read_document` using pure-Rust `calamine`, and align backend attachment MIME detection and desktop attachment extension allowlist.

**Architecture:** Extract all spreadsheet loading, sheet directory generation, row slicing, cell formatting, and Markdown table rendering into a dedicated `yi-agent-tools/src/fs/spreadsheet.rs` module exposing `extract_spreadsheet(bytes, sheet, rows) -> Result<String, ToolsError>`. Wire `sheet` and `rows` optional parameters into `ReadDocumentTool`, then add the 5 spreadsheet extensions to `yi-agent-app-server/src/attachments.rs` and `desktop/src/lib/attachmentLimits.ts`.

**Tech Stack:** Rust (`calamine` with `dates` feature, `zip` for synthetic test fixtures, `tokio`, `serde_json`), TypeScript / Vitest (`desktop`).

## Global Constraints

- **Supported extensions (exact 5):** `xlsx`, `xls`, `xlsm`, `xlsb`, `ods` (case-insensitive).
- **Pure Rust, zero external runtime dependencies:** `calamine` with `features = ["dates"]` only; no C compiler or system libraries.
- **MSRV sync:** After adding `calamine`, check the highest `rust-version` across non-optional dependencies; if higher than `1.89`, update `yi-agent-rs/Cargo.toml` `workspace.package.rust-version` so `just ci` (`msrv-check`) passes.
- **Default row limit per sheet:** `DEFAULT_SPREADSHEET_MAX_ROWS: usize = 200`.
- **File size limit & security boundary:** Reuse `MAX_DOCUMENT_BYTES` (50 MiB), `read_bounded`, `resolve_and_check_roots`, and `ToolMetadata { read_only: true, requires_confirmation: false }`.
- **Git & CI discipline:** Work inside a git worktree (never commit directly on `main`). Before committing code changes, run `cargo fmt --all` and `just ci` inside `yi-agent-rs/`, and `npm test` inside `desktop/`. Update `docs/project-management/` (`yi-agent-tools.md`, `yi-agent-app-server.md`, `desktop.md`, and `README.md`) in the final commit.

---

### Task 1: Add `calamine` dependency and implement `fs/spreadsheet.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/Cargo.toml:44-57`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/mod.rs:1-17`
- Create: `yi-agent-rs/crates/yi-agent-tools/src/fs/spreadsheet.rs`
- Test: `yi-agent-rs/crates/yi-agent-tools/src/fs/spreadsheet.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `crate::error::ToolsError`
- Produces:
  - `pub(crate) const DEFAULT_SPREADSHEET_MAX_ROWS: usize = 200;`
  - `pub(crate) fn extract_spreadsheet(bytes: &[u8], sheet: Option<&str>, rows: Option<(u32, u32)>) -> Result<String, ToolsError>`

- [ ] **Step 1: Add `calamine` dependency and register module**

In `yi-agent-rs/crates/yi-agent-tools/Cargo.toml`, right after `quick-xml = "0.38"`, add:

```toml
# 电子表格读取（.xlsx / .xls / .xlsm / .xlsb / .ods，纯 Rust）
calamine = { version = "0.26", features = ["dates"] }
```

In `yi-agent-rs/crates/yi-agent-tools/src/fs/mod.rs`, add:

```rust
pub(crate) mod spreadsheet;
```

- [ ] **Step 2: Write `fs/spreadsheet.rs` with stub + failing unit tests**

Create `yi-agent-rs/crates/yi-agent-tools/src/fs/spreadsheet.rs` with a minimal stub `extract_spreadsheet` that returns `Err(ToolsError::DocumentParse("not implemented".into()))` and the full test suite covering:
1. Multi-sheet `.xlsx` (built in-memory with `zip::ZipWriter` so tests are hermetic and have zero external binary/network dependency):
   - Sheet directory listing (`Sheets (2):`, dimensions)
   - Chinese headers and cells
   - Data types: string (with `|` pipe and `\n` newline escaping), integer, float (both whole-number `100.0` -> `100` and decimal `12.5` -> `12.5`), boolean (`true`/`false`), Excel date serial (`45658` -> `2025-01-01`), formula cached value, formula error (`#DIV/0!`)
   - Empty sheet rendered as `(empty sheet)`
2. Default 200-row truncation and continuation hint (`[truncated sheet "...": showed rows 1-200 of 250; pass sheet="..." and rows="201-250" to read more]`)
3. `sheet` filter selects only the requested sheet while keeping the top directory
4. `rows` pagination with `from > 1` (e.g. `rows = Some((201, 220))`) repeats header row 1 with `header row 1 repeated` marker
5. Unknown `sheet` returns `Err(ToolsError::DocumentParse(...))` listing all available sheet names
6. Out-of-range `rows` on a single selected `sheet` returns `Err(ToolsError::DocumentParse(...))`
7. Out-of-range `rows` when `sheet` is `None` (multi-sheet) prints `(no rows in requested range ...)` for the short sheet without aborting the larger sheet
8. Corrupt bytes return `Err(ToolsError::DocumentParse(...))`
9. Minimal `.ods` in-memory zip (`mimetype` + `content.xml`) loads through `open_workbook_auto_from_rs` and renders its Markdown table

```rust
//! 电子表格（`.xlsx` / `.xls` / `.xlsm` / `.xlsb` / `.ods`）只读解析与 Markdown 渲染。

use crate::error::ToolsError;

pub(crate) const DEFAULT_SPREADSHEET_MAX_ROWS: usize = 200;

pub(crate) fn extract_spreadsheet(
    _bytes: &[u8],
    _sheet: Option<&str>,
    _rows: Option<(u32, u32)>,
) -> Result<String, ToolsError> {
    Err(ToolsError::DocumentParse("not implemented".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    /// 构造一个最小但合法的 `.xlsx`（OOXML zip），支持自定义多个 sheet 的 XML。
    fn build_xlsx(sheets: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();

            let mut content_types = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>"#,
            );
            for idx in 1..=sheets.len() {
                content_types.push_str(&format!(
                    r#"<Override PartName="/xl/worksheets/sheet{idx}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#
                ));
            }
            content_types.push_str("</Types>");
            zip.start_file("[Content_Types].xml", opts).unwrap();
            zip.write_all(content_types.as_bytes()).unwrap();

            zip.start_file("_rels/.rels", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            )
            .unwrap();

            let mut wb = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
          xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>"#,
            );
            let mut rels = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
            );
            for (i, (name, _)) in sheets.iter().enumerate() {
                let idx = i + 1;
                wb.push_str(&format!(
                    r#"<sheet name="{name}" sheetId="{idx}" r:id="rId{idx}"/>"#
                ));
                rels.push_str(&format!(
                    r#"<Relationship Id="rId{idx}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{idx}.xml"/>"#
                ));
            }
            wb.push_str("</sheets></workbook>");
            rels.push_str("</Relationships>");

            zip.start_file("xl/workbook.xml", opts).unwrap();
            zip.write_all(wb.as_bytes()).unwrap();
            zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
            zip.write_all(rels.as_bytes()).unwrap();

            // xf index 0 = General, xf index 1 = built-in date format numFmtId=14 (yyyy-mm-dd)
            zip.start_file("xl/styles.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <cellXfs count="2">
    <xf numFmtId="0"/>
    <xf numFmtId="14" applyNumberFormat="1"/>
  </cellXfs>
</styleSheet>"#,
            )
            .unwrap();

            for (i, (_, sheet_xml)) in sheets.iter().enumerate() {
                let idx = i + 1;
                zip.start_file(format!("xl/worksheets/sheet{idx}.xml"), opts)
                    .unwrap();
                zip.write_all(sheet_xml.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    fn build_ods() -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let stored =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            zip.start_file("mimetype", stored).unwrap();
            zip.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
                .unwrap();

            let opts = SimpleFileOptions::default();
            zip.start_file("content.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
  xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
  xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
  xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
  <office:body>
    <office:spreadsheet>
      <table:table table:name="预算">
        <table:table-row>
          <table:table-cell office:value-type="string"><text:p>项目</text:p></table:table-cell>
          <table:table-cell office:value-type="string"><text:p>金额</text:p></table:table-cell>
        </table:table-row>
        <table:table-row>
          <table:table-cell office:value-type="string"><text:p>服务器</text:p></table:table-cell>
          <table:table-cell office:value-type="float" office:value="4200"><text:p>4200</text:p></table:table-cell>
        </table:table-row>
      </table:table>
    </office:spreadsheet>
  </office:body>
</office:document-content>"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    fn sample_multi_sheet_xlsx() -> Vec<u8> {
        let sheet1 = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>产品</t></is></c>
      <c r="B1" t="inlineStr"><is><t>金额</t></is></c>
      <c r="C1" t="inlineStr"><is><t>是否达标</t></is></c>
      <c r="D1" t="inlineStr"><is><t>日期</t></is></c>
      <c r="E1" t="inlineStr"><is><t>备注</t></is></c>
      <c r="F1" t="inlineStr"><is><t>异常</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>A|B</t></is></c>
      <c r="B2"><v>100</v></c>
      <c r="C2" t="b"><v>1</v></c>
      <c r="D2" s="1"><v>45658</v></c>
      <c r="E2" t="inlineStr"><is><t>第一行&#10;第二行</t></is></c>
      <c r="F2" t="e"><v>#DIV/0!</v></c>
    </row>
    <row r="3">
      <c r="A3" t="inlineStr"><is><t>合计</t></is></c>
      <c r="B3"><f>SUM(B2:B2)</f><v>12.5</v></c>
      <c r="C3" t="b"><v>0</v></c>
    </row>
  </sheetData>
</worksheet>"#;
        let empty_sheet = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData/>
</worksheet>"#;
        build_xlsx(&[("收入明细", sheet1), ("空表", empty_sheet)])
    }

    fn large_sheet_xlsx(total_rows: usize) -> Vec<u8> {
        let mut xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>序号</t></is></c><c r="B1" t="inlineStr"><is><t>值</t></is></c></row>"#,
        );
        for r in 2..=total_rows {
            xml.push_str(&format!(
                r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="B{r}" t="inlineStr"><is><t>row-{r}</t></is></c></row>"#
            ));
        }
        xml.push_str("</sheetData></worksheet>");
        let small = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>摘要</t></is></c></row>
<row r="2"><c r="A2" t="inlineStr"><is><t>只有两行</t></is></c></row>
</sheetData></worksheet>"#;
        build_xlsx(&[("大表", &xml), ("小表", small)])
    }

    #[test]
    fn renders_directory_types_escaping_and_empty_sheet() {
        let bytes = sample_multi_sheet_xlsx();
        let out = extract_spreadsheet(&bytes, None, None).unwrap();
        assert!(out.contains("Sheets (2):"), "{out}");
        assert!(out.contains("- 收入明细 (3 rows x 6 cols)"), "{out}");
        assert!(out.contains("- 空表 (0 rows x 0 cols)"), "{out}");
        assert!(out.contains("| 产品 | 金额 | 是否达标 | 日期 | 备注 | 异常 |"), "{out}");
        assert!(out.contains(r"A\|B"), "pipe must be escaped: {out}");
        assert!(out.contains("| 100 |"), "whole float drops .0: {out}");
        assert!(out.contains("| true |"), "{out}");
        assert!(out.contains("| 2025-01-01 |"), "date serial formatted: {out}");
        assert!(out.contains("| 第一行 第二行 |"), "newline collapsed: {out}");
        assert!(out.contains("#ERR("), "formula error surfaced: {out}");
        assert!(out.contains("| 12.5 |"), "cached formula value read: {out}");
        assert!(out.contains("(empty sheet)"), "{out}");
    }

    #[test]
    fn truncates_default_to_200_rows_and_hints_next_range() {
        let bytes = large_sheet_xlsx(250);
        let out = extract_spreadsheet(&bytes, Some("大表"), None).unwrap();
        assert!(out.contains("showing rows 1-200 of 250"), "{out}");
        assert!(out.contains("row-200"), "{out}");
        assert!(!out.contains("row-201"), "{out}");
        assert!(
            out.contains(r#"[truncated sheet "大表": showed rows 1-200 of 250; pass sheet="大表" and rows="201-250" to read more]"#),
            "{out}"
        );
    }

    #[test]
    fn pagination_repeats_header_row_1() {
        let bytes = large_sheet_xlsx(250);
        let out = extract_spreadsheet(&bytes, Some("大表"), Some((201, 210))).unwrap();
        assert!(out.contains("header row 1 repeated"), "{out}");
        assert!(out.contains("| 序号 | 值 |"), "header preserved: {out}");
        assert!(out.contains("row-201"), "{out}");
        assert!(out.contains("row-210"), "{out}");
        assert!(!out.contains("row-200"), "{out}");
        assert!(!out.contains("row-211"), "{out}");
    }

    #[test]
    fn unknown_sheet_lists_available_sheets() {
        let bytes = sample_multi_sheet_xlsx();
        let err = extract_spreadsheet(&bytes, Some("不存在"), None).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("不存在"), "{msg}");
        assert!(msg.contains("收入明细"), "{msg}");
        assert!(msg.contains("空表"), "{msg}");
    }

    #[test]
    fn single_sheet_out_of_range_rows_errors() {
        let bytes = large_sheet_xlsx(250);
        let err = extract_spreadsheet(&bytes, Some("小表"), Some((10, 20))).unwrap_err();
        assert!(err.to_string().contains("row 10 does not exist"), "{err}");
    }

    #[test]
    fn multi_sheet_out_of_range_rows_does_not_abort_other_sheets() {
        let bytes = large_sheet_xlsx(250);
        let out = extract_spreadsheet(&bytes, None, Some((10, 15))).unwrap();
        assert!(out.contains("row-10"), "{out}");
        assert!(out.contains("no rows in requested range 10-15"), "{out}");
    }

    #[test]
    fn corrupt_bytes_return_document_parse_error() {
        let err = extract_spreadsheet(b"not a spreadsheet", None, None).unwrap_err();
        assert!(matches!(err, ToolsError::DocumentParse(_)), "{err}");
    }

    #[test]
    fn reads_ods_via_auto_detection() {
        let bytes = build_ods();
        let out = extract_spreadsheet(&bytes, None, None).unwrap();
        assert!(out.contains("- 预算 (2 rows x 2 cols)"), "{out}");
        assert!(out.contains("| 项目 | 金额 |"), "{out}");
        assert!(out.contains("| 服务器 | 4200 |"), "{out}");
    }
}
```

- [ ] **Step 3: Run the new tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools -E 'test(spreadsheet)'`
Expected: FAIL (all tests except `corrupt_bytes_return_document_parse_error` fail with `not implemented`).

- [ ] **Step 4: Implement `extract_spreadsheet` and helpers in `fs/spreadsheet.rs`**

Replace the stub in `yi-agent-rs/crates/yi-agent-tools/src/fs/spreadsheet.rs` with the full implementation:

```rust
use crate::error::ToolsError;
use calamine::{Data, DataType, Error as CalamineError, Range, Reader, open_workbook_auto_from_rs};
use std::io::Cursor;

pub(crate) const DEFAULT_SPREADSHEET_MAX_ROWS: usize = 200;

/// 解析电子表格字节并渲染为「目录概览 + Markdown 表格」。
pub(crate) fn extract_spreadsheet(
    bytes: &[u8],
    sheet: Option<&str>,
    rows: Option<(u32, u32)>,
) -> Result<String, ToolsError> {
    let mut wb = open_workbook_auto_from_rs(Cursor::new(bytes)).map_err(map_calamine_err)?;
    let sheet_names: Vec<String> = wb.sheet_names().to_vec();
    if sheet_names.is_empty() {
        return Ok("Workbook has no sheets.".to_string());
    }

    if let Some(target) = sheet
        && !sheet_names.iter().any(|n| n == target)
    {
        return Err(ToolsError::DocumentParse(format!(
            "sheet {target:?} not found; available sheets: {}",
            sheet_names.join(", ")
        )));
    }

    // 预加载全部 sheet 维度以渲染顶部目录，同时缓存 Range 避免重复解析。
    let mut ranges: Vec<(String, Range<Data>)> = Vec::with_capacity(sheet_names.len());
    for name in &sheet_names {
        let range = wb.worksheet_range(name).map_err(map_calamine_err)?;
        ranges.push((name.clone(), range));
    }

    let mut out = String::new();
    out.push_str(&format!("Sheets ({}):\n", ranges.len()));
    for (name, range) in &ranges {
        let (h, w) = range.get_size();
        out.push_str(&format!("- {name} ({h} rows x {w} cols)\n"));
    }

    let single_sheet = sheet.is_some();
    for (name, range) in &ranges {
        if let Some(target) = sheet
            && name != target
        {
            continue;
        }
        out.push('\n');
        render_sheet(&mut out, name, range, rows, single_sheet)?;
    }

    Ok(out)
}

fn map_calamine_err(err: CalamineError) -> ToolsError {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("password") || lower.contains("encrypt") {
        ToolsError::DocumentParse(
            "spreadsheet is password-protected; encrypted workbooks are not supported".to_string(),
        )
    } else {
        ToolsError::DocumentParse(format!("spreadsheet parse failed: {msg}"))
    }
}

fn render_sheet(
    out: &mut String,
    name: &str,
    range: &Range<Data>,
    rows: Option<(u32, u32)>,
    single_sheet: bool,
) -> Result<(), ToolsError> {
    let (total_rows, total_cols) = range.get_size();
    if total_rows == 0 || total_cols == 0 {
        out.push_str(&format!("## Sheet: {name} (0 rows x 0 cols)\n(empty sheet)\n"));
        return Ok(());
    }

    let (from, to) = match rows {
        Some((a, b)) => (a as usize, (b as usize).min(total_rows)),
        None => (1, total_rows.min(DEFAULT_SPREADSHEET_MAX_ROWS)),
    };

    if from > total_rows {
        if single_sheet {
            return Err(ToolsError::DocumentParse(format!(
                "sheet {name:?} has {total_rows} row(s); row {from} does not exist"
            )));
        }
        let req_to = rows.map(|(_, b)| b as usize).unwrap_or(to);
        out.push_str(&format!(
            "## Sheet: {name} ({total_rows} rows x {total_cols} cols)\n\
             (no rows in requested range {from}-{req_to}; sheet has {total_rows} rows)\n"
        ));
        return Ok(());
    }

    let repeat_header = from > 1;
    if repeat_header {
        out.push_str(&format!(
            "## Sheet: {name} (showing rows {from}-{to} of {total_rows}, {total_cols} cols; header row 1 repeated)\n"
        ));
    } else {
        out.push_str(&format!(
            "## Sheet: {name} (showing rows {from}-{to} of {total_rows}, {total_cols} cols)\n"
        ));
    }

    let all_rows: Vec<&[Data]> = range.rows().collect();
    // 表头始终取第 1 行（index 0）。
    write_md_row(out, all_rows[0], total_cols);
    out.push('|');
    for _ in 0..total_cols {
        out.push_str(" --- |");
    }
    out.push('\n');

    let data_start_idx = if repeat_header { from - 1 } else { 1 };
    let data_end_idx = to; // exclusive in 0-based indexing since `to` is 1-based inclusive
    for row in &all_rows[data_start_idx.min(all_rows.len())..data_end_idx.min(all_rows.len())] {
        write_md_row(out, row, total_cols);
    }

    if to < total_rows {
        let next_from = to + 1;
        let next_to = (to + DEFAULT_SPREADSHEET_MAX_ROWS).min(total_rows);
        out.push_str(&format!(
            "[truncated sheet \"{name}\": showed rows {from}-{to} of {total_rows}; \
             pass sheet=\"{name}\" and rows=\"{next_from}-{next_to}\" to read more]\n"
        ));
    }

    Ok(())
}

fn write_md_row(out: &mut String, row: &[Data], width: usize) {
    out.push_str("| ");
    for col in 0..width {
        if col > 0 {
            out.push_str(" | ");
        }
        if let Some(cell) = row.get(col) {
            out.push_str(&format_cell(cell));
        }
    }
    out.push_str(" |\n");
}

fn format_cell(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => sanitize_cell_text(s),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => format_float(*f),
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => {
            if let Some(naive) = dt.as_datetime() {
                if naive.time() == chrono::NaiveTime::MIN {
                    naive.format("%Y-%m-%d").to_string()
                } else {
                    naive.format("%Y-%m-%d %H:%M:%S").to_string()
                }
            } else {
                format_float(dt.as_f64())
            }
        }
        Data::Error(e) => format!("#ERR({e})"),
    }
}

fn format_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        f.to_string()
    }
}

fn sanitize_cell_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_nl = false;
    for ch in s.chars() {
        match ch {
            '\r' | '\n' => {
                if !prev_nl {
                    out.push(' ');
                    prev_nl = true;
                }
            }
            '|' => {
                prev_nl = false;
                out.push_str(r"\|");
            }
            _ => {
                prev_nl = false;
                out.push(ch);
            }
        }
    }
    out.trim().to_string()
}
```

Note: `chrono` is already in workspace dependencies (`yi-agent-rs/Cargo.toml:76`). Add `chrono = { workspace = true }` to `yi-agent-rs/crates/yi-agent-tools/Cargo.toml` (with `NaiveTime::MIN`, or avoid `chrono` directly by using `calamine`'s re-exported `dt.as_datetime()` formatting: `let s = naive.to_string();` and stripping `" 00:00:00"` — zero new direct dependency on `chrono`!). Prefer `let s = naive.to_string(); s.strip_suffix(" 00:00:00").unwrap_or(&s).to_string()` so `yi-agent-tools` does not need a direct `chrono` dependency.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools -E 'test(spreadsheet)'`
Expected: PASS (all 8 tests green).

- [ ] **Step 6: Check MSRV impact of `calamine`**

Run: `cd yi-agent-rs && cargo metadata --format-version=1 --no-deps && cargo tree -p calamine -e normal --format "{p} (msrv: {r})"` (or run `just msrv-check`).
If any non-optional dependency requires `rust-version > 1.89`, update `rust-version` in `yi-agent-rs/Cargo.toml`.

- [ ] **Step 7: Commit**

```bash
git add yi-agent-rs/Cargo.toml yi-agent-rs/Cargo.lock yi-agent-rs/crates/yi-agent-tools/Cargo.toml yi-agent-rs/crates/yi-agent-tools/src/fs/mod.rs yi-agent-rs/crates/yi-agent-tools/src/fs/spreadsheet.rs
git commit -m "feat(tools): add pure-Rust spreadsheet parser module via calamine"
```

---

### Task 2: Wire `sheet`, `rows`, and spreadsheet extensions into `ReadDocumentTool`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs:123-145,348-498,566-758`
- Test: `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `crate::fs::spreadsheet::extract_spreadsheet(bytes: &[u8], sheet: Option<&str>, rows: Option<(u32, u32)>) -> Result<String, ToolsError>`
- Produces: `ReadDocumentTool` JSON schema with optional `sheet: string` and `rows: string`, dispatching `xlsx | xls | xlsm | xlsb | ods` to `extract_spreadsheet`.

- [ ] **Step 1: Write failing tests in `read_document.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` under `mod tests`:
1. `reads_an_xlsx_via_read_document_tool`: writes a valid `.xlsx` into `TempDir`, calls `ReadDocumentTool::call({"path": "budget.xlsx"})`, asserts Markdown table output and directory.
2. `passes_sheet_and_rows_to_spreadsheet`: calls `ReadDocumentTool::call({"path": "budget.xlsx", "sheet": "Sheet1", "rows": "2-2"})`, asserts header row repeated + row 2 present.
3. `rejects_invalid_rows_spec`: calls `ReadDocumentTool::call({"path": "budget.xlsx", "rows": "5-1"})`, asserts error message mentions `invalid rows spec`.
4. `schema_exposes_sheet_and_rows_properties`: checks `tool.schema()["properties"]` contains `"sheet"` and `"rows"`.

- [ ] **Step 2: Run new tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools -E 'test(reads_an_xlsx|passes_sheet_and_rows|rejects_invalid_rows_spec|schema_exposes_sheet_and_rows)'`
Expected: FAIL.

- [ ] **Step 3: Update `ReadDocumentTool` in `read_document.rs`**

1. Extend `Args`:
```rust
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
```
2. Update `description()` to document Excel/ODS support (`.xlsx`, `.xls`, `.xlsm`, `.xlsb`, `.ods`), `sheet`/`rows` parameters, default 200-row preview per sheet, and that formulas return cached values without recalculation.
3. Update `schema()` to add `"sheet"` and `"rows"` string properties.
4. In `call()`: validate `args.rows` with `parse_pages` (reuse the exact same 1-based range parser, returning `ToolResult::error(format!("invalid rows spec {spec:?}: use \"50\" or \"1-100\""))` on failure), and pass `args.sheet.as_deref()` and `rows` into `extract` -> `read_document_body`.
5. In `read_document_body()`: add match arm:
```rust
"xlsx" | "xls" | "xlsm" | "xlsb" | "ods" => {
    (crate::fs::spreadsheet::extract_spreadsheet(bytes, sheet, rows)?, true)
}
```
And update the fallback UTF-8 error message list to include `xlsx, xls, xlsm, xlsb, ods`.

- [ ] **Step 4: Run `yi-agent-tools` tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs
git commit -m "feat(tools): support spreadsheet reading with sheet and rows in read_document"
```

---

### Task 3: Add spreadsheet MIME types to `yi-agent-app-server/src/attachments.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs:111-129`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: none
- Produces: `mime_for` returning standard MIME strings for `xlsx`, `xls`, `xlsm`, `xlsb`, `ods`.

- [ ] **Step 1: Write failing unit test in `attachments.rs`**

Add to `mod tests` in `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs`:

```rust
#[test]
fn mime_for_recognizes_spreadsheet_extensions() {
    assert_eq!(
        mime_for(Path::new("budget.xlsx")).as_deref(),
        Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
    );
    assert_eq!(
        mime_for(Path::new("legacy.xls")).as_deref(),
        Some("application/vnd.ms-excel")
    );
    assert_eq!(
        mime_for(Path::new("macro.xlsm")).as_deref(),
        Some("application/vnd.ms-excel.sheet.macroEnabled.12")
    );
    assert_eq!(
        mime_for(Path::new("binary.xlsb")).as_deref(),
        Some("application/vnd.ms-excel.sheet.binary.macroEnabled.12")
    );
    assert_eq!(
        mime_for(Path::new("calc.ods")).as_deref(),
        Some("application/vnd.oasis.opendocument.spreadsheet")
    );
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(mime_for_recognizes_spreadsheet_extensions)'`
Expected: FAIL (`None` returned instead of MIME string).

- [ ] **Step 3: Add MIME mappings to `mime_for`**

In `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs` inside `mime_for`:

```rust
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xls" => "application/vnd.ms-excel",
        "xlsm" => "application/vnd.ms-excel.sheet.macroEnabled.12",
        "xlsb" => "application/vnd.ms-excel.sheet.binary.macroEnabled.12",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(mime_for_recognizes_spreadsheet_extensions)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs
git commit -m "feat(app-server): add spreadsheet MIME types to attachments"
```

---

### Task 4: Allow spreadsheet extensions in desktop attachment preflight + verify CI & update progress docs

**Files:**
- Modify: `desktop/src/lib/attachmentLimits.ts:13-23`
- Modify: `desktop/src/lib/attachmentLimits.test.ts:53-68`
- Modify: `docs/project-management/yi-agent-tools.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: none
- Produces: `ATTACHMENT_EXTENSIONS` containing `"xlsx"`, `"xls"`, `"xlsm"`, `"xlsb"`, `"ods"`.

- [ ] **Step 1: Write failing tests in `desktop/src/lib/attachmentLimits.test.ts`**

Update the `ATTACHMENT_EXTENSIONS` test and `pendingKindFromPath` test to assert all 5 spreadsheet extensions (`xlsx`, `xls`, `xlsm`, `xlsb`, `ods`) are included, accepted by `attachmentProblem`, and classified as `"document"`:

```ts
describe("ATTACHMENT_EXTENSIONS", () => {
  it("covers the formats read_document supports", () => {
    for (const ext of [
      "pdf",
      "docx",
      "xlsx",
      "xls",
      "xlsm",
      "xlsb",
      "ods",
      "txt",
      "md",
      "csv",
      "html",
      "htm",
      "rtf",
    ]) {
      expect(ATTACHMENT_EXTENSIONS).toContain(ext);
      expect(attachmentProblem(`/tmp/sample.${ext}`, 1024)).toBeNull();
      expect(pendingKindFromPath(`/tmp/sample.${ext}`)).toBe("document");
    }
  });
});
```

- [ ] **Step 2: Run desktop test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/attachmentLimits.test.ts`
Expected: FAIL (`xlsx` not contained in `ATTACHMENT_EXTENSIONS`).

- [ ] **Step 3: Add spreadsheet extensions to `desktop/src/lib/attachmentLimits.ts`**

```ts
export const ATTACHMENT_EXTENSIONS = [
  "pdf",
  "docx",
  "xlsx",
  "xls",
  "xlsm",
  "xlsb",
  "ods",
  "txt",
  "md",
  "csv",
  "html",
  "htm",
  "rtf",
] as const;
```

- [ ] **Step 4: Run desktop unit tests**

Run: `cd desktop && npx vitest run src/lib/attachmentLimits.test.ts`
Expected: PASS.

- [ ] **Step 5: Update project management progress docs**

Record completed spreadsheet support with verifiable evidence (file paths + test commands) in `docs/project-management/yi-agent-tools.md`, `docs/project-management/yi-agent-app-server.md`, `docs/project-management/desktop.md`, and sync totals in `docs/project-management/README.md`.

- [ ] **Step 6: Run full formatting and CI verification**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test
```
Expected: All checks and tests green.

- [ ] **Step 7: Commit**

```bash
git add desktop/src/lib/attachmentLimits.ts desktop/src/lib/attachmentLimits.test.ts docs/project-management/
git commit -m "feat(desktop): allow spreadsheet attachments and update progress docs"
```
