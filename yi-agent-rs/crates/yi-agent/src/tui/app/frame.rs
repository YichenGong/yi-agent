//! Per-frame geometry: `FramePlan`, layout computation, and the small draw
//! helpers that used to live at the bottom of `mod.rs`.

use super::*;

/// 构造用于渲染的弹窗 widget。
///
/// `height` 是弹窗的行预算（含边框）——布局实际给出的区域，终端被挤压时
/// 可能比弹窗请求的更小。只有窗口内的命令会被画出；渲染器会裁掉其余部分，
/// 所以整表都画会让高亮行在选中项滚出可见区后消失。
pub(crate) fn build_popup_with<'a>(
    popup: &'a CommandPopup,
    height: u16,
    theme: TuiTheme,
) -> Paragraph<'a> {
    let content_height = height.saturating_sub(2) as usize;
    let window = popup.visible(content_height);
    let window_start = popup.window_start(content_height);
    let lines: Vec<Line<'a>> = window
        .iter()
        .enumerate()
        .map(|(i, cmd)| {
            let arguments = SlashCommand::from_name(cmd.name())
                .and_then(|resolved| resolved.argument_usage())
                .map(|usage| format!(" {usage}"))
                .unwrap_or_default();
            let name = format!("/{}{}", cmd.name(), arguments);
            let desc = cmd.description();
            let is_selected = window_start + i == popup.selected_index();
            let style = if is_selected {
                Style::new().bg(theme.sel_bg).fg(theme.sel_fg)
            } else {
                Style::new()
            };
            Line::styled(format!("  {:<12} {}", name, desc), style)
        })
        .collect();

    Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title("命令"))
}

/// The input card, painted for `theme`.
///
/// The card is a contiguous band of `input_bg` three or more rows tall: one
/// blank padding row, the input itself (one or more rows), and one blank
/// padding row. The padding rows carry no characters, so selecting only the
/// middle row with the terminal's native selection copies clean text.
///
/// The foreground is explicit because `input_bg` is a fixed gray in both
/// themes: leaving text at the terminal default would be unreadable when a
/// dark terminal is forced to `YI_AGENT_THEME=light` and vice versa.
pub(crate) fn build_input_line_with(
    input: &InputLine,
    pending_quit: bool,
    area_width: u16,
    area_height: u16,
    theme: TuiTheme,
) -> Paragraph<'static> {
    let prefix = Span::styled(
        "> ",
        Style::new().add_modifier(Modifier::BOLD | Modifier::DIM),
    );
    if pending_quit {
        // Ride the same three-row card: collapsing to one row would make the
        // whole frame jump on Ctrl+C.
        return Paragraph::new(Text::from(vec![
            Line::from(""),
            Line::from(vec![
                prefix,
                Span::styled("再按 Ctrl+C 退出", Style::new().fg(theme.warn)),
            ]),
            Line::from(""),
        ]))
        .style(Style::new().bg(theme.input_bg).fg(theme.fg));
    }
    let (lines, cursor_row) =
        wrap_input_buffer_with_cursor(&input.buffer, input.cursor, &prefix, area_width);
    let visible_rows = area_height.saturating_sub(INPUT_CARD_PADDING * 2).max(1) as usize;
    let window = visible_input_window(&lines, cursor_row, visible_rows);
    let mut padded = Vec::with_capacity(window.len() + 2);
    padded.push(Line::from(""));
    padded.extend(window.iter().cloned());
    padded.push(Line::from(""));
    Paragraph::new(Text::from(padded)).style(Style::new().bg(theme.input_bg).fg(theme.fg))
}

/// Slice `lines` to at most `visible_rows` so the row holding `cursor_row` is
/// always inside the rendered window.
///
/// When the wrapped input exceeds the card's text viewport, anchoring the
/// window to `cursor_row` scrolls earlier lines off the top as the user types
/// at the bottom, and scrolls back up when the cursor moves toward the start.
pub(crate) fn visible_input_window<'a>(
    lines: &'a [Line<'static>],
    cursor_row: usize,
    visible_rows: usize,
) -> &'a [Line<'static>] {
    if lines.len() <= visible_rows || visible_rows == 0 {
        return lines;
    }
    let clamped_cursor = cursor_row.min(lines.len().saturating_sub(1));
    let start = (clamped_cursor + 1).saturating_sub(visible_rows);
    let end = (start + visible_rows).min(lines.len());
    &lines[start..end]
}

/// Number of terminal lines the input card occupies, including its two padding
/// rows.
pub(crate) fn compute_input_height(input: &InputLine, pending_quit: bool, area_width: u16) -> u16 {
    if pending_quit {
        return INPUT_CARD_PADDING * 2 + 1;
    }
    // Derive the height from the exact same wrapping the renderer uses. A
    // `div_ceil(width)` estimate was wrong for explicit newlines and for
    // per-character wrapping, and a too-small height silently hides the
    // overflow rows (the terminal only reserves `height` rows for the input).
    let prefix = Span::raw("> ");
    let lines = wrap_input_buffer(&input.buffer, input.cursor, &prefix, area_width).len() as u16;
    lines + INPUT_CARD_PADDING * 2
}

/// Pre-computed screen layout, shared between the draw closure and the mouse
/// handler so hit-testing uses the exact same chunk rects that were rendered.
#[derive(Clone, Debug)]
pub(crate) struct LayoutInfo {
    /// Vertical chunks: [0]=history, [1]=popup, [2]=status, [3]=queued,
    /// [4]=input card.
    ///
    /// The input card carries its own padding rows, so there is no separate
    /// blank gap above it any more.
    pub(crate) chunks: Vec<ratatui::layout::Rect>,
}

/// Index of the history chunk in [`LayoutInfo::chunks`].
pub(crate) const HISTORY_CHUNK: usize = 0;

/// Index of the input card chunk in [`LayoutInfo::chunks`].
pub(crate) const INPUT_CHUNK: usize = 4;

/// Compute the screen layout from the current terminal size and widget state.
pub(crate) fn compute_layout(
    area: ratatui::layout::Rect,
    input: &InputLine,
    pending_quit: bool,
    popup: &Option<CommandPopup>,
    queued_height: u16,
) -> LayoutInfo {
    let input_width = area.width;
    // Cap the text rows, not the card: the two padding rows are always present
    // so the card keeps its shape once the input starts wrapping a lot.
    let max_height = INPUT_MAX_TEXT_LINES + INPUT_CARD_PADDING * 2;
    let input_height = compute_input_height(input, pending_quit, input_width).min(max_height);
    let popup_height = popup
        .as_ref()
        .map(|p| p.height(area.height) as u16)
        .unwrap_or(0);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),                // history
            Constraint::Length(popup_height),  // popup (0 when none)
            Constraint::Length(1),             // status bar
            Constraint::Length(queued_height), // queued preview
            Constraint::Length(input_height),  // input card (padding included)
        ])
        .split(area);

    LayoutInfo {
        chunks: chunks.to_vec(),
    }
}

/// The queued-message preview rows for a frame, folded to `width`.
///
/// Both plans of a frame render the preview through this one helper so the
/// pre-event measure and the post-event re-render can never disagree about how
/// a line is folded.
pub(crate) fn queued_preview_lines(
    items: &[String],
    width: u16,
    theme: TuiTheme,
) -> Vec<Line<'static>> {
    crate::tui::queued::render_queued_preview_with(items, width, theme)
}

/// Blank padding rows above and below the input text inside the input card.
///
/// The card is deliberately more than one row tall so it reads as a card rather
/// than a stripe. The padding carries no characters, so terminal-native
/// selection over just the middle row copies clean text.
pub(crate) const INPUT_CARD_PADDING: u16 = 1;

/// Maximum number of text rows the input card shows before it stops growing.
pub(crate) const INPUT_MAX_TEXT_LINES: u16 = 6;

/// Width of the `"> "` prefix on the first input row.
pub(crate) const INPUT_PREFIX_WIDTH: usize = 2;

/// Wrap the input buffer into multiple `Line`s so all typed text is visible.
///
/// Only the first line carries the `"> "` prefix. Continuation lines start at
/// column 0 with **no** indent: the two-space indent used to align the cursor
/// column, but it leaked into every copied line as leading whitespace, and
/// terminals do not trim leading spaces on copy. The ragged left edge is the
/// price of clean copy.
///
/// Wrapping is character-based using unicode display width (so CJK / wide chars
/// work). Because the first line is narrower by the prefix, the two row kinds
/// have different capacities.
///
/// The character at `cursor` (byte offset) is rendered with reverse video so
/// the user can see the cursor.
pub(crate) fn wrap_input_buffer(
    buffer: &str,
    cursor: usize,
    prefix: &Span<'static>,
    area_width: u16,
) -> Vec<Line<'static>> {
    wrap_input_buffer_with_cursor(buffer, cursor, prefix, area_width).0
}

/// Like [`wrap_input_buffer`], also returning the 0-based wrapped row index
/// containing `cursor` so the input card can scroll its viewport to keep the
/// cursor visible.
pub(crate) fn wrap_input_buffer_with_cursor(
    buffer: &str,
    cursor: usize,
    prefix: &Span<'static>,
    area_width: u16,
) -> (Vec<Line<'static>>, usize) {
    // Reverse video instead of a hardcoded white block: REVERSED is resolved by
    // the terminal against its own background, so the cursor stays visible on
    // both light and dark themes. A fixed `bg(White)` is 1.00:1 on a white
    // terminal — literally invisible.
    let cursor_style = Style::new().add_modifier(Modifier::REVERSED);

    // Helper to build spans for a chunk of text, applying cursor_style to the
    // character at the cursor byte offset if it falls within this chunk.
    // Returns `(spans, contains_cursor)` (without prefix — caller adds prefix).
    //
    // `is_segment_end` distinguishes a soft-wrapped chunk from the last chunk
    // of a newline-delimited segment: when `cursor == chunk_start + text.len()`
    // at a soft wrap boundary, the cursor belongs to the first char of the
    // *next* wrapped row rather than rendering a duplicate cursor at the end of
    // this row.
    let build_spans =
        |text: &str, chunk_start: usize, is_segment_end: bool| -> (Vec<Span<'static>>, bool) {
            // Note: an empty chunk still needs the cursor render below, so a blank
            // line (or the position after a trailing '\n') can show it.
            // Cursor byte offset relative to chunk start
            let cursor_rel = cursor.checked_sub(chunk_start);
            match cursor_rel {
                Some(rel) if rel < text.len() || (is_segment_end && rel == text.len()) => {
                    // Cursor is at or after chunk start, within or (at segment end)
                    // right after text.
                    let before = &text[..rel];
                    let after = &text[rel..];
                    if after.is_empty() {
                        // Cursor at end of text: render text normally, then a
                        // cursor-styled space to show the cursor position.
                        (
                            vec![
                                Span::raw(before.to_string()),
                                Span::styled(" ", cursor_style),
                            ],
                            true,
                        )
                    } else {
                        // Cursor is on the first char of `after`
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
                _ => {
                    // Cursor not in this chunk
                    (vec![Span::raw(text.to_string())], false)
                }
            }
        };

    // Row breaks come from the same `layout_input_rows` the input editor uses
    // for visual Up/Down movement, so what the renderer draws and where the
    // cursor thinks a row is can never drift apart (CJK double-width, the
    // two-column `"> "` prefix, explicit newlines, soft-wrap boundaries).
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

    // An empty buffer yields one zero-width segment-end row, whose cursor render
    // produces the styled space above, so `lines` is never empty here. Keep the
    // fallback anyway so `cursor_row` is always a valid index.
    let resolved_cursor_row = cursor_row.unwrap_or_else(|| lines.len().saturating_sub(1));
    (lines, resolved_cursor_row)
}

/// Everything one frame needs to know about geometry, shared by rendering,
/// scroll anchoring and key routing.
///
/// Before this existed, a single frame called `compute_layout` up to three
/// times and `text_width` three times. Any of those call sites could disagree
/// with the others, which is how "the mouse scrolled a region the renderer had
/// already moved" bugs happen.
///
/// A frame is planned twice, both times through [`TuiApp::plan_frame`]: once
/// before its agent events land (so event cells are wrapped at the width the
/// frame will paint) and once via [`TuiApp::replan_frame`] after them, so key
/// routing, mouse hit-testing and the draw all read post-event geometry.
pub(crate) struct FramePlan {
    /// The full terminal rect this frame covers.
    #[cfg(test)]
    pub(crate) area: ratatui::layout::Rect,
    pub(crate) layout: LayoutInfo,
    pub(crate) history_width: u16,
    pub(crate) history_height: u16,
    pub(crate) input_width: u16,
    /// Width history text is actually wrapped at (area width minus the
    /// scrollbar column when the content overflows).
    pub(crate) history_text_width: u16,
    /// Largest meaningful scroll offset for the visible history right now.
    pub(crate) max_scroll_offset: usize,
    /// The queued-message preview rows this frame will draw. Planned once from
    /// the pre-promotion queue (to size the event wrap width) and re-rendered
    /// by the replan from the queue's real post-event contents.
    pub(crate) queued_lines: Vec<Line<'static>>,
}

impl TuiApp {
    /// Compute the frame geometry for a frame whose events have not been
    /// applied yet.
    ///
    /// `queued_items` must already exclude the promotions this frame is about
    /// to perform, otherwise the history area would be measured too short and
    /// every cell this frame pushes would be wrapped at the wrong width. The
    /// caller must call [`TuiApp::replan_frame`] once those events have landed,
    /// so the same frame object describes the post-event frame that is drawn.
    pub(crate) fn plan_frame(
        &self,
        area: ratatui::layout::Rect,
        queued_items: &[String],
    ) -> FramePlan {
        let queued_lines = queued_preview_lines(queued_items, area.width, self.env.theme);
        let layout = compute_layout(
            area,
            self.active_input(),
            self.loop_bk.pending_quit,
            &self.popups.popup,
            queued_lines.len() as u16,
        );
        let history_area = layout.chunks[HISTORY_CHUNK];
        let history = self.active_history();
        let history_text_width = history.text_width(history_area.width, history_area.height);
        let max_scroll_offset = history.max_scroll_offset(history_text_width, history_area.height);
        FramePlan {
            #[cfg(test)]
            area,
            history_width: history_area.width,
            history_height: history_area.height,
            input_width: layout.chunks[INPUT_CHUNK].width,
            history_text_width,
            max_scroll_offset,
            queued_lines,
            layout,
        }
    }

    /// Recompute `frame` from the state reached after this frame's events were
    /// applied.
    ///
    /// The pre-event plan sizes history/input/queue from the queue *after* the
    /// promotions this frame performs, which is what the event cells must be
    /// wrapped at. Applying events then changes the queue (a promotion or an
    /// interjection receipt) and grows history, so the frame that key routing,
    /// mouse hit-testing and the draw read has to be recomputed from the
    /// post-event state: `queued_lines` is re-rendered from the queue's real
    /// contents and every geometry field — including `history_text_width`, which
    /// gains or loses the scrollbar column as content crosses the viewport — is
    /// re-derived. Leaving any field derived from pre-event content is the stale
    /// geometry this exists to prevent.
    ///
    /// Must be called before key routing and the draw.
    pub(crate) fn replan_frame(&self, frame: &mut FramePlan, area: ratatui::layout::Rect) {
        let queued_lines =
            queued_preview_lines(self.loop_bk.queued.items(), area.width, self.env.theme);
        let layout = compute_layout(
            area,
            self.active_input(),
            self.loop_bk.pending_quit,
            &self.popups.popup,
            queued_lines.len() as u16,
        );
        let history_area = layout.chunks[HISTORY_CHUNK];
        let history = self.active_history();
        let history_text_width = history.text_width(history_area.width, history_area.height);
        // Carried so a second replan does not need the caller to remember the
        // terminal size; only tests ever read it back.
        #[cfg(test)]
        {
            frame.area = area;
        }
        frame.history_width = history_area.width;
        frame.history_height = history_area.height;
        frame.input_width = layout.chunks[INPUT_CHUNK].width;
        frame.history_text_width = history_text_width;
        frame.max_scroll_offset =
            history.max_scroll_offset(history_text_width, history_area.height);
        frame.queued_lines = queued_lines;
        frame.layout = layout;
    }

    /// Re-derive the history wrap width and scroll bound from the *current*
    /// history, keeping the rest of `frame` untouched.
    ///
    /// [`TuiApp::replan_frame`] runs right after the frame's agent events, but a
    /// few later steps in the same frame still write history before the key is
    /// routed (`model_probe` saving a verified model). The pre-refactor loop
    /// recomputed `text_width` and `max_scroll_offset` immediately before each
    /// key, so routing always clamped against the freshest content. Call this in
    /// the same spot to keep that guarantee without rebuilding the whole plan.
    pub(crate) fn refresh_history_bound(&self, frame: &mut FramePlan) {
        let history = self.active_history();
        frame.history_text_width = history.text_width(frame.history_width, frame.history_height);
        frame.max_scroll_offset =
            history.max_scroll_offset(frame.history_text_width, frame.history_height);
    }

    /// Draw one frame from an already-computed [`FramePlan`].
    ///
    /// Every geometry read comes from `frame`, so the mouse hit-testing and key
    /// routing that share this plan cannot drift from what was painted.
    pub(crate) fn draw_frame<B: Backend>(
        &self,
        terminal: &mut Terminal<B>,
        frame: &FramePlan,
    ) -> std::io::Result<()> {
        let chunks = frame.layout.chunks.clone();
        let in_side = self.in_side();
        let active_process_count = self
            .loop_bk
            .process_snapshots
            .iter()
            .filter(|snapshot| is_active_managed_process(&snapshot.status))
            .count();
        // Read the dropped-cell count *outside* the draw closure: the closure
        // already borrows the history immutably, so this keeps that borrow simple
        // and the count is a plain copy.
        let trimmed_history = self.main_history.dropped_cells();

        terminal.draw(|f| {
            // 渲染器共用:旁支只换 state 与顶部提示条,主题/折行/缓存上限一致。
            // 旁支身份与按需通知都进**既有状态栏**，不再占用转录首行。
            //
            // 旧实现在 history 区域顶上盖一行 header 并 `Clear`：旁支第一条
            // 正文正好在那一行，开旁支就先丢掉第一句回答（spec §7）。状态栏
            // 本来就每帧都画、且已有宽度预算，把身份放进去不新增布局行。
            let side_label = side_status_label(
                in_side,
                SideParentState {
                    running: self
                        .env
                        .is_running
                        .load(std::sync::atomic::Ordering::SeqCst),
                    awaiting_approval: self.main_history.pending_permission_info().is_some(),
                },
                &self.side,
            );
            let history_view = HistoryView {
                state: self.active_history(),
                width: chunks[0].width,
                theme: self.env.theme,
            };
            f.render_widget(history_view, chunks[0]);

            // Render popup if active
            if let Some(p) = &self.popups.popup {
                let popup_area = chunks[1];
                if popup_area.height > 0 {
                    f.render_widget(
                        build_popup_with(p, popup_area.height, self.env.theme),
                        popup_area,
                    );
                }
            }

            // Status bar.
            let persistent_badge = match (&self.session.sleeping, self.session.persistent_mode) {
                (Some(sleep), _) => Some(PersistentBadge::Sleeping {
                    seconds: sleep.seconds,
                    reason: sleep.reason.clone(),
                }),
                (None, true) => Some(PersistentBadge::Persistent),
                (None, false) => None,
            };
            let statusbar_line = render_statusbar_with_side_activity(
                &self.session.statusbar_state,
                &self.loop_bk.task_registry,
                active_process_count,
                trimmed_history,
                &self.session.current_model,
                chunks[2].width,
                self.env.theme,
                side_label.as_ref(),
                self.popups.subagent_children.activity(),
                persistent_badge.as_ref(),
            );
            f.render_widget(statusbar_line, chunks[2]);

            // Render queued messages preview
            if !frame.queued_lines.is_empty() {
                f.render_widget(Paragraph::new(frame.queued_lines.clone()), chunks[3]);
            }

            let input_line = build_input_line_with(
                self.active_input(),
                self.loop_bk.pending_quit,
                chunks[INPUT_CHUNK].width,
                chunks[INPUT_CHUNK].height,
                self.env.theme,
            );
            f.render_widget(input_line, chunks[INPUT_CHUNK]);

            if let Some(text) = &self.popups.runtime_notice_popup {
                render_runtime_notice_popup(f, text, chunks[0]);
            }

            if let Some(picker) = &self.popups.model_picker {
                render_model_picker(f, picker, chunks[0], self.env.theme);
            }

            // 向导画在 runtime popup 之上：它是最高优先级的模态。
            if let Some(wizard) = &self.popups.model_wizard {
                crate::tui::model_wizard::render_model_wizard(
                    f,
                    wizard,
                    self.models.catalog(),
                    chunks[0],
                    self.env.theme,
                );
            }

            render_runtime_popup(
                f,
                &self.popups.runtime_popup,
                &self.loop_bk.task_registry,
                &self.loop_bk.process_snapshots,
                &self.loop_bk.process_outputs,
                chunks[0],
                self.env.theme,
            );
        })?;
        Ok(())
    }
}
