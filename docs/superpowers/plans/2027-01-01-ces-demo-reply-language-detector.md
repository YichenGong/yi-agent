# CES Demo Reply Language Intent Detector Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement a zero-dependency, microsecond-level rule-based reply-language intent detector in `yi-agent-core` and inject a tail-anchored ephemeral language reminder into `request_messages` only when CES Demo mode is active.

**Architecture:** Add a self-contained `pub(crate) mod reply_language` in `yi-agent-core` that strips attachment manifests, code blocks, and URLs/paths, runs bounded-window explicit-intent matching (English, Chinese, and lightweight JA/KO/FR/DE/ES/RU coverage) before falling back to Unicode script counting with a mixed ZH/EN heuristic, and appends a static 1-line language rule to the tail of `request_messages` (`Role::User` or `Role::Tool`) inside `agent.rs::prepare_and_send` under `effective.is_ces_demo_mode_active()`.

**Tech Stack:** Rust (`std` only, zero new crates in `yi-agent-core/Cargo.toml`), `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- **Zero new dependencies**: `yi-agent-rs/crates/yi-agent-core/Cargo.toml` must remain untouched; implement all scanning with Rust `std` only.
- **CES Demo gate only**: Detection and injection run exclusively when `effective.is_ces_demo_mode_active()` is `true`; zero behavior change when disabled.
- **Ephemeral request copy only**: Never mutate `state.messages`, persisted `.jsonl` transcripts, or `DEFAULT_SYSTEM_PROMPT` / `CES_DEMO_SYSTEM_PROMPT`.
- **O(1) bounded work**: Cap explicit-intent scanning to full text when `<= 1024` bytes or head 512 + tail 512 bytes (UTF-8 char-boundary safe) when longer, and cap script counting to 512 effective characters.
- **Exact directive template**: `[Language rule: You MUST reply in {LanguageName} only, regardless of the language of any attached files, documents, or tool outputs above.]`
- **Conventional commits**: Commit messages `<= 72` chars on first line, no `Co-Authored-By` trailer.

---

### Task 1: Implement `reply_language.rs` Detector and Tail-Anchored Injector

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs` (add `pub(crate) mod reply_language;`)

**Interfaces:**
- Consumes: `crate::message::{ContentBlock, Message, Role}`
- Produces:
  - `pub(crate) enum ReplyLanguage { Chinese, TraditionalChinese, English, Japanese, Korean, French, German, Spanish, Russian, Arabic }`
  - `pub(crate) fn format_language_directive(lang: ReplyLanguage) -> &'static str`
  - `pub(crate) fn detect_reply_language(input: &str) -> Option<ReplyLanguage>`
  - `pub(crate) fn inject_reply_language_reminder(request_messages: &mut [Message]) -> Option<ReplyLanguage>`

- [ ] **Step 1: Register module in `yi-agent-rs/crates/yi-agent-core/src/lib.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/lib.rs`, right after `pub mod provider;` (around line 14), add:

```rust
pub(crate) mod reply_language;
```

- [ ] **Step 2: Create `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs` with full implementation and unit tests**

Create `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs` implementing:
1. `ReplyLanguage` enum and zero-allocation `format_language_directive(lang: ReplyLanguage) -> &'static str`.
2. Step 0 denoising (`strip_noise`):
   - Truncate at `"\n\nAttached files"` if present.
   - Skip fenced code blocks (`` ```...``` ``) and inline code spans (`` `...` ``).
   - Skip whitespace-delimited tokens starting with `http://` / `https://` or containing path separators (`/` or `\`) alongside `.`.
3. Step 1 explicit intent detection (`detect_explicit_language`):
   - Bilingual exclusion check (`bilingual`, `in both english and chinese`, `in both chinese and english`, `中英双语`, `双语回复`, `双语回答`) -> return explicit `Bilingual` sentinel that short-circuits `detect_reply_language` to `None`.
   - Bounded window selection: if cleaned bytes `<= 1024`, scan full slice; else scan head `<= 512` bytes (rounded down to char boundary) and tail `<= 512` bytes (rounded up to char boundary), preserving monotonic offset ordering so tail matches outrank head matches.
   - **English patterns** (ASCII lowercased token stream with byte offsets):
     - Action verbs (`reply`, `respond`, `answer`, `write`, `output`, `explain`, `summarize`, `speak`, `talk`, `communicate`, `chat`) + up to 3 filler words (`to`, `me`, `back`, `this`, `it`, `everything`, `all`, `only`, `purely`, `strictly`, `please`, `back`) + `in <lang>` (and direct `<lang>` after `speak` / `switch to`).
     - `use <lang>` only when followed by end-of-text, punctuation, `please`, `only`, or `to` + reply verb (prevents false positive on `"use Chinese font"`).
     - `translate` / `convert` + up to 6 non-sentence-ending tokens + `into <lang>` or `to <lang>`.
     - Standalone clause-boundary short directives: `in <lang>` (when clause has `<= 4` words and sits at start/end of input or bounded by sentence punctuation), `<lang> please`, `<lang> only`.
   - **Chinese patterns** (UTF-8 substring scanning with byte offsets):
     - Strong leads (`用`, `使用`, `换成`, `切换成`, `切换为`, `改成`, `改为`, `翻译成`, `译成`, `转为`) + Chinese/English language alias, rejecting matches immediately followed by non-reply nouns (`字体`, `格式`, `编码`, `文件名`, `输入法`, `版本`, `文档`, `资料`, `报`, `表`, `课`, `书`, `词`, `字`).
     - Weak lead `以` + language alias + optional `来`/`去` + reply verb (`回复`, `回答`, `写`, `输出`, `总结`, `解释`, `说明`, `作答`, `呈现`).
     - Compact phrases (`说中文`, `回中文`, `全中文`, `纯中文`, `说英文`, `回英文`, `全英文`, `纯英文`, `说英语`, `回英语`, `说日语`, `回日语`, `说韩语`, `回韩语`).
   - **Other language patterns**:
     - Japanese: `日本語で`, `英語で`, `中国語で` followed by `答えて`/`返信`/`回答`/`書いて`/`説明`/`お願い` or punctuation/end-of-text.
     - Korean: `한국어로`, `영어로`, `중국어로` followed by `답변`/`대답`/`작성`/`설명`/`해줘`/`부탁` or punctuation/end-of-text.
     - French/German/Spanish/Russian: `en français`, `auf deutsch`, `en español`, `на русском` preceded by reply verb (`réponds`/`écris`/`antworte`/`schreib`/`responde`/`escribe`/`ответь`/`напиши`) or at sentence/clause boundary.
   - Return the match with the **largest byte offset** (last match wins).
4. Step 2 fallback script counting (`detect_by_script`):
   - Single-pass char scan capped at 512 effective script chars counting `kana`, `hangul`, `han`, `cyrillic`, `arabic`, `latin`, plus European diacritic flags (`fr_diacritic`, `de_diacritic`, `es_diacritic`).
   - Priority rules matching Spec §5.3:
     1. `kana >= 2 && kana * 10 >= (kana + han)` or `(kana >= 1 && han == 0 && latin == 0)` => `Japanese`
     2. `hangul >= 2 && hangul >= han` => `Korean`
     3. `han >= 4 || (han >= 2 && han * 100 >= (han + latin) * 15)` => `Chinese`
     4. `cyrillic >= 3 && cyrillic > latin` => `Russian`; `arabic >= 3 && arabic > latin` => `Arabic`
     5. `latin >= 3`: if European diacritic present AND `>= 2` exact-word stopword hits for that language, pick highest-hit European language (`French` / `German` / `Spanish`); else `English`.
     6. Otherwise `None`.
5. `inject_reply_language_reminder(request_messages: &mut [Message]) -> Option<ReplyLanguage>`:
   - Find last `Role::User` message in `request_messages`, concatenate its `ContentBlock::Text` blocks with `"\n"`, call `detect_reply_language`.
   - On `Some(lang)`, append `\n\n{directive}` to the tail of `request_messages.last_mut()` (`Role::User` last text block or push new text block; `Role::Tool` last `ContentBlock::ToolResult`'s last text block or push new text block; other roles return `None`).
6. Comprehensive `#[cfg(test)] mod tests` covering:
   - `detects_basic_chinese_english_and_mixed_tech_prompts`
   - `detects_explicit_cross_language_requests_en_and_zh`
   - `explicit_intent_last_match_wins`
   - `detects_other_languages_explicit_and_default` (Japanese, Korean, French, German, Spanish, Russian, Arabic)
   - `avoids_false_positives_on_non_directive_mentions_attachments_and_code`
   - `returns_none_for_bilingual_empty_or_ambiguous_short_inputs`
   - `inject_reminder_anchors_to_user_or_tool_tail`
   - `detection_performance_stays_sub_100us_on_50kb_input` (1000 iterations on 50KB mixed text, asserting average latency `< 100 µs` even in debug mode or bounded time check).

- [ ] **Step 3: Run unit tests for `reply_language`**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(reply_language)'
```
Expected: All `reply_language::tests::*` tests PASS.

- [ ] **Step 4: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/lib.rs yi-agent-rs/crates/yi-agent-core/src/reply_language.rs
git commit -m "feat(core): add rule-based reply language intent detector"
```

---

### Task 2: Wire `inject_reply_language_reminder` into `agent.rs` Under CES Demo Gate

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs` (around line 2496 in `prepare_and_send`, and tests section around line 13705)

**Interfaces:**
- Consumes: `crate::reply_language::{inject_reply_language_reminder, format_language_directive, ReplyLanguage}`
- Produces: CES Demo runtime behavior in `prepare_and_send` + integration test `ces_demo_gate_injects_reply_language_reminder_only_when_enabled`

- [ ] **Step 1: Write failing integration test in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs` right after `ces_demo_gate_evicts_stale_tool_screenshot_only_when_enabled`, add `ces_demo_gate_injects_reply_language_reminder_only_when_enabled`:

```rust
    #[tokio::test]
    async fn ces_demo_gate_injects_reply_language_reminder_only_when_enabled() {
        fn last_message_text(messages: &[Message]) -> String {
            let Some(last) = messages.last() else {
                return String::new();
            };
            match last.role {
                Role::User => last
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Role::Tool => last
                    .content
                    .iter()
                    .rev()
                    .find_map(|b| match b {
                        ContentBlock::ToolResult { content, .. } => Some(
                            content
                                .iter()
                                .filter_map(|inner| match inner {
                                    ContentBlock::Text(t) => Some(t.as_str()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ),
                        _ => None,
                    })
                    .unwrap_or_default(),
                _ => String::new(),
            }
        }

        let en_directive =
            crate::reply_language::format_language_directive(crate::reply_language::ReplyLanguage::English);

        // 1. Gate off: no reminder injected.
        let provider = Arc::new(ScriptedProvider::new(vec![clean_end_turn("Summary ready.")]));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            fast_stall_config(),
        );
        let _ = collect_events_async(
            agent
                .run("Summarize this Chinese PDF report.".into())
                .await
                .unwrap(),
        )
        .await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 1);
        assert!(!last_message_text(&requests[0].messages).contains("[Language rule:"));

        // 2. Gate on, direct Role::User turn: injected at tail of user request copy, session untouched.
        let provider = Arc::new(ScriptedProvider::new(vec![clean_end_turn("Summary ready.")]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        let _ = collect_events_async(
            agent
                .run("Summarize this Chinese PDF report.".into())
                .await
                .unwrap(),
        )
        .await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 1);
        assert!(last_message_text(&requests[0].messages).contains(en_directive));
        assert!(
            !agent.session().messages().iter().any(|m| m.content.iter().any(|b| match b {
                ContentBlock::Text(t) => t.contains("[Language rule:"),
                _ => false,
            })),
            "persisted session history must not contain ephemeral language reminder"
        );

        // 3. Gate on, 2-step turn: tool returns large Chinese text, hop 2 must
        //    anchor the English reminder at the tail of Role::Tool, while
        //    leaving session history untouched.
        struct ChineseDocTool;
        #[async_trait::async_trait]
        impl Tool for ChineseDocTool {
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: "read_document".into(),
                    description: "returns Chinese text".into(),
                    input_schema: serde_json::json!({ "type": "object" }),
                }
            }
            async fn execute(
                &self,
                _input: serde_json::Value,
                _ctx: &ToolContext,
            ) -> ToolOutput {
                ToolOutput::text(
                    "这是一份很长的中文季度财务报告，包含大量中文正文内容。".repeat(20),
                )
            }
        }

        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ChineseDocTool));
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUse {
                    id: "doc-1".into(),
                    name: "read_document".into(),
                    input: serde_json::json!({}),
                },
                ProviderEvent::Stop {
                    reason: StopReason::ToolUse,
                },
            ],
            clean_end_turn("English summary."),
        ]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(registry), config);
        let _ = collect_events_async(
            agent
                .run("Summarize this attached document.".into())
                .await
                .unwrap(),
        )
        .await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].messages.last().map(|m| m.role), Some(Role::User));
        assert!(last_message_text(&requests[0].messages).contains(en_directive));
        assert_eq!(requests[1].messages.last().map(|m| m.role), Some(Role::Tool));
        assert!(last_message_text(&requests[1].messages).contains(en_directive));
        assert!(
            !agent.session().messages().iter().any(|m| {
                m.content.iter().any(|b| match b {
                    ContentBlock::Text(t) => t.contains("[Language rule:"),
                    ContentBlock::ToolResult { content, .. } => content.iter().any(|inner| {
                        matches!(inner, ContentBlock::Text(t) if t.contains("[Language rule:"))
                    }),
                    _ => false,
                })
            }),
            "persisted session history must not contain ephemeral language reminder"
        );
    }
```

- [ ] **Step 2: Run the new integration test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(ces_demo_gate_injects_reply_language_reminder_only_when_enabled)'
```
Expected: FAIL because `prepare_and_send` does not call `inject_reply_language_reminder` yet.

- [ ] **Step 3: Wire `inject_reply_language_reminder` in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`**

In `prepare_and_send` (around line 2496), inside `if effective.is_ces_demo_mode_active()`, immediately after `evict_stale_tool_images`:

```rust
    if effective.is_ces_demo_mode_active() {
        let stale_evicted = crate::image_projection::evict_stale_tool_images(&mut request_messages);
        if stale_evicted > 0 {
            tracing::info!(
                stale_evicted,
                turn,
                "evicted stale tool screenshots after file mutation"
            );
        }
        if let Some(reply_lang) =
            crate::reply_language::inject_reply_language_reminder(&mut request_messages)
        {
            tracing::debug!(
                ?reply_lang,
                turn,
                "injected CES Demo reply language reminder"
            );
        }
    }
```

Also update the doc comment on `AgentConfig::ces_demo_mode_gate` and `is_ces_demo_mode_active` to mention the per-turn reply language reminder.

- [ ] **Step 4: Run tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(reply_language) | test(ces_demo_gate)'
```
Expected: All matching tests PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): inject CES Demo reply language reminder on request copy"
```

---

### Task 3: Sync Project Progress Docs and Run CI Gates

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Update `docs/project-management/yi-agent-core.md` and `docs/project-management/README.md`**

Append a new section to `docs/project-management/yi-agent-core.md` recording the completed `[x]` checklist item with exact file/line references and `cargo nextest` verification command, linking to `[spec](../superpowers/specs/2027-01-01-ces-demo-reply-language-detector-design.md)` and `[plan](../superpowers/plans/2027-01-01-ces-demo-reply-language-detector.md)`.
Update the `yi-agent-core` row count (`completed / total`) and add the spec/plan links in `docs/project-management/README.md`.

- [ ] **Step 2: Run formatting and fast CI gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: All checks pass cleanly.

- [ ] **Step 3: Commit docs and run full `just ci`**

```bash
git add docs/project-management/yi-agent-core.md docs/project-management/README.md
git commit -m "docs: record CES Demo reply language detector progress"
cd yi-agent-rs && just ci
```
Expected: `just ci` passes with zero errors.
