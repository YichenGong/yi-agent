# TUI 输入框光标上下移动与 Alt+左右加速移动设计

## 背景与问题

在 TUI 输入框中输入长文本（多行折行或包含显式换行）时，光标导航存在两处明显瓶颈：

1. **不支持在输入框内上下移动**：无修饰键的 `Up` / `Down` 在 `app.rs` 的 `handle_key` 中直接被拦截为对话历史区滚动，用户无法跨视觉行上下移动光标，只能用 `Left` / `Right` 逐字符挪动。
2. **左右移动速度慢**：`InputLine::handle_key` 对 `Left` / `Right` 不区分修饰键，始终按单字符步进；在 macOS 上常用的 `Option(Alt) + Left/Right`（以及 macOS Terminal.app 默认发送的 `ESC b` / `ESC f`）没有加速效果。

## 目标

1. **上下移动（`Up` / `Down`）**：
   - 在输入框有多行（自动折行或显式 `\n`）时，无修饰键的 `Up` / `Down` 优先在输入框的视觉行之间移动光标。
   - 当光标已在输入框第 0 行继续按 `Up`、或在最后一行继续按 `Down`（包括输入框为空或只有 1 行）时，回退执行对话历史区滚动（`history.scroll_up(1, max_scroll_offset)` / `history.scroll_down(1)`）。
   - 旁支会话（`handle_side_key`）的输入框同步支持视觉行上下移动；到顶/底时保持原有历史切换或无操作行为不破坏。
   - 连续上下移动经过短行或空行时，记住期望视觉列（`preferred_col`），不丢失水平位置。
   - 输入框折行逻辑与渲染函数 `wrap_input_buffer_with_cursor` 共用同一套布局计算，杜绝 CJK 双宽字符、首行 `"> "` 前缀（宽度 2）与软折行边界处的行列漂移。
2. **加速左右移动（`Alt/Option + Left/Right` 与 `Alt+b` / `Alt+f`）**：
   - 兼容 `KeyModifiers::ALT` 修饰的 `Left` / `Right`，以及 macOS Terminal 默认 `Option+Left/Right` 产生的 `Alt+b` / `Alt+f`。
   - 英文/数字/下划线按词边界整词跳转；连续中文（CJK 表意文字）按固定步长 **4 个字**跳转；标点按连续标点段跳转；跳跃前自动跳过相邻空白字符。
   - 无修饰键的 `Left` / `Right` 保持单字符移动不变。

## 架构与详细设计

### 1. 共享视觉行布局（`yi-agent-rs/crates/yi-agent/src/tui/input.rs`）

抽取纯函数与数据结构，供 `InputLine` 上下导航与 `app.rs` 的 `wrap_input_buffer_with_cursor` 共用：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisualRow {
    /// Start byte offset in `buffer`.
    pub start: usize,
    /// End byte offset in `buffer` (exclusive; excludes trailing `'\n'`).
    pub end: usize,
    /// Display columns occupied before this row's text (prefix width on row 0, 0 on continuation rows).
    pub leading_col: usize,
    /// True if this row ends at `'\n'` or end-of-buffer; false if it ended via soft-wrap.
    pub is_segment_end: bool,
}

pub fn layout_input_rows(buffer: &str, area_width: u16, prefix_width: usize) -> Vec<VisualRow>
```

布局规则（与现有 `wrap_input_buffer_with_cursor` 逐字符等价）：
- `first_avail = (area_width as usize).saturating_sub(prefix_width).max(1)`
- `cont_avail = (area_width as usize).max(1)`
- 空 `buffer` 返回单行：`VisualRow { start: 0, end: 0, leading_col: prefix_width, is_segment_end: true }`。
- 非空 `buffer` 先按 `'\n'` 切段，段内逐字符累加 `UnicodeWidthChar::width(ch).unwrap_or(0)`：
  - 第 0 行可用宽为 `first_avail`、`leading_col = prefix_width`；后续所有行可用宽为 `cont_avail`、`leading_col = 0`。
  - 当 `current_width + ch_width > avail && row_start < ch_byte_idx` 时，产出一个 `is_segment_end: false` 的软折行，并以当前字符开启新行。
  - 每段结束产出最后一个 `is_segment_end: true` 的行（即使该段为空，也保留空行）。

`app.rs` 中的 `wrap_input_buffer_with_cursor` 改为直接遍历 `layout_input_rows(buffer, area_width, INPUT_PREFIX_WIDTH)` 生成 `Vec<Line<'static>>` 与 `cursor_row`，彻底消除两套折行逻辑分叉。

### 2. 光标视觉行定位与上下移动（`tui/input.rs`）

在 `InputLine` 中新增字段：
- `preferred_col: Option<usize>`（初始 `None`）。

定位当前光标所在行与视觉列：
- 按顺序扫描 `rows`，找到第一行满足：
  `cursor >= row.start && (cursor < row.end || (row.is_segment_end && cursor == row.end))`
  （若未命中则回退到最后一行）。
  这一判定与 `wrap_input_buffer_with_cursor` 的 `build_spans` 完全一致：软折行边界 `cursor == row.end` 归属下一行行首。
- 当前屏幕列 `visual_col = row.leading_col + display_width(&buffer[row.start..cursor])`。

方法签名：
```rust
pub fn move_up_visual(&mut self, area_width: u16, prefix_width: usize) -> bool
pub fn move_down_visual(&mut self, area_width: u16, prefix_width: usize) -> bool
```

落点计算（将光标落到目标行 `target_row` 中最接近 `target_col` 的合法字符位置）：
- 若 `target_col <= target_row.leading_col`，落点为 `target_row.start`。
- 否则记 `rel_target = target_col - target_row.leading_col`，遍历 `buffer[target_row.start..target_row.end]` 的字符及其显示宽度 `w`：
  - 对非段尾软折行（`!target_row.is_segment_end`），最大合法光标位置是该行最后一个字符的起始字节（若落到 `target_row.end` 会归属下一行行首，导致上下移动卡住）。
  - 对段尾行（`target_row.is_segment_end`），最大合法光标位置是 `target_row.end`（可在行尾之后继续输入）。
  - 找到累积显示宽度最接近 `rel_target` 的候选位置（距离相等时取不超出 `rel_target` 的位置；单个双宽字符跨过 `rel_target` 时按距离更近一侧取舍）。
- 边界与 `preferred_col`：
  - `move_up_visual` 在 `row_idx == 0` 时返回 `false`（不改 `cursor`，不改 `preferred_col`）。
  - `move_down_visual` 在 `row_idx + 1 >= rows.len()` 时返回 `false`（不改 `cursor`，不改 `preferred_col`）。
  - 移动成功时将 `self.preferred_col = Some(target_col)`，更新 `self.cursor`，返回 `true`。
  - 所有非上下移动操作（`insert_char`、`insert_str`、`backspace`、`delete`、`move_left`、`move_right`、`move_word_left`、`move_word_right`、Home/End、`history_prev`、`history_next`、`take_submitted`、`clear`）都将 `self.preferred_col = None`。

### 3. `Alt+左/右` 加速移动（`tui/input.rs`）

常量：
- `const CJK_WORD_STEP: usize = 4;`

字符分类函数 `char_class(c: char) -> CharClass`：
- `Whitespace`: `c.is_whitespace()`
- `Cjk`: 覆盖 CJK 表意文字区段：
  - `\u{3400}..=\u{4DBF}`（CJK Extension A）
  - `\u{4E00}..=\u{9FFF}`（CJK Unified Ideographs）
  - `\u{F900}..=\u{FAFF}`（CJK Compatibility Ideographs）
  - `\u{20000}..=\u{2FA1F}`（CJK Extensions B-F / Compatibility Supplement）
  - `\u{3040}..=\u{30FF}`（Hiragana / Katakana）
  - `\u{AC00}..=\u{D7AF}`（Hangul Syllables）
- `Word`: 非 CJK 且 `c.is_alphanumeric() || c == '_'`
- `Punct`: 其余字符（含中英文标点、符号）

方法签名：
```rust
pub fn move_word_left(&mut self)
pub fn move_word_right(&mut self)
```

算法：
- **`move_word_left`**：
  1. `self.preferred_col = None;`
  2. 若 `self.cursor == 0`，直接返回。
  3. 取 `self.buffer[..self.cursor].char_indices().rev()`：
     - 先跳过所有 `Whitespace`（若全部都是空白则 `self.cursor = 0` 返回）。
     - 记首个非空白字符的类别为 `cls`，起始位置为该字符的字节索引 `pos`。
     - 若 `cls == CharClass::Cjk`：继续向左消耗连续 `Cjk` 字符，总共最多消耗 `CJK_WORD_STEP`（4）个字符，每步更新 `pos`。
     - 否则（`Word` 或 `Punct`）：继续向左消耗所有连续同类字符，每步更新 `pos`。
     - `self.cursor = pos;`
- **`move_word_right`**：
  1. `self.preferred_col = None;`
  2. 若 `self.cursor >= self.buffer.len()`，直接返回。
  3. 取 `self.buffer[self.cursor..].char_indices()`（相对偏移加上 `self.cursor`）：
     - 先跳过所有 `Whitespace`（若剩余全是空白则 `self.cursor = self.buffer.len()` 返回）。
     - 记首个非空白字符的类别为 `cls`，消耗它并更新 `pos` 为其结束字节。
     - 若 `cls == CharClass::Cjk`：继续向右消耗连续 `Cjk` 字符，总共最多消耗 `CJK_WORD_STEP`（4）个字符，每步更新 `pos`。
     - 否则（`Word` 或 `Punct`）：继续向右消耗所有连续同类字符，每步更新 `pos`。
     - `self.cursor = pos;`

按键匹配（`InputLine::handle_key`）：
- `KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT)` -> `self.move_word_left()`
- `KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT)` -> `self.move_word_right()`
- `KeyCode::Char('b') if key.modifiers == KeyModifiers::ALT` -> `self.move_word_left()`
- `KeyCode::Char('f') if key.modifiers == KeyModifiers::ALT` -> `self.move_word_right()`
- 无 `ALT` 修饰的 `KeyCode::Left` / `KeyCode::Right` 保持 `self.move_left()` / `self.move_right()`。

### 4. 按键路由集成（`yi-agent-rs/crates/yi-agent/src/tui/app.rs`）

- `ViewContext` 新增 `input_width: u16` 字段（在 `run_loop` 调用点传入 `layout.chunks[0].width` 或输入区对应宽度 `area.width`，即与 `compute_input_height` / `render_input` 使用的 `input_width = area.width` 完全一致；现有测试构造点传入 `80`）。
- 在 `handle_key` 中无弹窗、无审批拦截后的无修饰键分支：
  ```rust
  KeyCode::Up if key.modifiers.is_empty() => {
      if !ctx.view.input.move_up_visual(ctx.view.input_width, INPUT_PREFIX_WIDTH) {
          ctx.view.history.scroll_up(1, ctx.view.max_scroll_offset);
      }
      return KeyOutcome::None;
  }
  KeyCode::Down if key.modifiers.is_empty() => {
      if !ctx.view.input.move_down_visual(ctx.view.input_width, INPUT_PREFIX_WIDTH) {
          ctx.view.history.scroll_down(1);
      }
      return KeyOutcome::None;
  }
  ```
- 在 `handle_side_key` 中增加 `input_width: u16` 参数（从 `layout.chunks[0].width` / 终端宽度传入，或由调用点传入 `terminal_width`），无修饰键 `Up`/`Down` 优先走 `side.input.move_up_visual` / `move_down_visual`，返回 `false` 时再交给 `side.input.handle_key(key)`。

## 不在本次范围内

- 不改变 `Home`/`End`、`Ctrl+A`/`Ctrl+E`、`PageUp`/`PageDown`、`Ctrl+U`/`Ctrl+D`、`Shift+Up`/`Shift+Down` 现有绑定。
- 不引入选区高亮（`Shift+Left/Right`）或按词删除（`Alt+Backspace`），保持聚焦与 YAGNI。

## 验证标准

1. `input.rs` 单元测试覆盖：
   - 视觉行布局：ASCII、CJK 双宽、显式 `\n`、空输入、软折行边界。
   - 上下移动：单行返回 `false`；多行上下落点正确；首行 `prefix_width = 2` 对齐；经由空行/短行保持 `preferred_col`；水平移动/编辑清空 `preferred_col`。
   - 词/快进跳转：英文单词、下划线标识符、纯中文（4 字步长、余数 < 4）、中英标点混排、多空格、首尾边界、多字节 UTF-8 字符安全。
   - `handle_key`：`Alt+Left/Right`、`Alt+b/f` 与无修饰 `Left/Right`。
2. `app.rs` 测试覆盖：
   - `wrap_input_buffer_with_cursor` 重构后所有既有输入渲染/滚动测试全绿。
   - 新增集成测试：多行输入时 `Up`/`Down` 优先在输入框内移动且不滚历史；到达输入首行/末行再按 `Up`/`Down` 回退滚动历史；空输入时直接滚历史。
3. `cd yi-agent-rs && cargo fmt --all && just ci` 全绿。
