//! 电子表格（`.xlsx` / `.xls` / `.xlsm` / `.xlsb` / `.ods`）只读解析与 Markdown 渲染。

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
        out.push_str(&format!(
            "## Sheet: {name} (0 rows x 0 cols)\n(empty sheet)\n"
        ));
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
        Data::DateTime(dt) => match dt.as_datetime() {
            Some(naive) => {
                // 不直接依赖 chrono：NaiveDateTime 的 Display 为 "YYYY-MM-DD HH:MM:SS"，
                // 整日（00:00:00）时裁掉时间部分。
                let s = naive.to_string();
                s.strip_suffix(" 00:00:00").unwrap_or(&s).to_string()
            }
            None => format_float(dt.as_f64()),
        },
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
            // calamine 的 ODS reader 要求 META-INF/manifest.xml 存在。
            zip.start_file("META-INF/manifest.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">
  <manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
</manifest:manifest>"#,
            )
            .unwrap();

            zip.start_file("content.xml", opts).unwrap();
            zip.write_all(
                r#"<?xml version="1.0" encoding="UTF-8"?>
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
</office:document-content>"#
                    .as_bytes(),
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
        assert!(
            out.contains("| 产品 | 金额 | 是否达标 | 日期 | 备注 | 异常 |"),
            "{out}"
        );
        assert!(out.contains(r"A\|B"), "pipe must be escaped: {out}");
        assert!(out.contains("| 100 |"), "whole float drops .0: {out}");
        assert!(out.contains("| true |"), "{out}");
        assert!(
            out.contains("| 2025-01-01 |"),
            "date serial formatted: {out}"
        );
        assert!(
            out.contains("| 第一行 第二行 |"),
            "newline collapsed: {out}"
        );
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
            out.contains(
                r#"[truncated sheet "大表": showed rows 1-200 of 250; pass sheet="大表" and rows="201-250" to read more]"#
            ),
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
