# 对话输入框行内链接（`@XXX` 原子引用）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在桌面端对话输入框支持“划选文本后通过 `Cmd+K` 或直接粘贴 URL 添加链接”，使选中内容变成原子高亮的 `@XXX`；发送后在聊天记录气泡中渲染为可点击的高亮 `@XXX`，而在发给模型的 prompt 中按位置重写为 `[@XXX](url)`。

**Architecture:** 复用 OpenAI `codex` 的 `TextElement + ByteRange + mention_codec` 思路，保持现有受控 `<textarea>` 不引入富文本框架：前端以纯函数引擎维护 UTF-16 区间与原子编辑，通过同步镜像层渲染 `@XXX` 高亮与 hover/click 命中；跨端协议使用 UTF-8 字节偏移的 `InlineLink`；服务端校验并保留 `display_text` + `links` 用于回显与持久化，同时在送入模型前按位置把区间重写为 Markdown 链接 `[@XXX](url)`。

**Tech Stack:** Rust (`yi-agent-app-server`, `ts-rs`, `serde`), TypeScript / React / Tailwind CSS (`desktop/src/`), Vitest + Testing Library, `@tauri-apps/plugin-opener`.

## Global Constraints

- 严格遵守仓库分支规范：在独立 worktree 新分支开发，禁止直接在 `main` 修改。
- URL 仅允许 `http://` 和 `https://` 协议；前后端均需校验，拒绝 `javascript:`、`data:`、`file:` 等危险协议。
- 跨端协议的 `InlineLink { start, end, url }` 统一使用 UTF-8 字节偏移；前端编辑态 `DraftInlineLink` 使用 UTF-16 code unit 偏移，在发送/渲染边界做双向转换。
- 服务端 `Item::UserMessage` 与 `Item::UserInterjection` 新增的 `links` 字段必须带 `#[serde(default, skip_serializing_if = "Vec::is_empty")]`，保证旧消息完全兼容。
- 镜像层中 `@XXX` 高亮 `<span>` 水平 padding 与 margin 必须为 `0`，确保与原生 `<textarea>` 光标与选区像素级对齐。
- 所有新增前端文案必须同步写入 `desktop/src/lib/i18n/messages/zh/` 与 `en/`。
- 提交前必须执行 `cargo fmt --all`、`just bindings-check`、`just ci`（在 `yi-agent-rs/` 下）与 `npm test` + `npm run build`（在 `desktop/` 下），并同步更新 `docs/project-management/`。

---

## 文件职责映射

### Rust 后端（`yi-agent-rs/crates/yi-agent-app-server/`）
- Create: `src/inline_links.rs` — `sanitize_links`、`rewrite_links_for_prompt`、URL 协议校验与 Markdown 转义纯函数及单测。
- Modify: `src/lib.rs` — 注册 `pub mod inline_links;`。
- Modify: `src/protocol.rs` — 新增 `InlineLink` 结构体（`ts-rs` 导出），为 `Item::UserMessage` 和 `Item::UserInterjection` 增加 `links: Vec<InlineLink>`。
- Modify: `src/attachments.rs` — 新增 `parse_input_with_links(params)`，从 `input` 数组的 `text` 块解析并拼接多段文本与平移后的 `links`。
- Modify: `src/session.rs` — 为 `TurnPrompt`、`InterjectionRequest` 增加 `links: Vec<InlineLink>`（以及 interjection 的 `display_text`）。
- Modify: `src/server/turn/mod.rs` — `prepare_turn_core` 解析 `links`、构造重写后的 `prompt`、在 `PreparedTurn` / `opening_user_item` 中透传 `links`。
- Modify: `src/server/turn/persist.rs` — `build_partial` 与 `persist_and_finish_turn` 透传 `links`。
- Modify: `src/server/driver/turn_driver.rs` — 透传 `links` 到 `build_partial` / `persist_and_finish_turn`，并在投递 interjection 时保留 `display_text` 与 `links`。
- Modify: `src/server/driver/launcher.rs` / `src/server/driver/lead_actions.rs` — 更新 `opening_user_item` 调用点（传 `Vec::new()`）。
- Modify: `src/rpc/turn.rs` — `turn/interject` 改用 `parse_input_with_links`，区分送模型的重写文本与用于气泡回显的 `display_text` + `links`。
- Modify: `src/translate.rs` — `UserInterjection` 携带 `links`。
- Generated: `desktop/src/lib/generated/InlineLink.ts`、`Item.ts`（由 `ts-rs` 测试重新生成）。

### 前端（`desktop/src/`）
- Create: `src/lib/inlineLinks.ts` — 纯函数引擎：UTF-16 ↔ UTF-8 偏移转换、URL 校验与规范化、粘贴/弹窗应用链接、原子光标/选区/删除、文本变更对账、Undo/Redo 历史栈。
- Create: `src/lib/inlineLinks.test.ts` — 纯函数引擎全量单测。
- Create: `src/components/LinkPopover.tsx` — 新增/编辑 `@XXX` 链接的轻量浮层组件（输入、校验、保存、打开、取消链接）。
- Create: `src/components/UserMessageText.tsx` — 聊天记录用户气泡内的文本与可点击 `@XXX` 链接渲染组件（兼容 `HighlightText` 搜索高亮）。
- Create: `src/components/UserMessageText.test.tsx` — 气泡渲染与点击打开测试。
- Modify: `src/lib/protocol.ts` — 导出 `InlineLink` 类型。
- Modify: `src/lib/threadStore.ts` — `ThreadView` 增加 `draftLinks: DraftInlineLink[]` 及 `setDraftState(id, draft, links)` / `setDraftLinks(id, links)`。
- Modify: `src/lib/session.ts` — `addUserMessage(text, attachments, links)` 携带乐观 `links`，并在 `userInterjection` 归一化为 `userMessage` 时保留 `links`。
- Modify: `src/components/MessageInput.tsx` — 接入 `draftLinks`、`onDraftLinksChange`、镜像高亮层、`onPaste` URL 拦截、`Cmd+K`、`LinkPopover`、原子键盘/选区/删除与 Undo/Redo。
- Modify: `src/hooks/useComposerActions.ts` — `send` 将当前会话 `draftLinks` 转 UTF-8 `links` 写入 `input` 文本块并传入 `addUserMessage`，成功后清空草稿与链接。
- Modify: `src/components/MainLayout.tsx` & `src/App.tsx` — 透传 `draftLinks` 与 `onDraftLinksChange`（含拖放路径插入时对账偏移）。
- Modify: `src/components/ChatView.tsx` — `case "userMessage"` 改用 `<UserMessageText />`。
- Modify: `src/lib/i18n/messages/zh/*.ts` & `en/*.ts` — 补齐浮层与提示文案。

---

### Task 1: Rust 后端 `InlineLink` 类型、校验与 Prompt 重写模块

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/inline_links.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:1452-1505`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/inline_links.rs`

**Interfaces:**
- Produces:
  - `pub struct InlineLink { pub start: usize, pub end: usize, pub url: String }` in `crate::protocol`
  - `pub fn is_allowed_link_url(url: &str) -> bool` in `crate::inline_links`
  - `pub fn sanitize_links(text: &str, links: &[InlineLink]) -> Vec<InlineLink>` in `crate::inline_links`
  - `pub fn rewrite_links_for_prompt(text: &str, links: &[InlineLink]) -> String` in `crate::inline_links`
  - `Item::UserMessage { id, text, attachments, images, links }` and `Item::UserInterjection { id, text, attachments, images, links }`

- [ ] **Step 1: 在 `protocol.rs` 定义 `InlineLink` 并扩展 `Item::UserMessage` / `Item::UserInterjection`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 中（`Item` 枚举之前）新增：
```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct InlineLink {
    #[ts(type = "number")]
    pub start: usize,
    #[ts(type = "number")]
    pub end: usize,
    pub url: String,
}
```
在 `Item::UserMessage` 与 `Item::UserInterjection` 中各新增字段：
```rust
#[serde(default, skip_serializing_if = "Vec::is_empty")]
links: Vec<InlineLink>,
```
并补齐仓内所有构造 `Item::UserMessage` / `Item::UserInterjection` 的匹配点（如 `protocol.rs` 测试、`opening_user_item`、`translate.rs`、`thread_store/tests.rs`）使其编译通过。

- [ ] **Step 2: 编写 `inline_links.rs` 的失败测试**

创建 `yi-agent-rs/crates/yi-agent-app-server/src/inline_links.rs`，并在 `lib.rs` 中导出 `pub mod inline_links;`。先写入以下测试（函数体先返回空/原文）：
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::InlineLink;

    #[test]
    fn sanitize_keeps_valid_utf8_links_and_drops_invalid_ones() {
        let text = "参考 @接口文档 和 @设计稿 😀";
        let api_start = text.find("@接口文档").unwrap();
        let api_end = api_start + "@接口文档".len();
        let design_start = text.find("@设计稿").unwrap();
        let design_end = design_start + "@设计稿".len();

        let raw = vec![
            InlineLink { start: api_start, end: api_end, url: "https://example.com/api".into() },
            // 非 char boundary
            InlineLink { start: api_start + 1, end: api_end, url: "https://bad.example".into() },
            // 危险协议
            InlineLink { start: design_start, end: design_end, url: "javascript:alert(1)".into() },
            // 合法第二条
            InlineLink { start: design_start, end: design_end, url: "http://example.com/design".into() },
            // 越界
            InlineLink { start: 0, end: 999, url: "https://oob.example".into() },
        ];
        let clean = sanitize_links(text, &raw);
        assert_eq!(clean.len(), 2);
        assert_eq!(clean[0].url, "https://example.com/api");
        assert_eq!(clean[1].url, "http://example.com/design");
    }

    #[test]
    fn rewrite_links_handles_duplicate_labels_and_markdown_escaping() {
        let text = "对比 @文档[1] 和 @文档[1]";
        let first = text.find("@文档[1]").unwrap();
        let len = "@文档[1]".len();
        let second = text.rfind("@文档[1]").unwrap();
        let links = vec![
            InlineLink { start: first, end: first + len, url: "https://a.example/x(1)".into() },
            InlineLink { start: second, end: second + len, url: "https://b.example/y".into() },
        ];
        let out = rewrite_links_for_prompt(text, &links);
        assert_eq!(
            out,
            r"对比 [@文档\[1\]](https://a.example/x(1%29) 和 [@文档\[1\]](https://b.example/y)"
        );
    }
}
```

- [ ] **Step 3: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server inline_links`
Expected: FAIL（断言未通过）。

- [ ] **Step 4: 实现 `is_allowed_link_url`、`sanitize_links` 与 `rewrite_links_for_prompt`**

在 `inline_links.rs` 中实现：
```rust
use crate::protocol::InlineLink;

pub fn is_allowed_link_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) {
        !rest.is_empty()
    } else {
        false
    }
}

pub fn sanitize_links(text: &str, links: &[InlineLink]) -> Vec<InlineLink> {
    let mut candidates: Vec<InlineLink> = links
        .iter()
        .filter_map(|link| {
            let url = link.url.trim();
            if link.start >= link.end
                || link.end > text.len()
                || !text.is_char_boundary(link.start)
                || !text.is_char_boundary(link.end)
                || !is_allowed_link_url(url)
            {
                return None;
            }
            Some(InlineLink {
                start: link.start,
                end: link.end,
                url: url.to_string(),
            })
        })
        .collect();
    candidates.sort_by_key(|l| (l.start, l.end));
    let mut out: Vec<InlineLink> = Vec::with_capacity(candidates.len());
    let mut prev_end = 0usize;
    for link in candidates {
        if link.start < prev_end {
            continue;
        }
        prev_end = link.end;
        out.push(link);
    }
    out
}

fn escape_md_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for ch in label.chars() {
        if matches!(ch, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn escape_md_url(url: &str) -> String {
    url.replace(')', "%29")
}

pub fn rewrite_links_for_prompt(text: &str, links: &[InlineLink]) -> String {
    let clean = sanitize_links(text, links);
    if clean.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + clean.len() * 32);
    let mut cursor = 0usize;
    for link in &clean {
        out.push_str(&text[cursor..link.start]);
        out.push('[');
        out.push_str(&escape_md_label(&text[link.start..link.end]));
        out.push_str("](");
        out.push_str(&escape_md_url(&link.url));
        out.push(')');
        cursor = link.end;
    }
    out.push_str(&text[cursor..]);
    out
}
```

- [ ] **Step 5: 运行测试并刷新 `ts-rs` 绑定**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server inline_links && just bindings-regen`（若无 `bindings-regen` 则跑 `cargo test -p yi-agent-app-server export_bindings` + `just bindings-check`）
Expected: PASS，且 `desktop/src/lib/generated/InlineLink.ts` 与 `Item.ts` 已更新。

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/inline_links.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/lib.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs \
        desktop/src/lib/generated/
git commit -m "feat(protocol): add InlineLink type and prompt link rewriter"
```

---

### Task 2: 服务端 `turn/start` 与 `turn/interject` 接入 `links` 解析、重写与持久化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs:143-169`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs` & `src/server/tests/turn.rs`

**Interfaces:**
- Consumes: `crate::protocol::InlineLink`, `crate::inline_links::{sanitize_links, rewrite_links_for_prompt}`
- Produces:
  - `pub fn parse_input_with_links(params: &serde_json::Value) -> (String, Vec<String>, Vec<InlineLink>)` in `crate::attachments`
  - `turn/start` 与 `turn/interject` 接受 `input[].links`，广播与持久化的 `UserMessage` / `UserInterjection` 携带 `display_text` + `links`，发给模型的 prompt 携带 `[@XXX](url)`。

- [ ] **Step 1: 为 `parse_input_with_links` 写失败测试**

在 `attachments.rs` 的 `mod tests` 中新增测试：验证多个 `text` 块拼接时后一块的 `links` 偏移会按前一块字节长度自动平移，并经过 `sanitize_links` 校验。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server parse_input_with_links`
Expected: FAIL（未定义函数）。

- [ ] **Step 3: 实现 `parse_input_with_links` 并串联 `turn/start`、`persist`、`turn/interject`**

1. 在 `attachments.rs` 实现 `parse_input_with_links`：遍历 `input` 数组，遇到 `type == "text"` 时记录当前 `base = text.len()`，追加 `t`，并反序列化可选 `links` 字段，将每条 `start`/`end` 加上 `base`；最后经 `crate::inline_links::sanitize_links(&text, &links)` 清洗。原 `parse_input` 可直接委托它丢弃第 3 个返回值。
2. 在 `server/turn/mod.rs` 的 `prepare_turn_core`：
   - 改调 `parse_input_with_links(params)` 得到 `(text, source_paths, links)`；
   - `let prompt_base = crate::inline_links::rewrite_links_for_prompt(&display_text, &links);`
   - `let prompt = crate::attachments::prompt_with_attachments(&prompt_base, &attachments);`
   - 在 `PreparedTurn`、`TurnPrompt`、`opening_user_item`、`PartialTurnInput`、`build_partial`、`persist_and_finish_turn` 中透传 `links`。
3. 在 `rpc/turn.rs` 的 `turn/interject`：
   - 改调 `parse_input_with_links(params)` 得到 `(display_text, _, links)`；
   - `prompt_text = crate::inline_links::rewrite_links_for_prompt(&display_text, &links)`；
   - `InterjectionRequest` 增加 `display_text: String` 与 `links: Vec<InlineLink>`（发给 `Agent::inbox` 用 `prompt_text`，而发给客户端的 `Item::UserInterjection` 和落盘使用 `display_text` + `links`；若 `AgentEvent::InterjectionAccepted` 只携带文本，则在 `turn_driver.rs` 按 `interjection_id` 或 FIFO 映射表还原对应的 `display_text` 与 `links` 后送入 `translate`）。
4. 在 `server/tests/turn.rs` 新增集成测试：
   - 发送带 `links` 的 `turn/start`，断言模拟 LLM 收到的 user message 包含 `[@接口文档](https://example.com/api)`，而通知与持久化 `Item::UserMessage` 的 `text` 仍为 `"看 @接口文档"` 且 `links` 完整保留。
   - 发送带 `links` 的 `turn/interject`，断言回显 `UserInterjection` 保留 `display_text` + `links`。

- [ ] **Step 4: 运行后端测试与绑定检查**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server && just bindings-check`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): parse, rewrite, and persist inline links in turns"
```

---

### Task 3: 前端行内链接纯函数引擎与 Undo/Redo（`inlineLinks.ts`）

**Files:**
- Create: `desktop/src/lib/inlineLinks.ts`
- Create: `desktop/src/lib/inlineLinks.test.ts`
- Modify: `desktop/src/lib/protocol.ts`（re-export `InlineLink`）

**Interfaces:**
- Consumes: `InlineLink` from `./generated/InlineLink`
- Produces (exported from `desktop/src/lib/inlineLinks.ts`):
  - `export interface DraftInlineLink { id: string; start: number; end: number; label: string; url: string }`
  - `export interface DraftSnapshot { text: string; links: DraftInlineLink[]; selectionStart: number; selectionEnd: number }`
  - `export function normalizeHttpUrl(raw: string, allowImplicitHttps?: boolean): string | null`
  - `export function utf16ToUtf8Offset(text: string, utf16Offset: number): number`
  - `export function utf8ToUtf16Offset(text: string, utf8Offset: number): number`
  - `export function draftLinksToWire(text: string, links: DraftInlineLink[]): InlineLink[]`
  - `export function wireLinksToUtf16(text: string, links: InlineLink[] | undefined): Array<{ start: number; end: number; url: string }>`
  - `export function applyLinkToSelection(text: string, links: DraftInlineLink[], selStart: number, selEnd: number, rawUrl: string): { text: string; links: DraftInlineLink[]; caret: number } | null`
  - `export function updateLinkUrl(links: DraftInlineLink[], id: string, rawUrl: string): DraftInlineLink[] | null`
  - `export function unlinkToken(text: string, links: DraftInlineLink[], id: string): { text: string; links: DraftInlineLink[]; caret: number } | null`
  - `export function normalizeSelectionForLinks(selStart: number, selEnd: number, links: DraftInlineLink[]): { start: number; end: number }`
  - `export function stepCursorLeft(caret: number, links: DraftInlineLink[]): number`
  - `export function stepCursorRight(caret: number, links: DraftInlineLink[]): number`
  - `export function deleteBackwardAtomic(text: string, links: DraftInlineLink[], selStart: number, selEnd: number): { text: string; links: DraftInlineLink[]; caret: number } | null`
  - `export function deleteForwardAtomic(text: string, links: DraftInlineLink[], selStart: number, selEnd: number): { text: string; links: DraftInlineLink[]; caret: number } | null`
  - `export function reconcileLinksAfterTextChange(prevText: string, nextText: string, prevLinks: DraftInlineLink[]): DraftInlineLink[]`
  - `export class DraftUndoStack`（上限 64 步，`push` / `undo` / `redo` / `reset`）

- [ ] **Step 1: 编写 `inlineLinks.test.ts` 失败测试**

覆盖以下全部场景：
1. `utf16ToUtf8Offset` 与 `utf8ToUtf16Offset` 在纯 ASCII、中文、Emoji（`😀` 占 2 UTF-16 code units / 4 UTF-8 bytes）混合文本中的互转往返一致。
2. `normalizeHttpUrl`：接受 `https://a.com/b`、`http://localhost:3000`；`allowImplicitHttps: true` 时将 `example.com/doc` 转为 `https://example.com/doc`；拒绝 `javascript:alert(1)`、`data:text/html,x`、`file:///etc/passwd`、含空白字符串。
3. `applyLinkToSelection`：
   - 选中 `"请看 接口文档 吧"` 中的 `"接口文档"` → `"请看 @接口文档 吧"`，区间指向 `"@接口文档"`，光标在 token 右侧；
   - 选中带首尾空白 `" 接口文档 "` → 空白留在 token 外；
   - 选中已有前导 `@` 的 `"@接口文档"` → 不变成 `"@@接口文档"`；
   - 选中纯空白或含换行符 → 返回 `null`；
   - 同一消息两次添加同名 `"文档"` 指向不同 URL → 各自独立保留。
4. `unlinkToken`：移除绑定并去掉前导 `@`，后续 token 偏移左移 1。
5. `stepCursorLeft` / `stepCursorRight` / `normalizeSelectionForLinks`：光标整块跳过 token，部分相交选区自动外扩包住整个 token。
6. `deleteBackwardAtomic` / `deleteForwardAtomic`：紧邻 token 边界按退格/删除整块移除 token 并平移后续链接；非边界位置返回 `null`（交给浏览器原生删除）。
7. `reconcileLinksAfterTextChange`：在 token 左侧插入/删除文本时平移其后 token；在 token 右侧编辑不影响左侧；若某 token 内部被破坏则安全丢弃该条而不影响其余 token。
8. `DraftUndoStack`：push → undo → redo 同步恢复 `text` 与 `links`，超过 64 步自动淘汰最早记录。

- [ ] **Step 2: 运行 Vitest 确认失败**

Run: `cd desktop && npx vitest run src/lib/inlineLinks.test.ts`
Expected: FAIL（模块不存在）。

- [ ] **Step 3: 实现 `desktop/src/lib/inlineLinks.ts` 并在 `protocol.ts` 导出 `InlineLink`**

按上述接口签名实现全部纯函数（`TextEncoder` / 逐码点累加计算 UTF-8 字节偏移，无需第三方依赖；`reconcileLinksAfterTextChange` 用最长公共前后缀计算变更区间与 `delta`，并校验保留项的 `nextText.slice(start, end) === "@" + label`）。

- [ ] **Step 4: 运行 Vitest 确认全部通过**

Run: `cd desktop && npx vitest run src/lib/inlineLinks.test.ts`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inlineLinks.ts desktop/src/lib/inlineLinks.test.ts desktop/src/lib/protocol.ts
git commit -m "feat(desktop): add inline link range engine and undo stack"
```

---

### Task 4: `ThreadStore`、`Session` 与发送链路透传 `links`

**Files:**
- Modify: `desktop/src/lib/threadStore.ts`
- Modify: `desktop/src/lib/session.ts:508-530`（及 `userInterjection` 归一化处）
- Modify: `desktop/src/hooks/useComposerActions.ts:521-720`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Test: `desktop/src/lib/threadStore.test.ts`, `desktop/src/lib/session.test.ts`

**Interfaces:**
- Consumes: `DraftInlineLink`, `draftLinksToWire`, `reconcileLinksAfterTextChange` from `../lib/inlineLinks`; `InlineLink` from `../lib/protocol`
- Produces:
  - `ThreadView.draftLinks: DraftInlineLink[]`
  - `ThreadStore.setDraftState(id: string, draft: string, links: DraftInlineLink[]): void`
  - `Session.addUserMessage(text: string, attachments?: Attachment[], links?: InlineLink[]): void`
  - `useComposerActions.send(text: string, threadIdOverride?: string, draftLinks?: DraftInlineLink[]): Promise<boolean>`

- [ ] **Step 1: 为 `ThreadStore` 与 `Session` 写失败测试**

1. 在 `threadStore.test.ts` 新增测试：`setDraftState` 按会话隔离 `draftLinks`；`setDraft(id, nextText)` 调用时自动通过 `reconcileLinksAfterTextChange` 平移/清洗 `draftLinks`，且置空 `draft` 时清空 `draftLinks`。
2. 在 `session.test.ts` 新增测试：`addUserMessage(text, [], links)` 生成带 `links` 的乐观 `userMessage`；服务端 `userInterjection` 携带 `links` 归一化为 `userMessage` 时保留 `links`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts src/lib/session.test.ts`
Expected: FAIL。

- [ ] **Step 3: 实现 `ThreadStore`、`Session`、`useComposerActions` 与 `App`/`MainLayout` 透传**

1. `threadStore.ts`：`ThreadView` 增加 `draftLinks: DraftInlineLink[]`（初始 `[]`）；新增 `setDraftState(id, draft, links)`；既有 `setDraft(id, draft)` 内部用 `reconcileLinksAfterTextChange(v.draft, draft, v.draftLinks)` 更新 `v.draftLinks`（这样所有既有调用点包括拖放路径插入、清空草稿都自动保持偏移一致）。
2. `session.ts`：`addUserMessage` 增加可选参数 `links: InlineLink[] = []`，非空时写入 `links` 字段；确保 `apply`/`upsertItems` 中 `userInterjection` → `userMessage` 归一化时透传 `item.links`。
3. `useComposerActions.ts`：`send` 从 `draftLinks ?? store.peek(id)?.draftLinks ?? []` 取出链接，经 `draftLinksToWire(text, links)` 转为 UTF-8 `wireLinks`：
   - 构造 `input` 的 text block：`wireLinks.length > 0 ? { type: "text", text, links: wireLinks } : { type: "text", text }`（`turn/start` 与 `turn/interject` 均适用）；
   - 调用 `session.addUserMessage(text, documents, wireLinks)`；
   - 发送成功清稿时同步清空 `draftLinks`（`store.setDraftState(id, "", [])`）。
4. `App.tsx` 与 `MainLayout.tsx`：将 `currentView.draftLinks` 和 `onDraftLinksChange`（调用 `store.setDraftState`）透传给 `MessageInput`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts src/lib/session.test.ts`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts \
        desktop/src/lib/session.ts desktop/src/lib/session.test.ts \
        desktop/src/hooks/useComposerActions.ts desktop/src/App.tsx desktop/src/components/MainLayout.tsx
git commit -m "feat(desktop): store draft inline links per thread and wire into send pipeline"
```

---

### Task 5: 浮层 `LinkPopover`、i18n 与 `MessageInput` 镜像层及原子交互

**Files:**
- Create: `desktop/src/components/LinkPopover.tsx`
- Modify: `desktop/src/components/MessageInput.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/composer.ts`（或现有输入框文案所在文件，实际路径以 `grep` 确认）
- Modify: `desktop/src/lib/i18n/messages/en/composer.ts`
- Test: `desktop/src/components/MessageInput.test.tsx`

**Interfaces:**
- Consumes: `desktop/src/lib/inlineLinks.ts` 全部编辑函数、`openExternalLink` (`../lib/platform`)、`openUrl` (`@tauri-apps/plugin-opener`)
- Produces:
  - `LinkPopover` 组件（props: `{ mode: "create" | "edit", initialUrl: string, label: string, onConfirm(url: string), onUnlink?: () => void, onOpen?: (url: string) => void, onCancel: () => void }`）
  - `MessageInput` 可选 props `draftLinks?: DraftInlineLink[]`、`onDraftStateChange?: (text: string, links: DraftInlineLink[], threadId?: string | null) => void`（缺省兼容全部既有调用点）。

- [ ] **Step 1: 在 `MessageInput.test.tsx` 编写失败测试**

新增测试套件 `describe("inline links", ...)`：
1. 划选 `"接口文档"` 后粘贴 `"https://example.com/api"` → 草稿变为 `"请看 @接口文档"`，`draftLinks` 含对应区间与 URL，镜像层渲染 `data-inline-link-id` 高亮 span。
2. 划选 `"接口文档"` 后按 `Cmd+K` → 弹出 `LinkPopover`，输入 `"example.com/doc"` 回车 → 自动补全为 `"https://example.com/doc"` 并变为 `@接口文档`；输入 `"javascript:alert(1)"` 时显示错误提示且不关闭浮层。
3. 光标在 `@接口文档` 右侧按 `Backspace` → 整块删除 `@接口文档` 并清空 `draftLinks`；按 `Cmd+Z` → 同步恢复 `"@接口文档"` 与其 `draftLinks`。
4. 光标在 `@接口文档` 边缘按 `Cmd+K` → 打开编辑态 `LinkPopover`，可修改 URL、可点「取消链接」还原为 `"接口文档"`。
5. IME 组合期间（`compositionstart` ~ `compositionend`）输入不破坏已有 `@XXX` 链接偏移。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 补齐中英文 i18n 文案并实现 `LinkPopover.tsx`**

1. 先 `grep` 定位 `MessageInput` 使用的 i18n 文件，在 `zh` 与 `en` 下添加 `composer.link.*` 文案（标题、placeholder、保存、取消、打开链接、取消链接、无效 URL 提示）。
2. 实现 `LinkPopover.tsx`：
   - 锚定在输入框上方（与 `SlashPopup` 同一视觉层级与边框 token）；
   - 输入框自动聚焦，按 `Enter` 校验 `normalizeHttpUrl(url, true)` 后调用 `onConfirm`，按 `Esc` 调用 `onCancel`；
   - 编辑模式下额外显示「打开链接」与「取消链接」按钮。

- [ ] **Step 4: 在 `MessageInput.tsx` 接入同步镜像层、粘贴拦截、`Cmd+K`、原子编辑与 Undo/Redo**

1. **镜像高亮层**：
   - 将 `<textarea>` 包装在 `relative` 容器中，底层放一个 `aria-hidden="true"` 的镜像 `<div>`，复用完全一致的排版 class（`font`、`text-sm`、`leading-*`、`px-*`、`py-*`、`whitespace-pre-wrap`、`break-words`）并通过 `onScroll` 同步 `scrollTop`。
   - 按 `draftLinks` 切片渲染普通文本与 `<span data-inline-link-id={link.id} className="rounded-sm bg-accent/15 text-accent">`。**严禁给 span 加水平 padding/margin**。
   - 当 `draftLinks.length > 0` 时，给 `<textarea>` 叠加 `text-transparent caret-ink`（保留原生光标与半透明 `selection:`）；无链接时保持原样。
2. **交互事件**：
   - `onPaste`：若 `selectionStart < selectionEnd` 且剪贴板纯文本为合法 `http(s)` URL，调 `applyLinkToSelection`，推入 `DraftUndoStack` 并更新文本、链接与光标。
   - `onKeyDown`：
     - `(e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k"`：阻止默认行为；有单行非空选区打开新增 `LinkPopover`，否则若光标在某 token 边界打开编辑 `LinkPopover`。
     - `(e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "z"`（含 Shift / `Ctrl+Y`）：当历史栈有记录时走 `DraftUndoStack` 同步恢复 `text` + `links` + 光标。
     - `Backspace` / `Delete`（非 IME）：先尝试 `deleteBackwardAtomic` / `deleteForwardAtomic`，命中则阻止默认并应用原子删除。
     - `ArrowLeft` / `ArrowRight`（非 IME，无 meta/alt）：调 `stepCursorLeft` / `stepCursorRight` 跳过 token 内部。
   - `onSelect`：非 IME 期间调用 `normalizeSelectionForLinks` 修正落入 token 内部的选区。
   - `onMouseMove` / `onClick`：通过镜像层 `[data-inline-link-id]` 的 `getClientRects()` 命中判断，hover 时展示轻量 URL tooltip，单击（无选区）命中时打开编辑态 `LinkPopover`。

- [ ] **Step 5: 运行 `MessageInput.test.tsx` 确认通过**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: PASS（含全部既有 62KB 测试零回归）。

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/LinkPopover.tsx desktop/src/components/MessageInput.tsx \
        desktop/src/components/MessageInput.test.tsx desktop/src/lib/i18n/
git commit -m "feat(desktop): add mirror-layer inline link editing and Cmd+K popover in MessageInput"
```

---

### Task 6: 聊天记录气泡渲染 `UserMessageText` 与端到端验证

**Files:**
- Create: `desktop/src/components/UserMessageText.tsx`
- Create: `desktop/src/components/UserMessageText.test.tsx`
- Modify: `desktop/src/components/ChatView.tsx:202-235`
- Modify: `docs/project-management/`（按项目进度维护规范登记完成项与计数）

**Interfaces:**
- Consumes: `wireLinksToUtf16` (`../lib/inlineLinks`), `HighlightText` (`./HighlightText`), `openExternalLink` (`../lib/platform`), `openUrl` (`@tauri-apps/plugin-opener`), `InlineLink` (`../lib/protocol`)
- Produces: `UserMessageText` component rendered in `ChatView` for `userMessage` items.

- [ ] **Step 1: 编写 `UserMessageText.test.tsx` 失败测试**

覆盖：
1. 无 `links` 时渲染普通文本（支持 `query` 搜索高亮）。
2. 带中文与 Emoji 的多条 `links` 时，精准切分并渲染为 `<a data-testid="user-inline-link" href="..." title="...">@XXX</a>`。
3. 点击链接阻止默认行为并调用 `openExternalLink`（桌面端调 `openUrl`）。
4. 搜索 `query` 命中链接内部文字时仍展示 `<mark>` 高亮。
5. 传入越界或重叠的非法 `links` 时安全降级，不抛出异常。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/UserMessageText.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 实现 `UserMessageText.tsx` 并接入 `ChatView.tsx`**

1. `UserMessageText.tsx`：将 `wireLinksToUtf16(text, links)` 的有序区间切分文本，普通段用 `<HighlightText>`，链接段用 `<a href={seg.url} title={seg.url} data-testid="user-inline-link" className="rounded bg-white/20 px-1 underline decoration-white/60 hover:bg-white/30" onClick={...}><HighlightText text={seg.text} query={query} /></a>`。
2. `ChatView.tsx`：在 `case "userMessage"` 中将 `<HighlightText text={item.text} query={query} />` 替换为 `<UserMessageText text={item.text} links={item.links} query={query} />`。

- [ ] **Step 4: 运行前端全量测试、构建与视觉截图核验**

Run: `cd desktop && npm test && npm run build`
并用 `ui-screenshot` skill 截取含 `@XXX` 高亮的输入框与用户气泡，确认光标/底纹对齐以及蓝色气泡内的可读性与对比度。

- [ ] **Step 5: 更新 `docs/project-management/` 并运行后端全量门禁**

1. 按 `CLAUDE.md` 要求更新 `docs/project-management/` 对应模块与 `README.md` 计数。
2. Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 24 项门禁全绿。

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/UserMessageText.tsx desktop/src/components/UserMessageText.test.tsx \
        desktop/src/components/ChatView.tsx docs/project-management/
git commit -m "feat(desktop): render clickable @XXX inline links in user message bubbles"
```
