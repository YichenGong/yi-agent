# Text Selection Quote, Annotation Attachments, and Split Side Chat Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable selecting text in main-session AI and user messages to pop up a two-action bubble ("添加到对话" and "在侧边聊天中提问"), supporting optional editable quote annotations as structured attachments persisted in `Item::UserMessage` and sent to the LLM, non-intrusive range highlighting with virtualized scroll-back, and a right-hand split `SideChatPanel` on desktop.

**Architecture:** The backend (`yi-agent-app-server`) adds a backward-compatible `TextQuote` wire type on `Item::UserMessage`, parses `{ type: "quote" }` blocks in `turn/start`, and formats them into the model prompt while keeping `display_text` clean. The frontend (`desktop`) uses a pure DOM-range anchoring module (`textQuoteAnchor.ts`) with a non-intrusive overlay highlight layer (avoiding React/Markdown DOM mutation), renders quote chips and comment popovers, and hosts `/side` in a right-hand split `SideChatPanel` mutually exclusive with `ThreadDetailPanel` on desktop.

**Tech Stack:** Rust (`yi-agent-app-server`, `serde`, `ts-rs`, `cargo nextest`), TypeScript, React 19, Tailwind CSS, Vitest, Testing Library.

## Global Constraints

- Spec source of truth: `docs/superpowers/specs/2026-12-28-text-selection-quote-and-side-chat-design.md`.
- Quotable regions are strictly `AgentMessage` and `UserMessage` text bodies (`data-quotable="true"`); never trigger on `ReasoningBlock`, `ToolCallCard`, or `NoticeItem`.
- Quote limits enforced on server: `MAX_QUOTE_TEXT_BYTES = 16 * 1024`, `MAX_QUOTE_COMMENT_BYTES = 8 * 1024`, `MAX_QUOTES_PER_TURN = 20`, `prefix`/`suffix` truncated safely to <= 128 bytes on UTF-8 char boundaries.
- `Item::UserMessage.quotes` and `Item::UserInterjection.quotes` MUST use `#[serde(default, skip_serializing_if = "Vec::is_empty")]` for full backward compatibility.
- Do NOT modify `SideTurnStartParams` (`deny_unknown_fields` plain-text contract remains intact); side quotes are formatted into plain text by the frontend before calling `side/turnStart`.
- Do NOT mutate React-managed Markdown DOM nodes with `<mark>`; use overlay rects computed from `Range.getClientRects()`.
- All new UI copy MUST be added to both `zh` and `en` i18n bundles (`i18nCoverage.test.ts` must pass), and all new CSS color tokens MUST be defined in both light and dark themes (`themeContrast.test.ts` must pass).
- Never commit directly on `main`; work inside a dedicated git worktree and verify with `cargo fmt --all`, `just ci-fast`, and `cd desktop && npm test`.

---

### Task 1: Backend `TextQuote` protocol type and `ts-rs` binding export

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:1525-1610`
- Modify: All `Item::UserMessage` / `Item::UserInterjection` struct literal sites in `yi-agent-rs/crates/yi-agent-app-server/src/` (compiler will list every site after adding the field)
- Generated: `desktop/src/lib/generated/TextQuote.ts`, `desktop/src/lib/generated/Item.ts`

**Interfaces:**
- Produces:
  - Rust: `crate::protocol::TextQuote { id: String, item_id: String, text: String, comment: Option<String>, prefix: Option<String>, suffix: Option<String> }`
  - Rust: `Item::UserMessage { .., quotes: Vec<TextQuote> }` and `Item::UserInterjection { .., quotes: Vec<TextQuote> }`
  - TypeScript (generated): `export type TextQuote = { id: string, itemId: string, text: string, comment?: string, prefix?: string, suffix?: string, };`

- [ ] **Step 1: Write failing protocol serialization & backward-compat unit tests**

Add tests in `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` inside `#[cfg(test)] mod tests`:

```rust
#[test]
fn user_message_quotes_roundtrip_and_backward_compat() {
    // Old JSON without `quotes` must deserialize cleanly.
    let legacy = r#"{"type":"userMessage","id":"u1","text":"hi"}"#;
    let parsed: Item = serde_json::from_str(legacy).expect("legacy item");
    match parsed {
        Item::UserMessage { quotes, .. } => assert!(quotes.is_empty()),
        other => panic!("expected UserMessage, got {other:?}"),
    }

    // Empty quotes must be omitted on serialization.
    let empty = Item::UserMessage {
        id: "u1".into(),
        text: "hi".into(),
        attachments: vec![],
        images: vec![],
        links: vec![],
        quotes: vec![],
    };
    let json = serde_json::to_string(&empty).unwrap();
    assert!(!json.contains("quotes"));

    // Non-empty quotes serialize in camelCase and omit None fields.
    let with_quote = Item::UserMessage {
        id: "u2".into(),
        text: "fix this".into(),
        attachments: vec![],
        images: vec![],
        links: vec![],
        quotes: vec![TextQuote {
            id: "q1".into(),
            item_id: "agent-1".into(),
            text: "selected excerpt".into(),
            comment: Some("make it clearer".into()),
            prefix: Some("before ".into()),
            suffix: None,
        }],
    };
    let val: serde_json::Value = serde_json::to_value(&with_quote).unwrap();
    assert_eq!(val["quotes"][0]["itemId"], "agent-1");
    assert_eq!(val["quotes"][0]["comment"], "make it clearer");
    assert!(val["quotes"][0].get("suffix").is_none());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(user_message_quotes_roundtrip_and_backward_compat)'`
Expected: FAIL to compile (`cannot find struct TextQuote`, `no field quotes`).

- [ ] **Step 3: Add `TextQuote` and `quotes` field in `protocol.rs` and update struct literals**

In `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` right after `InlineLink`:

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/lib/generated/")]
pub struct TextQuote {
    pub id: String,
    pub item_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
}
```

Add `#[serde(default, skip_serializing_if = "Vec::is_empty")] quotes: Vec<TextQuote>` to both `Item::UserMessage` and `Item::UserInterjection`. Update every `Item::UserMessage { ... }` and `Item::UserInterjection { ... }` literal reported by `cargo check --all-targets --all-features -p yi-agent-app-server` to include `quotes: vec![]` (and update `desktop/src/lib/protocol.ts` re-export if it re-exports generated types).

- [ ] **Step 4: Regenerate `ts-rs` bindings and run protocol tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(user_message_quotes_roundtrip_and_backward_compat) | test(export_bindings)'
```
Expected: PASS and `desktop/src/lib/generated/TextQuote.ts` + updated `desktop/src/lib/generated/Item.ts` are created/updated.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated desktop/src/lib/protocol.ts
git commit -m "feat(protocol): add TextQuote wire type and Item::UserMessage quotes field"
```

---

### Task 2: Backend quote input parsing, validation, prompt formatting, and turn persistence

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/quotes.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` (declare `pub mod quotes;`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs` (`TurnPrompt.quotes`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs` (`prepare_turn_core`, `PreparedTurn`, `TurnPrepareError::InvalidQuotes`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs` (`opening_user_item`, `build_partial`, `persist_and_finish_turn`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/quotes.rs` (unit tests) & `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` (integration tests)

**Interfaces:**
- Consumes: `crate::protocol::TextQuote`, `crate::protocol::Item::UserMessage`
- Produces:
  - `crate::quotes::parse_quote_inputs(params: &serde_json::Value) -> Result<Vec<TextQuote>, QuoteError>`
  - `crate::quotes::prompt_with_quotes(base_prompt: &str, quotes: &[TextQuote]) -> String`
  - `turn/start` accepts `{ "type": "quote", "id"?, "itemId", "text", "comment"?, "prefix"?, "suffix"? }` in `params.input`

- [ ] **Step 1: Create `quotes.rs` with unit tests first**

Create `yi-agent-rs/crates/yi-agent-app-server/src/quotes.rs` containing constants (`MAX_QUOTE_TEXT_BYTES = 16 * 1024`, `MAX_QUOTE_COMMENT_BYTES = 8 * 1024`, `MAX_QUOTES_PER_TURN = 20`, `MAX_CONTEXT_HINT_BYTES = 128`), `QuoteError`, stubbed `parse_quote_inputs` / `prompt_with_quotes`, and tests:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_quotes_normalizes_comment_and_truncates_hints() {
        let params = json!({
            "input": [
                { "type": "text", "text": "please revise" },
                { "type": "quote", "id": "q1", "itemId": "agent-1", "text": "  hello  ", "comment": "   " },
                { "type": "quote", "id": "q2", "itemId": "agent-1", "text": "   " },
                { "type": "quote", "itemId": "agent-2", "text": "line1\nline2", "comment": "  clarify  ", "prefix": "a".repeat(200) }
            ]
        });
        let quotes = parse_quote_inputs(&params).unwrap();
        assert_eq!(quotes.len(), 2);
        assert_eq!(quotes[0].id, "q1");
        assert_eq!(quotes[0].text, "hello");
        assert_eq!(quotes[0].comment, None);
        assert_eq!(quotes[1].id, "quote-1");
        assert_eq!(quotes[1].comment.as_deref(), Some("clarify"));
        assert!(quotes[1].prefix.as_ref().unwrap().len() <= MAX_CONTEXT_HINT_BYTES);
    }

    #[test]
    fn rejects_excessive_quote_count_and_size() {
        let too_many = json!({
            "input": (0..21).map(|i| json!({"type": "quote", "itemId": "a", "text": format!("x{i}")})).collect::<Vec<_>>()
        });
        assert!(matches!(parse_quote_inputs(&too_many), Err(QuoteError::TooMany { .. })));

        let too_large = json!({
            "input": [{ "type": "quote", "itemId": "a", "text": "x".repeat(MAX_QUOTE_TEXT_BYTES + 1) }]
        });
        assert!(matches!(parse_quote_inputs(&too_large), Err(QuoteError::TextTooLarge { .. })));
    }

    #[test]
    fn formats_prompt_with_quotes_deterministically() {
        let quotes = vec![
            TextQuote {
                id: "q1".into(),
                item_id: "a1".into(),
                text: "line1\nline2".into(),
                comment: Some("why?".into()),
                prefix: None,
                suffix: None,
            },
            TextQuote {
                id: "q2".into(),
                item_id: "a1".into(),
                text: "plain".into(),
                comment: None,
                prefix: None,
                suffix: None,
            },
        ];
        let out = prompt_with_quotes("Please explain", &quotes);
        assert!(out.contains("Referenced excerpts from the conversation:"));
        assert!(out.contains("[Quote 1]\n> line1\n> line2\nUser comment: why?"));
        assert!(out.contains("[Quote 2]\n> plain"));
        assert!(out.ends_with("\n\nPlease explain"));

        let quote_only = prompt_with_quotes("", &quotes);
        assert!(!quote_only.ends_with("\n\n"));
    }
}
```

- [ ] **Step 2: Implement `quotes.rs` and run its unit tests**

Implement `parse_quote_inputs`, `truncate_utf8_prefix`, `truncate_utf8_suffix`, and `prompt_with_quotes` in `yi-agent-rs/crates/yi-agent-app-server/src/quotes.rs`, and wire `pub mod quotes;` in `lib.rs`.

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(quotes::tests)'`
Expected: PASS.

- [ ] **Step 3: Wire `quotes` into `prepare_turn_core`, `TurnPrompt`, and `persist.rs`**

1. In `server/turn/mod.rs`:
   - Parse `let quotes = crate::quotes::parse_quote_inputs(params).map_err(TurnPrepareError::InvalidQuotes)?;`
   - Update `EmptyInput` check to allow non-empty `quotes` even when `display_text` is empty.
   - Build prompt:
     ```rust
     let prompt_base = crate::inline_links::rewrite_links_for_prompt(&display_text, &links);
     let prompt_with_quotes = crate::quotes::prompt_with_quotes(&prompt_base, &quotes);
     let prompt = crate::attachments::prompt_with_attachments(&prompt_with_quotes, &attachments);
     ```
   - Map `TurnPrepareError::InvalidQuotes(e)` to `RpcError::invalid_params(e.to_string())`.
   - Pass `quotes` into `PreparedTurn`, opening `Item::UserMessage`, and `TurnPrompt`.
2. In `session.rs`: add `pub quotes: Vec<TextQuote>` to `TurnPrompt` (and update any test constructors).
3. In `server/turn/persist.rs`: pass `quotes` through `opening_user_item`, `build_partial`, and `persist_and_finish_turn`.

- [ ] **Step 4: Add integration test in `server/tests/turn.rs` and run**

Add a test in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` that:
1. Sends `turn/start` with `input: [{ "type": "quote", "id": "q1", "itemId": "agent-1", "text": "alpha", "comment": "check this" }]` (empty main text).
2. Asserts `turn/start` succeeds, `Item::UserMessage` notification contains `quotes` with `id: "q1"`, `comment: Some("check this")`, and `text: ""`.
3. Asserts the mock LLM received `"Referenced excerpts from the conversation:"`, `"> alpha"`, and `"User comment: check this"`.
4. Reloads the thread from SQLite (`thread/read`) and asserts `quotes` persisted intact.

Run: `cd yi-agent-rs && just test-crate yi-agent-app-server`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server
git commit -m "feat(app-server): parse, format, and persist text quote inputs on turn/start"
```

---

### Task 3: Frontend pure logic for selection capture, range resolution, and side quote formatting

**Files:**
- Create: `desktop/src/lib/textQuoteAnchor.ts`
- Create: `desktop/src/lib/quoteFormat.ts`
- Create: `desktop/src/lib/textQuoteAnchor.test.ts`
- Create: `desktop/src/lib/quoteFormat.test.ts`

**Interfaces:**
- Produces:
  - `PendingQuote`: `{ id: string; itemId: string; text: string; comment?: string; prefix?: string; suffix?: string; textOffset: number }`
  - `PendingSideQuote`: `{ itemId: string; text: string }`
  - `RelativeRect`: `{ left: number; top: number; width: number; height: number }`
  - `captureSelectionQuote(selection: Selection | null, rootEl: HTMLElement): { itemId: string; text: string; prefix?: string; suffix?: string; textOffset: number; range: Range } | null`
  - `resolveQuoteRange(itemEl: HTMLElement, quote: { text: string; prefix?: string; suffix?: string; textOffset?: number }): Range | null`
  - `computeRelativeRects(range: Range, containerEl: HTMLElement): RelativeRect[]`
  - `formatSideQuoteMessage(quote: PendingSideQuote, question: string): string`

- [ ] **Step 1: Write failing unit tests for `textQuoteAnchor` and `quoteFormat`**

Create `desktop/src/lib/textQuoteAnchor.test.ts` testing:
1. Capturing a selection spanning across inline elements (`<p>Hello <strong>bold</strong> <code>code</code> world</p>`) inside `[data-item-id="a1"] [data-quotable="true"]` yields exact `itemId`, `text`, `textOffset`, `prefix`, `suffix`.
2. Rejecting selections that are collapsed, whitespace-only, outside `[data-quotable="true"]`, or spanning across two `[data-item-id]` elements.
3. `resolveQuoteRange` hitting exact `textOffset` first, and falling back to `prefix`/`suffix` disambiguation when the same phrase `"foo"` appears 3 times in a message and `textOffset` is omitted or shifted.

Create `desktop/src/lib/quoteFormat.test.ts` testing:
1. Multi-line quote + question produces `> line1\n> line2\n\nWhat does this mean?`.
2. Multi-line quote + empty/whitespace question produces `> line1\n> line2`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/textQuoteAnchor.test.ts src/lib/quoteFormat.test.ts`
Expected: FAIL (modules not found).

- [ ] **Step 3: Implement `textQuoteAnchor.ts` and `quoteFormat.ts`**

Implement `TreeWalker(NodeFilter.SHOW_TEXT)` flat text indexing, `captureSelectionQuote`, `resolveQuoteRange` (with prefix suffix scoring), `computeRelativeRects`, and `formatSideQuoteMessage`. Keep both files pure, well-documented, and side-effect free.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/textQuoteAnchor.test.ts src/lib/quoteFormat.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/textQuoteAnchor.ts desktop/src/lib/textQuoteAnchor.test.ts desktop/src/lib/quoteFormat.ts desktop/src/lib/quoteFormat.test.ts
git commit -m "feat(desktop): add text quote range anchoring and side quote formatter"
```

---

### Task 4: Theme CSS tokens and zh/en i18n messages

**Files:**
- Modify: `desktop/src/index.css`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`

**Interfaces:**
- Produces:
  - CSS tokens in both light and dark themes: `--quote-highlight-bg`, `--quote-highlight-active-bg`, `--quote-highlight-active-border`
  - i18n keys under `chat.quote.*` and `chat.side.*`:
    - `chat.quote.addToChat` ("添加到对话" / "Add to chat")
    - `chat.quote.askInSideChat` ("在侧边聊天中提问" / "Ask in side chat")
    - `chat.quote.commentPlaceholder` ("添加针对这段内容的评论或要求（可选）…" / "Add a comment or instruction for this excerpt (optional)...")
    - `chat.quote.delete` ("删除引用" / "Delete quote")
    - `chat.quote.cancel` ("取消" / "Cancel")
    - `chat.quote.save` ("保存" / "Save")
    - `chat.quote.removeChip` ("移除引用：{{preview}}" / "Remove quote: {{preview}}")
    - `chat.quote.withComment` ("已附批注" / "With comment")
    - `chat.quote.sourceUnavailable` ("原文不在当前视图中，仍可编辑或删除批注" / "Original text is not in view; you can still edit or delete this note")
    - `chat.quote.sideTitle` ("侧边聊天" / "Side chat")
    - `chat.quote.sideClose` ("关闭侧边聊天" / "Close side chat")
    - `chat.quote.sideQuoteLabel` ("引用内容" / "Quoted excerpt")
    - `chat.quote.removeSideQuote` ("移除引用" / "Remove quote")
    - `chat.quote.sideInputPlaceholder` ("围绕引用内容继续提问…" / "Ask a follow-up about this excerpt...")

- [ ] **Step 1: Add CSS tokens to `desktop/src/index.css`**

Define `--quote-highlight-bg`, `--quote-highlight-active-bg`, `--quote-highlight-active-border` in both light (`:root` / `[data-theme="light"]`) and dark (`[data-theme="dark"]`) blocks, plus `@theme inline` exposure if used by Tailwind classes.

- [ ] **Step 2: Add matching zh and en i18n entries**

Add all `chat.quote.*` keys to both `desktop/src/lib/i18n/messages/zh/shell.ts` and `desktop/src/lib/i18n/messages/en/shell.ts`.

- [ ] **Step 3: Run i18n coverage and theme contrast tests**

Run: `cd desktop && npx vitest run src/lib/i18n/i18nCoverage.test.ts src/themeContrast.test.ts`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/index.css desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add quote highlight theme tokens and zh/en i18n strings"
```

---

### Task 5: `SelectionPopover` and `QuoteCommentPopover` UI components

**Files:**
- Create: `desktop/src/components/SelectionPopover.tsx`
- Create: `desktop/src/components/QuoteCommentPopover.tsx`
- Create: `desktop/src/components/SelectionPopover.test.tsx`
- Create: `desktop/src/components/QuoteCommentPopover.test.tsx`

**Interfaces:**
- Produces:
  - `SelectionPopover({ anchorRect, canAskSide, onAddToChat, onAskInSideChat, onDismiss })`
  - `QuoteCommentPopover({ anchorRect, excerpt, initialComment, sourceUnavailable, onSave, onCancel, onDelete })`

- [ ] **Step 1: Write failing component tests for `SelectionPopover` and `QuoteCommentPopover`**

In `SelectionPopover.test.tsx`:
- Renders both "添加到对话" and "在侧边聊天中提问" buttons; clicking each triggers its callback.
- When `canAskSide={false}`, hides or disables "在侧边聊天中提问".
- Pressing `Escape` or clicking outside calls `onDismiss`.

In `QuoteCommentPopover.test.tsx`:
- Pre-fills `initialComment`, auto-focuses textarea.
- Clicking "保存" or pressing `Cmd/Ctrl+Enter` calls `onSave(trimmedOrUndefined)` (blank input passes `undefined`).
- Clicking "取消" or pressing `Escape` calls `onCancel` without mutating.
- Clicking the delete trash icon button (`aria-label` = `chat.quote.delete`) calls `onDelete`.
- When `sourceUnavailable={true}`, renders the fallback notice banner.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SelectionPopover.test.tsx src/components/QuoteCommentPopover.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `SelectionPopover.tsx` and `QuoteCommentPopover.tsx`**

Implement viewport-clamped positioning (flip below if `anchorRect.top < 56`, clamp horizontal `left` inside `[12, window.innerWidth - width - 12]`), accessible button roles, `onMouseDown={(e) => e.preventDefault()}` on `SelectionPopover` so clicking a bubble button does not collapse the browser selection before `onClick` fires, and clean light/dark styling using existing design tokens (`bg-surface`, `border-line-strong`, `text-fg`, `shadow-lg`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/SelectionPopover.test.tsx src/components/QuoteCommentPopover.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SelectionPopover.tsx desktop/src/components/SelectionPopover.test.tsx desktop/src/components/QuoteCommentPopover.tsx desktop/src/components/QuoteCommentPopover.test.tsx
git commit -m "feat(desktop): add SelectionPopover and QuoteCommentPopover components"
```

---

### Task 6: `QuoteChips`, `UserMessageQuotes`, and `MessageInput` integration

**Files:**
- Create: `desktop/src/components/QuoteChips.tsx`
- Create: `desktop/src/components/QuoteChips.test.tsx`
- Create: `desktop/src/components/UserMessageQuotes.tsx`
- Create: `desktop/src/components/UserMessageQuotes.test.tsx`
- Modify: `desktop/src/components/MessageInput.tsx` (accept `quotes?: PendingQuote[]`, `onSelectQuote?: (id: string) => void`, `onRemoveQuote?: (id: string) => void`; render `QuoteChips` in composer attachment strip; include `quotes.length` in `attachmentCount` passed to `sideInputPolicy` and send-enablement check)

**Interfaces:**
- Consumes: `PendingQuote` (`textQuoteAnchor.ts`), `TextQuote` (`generated/TextQuote.ts`)
- Produces:
  - `QuoteChips({ quotes, activeQuoteId, onSelect, onRemove })`
  - `UserMessageQuotes({ quotes, onSelect })`
  - `MessageInput` props `quotes`, `activeQuoteId`, `onSelectQuote`, `onRemoveQuote`

- [ ] **Step 1: Write failing tests for `QuoteChips`, `UserMessageQuotes`, and `MessageInput` quote sending**

Create `QuoteChips.test.tsx` (renders excerpt preview, comment indicator when `comment` present, click body calls `onSelect(q.id)`, click `×` calls `onRemove(q.id)` without calling `onSelect`).
Create `UserMessageQuotes.test.tsx` (renders excerpt + optional comment, click calls `onSelect(q)`).
Add a test case in `desktop/src/components/MessageInput.test.tsx` verifying that when `value=""` and `quotes=[{...}]`, clicking Send calls `onSend("")`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/QuoteChips.test.tsx src/components/UserMessageQuotes.test.tsx src/components/MessageInput.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `QuoteChips.tsx`, `UserMessageQuotes.tsx`, and update `MessageInput.tsx`**

Implement both components with crisp visual hierarchy (quote bar icon, truncated preview, subtle comment badge/snippet, consistent `×` button matching `AttachmentChips.tsx`). Wire `quotes` into `MessageInput.tsx` so:
- `QuoteChips` renders alongside `AttachmentChips` in the composer top strip;
- `totalAttachmentCount = attachments.length + quotes.length` is passed to `sideInputPolicy` and used to enable sending when `text.trim() === "" && totalAttachmentCount > 0`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/QuoteChips.test.tsx src/components/UserMessageQuotes.test.tsx src/components/MessageInput.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/QuoteChips.tsx desktop/src/components/QuoteChips.test.tsx desktop/src/components/UserMessageQuotes.tsx desktop/src/components/UserMessageQuotes.test.tsx desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "feat(desktop): add QuoteChips, UserMessageQuotes, and MessageInput quote support"
```

---

### Task 7: `ChatView` non-intrusive highlight layer, selection popover, comment popover, and virtualized scroll-back

**Files:**
- Modify: `desktop/src/components/ChatView.tsx`
- Modify: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `captureSelectionQuote`, `resolveQuoteRange`, `computeRelativeRects`, `SelectionPopover`, `QuoteCommentPopover`, `UserMessageQuotes`
- Produces: `ChatView` optional props:
  - `enableTextSelection?: boolean` (true on main desktop ChatView, false on side ChatView / mobile)
  - `canAskSide?: boolean`
  - `pendingQuotes?: PendingQuote[]`
  - `activeQuoteId?: string | null`
  - `onAddQuote?: (quote: Omit<PendingQuote, "id" | "comment">) => void`
  - `onAskSideQuote?: (quote: PendingSideQuote) => void`
  - `onUpdateQuoteComment?: (id: string, comment: string | undefined) => void`
  - `onDeleteQuote?: (id: string) => void`
  - `onCloseQuoteComment?: () => void`
  - `quoteFocusRequest?: { seq: number; itemId: string; quote: Pick<PendingQuote, "text" | "prefix" | "suffix"> & { textOffset?: number }; mode: "edit" | "flash"; quoteId?: string } | null`

- [ ] **Step 1: Write failing tests in `ChatView.test.tsx`**

Add tests in `desktop/src/components/ChatView.test.tsx` covering:
1. `AgentMessage` and `UserMessage` text wrappers carry `data-quotable="true"`, while `ToolCallCard` and `ReasoningBlock` do NOT.
2. Rendering `Item::UserMessage` with `quotes` displays `UserMessageQuotes` above the message text.
3. Passing `pendingQuotes` + `activeQuoteId` renders highlight overlay elements (`data-testid="quote-highlight-rect"`) and opens `QuoteCommentPopover` with Save/Cancel/Delete wired to callbacks.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `ChatView.tsx` selection, overlay highlight, and scroll-back logic**

1. Add `data-quotable="true"` to the `AgentMessage` wrapper and `UserMessageText` wrapper inside `ChatItem`.
2. Render `<UserMessageQuotes quotes={item.quotes} onSelect={...} />` inside `userMessage` branch when `item.quotes?.length`.
3. Add `onMouseUp` handler on transcript scroller when `enableTextSelection` is true: call `captureSelectionQuote(window.getSelection(), scroller)` and show `SelectionPopover` anchored to `range.getBoundingClientRect()`. Hide on scroll delta > 24px, `Escape`, or outside click.
4. For mounted `[data-item-id]` elements that match any `pendingQuotes` or active `transientHighlight`, compute `resolveQuoteRange` + `computeRelativeRects` in a `useLayoutEffect` + `ResizeObserver` and render a `pointer-events-none` highlight overlay inside the transcript content layer (separate from ReactMarkdown children so DOM ownership never conflicts).
5. Handle `quoteFocusRequest`: if `[data-item-id="<itemId>"]` is mounted, scroll into view and compute anchor rect; if unmounted by `useTranscriptWindow`, call `windowApi.requestFocus(itemId)` and perform scroll + rect measurement once mounted. If `mode === "edit"`, anchor `QuoteCommentPopover` beside the highlight (or centered above composer with `sourceUnavailable={true}` if item does not exist). If `mode === "flash"`, set `transientHighlight` for 2000ms.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): add non-intrusive quote highlights, selection bubble, and scroll-back in ChatView"
```

---

### Task 8: Right-hand split `SideChatPanel`, `useComposerActions` / `App` / `MainLayout` wiring, and end-to-end verification

**Files:**
- Create: `desktop/src/components/SideChatPanel.tsx`
- Create: `desktop/src/components/SideChatPanel.test.tsx`
- Modify: `desktop/src/hooks/useComposerActions.ts` (manage `pendingQuotes`, append `{ type: "quote", ... }` blocks to `turn/start` `input`, optimistic clear + rollback on failure, allow quote-only send)
- Modify: `desktop/src/hooks/useComposerActions.test.tsx`
- Modify: `desktop/src/hooks/useDraftThreadLifecycle.ts` (reset `pendingQuotes[DRAFT_ATTACHMENT_KEY]` alongside `pending`)
- Modify: `desktop/src/App.tsx` (hold `pendingQuotes`, `activeQuoteId`, `quoteFocusRequest`, `pendingSideQuote`; wire quote add/edit/delete/focus and `askInSideChat` opening side session + collapsing `ThreadDetailPanel`)
- Modify: `desktop/src/components/MainLayout.tsx` (on desktop `!isMobile`, keep main `ChatView` + main `MessageInput` visible and render `<SideChatPanel />` in the right split slot mutually exclusive with `<ThreadDetailPanel />`; on mobile `isMobile`, preserve full-page `SideBackBar` swap)
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `SideChatPanel`, `formatSideQuoteMessage`, `ChatView` quote props, `MessageInput` quote props, `useSideSession`
- Produces: Complete end-to-end user experience for text selection quote attachments, optional editable comments, and right-hand split side chat on desktop.

- [ ] **Step 1: Write failing tests for `SideChatPanel` and `useComposerActions` quote sending/rollback**

Create `desktop/src/components/SideChatPanel.test.tsx`:
- Renders header with title, `/side` badge, and close button (`onClose`).
- Renders `pendingSideQuote` preview card above side composer with `×` dismiss button (`onClearQuote`).
- Submitting a question with `pendingSideQuote` calls `onSubmit(formatSideQuoteMessage(quote, question))` and clears the quote.
- Submitting with empty question when `pendingSideQuote` is present still submits the formatted quote.

Add tests in `desktop/src/hooks/useComposerActions.test.tsx`:
- Sending with `pendingQuotes` includes `{ type: "quote", id, itemId, text, comment, prefix, suffix }` in `turn/start` RPC `input` array.
- Sending with empty text and 1 `pendingQuote` succeeds.
- On `turn/start` rejection, `pendingQuotes` are restored to the thread.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SideChatPanel.test.tsx src/hooks/useComposerActions.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `SideChatPanel.tsx` and wire `useComposerActions`, `useDraftThreadLifecycle`, `App.tsx`, `MainLayout.tsx`**

1. Build `SideChatPanel.tsx` (`w-[400px] max-w-[45vw] shrink-0 border-l border-line flex flex-col bg-surface`):
   - Header: title (`chat.quote.sideTitle`), `/side` pill, close button calling `onClose`.
   - Body: `<ChatView items={sideItemsForChat(side.items)} ... />` with `enableTextSelection={false}`.
   - Footer: optional `pendingSideQuote` card (excerpt + `×` button) + side composer textarea/send/stop button auto-focused when `pendingSideQuote` changes or panel opens.
2. In `useComposerActions.ts`:
   - Accept `pendingQuotes` / `setPendingQuotes` in `ComposerActionsDeps`.
   - Append quote blocks to `input` in `sendInner`, clear optimistically on send, restore in `rollbackOptimistic`.
3. In `App.tsx`:
   - Wire `addPendingQuote` (deduping identical `(itemId, textOffset, text)` by activating existing quote), `updateQuoteComment`, `removePendingQuote`, `focusQuote`.
   - Wire `askInSideChat(quote)`: set `pendingSideQuote`, collapse `ThreadDetailPanel` (`closeSubagentPanel()`), call `sideSessionRef.current.open("")` if `active === null && phase === "idle"`.
   - When opening `ThreadDetailPanel` while side panel is open on desktop, call `sideSessionRef.current.closeSide("panel-switch")` first to keep right pane mutually exclusive.
4. In `MainLayout.tsx`:
   - Desktop (`!isMobile`): main session stays visible on the left; right split slot renders `SideChatPanel` when `sideSession.active !== null` (or `sideSession.phase === "opening"`), otherwise renders `ThreadDetailPanel` when `sess.panelOpen`.
   - Mobile (`isMobile`): keep existing `conversation.kind === "side"` full-page swap with `SideBackBar`.

- [ ] **Step 4: Run full frontend test suite, typecheck, and backend `just ci-fast`**

Run:
```bash
cd desktop && npx tsc --noEmit && npm test
cd ../yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: ALL PASS with zero warnings or errors.

- [ ] **Step 5: Visual verification via `ui-screenshot`**

Load the `ui-screenshot` skill and capture light + dark screenshots verifying the selection bubble, comment popover, quote attachment chips, and right-hand split `SideChatPanel` layout.

- [ ] **Step 6: Commit**

```bash
git add desktop/src
git commit -m "feat(desktop): add right-hand split SideChatPanel and wire quote attachments end-to-end"
```
