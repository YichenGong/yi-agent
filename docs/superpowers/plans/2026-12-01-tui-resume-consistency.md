# TUI 历史会话 resume 一致性修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 TUI 历史会话在 `resume` / `fork` 恢复后与上次退出时内容和状态不一致的 5 类问题：消除 `TurnLog::finish` 按 `messages.len()` 误截断 `items`、补齐 `promote_pending()`、统一 `--last`/`threads` 排序键并写入 `last_input_at`、持久化并恢复会话级 `/model`、`/effort` 与状态栏 token、对齐 `tui/replay.rs` 的中途追加与工具调用 ID 形态。

**Architecture:** 所有改动收敛在 `yi-agent` crate 内，复用 `yi-agent-app-server::thread_store::ThreadStore` 既有持久化能力（`promote_partial`、`mark_input`、`set_model`、`set_reasoning_effort`、`ThreadMeta::sort_key`），不改 SQLite schema 与 RPC 协议。`TurnLog::finish` 改为与 `app-server` 的 `persist_and_finish_turn` 同口径全量落盘 `UserMessage + self.items`；`ResumeSeed` 与 `TuiSessionSeed` 分别把会话元信息与用量桥接到 `run_agent_with_seed`、`LiveRebuild` 与 `SessionUi`；`StatusBarState::seed_tokens` 提供无插值动画的静态初始化。

**Tech Stack:** Rust workspace (`yi-agent`), `cargo nextest`, `just ci`

## Global Constraints

- 仅修改 `yi-agent` crate 与项目进度文档，不改动 `yi-agent-app-server` / `yi-agent-core` / `yi-agent-runtime` 存储 schema 或公共协议。
- 不新增任何 crate 依赖，不改动 `rust-version`。
- `TurnLog::finish` 不再使用 `messages.len() - base_len` 裁剪 `items`；同时不改动 `yi-agent-core::agent::safe_cancel_truncate_len` 与 `forkable_messages` 的消息合法性裁剪。
- 恢复会话级 `reasoning_effort` 时，必须保持 `LiveRebuild::entry_effort` 为条目默认值、将历史覆盖写入 `LiveRebuild::session_effort_override`，确保后续 `/effort default` 能正确回落条目默认。
- 命令行显式 `--model` 或 `config.model_injected == true` 时，优先于历史 `meta.model_ref`；历史 `meta.model_ref` 已不在 `models.json` 清单中时，静默降级到默认配置并记录提示，不阻断恢复。
- 不恢复 `CostTracker` 的按模型累计美元数（`UsageTotals` 未按模型分桶），仅恢复 `StatusBarState` 的最近请求 prompt/output token。
- 提交前在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿。
- 同步更新 `docs/project-management/yi-agent-tui.md`（若条目数有变同步 `docs/project-management/README.md`）。

---

### Task 1: `TurnLog::finish` 移除按 `messages.len()` 裁剪（P0）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/turn_log.rs:1-226`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:2260-2326,3590-3710`

**Interfaces:**
- Consumes: `yi_agent_app_server::protocol::{Item, Notification}`、`yi_agent_app_server::translate::Translator`
- Produces:
  - `pub fn finish(&self, prompt: &str, has_store: bool) -> Option<(Vec<Item>, Option<TurnUsage>, Option<TurnUsage>)>`（移除 `messages` 与 `base_len` 参数，始终落盘 `UserMessage + self.items`）

- [ ] **Step 1: 编写/更新失败测试覆盖思考块、多工具调用与 auto-compact 场景**

在 `yi-agent-rs/crates/yi-agent/src/turn_log.rs` 的 `mod tests` 中：
1. 更新现有测试中对 `log.finish(...)` 的调用签名（移除 `&messages, base_len`）。
2. 删除固化错误裁剪假设的旧测试 `finish_trims_to_the_net_growth_when_a_turn_is_rolled_back`，替换为以下 3 个测试：

```rust
    #[test]
    fn finish_keeps_thinking_and_final_answer_without_message_count_trimming() {
        let mut log = log_with_translator();
        log.begin_turn();
        log.feed(yi_agent_core::AgentEvent::ReasoningDelta("先想一步".into()));
        log.feed(yi_agent_core::AgentEvent::AssistantText("最终回答".into()));
        log.feed(yi_agent_core::AgentEvent::Done {
            reason: yi_agent_core::DoneReason::EndTurn,
        });

        let (items, _, _) = log.finish("问题", true).expect("有 store 必须落盘");
        assert_eq!(items.len(), 3, "UserMessage + Thinking + AgentMessage 必须全部保留");
        assert!(matches!(&items[0], Item::UserMessage { text, .. } if text == "问题"));
        assert!(matches!(&items[1], Item::Thinking { text, .. } if text == "先想一步"));
        assert!(matches!(&items[2], Item::AgentMessage { text, .. } if text == "最终回答"));
    }

    #[test]
    fn finish_keeps_all_tool_calls_and_answer_in_multi_tool_turn() {
        let mut log = log_with_translator();
        log.begin_turn();
        for idx in 1..=3 {
            let call_id = format!("call-{idx}");
            log.feed(yi_agent_core::AgentEvent::ToolCall {
                id: call_id.clone(),
                name: "read".into(),
                input: serde_json::json!({"path": format!("f{idx}.rs")}),
            });
            log.feed(yi_agent_core::AgentEvent::ToolResult {
                id: call_id,
                result: yi_agent_core::ToolResult {
                    content: vec![yi_agent_core::ContentBlock::Text(format!("ok-{idx}"))],
                    is_error: false,
                },
            });
        }
        log.feed(yi_agent_core::AgentEvent::AssistantText("汇总完成".into()));
        log.feed(yi_agent_core::AgentEvent::Done {
            reason: yi_agent_core::DoneReason::EndTurn,
        });

        let (items, _, _) = log.finish("读三个文件", true).unwrap();
        // 1 UserMessage + 3 ToolCall + 1 AgentMessage = 5
        assert_eq!(items.len(), 5);
        assert!(matches!(&items[4], Item::AgentMessage { text, .. } if text == "汇总完成"));
    }

    #[test]
    fn finish_keeps_closed_items_on_cancelled_turn() {
        let mut log = log_with_translator();
        log.begin_turn();
        log.feed(yi_agent_core::AgentEvent::AssistantText("已输出一半".into()));
        log.feed(yi_agent_core::AgentEvent::ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "sleep 10"}),
        });
        log.feed(yi_agent_core::AgentEvent::Cancelled);

        let (items, _, _) = log.finish("跑命令", true).unwrap();
        assert_eq!(items.len(), 3, "UserMessage + AgentMessage + 已关闭的 ToolCall");
        assert!(matches!(&items[1], Item::AgentMessage { text, .. } if text == "已输出一半"));
        assert!(matches!(
            &items[2],
            Item::ToolCall {
                status: yi_agent_app_server::protocol::ToolStatus::Failed,
                ..
            }
        ));
    }
```

- [ ] **Step 2: 运行单测确认编译失败（签名尚未修改）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(turn_log::tests)'`
Expected: FAIL（`finish` 参数数量不匹配）。

- [ ] **Step 3: 更新 `TurnLog::finish` 与 `main.rs` 调用点**

1. 在 `yi-agent-rs/crates/yi-agent/src/turn_log.rs`：
   - 更新文件头注释第 3 条：说明 `items` 直接保留本轮 `Translator` 产出的全部已完成条目（与 `app-server` `persist_and_finish_turn` 同口径），不再用 `messages.len()` 裁剪。
   - 更新 `TurnLog::finish`：
     ```rust
     pub fn finish(
         &self,
         prompt: &str,
         has_store: bool,
     ) -> Option<(Vec<Item>, Option<TurnUsage>, Option<TurnUsage>)> {
         if !has_store {
             return None;
         }

         // 用户消息自己补：translator 不产出它。
         let mut items: Vec<Item> = Vec::with_capacity(self.items.len() + 1);
         items.push(Item::UserMessage {
             id: format!("user-{}", uuid::Uuid::new_v4()),
             text: prompt.to_string(),
             attachments: Vec::new(),
             images: Vec::new(),
         });
         items.extend(self.items.iter().cloned());

         Some((items, self.usage.clone(), self.usage_total.clone()))
     }
     ```
2. 在 `yi-agent-rs/crates/yi-agent/src/main.rs`：
   - 删除 headless 路径（`main.rs:2260-2266`）和 TUI driver 路径（`main.rs:3590-3596`）不再使用的 `base_len` 局部变量。
   - 两处 `turn_log.finish(&prompt_for_log, &messages, base_len, true)` 改为 `turn_log.finish(&prompt_for_log, true)`。
   - 同步更新 `main.rs:3644-3646` 与 `main.rs:3690-3692` 注释，去掉“会被裁剪截短 / 由 net 决定”的过时表述。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(turn_log::tests) | test(session_store::tests)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/turn_log.rs yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(tui): persist all completed turn items without message-count trimming"
```

---

### Task 2: `run_resume` / `run_fork` 补齐 `promote_pending()`（P1）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:1550-1615`
- Modify: `yi-agent-rs/crates/yi-agent/src/session_store.rs`（新增测试验证 partial 升格）

**Interfaces:**
- Consumes: `TuiSessionStore::promote_pending(&self) -> std::io::Result<bool>`（已有方法，`session_store.rs:270`）
- Produces: 辅助函数 `open_resumed_session(workdir: &Path, thread_id: &str) -> Result<TuiSessionStore>`（封装 `open` + `promote_pending()` 降级日志），供 `run_resume` 与 `run_fork` 共同调用，避免两处重复漏调。

- [ ] **Step 1: 编写失败测试验证打开含 partial 会话时自动升格**

在 `yi-agent-rs/crates/yi-agent/src/session_store.rs` 的 `mod tests` 中新增测试（或在 `main.rs` 的 `mod tests` 中测试 `open_resumed_session`）：

```rust
    #[test]
    fn open_resumed_session_promotes_pending_partial_before_loading_seed() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::session_store::TuiSessionStore::create_new(
            dir.path(),
            "m",
            yi_agent_app_server::thread_store::ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        let id = store.thread_id().to_string();
        drop(store);

        // 模拟崩溃残留的 .partial.json
        let raw_store = yi_agent_app_server::thread_store::ThreadStore::new(dir.path());
        raw_store
            .write_partial(
                &id,
                &yi_agent_app_server::thread_store::TurnLine::Turn {
                    items: vec![yi_agent_app_server::protocol::Item::UserMessage {
                        id: "u-partial".into(),
                        text: "crash prompt".into(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                    }],
                    usage: None,
                    usage_total: None,
                    messages: vec![yi_agent_core::Message::user("crash prompt")],
                },
            )
            .unwrap();

        let reopened = open_resumed_session(dir.path(), &id).unwrap();
        let loaded = reopened.load_for_replay().unwrap();
        assert!(!loaded.pending_turn, "升格后不应再停留在 pending_turn");
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.messages.len(), 1);
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(open_resumed_session_promotes_pending_partial_before_loading_seed)'`
Expected: FAIL（`open_resumed_session` 尚未定义）。

- [ ] **Step 3: 实现 `open_resumed_session` 并在 `run_resume` / `run_fork` 调用**

在 `yi-agent-rs/crates/yi-agent/src/main.rs` 中：

```rust
/// 打开要恢复/分叉的会话并立即升格崩溃残留的 partial checkpoint。
///
/// 顺序固定（先 `promote_pending`，再由调用方 `load_seed`），与 `run_headless`
/// 同口径：升格失败只记诊断不阻断，因为 `load()` 本身也会合流 partial。
fn open_resumed_session(
    workdir: &std::path::Path,
    thread_id: &str,
) -> Result<crate::session_store::TuiSessionStore> {
    let session = crate::session_store::TuiSessionStore::open(workdir, thread_id)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if let Err(e) = session.promote_pending() {
        eprintln!("[yi-agent] 未能升格未收尾的轮次: {e}");
    }
    Ok(session)
}
```

将 `run_resume`（`main.rs:1554-1555`）与 `run_fork`（`main.rs:1602-1603`）中的 `TuiSessionStore::open(...)` 替换为 `open_resumed_session(&workdir, ...)?`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(open_resumed_session_promotes_pending_partial_before_loading_seed)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(tui): promote pending partial checkpoints on resume and fork"
```

---

### Task 3: 统一 `--last` / `threads` 排序键为 `sort_key()` 并写入 `last_input_at`（P1）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/resume.rs:64-82,180-263`
- Modify: `yi-agent-rs/crates/yi-agent/src/session_store.rs:184-196`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:1570-1590,2315-2326,3700-3711`

**Interfaces:**
- Consumes: `ThreadMeta::sort_key(&self) -> i64`、`ThreadStore::mark_input(&self, id: &str) -> io::Result<Option<i64>>`
- Produces:
  - `TuiSessionStore::mark_input(&self) -> std::io::Result<()>`
  - `resume::pick_last` 与 `main::run_threads` 按 `std::cmp::Reverse(m.sort_key())` 排序

- [ ] **Step 1: 编写失败测试覆盖 `last_input_at` 优先于 `updated_at`**

1. 在 `yi-agent-rs/crates/yi-agent/src/resume.rs` 的 `mod tests` 中新增测试：

```rust
    #[test]
    fn pick_last_prefers_last_input_at_over_newer_metadata_updated_at() {
        let dir = TempDir::new().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let cwd_str = cwd.to_string_lossy().into_owned();
        let store = ThreadStore::new(&cwd);

        let mut active = ThreadMeta {
            thread_id: "thread-active".into(),
            cwd: cwd_str.clone(),
            model: "m".into(),
            created_at: 10,
            updated_at: 20,
            title: None,
            permission_mode: yi_agent_app_server::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 500,
            forked_from: None,
            sandbox_baseline: None,
        };
        store.create(&active).unwrap();

        // 另一条旧会话后来改了配置/标题导致 updated_at 更大，但 last_input_at 更旧。
        active.thread_id = "thread-renamed-old".into();
        active.updated_at = 999;
        active.last_input_at = 100;
        store.create(&active).unwrap();

        let picked = pick_last(&store, &cwd).expect("must pick one");
        assert_eq!(
            picked.thread_id, "thread-active",
            "--last 必须按 sort_key() 选中最近真实输入的会话"
        );
    }
```

2. 在 `yi-agent-rs/crates/yi-agent/src/session_store.rs` 的 `mod tests` 中新增测试：

```rust
    #[test]
    fn mark_input_advances_last_input_at_in_meta() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        assert_eq!(store.load_for_test().unwrap().meta.last_input_at, 0);
        store.mark_input().unwrap();
        assert!(store.load_for_test().unwrap().meta.last_input_at > 0);
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(pick_last_prefers_last_input_at_over_newer_metadata_updated_at) | test(mark_input_advances_last_input_at_in_meta)'`
Expected: FAIL。

- [ ] **Step 3: 实现排序键切换与 `mark_input` 写入**

1. `yi-agent-rs/crates/yi-agent/src/resume.rs:69`：
   将 `all.sort_by_key(|m| std::cmp::Reverse(m.updated_at));` 改为 `all.sort_by_key(|m| std::cmp::Reverse(m.sort_key()));`。
2. `yi-agent-rs/crates/yi-agent/src/main.rs:1578`（`run_threads`）：
   将 `all.sort_by_key(|m| std::cmp::Reverse(m.updated_at));` 改为 `all.sort_by_key(|m| std::cmp::Reverse(m.sort_key()));`（展示时间列也用 `m.sort_key()`，避免列表顺序与显示时间看起来倒序）。
3. `yi-agent-rs/crates/yi-agent/src/session_store.rs`：
   新增：
   ```rust
   /// 记录一次用户输入时间戳，使 `--last` / `threads` 与桌面端按 `sort_key()` 同口径排序。
   pub fn mark_input(&self) -> std::io::Result<()> {
       let _ = self.store.mark_input(&self.thread_id)?;
       Ok(())
   }
   ```
4. `yi-agent-rs/crates/yi-agent/src/main.rs`：
   在 headless（`main.rs:2321` 旁）与 TUI driver（`main.rs:3706` 旁）的 `store.touch(&prompt_for_log)` 之后紧跟：
   ```rust
   if let Err(e) = store.mark_input() {
       eprintln!("[yi-agent] 更新输入时间失败: {e}");
   }
   ```

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(resume::tests) | test(session_store::tests)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/resume.rs yi-agent-rs/crates/yi-agent/src/session_store.rs yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(tui): align --last and threads sorting with sort_key and record last_input_at"
```

---

### Task 4: 会话级 `/model`、`/effort` 与状态栏 token 持久化与恢复（P2）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/session_store.rs`（新增 `set_model`、`set_reasoning_effort`、`load_seed_with_meta`）
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs`（新增 `StatusBarState::seed_tokens`）
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`（新增 `TuiSessionSeed`、`SessionUi::with_seed`，透传给 `run_tui` 与 `run_loop_with_side`）
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`（`ResumeSeed` 增加 `model_ref`/`reasoning_effort`；抽出纯函数 `resolve_resumed_model_and_effort` 便于单测；`LiveRebuild::with_session_effort` 保持 `entry_effort` 与 `session_effort_override` 分离；`SetModel`/`SetReasoningEffort` 成功后写盘；构造 `TuiSessionSeed` 传入 `run_tui`）

**Interfaces:**
- Produces:
  - `TuiSessionStore::set_model(&self, model_ref: Option<&str>, model: &str) -> std::io::Result<()>`
  - `TuiSessionStore::set_reasoning_effort(&self, effort: Option<&str>) -> std::io::Result<()>`
  - `TuiSessionStore::load_seed_with_meta(&self) -> std::io::Result<(Vec<Message>, Option<SeedUsage>, Option<String>, Option<String>)>`
  - `StatusBarState::seed_tokens(&mut self, input: u64, output: u64)`
  - `pub struct TuiSessionSeed { pub model_ref: Option<String>, pub effort_override: Option<String>, pub input_tokens: u64, pub output_tokens: u64 }`（`#[derive(Debug, Clone, Default)]`）
  - `fn resolve_resumed_session_overrides(config: &config::Config, catalog: &yi_agent_runtime::models::ModelCatalog, cli_model_explicit: bool, seed_model_ref: Option<&str>, seed_reasoning_effort: Option<&str>) -> (config::Config, Option<String>, Option<String>)`

- [ ] **Step 1: 编写失败测试覆盖持久化、恢复优先级、缺失条目降级、`LiveRebuild` 覆盖隔离与状态栏静态播种**

1. 在 `yi-agent-rs/crates/yi-agent/src/session_store.rs` 新增测试：
   - `set_model_and_reasoning_effort_round_trip_through_load_seed_with_meta`：调用 `set_model(Some("MyModel"), "gpt-4o")` 与 `set_reasoning_effort(Some("high"))` 后重开，验证 `load_seed_with_meta()` 返回 `model_ref == Some("MyModel")`、`reasoning_effort == Some("high")`。
2. 在 `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs` 新增测试：
   - `seed_tokens_sets_display_and_target_immediately_without_animation`：调用 `state.seed_tokens(1234, 56)` 后，`display_input_tokens() == 1234`、`display_output_tokens() == 56`，调用 `tick()` 后值保持稳定不回弹。
3. 在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 新增测试：
   - `session_ui_with_seed_restores_model_ref_effort_and_statusbar_tokens`：断言 `SessionUi::with_seed("m", &seed)` 正确设置 `current_model_ref`、`effort_override` 与 `statusbar_state.display_input_tokens()` / `display_output_tokens()`。
4. 在 `yi-agent-rs/crates/yi-agent/src/main.rs` 新增测试：
   - `resolve_resumed_session_overrides_restores_saved_model_and_effort`：验证恢复 `model_ref` 与合法 `reasoning_effort`。
   - `resolve_resumed_session_overrides_respects_explicit_cli_model_or_injection`：当 `cli_model_explicit == true` 或 `config.model_injected == true` 时，不被历史 `model_ref` 覆盖，返回 `current_model_ref == None`。
   - `resolve_resumed_session_overrides_falls_back_when_saved_model_missing_from_catalog`：当历史 `model_ref` 不在 `catalog` 时回落默认配置且 `current_model_ref == None`。
   - `live_rebuild_preserves_entry_effort_when_initialized_with_resumed_override`：条目默认 `"low"`、恢复会话覆盖 `"high"`，构造 `LiveRebuild` 后生效值为 `"high"`，执行 `live.set_effort(None)`（`/effort default`）后回落到 `"low"` 而非 `None`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(set_model_and_reasoning_effort_round_trip) | test(seed_tokens_sets_display) | test(session_ui_with_seed_restores) | test(resolve_resumed_session_overrides) | test(live_rebuild_preserves_entry_effort)'`
Expected: FAIL。

- [ ] **Step 3: 实现 `session_store.rs`、`statusbar.rs`、`tui/app.rs` 与 `main.rs`**

1. `yi-agent-rs/crates/yi-agent/src/session_store.rs`：
   - 新增 `set_model`、`set_reasoning_effort`、`load_seed_with_meta`（`load_seed` 可直接复用 `load_seed_with_meta` 取前两项，保持无重复逻辑）。
2. `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs`：
   - 新增 `StatusBarState::seed_tokens(&mut self, input: u64, output: u64)`。
3. `yi-agent-rs/crates/yi-agent/src/tui/app.rs`：
   - 定义 `pub struct TuiSessionSeed`。
   - `SessionUi::with_seed(model: &str, seed: &TuiSessionSeed) -> Self`（`SessionUi::new(model)` 委托给 `with_seed(model, &TuiSessionSeed::default())`）。
   - `run_tui` 新增参数 `session_seed: TuiSessionSeed` 并透传给 `run_loop_with_side`；`run_loop_with_side` 新增 `session_seed: TuiSessionSeed` 参数用于 `SessionUi::with_seed(model, &session_seed)`；测试包装器 `run_loop` 传 `TuiSessionSeed::default()`。
4. `yi-agent-rs/crates/yi-agent/src/main.rs`：
   - `ResumeSeed` 新增 `pub model_ref: Option<String>` 与 `pub reasoning_effort: Option<String>`，`run_resume` / `run_fork` 通过 `session.load_seed_with_meta()?` 填充。
   - 新增纯函数 `resolve_resumed_session_overrides(...)`：
     - 若 `!cli_model_explicit && !config.model_injected` 且 `seed_model_ref` 在 `catalog.models` 中匹配，则传 `Some(model_ref)` 给 `resolve_effective` 并返回 `restored_model_ref = Some(model_ref.to_string())`。
     - 若 `seed_model_ref` 非空但不在 `catalog.models` 中，打印 `eprintln!("[yi-agent] 历史会话模型 `{name}` 已不在模型清单中，已回落默认模型");` 并传 `None` 给 `resolve_effective`。
     - `restored_effort`：仅当 `seed_reasoning_effort` 属于 `crate::tui::slash::REASONING_EFFORT_TIERS` 时返回 `Some(tier.to_string())`。
     - 注意：不把 `restored_effort` 混写进 `effective.reasoning_effort`（保留它作为 `entry_effort`），而是在构建 `agent_config` 与 `LiveRebuild` 时显式应用 `restored_effort`（若 `Some(tier)`，先记录 `entry_effort = agent_config.gen_params.reasoning_effort.clone()`，再设 `agent_config.gen_params.reasoning_effort = Some(tier)` 并传给 `LiveRebuild::with_live_settings_and_effort_override(...)`）。
   - `DriverControl::SetModel` 成功分支中调用 `store.set_model(display_name.as_deref(), &effective.model)`（失败 `tracing::warn!`）。
   - `DriverControl::SetReasoningEffort` 中调用 `store.set_reasoning_effort(effort.as_deref())`（失败 `tracing::warn!`）。
   - `run_tui_agent` 构造 `TuiSessionSeed`（填入 `restored_model_ref`、`restored_effort`、`initial_usage.map(|u| u.prompt_total).unwrap_or(0)`、`initial_usage.map(|u| u.output_tokens).unwrap_or(0)`）传给 `run_tui`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(set_model_and_reasoning_effort_round_trip) | test(seed_tokens_sets_display) | test(session_ui_with_seed_restores) | test(resolve_resumed_session_overrides) | test(live_rebuild_preserves_entry_effort)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/session_store.rs yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs yi-agent-rs/crates/yi-agent/src/tui/app.rs yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(tui): persist and restore session model, effort, and statusbar usage on resume"
```

---

### Task 5: `tui/replay.rs` 对齐中途追加与工具调用 ID（P3）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/replay.rs:14-77,197-220`

**Interfaces:**
- Produces: `items_to_cells(&[Item]) -> Vec<HistoryCell>`：
  - `Item::UserInterjection { text, .. }` → `HistoryCell::Separator { label: Some(format!("追加: {text}")) }`
  - `Item::ToolCall { id, call_id, .. }` → `ToolCall` 与 `ToolResult` 的 `id` 使用 `if call_id.is_empty() { id.clone() } else { call_id.clone() }`

- [ ] **Step 1: 更新/新增失败测试**

在 `yi-agent-rs/crates/yi-agent/src/tui/replay.rs` 的 `mod tests` 中：
1. 更新 `agent_message_and_interjection_are_distinguished_from_plain_user`，断言 `UserInterjection` 产出 `HistoryCell::Separator { label: Some(label) }` 且 `label == "追加: mid-turn"`。
2. 新增测试 `tool_call_replay_prefers_call_id_and_falls_back_to_item_id`：
   - `call_id == "call-xyz"`、`id == "item-1"` → `ToolCall.id == "call-xyz"`、`ToolResult.id == "call-xyz"`；
   - `call_id == ""`、`id == "item-2"` → `ToolCall.id == "item-2"`、`ToolResult.id == "item-2"`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(tui::replay::tests)'`
Expected: FAIL。

- [ ] **Step 3: 修改 `items_to_cells`**

在 `yi-agent-rs/crates/yi-agent/src/tui/replay.rs`：
- 拆分 `Item::UserMessage` 与 `Item::UserInterjection`：
  ```rust
  Item::UserMessage { text, .. } => {
      out.push(HistoryCell::UserMessage { text: text.clone() });
  }
  Item::UserInterjection { text, .. } => {
      out.push(HistoryCell::Separator {
          label: Some(format!("追加: {text}")),
      });
  }
  ```
- 在 `Item::ToolCall` 分支解构 `call_id` 并计算 `let cell_id = if call_id.is_empty() { id.clone() } else { call_id.clone() };`，赋给 `HistoryCell::ToolCall.id` 与 `HistoryCell::ToolResult.id`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(tui::replay::tests)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/replay.rs
git commit -m "fix(tui): align replay rendering for interjections and tool call ids"
```

---

### Task 6: 项目进度文档更新与全量验证

**Files:**
- Modify: `docs/project-management/yi-agent-tui.md`
- Modify: `docs/project-management/README.md`（若完成/总计计数变化）

- [ ] **Step 1: 更新项目进度文档**

检查 `docs/project-management/yi-agent-tui.md` 中 resume / 会话恢复相关条目，补充本次修复后的可验证判据（代码位置与测试命令）；若新增条目则同步更新 `docs/project-management/README.md` 的「完成 / 总计」计数。

- [ ] **Step 2: 格式化并运行 `yi-agent` 全量单测与 `just ci`**

```bash
cd yi-agent-rs
cargo fmt --all
just test-crate yi-agent
just ci
```
Expected: 全部退出码 0，零警告零失败。

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/yi-agent-tui.md docs/project-management/README.md
git commit -m "docs: update TUI resume consistency status in project management"
```
