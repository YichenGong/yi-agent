# TUI Input Cursor Navigation (Visual Up/Down + Alt+Left/Right) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable visual-line `Up`/`Down` cursor navigation (falling back to history scrolling at top/bottom edge) and `Alt+Left/Right` (plus `Alt+b`/`Alt+f`) fast word/CJK-chunk cursor jumping in the TUI input editor.

**Architecture:** Extract a shared `layout_input_rows` function in `yi-agent-rs/crates/yi-agent/src/tui/input.rs` that mirrors `wrap_input_buffer_with_cursor`'s newline and display-width wrapping. `InputLine` uses `layout_input_rows` plus a `preferred_col: Option<usize>` field for `move_up_visual`/`move_down_visual`, and adds `move_word_left`/`move_word_right` (ASCII/identifier word jump, 4-char CJK jump, punctuation chunk jump). `app.rs` reuses `layout_input_rows` for input rendering and routes unmodified `Up`/`Down` to visual cursor movement before falling back to history scrolling.

**Tech Stack:** Rust, `crossterm`, `ratatui`, `unicode-width`, `cargo nextest` / `just ci`.

## Global Constraints

- Never modify `main` directly; work in a dedicated git worktree and branch.
- Run `cargo fmt --all` and `just ci` (in `yi-agent-rs/`) before committing final changes.
- `layout_input_rows` must produce identical line breaks and cursor-row ownership as existing `wrap_input_buffer_with_cursor` (including `INPUT_PREFIX_WIDTH = 2`, CJK double-width wrapping, explicit `'\n'`, and soft-wrap boundaries).
- Unmodified `Up`/`Down` in main view: move cursor vertically within input first; only scroll history when cursor is already on row 0 (for `Up`) or the last row (for `Down`), including empty/single-line input.
- `Alt+Left` and `Alt+b` call `move_word_left`; `Alt+Right` and `Alt+f` call `move_word_right`. Unmodified `Left`/`Right` remain single-character movement.
- CJK jump step is `const CJK_WORD_STEP: usize = 4`.
- Do not alter `Home`/`End`, `Ctrl+A`/`Ctrl+E`, `PageUp`/`PageDown`, `Ctrl+U`/`Ctrl+D`, or `Shift+Up`/`Shift+Down`.

---

### Task 1: Shared Visual Row Layout and Visual Up/Down Cursor Movement in `tui/input.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/input.rs`

**Interfaces:**
- Consumes: `unicode_width::UnicodeWidthChar`, `unicode_width::UnicodeWidthStr`
- Produces:
  - `pub struct VisualRow { pub start: usize, pub end: usize, pub leading_col: usize, pub is_segment_end: bool }`
  - `pub fn layout_input_rows(buffer: &str, area_width: u16, prefix_width: usize) -> Vec<VisualRow>`
  - `InputLine::move_up_visual(&mut self, area_width: u16, prefix_width: usize) -> bool`
  - `InputLine::move_down_visual(&mut self, area_width: u16, prefix_width: usize) -> bool`

- [ ] **Step 1: Write failing unit tests for `layout_input_rows` and visual Up/Down navigation**

Append the following tests inside `#[cfg(test)] mod tests` in `yi-agent-rs/crates/yi-agent/src/tui/input.rs`:

```rust
    #[test]
    fn layout_input_rows_handles_empty_newlines_ascii_and_cjk() {
        let empty = layout_input_rows("", 20, 2);
        assert_eq!(
            empty,
            vec![VisualRow {
                start: 0,
                end: 0,
                leading_col: 2,
                is_segment_end: true,
            }]
        );

        // Width 6, prefix 2 => first_avail = 4, cont_avail = 6
        let wrapped = layout_input_rows("abcdefghij", 6, 2);
        assert_eq!(
            wrapped,
            vec![
                VisualRow {
                    start: 0,
                    end: 4,
                    leading_col: 2,
                    is_segment_end: false,
                },
                VisualRow {
                    start: 4,
                    end: 10,
                    leading_col: 0,
                    is_segment_end: true,
                },
            ]
        );

        // Explicit newlines preserve empty middle line
        let nl = layout_input_rows("ab\n\ncd", 20, 2);
        assert_eq!(nl.len(), 3);
        assert_eq!((nl[0].start, nl[0].end, nl[0].is_segment_end), (0, 2, true));
        assert_eq!((nl[1].start, nl[1].end, nl[1].is_segment_end), (3, 3, true));
        assert_eq!((nl[2].start, nl[2].end, nl[2].is_segment_end), (4, 6, true));

        // CJK double-width: width 7, prefix 2 => first_avail = 5 (fits 2 CJK = 4 cols)
        let cjk = layout_input_rows("你好世界", 7, 2);
        assert_eq!(cjk.len(), 2);
        assert_eq!(&"你好世界"[cjk[0].start..cjk[0].end], "你好");
        assert!(!cjk[0].is_segment_end);
        assert_eq!(&"你好世界"[cjk[1].start..cjk[1].end], "世界");
        assert!(cjk[1].is_segment_end);
    }

    #[test]
    fn move_up_and_down_visual_returns_false_at_edges() {
        let mut inp = InputLine::new();
        assert!(!inp.move_up_visual(20, 2));
        assert!(!inp.move_down_visual(20, 2));

        inp.buffer = "single line".into();
        inp.cursor = 3;
        assert!(!inp.move_up_visual(20, 2));
        assert!(!inp.move_down_visual(20, 2));
        assert_eq!(inp.cursor, 3);
    }

    #[test]
    fn move_up_and_down_visual_across_wrapped_rows_and_preserves_preferred_col() {
        // Width 10, prefix 2 => row 0: "12345678" (cols 2..10), row 1: "abcdefghij" (cols 0..10), row 2: "xy"
        let mut inp = InputLine::new();
        inp.buffer = "12345678\n\nabcdefghij".into();
        // Put cursor at 'f' (index 5 in row 2 => visual_col 5)
        inp.cursor = inp.buffer.find('f').unwrap();

        // Move up to empty row 1
        assert!(inp.move_up_visual(20, 2));
        assert_eq!(inp.cursor, 9, "lands on empty middle line");

        // Move up to row 0: target_col = 5, leading_col = 2 => rel_target = 3 => '4' (byte 3)
        assert!(inp.move_up_visual(20, 2));
        assert_eq!(inp.cursor, 3, "preserves preferred_col across empty row");

        // Already at top row => returns false
        assert!(!inp.move_up_visual(20, 2));
        assert_eq!(inp.cursor, 3);

        // Move down twice returns to 'f'
        assert!(inp.move_down_visual(20, 2));
        assert_eq!(inp.cursor, 9);
        assert!(inp.move_down_visual(20, 2));
        assert_eq!(inp.cursor, inp.buffer.find('f').unwrap());

        // Already at bottom row => returns false
        assert!(!inp.move_down_visual(20, 2));

        // Horizontal movement clears preferred_col
        inp.move_left(); // now on 'e' (col 4)
        assert!(inp.move_up_visual(20, 2));
        assert!(inp.move_up_visual(20, 2));
        assert_eq!(inp.cursor, 2, "new preferred_col 4 -> rel_target 2 -> '3'");
    }

    #[test]
    fn move_up_onto_soft_wrapped_row_does_not_snap_back_to_next_row() {
        // Width 6, prefix 2 => row 0: "abcd" (soft-wrap, cols 2..6), row 1: "efghij" (cols 0..6)
        let mut inp = InputLine::new();
        inp.buffer = "abcdefghij".into();
        // Put cursor at end of row 1 (col 6)
        inp.cursor = inp.buffer.len();
        assert!(inp.move_up_visual(6, 2));
        // Must land inside row 0 (< 4), not at byte 4 (which belongs to row 1)
        assert_eq!(inp.cursor, 3, "lands on last char 'd' of soft-wrapped row 0");
        assert!(!inp.move_up_visual(6, 2), "now on row 0");
    }
```

- [ ] **Step 2: Run unit tests to verify they fail to compile**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/layout_input_rows|move_up_and_down_visual|move_up_onto_soft_wrapped/)'
```
Expected: FAIL (compile error: `VisualRow`, `layout_input_rows`, `move_up_visual`, `move_down_visual` not defined).

- [ ] **Step 3: Implement `VisualRow`, `layout_input_rows`, `preferred_col`, `move_up_visual`, `move_down_visual`**

In `yi-agent-rs/crates/yi-agent/src/tui/input.rs`:

1. Add `use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};` at the top.
2. Add `VisualRow` and `layout_input_rows`:

```rust
/// One visual (wrapped) row of an input buffer.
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

/// Split `buffer` into visual rows using the exact same newline and display-width
/// wrapping rules as the input renderer.
pub fn layout_input_rows(buffer: &str, area_width: u16, prefix_width: usize) -> Vec<VisualRow> {
    if buffer.is_empty() {
        return vec![VisualRow {
            start: 0,
            end: 0,
            leading_col: prefix_width,
            is_segment_end: true,
        }];
    }

    let first_avail = (area_width as usize).saturating_sub(prefix_width).max(1);
    let cont_avail = (area_width as usize).max(1);
    let mut rows = Vec::new();
    let mut segment_start = 0usize;

    for segment in buffer.split('\n') {
        let mut chunk_start = segment_start;
        let mut current_width = 0usize;

        for (rel_idx, ch) in segment.char_indices() {
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            let avail = if rows.is_empty() {
                first_avail
            } else {
                cont_avail
            };
            let abs_idx = segment_start + rel_idx;
            if current_width + ch_width > avail && abs_idx > chunk_start {
                let leading_col = if rows.is_empty() { prefix_width } else { 0 };
                rows.push(VisualRow {
                    start: chunk_start,
                    end: abs_idx,
                    leading_col,
                    is_segment_end: false,
                });
                chunk_start = abs_idx;
                current_width = 0;
            }
            current_width += ch_width;
        }

        let leading_col = if rows.is_empty() { prefix_width } else { 0 };
        rows.push(VisualRow {
            start: chunk_start,
            end: segment_start + segment.len(),
            leading_col,
            is_segment_end: true,
        });
        segment_start += segment.len() + 1;
    }

    rows
}
```

3. Add `preferred_col: Option<usize>` to `InputLine` (initialized to `None` in `new()`), and clear `self.preferred_col = None;` in `insert_char`, `insert_str`, `backspace`, `delete`, `move_left`, `move_right`, `Home`/`End` (`Ctrl+A`/`Ctrl+E`), `history_prev`, `history_next`, `take_submitted`, and `clear`.

4. Add private helpers `locate_cursor_row` / `cursor_byte_for_col` and public methods `move_up_visual` / `move_down_visual` on `InputLine`:

```rust
    fn locate_cursor_row(rows: &[VisualRow], cursor: usize) -> usize {
        for (idx, row) in rows.iter().enumerate() {
            if cursor >= row.start && (cursor < row.end || (row.is_segment_end && cursor == row.end))
            {
                return idx;
            }
        }
        rows.len().saturating_sub(1)
    }

    fn cursor_byte_for_col(buffer: &str, row: VisualRow, target_col: usize) -> usize {
        if target_col <= row.leading_col || row.start == row.end {
            return row.start;
        }
        let rel_target = target_col - row.leading_col;
        let slice = &buffer[row.start..row.end];
        let mut acc_width = 0usize;
        let mut best_byte = row.start;
        let mut best_dist = rel_target;

        for (rel_idx, ch) in slice.char_indices() {
            let abs_idx = row.start + rel_idx;
            let dist = acc_width.abs_diff(rel_target);
            if dist < best_dist || (dist == best_dist && acc_width <= rel_target) {
                best_dist = dist;
                best_byte = abs_idx;
            }
            acc_width += UnicodeWidthChar::width(ch).unwrap_or(0);
        }

        if row.is_segment_end {
            let dist = acc_width.abs_diff(rel_target);
            if dist < best_dist || (dist == best_dist && acc_width <= rel_target) {
                best_byte = row.end;
            }
        }
        best_byte
    }

    /// Move cursor up by one visual row. Returns `false` if already on row 0.
    pub fn move_up_visual(&mut self, area_width: u16, prefix_width: usize) -> bool {
        let rows = layout_input_rows(&self.buffer, area_width, prefix_width);
        let row_idx = Self::locate_cursor_row(&rows, self.cursor);
        if row_idx == 0 {
            return false;
        }
        let cur_row = rows[row_idx];
        let clamped_cursor = self.cursor.clamp(cur_row.start, cur_row.end);
        let cur_col = cur_row.leading_col
            + UnicodeWidthStr::width(&self.buffer[cur_row.start..clamped_cursor]);
        let target_col = self.preferred_col.unwrap_or(cur_col);
        self.preferred_col = Some(target_col);
        self.cursor = Self::cursor_byte_for_col(&self.buffer, rows[row_idx - 1], target_col);
        true
    }

    /// Move cursor down by one visual row. Returns `false` if already on the last row.
    pub fn move_down_visual(&mut self, area_width: u16, prefix_width: usize) -> bool {
        let rows = layout_input_rows(&self.buffer, area_width, prefix_width);
        let row_idx = Self::locate_cursor_row(&rows, self.cursor);
        if row_idx + 1 >= rows.len() {
            return false;
        }
        let cur_row = rows[row_idx];
        let clamped_cursor = self.cursor.clamp(cur_row.start, cur_row.end);
        let cur_col = cur_row.leading_col
            + UnicodeWidthStr::width(&self.buffer[cur_row.start..clamped_cursor]);
        let target_col = self.preferred_col.unwrap_or(cur_col);
        self.preferred_col = Some(target_col);
        self.cursor = Self::cursor_byte_for_col(&self.buffer, rows[row_idx + 1], target_col);
        true
    }
```

- [ ] **Step 4: Run unit tests to verify they pass**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/tui::input::tests/)'
```
Expected: PASS (all `tui::input::tests` green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/input.rs
git commit -m "feat(tui): add shared input visual row layout and Up/Down cursor movement"
```

---

### Task 2: Fast Word / CJK-Chunk Navigation (`Alt+Left/Right` & `Alt+b/f`) in `tui/input.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/input.rs`

**Interfaces:**
- Consumes: `InputLine` (`preferred_col`, `cursor`, `buffer`)
- Produces:
  - `InputLine::move_word_left(&mut self)`
  - `InputLine::move_word_right(&mut self)`
  - `InputLine::handle_key` handling `Alt+Left`, `Alt+Right`, `Alt+b`, `Alt+f`.

- [ ] **Step 1: Write failing unit tests for word/CJK-chunk navigation and Alt keybindings**

Append the following tests inside `#[cfg(test)] mod tests` in `yi-agent-rs/crates/yi-agent/src/tui/input.rs`:

```rust
    fn key_alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    #[test]
    fn move_word_left_and_right_ascii_identifiers_and_punct() {
        let mut inp = InputLine::new();
        inp.buffer = "hello   foo_bar, baz!".into();
        inp.cursor = inp.buffer.len();

        inp.move_word_left(); // before '!'
        assert_eq!(&inp.buffer[inp.cursor..], "!");
        inp.move_word_left(); // before "baz"
        assert_eq!(&inp.buffer[inp.cursor..], "baz!");
        inp.move_word_left(); // before ','
        assert_eq!(&inp.buffer[inp.cursor..], ", baz!");
        inp.move_word_left(); // before "foo_bar"
        assert_eq!(&inp.buffer[inp.cursor..], "foo_bar, baz!");
        inp.move_word_left(); // before "hello"
        assert_eq!(inp.cursor, 0);
        inp.move_word_left(); // clamp at 0
        assert_eq!(inp.cursor, 0);

        inp.move_word_right(); // after "hello"
        assert_eq!(&inp.buffer[..inp.cursor], "hello");
        inp.move_word_right(); // skip spaces, after "foo_bar"
        assert_eq!(&inp.buffer[..inp.cursor], "hello   foo_bar");
        inp.move_word_right(); // after ","
        assert_eq!(&inp.buffer[..inp.cursor], "hello   foo_bar,");
        inp.move_word_right(); // skip space, after "baz"
        assert_eq!(&inp.buffer[..inp.cursor], "hello   foo_bar, baz");
        inp.move_word_right(); // after "!"
        assert_eq!(inp.cursor, inp.buffer.len());
        inp.move_word_right(); // clamp at len
        assert_eq!(inp.cursor, inp.buffer.len());
    }

    #[test]
    fn move_word_left_and_right_cjk_uses_step_of_four_and_mixed_text() {
        let mut inp = InputLine::new();
        inp.buffer = "一二三四五六七八九十".into(); // 10 CJK chars
        inp.cursor = 0;

        inp.move_word_right();
        assert_eq!(&inp.buffer[..inp.cursor], "一二三四");
        inp.move_word_right();
        assert_eq!(&inp.buffer[..inp.cursor], "一二三四五六七八");
        inp.move_word_right();
        assert_eq!(inp.cursor, inp.buffer.len(), "remaining 2 chars");

        inp.move_word_left();
        assert_eq!(&inp.buffer[inp.cursor..], "七八九十");
        inp.move_word_left();
        assert_eq!(&inp.buffer[inp.cursor..], "三四五六七八九十");
        inp.move_word_left();
        assert_eq!(inp.cursor, 0, "remaining 2 chars");

        // Mixed Chinese + English identifier + Chinese
        inp.buffer = "请帮我把 handle_key 函数优化一下".into();
        inp.cursor = 0;
        inp.move_word_right();
        assert_eq!(&inp.buffer[..inp.cursor], "请帮我把");
        inp.move_word_right();
        assert_eq!(&inp.buffer[..inp.cursor], "请帮我把 handle_key");
        inp.move_word_right();
        assert_eq!(&inp.buffer[..inp.cursor], "请帮我把 handle_key 函数优化");
        inp.move_word_right();
        assert_eq!(inp.cursor, inp.buffer.len());
    }

    #[test]
    fn handle_key_routes_alt_arrows_and_alt_b_f_to_word_jump() {
        let mut inp = InputLine::new();
        inp.buffer = "alpha beta gamma".into();
        inp.cursor = inp.buffer.len();

        assert_eq!(inp.handle_key(key_alt(KeyCode::Left)), InputAction::Consumed);
        assert_eq!(&inp.buffer[inp.cursor..], "gamma");

        assert_eq!(
            inp.handle_key(key_alt(KeyCode::Char('b'))),
            InputAction::Consumed
        );
        assert_eq!(&inp.buffer[inp.cursor..], "beta gamma");

        assert_eq!(
            inp.handle_key(key_alt(KeyCode::Right)),
            InputAction::Consumed
        );
        assert_eq!(&inp.buffer[..inp.cursor], "alpha beta");

        assert_eq!(
            inp.handle_key(key_alt(KeyCode::Char('f'))),
            InputAction::Consumed
        );
        assert_eq!(inp.cursor, inp.buffer.len());
    }
```

- [ ] **Step 2: Run unit tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/move_word_|handle_key_routes_alt/)'
```
Expected: FAIL (`move_word_left` / `move_word_right` not defined).

- [ ] **Step 3: Implement `CharClass`, `move_word_left`, `move_word_right`, and `handle_key` Alt branches**

In `yi-agent-rs/crates/yi-agent/src/tui/input.rs`:

1. Add `CJK_WORD_STEP`, `CharClass`, `is_cjk`, and `char_class`:

```rust
const CJK_WORD_STEP: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Cjk,
    Word,
    Punct,
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2FA1F}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}'
    )
}

fn char_class(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Whitespace
    } else if is_cjk(c) {
        CharClass::Cjk
    } else if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}
```

2. Add `move_word_left` and `move_word_right` on `InputLine`:

```rust
    pub fn move_word_left(&mut self) {
        self.preferred_col = None;
        if self.cursor == 0 {
            return;
        }
        let mut iter = self.buffer[..self.cursor].char_indices().rev();
        let mut first = None;
        for (idx, ch) in iter.by_ref() {
            let cls = char_class(ch);
            if cls != CharClass::Whitespace {
                first = Some((idx, cls));
                break;
            }
        }
        let Some((mut pos, cls)) = first else {
            self.cursor = 0;
            return;
        };
        let mut count = 1usize;
        for (idx, ch) in iter {
            if char_class(ch) != cls {
                break;
            }
            if cls == CharClass::Cjk && count >= CJK_WORD_STEP {
                break;
            }
            pos = idx;
            count += 1;
        }
        self.cursor = pos;
    }

    pub fn move_word_right(&mut self) {
        self.preferred_col = None;
        if self.cursor >= self.buffer.len() {
            return;
        }
        let start = self.cursor;
        let mut iter = self.buffer[start..].char_indices();
        let mut first = None;
        for (rel_idx, ch) in iter.by_ref() {
            let cls = char_class(ch);
            if cls != CharClass::Whitespace {
                first = Some((start + rel_idx + ch.len_utf8(), cls));
                break;
            }
        }
        let Some((mut pos, cls)) = first else {
            self.cursor = self.buffer.len();
            return;
        };
        let mut count = 1usize;
        for (rel_idx, ch) in iter {
            if char_class(ch) != cls {
                break;
            }
            if cls == CharClass::Cjk && count >= CJK_WORD_STEP {
                break;
            }
            pos = start + rel_idx + ch.len_utf8();
            count += 1;
        }
        self.cursor = pos;
    }
```

3. Update `InputLine::handle_key` match arms (before generic `KeyCode::Left` / `KeyCode::Right`):

```rust
            KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
                self.move_word_left();
                InputAction::Consumed
            }
            KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
                self.move_word_right();
                InputAction::Consumed
            }
            KeyCode::Char('b') if key.modifiers == KeyModifiers::ALT => {
                self.move_word_left();
                InputAction::Consumed
            }
            KeyCode::Char('f') if key.modifiers == KeyModifiers::ALT => {
                self.move_word_right();
                InputAction::Consumed
            }
            KeyCode::Left => {
                self.move_left();
                InputAction::Consumed
            }
            KeyCode::Right => {
                self.move_right();
                InputAction::Consumed
            }
```

- [ ] **Step 4: Run unit tests to verify they pass**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/tui::input::tests/)'
```
Expected: PASS (all `tui::input::tests` green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/input.rs
git commit -m "feat(tui): support Alt+Left/Right and Alt+b/f fast cursor jump"
```

---

### Task 3: Reuse `layout_input_rows` in Renderer and Wire Up/Down Routing in `tui/app.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes: `crate::tui::input::layout_input_rows`, `InputLine::move_up_visual`, `InputLine::move_down_visual`
- Produces:
  - `ViewContext.input_width: u16`
  - `wrap_input_buffer_with_cursor` backed by `layout_input_rows`
  - `handle_key` and `handle_side_key` routing unmodified `Up`/`Down` to visual cursor movement first with fallback.

- [ ] **Step 1: Write failing integration tests in `tui/app.rs`**

Add tests in `yi-agent-rs/crates/yi-agent/src/tui/app.rs` (`#[cfg(test)] mod tests`) verifying:
1. Multiline input: unmodified `Up` moves cursor up inside `input` without scrolling `history`; pressing `Up` again at row 0 falls back to scrolling `history` up.
2. Multiline input: unmodified `Down` moves cursor down inside `input` without scrolling `history`; pressing `Down` again at the bottom row falls back to scrolling `history` down.
3. Side view (`handle_side_key`): unmodified `Up`/`Down` moves cursor across wrapped rows in `side.input`.

```rust
    #[test]
    fn up_down_moves_multiline_input_cursor_before_scrolling_history() {
        let mut input = InputLine::new();
        input.buffer = "first line\nsecond line".into();
        input.cursor = input.buffer.len(); // on row 1 (last row)

        let mut history = HistoryState::new();
        for i in 0..30 {
            history.push(
                HistoryCell::UserMessage {
                    text: format!("msg {i}"),
                },
                80,
            );
        }
        let mut popup = None;
        let channels = test_channels();
        let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut queued = crate::tui::queued::DeliveredInterjections::new();
        let mut pending_quit = false;
        let workdir = std::path::PathBuf::from(".");
        let mcp = std::sync::Arc::new(yi_agent_mcp::McpManager::new());
        let config = TuiConfigSnapshot::default();
        let cost_tracker = CostTracker::new();
        let catalog = yi_agent_runtime::models::ModelCatalog::default();

        let dispatch = |key: KeyEvent,
                        input: &mut InputLine,
                        history: &mut HistoryState,
                        popup: &mut Option<CommandPopup>,
                        queued: &mut crate::tui::queued::DeliveredInterjections,
                        pending_quit: &mut bool| {
            handle_key(
                key,
                &mut KeyContext {
                    view: ViewContext {
                        input,
                        history,
                        popup,
                        max_scroll_offset: 20,
                        history_width: 80,
                        history_height: 10,
                        input_width: 40,
                        cost_tracker: &cost_tracker,
                    },
                    runtime: RuntimeContext {
                        channels: &channels,
                        is_running: &is_running,
                        queued,
                        pending_quit,
                        workdir: &workdir,
                        mcp: &mcp,
                        config: &config,
                    },
                    model: ModelContext {
                        model: "test-model",
                        current_model_ref: None,
                        catalog: &catalog,
                        current_effort: None,
                        effort_source: EffortSource::None,
                    },
                },
            );
        };

        // Press Up: moves cursor from row 1 to row 0, history does NOT scroll
        dispatch(
            make_key(KeyCode::Up, KeyModifiers::NONE),
            &mut input,
            &mut history,
            &mut popup,
            &mut queued,
            &mut pending_quit,
        );
        assert!(input.cursor <= "first line".len(), "cursor moved to row 0");
        assert_eq!(history.scroll_offset, 0, "history did not scroll");

        // Press Up again at row 0: falls back to scrolling history up
        let row0_cursor = input.cursor;
        dispatch(
            make_key(KeyCode::Up, KeyModifiers::NONE),
            &mut input,
            &mut history,
            &mut popup,
            &mut queued,
            &mut pending_quit,
        );
        assert_eq!(input.cursor, row0_cursor, "cursor stays on row 0");
        assert_eq!(history.scroll_offset, 1, "history scrolled up by 1");

        // Press Down: moves cursor from row 0 to row 1, history stays at 1
        dispatch(
            make_key(KeyCode::Down, KeyModifiers::NONE),
            &mut input,
            &mut history,
            &mut popup,
            &mut queued,
            &mut pending_quit,
        );
        assert!(input.cursor > "first line".len(), "cursor moved back to row 1");
        assert_eq!(history.scroll_offset, 1, "history did not scroll down yet");

        // Press Down again at last row: falls back to scrolling history down
        dispatch(
            make_key(KeyCode::Down, KeyModifiers::NONE),
            &mut input,
            &mut history,
            &mut popup,
            &mut queued,
            &mut pending_quit,
        );
        assert_eq!(history.scroll_offset, 0, "history scrolled down to 0");
    }
```

- [ ] **Step 2: Run the new test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(up_down_moves_multiline_input_cursor_before_scrolling_history)'
```
Expected: FAIL (`ViewContext` has no field `input_width`).

- [ ] **Step 3: Refactor `wrap_input_buffer_with_cursor` to use `layout_input_rows` and wire `Up`/`Down` routing**

In `yi-agent-rs/crates/yi-agent/src/tui/app.rs`:

1. Add `input_width: u16` to `ViewContext` (around line 4361).
   - In `run_loop` (`handle_key` call around line 1986), pass `input_width: layout.chunks[0].width` (the terminal width used by `compute_layout` / `render_input`).
   - In all existing test `ViewContext { ... }` literals in `app.rs`, add `input_width: 80,`.
2. In `handle_key` (around lines 4601-4609):

```rust
        KeyCode::Up if key.modifiers.is_empty() => {
            if !ctx
                .view
                .input
                .move_up_visual(ctx.view.input_width, INPUT_PREFIX_WIDTH)
            {
                ctx.view.history.scroll_up(1, ctx.view.max_scroll_offset);
            }
            return KeyOutcome::None;
        }
        KeyCode::Down if key.modifiers.is_empty() => {
            if !ctx
                .view
                .input
                .move_down_visual(ctx.view.input_width, INPUT_PREFIX_WIDTH)
            {
                ctx.view.history.scroll_down(1);
            }
            return KeyOutcome::None;
        }
```

3. In `handle_side_key` (around line 3987), add `input_width: u16` parameter (pass `layout.chunks[0].width` at line 1903 and `80` in existing `handle_side_key` tests) and handle unmodified `Up`/`Down` before `side.input.handle_key(key)`:

```rust
        KeyCode::Up if key.modifiers.is_empty() => {
            if side.input.move_up_visual(input_width, INPUT_PREFIX_WIDTH) {
                return KeyOutcome::None;
            }
        }
        KeyCode::Down if key.modifiers.is_empty() => {
            if side.input.move_down_visual(input_width, INPUT_PREFIX_WIDTH) {
                return KeyOutcome::None;
            }
        }
```

4. Refactor `wrap_input_buffer_with_cursor` (around line 6291) to build lines directly from `crate::tui::input::layout_input_rows(buffer, area_width, INPUT_PREFIX_WIDTH)`:

```rust
fn wrap_input_buffer_with_cursor(
    buffer: &str,
    cursor: usize,
    prefix: &Span<'static>,
    area_width: u16,
) -> (Vec<Line<'static>>, usize) {
    let cursor_style = Style::new().add_modifier(Modifier::REVERSED);

    let build_spans =
        |text: &str, chunk_start: usize, is_segment_end: bool| -> (Vec<Span<'static>>, bool) {
            let cursor_rel = cursor.checked_sub(chunk_start);
            match cursor_rel {
                Some(rel) if rel < text.len() || (is_segment_end && rel == text.len()) => {
                    let before = &text[..rel];
                    let after = &text[rel..];
                    if after.is_empty() {
                        (
                            vec![
                                Span::raw(before.to_string()),
                                Span::styled(" ", cursor_style),
                            ],
                            true,
                        )
                    } else {
                        let (cursor_char, rest) = after
                            .char_indices()
                            .next()
                            .map(|(i, c)| (&after[..i + c.len_utf8()], &after[i + c.len_utf8()..]))
                            .unwrap_or(("", after));
                        (
                            vec![
                                Span::raw(before.to_string()),
                                Span::styled(cursor_char.to_string(), cursor_style),
                                Span::raw(rest.to_string()),
                            ],
                            true,
                        )
                    }
                }
                _ => (vec![Span::raw(text.to_string())], false),
            }
        };

    let rows = crate::tui::input::layout_input_rows(buffer, area_width, INPUT_PREFIX_WIDTH);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(rows.len());
    let mut cursor_row: Option<usize> = None;

    for (idx, row) in rows.iter().enumerate() {
        let text = &buffer[row.start..row.end];
        let (spans, has_cursor) = build_spans(text, row.start, row.is_segment_end);
        if has_cursor {
            cursor_row = Some(idx);
        }
        let mut all_spans = if idx == 0 {
            vec![prefix.clone()]
        } else {
            Vec::new()
        };
        all_spans.extend(spans);
        lines.push(Line::from(all_spans));
    }

    let resolved_cursor_row = cursor_row.unwrap_or_else(|| lines.len().saturating_sub(1));
    (lines, resolved_cursor_row)
}
```

- [ ] **Step 4: Run targeted and crate-level tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/up_down_moves_multiline_input|long_multiline_input|compute_input_height|tui::input::tests/)'
```
Expected: PASS.

Then run the full `yi-agent` crate test suite:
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
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "feat(tui): route Up/Down to visual input cursor before history scroll"
```
