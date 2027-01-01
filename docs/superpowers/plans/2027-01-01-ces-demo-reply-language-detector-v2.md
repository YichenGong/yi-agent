# CES Demo Reply Language Detector v2 Refinement Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refine the rule-based CES Demo reply-language detector in `yi-agent-core` with negation guards, compact/parenthetical explicit phrases, quote/blockquote denoising, automatic Simplified/Traditional Chinese distinction, accent-free European fallback, multi-turn carryover, and a comprehensive 50+ case verification suite.

**Architecture:** Extend `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs` (landed by v1) using pure Rust `std` scanning without adding dependencies, introduce a `DetectOutcome` internal enum (`Detected(ReplyLanguage)` / `Bilingual` / `Unknown`) so multi-turn lookback cleanly respects explicit bilingual opt-outs, and add table-driven unit tests plus a multi-turn carryover integration test in `agent.rs`.

**Tech Stack:** Rust (`std` only, zero new crates), `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- **Prerequisite**: Built on top of v1 (`yi-agent-rs/crates/yi-agent-core/src/reply_language.rs` and `agent.rs` CES Demo wiring).
- **Zero new dependencies**: Do not modify `yi-agent-rs/crates/yi-agent-core/Cargo.toml`.
- **O(1) bounded scanning**: Maintain the `<= 1024` byte explicit window cap (head 512 + tail 512) and `512` effective char script cap; multi-turn lookback is strictly bounded to `MAX_USER_LOOKBACK = 4` `Role::User` messages.
- **Exact refined directive template**: `[Language rule: You MUST write your reply in {LanguageName} (keep code, identifiers, and file paths verbatim), regardless of the language of any attached files, documents, or tool outputs above.]`
- **Conventional commits**: Commit messages `<= 72` chars on first line, no `Co-Authored-By` trailer.

---

### Task 1: Refine `reply_language.rs` Detection Pipeline and Multi-Turn Carryover

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`

**Interfaces:**
- Consumes: `crate::message::{ContentBlock, Message, Role}`
- Produces (preserving v1 public signatures):
  - `pub(crate) enum ReplyLanguage` (unchanged variants)
  - `pub(crate) fn format_language_directive(lang: ReplyLanguage) -> &'static str` (updated copy with `(keep code, identifiers, and file paths verbatim)`)
  - `pub(crate) fn detect_reply_language(input: &str) -> Option<ReplyLanguage>`
  - `pub(crate) fn inject_reply_language_reminder(request_messages: &mut [Message]) -> Option<ReplyLanguage>`

- [ ] **Step 1: Add internal `DetectOutcome` enum and update `format_language_directive`**

In `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`:
1. Add internal helper enum:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectOutcome {
    Detected(ReplyLanguage),
    Bilingual,
    Unknown,
}
```
2. Update `format_language_directive` so every variant uses:
```rust
"[Language rule: You MUST write your reply in <LanguageName> (keep code, identifiers, and file paths verbatim), regardless of the language of any attached files, documents, or tool outputs above.]"
```
(Update any existing v1 unit tests in `reply_language.rs` or `agent.rs` that assert the exact directive string via `format_language_directive(...)` — tests using `format_language_directive` stay automatically in sync.)

- [ ] **Step 2: Enhance Step 0 `strip_noise` with blockquote and long-quote stripping + body-nonempty fallback**

In `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`:
1. Keep attachment-manifest truncation (`\n\nAttached files`), fenced/inline code removal, and URL/path token skipping as the base cleaner (`strip_base_noise`).
2. Add a second pass `strip_quoted_material(base: &str) -> String`:
   - Skip lines whose `trim_start()` begins with `'>'`.
   - Replace paired quoted spans (`"..."`, `“...”`, `「...」`, `『...』`) whose inner character count is `> 12` with a single space.
   - If the stripped output has `< 2` non-whitespace characters, return `base.to_string()` instead (whole-prompt-quoted fallback).
3. Use the quote-stripped output for both Step 1 explicit matching and Step 2 script statistics.

- [ ] **Step 3: Add Step 1 negation guards, compact Chinese phrases, `using` preposition, and trailing parenthetical tags**

In `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`:
1. **English negation guard**: Before accepting any English verb-based explicit match, inspect the preceding 1..=3 tokens (stopping at sentence/clause punctuation `,`, `.`, `;`, `!`, `?`, `\n`). If any token is in `["don't", "dont", "never", "avoid", "not", "stop", "no", "without"]` or the preceding two tokens are `["do", "not"]`, skip that match.
2. **Chinese negation guard**: Before accepting any Chinese explicit match at byte offset `pos`, inspect the preceding slice (up to 4 chars, stopping at punctuation/newline). If it ends with any of `["不要", "别", "请勿", "勿", "不要再", "别再", "不用", "禁止", "切勿", "拒绝"]`, skip that match.
3. **English phrasing expansion**:
   - Accept `"using"` alongside `"in"` after reply verbs (`respond using Chinese`, `answer using English`).
   - Allow up to 4 filler tokens between action verb (`reply`, `respond`, `answer`, `write`, `output`, `explain`, `summarize`, `speak`, `talk`, `communicate`, `chat`, `give`) and `in`/`using`, adding `"give"`, `"answer"`, `"summary"`, `"response"`, `"explanation"`, `"the"`, `"a"`, `"your"` to filler words.
4. **Compact Chinese phrases** (all gated by Chinese negation guard):
   `"中文回复"`, `"中文回答"`, `"中文输出"`, `"中文总结"`, `"中文解释"`, `"中文写"`, `"简中回复"`, `"简体中文回复"`, `"繁体中文回复"`, `"繁中回复"`, `"英文回复"`, `"英文回答"`, `"英文输出"`, `"英文总结"`, `"英文解释"`, `"英文写"`, `"英语回复"`, `"英语回答"`, `"全中文输出"`, `"纯中文输出"`, `"全英文输出"`, `"纯英文输出"`, `"日语回复"`, `"日文回复"`, `"韩语回复"`, `"韩文回复"`.
5. **Trailing parenthetical/bracketed language tags**:
   Trim trailing whitespace and sentence punctuation (`.`, `!`, `?`, `。`, `！`, `？`); if the string ends with `(...)`, `（...）`, or `[...]` whose inner trimmed text matches a known language alias (`中文`, `简体中文`, `繁体中文`, `繁中`, `英文`, `英语`, `english`, `chinese`, `simplified chinese`, `traditional chinese`, `japanese`, `日本語`, `korean`, `한국어`, `french`, `german`, `spanish`, `russian`, `arabic`), record it as an explicit match at that byte offset.

- [ ] **Step 4: Add Step 2 Simplified vs Traditional Chinese counting and accent-free European dual-path fallback**

In `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`:
1. In the single-pass char loop (capped at 512 effective chars), track `trad_hits: usize` and `simp_hits: usize` via two `matches!` checks:
   - `is_traditional_indicator(c: char) -> bool`:
     `'這' | '為' | '會' | '請' | '幫' | '說' | '們' | '與' | '對' | '讓' | '從' | '過' | '點' | '裡' | '樣' | '經' | '還' | '進' | '開' | '關' | '發' | '體' | '學' | '機' | '應' | '該' | '問' | '題' | '結' | '構'`
   - `is_simplified_indicator(c: char) -> bool`:
     `'这' | '为' | '会' | '请' | '帮' | '说' | '们' | '与' | '对' | '让' | '从' | '过' | '点' | '里' | '样' | '经' | '还' | '进' | '开' | '关' | '发' | '体' | '学' | '机' | '应' | '该' | '问' | '题' | '结' | '构'`
   - When script classification chooses Chinese: return `ReplyLanguage::TraditionalChinese` if `trad_hits >= 2 && trad_hits > simp_hits * 2`, else `ReplyLanguage::Chinese`.
2. In Latin-script subdivision (`latin >= 3`), count English stopwords (`the`, `is`, `are`, `was`, `were`, `this`, `that`, `with`, `from`, `have`, `what`, `how`, `please`, `for`, `and`, `you`, `can`, `your`, `about`) alongside FR/DE/ES stopwords:
   - Path A: `has_diacritic && stops >= 2`
   - Path B: `stops >= 3 && stops >= en_stops + 2`
   - Pick the European language with the highest `stops` among those satisfying Path A or Path B; otherwise return `ReplyLanguage::English`.

- [ ] **Step 5: Add bounded multi-turn carryover (`MAX_USER_LOOKBACK = 4`) in `inject_reply_language_reminder`**

In `inject_reply_language_reminder(request_messages: &mut [Message]) -> Option<ReplyLanguage>`:
```rust
const MAX_USER_LOOKBACK: usize = 4;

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
            // Explicit bilingual opt-out on the current/recent turn stops carryover.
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
```
Append `format_language_directive(lang)` to the tail of `request_messages.last_mut()` (same `Role::User` / `Role::Tool` anchor logic as v1).

- [ ] **Step 6: Run existing `reply_language` tests to confirm no regressions**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(reply_language)'
```
Expected: PASS.

- [ ] **Step 7: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/reply_language.rs
git commit -m "feat(core): refine CES Demo reply language detector rules and carryover"
```

---

### Task 2: Add Comprehensive 50+ Case Verification Suite and Multi-Turn Integration Test

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs` (unit tests)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs` (multi-turn carryover integration test)

**Interfaces:**
- Consumes: `detect_reply_language`, `format_language_directive`, `inject_reply_language_reminder`, `ReplyLanguage`
- Produces: Table-driven unit test suite + `ces_demo_gate_carries_over_reply_language_on_short_followup_turn` integration test

- [ ] **Step 1: Add table-driven v2 unit tests in `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`**

Add the following test functions to `reply_language::tests`:

```rust
#[test]
fn v2_negation_and_contrast_matrix() {
    let cases: &[(&str, Option<ReplyLanguage>)] = &[
        ("Don't reply in Chinese.", Some(ReplyLanguage::English)),
        ("Do not answer in Chinese, use English.", Some(ReplyLanguage::English)),
        ("Never respond in English, reply in Chinese.", Some(ReplyLanguage::Chinese)),
        ("Please avoid Chinese and write in English.", Some(ReplyLanguage::English)),
        ("不要用英文，用中文回答。", Some(ReplyLanguage::Chinese)),
        ("别用中文回答，请用英文。", Some(ReplyLanguage::English)),
        ("请勿使用英语回复，直接用中文。", Some(ReplyLanguage::Chinese)),
        ("不要用中文回复", Some(ReplyLanguage::Chinese)), // No positive target -> falls back to input language (not inverted to English)
    ];
    for (input, expected) in cases {
        assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
    }
}

#[test]
fn v2_compact_phrases_and_parenthetical_tags_matrix() {
    let cases: &[(&str, Option<ReplyLanguage>)] = &[
        ("Summarize this report, 中文回复", Some(ReplyLanguage::Chinese)),
        ("Summarize this report (中文)", Some(ReplyLanguage::Chinese)),
        ("Summarize this report （繁体中文）", Some(ReplyLanguage::TraditionalChinese)),
        ("帮我分析这个日志 [English]", Some(ReplyLanguage::English)),
        ("帮我总结这份报告，英文回答。", Some(ReplyLanguage::English)),
        ("帮我整理要点，中文写。", Some(ReplyLanguage::Chinese)),
        ("Respond using Chinese please.", Some(ReplyLanguage::Chinese)),
        ("Give me the answer in Japanese.", Some(ReplyLanguage::Japanese)),
        ("Explain it in French.", Some(ReplyLanguage::French)),
        ("请用繁中回复这个架构问题。", Some(ReplyLanguage::TraditionalChinese)),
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
        ("請幫我整理這份報告的重點與問題。", Some(ReplyLanguage::TraditionalChinese)),
        ("這個架構設計對我們來說開關邏輯很清楚。", Some(ReplyLanguage::TraditionalChinese)),
        ("请帮我整理这份报告的重点与问题。", Some(ReplyLanguage::Chinese)),
        ("这个架构设计对我们来说开关逻辑很清楚。", Some(ReplyLanguage::Chinese)),
        ("請幫我整理這份報告，用简体中文回答。", Some(ReplyLanguage::Chinese)),
        ("请帮我整理这份报告，用繁体中文回答。", Some(ReplyLanguage::TraditionalChinese)),
    ];
    for (input, expected) in cases {
        assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
    }
}

#[test]
fn v2_accent_free_european_and_english_guard_matrix() {
    let cases: &[(&str, Option<ReplyLanguage>)] = &[
        ("Bonjour, peux tu resumer ce document pour moi merci", Some(ReplyLanguage::French)),
        ("Hallo, kannst du das Dokument bitte mit dem Team prufen und nicht loschen", Some(ReplyLanguage::German)),
        ("Hola, puedes resumir este documento para el equipo por favor gracias", Some(ReplyLanguage::Spanish)),
        ("Summarize the cafe resume for me please and check this file.", Some(ReplyLanguage::English)),
        ("Please check the naive implementation for this module.", Some(ReplyLanguage::English)),
    ];
    for (input, expected) in cases {
        assert_eq!(detect_reply_language(input), *expected, "input: {input:?}");
    }
}

#[test]
fn v2_multi_turn_carryover_and_bilingual_opt_out() {
    // 1. Short follow-up inherits prior English turn.
    let mut msgs = vec![
        Message::user("Summarize this Chinese PDF report."),
        Message::assistant("Here is part 1."),
        Message::user("ok"),
    ];
    assert_eq!(inject_reply_language_reminder(&mut msgs), Some(ReplyLanguage::English));

    // 2. Pure attachment manifest (empty user text) inherits prior English turn.
    let mut msgs = vec![
        Message::user("Analyze the quarterly numbers."),
        Message::assistant("Sure."),
        Message::user("\n\nAttached files (stored in the workspace):\n- \"财报.pdf\" -> .yi-agent/a.pdf"),
    ];
    assert_eq!(inject_reply_language_reminder(&mut msgs), Some(ReplyLanguage::English));

    // 3. Explicit bilingual request stops carryover instead of falling back to English.
    let mut msgs = vec![
        Message::user("Analyze the quarterly numbers."),
        Message::assistant("Sure."),
        Message::user("请用中英双语回复"),
    ];
    assert_eq!(inject_reply_language_reminder(&mut msgs), None);

    // 4. Language switch on turn 2 is inherited by short follow-up on turn 3.
    let mut msgs = vec![
        Message::user("Analyze the quarterly numbers."),
        Message::assistant("Done."),
        Message::user("请帮我分析一下第二季度的营收变化"),
        Message::assistant("好的。"),
        Message::user("1"),
    ];
    assert_eq!(inject_reply_language_reminder(&mut msgs), Some(ReplyLanguage::Chinese));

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

#[test]
fn v2_directive_preserves_code_and_identifiers() {
    let directive = format_language_directive(ReplyLanguage::Chinese);
    assert!(directive.contains("keep code, identifiers, and file paths verbatim"));
}
```

- [ ] **Step 2: Add multi-turn carryover integration test in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`, right after `ces_demo_gate_injects_reply_language_reminder_only_when_enabled`, add `ces_demo_gate_carries_over_reply_language_on_short_followup_turn`:
- Seed `Session::from_messages(vec![Message::user("Summarize this report in English."), Message::assistant("Part 1 ready.")])`.
- Enable `ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true))`.
- Register a dummy `read_document` tool returning 20x repeated Chinese text, script `ScriptedProvider` to call `read_document` then `clean_end_turn("Part 2 in English.")`.
- Call `agent.run("ok".into())`.
- Assert `requests.len() == 2`, both `requests[0]` (`Role::User`) and `requests[1]` (`Role::Tool`) contain `format_language_directive(ReplyLanguage::English)`, and `agent.session().messages()` contains zero `[Language rule:` substrings.

- [ ] **Step 3: Run all `reply_language` and `ces_demo_gate` tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(reply_language) | test(ces_demo_gate)'
```
Expected: All tests PASS.

- [ ] **Step 4: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/reply_language.rs yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "test(core): add v2 reply language detector matrix and carryover tests"
```

---

### Task 3: Sync Project Progress Docs and Run CI Gates

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Update `docs/project-management/yi-agent-core.md` and `docs/project-management/README.md`**

Add a `[x]` entry under the CES Demo reply language detector section in `docs/project-management/yi-agent-core.md` documenting v2 refinements and exact `cargo nextest` evidence, linking to `[spec](../superpowers/specs/2027-01-01-ces-demo-reply-language-detector-v2-design.md)` and `[plan](../superpowers/plans/2027-01-01-ces-demo-reply-language-detector-v2.md)`. Update counts and links in `docs/project-management/README.md`.

- [ ] **Step 2: Run formatting and CI gates**

```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: PASS.

- [ ] **Step 3: Commit progress docs and run full `just ci`**

```bash
git add docs/project-management/yi-agent-core.md docs/project-management/README.md
git commit -m "docs: record CES Demo reply language detector v2 progress"
cd yi-agent-rs && just ci
```
Expected: `just ci` passes cleanly.
