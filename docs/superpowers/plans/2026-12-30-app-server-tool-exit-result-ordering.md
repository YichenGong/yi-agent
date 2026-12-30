# App-Server `ToolExit`/`ToolTimeout` 与 `ToolResult` 合并时序修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix `yi-agent-app-server::translate::Translator` so `ToolExit` and `ToolTimeout` arriving before `ToolResult` record a pending completion status instead of prematurely completing and dropping the subsequent `ToolResult` payload.

**Architecture:** Extend `ToolItem` in `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` with `pending_status: Option<ToolStatus>` and a monotonic `record_tool_end_status` helper (`Failed` is never downgraded to `Completed`). Defer emitting `Notification::ItemCompleted` until `AgentEvent::ToolResult` arrives (merging `pending_status` with `result.is_error` and preserving `result`/`images`), with `finalize_open_tools` consuming `pending_status` as a fallback if the turn ends before `ToolResult` arrives.

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-core`), `cargo nextest`, `just`.

## Global Constraints

- Only modify `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`; do not change wire protocol types (`Notification::ItemCompleted`, `Item::ToolCall`), `yi-agent-core`, or `yi-agent-tools`.
- Preserve `ItemCompleted` exact-once emission per `call_id` regardless of event order (`ToolExit → ToolResult` or `ToolResult → ToolExit`).
- Preserve `ToolStatus::Failed` monotonicity: once `ToolTimeout` or non-zero/`None` `ToolExit` sets `Failed`, a subsequent `ToolExit { code: Some(0) }` or `ToolResult { is_error: false }` must not turn it into `Completed`.
- Run all Cargo / `just` commands inside `yi-agent-rs/` and keep `cargo fmt --all` and `just ci-fast` green before committing; do not add `Co-Authored-By` trailers to commit messages.

---

### Task 1: Fix `ToolExit`/`ToolTimeout` and `ToolResult` Ordering in `Translator`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:45-53`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:120-125`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:512-524`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:580-619`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:683-704`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:2132-2192`

**Interfaces:**
- Consumes: `AgentEvent::ToolCall`, `AgentEvent::ToolCallStart`, `AgentEvent::ToolExit`, `AgentEvent::ToolTimeout`, `AgentEvent::ToolResult`, `AgentEvent::Done`, `AgentEvent::Cancelled`, `ToolStatus`, `Notification::ItemCompleted`.
- Produces: Updated `Translator::on_event(&mut self, ev: AgentEvent) -> Vec<Notification>` behavior and unit tests in `translate::tests`.

- [ ] **Step 1: Write failing tests covering `ToolExit`/`ToolTimeout` before `ToolResult` and fallback on `Done`**

In `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`, replace `tool_end_events_map_to_the_expected_item_status` (lines 2132–2171) and add new tests right after `tool_result_then_exit_does_not_double_complete` (around line 2191):

```rust
    /// 工具结束事件与 ToolResult 合并的状态映射：
    /// `ToolExit(0) → ToolResult` 为 Completed 且保留完整结果文本；
    /// `ToolExit(非 0) → ToolResult(is_error=false)` 为 Failed 且保留完整结果文本；
    /// `ToolTimeout → ToolResult` 为 Failed 且保留超时结果文本。
    #[test]
    fn tool_end_events_merge_status_with_following_tool_result() {
        let cases = [
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(0),
                },
                ToolResult::text("cwd: /tmp\nexit: 0\nstdout:\nok\nstderr:\n"),
                ToolStatus::Completed,
                "cwd: /tmp\nexit: 0\nstdout:\nok\nstderr:\n",
            ),
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(2),
                },
                ToolResult::text("cwd: /tmp\nexit: 2\nstdout:\n\nstderr:\nerr"),
                ToolStatus::Failed,
                "cwd: /tmp\nexit: 2\nstdout:\n\nstderr:\nerr",
            ),
            (
                AgentEvent::ToolTimeout { id: "c1".into() },
                ToolResult::error("cwd: /tmp\ncommand timeout after 120s"),
                ToolStatus::Failed,
                "cwd: /tmp\ncommand timeout after 120s",
            ),
        ];
        for (end_event, tool_result, expected_status, expected_text) in cases {
            let mut t = translator();
            t.on_event(AgentEvent::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({}),
            });
            let after_end = t.on_event(end_event);
            assert!(
                after_end.is_empty(),
                "ToolExit/ToolTimeout must wait for ToolResult before emitting ItemCompleted"
            );
            let out = t.on_event(AgentEvent::ToolResult {
                id: "c1".into(),
                result: tool_result,
            });
            assert_eq!(out.len(), 1);
            match &out[0] {
                Notification::ItemCompleted {
                    item:
                        Item::ToolCall {
                            status,
                            result,
                            ..
                        },
                    ..
                } => {
                    assert_eq!(status, &expected_status);
                    assert_eq!(result.as_deref(), Some(expected_text));
                }
                other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
            }
        }
    }

    /// `ToolTimeout` 后再收到 `ToolExit(0)` 时，Failed 状态不得被降级为 Completed。
    #[test]
    fn tool_timeout_then_zero_exit_stays_failed_when_result_arrives() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        assert!(t.on_event(AgentEvent::ToolTimeout { id: "c1".into() }).is_empty());
        assert!(
            t.on_event(AgentEvent::ToolExit {
                id: "c1".into(),
                code: Some(0),
            })
            .is_empty()
        );
        let out = t.on_event(AgentEvent::ToolResult {
            id: "c1".into(),
            result: ToolResult::text("late output"),
        });
        assert_eq!(out.len(), 1);
        match &out[0] {
            Notification::ItemCompleted {
                item: Item::ToolCall { status, result, .. },
                ..
            } => {
                assert_eq!(status, &ToolStatus::Failed);
                assert_eq!(result.as_deref(), Some("late output"));
            }
            other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
        }
    }

    /// 若收到 `ToolExit` / `ToolTimeout` 后从未等到 `ToolResult` 就结束 turn，
    /// `finalize_open_tools` 仍会关闭条目并优先保留已记录的终结状态。
    #[test]
    fn tool_end_without_result_finalizes_on_turn_done_with_recorded_status() {
        let cases = [
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(0),
                },
                ToolStatus::Completed,
            ),
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(1),
                },
                ToolStatus::Failed,
            ),
            (
                AgentEvent::ToolTimeout { id: "c1".into() },
                ToolStatus::Failed,
            ),
        ];
        for (end_event, expected_status) in cases {
            let mut t = translator();
            t.on_event(AgentEvent::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({}),
            });
            assert!(t.on_event(end_event).is_empty());
            let out = t.on_event(AgentEvent::Done {
                reason: DoneReason::EndTurn,
            });
            assert_eq!(out.len(), 2, "expected ItemCompleted + TurnCompleted");
            match &out[0] {
                Notification::ItemCompleted {
                    item: Item::ToolCall { status, result, .. },
                    ..
                } => {
                    assert_eq!(status, &expected_status);
                    assert!(result.is_none());
                }
                other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
            }
        }
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(tool_end_events_merge_status_with_following_tool_result) | test(tool_timeout_then_zero_exit_stays_failed_when_result_arrives) | test(tool_end_without_result_finalizes_on_turn_done_with_recorded_status)'
```
Expected: FAIL on all 3 tests because `ToolExit`/`ToolTimeout` currently emit `ItemCompleted` immediately with `result: None` and remove `c1` from `tool_items`.

- [ ] **Step 3: Implement `pending_status` buffering and merge in `translate.rs`**

Apply the following edits to `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`:

1. Update `ToolItem` (lines 45–52):
```rust
/// 已开始、可能尚未结束的工具调用条目。
struct ToolItem {
    item_id: String,
    name: String,
    input: Value,
    /// 入参仍在流式生成时的累积状态；`ToolCall`（完整入参到达）之后清空。
    streaming: Option<crate::streaming_tool::StreamingToolState>,
    /// 已收到的提前终结状态（来自 `ToolExit` / `ToolTimeout`），等待后续
    /// `ToolResult` 到达时一起合并发出 `item/completed`。
    /// 一旦被置为 `ToolStatus::Failed`，后续 `ToolExit` 不得将其改回 `Completed`。
    pending_status: Option<ToolStatus>,
}
```

2. Update the doc comment on `Translator` (lines 121–123):
```rust
/// `tool_items` 是有界的:条目在收到 `ToolResult` 或 turn 终结事件时被移除,
/// 不会跨 turn 累积(`ToolExit` / `ToolTimeout` 仅暂存终结状态,等待 `ToolResult`
/// 合并发出完整结果)。收到终结事件
```

3. Add `record_tool_end_status` right below `complete_tool` and update `finalize_open_tools` (lines 511–524):
```rust
    /// 记录 `ToolExit` / `ToolTimeout` 带来的提前终结状态，不立即关闭条目。
    ///
    /// 若 `call_id` 已被先到的 `ToolResult` 消费并移出 `tool_items`，此处自然为 no-op。
    /// 状态单调性：已记录 `Failed` 时（例如先 `ToolTimeout` 后 `ToolExit`），不得被后到的
    /// `Completed` 覆盖。
    fn record_tool_end_status(&mut self, call_id: &str, status: ToolStatus) {
        let Some(tool) = self.tool_items.get_mut(call_id) else {
            return;
        };
        match (&tool.pending_status, &status) {
            (Some(ToolStatus::Failed), ToolStatus::Completed) => {}
            _ => tool.pending_status = Some(status),
        }
    }

    /// Close every still-open tool item with its recorded `pending_status` or
    /// `fallback_status`.
    ///
    /// Terminal events (`Done` / `Cancelled` / `Error`) can arrive while tool
    /// futures are still in flight (e.g. a cancelled turn drops them before a
    /// `ToolResult` is emitted). This sweep guarantees the UI never leaves a
    /// tool card stuck on `running`.
    fn finalize_open_tools(&mut self, fallback_status: ToolStatus, out: &mut Vec<Notification>) {
        let open: Vec<(String, ToolStatus)> = self
            .tool_items
            .iter()
            .map(|(call_id, tool)| {
                let status = tool
                    .pending_status
                    .clone()
                    .unwrap_or_else(|| fallback_status.clone());
                (call_id.clone(), status)
            })
            .collect();
        for (call_id, status) in open {
            self.complete_tool(&call_id, status, None, Vec::new(), out);
        }
    }
```

4. Initialize `pending_status: None` in both `ToolItem` constructors (`AgentEvent::ToolCall` around line 582 and `AgentEvent::ToolCallStart` around line 612):
```rust
                        self.tool_items.insert(
                            id.clone(),
                            ToolItem {
                                item_id: item_id.clone(),
                                name: name.clone(),
                                input: input.clone(),
                                streaming: None,
                                pending_status: None,
                            },
                        );
```
and
```rust
                self.tool_items.insert(
                    id.clone(),
                    ToolItem {
                        item_id: item_id.clone(),
                        name: name.clone(),
                        input: serde_json::json!({}),
                        streaming: Some(crate::streaming_tool::StreamingToolState::new(&name)),
                        pending_status: None,
                    },
                );
```

5. Update `AgentEvent::ToolResult`, `AgentEvent::ToolExit`, and `AgentEvent::ToolTimeout` arms (lines 683–703):
```rust
            AgentEvent::ToolResult { id, result } => {
                let pending = self
                    .tool_items
                    .get(&id)
                    .and_then(|tool| tool.pending_status.clone());
                let status = if result.is_error || matches!(pending, Some(ToolStatus::Failed)) {
                    ToolStatus::Failed
                } else {
                    pending.unwrap_or(ToolStatus::Completed)
                };
                let rendered = render_content(&result.content);
                let images = image_refs_from(&result.content);
                self.complete_tool(&id, status, Some(rendered), images, &mut out);
            }
            AgentEvent::ToolExit { id, code } => {
                let status = if code == Some(0) {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Failed
                };
                self.record_tool_end_status(&id, status);
            }
            AgentEvent::ToolTimeout { id } => {
                self.record_tool_end_status(&id, ToolStatus::Failed);
            }
```

- [ ] **Step 4: Run the targeted tests and the full `yi-agent-app-server` crate test suite**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(tool_end_events_merge_status_with_following_tool_result) | test(tool_timeout_then_zero_exit_stays_failed_when_result_arrives) | test(tool_end_without_result_finalizes_on_turn_done_with_recorded_status) | test(tool_result_then_exit_does_not_double_complete)' && just test-crate yi-agent-app-server
```
Expected: All targeted tests and the entire `yi-agent-app-server` crate test suite PASS.

- [ ] **Step 5: Run formatting and fast CI gate, then commit**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: `cargo fmt --all` clean and `just ci-fast` exits 0 with all checks green.

Commit (from repo root):
```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/translate.rs
git commit -m "fix(app-server): merge ToolExit/ToolTimeout status with following ToolResult"
```
