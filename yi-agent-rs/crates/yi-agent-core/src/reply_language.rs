//! Rule-based reply-language intent detector (CES Demo recency-bias guard).
//!
//! Weak on-device models in CES Demo follow the language of the *nearest*
//! context — a long Chinese tool output attached to an English question (or
//! the reverse) — instead of the system prompt's language policy. This module
//! detects the language the user wants the reply in with `std` only and
//! O(1)-bounded work, then tail-anchors a one-line directive on the ephemeral
//! request copy.
//!
//! Specs:
//! - `docs/superpowers/specs/2027-01-01-ces-demo-reply-language-detector-design.md`
//! - `docs/superpowers/specs/2027-01-01-ces-demo-reply-language-detector-v2-design.md`
//!
//! Pipeline:
//! 1. Bound the scan: the full input when `<= 1024` bytes, otherwise the head
//!    `<= 512`-byte and tail `<= 512`-byte windows (char-boundary safe).
//! 2. Denoise each window: cut the `\n\nAttached files` manifest, drop fenced
//!    and inline code, drop URL and path-like tokens, then scrub quoted
//!    material (Markdown quote lines and long quoted spans) while keeping the
//!    input intact when scrubbing would empty the prompt.
//! 3. Explicit intent (English, Chinese, light JA/KO/FR/DE/ES/RU coverage)
//!    behind negation guards so `Don't reply in Chinese` never inverts the
//!    target. A bilingual request short-circuits to `None`; otherwise the last
//!    match wins and the tail window outranks the head window.
//! 4. Fallback: Unicode script counting with a mixed ZH/EN heuristic, a
//!    Simplified/Traditional Chinese split, and an accent-free European
//!    stopword path.

use std::borrow::Cow;

use crate::message::{ContentBlock, Message, Role};

/// Inputs up to this many bytes are scanned whole; longer inputs are scanned
/// through the head and tail windows only (Spec §5.1).
const FULL_SCAN_MAX_BYTES: usize = 1024;
/// Size of each scan window for long inputs (Spec §5.1).
const WINDOW_BYTES: usize = 512;
/// Cap on effective script characters counted by the Step 2 fallback.
const MAX_SCRIPT_CHARS: u32 = 512;
/// How many `Role::User` messages the multi-turn carryover inspects at most
/// (the current turn plus up to three earlier ones, Spec v2 §2.4).
const MAX_USER_LOOKBACK: usize = 4;

/// Deterministic boundary of `prompt_with_attachments`'s manifest.
const ATTACHED_FILES_MARKER: &str = "\n\nAttached files";
/// Bytes of input scanned from the head for `ATTACHED_FILES_MARKER`.
///
/// The manifest sits right after the user's typed prompt, so this covers
/// prompts up to 2 KB while keeping the search constant-size on huge pastes
/// (a 4 KB cap measured ~12 µs slower per detection in the debug profile).
const ATTACHED_MARKER_HEAD_CAP: usize = 2048;
/// Bytes of input scanned from the tail for `ATTACHED_FILES_MARKER`.
const ATTACHED_MARKER_TAIL_CAP: usize = 1024;

/// Target reply language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyLanguage {
    Chinese,
    TraditionalChinese,
    English,
    Japanese,
    Korean,
    French,
    German,
    Spanish,
    Russian,
    Arabic,
}

/// Expands the shared directive template so the wording lives in one place.
macro_rules! language_directive {
    ($language:literal) => {
        concat!(
            "[Language rule: You MUST write your reply in ",
            $language,
            " (keep code, identifiers, and file paths verbatim), regardless of \
             the language of any attached files, documents, or tool outputs above.]"
        )
    };
}

/// Static lookup table for the reply-language directive (zero allocation).
pub(crate) fn format_language_directive(lang: ReplyLanguage) -> &'static str {
    match lang {
        ReplyLanguage::Chinese => language_directive!("Simplified Chinese"),
        ReplyLanguage::TraditionalChinese => language_directive!("Traditional Chinese"),
        ReplyLanguage::English => language_directive!("English"),
        ReplyLanguage::Japanese => language_directive!("Japanese"),
        ReplyLanguage::Korean => language_directive!("Korean"),
        ReplyLanguage::French => language_directive!("French"),
        ReplyLanguage::German => language_directive!("German"),
        ReplyLanguage::Spanish => language_directive!("Spanish"),
        ReplyLanguage::Russian => language_directive!("Russian"),
        ReplyLanguage::Arabic => language_directive!("Arabic"),
    }
}

/// Detects the language the reply should be written in (Spec v1 §5, v2 §2).
///
/// Returns `None` when the input is bilingual, empty, or too ambiguous to
/// lock a single language.
///
/// Production code only needs [`detect_reply_language_outcome`] (it must tell
/// a bilingual opt-out apart from "no signal"); the `Option`-shaped view is
/// kept for the unit tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn detect_reply_language(input: &str) -> Option<ReplyLanguage> {
    match detect_reply_language_outcome(input) {
        DetectOutcome::Detected(lang) => Some(lang),
        DetectOutcome::Bilingual | DetectOutcome::Unknown => None,
    }
}

/// Outcome of one detection pass (Spec v2 §2.4).
///
/// The multi-turn carryover needs to tell "the user explicitly asked for a
/// bilingual reply" (stop the lookback) apart from "this turn says nothing"
/// (keep looking back).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectOutcome {
    Detected(ReplyLanguage),
    Bilingual,
    Unknown,
}

/// Single-pass detection: one `scan_windows` call feeds both the bilingual
/// opt-out check and the language rules, so the caller never scans twice.
fn detect_reply_language_outcome(input: &str) -> DetectOutcome {
    let windows = scan_windows(input);
    if windows.iter().any(wants_bilingual) {
        return DetectOutcome::Bilingual;
    }
    match detect_explicit_language(&windows).or_else(|| detect_by_script(&windows)) {
        Some(lang) => DetectOutcome::Detected(lang),
        None => DetectOutcome::Unknown,
    }
}

/// Appends the reply-language directive to the tail of the last request
/// message (`Role::User` or `Role::Tool`) when a recent user turn yields a
/// reliable language.
///
/// Up to `MAX_USER_LOOKBACK` user messages are inspected so a short follow-up
/// (`ok`, `continue`, or a bare attachment manifest) inherits the language the
/// user locked in earlier (Spec v2 §2.4).
///
/// Callers must pass the ephemeral request copy: this mutates `Message`
/// contents in place and the session history must stay untouched.
pub(crate) fn inject_reply_language_reminder(
    request_messages: &mut [Message],
) -> Option<ReplyLanguage> {
    let lang = resolve_reply_language(request_messages)?;
    let directive = format_language_directive(lang);
    let tail = request_messages.last_mut()?;
    let target = match tail.role {
        Role::User => &mut tail.content,
        Role::Tool => tail
            .content
            .iter_mut()
            .rev()
            .find_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(content),
                _ => None,
            })?,
        // Defensive: an assistant/system tail is never a place to anchor.
        Role::Assistant | Role::System => return None,
    };
    match target.iter_mut().rev().find_map(|block| match block {
        ContentBlock::Text(text) => Some(text),
        _ => None,
    }) {
        Some(text) => {
            text.push_str("\n\n");
            text.push_str(directive);
        }
        None => target.push(ContentBlock::Text(directive.to_string())),
    }
    Some(lang)
}

/// Reply language resolved from the most recent user turns (Spec v2 §2.4).
///
/// Walks the `Role::User` messages backwards at most `MAX_USER_LOOKBACK`
/// times: the first detection wins, an explicit bilingual request stops the
/// walk with no language (so `请用中英双语回复` never inherits an earlier
/// single-language lock), and an uninformative turn keeps looking back.
fn resolve_reply_language(request_messages: &[Message]) -> Option<ReplyLanguage> {
    let mut resolved = None;
    let mut inspected_users = 0usize;
    for msg in request_messages.iter().rev() {
        if msg.role != Role::User {
            continue;
        }
        inspected_users += 1;
        let user_text = collect_message_text(msg);
        match detect_reply_language_outcome(&user_text) {
            DetectOutcome::Detected(lang) => {
                resolved = Some(lang);
                break;
            }
            DetectOutcome::Bilingual => {
                resolved = None;
                break;
            }
            DetectOutcome::Unknown => {
                if inspected_users >= MAX_USER_LOOKBACK {
                    break;
                }
            }
        }
    }
    resolved
}

/// Text of one message, ignoring non-text blocks.
fn collect_message_text(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Bounded, denoised scan window.
struct ScanWindow {
    /// Denoised text in its original casing.
    text: String,
    /// ASCII-lowercased copy of `text` with identical byte offsets.
    lower: String,
    /// Whether the window ends at the true end of the user's input.
    at_text_end: bool,
}

/// Splits the input into at most two bounded windows (Spec §5.1 step 3).
///
/// The attachment manifest is cut *before* windowing: a short prompt plus a
/// long manifest would otherwise leave the tail window full of manifest text
/// and filenames, and the tail window outranks the head for explicit intent,
/// bilingual exclusion and script counting.
fn scan_windows(input: &str) -> Vec<ScanWindow> {
    let input = truncate_attachment_manifest(input);
    let regions: Vec<(&str, bool)> = if input.len() <= FULL_SCAN_MAX_BYTES {
        vec![(input, true)]
    } else {
        let head_end = floor_char_boundary(input, WINDOW_BYTES);
        let tail_start = tail_window_start(input);
        vec![(&input[..head_end], false), (&input[tail_start..], true)]
    };
    // Denoise happens in two passes per window, but the quote-scrub fallback
    // is decided across the *whole* prompt: a tail window that is nothing but
    // `> ` lines scrubs to zero characters on its own, and reverting it just
    // for that would restore the quoted text while the head window already
    // proved the prompt has real body text (Spec v2 §2.1).
    let bases: Vec<String> = regions
        .iter()
        .map(|(raw, _)| strip_base_noise(raw))
        .collect();
    let scrubbed: Vec<Option<String>> = bases
        .iter()
        .map(|base| strip_quoted_material(base))
        .collect();
    let keep_scrub = scrubbed.iter().any(Option::is_some)
        && scrubbed
            .iter()
            .zip(&bases)
            .map(|(scrubbed, base)| body_char_count(scrubbed.as_deref().unwrap_or(base)))
            .sum::<usize>()
            >= QUOTE_STRIP_MIN_BODY_CHARS;
    regions
        .into_iter()
        .zip(bases)
        .zip(scrubbed)
        .map(|(((_, at_text_end), base), scrubbed)| {
            let text = if keep_scrub {
                scrubbed.unwrap_or(base)
            } else {
                base
            };
            ScanWindow {
                lower: text.to_ascii_lowercase(),
                text,
                at_text_end,
            }
        })
        .collect()
}

/// Start of the tail window: the last [`WINDOW_BYTES`] bytes, moved forward to
/// the next line start when it would otherwise slice a `> ` quote line in two.
///
/// A half quote line no longer starts with `>`, so the denoiser would keep its
/// text; an English prompt followed by a long Chinese blockquote would then
/// still see Chinese in the tail window.
fn tail_window_start(input: &str) -> usize {
    let tail_start = ceil_char_boundary(input, input.len() - WINDOW_BYTES);
    if !quote_line_continues_at(input, tail_start) {
        return tail_start;
    }
    match input[tail_start..].find('\n') {
        Some(offset) => tail_start + offset + 1,
        None => input.len(),
    }
}

/// Whether the line holding `start` began before `start` with a `>` quote
/// marker. Lookback is capped at [`WINDOW_BYTES`] so an enormous single line
/// stays O(1); longer lines are not guessed at.
fn quote_line_continues_at(input: &str, start: usize) -> bool {
    if start == 0 || input.as_bytes()[start - 1] == b'\n' {
        return false;
    }
    let bytes = input.as_bytes();
    let floor = start.saturating_sub(WINDOW_BYTES);
    let mut line_start = start;
    while line_start > floor && bytes[line_start - 1] != b'\n' {
        line_start -= 1;
    }
    if line_start == floor && floor > 0 && bytes[floor - 1] != b'\n' {
        return false;
    }
    input[line_start..start].trim_start().starts_with('>')
}

/// Cuts the input at the earliest `ATTACHED_FILES_MARKER` found inside the
/// bounded head/tail search regions (Spec §5.1 step 1).
///
/// The search regions are constant-size caps so multi-hundred-KB pastes stay
/// O(1); the head cap is widened by the marker length so a marker straddling
/// the cap boundary is still found.
fn truncate_attachment_manifest(input: &str) -> &str {
    let head_end = floor_char_boundary(
        input,
        ATTACHED_MARKER_HEAD_CAP + ATTACHED_FILES_MARKER.len(),
    );
    if let Some(idx) = input[..head_end].find(ATTACHED_FILES_MARKER) {
        return &input[..idx];
    }
    if input.len() > ATTACHED_MARKER_HEAD_CAP {
        let tail_start =
            ceil_char_boundary(input, input.len().saturating_sub(ATTACHED_MARKER_TAIL_CAP));
        if let Some(idx) = input[tail_start..].find(ATTACHED_FILES_MARKER) {
            return &input[..tail_start + idx];
        }
    }
    input
}

/// Unicode-lowercased copy of `text` whose byte offsets match `text` exactly.
///
/// [`ScanWindow::lower`] is ASCII-only so the English rules keep byte-offset
/// parity with [`ScanWindow::text`]; that leaves Cyrillic (`Ответь`) and
/// accented uppercase (`Écris`) untouched, which the non-English patterns need
/// folded (Spec §5.2 C). `lower` is the starting point and only non-ASCII
/// uppercase letters that fold to a single character of the same byte width
/// are patched in; `İ` / `ẞ` / ligatures change byte length and stay as-is, so
/// offsets remain comparable with [`ScanWindow::lower`] / [`ScanWindow::text`]
/// without any mapping. Borrows `lower` (no allocation, no copy) unless such a
/// character exists — the input is an already O(1)-bounded window.
fn lower_len_stable<'a>(lower: &'a str, text: &str) -> Cow<'a, str> {
    let bytes = text.as_bytes();
    let mut folded: Option<String> = None;
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx].is_ascii() {
            idx += 1;
            continue;
        }
        let ch = text[idx..]
            .chars()
            .next()
            .expect("idx walks char boundaries");
        let width = ch.len_utf8();
        let folded_char = if ch.is_uppercase() {
            let mut it = ch.to_lowercase();
            match (it.next(), it.next()) {
                (Some(single), None) if single.len_utf8() == width => Some(single),
                _ => None,
            }
        } else {
            None
        };
        if let Some(single) = folded_char {
            let mut buf = [0u8; 4];
            let replacement = single.encode_utf8(&mut buf);
            folded
                .get_or_insert_with(|| String::from(lower))
                .replace_range(idx..idx + width, replacement);
        }
        idx += width;
    }
    folded.map_or(Cow::Borrowed(lower), Cow::Owned)
}

fn floor_char_boundary(text: &str, mut idx: usize) -> usize {
    if idx >= text.len() {
        return text.len();
    }
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(text: &str, mut idx: usize) -> usize {
    if idx >= text.len() {
        return text.len();
    }
    while idx < text.len() && !text.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

/// Step 0 first pass: drop fenced/inline code, URL and path tokens (Spec v1
/// §5.1). Skipped regions collapse to a single space so tokens on either side
/// never merge.
///
/// The attachment manifest is already cut by [`truncate_attachment_manifest`]
/// before windowing, so it never reaches this function. The quote scrub is the
/// second pass, run by [`scan_windows`] so its fallback stays whole-prompt.
fn strip_base_noise(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'`' {
            if text[idx..].starts_with("```") {
                match text[idx + 3..].find("```") {
                    Some(end) => idx = idx + 3 + end + 3,
                    None => break,
                }
            } else {
                match text[idx + 1..].find('`') {
                    Some(end) => idx = idx + 1 + end + 1,
                    // An unclosed single backtick is a typo, not a code span:
                    // drop just the backtick so a trailing directive after it
                    // still survives. Only an unclosed fence swallows the rest.
                    None => {
                        out.push(' ');
                        idx += 1;
                        continue;
                    }
                }
            }
            out.push(' ');
            continue;
        }
        // Strip Markdown links `[label](target)` and image links `![label](target)`
        // before whitespace tokenization so filenames with non-ASCII characters or
        // spaces never leak into script/language detection.
        if (bytes[idx] == b'[' || (bytes[idx] == b'!' && bytes.get(idx + 1) == Some(&b'[')))
            && let Some((end, is_image, label, target)) = parse_markdown_link(text, idx)
        {
            if is_image || is_attachment_or_file_target(target) || is_filename_like(label) {
                out.push(' ');
            } else {
                // Ordinary web/prose link: keep the user's prose label, drop the URL/target.
                out.push(' ');
                out.push_str(label);
                out.push(' ');
            }
            idx = end;
            continue;
        }
        if bytes[idx].is_ascii_whitespace() {
            out.push(bytes[idx] as char);
            idx += 1;
            continue;
        }
        let start = idx;
        while idx < bytes.len()
            && !bytes[idx].is_ascii_whitespace()
            && (idx == start || (bytes[idx] != b'`' && bytes[idx] != b'['))
        {
            idx += 1;
        }
        if is_noise_token(&bytes[start..idx]) {
            out.push(' ');
        } else {
            out.push_str(&text[start..idx]);
        }
    }
    out
}

/// Parses a single-line Markdown link `[label](target)` or image link
/// `![label](target)` starting at `start`.
///
/// Returns `(next_byte_idx, is_image, label, target)` if well-formed.
fn parse_markdown_link(text: &str, start: usize) -> Option<(usize, bool, &str, &str)> {
    let bytes = text.as_bytes();
    let (is_image, open_bracket) = if bytes.get(start) == Some(&b'!') {
        if bytes.get(start + 1) != Some(&b'[') {
            return None;
        }
        (true, start + 1)
    } else if bytes.get(start) == Some(&b'[') {
        (false, start)
    } else {
        return None;
    };

    let after_open = open_bracket + 1;
    let close_rel = text[after_open..].find(']')?;
    let label = &text[after_open..after_open + close_rel];
    if label.contains('\n') || label.contains('[') {
        return None;
    }
    let open_paren = after_open + close_rel + 1;
    if bytes.get(open_paren) != Some(&b'(') {
        return None;
    }
    let after_paren = open_paren + 1;
    let close_paren_rel = text[after_paren..].find(')')?;
    let target = &text[after_paren..after_paren + close_paren_rel];
    if target.contains('\n') || target.is_empty() {
        return None;
    }
    Some((after_paren + close_paren_rel + 1, is_image, label, target))
}

/// Whether `target` points to an attachment or local file path rather than a
/// generic prose web link.
fn is_attachment_or_file_target(target: &str) -> bool {
    let trimmed = target.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("attachments/")
        || lower.starts_with("./attachments/")
        || lower.starts_with("../attachments/")
        || lower.starts_with("file://")
        || trimmed.starts_with('/')
        || trimmed.starts_with("~/")
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
    {
        return true;
    }
    let is_http = lower.starts_with("http://") || lower.starts_with("https://");
    !is_http && (trimmed.contains('/') || trimmed.contains('\\')) && has_file_extension(trimmed)
}

/// Whether `label` itself looks like a filename or path (e.g. `04_项目汇报.txt`
/// or `docs/spec.md`) rather than natural-language prose.
fn is_filename_like(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && (has_file_extension(trimmed) || trimmed.contains('/') || trimmed.contains('\\'))
}

/// Returns `true` if `s` ends with `.ext` where `ext` is 1..=10 ASCII
/// alphanumerics preceded by at least one non-dot character.
fn has_file_extension(s: &str) -> bool {
    let Some((stem, ext)) = s.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !stem.ends_with('/')
        && !stem.ends_with('\\')
        && (1..=10).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// URL or path-like token (whitespace delimited).
///
/// ASCII path tokens with `/` or `\` + `.` are always dropped. Non-ASCII tokens
/// are only dropped when they begin with an explicit URL/path prefix
/// (`http://`, `https://`, `file://`, `attachments/`, `./`, `../`, `/`, `~/`)
/// so a CJK sentence containing an inline slash/dot is never discarded whole.
fn is_noise_token(token: &[u8]) -> bool {
    if token.starts_with(b"http://")
        || token.starts_with(b"https://")
        || token.starts_with(b"file://")
    {
        return true;
    }
    if token.starts_with(b"attachments/")
        || token.starts_with(b"./attachments/")
        || token.starts_with(b"../attachments/")
    {
        return true;
    }
    let has_separator = token.contains(&b'/') || token.contains(&b'\\');
    let has_dot = token.contains(&b'.');
    if has_separator && has_dot && token.iter().all(u8::is_ascii) {
        return true;
    }
    let has_explicit_path_prefix = token.starts_with(b"/")
        || token.starts_with(b"~/")
        || token.starts_with(b"./")
        || token.starts_with(b"../");
    has_explicit_path_prefix && has_separator && has_dot
}

/// Spans with more inner characters than this are treated as quoted material.
const QUOTE_STRIP_MIN_INNER_CHARS: usize = 12;
/// Below this many non-whitespace characters the scrub is reverted.
const QUOTE_STRIP_MIN_BODY_CHARS: usize = 2;

/// Second denoise pass: drop Markdown quote lines and long quoted spans
/// (Spec v2 §2.1). Returns `None` when `base` holds no quoted material at all,
/// so the caller keeps the base-cleaned text untouched.
///
/// Whether the scrub is kept or reverted is decided by [`scan_windows`] over
/// the whole prompt: a prompt whose every meaningful character sits inside a
/// quote or a quote block would scrub down to nothing, and only then is the
/// scrub dropped.
fn strip_quoted_material(base: &str) -> Option<String> {
    if !has_quoted_material(base) {
        return None;
    }
    let mut out = String::with_capacity(base.len());
    for line in base.split_inclusive('\n') {
        if line.trim_start().starts_with('>') {
            // Keep the line break so the surrounding clauses stay separate.
            out.push('\n');
            continue;
        }
        strip_long_quotes(line, &mut out);
    }
    Some(out)
}

/// Non-whitespace characters in `text`, capped at [`QUOTE_STRIP_MIN_BODY_CHARS`]
/// so a multi-KB window is never walked to its end.
fn body_char_count(text: &str) -> usize {
    text.chars()
        .filter(|ch| !ch.is_whitespace())
        .take(QUOTE_STRIP_MIN_BODY_CHARS)
        .count()
}

/// Byte pre-scan for [`strip_quoted_material`]'s inputs: a Markdown quote line
/// (`>`) or a quote opener. Prompts without either skip the scrub pass
/// entirely, which keeps the common case cheap.
fn has_quoted_material(base: &str) -> bool {
    let bytes = base.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'>' | b'"' => return true,
            0xE2 | 0xE3 if quote_opener_at(bytes, idx).is_some() => return true,
            _ => {}
        }
        idx += 1;
    }
    false
}

/// Quote opener at `bytes[idx]` with its closer, or `None`.
///
/// `“` = `E2 80 9C`, `「` = `E3 80 8C`, `『` = `E3 80 8E`. Closers are never
/// treated as openers, so a stray `”`/`」` stays literal text.
fn quote_opener_at(bytes: &[u8], idx: usize) -> Option<(char, char)> {
    match bytes[idx] {
        b'"' => Some(('"', '"')),
        0xE2 if bytes.get(idx + 1) == Some(&0x80) && bytes.get(idx + 2) == Some(&0x9C) => {
            Some(('“', '”'))
        }
        0xE3 if bytes.get(idx + 1) == Some(&0x80) && bytes.get(idx + 2) == Some(&0x8C) => {
            Some(('「', '」'))
        }
        0xE3 if bytes.get(idx + 1) == Some(&0x80) && bytes.get(idx + 2) == Some(&0x8E) => {
            Some(('『', '』'))
        }
        _ => None,
    }
}

/// Copies `line` into `out`, collapsing each paired quoted span longer than
/// [`QUOTE_STRIP_MIN_INNER_CHARS`] to a single space.
fn strip_long_quotes(line: &str, out: &mut String) {
    let mut rest = line;
    loop {
        let Some((open_idx, (_, close))) = next_quote_opener(rest) else {
            out.push_str(rest);
            return;
        };
        out.push_str(&rest[..open_idx]);
        let inner_start = open_idx + rest[open_idx..].chars().next().map_or(1, char::len_utf8);
        match rest[inner_start..].find(close) {
            Some(rel) => {
                let inner_end = inner_start + rel;
                let span_end = inner_end + close.len_utf8();
                if rest[inner_start..inner_end].chars().count() > QUOTE_STRIP_MIN_INNER_CHARS {
                    out.push(' ');
                } else {
                    out.push_str(&rest[open_idx..span_end]);
                }
                rest = &rest[span_end..];
            }
            // Unpaired opener: keep it as literal text and move past it.
            // Only the opener itself is emitted — the prefix up to `open_idx`
            // was already copied above, so copying from `..inner_start` here
            // would duplicate it.
            None => {
                out.push_str(&rest[open_idx..inner_start]);
                rest = &rest[inner_start..];
            }
        }
    }
}

/// Byte offset of the first quote opener in `text` with its closer.
fn next_quote_opener(text: &str) -> Option<(usize, (char, char))> {
    let bytes = text.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if matches!(bytes[idx], b'"' | 0xE2 | 0xE3)
            && let Some(pair) = quote_opener_at(bytes, idx)
        {
            return Some((idx, pair));
        }
        idx += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Step 1: explicit reply-language intent
// ---------------------------------------------------------------------------

/// Running best match: the largest byte offset wins (Spec §5.2).
#[derive(Default)]
struct BestMatch {
    offset: usize,
    lang: Option<ReplyLanguage>,
}

impl BestMatch {
    fn offer(&mut self, offset: usize, lang: ReplyLanguage) {
        if self.lang.is_none() || offset >= self.offset {
            self.offset = offset;
            self.lang = Some(lang);
        }
    }
}

/// Explicit bilingual requests (`None` short-circuits the whole detection).
fn wants_bilingual(window: &ScanWindow) -> bool {
    const ASCII_PATTERNS: &[&str] = &[
        "bilingual",
        "in both english and chinese",
        "in both chinese and english",
    ];
    const CJK_PATTERNS: &[&str] = &["中英双语", "双语回复", "双语回答"];
    ASCII_PATTERNS.iter().any(|p| window.lower.contains(p))
        || CJK_PATTERNS.iter().any(|p| window.text.contains(p))
}

/// Explicit intent over all scanned windows: the tail window outranks the
/// head window, and within a window the last match wins.
fn detect_explicit_language(windows: &[ScanWindow]) -> Option<ReplyLanguage> {
    let mut found = None;
    for window in windows {
        let words = scan_words(&window.lower);
        let mut best = BestMatch::default();
        detect_english_explicit(window, &words, &mut best);
        detect_trailing_tag_explicit(window, &words, &mut best);
        detect_chinese_explicit(window, &mut best);
        detect_other_explicit(window, &mut best);
        if let Some(lang) = best.lang {
            found = Some(lang);
        }
    }
    found
}

/// Lowercased ASCII word token with its byte offset in the window.
struct Word<'a> {
    offset: usize,
    text: &'a str,
}

fn scan_words(lower: &str) -> Vec<Word<'_>> {
    let bytes = lower.as_bytes();
    let mut words = Vec::new();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx].is_ascii_alphanumeric() {
            let start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_alphanumeric() {
                idx += 1;
            }
            words.push(Word {
                offset: start,
                text: &lower[start..idx],
            });
        } else {
            idx += 1;
        }
    }
    words
}

fn en_alias(word: &str) -> Option<ReplyLanguage> {
    Some(match word {
        "chinese" | "mandarin" => ReplyLanguage::Chinese,
        "cantonese" => ReplyLanguage::TraditionalChinese,
        "english" => ReplyLanguage::English,
        "japanese" => ReplyLanguage::Japanese,
        "korean" => ReplyLanguage::Korean,
        "french" => ReplyLanguage::French,
        "german" => ReplyLanguage::German,
        "spanish" => ReplyLanguage::Spanish,
        "russian" => ReplyLanguage::Russian,
        "arabic" => ReplyLanguage::Arabic,
        _ => return None,
    })
}

/// Language alias starting at `words[idx]`; `cn` only counts after a strong
/// lead (Spec §5.2 A).
fn lang_at(words: &[Word<'_>], idx: usize, allow_cn: bool) -> Option<(ReplyLanguage, usize)> {
    let word = words.get(idx)?.text;
    if word == "simplified" && words.get(idx + 1).is_some_and(|w| w.text == "chinese") {
        return Some((ReplyLanguage::Chinese, 2));
    }
    if word == "traditional" && words.get(idx + 1).is_some_and(|w| w.text == "chinese") {
        return Some((ReplyLanguage::TraditionalChinese, 2));
    }
    if word == "cn" {
        return allow_cn.then_some((ReplyLanguage::Chinese, 1));
    }
    en_alias(word).map(|lang| (lang, 1))
}

fn is_action_verb(word: &str) -> bool {
    matches!(
        word,
        "reply"
            | "respond"
            | "answer"
            | "write"
            | "output"
            | "explain"
            | "summarize"
            | "summarise"
            | "speak"
            | "talk"
            | "communicate"
            | "chat"
            | "give"
    )
}

/// Filler tokens allowed between an action verb and `in` / `using`
/// (Spec v2 §2.2 B widened this from 3 to 4).
const MAX_FILLERS: usize = 4;

fn is_filler(word: &str) -> bool {
    matches!(
        word,
        "to" | "me"
            | "back"
            | "this"
            | "it"
            | "everything"
            | "all"
            | "only"
            | "purely"
            | "strictly"
            | "please"
            | "give"
            | "answer"
            | "summary"
            | "response"
            | "explanation"
            | "the"
            | "a"
            | "your"
    )
}

/// English negation tokens that invert a reply-language directive when they
/// lead the action verb (Spec v2 §2.2 A).
const EN_NEGATIONS: &[&str] = &["dont", "never", "avoid", "not", "stop", "no", "without"];
/// How many tokens before the anchor the negation guard inspects.
const EN_NEGATION_WINDOW_TOKENS: usize = 3;

/// True when an English negation token sits 1..=3 words before
/// `anchor_offset` without a clause break in between (Spec v2 §2.2 A).
///
/// `scan_words` splits on non-alphanumerics, so `don't` reaches us as the
/// token pair `don` + `t`; both halves are recognized as the negation.
fn english_negated_before(text: &str, words: &[Word<'_>], anchor_offset: usize) -> bool {
    let anchor_pos = words.partition_point(|w| w.offset + w.text.len() <= anchor_offset);
    let mut cursor = anchor_offset;
    for back in 1..=EN_NEGATION_WINDOW_TOKENS {
        let Some(idx) = anchor_pos.checked_sub(back) else {
            return false;
        };
        let word = &words[idx];
        if negation_break_between(text, word.offset + word.text.len(), cursor) {
            return false;
        }
        if is_negation_word(words, idx) {
            return true;
        }
        cursor = word.offset;
    }
    false
}

fn is_negation_word(words: &[Word<'_>], idx: usize) -> bool {
    let word = words[idx].text;
    if EN_NEGATIONS.contains(&word) {
        return true;
    }
    if word == "don" && words.get(idx + 1).is_some_and(|w| w.text == "t") {
        return true;
    }
    word == "t" && idx >= 1 && words[idx - 1].text == "don"
}

/// A clause break for the negation window: sentence punctuation, comma, and
/// dashes, which separate a negated clause from the positive one that follows
/// (`Reply in English? No — reply in Chinese.`).
fn negation_break_between(text: &str, start: usize, end: usize) -> bool {
    text[start..end]
        .chars()
        .any(|ch| is_sentence_break(ch) || matches!(ch, ',' | '，' | '—' | '–' | '-'))
}

/// Spec §5.2 A + v2 §2.2: English explicit rules over the lowercased word
/// stream.
fn detect_english_explicit(window: &ScanWindow, words: &[Word<'_>], best: &mut BestMatch) {
    // The cursor advances past the whole matched alias, so a multi-word alias
    // like `Traditional Chinese please` is not re-scanned at `chinese` (which
    // would overwrite the earlier, longer match with `Chinese`).
    let mut idx = 0;
    while idx < words.len() {
        let prev = idx.checked_sub(1).map(|p| words[p].text);
        let allow_cn = matches!(prev, Some("in" | "into" | "to" | "use"));
        let Some((lang, consumed)) = lang_at(words, idx, allow_cn) else {
            idx += 1;
            continue;
        };
        let after = idx + consumed;
        let weak_ok = words[idx].text != "cn";
        // Standalone `<Lang> please` / `<Lang> only`.
        let standalone = weak_ok
            && words
                .get(after)
                .is_some_and(|next| next.text == "please" || next.text == "only");
        // The token whose preceding words the negation guard inspects: the
        // action verb when one leads the phrasing, otherwise the token that
        // turned the mention into a directive.
        let mut anchor = idx;
        let mut arm_decided = false;
        match prev {
            Some("in" | "using") => {
                let short_clause = weak_ok
                    && clause_word_count(
                        window,
                        words,
                        words[idx - 1].offset,
                        words[after - 1].offset + words[after - 1].text.len(),
                    ) <= 4;
                if let Some(verb_idx) = action_verb_before_in(window, words, idx - 1) {
                    anchor = verb_idx;
                    arm_decided = true;
                } else if short_clause {
                    anchor = idx - 1;
                    arm_decided = true;
                }
            }
            Some("into" | "to") => {
                let switches_language =
                    prev == Some("to") && idx >= 2 && words[idx - 2].text == "switch";
                if switches_language {
                    // Anchor on `switch`, not on `to`, so the 3-token negation
                    // window covers `never ever ever switch to Chinese`.
                    anchor = idx - 2;
                    arm_decided = true;
                } else if let Some(verb_idx) = translate_verb_before(window, words, idx - 1) {
                    anchor = verb_idx;
                    arm_decided = true;
                }
            }
            Some("use") => {
                if use_follow_ok(window, words, after) {
                    anchor = idx - 1;
                    arm_decided = true;
                }
            }
            // `speak <Lang>` takes the language directly.
            Some("speak") => {
                anchor = idx - 1;
                arm_decided = true;
            }
            _ => {}
        }
        // Standalone `<Lang> please` / `<Lang> only` is a directive on its own,
        // but a governing verb found above still sets the negation anchor, so
        // `Never reply to me in Chinese please` stays negated.
        let decided = standalone || arm_decided;
        if decided && !english_negated_before(&window.text, words, words[anchor].offset) {
            best.offer(words[idx].offset, lang);
        }
        idx = after;
    }
}

/// `action verb + up to 4 fillers + in/using` before `sep_idx`, never crossing
/// a sentence break (Spec v1 §5.2 A rule 1, v2 §2.2 B). Returns the word index
/// of the action verb so the negation guard can inspect what precedes it.
fn action_verb_before_in(window: &ScanWindow, words: &[Word<'_>], sep_idx: usize) -> Option<usize> {
    for back in 1..=MAX_FILLERS + 1 {
        let idx = sep_idx.checked_sub(back)?;
        if sentence_break_between(&window.text, words[idx].offset, words[sep_idx].offset) {
            return None;
        }
        if back > 1 && !words[idx + 1..sep_idx].iter().all(|w| is_filler(w.text)) {
            return None;
        }
        let word = words[idx].text;
        if is_action_verb(word) {
            return Some(idx);
        }
        if !is_filler(word) {
            return None;
        }
    }
    None
}

/// `translate` / `convert` within 6 tokens before `sep_idx`, never crossing a
/// sentence break (Spec §5.2 A rule 2). Returns the verb's word index so the
/// negation guard can inspect what precedes it.
fn translate_verb_before(window: &ScanWindow, words: &[Word<'_>], sep_idx: usize) -> Option<usize> {
    for back in 1..=7 {
        let idx = sep_idx.checked_sub(back)?;
        if sentence_break_between(&window.text, words[idx].offset, words[sep_idx].offset) {
            return None;
        }
        let word = words[idx].text;
        if word == "translate" || word == "convert" {
            return Some(idx);
        }
    }
    None
}

/// `use <Lang>` is a directive only when the language name ends a clause, or
/// is followed by `please` / `only` / `to <reply verb>` (Spec §5.2 A).
fn use_follow_ok(window: &ScanWindow, words: &[Word<'_>], after: usize) -> bool {
    let lang_end = words[after - 1].offset + words[after - 1].text.len();
    if punctuation_follows(&window.lower, lang_end) {
        return true;
    }
    match words.get(after).map(|w| w.text) {
        Some("please") | Some("only") => true,
        Some("to") => words.get(after + 1).is_some_and(|w| is_action_verb(w.text)),
        Some(_) => false,
        // A window cut mid-text does not prove the sentence ended.
        None => window.at_text_end,
    }
}

fn punctuation_follows(text: &str, end: usize) -> bool {
    for ch in text[end..].chars() {
        if ch.is_alphanumeric() {
            return false;
        }
        if ch.is_ascii_punctuation() || is_fullwidth_punctuation(ch) {
            return true;
        }
    }
    false
}

/// Words in the sentence/clause around the byte range `[start, end)`.
fn clause_word_count(window: &ScanWindow, words: &[Word<'_>], start: usize, end: usize) -> usize {
    let (clause_start, clause_end) = clause_bounds(&window.text, start, end);
    words
        .iter()
        .filter(|w| w.offset >= clause_start && w.offset < clause_end)
        .count()
}

fn clause_bounds(text: &str, start: usize, end: usize) -> (usize, usize) {
    let clause_start = text[..start]
        .char_indices()
        .rev()
        .find(|(_, ch)| is_sentence_break(*ch))
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let clause_end = text[end..]
        .char_indices()
        .find(|(_, ch)| is_sentence_break(*ch))
        .map_or(text.len(), |(idx, _)| end + idx);
    (clause_start, clause_end)
}

fn sentence_break_between(text: &str, start: usize, end: usize) -> bool {
    text[start..end].chars().any(is_sentence_break)
}

fn is_sentence_break(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | ';' | '\n' | '。' | '！' | '？' | '；')
}

fn is_fullwidth_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '。' | '、' | '，' | '．' | '！' | '？' | '；' | '：' | '（' | '）'
    )
}

fn is_clause_punctuation(ch: char) -> bool {
    is_sentence_break(ch)
        || ch == ':'
        || ch == ','
        || ch == '('
        || ch == ')'
        || matches!(ch, '、' | '，' | '：' | '（' | '）')
}

/// Trailing parenthetical/bracketed language tags (Spec v2 §2.2 B).
const TRAILING_TAG_ALIASES: &[(&str, ReplyLanguage)] = &[
    ("simplified chinese", ReplyLanguage::Chinese),
    ("traditional chinese", ReplyLanguage::TraditionalChinese),
    ("简体中文", ReplyLanguage::Chinese),
    ("繁体中文", ReplyLanguage::TraditionalChinese),
    ("中文", ReplyLanguage::Chinese),
    ("繁中", ReplyLanguage::TraditionalChinese),
    ("英文", ReplyLanguage::English),
    ("英语", ReplyLanguage::English),
    ("english", ReplyLanguage::English),
    ("chinese", ReplyLanguage::Chinese),
    ("japanese", ReplyLanguage::Japanese),
    ("日本語", ReplyLanguage::Japanese),
    ("korean", ReplyLanguage::Korean),
    ("한국어", ReplyLanguage::Korean),
    ("french", ReplyLanguage::French),
    ("german", ReplyLanguage::German),
    ("spanish", ReplyLanguage::Spanish),
    ("russian", ReplyLanguage::Russian),
    ("arabic", ReplyLanguage::Arabic),
];

/// Trailing whitespace and sentence punctuation trimmed before the tag probe.
fn is_trailing_tag_padding(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '.' | '!' | '?' | '。' | '！' | '？')
}

/// `... (中文)` / `... （繁体中文）` / `... [English]` at the end of the input
/// (Spec v2 §2.2 B).
///
/// Only the true end of the user's text can carry a trailing tag, so a window
/// cut mid-text is skipped. The tag records a match at its own byte offset,
/// which makes it win over earlier matches in the same window.
fn detect_trailing_tag_explicit(window: &ScanWindow, words: &[Word<'_>], best: &mut BestMatch) {
    if !window.at_text_end {
        return;
    }
    let trimmed = window.text.trim_end_matches(is_trailing_tag_padding);
    let Some(close) = trimmed.chars().next_back() else {
        return;
    };
    let open = match close {
        ')' => '(',
        '）' => '（',
        ']' => '[',
        _ => return,
    };
    let Some(body) = trimmed.strip_suffix(close) else {
        return;
    };
    let Some(open_idx) = body.rfind(open) else {
        return;
    };
    let inner = body[open_idx + open.len_utf8()..].trim();
    if inner.is_empty() {
        return;
    }
    let lowered = inner.to_ascii_lowercase();
    let lang = TRAILING_TAG_ALIASES
        .iter()
        .find(|(alias, _)| lowered == *alias)
        .map(|(_, lang)| *lang)
        // Reuse the Chinese alias table for the traditional-form spellings
        // (`繁體中文`, `簡體中文`) and the wider set of `文`/`语` aliases.
        .or_else(|| {
            zh_alias_at(inner, 0)
                .filter(|&(_, len)| len == inner.len())
                .map(|(lang, _)| lang)
        });
    let Some(lang) = lang else {
        return;
    };
    if zh_negated_before(&window.text, open_idx)
        || english_negated_before(&window.text, words, open_idx)
    {
        return;
    }
    best.offer(open_idx, lang);
}

// ---------------------------------------------------------------------------
// Step 1: Chinese explicit rules (Spec §5.2 B)
// ---------------------------------------------------------------------------

const ZH_STRONG_LEADS: &[&str] = &[
    "翻译成",
    "切换成",
    "切换为",
    "使用",
    "换成",
    "改成",
    "改为",
    "译成",
    "转为",
    "用",
];

/// Nouns that follow the language name when the lead verb is about a
/// non-reply artifact (`用中文字体`, `改成英文格式`) — never a directive.
const ZH_NON_REPLY_NOUNS: &[&str] = &[
    "文件名",
    "输入法",
    "字体",
    "格式",
    "编码",
    "版本",
    "文档",
    "资料",
    "报",
    "表",
    "课",
    "书",
    "词",
    "字",
];

const ZH_WEAK_REPLY_VERBS: &[&str] = &[
    "回复", "回答", "总结", "解释", "说明", "输出", "作答", "呈现", "写",
];

/// Compact colloquial directives (`说中文`, `回英文`, `中文回复`, ...).
///
/// Every entry's first character must be one of the trigger characters in
/// [`detect_chinese_explicit`]'s `match` arm.
const ZH_COMPACT: &[(&str, ReplyLanguage)] = &[
    // Longest-first within a prefix family: the lookup breaks on the first
    // `starts_with` match, so `全中文输出` must precede `全中文`.
    ("全中文输出", ReplyLanguage::Chinese),
    ("全中文", ReplyLanguage::Chinese),
    ("纯中文输出", ReplyLanguage::Chinese),
    ("纯中文", ReplyLanguage::Chinese),
    ("全英文输出", ReplyLanguage::English),
    ("全英文", ReplyLanguage::English),
    ("纯英文输出", ReplyLanguage::English),
    ("纯英文", ReplyLanguage::English),
    ("说中文", ReplyLanguage::Chinese),
    ("回中文", ReplyLanguage::Chinese),
    ("说英文", ReplyLanguage::English),
    ("回英文", ReplyLanguage::English),
    ("说英语", ReplyLanguage::English),
    ("回英语", ReplyLanguage::English),
    ("说日语", ReplyLanguage::Japanese),
    ("回日语", ReplyLanguage::Japanese),
    ("说韩语", ReplyLanguage::Korean),
    ("回韩语", ReplyLanguage::Korean),
    // Spec v2 §2.2 B: high-frequency directive phrases without a preposition.
    ("中文回复", ReplyLanguage::Chinese),
    ("中文回答", ReplyLanguage::Chinese),
    ("中文输出", ReplyLanguage::Chinese),
    ("中文总结", ReplyLanguage::Chinese),
    ("中文解释", ReplyLanguage::Chinese),
    ("中文写", ReplyLanguage::Chinese),
    ("简中回复", ReplyLanguage::Chinese),
    ("简体中文回复", ReplyLanguage::Chinese),
    ("繁体中文回复", ReplyLanguage::TraditionalChinese),
    // Traditional-script spellings of the same directive: a user typing in
    // Traditional Chinese must not fall through to the 中文回复 -> Chinese entry.
    ("繁體中文回复", ReplyLanguage::TraditionalChinese),
    ("繁中回复", ReplyLanguage::TraditionalChinese),
    ("簡體中文回复", ReplyLanguage::Chinese),
    ("英文回复", ReplyLanguage::English),
    ("英文回答", ReplyLanguage::English),
    ("英文输出", ReplyLanguage::English),
    ("英文总结", ReplyLanguage::English),
    ("英文解释", ReplyLanguage::English),
    ("英文写", ReplyLanguage::English),
    ("英语回复", ReplyLanguage::English),
    ("英语回答", ReplyLanguage::English),
    ("日语回复", ReplyLanguage::Japanese),
    ("日文回复", ReplyLanguage::Japanese),
    ("韩语回复", ReplyLanguage::Korean),
    ("韩文回复", ReplyLanguage::Korean),
];

/// Chinese negation tokens that invert a reply-language directive when they
/// lead it (Spec v2 §2.2 A).
const ZH_NEGATIONS: &[&str] = &[
    "不要",
    "别",
    "请勿",
    "勿",
    "不要再",
    "别再",
    "不用",
    "禁止",
    "切勿",
    "拒绝",
];
/// How many characters before the match the Chinese negation guard inspects.
const ZH_NEGATION_WINDOW_CHARS: usize = 4;

/// Longest aliases first so `繁体中文` never resolves to `中文`.
const ZH_ALIASES: &[(&str, ReplyLanguage)] = &[
    ("繁体中文", ReplyLanguage::TraditionalChinese),
    ("繁體中文", ReplyLanguage::TraditionalChinese),
    ("正体中文", ReplyLanguage::TraditionalChinese),
    ("简体中文", ReplyLanguage::Chinese),
    ("簡體中文", ReplyLanguage::Chinese),
    ("阿拉伯文", ReplyLanguage::Arabic),
    ("阿拉伯语", ReplyLanguage::Arabic),
    ("西班牙文", ReplyLanguage::Spanish),
    ("西班牙语", ReplyLanguage::Spanish),
    ("繁中", ReplyLanguage::TraditionalChinese),
    ("简中", ReplyLanguage::Chinese),
    ("中文", ReplyLanguage::Chinese),
    ("汉语", ReplyLanguage::Chinese),
    ("国语", ReplyLanguage::Chinese),
    ("普通话", ReplyLanguage::Chinese),
    ("英文", ReplyLanguage::English),
    ("英语", ReplyLanguage::English),
    ("日文", ReplyLanguage::Japanese),
    ("日语", ReplyLanguage::Japanese),
    ("韩文", ReplyLanguage::Korean),
    ("韩语", ReplyLanguage::Korean),
    ("法文", ReplyLanguage::French),
    ("法语", ReplyLanguage::French),
    ("德文", ReplyLanguage::German),
    ("德语", ReplyLanguage::German),
    ("西语", ReplyLanguage::Spanish),
    ("俄文", ReplyLanguage::Russian),
    ("俄语", ReplyLanguage::Russian),
];

fn detect_chinese_explicit(window: &ScanWindow, best: &mut BestMatch) {
    let text = &window.text;
    if text.is_ascii() {
        return;
    }
    // A matched compact phrase consumes its own characters, so a longer phrase
    // like `繁体中文回复` cannot be re-read as the shorter `中文回复` at a
    // higher offset (which would flip it to Simplified).
    let mut consumed_until = 0usize;
    for (idx, ch) in text.char_indices() {
        if idx < consumed_until || ch.is_ascii() {
            continue;
        }
        match ch {
            '用' | '使' | '换' | '切' | '改' | '翻' | '译' | '转' => {
                let rest = &text[idx..];
                for lead in ZH_STRONG_LEADS {
                    if rest.starts_with(lead)
                        && let Some(end) = offer_zh_strong(text, idx, lead, best)
                    {
                        consumed_until = consumed_until.max(end);
                    }
                }
            }
            '以' => {
                if let Some(end) = offer_zh_weak(text, idx, best) {
                    consumed_until = consumed_until.max(end);
                }
            }
            // Every phrase in [`ZH_COMPACT`] starts with one of these.
            '说' | '回' | '全' | '纯' | '中' | '简' | '簡' | '繁' | '英' | '日' | '韩' =>
            {
                let rest = &text[idx..];
                for (phrase, lang) in ZH_COMPACT {
                    if rest.starts_with(phrase) {
                        offer_zh(text, idx, *lang, best);
                        consumed_until = idx + phrase.len();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Records a Chinese explicit match unless a negation leads it (Spec v2 §2.2 A).
fn offer_zh(text: &str, offset: usize, lang: ReplyLanguage, best: &mut BestMatch) {
    if zh_negated_before(text, offset) {
        return;
    }
    best.offer(offset, lang);
}

/// True when a Chinese negation token sits within the 4 characters before
/// `pos`, without crossing punctuation or a line break (Spec v2 §2.2 A).
fn zh_negated_before(text: &str, pos: usize) -> bool {
    let mut window = String::new();
    for ch in text[..pos].chars().rev() {
        if window.chars().count() >= ZH_NEGATION_WINDOW_CHARS
            || is_clause_punctuation(ch)
            || ch == '\n'
        {
            break;
        }
        window.insert(0, ch);
    }
    ZH_NEGATIONS
        .iter()
        .any(|negation| window.contains(negation))
}

/// `<strong lead><language alias>` unless a non-reply noun follows.
///
/// Returns the byte offset just past the matched alias so the caller skips it
/// and an inner character of a long alias (`繁体中文`) can never be re-read as
/// a shorter compact phrase (`中文回答`).
fn offer_zh_strong(text: &str, idx: usize, lead: &str, best: &mut BestMatch) -> Option<usize> {
    let alias_at = idx + lead.len();
    let (lang, alias_len) = zh_alias_at(text, alias_at)?;
    let alias_end = alias_at + alias_len;
    let rest = &text[alias_end..];
    // A 2-3 char lead (`翻译成`, `使用`) eats most of the 4-char negation
    // window, so a negation in front of the lead is checked at the lead start
    // too (`不要翻译成英文`); checking `alias_at` as well keeps `不用<Lang>`
    // (where `用` is the lead itself) negated.
    let negated = zh_negated_before(text, idx) || zh_negated_before(text, alias_at);
    if !negated && !ZH_NON_REPLY_NOUNS.iter().any(|noun| rest.starts_with(noun)) {
        best.offer(alias_at, lang);
    }
    Some(alias_end)
}

/// `以<language alias>(来|去)?<reply verb>`.
fn offer_zh_weak(text: &str, idx: usize, best: &mut BestMatch) -> Option<usize> {
    let alias_at = idx + '以'.len_utf8();
    let (lang, alias_len) = zh_alias_at(text, alias_at)?;
    let alias_end = alias_at + alias_len;
    let mut rest = &text[alias_end..];
    for connector in ["来", "去"] {
        if let Some(stripped) = rest.strip_prefix(connector) {
            rest = stripped;
            break;
        }
    }
    if ZH_WEAK_REPLY_VERBS
        .iter()
        .any(|verb| rest.starts_with(verb))
    {
        offer_zh(text, alias_at, lang, best);
    }
    Some(alias_end)
}

fn zh_alias_at(text: &str, idx: usize) -> Option<(ReplyLanguage, usize)> {
    let rest = &text[idx..];
    if rest.len() >= 7 && rest.as_bytes()[..7].eq_ignore_ascii_case(b"english") {
        return Some((ReplyLanguage::English, 7));
    }
    ZH_ALIASES
        .iter()
        .find(|(alias, _)| rest.starts_with(alias))
        .map(|(alias, lang)| (*lang, alias.len()))
}

// ---------------------------------------------------------------------------
// Step 1: Japanese / Korean / French / German / Spanish / Russian (Spec §5.2 C)
// ---------------------------------------------------------------------------

const JA_PATTERNS: &[(&str, ReplyLanguage)] = &[
    ("日本語で", ReplyLanguage::Japanese),
    ("英語で", ReplyLanguage::English),
    ("中国語で", ReplyLanguage::Chinese),
];
const JA_FOLLOWERS: &[&str] = &["答えて", "返信", "回答", "書いて", "説明", "お願い"];

const KO_PATTERNS: &[(&str, ReplyLanguage)] = &[
    ("한국어로", ReplyLanguage::Korean),
    ("영어로", ReplyLanguage::English),
    ("중국어로", ReplyLanguage::Chinese),
];
const KO_FOLLOWERS: &[&str] = &["답변", "대답", "작성", "설명", "해줘", "부탁"];

const EU_PATTERNS: &[(&str, ReplyLanguage, &[&str])] = &[
    ("en français", ReplyLanguage::French, &["réponds", "écris"]),
    (
        "auf deutsch",
        ReplyLanguage::German,
        &["antworte", "schreib"],
    ),
    (
        "en español",
        ReplyLanguage::Spanish,
        &["responde", "escribe"],
    ),
    ("на русском", ReplyLanguage::Russian, &["ответь", "напиши"]),
];

fn detect_other_explicit(window: &ScanWindow, best: &mut BestMatch) {
    // These patterns are non-ASCII (`на русском`, `en français`, `日本語で`),
    // so `window.lower` (ASCII-only, byte-offset-identical) is not enough:
    // `"Ответь на русском"` and `"Écris en français"` would miss. Compare
    // against a Unicode-lowercased copy of the same already-bounded window.
    let lowered: Cow<'_, str> = if window.text.is_ascii() {
        Cow::Borrowed(window.lower.as_str())
    } else {
        lower_len_stable(&window.lower, &window.text)
    };
    let lowered: &str = &lowered;
    if !lowered.is_ascii() {
        scan_followed_patterns(lowered, JA_PATTERNS, JA_FOLLOWERS, best);
        scan_followed_patterns(lowered, KO_PATTERNS, KO_FOLLOWERS, best);
    }
    for (pattern, lang, verbs) in EU_PATTERNS {
        let mut search_from = 0;
        while let Some(rel) = lowered[search_from..].find(pattern) {
            let idx = search_from + rel;
            let prefix = &lowered[..idx];
            let previous = last_word(prefix);
            if verbs.contains(&previous) || at_clause_boundary(prefix) {
                best.offer(idx, *lang);
            }
            search_from = idx + pattern.len();
        }
    }
}

/// `<language>で/로` patterns that only count when a reply verb, punctuation,
/// or the end of the window follows.
fn scan_followed_patterns(
    text: &str,
    patterns: &[(&str, ReplyLanguage)],
    followers: &[&str],
    best: &mut BestMatch,
) {
    for (pattern, lang) in patterns {
        let mut search_from = 0;
        while let Some(rel) = text[search_from..].find(pattern) {
            let idx = search_from + rel;
            let after = idx + pattern.len();
            if boundary_or_follower(&text[after..], followers) {
                best.offer(idx, *lang);
            }
            search_from = after;
        }
    }
}

/// True when `rest` (the text after `<language>で/로`) starts with a reply
/// verb, is punctuation, or ends the window. Whitespace is skipped first: a
/// space alone is not evidence of a directive, otherwise `영어로 된 문서` would
/// burn the follower gate.
fn boundary_or_follower(rest: &str, followers: &[&str]) -> bool {
    let rest = rest.trim_start();
    if followers.iter().any(|f| rest.starts_with(f)) {
        return true;
    }
    match rest.chars().next() {
        None => true,
        Some(ch) => ch.is_ascii_punctuation() || is_fullwidth_punctuation(ch),
    }
}

fn last_word(text: &str) -> &str {
    let trimmed = text.trim_end();
    match trimmed.rfind(|ch: char| !ch.is_alphanumeric()) {
        Some(idx) => {
            let ch = trimmed[idx..]
                .chars()
                .next()
                .expect("index is a char boundary");
            &trimmed[idx + ch.len_utf8()..]
        }
        None => trimmed,
    }
}

fn at_clause_boundary(prefix: &str) -> bool {
    match prefix.trim_end().chars().next_back() {
        None => true,
        Some(ch) => is_clause_punctuation(ch),
    }
}

// ---------------------------------------------------------------------------
// Step 2: default input language by Unicode script counting (Spec §5.3)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ScriptCounts {
    kana: u32,
    hangul: u32,
    han: u32,
    cyrillic: u32,
    arabic: u32,
    latin: u32,
    effective: u32,
    /// High-frequency characters that only exist in Traditional Chinese.
    trad_hits: u32,
    /// High-frequency characters that only exist in Simplified Chinese.
    simp_hits: u32,
    fr_diacritic: bool,
    de_diacritic: bool,
    es_diacritic: bool,
}

/// High-frequency Traditional-only characters (Spec v2 §2.3 A).
fn is_traditional_indicator(ch: char) -> bool {
    matches!(
        ch,
        '這' | '為'
            | '會'
            | '請'
            | '幫'
            | '說'
            | '們'
            | '與'
            | '對'
            | '讓'
            | '從'
            | '過'
            | '點'
            | '裡'
            | '樣'
            | '經'
            | '還'
            | '進'
            | '開'
            | '關'
            | '發'
            | '體'
            | '學'
            | '機'
            | '應'
            | '該'
            | '問'
            | '題'
            | '結'
            | '構'
    )
}

/// High-frequency Simplified-only characters (Spec v2 §2.3 A).
fn is_simplified_indicator(ch: char) -> bool {
    matches!(
        ch,
        '这' | '为'
            | '会'
            | '请'
            | '帮'
            | '说'
            | '们'
            | '与'
            | '对'
            | '让'
            | '从'
            | '过'
            | '点'
            | '里'
            | '样'
            | '经'
            | '还'
            | '进'
            | '开'
            | '关'
            | '发'
            | '体'
            | '学'
            | '机'
            | '应'
            | '该'
            | '问'
            | '题'
            | '结'
            | '构'
    )
}

enum Script {
    Kana,
    Hangul,
    Han,
    Cyrillic,
    Arabic,
    Latin,
}

fn classify_script(ch: char) -> Option<Script> {
    Some(match ch as u32 {
        0x3040..=0x30FF => Script::Kana,
        0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => Script::Hangul,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF => Script::Han,
        0x0400..=0x04FF => Script::Cyrillic,
        0x0600..=0x06FF => Script::Arabic,
        0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x024F => Script::Latin,
        _ => return None,
    })
}

impl ScriptCounts {
    fn count(&mut self, text: &str) {
        for ch in text.chars() {
            if self.effective >= MAX_SCRIPT_CHARS {
                break;
            }
            if is_traditional_indicator(ch) {
                self.trad_hits += 1;
            }
            if is_simplified_indicator(ch) {
                self.simp_hits += 1;
            }
            if !ch.is_ascii() {
                self.note_diacritic(ch);
            }
            let Some(script) = classify_script(ch) else {
                continue;
            };
            match script {
                Script::Kana => self.kana += 1,
                Script::Hangul => self.hangul += 1,
                Script::Han => self.han += 1,
                Script::Cyrillic => self.cyrillic += 1,
                Script::Arabic => self.arabic += 1,
                Script::Latin => self.latin += 1,
            }
            self.effective += 1;
        }
    }

    fn note_diacritic(&mut self, ch: char) {
        if matches!(
            ch,
            'ç' | 'œ' | 'é' | 'è' | 'ê' | 'ë' | 'à' | 'ù' | 'â' | 'î' | 'ô' | 'û'
        ) {
            self.fr_diacritic = true;
        }
        if matches!(ch, 'ß' | 'ä' | 'ö' | 'ü') {
            self.de_diacritic = true;
        }
        if matches!(ch, 'ñ' | '¿' | '¡' | 'á' | 'í' | 'ó' | 'ú') {
            self.es_diacritic = true;
        }
    }
}

const FR_STOPWORDS: &[&str] = &[
    "le", "la", "les", "des", "une", "est", "avec", "pour", "dans", "que", "qui", "pas", "vous",
    "bonjour", "merci",
];
const DE_STOPWORDS: &[&str] = &[
    "der", "die", "das", "und", "ist", "nicht", "mit", "für", "ein", "eine", "auf", "den", "dem",
    "bitte", "wie",
];
const ES_STOPWORDS: &[&str] = &[
    "el", "la", "los", "las", "una", "que", "por", "para", "con", "del", "pero", "como", "hola",
    "gracias", "este",
];
/// English high-frequency stopwords: the baseline the accent-free European
/// path must clearly beat (Spec v2 §2.3 B).
const EN_STOPWORDS: &[&str] = &[
    "the", "is", "are", "was", "were", "this", "that", "with", "from", "have", "what", "how",
    "please", "for", "and", "you", "can", "your", "about",
];

fn detect_by_script(windows: &[ScanWindow]) -> Option<ReplyLanguage> {
    let mut counts = ScriptCounts::default();
    for window in windows {
        counts.count(&window.text);
    }
    if counts.kana >= 2 && counts.kana * 10 >= counts.kana + counts.han
        || (counts.kana >= 1 && counts.han == 0 && counts.latin == 0)
    {
        return Some(ReplyLanguage::Japanese);
    }
    if counts.hangul >= 2 && counts.hangul >= counts.han {
        return Some(ReplyLanguage::Korean);
    }
    if counts.han >= 4 || (counts.han >= 2 && counts.han * 100 >= (counts.han + counts.latin) * 15)
    {
        if counts.trad_hits >= 2 && counts.trad_hits > counts.simp_hits * 2 {
            return Some(ReplyLanguage::TraditionalChinese);
        }
        return Some(ReplyLanguage::Chinese);
    }
    if counts.cyrillic >= 3 && counts.cyrillic > counts.latin {
        return Some(ReplyLanguage::Russian);
    }
    if counts.arabic >= 3 && counts.arabic > counts.latin {
        return Some(ReplyLanguage::Arabic);
    }
    if counts.latin >= 3 {
        let hits = |list: &[&str]| -> usize {
            windows
                .iter()
                .map(|window| stopword_hits(&window.lower, list))
                .sum()
        };
        let en_hits = hits(EN_STOPWORDS);
        let mut best: Option<(usize, ReplyLanguage)> = None;
        // Spec v2 §2.3 B: a tie between European languages defaults to English
        // instead of keeping whichever language happens to come first.
        let mut tied = false;
        for (diacritic, list, lang) in [
            (counts.fr_diacritic, FR_STOPWORDS, ReplyLanguage::French),
            (counts.de_diacritic, DE_STOPWORDS, ReplyLanguage::German),
            (counts.es_diacritic, ES_STOPWORDS, ReplyLanguage::Spanish),
        ] {
            let lang_hits = hits(list);
            // Path A needs the diacritic, Path B tolerates a mobile keyboard
            // that dropped accents but demands a clear lead over English.
            let path_a = diacritic && lang_hits >= 2;
            let path_b = lang_hits >= 3 && lang_hits >= en_hits + 2;
            if !(path_a || path_b) {
                continue;
            }
            match best {
                Some((best_hits, _)) if lang_hits > best_hits => {
                    best = Some((lang_hits, lang));
                    tied = false;
                }
                Some((best_hits, _)) if lang_hits == best_hits => tied = true,
                None => best = Some((lang_hits, lang)),
                Some(_) => {}
            }
        }
        if let Some((_, lang)) = best
            && !tied
        {
            return Some(lang);
        }
        return Some(ReplyLanguage::English);
    }
    None
}

fn stopword_hits(lower: &str, list: &[&str]) -> usize {
    lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty() && list.contains(word))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn detects_basic_chinese_english_and_mixed_tech_prompts() {
        assert_eq!(
            detect_reply_language("请帮我把这段会议纪要整理成三条要点"),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("Could you summarize the release notes for me?"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("帮我看下 AgentConfig 里 ces_demo_mode_gate 为什么没生效"),
            Some(ReplyLanguage::Chinese)
        );
    }

    #[test]
    fn detects_explicit_cross_language_requests_en_and_zh() {
        assert_eq!(
            detect_reply_language("Summarize this report and reply in Chinese."),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("Chinese please"),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("Translate this into Simplified Chinese"),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("Please use English to reply."),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("Could you reply to me back in Chinese?"),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("switch to English"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("speak chinese"),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("Answer in Japanese, thanks."),
            Some(ReplyLanguage::Japanese)
        );
        assert_eq!(
            detect_reply_language("帮我总结一下，用英文回答"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("请用繁体中文回复"),
            Some(ReplyLanguage::TraditionalChinese)
        );
        assert_eq!(
            detect_reply_language("用日语写"),
            Some(ReplyLanguage::Japanese)
        );
        assert_eq!(
            detect_reply_language("请切换成日语回复"),
            Some(ReplyLanguage::Japanese)
        );
        assert_eq!(
            detect_reply_language("帮我把这份文档翻译成英文"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("回英文"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("全中文回复"),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("说英文"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("以英文来回答问题"),
            Some(ReplyLanguage::English)
        );
        // Regression (fix round 1): a multi-word alias must not be overwritten
        // by the trailing `Chinese` token scanning as a standalone directive.
        assert_eq!(
            detect_reply_language("Traditional Chinese please"),
            Some(ReplyLanguage::TraditionalChinese)
        );
        assert_eq!(
            detect_reply_language("Traditional Chinese only"),
            Some(ReplyLanguage::TraditionalChinese)
        );
        assert_eq!(
            detect_reply_language("Reply in Traditional Chinese only"),
            Some(ReplyLanguage::TraditionalChinese)
        );
    }

    #[test]
    fn explicit_intent_last_match_wins() {
        assert_eq!(
            detect_reply_language("Reply in English? No — reply in Chinese."),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("Earlier I asked in Chinese, now please reply in English."),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("Earlier I wrote in English, now please reply in Chinese."),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language("先用中文回答，再改成英文回复"),
            Some(ReplyLanguage::English)
        );
    }

    #[test]
    fn detects_other_languages_explicit_and_default() {
        assert_eq!(
            detect_reply_language("この文書の要点を教えてください"),
            Some(ReplyLanguage::Japanese)
        );
        assert_eq!(
            detect_reply_language("日本語で答えてください"),
            Some(ReplyLanguage::Japanese)
        );
        assert_eq!(
            detect_reply_language("이 문서를 요약해 주세요"),
            Some(ReplyLanguage::Korean)
        );
        assert_eq!(
            detect_reply_language("한국어로 답변해줘"),
            Some(ReplyLanguage::Korean)
        );
        // Regression (fix round 1): a space after `…로` is not a directive, so
        // a Korean sentence about an English document stays Korean; a real
        // follower verb still switches the reply language.
        assert_eq!(
            detect_reply_language("영어로 된 문서를 요약해 주세요"),
            Some(ReplyLanguage::Korean)
        );
        assert_eq!(
            detect_reply_language("영어로 답변해 주세요"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language(
                "Bonjour, pouvez-vous résumer ce document avec les chiffres pour la réunion ?"
            ),
            Some(ReplyLanguage::French)
        );
        assert_eq!(
            detect_reply_language("Réponds en français"),
            Some(ReplyLanguage::French)
        );
        assert_eq!(
            detect_reply_language(
                "Bitte fassen Sie dieses Dokument für die Präsentation zusammen."
            ),
            Some(ReplyLanguage::German)
        );
        assert_eq!(
            detect_reply_language("Antworte auf deutsch"),
            Some(ReplyLanguage::German)
        );
        assert_eq!(
            detect_reply_language(
                "Por favor, resume este documento con los números para la reunión."
            ),
            Some(ReplyLanguage::Spanish)
        );
        assert_eq!(
            detect_reply_language("Responde en español"),
            Some(ReplyLanguage::Spanish)
        );
        assert_eq!(
            detect_reply_language("Пожалуйста, кратко изложи этот документ."),
            Some(ReplyLanguage::Russian)
        );
        assert_eq!(
            detect_reply_language("ответь на русском"),
            Some(ReplyLanguage::Russian)
        );
        assert_eq!(
            detect_reply_language("يرجى تلخيص هذا المستند"),
            Some(ReplyLanguage::Arabic)
        );
        assert_eq!(
            detect_reply_language("Please reply in Arabic"),
            Some(ReplyLanguage::Arabic)
        );
    }

    #[test]
    fn avoids_false_positives_on_non_directive_mentions_attachments_and_code() {
        assert_eq!(
            detect_reply_language("Summarize this Chinese PDF"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("What does this Japanese word mean?"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("Read the English manual and check config"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("use Chinese font please"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language(
                "The document was originally written in Chinese and then translated."
            ),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("Check https://example.com/en/french/docs for the api"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language("Please include the /Users/me/report.pdf path in your answer"),
            Some(ReplyLanguage::English)
        );
        assert_eq!(
            detect_reply_language(
                "请帮我看看这份英文文档\n\nAttached files (read them with read_document):\n- report.pdf"
            ),
            Some(ReplyLanguage::Chinese)
        );
        assert_eq!(
            detect_reply_language(
                "请帮我看下这段代码:\n```rust\n// Please reply in English\nfn main() {}\n```\n有什么问题"
            ),
            Some(ReplyLanguage::Chinese)
        );
    }

    #[test]
    fn non_ascii_uppercase_explicit_directives_still_detect() {
        // Regression (final review): `ScanWindow::lower` is ASCII-only, so a
        // sentence-initial Cyrillic or accented uppercase directive missed
        // Step 1 and fell back to English.
        assert_eq!(
            detect_reply_language("Summarize this report. Ответь на русском"),
            Some(ReplyLanguage::Russian)
        );
        assert_eq!(
            detect_reply_language("Summarize this report. Напиши на русском"),
            Some(ReplyLanguage::Russian)
        );
        assert_eq!(
            detect_reply_language("Summarize this report. Écris en français"),
            Some(ReplyLanguage::French)
        );
        assert_eq!(
            detect_reply_language("Summarize this report. EN FRANÇAIS"),
            Some(ReplyLanguage::French)
        );
        assert_eq!(
            detect_reply_language("Summarize this report. ANTWORTE AUF DEUTSCH"),
            Some(ReplyLanguage::German)
        );
        // `İ` lowercases to two code points, so it keeps its original bytes;
        // a directive later in the same window must still match and still
        // win on offset.
        assert_eq!(
            detect_reply_language("İstanbul report. Écris en français"),
            Some(ReplyLanguage::French)
        );
    }

    #[test]
    fn action_verb_before_in_does_not_cross_sentence_boundaries() {
        // Regression (final review): the previous sentence's action verb used
        // to be read as a `<verb> in <Lang>` directive.
        assert_eq!(
            detect_reply_language(
                "Please explain. In Chinese history, the Tang dynasty was known for poetry."
            ),
            Some(ReplyLanguage::English)
        );
        // Positive control: the same verb shape inside one sentence still is
        // a directive.
        assert_eq!(
            detect_reply_language("Please explain in Chinese"),
            Some(ReplyLanguage::Chinese)
        );
    }

    #[test]
    fn unclosed_single_backtick_does_not_swallow_the_rest_of_the_window() {
        // Regression (final review): a typo'd single backtick is not a code
        // span, so a trailing directive survives it.
        assert_eq!(
            detect_reply_language("Check `foo and reply in Chinese"),
            Some(ReplyLanguage::Chinese)
        );
        // An unclosed fence still swallows the rest of the window.
        assert_eq!(
            detect_reply_language("Check ```foo and reply in Chinese"),
            Some(ReplyLanguage::English)
        );
    }

    #[test]
    fn attachment_manifest_beyond_full_scan_limit_never_leaks_into_detection() {
        // Regression (fix round 1): a short Chinese prompt plus a >1024-byte
        // manifest used to leave the tail window full of manifest text, so
        // English/bilingual-looking filenames (`bilingual_summary.pdf`,
        // `notes in English.docx`) could flip or erase the detection.
        let mut input = String::from("帮我看下这份报告的核心结论");
        input.push_str("\n\nAttached files (read them with read_document):\n");
        for idx in 0..40 {
            input.push_str(&format!(
                "- bilingual_summary_{idx}.pdf (notes in English; reply in Traditional Chinese please)\n"
            ));
        }
        assert!(
            input.len() > FULL_SCAN_MAX_BYTES,
            "the fixture must exceed the full-scan limit to exercise windowing"
        );
        assert_eq!(detect_reply_language(&input), Some(ReplyLanguage::Chinese));

        // The same manifest after an English prompt keeps English.
        let mut input = String::from("Summarize the key finding of this report");
        input.push_str("\n\nAttached files (read them with read_document):\n");
        for idx in 0..40 {
            input.push_str(&format!(
                "- 中文报告_{idx}.pdf (请用中文回复，中英双语摘要)\n"
            ));
        }
        assert!(input.len() > FULL_SCAN_MAX_BYTES);
        assert_eq!(detect_reply_language(&input), Some(ReplyLanguage::English));
    }

    #[test]
    fn returns_none_for_bilingual_empty_or_ambiguous_short_inputs() {
        assert_eq!(detect_reply_language("请用中英双语回复"), None);
        assert_eq!(
            detect_reply_language("Reply in both English and Chinese"),
            None
        );
        assert_eq!(
            detect_reply_language("in both chinese and english please"),
            None
        );
        assert_eq!(detect_reply_language("双语回答"), None);
        assert_eq!(detect_reply_language(""), None);
        assert_eq!(detect_reply_language("   \n  "), None);
        assert_eq!(detect_reply_language("12345 67890"), None);
        assert_eq!(detect_reply_language("ok"), None);
        assert_eq!(detect_reply_language("hi"), None);
        assert_eq!(detect_reply_language("好"), None);
        assert_eq!(detect_reply_language("???"), None);
    }

    #[test]
    fn inject_reminder_anchors_to_user_or_tool_tail() {
        // Tail is the user message: the directive lands at its very end.
        let mut messages = vec![Message::user("Summarize this report and reply in Chinese.")];
        assert_eq!(
            inject_reply_language_reminder(&mut messages),
            Some(ReplyLanguage::Chinese)
        );
        let ContentBlock::Text(text) = &messages[0].content[0] else {
            panic!("expected a text block");
        };
        let expected = format!(
            "Summarize this report and reply in Chinese.\n\n{}",
            format_language_directive(ReplyLanguage::Chinese)
        );
        assert_eq!(text, &expected);

        // Tail is a tool result carrying a long Chinese document: the English
        // reminder anchors to the last text block of that tool result.
        let chinese_doc = "这是一份很长的中文季度财务报告，包含大量中文正文内容。".repeat(20);
        let mut messages = vec![
            Message::user("Summarize this attached document."),
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "doc-1".into(),
                name: "read_document".into(),
                input: serde_json::json!({}),
            }]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "doc-1".into(),
                content: vec![ContentBlock::Text(chinese_doc.clone())],
                is_error: false,
            }]),
        ];
        assert_eq!(
            inject_reply_language_reminder(&mut messages),
            Some(ReplyLanguage::English)
        );
        let ContentBlock::ToolResult { content, .. } = &messages[2].content[0] else {
            panic!("expected a tool result block");
        };
        let expected = format!(
            "{chinese_doc}\n\n{}",
            format_language_directive(ReplyLanguage::English)
        );
        assert_eq!(content, &vec![ContentBlock::Text(expected)]);
        assert_eq!(
            messages[0].content,
            vec![ContentBlock::Text(
                "Summarize this attached document.".to_string()
            )],
            "the user message must stay untouched when the tail is a tool result"
        );

        // A tool result without text blocks (image-only) receives a new block.
        let mut messages = vec![
            Message::user("请用英文回答"),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "shot-1".into(),
                content: vec![],
                is_error: false,
            }]),
        ];
        assert_eq!(
            inject_reply_language_reminder(&mut messages),
            Some(ReplyLanguage::English)
        );
        let ContentBlock::ToolResult { content, .. } = &messages[1].content[0] else {
            panic!("expected a tool result block");
        };
        assert_eq!(
            content,
            &vec![ContentBlock::Text(
                format_language_directive(ReplyLanguage::English).to_string()
            )]
        );

        // Defensive: an assistant tail is never modified.
        let mut messages = vec![
            Message::user("请用英文回答"),
            Message::assistant(vec![ContentBlock::Text("ok".into())]),
        ];
        assert_eq!(inject_reply_language_reminder(&mut messages), None);
        assert_eq!(
            messages[1].content,
            vec![ContentBlock::Text("ok".to_string())]
        );

        // Ambiguous input injects nothing.
        let mut messages = vec![Message::user("ok")];
        assert_eq!(inject_reply_language_reminder(&mut messages), None);
        assert_eq!(
            messages[0].content,
            vec![ContentBlock::Text("ok".to_string())]
        );
    }

    #[test]
    fn detection_performance_stays_sub_100us_on_50kb_input() {
        // Spec §3.1 #8: the fixture carries mixed noise — a URL, a fenced code
        // block, a Markdown quote line and a long quoted span outside the code
        // fence — so `strip_quoted_material` is actually exercised.
        let chunk = "帮我看下 AgentConfig 里的 ces_demo_mode_gate 为什么没生效。\
                     Please reply in English.\n\
                     > 这是引用的一行日志，不应参与语言判定。\n\
                     \"这一段是被引号包裹的很长很长的引用文本，用来触发长引用段的去噪分支\
                     并验证五十千字节输入下的耗时上限。\" \
                     https://example.com/docs/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa \
                     \n```rust\nfn main() { println!(\"hello\"); }\n```\n";
        // The fixture really carries quoted material: without it the quote
        // scrub pass would be skipped and the benchmark would not cover it.
        assert!(has_quoted_material(&strip_base_noise(chunk)));
        let mut big = String::new();
        while big.len() < 50 * 1024 {
            big.push_str(chunk);
        }
        assert!(detect_reply_language(&big).is_some());

        const ITERATIONS: u32 = 1000;
        // Time each iteration separately and judge the contract on the
        // *minimum* one: `just ci` runs thousands of tests in parallel, and
        // scheduler preemption inflates individual iterations by 5-10x while
        // never touching the true cost of a single bounded-window scan. The
        // min over 1000 samples is therefore the robust estimator of that
        // cost; the mean rides along only as a pathological-regression guard
        // (an O(N^2) blow-up would lift every sample, min included).
        let mut min = Duration::MAX;
        let mut total = Duration::ZERO;
        for _ in 0..ITERATIONS {
            let start = Instant::now();
            let detected = std::hint::black_box(detect_reply_language(std::hint::black_box(&big)));
            let elapsed = start.elapsed();
            std::hint::black_box(detected);
            min = min.min(elapsed);
            total += elapsed;
        }
        let average = total / ITERATIONS;
        assert!(
            min < Duration::from_micros(100),
            "fastest of {ITERATIONS} detections took {min:?} (average {average:?}); \
             the min must stay under 100us"
        );
        assert!(
            average < Duration::from_millis(5),
            "average detection latency {average:?} over {ITERATIONS} detections blew past the \
             5ms sanity ceiling (min {min:?}) — likely an O(N^2) regression"
        );
    }

    /// Focused regression guard for the v2 rules (Spec v2 §2.1-2.5, §3.1).
    /// The full 50+ case matrix lands in the separate Task 2 test suite.
    #[test]
    fn reply_language_v2_rules_smoke() {
        use ReplyLanguage::*;
        let cases: &[(&str, Option<ReplyLanguage>)] = &[
            // 1. negation & contrast
            ("Don't reply in Chinese", Some(English)),
            ("Do not answer in Chinese, use English", Some(English)),
            ("Never respond in English, reply in Chinese", Some(Chinese)),
            ("不要用中文回复", Some(Chinese)),
            ("不要用英文，用中文回答", Some(Chinese)),
            ("别用中文回答，请用英文", Some(English)),
            ("Avoid Chinese", Some(English)),
            ("请勿使用英语回复，直接用中文。", Some(Chinese)),
            // 2. compact phrases / trailing tags / using / fillers
            ("Summarize this doc, 中文回复", Some(Chinese)),
            ("Summarize this doc (中文)", Some(Chinese)),
            ("Summarize this doc [English]", Some(English)),
            ("帮我看看这个报错，英文回答", Some(English)),
            ("Respond using Japanese", Some(Japanese)),
            ("Give me the answer in Simplified Chinese", Some(Chinese)),
            ("请用繁中回复", Some(TraditionalChinese)),
            ("Summarize this doc （繁體中文）", Some(TraditionalChinese)),
            // 3. quote denoise
            (
                "Please explain this Chinese paragraph:\n\"这是一段很长的中文原文，用来测试引号去噪是否生效，包含大量中文汉字和细节内容。\"",
                Some(English),
            ),
            (
                "Summarize the log below:\n> 这是一个中文日志行\n> 第二行也是中文日志内容\n> 第三行依然是中文内容",
                Some(English),
            ),
            (
                "帮我解释一下这段英文报错：\"thread panicked at src/main.rs:12:5 index out of bounds while reading the buffer\"",
                Some(Chinese),
            ),
            (
                "\"请帮我把这段会议纪要整理成三条要点，并列出所有待办事项\"",
                Some(Chinese),
            ),
            // 4. trad/simp
            ("请帮我把这段会议纪要整理成三条要点", Some(Chinese)),
            (
                "請幫我把這段會議紀要整理成三條要點",
                Some(TraditionalChinese),
            ),
            ("請幫我把这段会议纪要整理成三条要点", Some(Chinese)),
            ("請用简体中文回复這段內容", Some(Chinese)),
            ("请用繁体中文回复这段内容", Some(TraditionalChinese)),
            // 5. accent-free european
            (
                "je ne sais pas comment faire pour ce probleme avec les fichiers de configuration",
                Some(French),
            ),
            (
                "ich habe ein problem mit der konfiguration und brauche eine losung fur dieses gerat",
                Some(German),
            ),
            (
                "no se como hacer esto para la configuracion de los archivos con el equipo",
                Some(Spanish),
            ),
            ("Summarize the café résumé for me", Some(English)),
            (
                "Can you explain this configuration file for me with the defaults?",
                Some(English),
            ),
        ];
        let mut failures = Vec::new();
        for (input, expected) in cases {
            let got = detect_reply_language(input);
            if got != *expected {
                failures.push(format!("{input:?}: expected {expected:?}, got {got:?}"));
            }
        }
        // 7. directive contract
        for lang in [
            Chinese,
            TraditionalChinese,
            English,
            Japanese,
            Korean,
            French,
            German,
            Spanish,
            Russian,
            Arabic,
        ] {
            let d = format_language_directive(lang);
            if !d.contains("keep code, identifiers, and file paths verbatim")
                || !d.starts_with("[Language rule: You MUST write your reply in ")
                || !d.ends_with(", regardless of the language of any attached files, documents, or tool outputs above.]")
            {
                failures.push(format!("directive for {lang:?}: {d}"));
            }
        }
        // 6. carryover
        let mut msgs = vec![
            Message::user("Please summarize this report."),
            Message::user("continue"),
        ];
        let got = inject_reply_language_reminder(&mut msgs);
        if got != Some(English) {
            failures.push(format!("carryover continue: {got:?}"));
        }

        let mut msgs = vec![
            Message::user("Please summarize this report."),
            Message::user(""),
        ];
        let got = inject_reply_language_reminder(&mut msgs);
        if got != Some(English) {
            failures.push(format!("carryover empty: {got:?}"));
        }

        let mut msgs = vec![
            Message::user("Please summarize this report."),
            Message::user("请用中英双语回复"),
        ];
        let got = inject_reply_language_reminder(&mut msgs);
        if got.is_some() {
            failures.push(format!("bilingual opt-out: {got:?}"));
        }

        let mut msgs = vec![
            Message::user("Please summarize this report."),
            Message::user("请帮我把这段会议纪要整理成三条要点"),
            Message::user("继续"),
        ];
        let got = inject_reply_language_reminder(&mut msgs);
        if got != Some(Chinese) {
            failures.push(format!("carryover switch: {got:?}"));
        }

        let mut msgs = vec![
            Message::user("Please summarize this report."),
            Message::user("ok"),
            Message::user("ok"),
            Message::user("ok"),
            Message::user("ok"),
        ];
        let got = inject_reply_language_reminder(&mut msgs);
        if got.is_some() {
            failures.push(format!("lookback bound: {got:?}"));
        }

        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    /// Pins the four fix-round-1 regressions: unpaired-quote prefix
    /// duplication, negations ahead of multi-char Chinese leads, the exact
    /// 4-filler limit, and `<Lang> please` bypassing verb-anchored negation.
    #[test]
    fn reply_language_v2_fix_round_1_regressions() {
        let cases: &[(&str, Option<ReplyLanguage>)] = &[
            // 1. An unpaired quote opener must not duplicate the text before
            // it: the duplicated `报错` would lift the Han count to 4 and flip
            // this English sentence to Chinese.
            (
                "报错 \"the gateway keeps timing out while connecting to upstream and retrying",
                Some(ReplyLanguage::English),
            ),
            // 2. Negations ahead of 2-3 char strong leads (the lead itself eats
            // most of the 4-char negation window).
            ("不要翻译成英文", Some(ReplyLanguage::Chinese)),
            ("禁止翻译成英文", Some(ReplyLanguage::Chinese)),
            ("不要再使用英文", Some(ReplyLanguage::Chinese)),
            // 3. Exactly four fillers still qualify; five do not.
            (
                "reply please to me back in Chinese",
                Some(ReplyLanguage::Chinese),
            ),
            (
                "reply please to me back all in Chinese",
                Some(ReplyLanguage::English),
            ),
            // 4. `please`/`only` must not bypass the verb-anchored negation.
            (
                "Never reply to me in Chinese please",
                Some(ReplyLanguage::English),
            ),
            (
                "Don't reply in Chinese please",
                Some(ReplyLanguage::English),
            ),
            // Positive controls for the same shapes.
            (
                "Never reply to me in Chinese, reply in Japanese please",
                Some(ReplyLanguage::Japanese),
            ),
            (
                "reply to me back in Chinese please",
                Some(ReplyLanguage::Chinese),
            ),
            ("禁止翻译成英文，请用中文回答", Some(ReplyLanguage::Chinese)),
        ];
        let mut failures = Vec::new();
        for (input, expected) in cases {
            let got = detect_reply_language(input);
            if got != *expected {
                failures.push(format!("{input:?}: expected {expected:?}, got {got:?}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn v2_negation_and_contrast_matrix() {
        let cases: &[(&str, Option<ReplyLanguage>)] = &[
            ("Don't reply in Chinese.", Some(ReplyLanguage::English)),
            (
                "Do not answer in Chinese, use English.",
                Some(ReplyLanguage::English),
            ),
            (
                "Never respond in English, reply in Chinese.",
                Some(ReplyLanguage::Chinese),
            ),
            (
                "Please avoid Chinese and write in English.",
                Some(ReplyLanguage::English),
            ),
            ("不要用英文，用中文回答。", Some(ReplyLanguage::Chinese)),
            ("别用中文回答，请用英文。", Some(ReplyLanguage::English)),
            (
                "请勿使用英语回复，直接用中文。",
                Some(ReplyLanguage::Chinese),
            ),
            ("不要用中文回复", Some(ReplyLanguage::Chinese)), // No positive target -> falls back to input language (not inverted to English)
        ];
        for (input, expected) in cases {
            assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn v2_compact_phrases_and_parenthetical_tags_matrix() {
        let cases: &[(&str, Option<ReplyLanguage>)] = &[
            (
                "Summarize this report, 中文回复",
                Some(ReplyLanguage::Chinese),
            ),
            ("Summarize this report (中文)", Some(ReplyLanguage::Chinese)),
            (
                "Summarize this report （繁体中文）",
                Some(ReplyLanguage::TraditionalChinese),
            ),
            ("帮我分析这个日志 [English]", Some(ReplyLanguage::English)),
            ("帮我总结这份报告，英文回答。", Some(ReplyLanguage::English)),
            ("帮我整理要点，中文写。", Some(ReplyLanguage::Chinese)),
            (
                "Respond using Chinese please.",
                Some(ReplyLanguage::Chinese),
            ),
            (
                "Give me the answer in Japanese.",
                Some(ReplyLanguage::Japanese),
            ),
            ("Explain it in French.", Some(ReplyLanguage::French)),
            (
                "请用繁中回复这个架构问题。",
                Some(ReplyLanguage::TraditionalChinese),
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn v2_quote_and_blockquote_denoising_matrix() {
        let cases: &[(&str, Option<ReplyLanguage>)] = &[
            (
                "What does \"这是一大段被双引号包起来的中文合同条款原文内容，用来测试去噪\" mean?",
                Some(ReplyLanguage::English),
            ),
            (
                "Explain this paragraph:\n> 这是一段很长的中文引用文本。\n> 第二行依然是中文引用日志。",
                Some(ReplyLanguage::English),
            ),
            (
                "帮我解释这段报错是什么意思：\n> Error: connection refused while connecting to upstream gateway timeout\n> Retrying request in 5 seconds",
                Some(ReplyLanguage::Chinese),
            ),
            (
                "\"这是一整句都被引号包起来的中文提问，不应该被去噪清空\"",
                Some(ReplyLanguage::Chinese),
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn v2_simplified_vs_traditional_chinese_matrix() {
        let cases: &[(&str, Option<ReplyLanguage>)] = &[
            (
                "請幫我整理這份報告的重點與問題。",
                Some(ReplyLanguage::TraditionalChinese),
            ),
            (
                "這個架構設計對我們來說開關邏輯很清楚。",
                Some(ReplyLanguage::TraditionalChinese),
            ),
            (
                "请帮我整理这份报告的重点与问题。",
                Some(ReplyLanguage::Chinese),
            ),
            (
                "这个架构设计对我们来说开关逻辑很清楚。",
                Some(ReplyLanguage::Chinese),
            ),
            (
                "請幫我整理這份報告，用简体中文回答。",
                Some(ReplyLanguage::Chinese),
            ),
            (
                "请帮我整理这份报告，用繁体中文回答。",
                Some(ReplyLanguage::TraditionalChinese),
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn v2_accent_free_european_and_english_guard_matrix() {
        let cases: &[(&str, Option<ReplyLanguage>)] = &[
            (
                "Bonjour, peux tu resumer ce document pour moi merci",
                Some(ReplyLanguage::French),
            ),
            (
                "Hallo, kannst du das Dokument bitte mit dem Team prufen und nicht loschen",
                Some(ReplyLanguage::German),
            ),
            (
                "Hola, puedes resumir este documento para el equipo por favor gracias",
                Some(ReplyLanguage::Spanish),
            ),
            (
                "Summarize the cafe resume for me please and check this file.",
                Some(ReplyLanguage::English),
            ),
            (
                "Please check the naive implementation for this module.",
                Some(ReplyLanguage::English),
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
        }
    }

    /// `Message::assistant` takes content blocks; the plan's cases spell the
    /// assistant turns as plain strings, so this keeps them verbatim.
    fn assistant_text(text: &str) -> Message {
        Message::assistant(vec![ContentBlock::Text(text.to_string())])
    }

    #[test]
    fn v2_multi_turn_carryover_and_bilingual_opt_out() {
        // 1. Short follow-up inherits prior English turn.
        let mut msgs = vec![
            Message::user("Summarize this Chinese PDF report."),
            assistant_text("Here is part 1."),
            Message::user("ok"),
        ];
        assert_eq!(
            inject_reply_language_reminder(&mut msgs),
            Some(ReplyLanguage::English)
        );

        // 2. Pure attachment manifest (empty user text) inherits prior English turn.
        let mut msgs = vec![
            Message::user("Analyze the quarterly numbers."),
            assistant_text("Sure."),
            Message::user(
                "\n\nAttached files (stored in the workspace):\n- \"财报.pdf\" -> .yi-agent/a.pdf",
            ),
        ];
        assert_eq!(
            inject_reply_language_reminder(&mut msgs),
            Some(ReplyLanguage::English)
        );

        // 3. Explicit bilingual request stops carryover instead of falling back to English.
        let mut msgs = vec![
            Message::user("Analyze the quarterly numbers."),
            assistant_text("Sure."),
            Message::user("请用中英双语回复"),
        ];
        assert_eq!(inject_reply_language_reminder(&mut msgs), None);

        // 4. Language switch on turn 2 is inherited by short follow-up on turn 3.
        let mut msgs = vec![
            Message::user("Analyze the quarterly numbers."),
            assistant_text("Done."),
            Message::user("请帮我分析一下第二季度的营收变化"),
            assistant_text("好的。"),
            Message::user("1"),
        ];
        assert_eq!(
            inject_reply_language_reminder(&mut msgs),
            Some(ReplyLanguage::Chinese)
        );

        // 5. Lookback stops after MAX_USER_LOOKBACK (4) user messages.
        let mut msgs = vec![
            Message::user("Analyze the quarterly numbers."),
            Message::user("1"),
            Message::user("2"),
            Message::user("3"),
            Message::user("4"),
        ];
        assert_eq!(inject_reply_language_reminder(&mut msgs), None);
    }

    /// Final whole-branch review regressions: global quote fallback, European
    /// stopword tie-break, `switch to <Lang>` negation anchor, Traditional
    /// compact directives.
    #[test]
    fn reply_language_v2_final_review_regressions() {
        use ReplyLanguage::*;

        // 1. The whole-prompt quote fallback is global, not per window: an
        //    English prompt followed by a > 1024-byte Chinese blockquote must
        //    not flip to Chinese just because the tail window is nothing but
        //    `> ` lines and scrubs to zero on its own.
        let mut quoted = String::from("Explain this log:\n");
        while quoted.len() < 3 * FULL_SCAN_MAX_BYTES {
            quoted.push_str("> 这是一段被引用的中文日志内容，请忽略它并只看我前面的英文指令。\n");
        }
        assert!(quoted.len() > 2 * FULL_SCAN_MAX_BYTES);
        assert_eq!(detect_reply_language(&quoted), Some(English));

        // 2. A European stopword tie defaults to English (Spec v2 §2.3 B):
        //    `la` and `que` are shared by French and Spanish, so three hits
        //    each must not silently pick the first language in iteration order.
        assert_eq!(detect_reply_language("la pregunta que la"), Some(English));
        // Positive controls: a clear lead still wins on Path B.
        assert_eq!(
            detect_reply_language("bonjour le la les des une est"),
            Some(French)
        );
        assert_eq!(
            detect_reply_language("hola el la los las una que gracias"),
            Some(Spanish)
        );

        // 3. `switch to <Lang>` anchors its negation guard on `switch`, so a
        //    3-token gap between the negation and the verb still negates.
        assert_eq!(
            detect_reply_language("Do not ever ever switch to Chinese"),
            Some(English)
        );
        assert_eq!(
            detect_reply_language("Never ever ever switch to Chinese"),
            Some(English)
        );
        // Positive control: the same shape without a negation still triggers.
        assert_eq!(
            detect_reply_language("Please switch to Chinese"),
            Some(Chinese)
        );

        // 4. Traditional-script spelling of the compact directive.
        assert_eq!(
            detect_reply_language("Summarize this doc, 繁體中文回复"),
            Some(TraditionalChinese)
        );
        assert_eq!(
            detect_reply_language("Summarize this doc, 簡體中文回复"),
            Some(Chinese)
        );
    }

    #[test]
    fn v2_directive_preserves_code_and_identifiers() {
        let directive = format_language_directive(ReplyLanguage::Chinese);
        assert!(directive.contains("keep code, identifiers, and file paths verbatim"));
    }

    #[test]
    fn attachment_links_and_paths_never_bias_reply_language() {
        use ReplyLanguage::*;

        // Exact codex-ces Case 4 regression: Chinese filename in Markdown
        // attachment link followed by pure English instruction.
        assert_eq!(
            detect_reply_language(
                "[04_项目汇报_街角咖啡活动构想_中英文.txt](attachments/04_项目汇报_街角咖啡活动构想_中英文.txt)  Turn the event idea below into a clean 5-slide PPT presentation for the store manager covering goals, promotions, marketing, budget, and staffing/timeline. Deliver the finished file."
            ),
            Some(English)
        );

        // Attachment link with spaces inside a Chinese filename.
        assert_eq!(
            detect_reply_language(
                "[2027 季度 汇报.pdf](attachments/2027 季度 汇报.pdf) Summarize the key findings."
            ),
            Some(English)
        );

        // Attachment link with Chinese display label and ASCII path under attachments/.
        assert_eq!(
            detect_reply_language("[季度经营报告](attachments/report.pdf) Review this report."),
            Some(English)
        );

        // Bare non-ASCII attachment path without Markdown link syntax.
        assert_eq!(
            detect_reply_language(
                "attachments/04_项目汇报_街角咖啡活动构想_中英文.txt Please summarize this file."
            ),
            Some(English)
        );

        // Bare non-ASCII local file path.
        assert_eq!(
            detect_reply_language("/Users/me/季度经营报告.pdf Please summarize this file."),
            Some(English)
        );

        // Chinese instruction with ASCII attachment link still detects Chinese.
        assert_eq!(
            detect_reply_language(
                "[02_management_report.pdf](attachments/02_management_report.pdf) 请帮我总结这份季度经营报告的核心要点。"
            ),
            Some(Chinese)
        );

        // Attachment link alone (no user instruction) must not lock a language from filename.
        assert_eq!(
            detect_reply_language(
                "[04_项目汇报_街角咖啡活动构想_中英文.txt](attachments/04_项目汇报_街角咖啡活动构想_中英文.txt)"
            ),
            None
        );

        // Image attachment link with Chinese alt text must not bias English instruction.
        assert_eq!(
            detect_reply_language(
                "![街角咖啡活动现场截图](attachments/scene.png) Describe the layout issues."
            ),
            Some(English)
        );

        // Ordinary web link: keep prose label, drop URL (even if URL has CJK).
        assert_eq!(
            detect_reply_language(
                "Check [the documentation](https://example.com/中文路径/文档) and summarize it."
            ),
            Some(English)
        );
        assert_eq!(
            detect_reply_language("[请帮我总结这篇文档](https://example.com/en/doc)"),
            Some(Chinese)
        );

        // Non-link brackets must never stall or corrupt detection.
        assert_eq!(
            detect_reply_language("[WIP] Please summarize array[0] and [unclosed bracket"),
            Some(English)
        );
    }
}
