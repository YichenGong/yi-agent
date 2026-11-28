# TUI 历史区滚动条贴底对齐设计

## 问题

TUI 历史区滚动条在 `yi-agent-rs/crates/yi-agent/src/tui/history.rs` 中通过 `ratatui::widgets::Scrollbar` 渲染。当前实现存在两处导致视觉位置与用户直觉不符的问题：

1. **滑块无法触底**：向 `ScrollbarState::new(...)` 传入了总行数 `total`，而 `ratatui 0.29` 的 `Scrollbar::part_lengths` 将 `content_length` 视为"最大滚动位置 + 1"：
   ```
   max_position          = content_length - 1
   max_viewport_position = max_position + viewport_length
   ```
   历史区滚动到底部时（`scroll_offset == 0`），实际传入的 `top_origin_position` 为 `max_offset = total - visible_height`，严格小于 `total - 1`。因此 `end_position = total < max_viewport_position = total - 1 + visible_height`，滑块下方总会空出一段轨道；内容刚超出视口几行时，滑块甚至停留在上半段。
2. **首尾箭头占位**：未覆盖 `ratatui` 默认的 `▲` / `▼` 箭头符号，轨道上下各少 1 行，滑块贴顶/贴底时也无法对齐历史区首行/末行。

## 目标

- 内容位于最底部（`scroll_offset == 0`）时，滑块 `█` 的末行精确落在历史区最后一行（`area.height - 1`）。
- 内容位于最顶部（`scroll_offset == max_offset`）时，滑块 `█` 的首行精确落在历史区第一行（`0`）。
- 去掉 `▲` / `▼` 首尾箭头，整个滚动条列仅包含空白轨道 `" "` 与滑块 `"█"`。
- 滑块长度按 `visible_height / total` 成比例缩放（最少 1 行）。

## 改动方案

### 渲染逻辑

文件：`yi-agent-rs/crates/yi-agent/src/tui/history.rs`（`HistoryView::render` 的 `if show_scrollbar` 分支）

```rust
if show_scrollbar {
    let max_offset = total.saturating_sub(visible_height);
    let top_origin_position = max_offset.saturating_sub(effective_offset);
    let mut scrollbar_state = ScrollbarState::new(max_offset.saturating_add(1))
        .viewport_content_length(visible_height)
        .position(top_origin_position);
    Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .thumb_symbol("█")
        .track_symbol(Some(" "))
        .begin_symbol(None)
        .end_symbol(None)
        .render(area, buf, &mut scrollbar_state);
}
```

数学验证（当 `show_scrollbar` 为真时，`total > visible_height` 且 `max_offset >= 1`）：
- `content_length = max_offset + 1` -> `max_position = max_offset`
- `max_viewport_position = max_offset + visible_height = total`
- 无首尾箭头 -> `track_length = area.height`
- 在最底部（`effective_offset == 0`，`top_origin_position == max_offset`）：
  `end_position = max_offset + visible_height = total = max_viewport_position`，因此 `thumb_end = track_length`，滑块覆盖至 `area.height - 1`。
- 在最顶部（`effective_offset == max_offset`，`top_origin_position == 0`）：
  `start_position = 0`，因此 `thumb_start = 0`，滑块从第 `0` 行开始。

### 影响范围

- 仅涉及 `HistoryView::render` 的滚动条渲染；`text_width` 预留、滚动状态机（`scroll_offset` 仍以底部为 0）、鼠标/键盘滚动逻辑均不变。
- 全局搜索确认 `yi-agent-rs/crates` 中没有其他 `Scrollbar` 实例。

### 测试

文件：`yi-agent-rs/crates/yi-agent/src/tui/history.rs`

1. 更新 `render_overflow_reserves_rightmost_column_for_scrollbar`：断言滚动条列仅包含 `" "` 或 `"█"`（不再包含 `"▲"` / `"▼"`）。
2. 更新 `scrollbar_uses_top_origin_while_history_offset_uses_bottom_origin`：
   - 底部（`scroll_offset == 0`）滑块末行精确为 `area.height - 1`（原为 `3`，现为 `4`）。
   - 顶部（`scroll_offset == max_offset`）滑块首行精确为 `0`（原为 `1`，现为 `0`）。
3. 新增边界测试 `scrollbar_reaches_bottom_edge_for_slight_and_large_overflow`：
   - 轻微溢出（内容比视口多 1 行）：底部贴 `area.height - 1`，顶部贴 `0`。
   - 大量溢出（例如 200 行，视口高 10 行）：底部依然精确贴 `area.height - 1`，顶部贴 `0`。
