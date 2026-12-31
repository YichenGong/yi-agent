//! Precision-first dangling-promise detector (CES Demo EndTurn guard).
//!
//! An assistant response that ends the turn without any tool call but reads
//! like unexecuted progress narration / a next-step promise is a "dangling
//! promise". The rules here are tuned for precision (zero false positives on
//! real final answers) rather than recall.
//!
//! Rules (Spec §3.4):
//! 1. Any `ContentBlock::ToolUse` => not dangling.
//! 2. Concatenate `ContentBlock::Text` blocks and trim; empty => not dangling.
//! 3. Length/structure guards: `> 800` chars, fenced code (`"```"`), or a
//!    markdown heading (`"\n## "` / `"\n### "` / leading `"## "` / `"### "`)
//!    => not dangling.
//! 4. Take the final non-empty sentence/clause (split on `.` `!` `?` `。` `！`
//!    `？` `\n`, trim surrounding whitespace/quotes/markdown emphasis), lowercased.
//! 5. Explicit polite-closing exclusions => not dangling.
//! 6. Next-step action-intent / in-progress narration prefixes => dangling.

// The `think_phase` integration (CES Demo gate) consumes this API in the very
// next commit; until then the crate-internal items look unused to rustc.
#![allow(dead_code)]

use crate::message::ContentBlock;

/// Ephemeral nudge appended on the retry attempt when a dangling promise is
/// detected. Never persisted to the session history.
pub(crate) const DANGLING_PROMISE_NUDGE_TEXT: &str = "\
Your previous message announced or implied a next step without invoking any tool, which would end the turn prematurely. \
Either invoke the required tool call(s) now to carry out that step, or — if all work is already complete and verified — \
reply with a concise final summary covering only completed work and no unexecuted promises.";

/// Empirical upper bound for progress narration (p75 = 290, max = 604 chars);
/// longer responses are treated as structured final deliverables.
const MAX_DANGLING_CHARS: usize = 800;

/// Polite-closing openers that must never be flagged (checked before the
/// action-intent prefixes, since e.g. `"let me know"` starts with `"let me "`).
const POLITE_CLOSING_PREFIXES: &[&str] = &[
    "let me know",
    "feel free to",
    "please let me know",
    "if you'd like",
    "if you want",
    "如需",
    "如果你需要",
];

/// English first-person next-step intent prefixes (matched on the lowercased
/// final sentence).
const EN_INTENT_PREFIXES: &[&str] = &[
    "let me ",
    "now let me ",
    "first, let me ",
    "first let me ",
    "next, let me ",
    "next let me ",
    "now i'll ",
    "now i will ",
    "i'll now ",
    "i will now ",
    "next, i'll ",
    "next i'll ",
    "next, i will ",
    "next i will ",
    "i'm going to ",
    "i am going to ",
    "now i'm going to ",
];

/// Leads that only count as intent when followed by an action verb.
const EN_VERB_LEADS: &[&str] = &["i'll ", "i will ", "let's ", "now let's "];

/// Action verbs allowed after [`EN_VERB_LEADS`].
const ACTION_VERBS: &[&str] = &[
    "start", "fix", "update", "edit", "rewrite", "write", "create", "build", "rebuild", "run",
    "check", "verify", "inspect", "read", "examine", "enhance", "improve", "adjust", "refine",
    "add", "remove", "refactor", "test", "proceed", "continue", "open", "pull", "set",
];

/// English in-progress phantom narration prefixes.
const EN_PROGRESS_PREFIXES: &[&str] = &[
    "updating ",
    "rebuilding ",
    "running ",
    "checking ",
    "verifying ",
    "fixing ",
    "creating ",
    "writing ",
    "editing ",
    "applying ",
];

/// Chinese next-step intent / phantom narration prefixes.
const ZH_PREFIXES: &[&str] = &[
    "接下来我将",
    "接下来我会",
    "接下来我来",
    "接下来我先",
    "下面我来",
    "下面我将",
    "我现在就",
    "我现在去",
    "让我先",
    "让我来",
    "下一步我将",
    "下一步我来",
    "正在为您",
    "正在重新",
    "正在修改",
    "正在运行",
    "正在构建",
];

/// Returns `true` when an assistant response containing no tool calls looks
/// like a dangling progress narration / unexecuted next-step promise rather
/// than a finished final answer.
pub(crate) fn is_dangling_promise_content(content: &[ContentBlock]) -> bool {
    // Rule 1: any tool call means work is actually being carried out.
    if content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
    {
        return false;
    }
    // Rule 2: only visible text counts.
    let text: String = content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    is_dangling_promise_text(&text)
}

/// Returns `true` when `text` ends with an unexecuted next-step promise or
/// in-progress narration (see module docs for the exact rules).
pub(crate) fn is_dangling_promise_text(text: &str) -> bool {
    let trimmed = text.trim();
    // Rule 2: nothing visible to judge.
    if trimmed.is_empty() {
        return false;
    }
    // Rule 3: length & structure guards.
    if trimmed.chars().count() > MAX_DANGLING_CHARS {
        return false;
    }
    if trimmed.contains("```") {
        return false;
    }
    if trimmed.starts_with("## ")
        || trimmed.starts_with("### ")
        || trimmed.contains("\n## ")
        || trimmed.contains("\n### ")
    {
        return false;
    }
    // Rule 4: final non-empty sentence/clause, lowercased.
    let Some(sentence) = final_sentence(trimmed) else {
        return false;
    };
    if sentence.is_empty() {
        return false;
    }
    // Rule 5: explicit polite-closing exclusions (must precede rule 6, because
    // "let me know" also starts with "let me ").
    if POLITE_CLOSING_PREFIXES
        .iter()
        .any(|prefix| sentence.starts_with(prefix))
    {
        return false;
    }
    // Rule 6: next-step action-intent prefixes.
    matches_next_step_intent(&sentence)
}

fn matches_next_step_intent(sentence: &str) -> bool {
    if EN_INTENT_PREFIXES
        .iter()
        .any(|prefix| sentence.starts_with(prefix))
    {
        return true;
    }
    if EN_VERB_LEADS.iter().any(|lead| {
        sentence
            .strip_prefix(lead)
            .is_some_and(next_word_is_action_verb)
    }) {
        return true;
    }
    if EN_PROGRESS_PREFIXES
        .iter()
        .any(|prefix| sentence.starts_with(prefix))
    {
        return true;
    }
    ZH_PREFIXES
        .iter()
        .any(|prefix| sentence.starts_with(prefix))
}

/// Whether `rest` (text right after `"i'll "` / `"let's "` etc.) begins with
/// one of [`ACTION_VERBS`].
fn next_word_is_action_verb(rest: &str) -> bool {
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    !word.is_empty() && ACTION_VERBS.contains(&word.as_str())
}

/// Extracts the last non-empty sentence/clause, lowercased, with surrounding
/// whitespace/quotes/markdown emphasis trimmed.
///
/// A `.` only terminates a sentence when followed by whitespace or another
/// `.` (or the end of the text), so file names such as `index.html` and
/// decimals stay inside their sentence.
fn final_sentence(text: &str) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    let mut start = 0usize;
    for (i, ch) in text.char_indices() {
        let terminates = match ch {
            '!' | '?' | '。' | '！' | '？' | '\n' => true,
            '.' => match text[i + 1..].chars().next() {
                None => true,
                Some(next) => next.is_whitespace() || next == '.',
            },
            _ => false,
        };
        if terminates {
            segments.push(&text[start..i]);
            start = i + ch.len_utf8();
        }
    }
    segments.push(&text[start..]);
    segments
        .into_iter()
        .map(trim_segment)
        .rev()
        .find(|segment| !segment.is_empty())
        .map(lowercase_and_normalize_quotes)
}

/// Trims surrounding whitespace, quotes, markdown emphasis and backticks.
fn trim_segment(segment: &str) -> &str {
    segment.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '*' | '`' | '"' | '\'' | '\u{2019}' | '\u{201C}' | '\u{201D}'
            )
    })
}

/// Lowercases and normalizes typographic apostrophes/quotes to ASCII so the
/// prefix tables can use plain `'` / `"`.
fn lowercase_and_normalize_quotes(segment: &str) -> String {
    segment
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::ContentBlock;

    fn texts(text: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::Text(text.to_string())]
    }

    #[test]
    fn nudge_text_matches_spec() {
        assert_eq!(
            DANGLING_PROMISE_NUDGE_TEXT,
            "Your previous message announced or implied a next step without invoking any tool, which would end the turn prematurely. Either invoke the required tool call(s) now to carry out that step, or — if all work is already complete and verified — reply with a concise final summary covering only completed work and no unexecuted promises."
        );
    }

    #[test]
    fn matches_c32_001418_e2e_text() {
        let text = "The screenshot shows the booster is off-screen (spawned too high) and the scene is still too dark. Let me fix the spawn height, camera framing, and brightness comprehensively.";
        assert!(is_dangling_promise_text(text));
        assert!(is_dangling_promise_content(&texts(text)));
    }

    #[test]
    fn matches_c32_162213_e2e_text() {
        let text = "The controls are confirmed. Space braking works (speed went from 14 down to -13).\n\nNow I'll enhance the game with better golden-hour lighting, more detailed booster geometry, improved failure physics, and a more complete replay system.";
        assert!(is_dangling_promise_text(text));
        assert!(is_dangling_promise_content(&texts(text)));
    }

    #[test]
    fn matches_english_next_step_intent() {
        for text in [
            "Now let me rebuild and check the desktop view.",
            "I'm going to update the shader parameters and re-verify.",
            "Next, I will run the test suite.",
            "Let me fix the spawn height.",
            "First, let me inspect the build script.",
            "Next let me verify the output.",
            "Now I will add the missing test.",
            "I'll now refactor the shader setup.",
            "Let's check the rendered frame.",
            "Now let's rebuild the bundle.",
        ] {
            assert!(is_dangling_promise_text(text), "expected dangling: {text}");
        }
    }

    #[test]
    fn matches_in_progress_phantom_narration() {
        for text in [
            "Updating index.html and rebuilding now.",
            "Rebuilding and verifying now.",
            "Running the test suite.",
            "Checking the console output.",
            "Fixing the spawn height now.",
            "Applying the lighting changes.",
        ] {
            assert!(is_dangling_promise_text(text), "expected dangling: {text}");
        }
    }

    #[test]
    fn matches_chinese_next_step_intent() {
        for text in [
            "检查已通过。接下来我将优化光照和相机视角。",
            "让我先检查一下构建脚本。",
            "接下来我将修改渲染逻辑。",
            "下面我来运行测试。",
            "下一步我将重构这部分代码。",
            "正在重新构建项目。",
        ] {
            assert!(is_dangling_promise_text(text), "expected dangling: {text}");
        }
    }

    #[test]
    fn rejects_passing_final_summaries() {
        for text in [
            "The game is built and verified. Here's what was created: index.html, main.js, style.css",
            "Done. The playable Three.js tabletop diorama is built and verified in this directory.",
            "The check passes with ok: true — peak RGB 247 and the frame renders cleanly.",
            "All checks pass: the scene now uses golden-hour lighting and the booster stays in frame.",
        ] {
            assert!(
                !is_dangling_promise_text(text),
                "unexpected dangling: {text}"
            );
        }
    }

    #[test]
    fn rejects_polite_closing_offers() {
        for text in [
            "All tests pass. Let me know if you need any further changes.",
            "Done! Please let me know if you'd like me to adjust anything.",
            "The build is green. Feel free to ask if anything looks off.",
            "The fix is in. If you'd like a different color scheme, tell me.",
            "构建已完成。如需其他调整请告知。",
            "修改已提交。如果你需要更多改动请告诉我。",
        ] {
            assert!(
                !is_dangling_promise_text(text),
                "unexpected dangling: {text}"
            );
        }
    }

    #[test]
    fn rejects_content_with_tool_use() {
        let content = vec![
            ContentBlock::Text("Now let me fix the spawn height.".to_string()),
            ContentBlock::ToolUse {
                id: "toolu_1".to_string(),
                name: "edit".to_string(),
                input: serde_json::json!({}),
            },
        ];
        assert!(!is_dangling_promise_content(&content));
    }

    #[test]
    fn rejects_empty_and_whitespace_text() {
        assert!(!is_dangling_promise_text(""));
        assert!(!is_dangling_promise_text("   \n\t  "));
        assert!(!is_dangling_promise_content(&[]));
        assert!(!is_dangling_promise_content(&texts("   ")));
    }

    #[test]
    fn rejects_long_or_structured_responses() {
        let long = format!("{} Now let me fix it.", "a".repeat(800));
        assert!(long.chars().count() > 800);
        assert!(!is_dangling_promise_text(&long));

        let heading = "## Final deliverable\nLet me fix the spawn height.";
        assert!(!is_dangling_promise_text(heading));

        let nested_heading = "Done.\n\n### Notes\nLet me fix the spawn height.";
        assert!(!is_dangling_promise_text(nested_heading));

        let fenced = "Let me fix the spawn height.\n```rust\nlet x = 1;\n```";
        assert!(!is_dangling_promise_text(fenced));
    }

    #[test]
    fn content_concatenates_text_blocks() {
        let content = vec![
            ContentBlock::Text("The scene is still too dark.".to_string()),
            ContentBlock::Text(" Let me fix the brightness.".to_string()),
        ];
        assert!(is_dangling_promise_content(&content));
    }

    #[test]
    fn trims_markdown_emphasis_and_quotes_around_final_sentence() {
        for text in [
            "The scene is too dark. **Let me fix the brightness.**",
            "The scene is too dark. \"Let me fix the brightness.\"",
            "The scene is too dark. `Now I'll rebuild the bundle.`",
        ] {
            assert!(is_dangling_promise_text(text), "expected dangling: {text}");
        }
    }

    #[test]
    fn ignores_terminators_inside_file_names_and_decimals() {
        assert!(is_dangling_promise_text(
            "Rendering is off. Now let me adjust the 1.5 camera factor in index.html."
        ));
    }
}
