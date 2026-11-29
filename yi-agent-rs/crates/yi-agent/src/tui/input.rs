use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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

/// Number of CJK characters a single word-jump consumes.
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

/// Self-implemented single-line input editor (no reedline).
#[derive(Debug, Clone)]
pub struct InputLine {
    pub buffer: String,
    /// Byte offset of cursor within buffer.
    pub cursor: usize,
    pub history: Vec<String>,
    /// None = editing current line; Some(i) = browsing history[i].
    pub history_idx: Option<usize>,
    /// Saved current line when browsing history.
    saved_current: String,
    /// Preferred display column for repeated visual Up/Down; cleared by any
    /// non-vertical cursor movement or edit.
    preferred_col: Option<usize>,
}

impl Default for InputLine {
    fn default() -> Self {
        Self::new()
    }
}

impl InputLine {
    pub fn new() -> Self {
        Self {
            buffer: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            saved_current: String::new(),
            preferred_col: None,
        }
    }

    /// Returns true if the key was consumed by the editor.
    pub fn handle_key(&mut self, key: KeyEvent) -> InputAction {
        match key.code {
            KeyCode::Char(c)
                if key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT =>
            {
                self.insert_char(c);
                InputAction::Consumed
            }
            KeyCode::Backspace => {
                self.backspace();
                InputAction::Consumed
            }
            KeyCode::Delete => {
                self.delete();
                InputAction::Consumed
            }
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
            KeyCode::Home | KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                self.cursor = 0;
                self.preferred_col = None;
                InputAction::Consumed
            }
            KeyCode::End | KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                self.cursor = self.buffer.len();
                self.preferred_col = None;
                InputAction::Consumed
            }
            KeyCode::Up => {
                self.history_prev();
                InputAction::Consumed
            }
            KeyCode::Down => {
                self.history_next();
                InputAction::Consumed
            }
            KeyCode::Enter => {
                if !self.buffer.trim().is_empty() {
                    InputAction::Submit
                } else {
                    InputAction::Consumed
                }
            }
            _ => InputAction::NotHandled,
        }
    }

    pub fn insert_char(&mut self, c: char) {
        self.preferred_col = None;
        let byte_idx = self.cursor;
        self.buffer.insert(byte_idx, c);
        self.cursor += c.len_utf8();
    }

    pub fn insert_str(&mut self, text: &str) {
        self.preferred_col = None;
        self.buffer.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    pub fn backspace(&mut self) {
        self.preferred_col = None;
        if self.cursor == 0 {
            return;
        }
        let prev = self.buffer[..self.cursor]
            .char_indices()
            .last()
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.buffer.replace_range(prev..self.cursor, "");
        self.cursor = prev;
    }

    pub fn delete(&mut self) {
        self.preferred_col = None;
        if self.cursor >= self.buffer.len() {
            return;
        }
        let next = self.buffer[self.cursor..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| self.cursor + i)
            .unwrap_or(self.buffer.len());
        self.buffer.replace_range(self.cursor..next, "");
    }

    pub fn move_left(&mut self) {
        self.preferred_col = None;
        if self.cursor == 0 {
            return;
        }
        let prev = self.buffer[..self.cursor]
            .char_indices()
            .last()
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.cursor = prev;
    }

    pub fn move_right(&mut self) {
        self.preferred_col = None;
        if self.cursor >= self.buffer.len() {
            return;
        }
        let next = self.buffer[self.cursor..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| self.cursor + i)
            .unwrap_or(self.buffer.len());
        self.cursor = next;
    }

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
        for (count, (idx, ch)) in (1usize..).zip(iter) {
            if char_class(ch) != cls {
                break;
            }
            if cls == CharClass::Cjk && count >= CJK_WORD_STEP {
                break;
            }
            pos = idx;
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
        for (count, (rel_idx, ch)) in (1usize..).zip(iter) {
            if char_class(ch) != cls {
                break;
            }
            if cls == CharClass::Cjk && count >= CJK_WORD_STEP {
                break;
            }
            pos = start + rel_idx + ch.len_utf8();
        }
        self.cursor = pos;
    }

    fn locate_cursor_row(rows: &[VisualRow], cursor: usize) -> usize {
        for (idx, row) in rows.iter().enumerate() {
            if cursor >= row.start
                && (cursor < row.end || (row.is_segment_end && cursor == row.end))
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

    /// Land the cursor on `target_row`, preserving the desired visual column.
    ///
    /// `preferred_col` is captured from the current row on the first hop of a
    /// vertical run and reused on later hops; otherwise the column is read from
    /// the live cursor so an intervening horizontal move resets it. Shared by
    /// `move_up_visual` / `move_down_visual` so the two cannot drift apart.
    fn land_on_row(&mut self, cur_row: VisualRow, target_row: VisualRow) {
        let clamped_cursor = self.cursor.clamp(cur_row.start, cur_row.end);
        let cur_col = cur_row.leading_col
            + UnicodeWidthStr::width(&self.buffer[cur_row.start..clamped_cursor]);
        let target_col = self.preferred_col.unwrap_or(cur_col);
        self.preferred_col = Some(target_col);
        self.cursor = Self::cursor_byte_for_col(&self.buffer, target_row, target_col);
    }

    /// Move cursor up by one visual row. Returns `false` if already on row 0.
    pub fn move_up_visual(&mut self, area_width: u16, prefix_width: usize) -> bool {
        let rows = layout_input_rows(&self.buffer, area_width, prefix_width);
        let row_idx = Self::locate_cursor_row(&rows, self.cursor);
        if row_idx == 0 {
            return false;
        }
        self.land_on_row(rows[row_idx], rows[row_idx - 1]);
        true
    }

    /// Move cursor down by one visual row. Returns `false` if already on the last row.
    pub fn move_down_visual(&mut self, area_width: u16, prefix_width: usize) -> bool {
        let rows = layout_input_rows(&self.buffer, area_width, prefix_width);
        let row_idx = Self::locate_cursor_row(&rows, self.cursor);
        if row_idx + 1 >= rows.len() {
            return false;
        }
        self.land_on_row(rows[row_idx], rows[row_idx + 1]);
        true
    }

    pub fn history_prev(&mut self) {
        self.preferred_col = None;
        if self.history.is_empty() {
            return;
        }
        if self.history_idx.is_none() {
            self.saved_current = self.buffer.clone();
            self.history_idx = Some(self.history.len() - 1);
        } else if let Some(i) = self.history_idx {
            if i > 0 {
                self.history_idx = Some(i - 1);
            } else {
                return;
            }
        }
        if let Some(i) = self.history_idx {
            self.buffer = self.history[i].clone();
            self.cursor = self.buffer.len();
        }
    }

    pub fn history_next(&mut self) {
        self.preferred_col = None;
        match self.history_idx {
            None => {}
            Some(i) => {
                if i + 1 >= self.history.len() {
                    self.history_idx = None;
                    self.buffer = std::mem::take(&mut self.saved_current);
                } else {
                    self.history_idx = Some(i + 1);
                    self.buffer = self.history[i + 1].clone();
                }
                self.cursor = self.buffer.len();
            }
        }
    }

    /// Consume the current buffer as submitted text, push to history.
    pub fn take_submitted(&mut self) -> String {
        self.preferred_col = None;
        let text = std::mem::take(&mut self.buffer);
        self.cursor = 0;
        self.history_idx = None;
        self.saved_current.clear();
        if !text.trim().is_empty() {
            self.history.push(text.clone());
        }
        text
    }

    pub fn clear(&mut self) {
        self.preferred_col = None;
        self.buffer.clear();
        self.cursor = 0;
        self.history_idx = None;
        self.saved_current.clear();
    }

    /// Replace the buffer with `text`, placing the cursor at the end and
    /// clearing any remembered vertical column.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.preferred_col = None;
        self.buffer = text.into();
        self.cursor = self.buffer.len();
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputAction {
    Consumed,
    Submit,
    NotHandled,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn key_ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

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

        assert_eq!(
            inp.handle_key(key_alt(KeyCode::Left)),
            InputAction::Consumed
        );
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

    #[test]
    fn insert_and_backspace_basic() {
        let mut inp = InputLine::new();
        inp.insert_char('h');
        inp.insert_char('i');
        assert_eq!(inp.buffer, "hi");
        assert_eq!(inp.cursor, 2);
        inp.backspace();
        assert_eq!(inp.buffer, "h");
        assert_eq!(inp.cursor, 1);
    }

    #[test]
    fn cursor_left_right() {
        let mut inp = InputLine::new();
        inp.buffer = "abc".into();
        inp.cursor = 3;
        inp.move_left();
        assert_eq!(inp.cursor, 2);
        inp.move_left();
        inp.move_left();
        assert_eq!(inp.cursor, 0);
        inp.move_left();
        assert_eq!(inp.cursor, 0);
        inp.move_right();
        assert_eq!(inp.cursor, 1);
    }

    #[test]
    fn insert_in_middle() {
        let mut inp = InputLine::new();
        inp.buffer = "ac".into();
        inp.cursor = 1;
        inp.insert_char('b');
        assert_eq!(inp.buffer, "abc");
        assert_eq!(inp.cursor, 2);
    }

    #[test]
    fn insert_str_in_middle() {
        let mut inp = InputLine::new();
        inp.buffer = "ac".into();
        inp.cursor = 1;
        inp.insert_str("b");
        assert_eq!(inp.buffer, "abc");
        assert_eq!(inp.cursor, 2);
    }

    #[test]
    fn insert_str_handles_multibyte_text_and_newlines() {
        let mut inp = InputLine::new();
        inp.buffer = "你好".into();
        inp.cursor = "你".len();
        inp.insert_str("\nworld");
        assert_eq!(inp.buffer, "你\nworld好");
        assert_eq!(inp.cursor, "你\nworld".len());
    }

    #[test]
    fn insert_str_advances_by_utf8_payload_length() {
        let mut inp = InputLine::new();
        inp.buffer = "你好".into();
        inp.cursor = "你".len();
        inp.insert_str("\n世界");
        assert_eq!(inp.buffer, "你\n世界好");
        assert_eq!(inp.cursor, "你\n世界".len());
    }

    #[test]
    fn insert_str_into_empty_buffer_tracks_utf8_length() {
        let mut inp = InputLine::new();
        inp.insert_str("粘贴");
        assert_eq!(inp.buffer, "粘贴");
        assert_eq!(inp.cursor, "粘贴".len());
    }

    #[test]
    fn delete_key() {
        let mut inp = InputLine::new();
        inp.buffer = "abc".into();
        inp.cursor = 1;
        inp.delete();
        assert_eq!(inp.buffer, "ac");
        assert_eq!(inp.cursor, 1);
    }

    #[test]
    fn utf8_boundary_backspace() {
        let mut inp = InputLine::new();
        inp.buffer = "你好".into();
        inp.cursor = "你好".len();
        inp.backspace();
        assert_eq!(inp.buffer, "你");
        assert_eq!(inp.cursor, 3);
    }

    #[test]
    fn history_navigation() {
        let mut inp = InputLine::new();
        inp.history = vec!["first".into(), "second".into()];
        inp.history_prev();
        assert_eq!(inp.buffer, "second");
        inp.history_prev();
        assert_eq!(inp.buffer, "first");
        inp.history_prev();
        assert_eq!(inp.buffer, "first");
        inp.history_next();
        assert_eq!(inp.buffer, "second");
        inp.history_next();
        assert_eq!(inp.history_idx, None);
    }

    #[test]
    fn history_saves_current() {
        let mut inp = InputLine::new();
        inp.history = vec!["old".into()];
        inp.insert_char('n');
        inp.history_prev();
        assert_eq!(inp.buffer, "old");
        inp.history_next();
        assert_eq!(inp.buffer, "n");
    }

    #[test]
    fn take_submitted_pushes_history() {
        let mut inp = InputLine::new();
        inp.buffer = "hello".into();
        let text = inp.take_submitted();
        assert_eq!(text, "hello");
        assert_eq!(inp.history, vec!["hello"]);
        assert!(inp.is_empty());
    }

    #[test]
    fn take_submitted_ignores_empty() {
        let mut inp = InputLine::new();
        inp.buffer = "   ".into();
        let text = inp.take_submitted();
        assert_eq!(text, "   ");
        assert!(
            inp.history.is_empty(),
            "whitespace-only should not be saved"
        );
    }

    #[test]
    fn handle_key_enter_submits() {
        let mut inp = InputLine::new();
        inp.buffer = "hi".into();
        let action = inp.handle_key(key(KeyCode::Enter));
        assert_eq!(action, InputAction::Submit);
    }

    #[test]
    fn handle_key_enter_empty_does_not_submit() {
        let mut inp = InputLine::new();
        let action = inp.handle_key(key(KeyCode::Enter));
        assert_eq!(action, InputAction::Consumed);
    }

    #[test]
    fn handle_key_ctrl_a_home() {
        let mut inp = InputLine::new();
        inp.buffer = "abc".into();
        inp.cursor = 3;
        inp.handle_key(key_ctrl('a'));
        assert_eq!(inp.cursor, 0);
    }

    #[test]
    fn handle_key_ctrl_e_end() {
        let mut inp = InputLine::new();
        inp.buffer = "abc".into();
        inp.cursor = 0;
        inp.handle_key(key_ctrl('e'));
        assert_eq!(inp.cursor, 3);
    }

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
        // Width 20, prefix 2, short segments => 3 rows, no soft wrap:
        //   row 0: "12345678"  leading_col 2 (has the `"> "` prefix)
        //   row 1: ""          leading_col 0 (empty middle line)
        //   row 2: "abcdefghij" leading_col 0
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
    fn cursor_byte_for_col_always_lands_on_a_char_boundary() {
        // A single double-width row `中中中` (chars at bytes 0/3/6, widths 2/2/2).
        // The visual move must never split a multibyte char: every returned byte
        // is a valid `str` boundary, so slicing on the cursor cannot panic. We
        // sweep every target column across the row width (6) to lock that in.
        let mut inp = InputLine::new();
        inp.buffer = "中中中".into();
        let row = layout_input_rows(&inp.buffer, 40, 0)[0];

        for target_col in 0..=6usize {
            let byte = InputLine::cursor_byte_for_col(&inp.buffer, row, target_col);
            assert!(
                inp.buffer.is_char_boundary(byte),
                "target_col {target_col} -> byte {byte} split a char"
            );
            assert!(
                (row.start..=row.end).contains(&byte),
                "target_col {target_col} -> byte {byte} escaped the row"
            );
        }

        // Concretely: an even boundary lands on the char that *starts* there,
        // which is what keeps a vertical run from jittering between neighbours.
        assert_eq!(
            InputLine::cursor_byte_for_col(&inp.buffer, row, 2),
            3,
            "col 2 is the start of the 2nd char"
        );
        assert_eq!(
            InputLine::cursor_byte_for_col(&inp.buffer, row, 4),
            6,
            "col 4 is the start of the 3rd char"
        );
        // Odd columns fall strictly inside a double-width char (distance 1 from
        // both edges); ties break toward the char's leading edge (<= target).
        assert_eq!(
            InputLine::cursor_byte_for_col(&inp.buffer, row, 1),
            0,
            "col 1 inside 1st char breaks tie to leading edge"
        );
        assert_eq!(
            InputLine::cursor_byte_for_col(&inp.buffer, row, 3),
            3,
            "col 3 inside 2nd char breaks tie to leading edge"
        );
        // Past the row's display width: segment-end clamps to `row.end`, while
        // a soft-wrapped row clamps to the last char's start byte.
        assert_eq!(
            InputLine::cursor_byte_for_col(&inp.buffer, row, 20),
            row.end,
            "segment-end row clamps past-end column to row.end"
        );
        let wrapped = layout_input_rows("中中中中", 4, 0);
        assert!(!wrapped[0].is_segment_end);
        assert_eq!(
            InputLine::cursor_byte_for_col("中中中中", wrapped[0], 20),
            3,
            "soft-wrapped row clamps past-end column to last char start, not row.end"
        );
    }

    #[test]
    fn move_word_on_whitespace_only_reaches_buffer_edges() {
        let mut inp = InputLine::new();
        inp.buffer = "    \t  ".into();
        inp.cursor = 3;
        inp.move_word_left();
        assert_eq!(inp.cursor, 0);

        inp.cursor = 2;
        inp.move_word_right();
        assert_eq!(inp.cursor, inp.buffer.len());
    }

    #[test]
    fn alt_b_f_ignore_extra_modifiers_and_set_text_clears_preferred_col() {
        let mut inp = InputLine::new();
        inp.buffer = "alpha beta".into();
        inp.cursor = inp.buffer.len();

        // Ctrl+Alt+b / Shift+Alt+f must not trigger Alt+b / Alt+f word jump.
        let ctrl_alt_b = KeyEvent::new(
            KeyCode::Char('b'),
            KeyModifiers::ALT | KeyModifiers::CONTROL,
        );
        assert_eq!(inp.handle_key(ctrl_alt_b), InputAction::NotHandled);
        assert_eq!(inp.cursor, inp.buffer.len());

        let shift_alt_f =
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT | KeyModifiers::SHIFT);
        inp.cursor = 0;
        assert_eq!(inp.handle_key(shift_alt_f), InputAction::NotHandled);
        assert_eq!(inp.cursor, 0);

        // Remember a large preferred_col via vertical move, then replace via set_text.
        inp.buffer = "1234567890\nabcdefghij".into();
        inp.cursor = inp.buffer.len(); // col 10 on row 1
        assert!(inp.move_up_visual(40, 2));
        assert!(inp.preferred_col.is_some());

        inp.set_text("a\nb");
        assert_eq!(inp.buffer, "a\nb");
        assert_eq!(inp.cursor, 3);
        assert!(inp.preferred_col.is_none());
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
        assert_eq!(
            inp.cursor, 3,
            "lands on last char 'd' of soft-wrapped row 0"
        );
        assert!(!inp.move_up_visual(6, 2), "now on row 0");
    }
}
