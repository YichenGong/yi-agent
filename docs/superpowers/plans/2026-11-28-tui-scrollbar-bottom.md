# TUI Scrollbar Bottom Alignment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align the TUI history scrollbar thumb to the exact bottom row when `scroll_offset == 0` and the exact top row when scrolled to the top, while removing the `▲`/`▼` arrow caps.

**Architecture:** `HistoryView::render` in `yi-agent-rs/crates/yi-agent/src/tui/history.rs` renders the sole TUI scrollbar via `ratatui::widgets::Scrollbar` (ratatui 0.29.0). Passing `max_offset.saturating_add(1)` as `ScrollbarState`'s `content_length` makes ratatui's internal `max_viewport_position` equal `total`, and clearing `.begin_symbol(None).end_symbol(None)` gives the thumb the full `area.height` track.

**Tech Stack:** Rust, `ratatui` 0.29.0, `cargo nextest` / `cargo test`.

## Global Constraints

- Do not modify `main` directly; work in a dedicated git worktree and branch.
- Run `cargo fmt --all` and `just ci` (in `yi-agent-rs/`) before committing/merging code changes.
- Only change scrollbar rendering in `HistoryView::render`; keep `text_width` reservation, `scroll_offset` bottom-origin semantics, and mouse/keyboard scrolling unchanged.
- Bottom edge (`scroll_offset == 0`): thumb last row must be `area.height - 1`.
- Top edge (`scroll_offset == max_offset`): thumb first row must be `0`.
- Scrollbar column must only contain `" "` and `"█"` (no `"▲"` or `"▼"`).

---

### Task 1: Align TUI History Scrollbar to Track Edges and Remove Arrow Caps

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/history.rs:1425-1435`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/history.rs:3352-3391`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/history.rs:3458-3505`

**Interfaces:**
- Consumes: `HistoryView::render` (`yi-agent-rs/crates/yi-agent/src/tui/history.rs:1355`)
- Produces: Bottom-aligned and top-aligned `Scrollbar` rendering without arrow caps in `HistoryView::render`.

- [ ] **Step 1: Update existing scrollbar tests and add edge-case test (TDD red phase)**

In `yi-agent-rs/crates/yi-agent/src/tui/history.rs`:

1. In `render_overflow_reserves_rightmost_column_for_scrollbar` (around line 3386), tighten the allowed symbol check so arrows are forbidden:

```rust
        for y in 0..5 {
            let symbol = buffer[(19, y)].symbol();
            assert!(
                matches!(symbol, " " | "█"),
                "history text must not use the scrollbar column at row {y}: {symbol:?}"
            );
        }
```

2. In `scrollbar_uses_top_origin_while_history_offset_uses_bottom_origin` (around lines 3490-3505), update expected bottom/top rows from `3`/`1` to `4`/`0`:

```rust
        let bottom_rows = thumb_rows(&state);
        assert_eq!(
            bottom_rows.last(),
            Some(&4),
            "offset zero puts thumb flush with the bottom row"
        );

        let text_width = state.text_width(20, 5);
        state.scroll_offset = state.max_scroll_offset(text_width, 5);
        let top_rows = thumb_rows(&state);
        assert_eq!(
            top_rows.first(),
            Some(&0),
            "max offset puts thumb flush with the top row"
        );
```

3. Right after `scrollbar_uses_top_origin_while_history_offset_uses_bottom_origin`, add `scrollbar_reaches_bottom_edge_for_slight_and_large_overflow`:

```rust
    #[test]
    fn scrollbar_reaches_bottom_edge_for_slight_and_large_overflow() {
        let thumb_rows = |state: &HistoryState, width: u16, height: u16| {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    frame.render_widget(
                        HistoryView {
                            state,
                            width: area.width,
                            theme: TuiTheme::DARK,
                        },
                        area,
                    );
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let col = width - 1;
            for y in 0..height {
                let sym = buf[(col, y)].symbol();
                assert!(
                    matches!(sym, " " | "█"),
                    "unexpected scrollbar symbol at row {y}: {sym:?}"
                );
            }
            (0..height)
                .filter(|&y| buf[(col, y)].symbol() == "█")
                .collect::<Vec<_>>()
        };

        // Slight overflow: 1 line taller than the viewport.
        let mut slight = HistoryState::new();
        for row in 0..4 {
            slight.push(
                HistoryCell::UserMessage {
                    text: format!("row {row}"),
                },
                20,
            );
        }
        let slight_total = slight.total_lines(19);
        assert!(slight_total > 1);
        let slight_height = (slight_total - 1) as u16;
        assert_eq!(
            thumb_rows(&slight, 20, slight_height).last(),
            Some(&(slight_height - 1)),
            "slight overflow at bottom should touch the last row"
        );
        let slight_text_width = slight.text_width(20, slight_height);
        slight.scroll_offset = slight.max_scroll_offset(slight_text_width, slight_height);
        assert_eq!(
            thumb_rows(&slight, 20, slight_height).first(),
            Some(&0),
            "slight overflow at top should touch row 0"
        );

        // Large overflow: 200 cells in a 10-row viewport.
        let mut large = HistoryState::new();
        for row in 0..200 {
            large.push(
                HistoryCell::UserMessage {
                    text: format!("row {row}"),
                },
                20,
            );
        }
        let large_height = 10u16;
        assert_eq!(
            thumb_rows(&large, 20, large_height).last(),
            Some(&(large_height - 1)),
            "large overflow at bottom should touch the last row"
        );
        let large_text_width = large.text_width(20, large_height);
        large.scroll_offset = large.max_scroll_offset(large_text_width, large_height);
        assert_eq!(
            thumb_rows(&large, 20, large_height).first(),
            Some(&0),
            "large overflow at top should touch row 0"
        );
    }
```

- [ ] **Step 2: Run the scrollbar tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/scrollbar/)'
```
Expected: FAIL on `render_overflow_reserves_rightmost_column_for_scrollbar` (arrow symbol `"▲"`/`"▼"`), `scrollbar_uses_top_origin_while_history_offset_uses_bottom_origin` (thumb stops at row 3 instead of 4, starts at row 1 instead of 0), and `scrollbar_reaches_bottom_edge_for_slight_and_large_overflow`.

- [ ] **Step 3: Update `HistoryView::render` scrollbar calculation and symbols**

In `yi-agent-rs/crates/yi-agent/src/tui/history.rs:1425-1435`, replace:

```rust
        if show_scrollbar {
            let max_offset = total.saturating_sub(visible_height);
            let top_origin_position = max_offset.saturating_sub(effective_offset);
            let mut scrollbar_state = ScrollbarState::new(total)
                .viewport_content_length(visible_height)
                .position(top_origin_position);
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .thumb_symbol("█")
                .track_symbol(Some(" "))
                .render(area, buf, &mut scrollbar_state);
        }
```

with:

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

- [ ] **Step 4: Run scrollbar and crate tests to verify they pass**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/scrollbar/)'
```
Expected: PASS (all scrollbar tests green).

Then run the crate test suite:
```bash
cd yi-agent-rs && just test-crate yi-agent
```
Expected: PASS (0 failures).

- [ ] **Step 5: Format, run full CI gate, and commit**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `just ci` exits 0 with all gates green.

Then commit:
```bash
git add yi-agent-rs/crates/yi-agent/src/tui/history.rs
git commit -m "fix(tui): align history scrollbar thumb to bottom and remove arrows"
```
