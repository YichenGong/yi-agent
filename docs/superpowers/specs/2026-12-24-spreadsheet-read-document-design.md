# 电子表格（Excel / ODS）默认解析设计

**目标：** 扩展现有 `read_document` 工具以默认支持电子表格（`.xlsx` / `.xls` / `.xlsm` / `.xlsb` / `.ods`）的只读解析，并同步补齐后端附件 MIME 映射与桌面端附件扩展名白名单，让用户可以直接拖/选表格附件给 agent 问答、核对与总结。

**范围：** L1「只读」——纯 Rust 进程内读取工作表目录、单元格值（含日期与公式缓存结果），以 Markdown 表格返回，支持按 `sheet` 与 `rows` 分页。

**不做：**
- 公式重算（仅读取文件内保存的缓存计算结果）
- 写回 / 修改 / 生成电子表格
- 密码保护工作簿解密
- 图表、批注、嵌入图片提取
- 超大表聚合统计/透视/画图（这类场景由 agent 按需通过 `bash` 调用 Python 处理）

---

## 1. 背景与技术选型

现有 `read_document`（`yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs`）支持 `pdf`、`docx`、`html`/`htm` 与 UTF-8 纯文本（`txt`/`md`/`csv`），传入 `.xlsx`/`.xls` 会因非 UTF-8 字节而报错。

选用纯 Rust crate **`calamine`**（MIT/Apache-2.0）：
- **零外部运行时依赖**：底层依赖 `zip` + `quick-xml`，与现有 DOCX 解析依赖高度重合，不引入 C 编译器或系统库，保持独立 `.app` 与 CLI 开箱即用。
- **格式覆盖全**：通过 `open_workbook_auto_from_rs` 统一覆盖 `.xlsx`、`.xlsm`、`.xlsb`、旧版 `.xls`（BIFF）与 `.ods`。
- **与 Python 分层互补**：日常读表/问答/核对由 Rust 后端毫秒级零依赖完成；万行级统计分析、写回或生成带样式的 Excel 则继续由 agent 按需调用本机 Python。

---

## 2. 工具接口与参数规范（`read_document`）

在保留现有 `path` 和 `pages` 参数完全兼容的前提下，新增两个可选参数：

| 参数 | 类型 | 适用格式 | 说明 |
|---|---|---|---|
| `path` | `string`（必填） | 全部 | 工作区内文档的相对或绝对路径 |
| `pages` | `string`（可选） | 仅 PDF | 1-based 闭区间页码，如 `"3"` 或 `"1-5"` |
| `sheet` | `string`（可选） | 仅电子表格 | 工作表名称（精确匹配）。省略时读取全部工作表 |
| `rows` | `string`（可选） | 仅电子表格 | 1-based 闭区间行范围，语法同 `pages`（如 `"50"`、`"1-100"`、`"201-500"`）。省略时每个工作表默认读取前 `200` 行 |

### 行为约束
- **扩展名分流**：`xlsx`、`xls`、`xlsm`、`xlsb`、`ods`（不区分大小写）进入电子表格分支；其他格式逻辑不变。
- **文件上限与安全边界**：沿用 `resolve_and_check_roots`、`MAX_DOCUMENT_BYTES`（50 MiB）、`read_bounded` 与 `ToolMetadata { read_only: true, requires_confirmation: false }`。
- **总字符上限**：最终输出继续走 `read_document_body` 的 `max_chars`（默认 100,000 字符，可经 `YI_AGENT_READ_DOCUMENT_MAX_CHARS` 覆盖）兜底截断。
- **`rows` 语法校验**：复用与 `parse_pages` 相同的 1-based 区间解析器（拒绝 `0`、倒序如 `"5-1"`、空串、非数字），非法时直接返回 `ToolResult::error`。
- **工具描述更新**：在 `ReadDocumentTool::description()` 中补充说明支持 `.xlsx/.xls/.xlsm/.xlsb/.ods`、`sheet`/`rows` 参数语义，以及「公式仅读取缓存值、不重算」。

---

## 3. 模块划分与渲染规则

### 3.1 模块拆分

`read_document.rs` 已有 758 行，新增独立内部模块避免单文件继续膨胀：

- `yi-agent-rs/crates/yi-agent-tools/src/fs/spreadsheet.rs`
  - 对外暴露唯一入口：
    ```rust
    pub(crate) fn extract_spreadsheet(
        bytes: &[u8],
        sheet: Option<&str>,
        rows: Option<(u32, u32)>,
    ) -> Result<String, ToolsError>
    ```
  - 负责加载工作簿、生成目录概览、按 `sheet`/`rows` 切片、格式化单元格并渲染 Markdown 表格。
- `yi-agent-rs/crates/yi-agent-tools/src/fs/mod.rs` 注册 `mod spreadsheet;`。
- `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` 负责解析 `sheet`/`rows` 参数、扩展名分流与统一的 `max_chars` 包装。

### 3.2 工作簿加载

使用 `calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes))` 读取内存字节。
- `calamine` 在 `Cargo.toml` 中开启 `features = ["dates"]`（用于将 Excel 日期/时间序列号格式化为 ISO-8601 字符串）。
- 为防止某些 `.xlsx`/`.xls` 扩展名与文件头不一致导致误判，直接以 `open_workbook_auto_from_rs` 按魔数识别，失败时转为 `ToolsError::DocumentParse`。

### 3.3 输出格式

输出由「顶部目录」与「工作表正文」两部分组成：

1. **顶部目录**（始终展示，即使传入了 `sheet` 参数）：
   ```text
   Sheets (2):
   - 收入明细 (1520 rows x 8 cols)
   - 汇总 (15 rows x 4 cols)
   ```
   若工作簿不含任何 sheet，返回 `Workbook has no sheets.`。

2. **每个目标 Sheet 的渲染**：
   - 标题行：
     `## Sheet: <name> (showing rows <from>-<to> of <total_rows>, <cols> cols)`
   - **空工作表**（`height == 0` 或 `width == 0`）：
     ```text
     ## Sheet: <name> (0 rows x 0 cols)
     (empty sheet)
     ```
   - **非空工作表**：渲染为标准 Markdown 表格。
     - 行号基于 `calamine::Range` 内的相对行（1-based，`row 1` 为数据区域首行）。
     - 默认行数上限常量：`DEFAULT_SPREADSHEET_MAX_ROWS: usize = 200`。
     - **分页保留表头**：
       - 当 `from == 1` 时，第 1 行作为 Markdown 表头，紧跟 `| --- | ... |` 分隔行，随后输出第 `2..=to` 行。
       - 当 `from > 1` 且工作表存在第 1 行时，自动将第 1 行作为 Markdown 表头保留在分页表格顶部（紧跟 `| --- | ... |`），并在标题行注明 `header row 1 repeated`，随后输出第 `from..=to` 行，避免翻页后丢失列名。
   - **截断提示**：当未展示到最后一行（`to < total_rows`）时，在表格末尾追加一行：
     ```text
     [truncated sheet "<name>": showed rows <from>-<to> of <total_rows>; pass sheet="<name>" and rows="<next_from>-<next_to>" to read more]
     ```
     其中 `next_from = to + 1`，`next_to = (to + DEFAULT_SPREADSHEET_MAX_ROWS).min(total_rows)`。

### 3.4 单元格格式化

针对 `calamine::Data` 全部变体：

| `calamine::Data` 变体 | 输出规则 |
|---|---|
| `Empty` | 空串 `""` |
| `String(s)` / `DateTimeIso(s)` / `DurationIso(s)` | 清理单元格文本：`|` 转义为 `\|`，`\r\n` / `\n` / `\r` 替换为空格，去除首尾多余换行 |
| `Int(i)` | `i.to_string()` |
| `Float(f)` | 若 `f.fract() == 0.0 && f.is_finite() && f.abs() < 1e15` 按整数样式输出（去掉 `.0`），否则按常规十进制展示 |
| `Bool(b)` | `"true"` / `"false"` |
| `DateTime(dt)` | 优先通过 `calamine` `dates` 转为 `YYYY-MM-DD`（时间为 `00:00:00` 时）或 `YYYY-MM-DD HH:MM:SS`；若转换失败则回退 `dt.as_f64()` |
| `Error(e)` | `format!("#ERR({e})")`（明确保留 `#DIV/0!`、`#REF!`、`#VALUE!` 等公式错误） |

---

## 4. 错误与边界处理

| 场景 | 行为 |
|---|---|
| `sheet` 参数未命中任何工作表 | 返回 `ToolsError::DocumentParse`，信息包含所有可用 sheet 名称列表 |
| 指定了 `sheet` 且 `rows` 起始行 `> total_rows` | 返回 `ToolsError::DocumentParse`（如 `sheet "汇总" has 15 row(s); row 20 does not exist`），与 PDF 越界页行为一致 |
| 未指定 `sheet`（多表读取）且某个 sheet 总行数 `< from` | 该 sheet 输出 `(no rows in requested range <from>-<to>; sheet has <total_rows> rows)`，不中断其余 sheet 的读取 |
| `rows` 格式非法（`0`、倒序、非数字） | 返回 `ToolResult::error("invalid rows spec ...")` |
| 密码加密的工作簿 | 识别 `calamine` 加密错误，返回 `ToolsError::DocumentParse("spreadsheet is password-protected; encrypted workbooks are not supported")` |
| 损坏文件 / 非法扩展名伪装 | 返回 `ToolsError::DocumentParse` 并附底层原因 |
| 空工作簿（0 个 sheet） | 返回明确提示而非静默空串 |

---

## 5. 前后端联动改动

### 5.1 后端附件 MIME 映射

修改 `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs` 中的 `mime_for`：

```rust
"xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
"xls" => "application/vnd.ms-excel",
"xlsm" => "application/vnd.ms-excel.sheet.macroEnabled.12",
"xlsb" => "application/vnd.ms-excel.sheet.binary.macroEnabled.12",
"ods" => "application/vnd.oasis.opendocument.spreadsheet",
```

`prompt_with_attachments` 与线协议结构体无需改动。

### 5.2 桌面端附件白名单

修改 `desktop/src/lib/attachmentLimits.ts` 中的 `ATTACHMENT_EXTENSIONS`，追加：
`"xlsx"`, `"xls"`, `"xlsm"`, `"xlsb"`, `"ods"`。

`useComposerActions.ts` 的文件选择器和 `attachmentProblem` 均直接消费 `ATTACHMENT_EXTENSIONS`，无需额外改动。

### 5.3 依赖与 MSRV

在 `yi-agent-rs/crates/yi-agent-tools/Cargo.toml` 添加 `calamine`（开启 `dates` feature）。改动依赖后按项目规范检查非可选依赖图的最高 MSRV，若高于当前 `rust-version = "1.89"` 则同步更新 `yi-agent-rs/Cargo.toml` 并通过 `just ci` 验证。

---

## 6. 测试策略

### 6.1 `yi-agent-tools` 单元测试（`spreadsheet.rs` + `read_document.rs`）
- **核心解析**：使用真实 `.xlsx` 测试样例覆盖多 sheet 目录、中文表头与内容、整数/浮点/布尔/日期/公式缓存值/公式错误值、单元格内含 `|` 和换行符、空 sheet。
- **分页与过滤**：
  - 默认读取触发 200 行上限与截断提示。
  - 传入 `sheet` 精确过滤单表。
  - 传入 `rows: "201-250"` 分页读取并验证第 1 行表头自动保留。
  - 多 sheet 场景下传入 `rows` 超出某张小表的行数时，不阻断大表读取。
- **错误路径**：
  - 未知 `sheet` 报错并列出可用工作表名。
  - 指定单表时 `rows` 越界报错。
  - 非法 `rows` 语法（`"0"`、`"10-5"`、`"abc"`）报错。
  - 损坏字节报错。
- **多格式分流**：准备轻量 `.xls` 与 `.ods` 测试夹具，验证 `open_workbook_auto_from_rs` 端到端通过 `read_document` 读取成功。

### 6.2 `yi-agent-app-server` 单元测试（`attachments.rs`）
- 验证 `xlsx` / `xls` / `xlsm` / `xlsb` / `ods` 在 `store_attachment` / `mime_for` 中产出预期 MIME。

### 6.3 桌面端单元测试（`desktop/src/lib/attachmentLimits.test.ts`）
- 验证 5 种扩展名通过 `attachmentProblem` 且 `pendingKindFromPath` 返回 `"document"`。
