//! Streaming tool-call summary extraction and incremental token counting.
//!
//! While the model streams a tool call's JSON arguments we want a compact WIP
//! indicator (the tool's key argument, e.g. a file path or command) and a
//! running token estimate. Both must be derived from partial JSON fragments
//! without waiting for the whole payload to arrive.

// TODO(Task 3): remove this allow once `translate.rs` wires the module in.
#![allow(dead_code)]

use yi_agent_core::token_estimate::IncrementalTokenCounter;

pub(crate) const STREAM_TOKEN_EMIT_STEP: u32 = 32;
pub(crate) const MAX_PREFIX_BUF_BYTES: usize = 64 * 1024;

pub(crate) fn summary_key_for_tool(name: &str) -> Option<&'static str> {
    match name {
        "read" | "write" | "edit" | "view_image" | "Skill" => Some("path"),
        "bash" | "process_start" => Some("command"),
        "grep" | "glob" => Some("pattern"),
        "web_fetch" => Some("url"),
        "web_search" => Some("query"),
        _ => None,
    }
}

/// Advances past ASCII whitespace starting at `i`.
fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Scans a JSON string literal starting at `start` (where `bytes[start] == b'"'`)
/// and returns the byte index of its closing unescaped quote.
///
/// Returns `None` if the closing quote has not arrived yet.
fn scan_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    debug_assert_eq!(bytes[start], b'"');
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

pub(crate) fn extract_top_level_string_field(buf: &str, target_key: &str) -> Option<String> {
    let bytes = buf.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    i += 1;

    loop {
        i = skip_ws(bytes, i);
        if i >= bytes.len() || bytes[i] != b'"' {
            return None;
        }
        let key_start = i;
        let key_end = scan_string_end(bytes, i)?;
        let key = serde_json::from_str::<String>(&buf[key_start..=key_end]).ok()?;
        i = skip_ws(bytes, key_end + 1);
        if i >= bytes.len() || bytes[i] != b':' {
            return None;
        }
        i = skip_ws(bytes, i + 1);
        if i >= bytes.len() {
            return None;
        }

        if key == target_key && bytes[i] == b'"' {
            let end = scan_string_end(bytes, i)?;
            return serde_json::from_str::<String>(&buf[i..=end]).ok();
        }

        // Skip a non-target (or non-string) value cleanly.
        match bytes[i] {
            b'"' => {
                let end = scan_string_end(bytes, i)?;
                i = end + 1;
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                while i < bytes.len() {
                    match bytes[i] {
                        b'"' => {
                            let end = scan_string_end(bytes, i)?;
                            i = end + 1;
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                if depth != 0 {
                    return None;
                }
            }
            _ => {
                while i < bytes.len() && bytes[i] != b',' && bytes[i] != b'}' {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
            }
        }

        i = skip_ws(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b',' {
            i += 1;
            continue;
        }
        // Closing brace (target key absent) or malformed input.
        return None;
    }
}

#[derive(Debug)]
pub(crate) struct StreamingUpdate {
    pub(crate) tokens: u32,
    pub(crate) extracted_summary: Option<(&'static str, String)>,
    pub(crate) should_emit: bool,
}

pub(crate) struct StreamingToolState {
    counter: IncrementalTokenCounter,
    last_emitted_tokens: u32,
    summary_key: Option<&'static str>,
    summary_extracted: bool,
    prefix_buf: String,
}

impl StreamingToolState {
    pub(crate) fn new(tool_name: &str) -> Self {
        Self {
            counter: IncrementalTokenCounter::default(),
            last_emitted_tokens: 0,
            summary_key: summary_key_for_tool(tool_name),
            summary_extracted: false,
            prefix_buf: String::new(),
        }
    }

    pub(crate) fn push_delta(&mut self, partial_json: &str) -> StreamingUpdate {
        self.counter.push(partial_json);
        let tokens = u32::try_from(self.counter.tokens()).unwrap_or(u32::MAX);

        let mut extracted_summary = None;
        if !self.summary_extracted
            && let Some(key) = self.summary_key
        {
            // Append only what fits under the cap so a single huge delta
            // cannot grow the buffer beyond `MAX_PREFIX_BUF_BYTES`.
            let remaining = MAX_PREFIX_BUF_BYTES.saturating_sub(self.prefix_buf.len());
            let take = if partial_json.len() <= remaining {
                partial_json.len()
            } else {
                let mut end = remaining;
                while end > 0 && !partial_json.is_char_boundary(end) {
                    end -= 1;
                }
                end
            };
            self.prefix_buf.push_str(&partial_json[..take]);
            if let Some(val) = extract_top_level_string_field(&self.prefix_buf, key) {
                self.summary_extracted = true;
                self.prefix_buf.clear();
                self.prefix_buf.shrink_to_fit();
                extracted_summary = Some((key, val));
            } else if take < partial_json.len() || self.prefix_buf.len() >= MAX_PREFIX_BUF_BYTES {
                // The field sits past the cap; stop buffering to bound memory.
                self.summary_extracted = true;
                self.prefix_buf.clear();
                self.prefix_buf.shrink_to_fit();
            }
        }

        let should_emit = extracted_summary.is_some()
            || tokens.saturating_sub(self.last_emitted_tokens) >= STREAM_TOKEN_EMIT_STEP;
        if should_emit {
            self.last_emitted_tokens = tokens;
        }

        StreamingUpdate {
            tokens,
            extracted_summary,
            should_emit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_path_once_closing_quote_arrives() {
        let mut st = StreamingToolState::new("read");
        let first = st.push_delta(r#"{"path":"src/a"#);
        assert!(first.extracted_summary.is_none());

        let second = st.push_delta(r#".rs","content":"..."#);
        let (key, val) = second
            .extracted_summary
            .expect("summary extracted once closing quote arrives");
        assert_eq!(key, "path");
        assert_eq!(val, "src/a.rs");

        // Already extracted: later deltas never re-extract.
        let third = st.push_delta(r#"}"#);
        assert!(third.extracted_summary.is_none());
    }

    #[test]
    fn handles_escaped_quotes_and_unicode_in_command() {
        let raw = r#"{"command":"echo \"hello\\n世界\""}"#;
        let got = extract_top_level_string_field(raw, "command");
        assert_eq!(got.as_deref(), Some(r#"echo "hello\n世界""#));
    }

    #[test]
    fn skips_earlier_nested_object_before_target_key() {
        let raw = r#"{"meta":{"path":"wrong"},"path":"right.rs"}"#;
        let got = extract_top_level_string_field(raw, "path");
        assert_eq!(got.as_deref(), Some("right.rs"));
    }

    #[test]
    fn caps_prefix_buffer_when_large_field_precedes_path() {
        let mut st = StreamingToolState::new("write");
        // `"content"` value of 70 KiB precedes `"path"`.
        let head = r#"{"content":""#;
        let big = "x".repeat(70 * 1024);
        let tail = r#"","path":"a.rs"}"#;

        let mut emitted = Vec::new();
        for chunk in [head, big.as_str(), tail] {
            let upd = st.push_delta(chunk);
            if let Some(s) = upd.extracted_summary {
                emitted.push(s);
            }
        }

        assert!(emitted.is_empty(), "cap must stop extraction attempts");
        assert!(st.summary_extracted);
        assert!(st.prefix_buf.is_empty());
    }

    #[test]
    fn throttles_emissions_to_32_token_steps_but_emits_immediately_on_summary() {
        let mut st = StreamingToolState::new("bash");

        // First delta carries the whole summary: emits immediately even though
        // the token count is far below the 32-token step.
        let first = st.push_delta(r#"{"command":"ls"}"#);
        assert!(first.extracted_summary.is_some());
        assert!(first.should_emit);
        assert!(first.tokens < STREAM_TOKEN_EMIT_STEP);

        // 100 more ASCII chars: +28 tokens, below the step -> no emit.
        let small = format!("\"{}\"", "x".repeat(100));
        let before_step = st.push_delta(&small);
        assert!(
            !before_step.should_emit,
            "delta below step must not emit (tokens={})",
            before_step.tokens
        );

        // Another 16 ASCII chars push the delta since the last emit to >= 32.
        let step = st.push_delta(&"x".repeat(16));
        assert!(
            step.should_emit,
            "delta >= {STREAM_TOKEN_EMIT_STEP} must emit (tokens={})",
            step.tokens
        );
    }
}
