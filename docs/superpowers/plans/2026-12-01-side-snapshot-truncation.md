# Side 快照保留工具中间态与友好空历史提示 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 `/side` 快照只截掉当前未完成的在途工具调用、保留此前所有已完成对话与工具结果（含首轮消息），并用桥接助手消息维持角色交替，同时统一空历史的用户友好错误提示。

**Architecture:** 在 `yi-agent-core::side_context::snapshot_for_side` 中移除会回溯删掉已完成工具往返与末尾用户消息的 `trim_to_clean_assistant_tail`，改为在截断后若末尾是 `Role::User` 或 `Role::Tool` 时向旁支副本追加一条纯文本 `Role::Assistant` 桥接消息（`SIDE_SNAPSHOT_HANDOFF`）。在 `yi-agent-runtime::side_conversation` 导出唯一常量 `PARENT_NOT_STARTED_MESSAGE`，供 runtime 与 app-server 的所有空历史 `ParentNotStarted` 路径复用。

**Tech Stack:** Rust workspace (`yi-agent-core`, `yi-agent-runtime`, `yi-agent-app-server`), `cargo nextest`, `just ci`

## Global Constraints

- 不新增任何 crate 依赖，不改动 `rust-version`。
- 保持 `SideErrorReason::ParentNotStarted` 的 wire string `"parent_not_started"` 与 RPC error code `-32032` 不变。
- 不修改主会话 `Session`（只读克隆后在旁支副本上脱敏与桥接）。
- 空历史统一用户可见文案必须逐字一致：`当前对话还没有内容，请先发送一条消息后再使用旁支`。
- 冷读磁盘失败、配置解析失败、provider 构建失败等其他异常分支保留各自诊断文案，不替换为上述空历史提示。
- 提交前在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿。
- 同步更新 `docs/project-management/yi-agent-core.md`、`docs/project-management/yi-agent-runtime.md`（若条目数变化则同步 `docs/project-management/README.md`）。

---

### Task 1: `yi-agent-core` 快照保留已完成工具往返与首轮用户消息并补桥接尾

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/side_context.rs:1-202,265-366,570-707`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs` (如需要导出 `SIDE_SNAPSHOT_HANDOFF`)

**Interfaces:**
- Consumes: `crate::agent::{Session, forkable_messages}`、`crate::message::{ContentBlock, Message, Role}`
- Produces:
  - `pub const SIDE_SNAPSHOT_HANDOFF: &str = "已同步主对话截至此刻的上下文，请提出你的旁问。";`（导出于 `yi_agent_core::side_context` 及 `yi_agent_core` crate root）
  - `pub fn snapshot_for_side(session: &Session) -> Result<SideContextSnapshot, SideContextError>`（保留 `forkable_messages` 全部前缀；末尾为 `Role::User | Role::Tool` 时追加 `Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])`；仅在 `forkable_messages` 为空时返回 `Err(SideContextError::EmptyHistory)`）

- [ ] **Step 1: 编写/更新失败测试覆盖工具中间态与首轮消息**

在 `yi-agent-rs/crates/yi-agent-core/src/side_context.rs` 的 `mod tests` 中：
1. 替换旧测试 `side_snapshot_rejects_in_flight_tool_call_only_history` 为 `side_snapshot_truncates_in_flight_tool_call_and_keeps_first_user`：

```rust
    /// When the parent is running its very first tool call, `forkable_messages`
    /// drops only that unpaired `tool_use`. The user prompt survives and a
    /// handoff assistant message is appended so the first side question keeps
    /// strict role alternation.
    #[test]
    fn side_snapshot_truncates_in_flight_tool_call_and_keeps_first_user() {
        let parent = vec![
            Message::user("检查文件"),
            Message::assistant(vec![tool_use("t1")]),
        ];
        let session = Session::from_messages(parent.clone());
        let before = serde_json::to_vec(&parent).unwrap();

        let side = snapshot_for_side(&session).expect("first user prompt must survive");

        assert_eq!(side.messages.len(), 2);
        assert_eq!(side.messages[0], parent[0]);
        assert_eq!(
            side.messages[1],
            Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
        // The parent is untouched: same messages, same serialized bytes.
        assert_eq!(session.messages(), parent.as_slice());
        assert_eq!(serde_json::to_vec(&parent).unwrap(), before);
    }
```

2. 替换旧测试 `snapshot_drops_trailing_tool_round_trip` 与 `snapshot_tool_only_history_is_empty`，改为验证“多轮工具中途只截断当前在途工具、保留之前已完成工具结果”以及“首轮仅 `user` 放行”：

```rust
    /// Mid-turn during a second tool call: the in-flight `t2` is dropped by
    /// `forkable_messages`, the completed `t1` round-trip stays intact, and a
    /// handoff assistant message closes the tail so the side question alternates.
    #[test]
    fn snapshot_keeps_completed_tool_round_trips_before_in_flight_call() {
        let parent = vec![
            Message::user("read the file"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![tool_result("t1")]),
            Message::assistant(vec![tool_use("t2")]),
        ];

        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        assert_eq!(side.messages.len(), 4);
        assert_eq!(&side.messages[..3], &parent[..3]);
        assert_eq!(
            side.messages[3],
            Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
    }

    /// A completed tool round-trip at the tail (model thinking on the tool
    /// result) is kept verbatim and followed by the handoff assistant message.
    #[test]
    fn snapshot_keeps_trailing_completed_tool_round_trip_with_handoff() {
        let parent = vec![
            Message::user("now check it"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![tool_result("t1")]),
        ];

        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        assert_eq!(side.messages.len(), 4);
        assert_eq!(&side.messages[..3], &parent[..3]);
        assert_eq!(
            side.messages[3],
            Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
    }
```

3. 更新依赖旧裁剪行为的既有测试：
   - `side_snapshot_keeps_paired_prefix_and_drops_trailing_user` -> 改名为 `side_snapshot_keeps_paired_prefix_and_trailing_user_with_handoff`，断言保留全部 `parent` 消息并在末尾追加 `SIDE_SNAPSHOT_HANDOFF`。
   - `side_snapshot_preserves_thinking_credentials_verbatim` -> 断言 `thinking` 逐字保留、末尾 `"继续"` 保留并追加 `SIDE_SNAPSHOT_HANDOFF`。
   - `snapshot_does_not_end_with_user_boundary_or_trailing_unanswered_user` -> 断言末尾不是 `Role::User` 且保留了 `"in-flight parent question"` + `SIDE_SNAPSHOT_HANDOFF`。
   - `snapshot_alternation_survives_anthropic_mapping` -> 补充 3 种新形状：首轮仅 `user`、`[user, in-flight tool_use]`、连续多轮工具中途 `[user, tool_use(t1), tool_result(t1), tool_use(t2)]`，全部验证追加 `Message::user("side question")` 后 `wire_role` 无相邻重复。

- [ ] **Step 2: 运行测试确认 RED**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(side_)'`
Expected: FAIL（`SIDE_SNAPSHOT_HANDOFF` 未定义，且旧 `trim_to_clean_assistant_tail` 会截掉工具往返和末尾用户消息）。

- [ ] **Step 3: 实现 `SIDE_SNAPSHOT_HANDOFF` 与 `snapshot_for_side` 桥接逻辑**

在 `yi-agent-rs/crates/yi-agent-core/src/side_context.rs`：

1. 添加常量：

```rust
/// Minimal assistant bridge appended to the side snapshot copy whenever the
/// forkable parent history ends on a `Role::User` or `Role::Tool` message.
///
/// Both roles serialize as `"user"` on the Anthropic wire, so without an
/// assistant bridge the first `Role::User` side question would create two
/// consecutive `"user"` turns and be rejected. This message lives only inside
/// the side's private `Session`: it never touches the parent session and never
/// renders as a UI bubble.
pub const SIDE_SNAPSHOT_HANDOFF: &str = "已同步主对话截至此刻的上下文，请提出你的旁问。";
```

2. 在 `snapshot_for_side` 中移除 `trim_to_clean_assistant_tail(&mut messages)` 调用与二次空检查，改为：

```rust
pub fn snapshot_for_side(session: &Session) -> Result<SideContextSnapshot, SideContextError> {
    let mut messages = forkable_messages(session);
    if messages.is_empty() {
        return Err(SideContextError::EmptyHistory);
    }
    // Sanitize only the copy: the parent's own session is never rewritten.
    for message in &mut messages {
        sanitize_side_blocks(&mut message.content);
    }
    if matches!(
        messages.last().map(|m| m.role),
        Some(Role::User | Role::Tool)
    ) {
        messages.push(Message::assistant(vec![ContentBlock::Text(
            SIDE_SNAPSHOT_HANDOFF.to_owned(),
        )]));
    }
    Ok(SideContextSnapshot { messages })
}
```

3. 删除不再使用的私有函数 `trim_to_clean_assistant_tail` 与 `has_tool_use`（检查测试里若有调用 `has_tool_use` 则一并改为内联检查或保留在 `#[cfg(test)]` 模块内，避免 dead_code 警告）。
4. 在 `yi-agent-rs/crates/yi-agent-core/src/lib.rs` 中将 `SIDE_SNAPSHOT_HANDOFF` 加入 `pub use side_context::{...};`。

- [ ] **Step 4: 运行测试确认 GREEN**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(side)'`
Expected: PASS，全部 `yi-agent-core` 旁支测试通过，无编译/clippy 警告。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/side_context.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "fix(core): keep completed tool history in side snapshots with assistant handoff"
```

---

### Task 2: 统一 `yi-agent-runtime` 与 `yi-agent-app-server` 的友好空历史提示并补充集成回归测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/source.rs:175-190,368-380`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner.rs:258-296`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/tests.rs:121-139`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs:200-212`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source/tests.rs:198-214`

**Interfaces:**
- Consumes: `yi_agent_core::snapshot_for_side`、`yi_agent_core::SIDE_SNAPSHOT_HANDOFF`
- Produces:
  - `pub const PARENT_NOT_STARTED_MESSAGE: &str = "当前对话还没有内容，请先发送一条消息后再使用旁支";`（定义并导出于 `yi_agent_runtime::side_conversation`）

- [ ] **Step 1: 编写失败测试断言友好文案与工具中途打开旁支**

1. 在 `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/source.rs` 的 `side_source_snapshot_reports_the_missing_history_as_parent_not_started` 中增加文案断言：

```rust
        assert_eq!(error.message, super::PARENT_NOT_STARTED_MESSAGE);
```

2. 在 `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/tests.rs` 的 `side_with_empty_history_never_calls_the_provider` 中增加文案断言，并新增测试 `side_opens_mid_tool_call_and_inherits_completed_tool_result`：

```rust
#[tokio::test]
async fn side_opens_mid_tool_call_and_inherits_completed_tool_result() {
    let provider = Arc::new(CapturingProvider::new("旁支回答"));
    let mut source = super::test_support::source_with_empty_history();
    source.provider = provider.clone();
    source.session.lock().unwrap().replace_messages(vec![
        yi_agent_core::Message::user("帮我查一下配置"),
        yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::ToolUse {
            id: "t1".into(),
            name: "read".into(),
            input: serde_json::json!({ "path": "Cargo.toml" }),
        }]),
        yi_agent_core::Message::tool_results(vec![yi_agent_core::ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: vec![yi_agent_core::ContentBlock::Text("version = 1".into())],
            is_error: false,
        }]),
        // In-flight second tool call with no result yet.
        yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::ToolUse {
            id: "t2".into(),
            name: "read".into(),
            input: serde_json::json!({ "path": "README.md" }),
        }]),
    ]);

    let publisher = SideSourcePublisher::new(source);
    let captured = publisher.snapshot().await.expect("mid-tool snapshot must succeed");
    let runner = SideConversationRunner::new("s-mid-tool".into(), captured)
        .expect("runner must accept mid-tool snapshot");

    let snap = runner.session_snapshot();
    assert_eq!(snap.len(), 4);
    assert_eq!(snap[2].role, yi_agent_core::Role::Tool);
    assert_eq!(
        snap[3],
        yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
            yi_agent_core::SIDE_SNAPSHOT_HANDOFF.into()
        )])
    );
}
```

3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source/tests.rs` 的 `side_open_cold_parent_fails_on_an_empty_history` 中增加文案断言：

```rust
    assert_eq!(
        error.message,
        yi_agent_runtime::side_conversation::PARENT_NOT_STARTED_MESSAGE
    );
```

- [ ] **Step 2: 运行测试确认 RED**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -p yi-agent-app-server -E 'test(side_)'`
Expected: FAIL（`PARENT_NOT_STARTED_MESSAGE` 尚未定义）。

- [ ] **Step 3: 定义常量并替换全部空历史错误文案**

1. 在 `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation.rs` 添加并导出：

```rust
/// User-facing error message returned when a side conversation is requested on
/// a parent thread that has no inheritable messages yet (brand-new or cleared).
pub const PARENT_NOT_STARTED_MESSAGE: &str =
    "当前对话还没有内容，请先发送一条消息后再使用旁支";
```

2. 在以下三处（共四条语句）替换为 `PARENT_NOT_STARTED_MESSAGE`：
   - `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/source.rs`：`SideSourcePublisher::snapshot_with` 中 `messages.is_empty()` 返回 `SideError::new(SideErrorReason::ParentNotStarted, super::PARENT_NOT_STARTED_MESSAGE)`。
   - `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner.rs`：`SideConversationRunner::new` 中两处返回 `SideError::new(SideErrorReason::ParentNotStarted, super::PARENT_NOT_STARTED_MESSAGE)`，同时更新该处注释以反映新桥接行为。
   - `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs`：`cold_source_from_loaded` 中 `loaded.messages.is_empty()` 返回 `SideError::new(SideErrorReason::ParentNotStarted, yi_agent_runtime::side_conversation::PARENT_NOT_STARTED_MESSAGE)`。

3. 检查全仓是否残留旧文案 `"父会话还没有可继承的安全历史"` 或 `"父会话还没有可继承的历史"`（代码与注释同步核对）。

- [ ] **Step 4: 运行测试确认 GREEN**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -p yi-agent-app-server -E 'test(side)'`
Expected: PASS，全部测试通过。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/side_conversation.rs \
        yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/source.rs \
        yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner.rs \
        yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/tests.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source/tests.rs
git commit -m "fix(side): unify friendly empty-history message and test mid-tool side open"
```

---

### Task 3: 更新项目进度文档与全量 CI 验证

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/yi-agent-runtime.md`
- Modify: `docs/project-management/README.md`（若新增了条目则同步完成/总计计数）

**Interfaces:**
- Consumes: Task 1 与 Task 2 的实现与测试通过结果
- Produces: 同步后的进度文档与全绿的 `just ci` 验证记录

- [ ] **Step 1: 更新项目进度文档**

1. 在 `docs/project-management/yi-agent-core.md` 记录旁支快照保留已完成工具往返与首轮消息并补 `SIDE_SNAPSHOT_HANDOFF` 的变更及代码位置/测试判据。
2. 在 `docs/project-management/yi-agent-runtime.md` 记录空历史统一友好提示 `PARENT_NOT_STARTED_MESSAGE` 与工具中途打开旁支的回归验证。
3. 若任一模块文件新增了 `- [x]` 条目，同步更新 `docs/project-management/README.md` 对应模块的「完成 / 总计」数字。

- [ ] **Step 2: 格式化与全量 CI 验证**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 24 项门禁全绿，exit 0。

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/yi-agent-core.md \
        docs/project-management/yi-agent-runtime.md \
        docs/project-management/README.md
git commit -m "docs: record side snapshot mid-tool preservation and friendly empty-history message"
```
