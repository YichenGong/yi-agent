//! CES Demo progressive deterministic load-shedding for `oellm runtime failed:
//! inference_failed (-4)` retries.
//!
//! Pure, deterministic, zero-network helper: given the frozen outbound message
//! list and a retry `level`, produce a progressively lighter *copy* of that
//! list. The caller (`agent.rs`) applies it to the outbound request clone only,
//! so the persisted `Session` and its `.jsonl` transcript stay verbatim.
//!
//! Levels:
//! - `1`: keep the initial prompt and the last 8 messages; truncate old large
//!   `ToolResult` text blocks, replace old inline screenshots with a text
//!   placeholder, and compact old large `ToolUse` inputs (keeping `path`).
//! - `2`: keep the initial prompt plus a recovery bridge note plus the last
//!   (at most) 6 paired-safe tail messages.
//! - `3` and above: same as level 2 with at most 4 tail messages, and level-1
//!   payload shedding applied to the non-final tail messages as well.
//!
//! Every level never mutates the caller's history, always preserves the first
//! `Role::User` message (the original task prompt), and never lets the kept
//! tail start on an orphaned `Role::Tool` result.

use serde_json::{Map, Value};

use crate::message::{ContentBlock, Message, Role};
use crate::provider::ProviderError;

/// Old `ToolResult` text blocks longer than this many characters are truncated.
const OLD_TOOL_RESULT_TEXT_MAX_CHARS: usize = 400;
/// Characters kept from the head of a truncated old `ToolResult` text block.
const OLD_TOOL_RESULT_HEAD_CHARS: usize = 200;
/// Characters kept from the tail of a truncated old `ToolResult` text block.
const OLD_TOOL_RESULT_TAIL_CHARS: usize = 100;
/// Marker inserted where an old `ToolResult` text block was cut.
const TOOL_RESULT_TRUNCATION_MARKER: &str = "\n[... truncated for inference recovery ...]\n";
/// Serialized input size above which an old `ToolUse` input is compacted.
const OLD_TOOL_USE_INPUT_MAX_BYTES: usize = 600;
/// Placeholder that replaces an old inline screenshot inside a tool result.
const OMITTED_IMAGE_PLACEHOLDER: &str = "[Image omitted for inference recovery]";
/// Reason recorded in a compacted old `ToolUse` input.
const OMITTED_INPUT_REASON: &str = "large tool input omitted for inference recovery";
/// Bridge note inserted between the preserved prompt and the kept tail.
const RECOVERY_BRIDGE_NOTE: &str = "[System recovery notice] Earlier intermediate turns were omitted to recover from a model runtime memory/context error. Inspect workspace files if needed and finish delivering the task.";
/// Level 1 keeps this many trailing messages verbatim.
const LEVEL_ONE_TAIL_MESSAGES: usize = 8;
/// Level 2 keeps at most this many paired-safe trailing messages.
const LEVEL_TWO_TAIL_MESSAGES: usize = 6;
/// Level 3 and above keep at most this many paired-safe trailing messages.
const LEVEL_THREE_TAIL_MESSAGES: usize = 4;

/// Returns `true` when `error` is a server-side oellm inference failure
/// (`inference_failed` / `oellm runtime failed`) that warrants context
/// load-shedding before retrying.
pub(crate) fn is_oellm_inference_failed(error: &ProviderError) -> bool {
    let ProviderError::Server(message) = error else {
        return false;
    };
    let lowered = message.to_ascii_lowercase();
    lowered.contains("inference_failed") || lowered.contains("oellm runtime failed")
}

/// What one load-shedding pass did, for logging on the retry path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LoadShedStats {
    pub level: u8,
    pub messages_before: usize,
    pub messages_after: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
}

/// Produce a progressively lighter copy of `messages` for retry attempt `level`
/// (`1` = old tool payload shedding, `2` = keep initial prompt + last 6 paired
/// messages, `>= 3` = keep initial prompt + last 4 paired messages).
///
/// Guarantees:
/// - Never mutates caller's `Session` or original messages.
/// - Always preserves the first `Role::User` message (original task prompt) if present.
/// - Never leaves an orphaned `Role::Tool` message without its preceding
///   `Role::Assistant` `ToolUse` message, and never leaves a trailing unpaired
///   `ToolUse` inside the cut boundary.
pub(crate) fn shed_messages_for_inference_retry(
    messages: &[Message],
    level: u8,
) -> (Vec<Message>, LoadShedStats) {
    let bytes_before = serialized_bytes(messages);
    let shed = match level {
        0 => messages.to_vec(),
        1 => shed_old_tool_payloads(messages),
        _ => {
            let keep_tail = if level == 2 {
                LEVEL_TWO_TAIL_MESSAGES
            } else {
                LEVEL_THREE_TAIL_MESSAGES
            };
            prune_history(messages, keep_tail, level >= 3)
        }
    };
    let stats = LoadShedStats {
        level,
        messages_before: messages.len(),
        messages_after: shed.len(),
        bytes_before,
        bytes_after: serialized_bytes(&shed),
    };
    (shed, stats)
}

/// Serialized size of a message list — the same unit the level-1 `ToolUse`
/// budget uses, so `bytes_before` / `bytes_after` are comparable.
fn serialized_bytes(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| {
            serde_json::to_string(message)
                .map(|json| json.len())
                .unwrap_or(0)
        })
        .sum()
}

/// Level 1: keep `messages[0]` and the tail verbatim, shed the old payloads in
/// between.
fn shed_old_tool_payloads(messages: &[Message]) -> Vec<Message> {
    let tail_start = messages.len().saturating_sub(LEVEL_ONE_TAIL_MESSAGES);
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            if index == 0 || index >= tail_start {
                message.clone()
            } else {
                shed_message_payloads(message)
            }
        })
        .collect()
}

/// Copy one message with its old large tool payloads shed.
fn shed_message_payloads(message: &Message) -> Message {
    Message {
        role: message.role,
        content: message.content.iter().map(shed_block_payloads).collect(),
    }
}

fn shed_block_payloads(block: &ContentBlock) -> ContentBlock {
    match block {
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => ContentBlock::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: content.iter().map(shed_tool_result_content).collect(),
            is_error: *is_error,
        },
        ContentBlock::ToolUse { id, name, input } => ContentBlock::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: compact_tool_input(name, input).unwrap_or_else(|| input.clone()),
        },
        other => other.clone(),
    }
}

/// Shed one block *inside* a `ToolResult`: truncate long text, drop screenshots.
fn shed_tool_result_content(block: &ContentBlock) -> ContentBlock {
    match block {
        ContentBlock::Image { .. } => ContentBlock::Text(OMITTED_IMAGE_PLACEHOLDER.to_string()),
        ContentBlock::Text(text) => match truncate_old_tool_result_text(text) {
            Some(truncated) => ContentBlock::Text(truncated),
            None => block.clone(),
        },
        other => other.clone(),
    }
}

/// Truncate an old tool-result text block to `head + marker + tail`.
///
/// Slicing is character-based, so multi-byte UTF-8 text can never be cut in the
/// middle of a codepoint.
fn truncate_old_tool_result_text(text: &str) -> Option<String> {
    let total_chars = text.chars().count();
    if total_chars <= OLD_TOOL_RESULT_TEXT_MAX_CHARS {
        return None;
    }
    let head: String = text.chars().take(OLD_TOOL_RESULT_HEAD_CHARS).collect();
    let tail: String = text
        .chars()
        .skip(total_chars - OLD_TOOL_RESULT_TAIL_CHARS)
        .collect();
    Some(format!("{head}{TOOL_RESULT_TRUNCATION_MARKER}{tail}"))
}

/// Compact an old oversized `ToolUse` input down to identity plus `path`.
fn compact_tool_input(name: &str, input: &Value) -> Option<Value> {
    let serialized_len = serde_json::to_string(input).ok()?.len();
    if serialized_len <= OLD_TOOL_USE_INPUT_MAX_BYTES {
        return None;
    }
    let mut compact = Map::new();
    compact.insert(
        "_omitted".to_string(),
        Value::String(OMITTED_INPUT_REASON.to_string()),
    );
    compact.insert("tool".to_string(), Value::String(name.to_string()));
    if let Some(path) = input.get("path").and_then(Value::as_str) {
        compact.insert("path".to_string(), Value::String(path.to_string()));
    }
    Some(Value::Object(compact))
}

/// Levels 2 and 3: keep the leading task prompt, one bridge note (only when
/// messages were actually omitted), and the last `keep_tail` messages, aligned
/// so the tail never starts on an orphaned `Role::Tool` result.
fn prune_history(messages: &[Message], keep_tail: usize, shed_tail_payloads: bool) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    // Preserve the original task prompt: everything up to and including the
    // first `Role::User` message (in a real transcript, just `messages[0]`).
    let head_len = messages
        .iter()
        .position(|message| message.role == Role::User)
        .map_or(0, |index| index + 1);
    // Earliest safe tail boundary: never before the preserved head, and never
    // on a `Role::Tool` result whose `ToolUse` would have been pruned away.
    let mut tail_start = messages.len().saturating_sub(keep_tail).max(head_len);
    while tail_start < messages.len() && messages[tail_start].role == Role::Tool {
        tail_start += 1;
    }
    // The whole history already fits in the tail: hand it back untouched unless
    // tail payload shedding was requested (level 3+), which still rewrites the
    // non-final tail payloads below so a short heavy transcript sheds bytes.
    if tail_start == head_len && !shed_tail_payloads {
        return messages.to_vec();
    }
    let tail = &messages[tail_start..];
    let mut output = Vec::with_capacity(head_len + 2 + tail.len());
    output.extend(messages[..head_len].iter().cloned());
    // Bridge note as its own message, only when something was actually omitted
    // between the preserved head and the kept tail (`tail_start > head_len`): a
    // history that already fits in the tail needs no notice. The role is chosen
    // to avoid stacking two `Role::Assistant` messages (providers read
    // `Role::Tool` as a user-role message, so a tail opening on an assistant
    // turn needs a user notice) and to never leave the request ending on an
    // assistant message:
    // - tail opens on `Role::User` -> assistant notice (head, notice, tail
    //   alternates cleanly);
    // - tail opens on `Role::Assistant`, or the tail is empty -> user notice
    //   (the same shape the agent loop already uses for ephemeral nudges
    //   appended after a tool result).
    if tail_start > head_len {
        let bridge = match tail.first().map(|message| message.role) {
            Some(Role::User) => {
                Message::assistant(vec![ContentBlock::Text(RECOVERY_BRIDGE_NOTE.to_string())])
            }
            _ => Message::user(RECOVERY_BRIDGE_NOTE),
        };
        output.push(bridge);
    }
    let last_index = tail.len().saturating_sub(1);
    for (index, message) in tail.iter().enumerate() {
        if shed_tail_payloads && index < last_index {
            output.push(shed_message_payloads(message));
        } else {
            output.push(message.clone());
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ContentBlock, ImageDetail, ImageSource, Message, Role};
    use crate::provider::ProviderError;

    fn tool_use_message(id: &str, name: &str, input: serde_json::Value) -> Message {
        Message::assistant(vec![ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
        }])
    }

    fn tool_result_message(id: &str, content: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::Tool,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.to_string(),
                content,
                is_error: false,
            }],
        }
    }

    fn inline_image(data_len: usize) -> ContentBlock {
        ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/png".to_string(),
                data: "A".repeat(data_len),
            },
            detail: ImageDetail::High,
            path: Some(".qa/shot.png".to_string()),
        }
    }

    /// A transcript shaped like a long CES Demo run: the initial user prompt
    /// followed by alternating `write` tool calls and their (large) results,
    /// plus a trailing user interjection so that the tail cuts land on a
    /// `Role::Tool` message (which the alignment rule must skip).
    fn long_history() -> Vec<Message> {
        let mut messages = vec![Message::user("Build a 3D game in one page.")];
        for index in 0..10 {
            messages.push(tool_use_message(
                &format!("call-{index}"),
                "write",
                serde_json::json!({
                    "path": format!("src/chunk{index}.js"),
                    "content": format!("const value_{index} = 1;\n{}", "x".repeat(2_000)),
                }),
            ));
            messages.push(tool_result_message(
                &format!("call-{index}"),
                vec![ContentBlock::Text(format!(
                    "wrote src/chunk{index}.js\n{}",
                    "y".repeat(900)
                ))],
            ));
        }
        messages.push(Message::user("Also add background music."));
        messages
    }

    fn short_history(len: usize) -> Vec<Message> {
        let mut messages = Vec::new();
        for index in 0..len {
            messages.push(match index % 3 {
                0 => Message::user(format!("prompt {index}")),
                1 => tool_use_message(&format!("short-{index}"), "read", serde_json::json!({})),
                _ => tool_result_message(
                    &format!("short-{}", index - 1),
                    vec![ContentBlock::Text("ok".into())],
                ),
            });
        }
        messages
    }

    fn tool_result_texts(message: &Message) -> Vec<&str> {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(content),
                _ => None,
            })
            .flat_map(|content| content.iter())
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn tool_use_ids(message: &Message) -> Vec<String> {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect()
    }

    fn tool_result_ids(message: &Message) -> Vec<String> {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Every surviving `Role::Tool` message must still be preceded by the
    /// `ToolUse` it answers: the shedder may drop history, but it must never
    /// hand the provider an orphaned tool result.
    fn assert_no_orphaned_tool_result(output: &[Message], context: &str) {
        for (index, message) in output.iter().enumerate() {
            if message.role != Role::Tool {
                continue;
            }
            let preceding: Vec<String> = output[..index]
                .iter()
                .filter(|candidate| candidate.role == Role::Assistant)
                .flat_map(tool_use_ids)
                .collect();
            for id in tool_result_ids(message) {
                assert!(
                    preceding.contains(&id),
                    "{context}: tool result {id} at index {index} has no preceding tool_use"
                );
            }
        }
    }

    /// Length of the longest suffix of `output` that is also a suffix of
    /// `original` — the tail the shedder kept verbatim.
    fn kept_suffix_len(original: &[Message], output: &[Message]) -> usize {
        original
            .iter()
            .rev()
            .zip(output.iter().rev())
            .take_while(|(left, right)| left == right)
            .count()
    }

    #[test]
    fn is_oellm_inference_failed_matches_server_errors_only() {
        assert!(is_oellm_inference_failed(&ProviderError::Server(
            "500: oellm runtime failed: inference_failed (-4)".to_string()
        )));
        assert!(is_oellm_inference_failed(&ProviderError::Server(
            "INFERENCE_FAILED".to_string()
        )));
        assert!(is_oellm_inference_failed(&ProviderError::Server(
            "500: OeLLm Runtime Failed".to_string()
        )));

        assert!(!is_oellm_inference_failed(&ProviderError::RateLimited));
        assert!(!is_oellm_inference_failed(&ProviderError::Auth(
            "inference_failed".to_string()
        )));
        assert!(!is_oellm_inference_failed(&ProviderError::Server(
            "502 bad gateway".to_string()
        )));
        assert!(!is_oellm_inference_failed(&ProviderError::Network(
            "oellm runtime failed".to_string()
        )));
    }

    #[test]
    fn level_1_truncates_old_large_tool_results_and_inputs_keeping_prompt_and_tail() {
        let original = long_history();
        let bytes_before = serialized_bytes(&original);

        let (output, stats) = shed_messages_for_inference_retry(&original, 1);

        assert_eq!(stats.level, 1);
        assert_eq!(stats.messages_before, original.len());
        assert_eq!(
            stats.messages_after,
            original.len(),
            "level 1 drops nothing"
        );
        assert_eq!(stats.bytes_before, bytes_before);
        assert_eq!(stats.bytes_after, serialized_bytes(&output));
        assert!(
            stats.bytes_after < stats.bytes_before,
            "level 1 must shrink the payload: {} -> {}",
            stats.bytes_before,
            stats.bytes_after
        );

        // The caller's history is never mutated.
        assert_eq!(original, long_history());

        // The initial task prompt and the last 8 messages stay verbatim.
        assert_eq!(output[0], original[0]);
        let tail_start = original.len() - 8;
        assert_eq!(output[tail_start..], original[tail_start..]);

        // Every intermediate old tool result was truncated, and every old
        // large tool input was compacted.
        let mut truncated_results = 0usize;
        let mut compacted_inputs = 0usize;
        for message in &output[1..tail_start] {
            for text in tool_result_texts(message) {
                assert!(
                    text.contains("[... truncated for inference recovery ...]"),
                    "old tool result was not truncated: {text}"
                );
                assert!(
                    text.chars().count() < 400,
                    "truncated text must fit the budget, got {} chars",
                    text.chars().count()
                );
            }
            for block in &message.content {
                if let ContentBlock::ToolUse { name, input, .. } = block {
                    assert_eq!(name, "write");
                    assert_eq!(
                        input.get("_omitted").and_then(|value| value.as_str()),
                        Some("large tool input omitted for inference recovery")
                    );
                    assert_eq!(
                        input.get("tool").and_then(|value| value.as_str()),
                        Some("write")
                    );
                    assert!(
                        input
                            .get("path")
                            .and_then(|value| value.as_str())
                            .is_some_and(|path| path.starts_with("src/chunk")),
                        "the path field must survive compaction: {input}"
                    );
                    assert!(
                        input.get("content").is_none(),
                        "the large content field must be dropped: {input}"
                    );
                    assert!(
                        serde_json::to_string(input).map(|s| s.len()).unwrap_or(0) <= 600,
                        "compacted input must fit the budget"
                    );
                    compacted_inputs += 1;
                }
            }
            truncated_results += tool_result_texts(message).len();
        }
        assert!(
            truncated_results > 0,
            "the fixture must contain old tool results"
        );
        assert!(
            compacted_inputs > 0,
            "the fixture must contain old large tool inputs"
        );
    }

    #[test]
    fn level_1_truncation_is_utf8_char_boundary_safe() {
        let mut messages = vec![Message::user("用中文写一个 3D 游戏")];
        // 840 multi-byte chars: a byte-slicing implementation would panic on a
        // `head(200)` / `tail(100)` cut that lands inside a codepoint.
        let chinese = "中文测试内容🚀".repeat(120);
        messages.push(tool_use_message(
            "c0",
            "write",
            serde_json::json!({"path": "index.html"}),
        ));
        messages.push(tool_result_message(
            "c0",
            vec![ContentBlock::Text(chinese.clone())],
        ));
        for index in 1..10 {
            messages.push(tool_use_message(
                &format!("c{index}"),
                "read",
                serde_json::json!({"path": "a"}),
            ));
            messages.push(tool_result_message(
                &format!("c{index}"),
                vec![ContentBlock::Text("ok".to_string())],
            ));
        }

        let (output, _stats) = shed_messages_for_inference_retry(&messages, 1);

        let shed = tool_result_texts(&output[2])
            .into_iter()
            .next()
            .expect("the old tool result must survive in truncated form")
            .to_string();
        assert!(
            shed.contains("[... truncated for inference recovery ...]"),
            "multi-byte text must be truncated, not skipped: {shed}"
        );
        assert!(
            shed.starts_with("中文测试内容"),
            "head must be preserved: {shed}"
        );
        assert!(
            shed.ends_with("内容🚀"),
            "tail must end on a whole codepoint: {shed}"
        );
        assert_eq!(
            shed.chars().count(),
            OLD_TOOL_RESULT_HEAD_CHARS
                + TOOL_RESULT_TRUNCATION_MARKER.chars().count()
                + OLD_TOOL_RESULT_TAIL_CHARS
        );
        assert_eq!(messages, {
            // The input is untouched: rebuild the same fixture.
            let mut rebuilt = vec![Message::user("用中文写一个 3D 游戏")];
            rebuilt.push(tool_use_message(
                "c0",
                "write",
                serde_json::json!({"path": "index.html"}),
            ));
            rebuilt.push(tool_result_message("c0", vec![ContentBlock::Text(chinese)]));
            for index in 1..10 {
                rebuilt.push(tool_use_message(
                    &format!("c{index}"),
                    "read",
                    serde_json::json!({"path": "a"}),
                ));
                rebuilt.push(tool_result_message(
                    &format!("c{index}"),
                    vec![ContentBlock::Text("ok".to_string())],
                ));
            }
            rebuilt
        });
    }

    #[test]
    fn level_1_replaces_old_tool_result_images_with_placeholder_text() {
        let mut messages = vec![Message::user("Build a scene and verify it visually.")];
        for index in 0..10 {
            messages.push(tool_use_message(
                &format!("view-{index}"),
                "view_image",
                serde_json::json!({"path": format!(".qa/shot{index}.png")}),
            ));
            messages.push(tool_result_message(
                &format!("view-{index}"),
                vec![ContentBlock::Text("captured".into()), inline_image(4_096)],
            ));
        }

        let (output, stats) = shed_messages_for_inference_retry(&messages, 1);

        assert!(stats.bytes_after < stats.bytes_before);
        // The last 8 messages (4 pairs) keep their images: only *old* payloads
        // are shed.
        let tail_start = messages.len() - 8;
        assert_eq!(output[tail_start..], messages[tail_start..]);
        assert!(
            output[tail_start..].iter().any(|message| {
                message.content.iter().any(|block| matches!(
                    block,
                    ContentBlock::ToolResult { content, .. }
                        if content.iter().any(|inner| matches!(inner, ContentBlock::Image { .. }))
                ))
            }),
            "the recent screenshots in the kept tail must stay inline"
        );

        let mut placeholders = 0usize;
        for message in &output[1..tail_start] {
            for text in tool_result_texts(message) {
                if text == "[Image omitted for inference recovery]" {
                    placeholders += 1;
                }
            }
            assert!(
                !message.content.iter().any(|block| matches!(
                    block,
                    ContentBlock::ToolResult { content, .. }
                        if content.iter().any(|inner| matches!(inner, ContentBlock::Image { .. }))
                )),
                "old tool results must carry no inline images after level 1"
            );
        }
        assert!(
            placeholders > 0,
            "old screenshots must be replaced by the placeholder"
        );
    }

    #[test]
    fn level_2_and_3_prune_history_preserving_tool_pairing_and_initial_prompt() {
        let original = long_history();
        assert_eq!(original.len(), 22);

        let (level_2, stats_2) = shed_messages_for_inference_retry(&original, 2);
        let (level_3, stats_3) = shed_messages_for_inference_retry(&original, 3);

        assert_eq!(stats_2.level, 2);
        assert_eq!(stats_3.level, 3);
        assert_eq!(stats_2.messages_before, original.len());
        assert_eq!(stats_3.messages_before, original.len());
        assert_eq!(stats_2.messages_after, level_2.len());
        assert_eq!(stats_3.messages_after, level_3.len());

        assert!(
            level_2.len() < original.len(),
            "level 2 must prune history: {} -> {}",
            original.len(),
            level_2.len()
        );
        assert!(
            level_3.len() < level_2.len(),
            "level 3 must be strictly lighter than level 2: {} vs {}",
            level_3.len(),
            level_2.len()
        );
        assert!(stats_2.bytes_after < stats_2.bytes_before);
        assert!(stats_3.bytes_after < stats_3.bytes_before);

        // The original history is untouched.
        assert_eq!(original, long_history());

        for (level, output) in [(2u8, &level_2), (3u8, &level_3)] {
            assert_eq!(
                output[0], original[0],
                "level {level} must keep the initial prompt"
            );
            assert_no_orphaned_tool_result(output, &format!("level {level}"));
            assert!(
                output.len() >= 2,
                "level {level} must keep the initial prompt plus the recovery notice/tail"
            );
            assert!(
                output.iter().any(|message| format!("{message:?}")
                    .contains("Earlier intermediate turns were omitted")),
                "level {level} must carry the recovery bridge notice"
            );
        }

        // Level 2 stands in for the tail with no payload rewriting: the kept
        // suffix must be a real tail of the original and must not start on an
        // orphaned `Role::Tool` message (the fixture's cut lands on one).
        let kept = kept_suffix_len(&original, &level_2);
        assert!(
            kept >= 3,
            "level 2 must keep the last paired messages, kept only {kept}"
        );
        let tail_start_in_output = level_2.len() - kept;
        assert_ne!(
            level_2[tail_start_in_output].role,
            Role::Tool,
            "the kept tail must not start with an orphaned Role::Tool message"
        );
        assert_eq!(
            original.len() - kept,
            17,
            "the aligned boundary must skip the Role::Tool message at index 16"
        );

        // Level 2 keeps its tail verbatim: the level-1 payload shedding only
        // kicks in at level 3 and above.
        assert!(
            level_2
                .iter()
                .flat_map(|message| message.content.iter())
                .all(|block| !matches!(
                    block,
                    ContentBlock::ToolUse { input, .. } if input.get("_omitted").is_some()
                )),
            "level 2 must not rewrite tail payloads: {level_2:?}"
        );

        // Level 3 sheds the payloads of the non-final tail messages: its tail
        // is `[call-9 ToolUse, call-9 ToolResult, final user]`, so the tool pair
        // must come back compacted/truncated while the final message stays
        // verbatim.
        assert_eq!(
            level_3.last(),
            original.last(),
            "level 3 must keep the final tail message verbatim"
        );
        assert!(
            level_3
                .iter()
                .flat_map(|message| message.content.iter())
                .any(|block| matches!(
                    block,
                    ContentBlock::ToolUse { id, input, .. }
                        if id == "call-9"
                            && input.get("_omitted").and_then(|value| value.as_str())
                                == Some("large tool input omitted for inference recovery")
                            && input.get("content").is_none()
                )),
            "level 3 must compact the non-final tail ToolUse: {level_3:?}"
        );
        let truncated_tail_results: Vec<&str> = level_3
            .iter()
            .flat_map(|message| tool_result_texts(message))
            .collect();
        assert_eq!(
            truncated_tail_results.len(),
            1,
            "level 3 must keep exactly one tail ToolResult: {level_3:?}"
        );
        assert!(
            truncated_tail_results[0].contains("[... truncated for inference recovery ...]"),
            "level 3 must truncate the non-final tail ToolResult: {truncated_tail_results:?}"
        );
        assert!(
            truncated_tail_results[0].contains("wrote src/chunk9.js"),
            "the truncated ToolResult must keep its head: {truncated_tail_results:?}"
        );
    }

    #[test]
    fn level_3_sheds_short_heavy_history_without_dropping_or_bridging() {
        // Short histories (well under every keep_tail window) are the shape
        // where the level-3 early return used to hand the heavy payloads back
        // untouched: level 1 keeps the last 8 messages intact, level 2 keeps
        // the last 6, so level 3 is the first retry that can drop bytes.
        let history = vec![
            Message::user("Build a 3D game in one page."),
            tool_use_message(
                "write-1",
                "write",
                serde_json::json!({
                    "path": "src/main.js",
                    "content": "x".repeat(4_000),
                }),
            ),
            tool_result_message(
                "write-1",
                vec![ContentBlock::Text(format!(
                    "wrote src/main.js\n{}",
                    "y".repeat(4_000)
                ))],
            ),
            Message::user("Now verify it in the browser."),
        ];
        let bytes_before = serialized_bytes(&history);

        for level in 1..=2u8 {
            let (output, stats) = shed_messages_for_inference_retry(&history, level);
            assert_eq!(
                output, history,
                "level {level} must leave this history intact"
            );
            assert_eq!(stats.bytes_after, bytes_before);
        }

        let (output, stats) = shed_messages_for_inference_retry(&history, 3);

        assert_eq!(stats.level, 3);
        assert_eq!(stats.messages_before, history.len());
        assert_eq!(stats.messages_after, history.len());
        assert_eq!(
            output.len(),
            history.len(),
            "level 3 must not drop messages from a short history"
        );
        assert_eq!(output[0], history[0], "the initial prompt must survive");
        assert_eq!(output[3], history[3], "the final message stays verbatim");
        assert_eq!(
            serialized_bytes(&history),
            bytes_before,
            "the caller's history must not be mutated"
        );

        // No bridge note: nothing between head and tail was omitted.
        assert!(
            !output
                .iter()
                .any(|message| format!("{message:?}").contains("[System recovery notice]")),
            "a history that fits in the tail must not get a bridge note: {output:?}"
        );

        assert!(
            stats.bytes_after < bytes_before,
            "level 3 must shed bytes on a short heavy history: {} -> {}",
            stats.bytes_before,
            stats.bytes_after
        );
        assert_eq!(stats.bytes_before, bytes_before);
        assert_eq!(stats.bytes_after, serialized_bytes(&output));

        // The non-final tail payloads were shed the level-1 way.
        let compacted_tool_use = &output[1];
        assert!(
            compacted_tool_use.content.iter().any(|block| matches!(
                block,
                ContentBlock::ToolUse { name, input, .. }
                    if name == "write"
                        && input.get("_omitted").and_then(|value| value.as_str())
                            == Some("large tool input omitted for inference recovery")
                        && input.get("path").and_then(|value| value.as_str())
                            == Some("src/main.js")
                        && input.get("content").is_none()
            )),
            "the non-final tail ToolUse must be compacted: {compacted_tool_use:?}"
        );
        let truncated_texts = tool_result_texts(&output[2]);
        assert_eq!(truncated_texts.len(), 1);
        assert!(
            truncated_texts[0].contains("[... truncated for inference recovery ...]"),
            "the non-final tail ToolResult must be truncated: {truncated_texts:?}"
        );
        assert!(
            truncated_texts[0].chars().count() < 400,
            "the truncated ToolResult must fit the budget"
        );
        assert_no_orphaned_tool_result(&output, "level 3 short heavy");

        // A 3-message variant (`user`, `ToolUse`, `ToolResult`) still sheds the
        // non-final ToolUse and leaves the trailing ToolResult verbatim.
        let trailing_tool = history[..3].to_vec();
        let trailing_bytes_before = serialized_bytes(&trailing_tool);
        let (trailing_output, trailing_stats) =
            shed_messages_for_inference_retry(&trailing_tool, 3);
        assert_eq!(trailing_output.len(), 3);
        assert_eq!(trailing_output[0], trailing_tool[0]);
        assert_eq!(
            trailing_output[2], trailing_tool[2],
            "the final ToolResult must stay verbatim"
        );
        assert!(
            trailing_stats.bytes_after < trailing_bytes_before,
            "level 3 must shed the short trailing-tool ToolUse: {} -> {}",
            trailing_stats.bytes_before,
            trailing_stats.bytes_after
        );
        assert_no_orphaned_tool_result(&trailing_output, "level 3 short trailing tool");
    }

    #[test]
    fn short_histories_do_not_panic_or_drop_messages() {
        for len in 0..=6usize {
            let history = short_history(len);
            for level in 1..=3u8 {
                let (output, stats) = shed_messages_for_inference_retry(&history, level);
                assert_eq!(stats.level, level);
                assert_eq!(stats.messages_before, len);
                assert_eq!(stats.messages_after, output.len());
                assert_eq!(stats.bytes_before, serialized_bytes(&history));
                assert_eq!(stats.bytes_after, serialized_bytes(&output));
                if level < 3 || len <= 4 {
                    assert_eq!(
                        output, history,
                        "level {level} must keep a short history of {len} messages intact"
                    );
                }
                if let Some(head) = history.first() {
                    assert_eq!(
                        output.first(),
                        Some(head),
                        "level {level} lost the initial prompt"
                    );
                }
                assert_no_orphaned_tool_result(&output, &format!("level {level} len {len}"));
            }
        }
    }

    #[test]
    fn empty_history_yields_empty_output_and_zero_stats() {
        for level in 0..=3u8 {
            let (output, stats) = shed_messages_for_inference_retry(&[], level);
            assert!(output.is_empty());
            assert_eq!(stats.messages_before, 0);
            assert_eq!(stats.messages_after, 0);
            assert_eq!(stats.bytes_before, 0);
            assert_eq!(stats.bytes_after, 0);
        }
    }
}
