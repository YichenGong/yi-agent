# 手机端加载优化第二阶段 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让手机等远端客户端冷开长会话时只拉取尾部 60 条只读历史、复用裁剪缓存并支持向上翻页，同时将运行环境激活推迟到用户首次发送消息或打开依赖运行环境的视图时以轻量模式（跳过历史回放）完成。

**Architecture:** 后端在 `yi-agent-app-server` 扩展 `thread/readItems`（尾部窗口 + `beforeItemId` 向上分页 + `spawn_blocking` 去主循环阻塞）并在 `thread/resume` 增加 `skipHistory: true` 轻量激活路径；前端在 `desktop/src/` 扩展 `Session.prependItems` 与 `ThreadView` 分页/运行态字段，放开 `syncPlan` 对 `trimmed` 缓存的强制全量覆盖，将远端冷开切为只读尾部加载，在 `ChatView` 接入向上滚动自动翻页与手动重试条，并在 `App.tsx` 与 `useDiffState.ts` 中通过 `ensureRuntimeActive` 按需懒激活运行环境。

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `serde_json`), TypeScript / React (`desktop/src/`, `vitest`), JSON-RPC 2.0 over WebSocket/relay.

## Global Constraints

- 桌面端（`!isRemoteClient()`，stdio 本地模式）行为不受影响：保持现有 `historyFirst` 路径不变，所有只读冷开、裁剪缓存复用与懒激活均受 `isRemoteClient()` 门控。
- **禁止修改** `desktop/src/lib/transcriptWindow.ts` 中的 `DEFAULT_LIMITS`（`initialSize: 60, pageSize: 200, maxMounted: 400, buffer: 20, bufferPx: 800`——用户已确认参数）。
- 双向向后兼容：所有新增 RPC 请求字段（`beforeItemId`、`limit`、`skipHistory`）与响应字段（`hasOlder`、`oldestItemId`、`totalCount`、`anchorMissing`）均为可选；老电脑端缺省 `hasOlder` 时前端安全降级为无更早历史；老手机端不传新参数时后端行为与现有一致。
- 严禁将任何真实中继域名、IP 或 session ID 写入受 git 跟踪的文件。
- 后端每次修改后需确保 `cargo fmt --all` 并在 `yi-agent-rs/` 下通过对应测试与 `just ci`；前端在 `desktop/` 下通过 `npm test` 与 `npm run build`。

---

## File Structure Map

- **Modify `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`**: 扩展 `thread/readItems` 支持 `limit` / `beforeItemId` / `hasOlder` / `oldestItemId` / `totalCount` / `anchorMissing`，并用 `tokio::task::spawn_blocking` 读盘。
- **Modify `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`**: 扩展 `thread/resume` 支持 `skipHistory: true`（跳过 `replay_history` 广播；已热且运行中时不打断直接返回当前配置）。
- **Test `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs`** (或对应 RPC 测试文件): 为 `thread/readItems` 分页与 `thread/resume` `skipHistory` 补充完整单测。
- **Modify `desktop/src/lib/session.ts`** + **Test `desktop/src/lib/session.test.ts`**: 新增 `Session.prependItems(items: Item[])` 与 `firstServerItemId()`。
- **Modify `desktop/src/lib/threadStore.ts`** + **Test `desktop/src/lib/threadStore.test.ts`**: 在 `ThreadView` 增加 `RuntimeState`（`runtimeState`）、`hasOlder`、`oldestItemId`、`loadingOlder`、`olderError` 及重置辅助方法。
- **Modify `desktop/src/lib/syncPlan.ts`** + **Modify `desktop/src/lib/contentStore.ts`** + **Modify `desktop/src/lib/handshakePerf.ts`** + **Test `desktop/src/lib/syncPlan.test.ts` / `contentStore.test.ts`**: 移除 `trimmed => full` 覆盖；持久化时若 `hasOlder === true` 保留 `trimmed = true`（自动经第一阶段 `outcome.meta` 同步回 `contentMetaIndex`）；在 `SelectPath` 新增 `"readonly_tail"`。
- **Create `desktop/src/lib/remoteHistory.ts`** + **Test `desktop/src/lib/remoteHistory.test.ts`**: 封装远端只读响应解析（含老服务端降级）与向上翻页纯逻辑/辅助函数，避免 `App.tsx` 过度膨胀。
- **Modify `desktop/src/components/ChatView.tsx`** + **Test `desktop/src/components/ChatView.test.tsx`**: 接入顶部自动触发向上翻页与轻量「加载更早消息 / 加载中 / 重试」状态条，并锚定阅读位置防跳动。
- **Modify `desktop/src/hooks/useDiffState.ts`** + **Modify `desktop/src/App.tsx`** + **Test `desktop/src/App.test.tsx`**: 远端冷开改走只读尾部加载；接入 `loadOlderItems`、`ensureRuntimeActive`（覆盖 `send()`、`/compact`、Diff、视图帧、子任务详情）及重连重置 `runtimeState`。

---

### Task 1: 后端 `thread/readItems` 分页与 `spawn_blocking` 去阻塞

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs:269-338`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs` (inline `#[cfg(test)] mod tests`) 或 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs`

**Interfaces:**
- Produces RPC contract `"thread/readItems"`:
  - Request params: `{ threadId: string, afterItemId?: string, beforeItemId?: string, limit?: number }`
  - Response: `{ items: Item[], usage: Option<TurnUsage>, totals: UsageTotals, hasOlder: bool, oldestItemId?: string, totalCount: number, anchorMissing?: bool }`
  - Pure helper: `fn slice_read_items(all: Vec<Item>, after: Option<&str>, before: Option<&str>, limit: Option<usize>) -> ReadItemsSlice`

- [x] **Step 1: 在 `content/mod.rs` 提取纯切片结构与函数签名，先写失败单测**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs` 末尾添加 `#[cfg(test)] mod tests` 覆盖全部 4 种模式和边界条件：

```rust
#[cfg(test)]
mod read_items_tests {
    use super::*;
    use crate::protocol::Item;

    fn make_items(n: usize) -> Vec<Item> {
        (0..n)
            .map(|i| Item::UserMessage {
                id: format!("item-{i}"),
                text: format!("msg-{i}"),
                documents: vec![],
                images: vec![],
            })
            .collect()
    }

    #[test]
    fn tail_window_slices_last_n_and_sets_has_older() {
        let slice = slice_read_items(make_items(10), None, None, Some(4));
        assert_eq!(slice.items.len(), 4);
        assert_eq!(item_id(&slice.items[0]), Some("item-6"));
        assert_eq!(item_id(&slice.items[3]), Some("item-9"));
        assert!(slice.has_older);
        assert_eq!(slice.oldest_item_id.as_deref(), Some("item-6"));
        assert_eq!(slice.total_count, 10);
        assert!(!slice.anchor_missing);
    }

    #[test]
    fn tail_window_when_limit_covers_all_sets_has_older_false() {
        let slice = slice_read_items(make_items(4), None, None, Some(60));
        assert_eq!(slice.items.len(), 4);
        assert!(!slice.has_older);
        assert_eq!(slice.oldest_item_id.as_deref(), Some("item-0"));
        assert_eq!(slice.total_count, 4);
    }

    #[test]
    fn before_item_id_pages_backward_until_start() {
        let all = make_items(10);
        let p1 = slice_read_items(all.clone(), None, Some("item-6"), Some(4));
        assert_eq!(p1.items.len(), 4);
        assert_eq!(item_id(&p1.items[0]), Some("item-2"));
        assert_eq!(item_id(&p1.items[3]), Some("item-5"));
        assert!(p1.has_older);
        assert_eq!(p1.oldest_item_id.as_deref(), Some("item-2"));

        let p2 = slice_read_items(all, None, Some("item-2"), Some(4));
        assert_eq!(p2.items.len(), 2);
        assert_eq!(item_id(&p2.items[0]), Some("item-0"));
        assert_eq!(item_id(&p2.items[1]), Some("item-1"));
        assert!(!p2.has_older);
        assert_eq!(p2.oldest_item_id.as_deref(), Some("item-0"));
    }

    #[test]
    fn before_item_id_missing_sets_anchor_missing() {
        let slice = slice_read_items(make_items(5), None, Some("gone"), Some(10));
        assert!(slice.items.is_empty());
        assert!(!slice.has_older);
        assert!(slice.anchor_missing);
        assert_eq!(slice.oldest_item_id, None);
    }

    #[test]
    fn after_item_id_preserves_legacy_incremental_semantics() {
        let slice = slice_read_items(make_items(5), Some("item-2"), None, None);
        assert_eq!(slice.items.len(), 2);
        assert_eq!(item_id(&slice.items[0]), Some("item-3"));
        assert!(!slice.has_older);
    }

    #[test]
    fn after_item_id_missing_with_limit_caps_to_tail() {
        let slice = slice_read_items(make_items(10), Some("gone"), None, Some(3));
        assert_eq!(slice.items.len(), 3);
        assert_eq!(item_id(&slice.items[0]), Some("item-7"));
        assert!(slice.has_older);
    }

    #[test]
    fn no_params_returns_all_for_legacy_clients() {
        let slice = slice_read_items(make_items(5), None, None, None);
        assert_eq!(slice.items.len(), 5);
        assert!(!slice.has_older);
        assert_eq!(slice.total_count, 5);
    }

    #[test]
    fn empty_thread_and_limit_clamping() {
        let empty = slice_read_items(vec![], None, None, Some(60));
        assert!(empty.items.is_empty());
        assert!(!empty.has_older);
        assert_eq!(empty.oldest_item_id, None);

        let zero_limit = slice_read_items(make_items(5), None, None, Some(0));
        assert_eq!(zero_limit.items.len(), 1);
        assert!(zero_limit.has_older);
    }
}
```

- [x] **Step 2: 运行测试确认编译失败（`slice_read_items` 尚未定义）**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib read_items_tests`
Expected: FAIL with `cannot find function slice_read_items`

- [x] **Step 3: 实现 `slice_read_items` 并在 `"thread/readItems"` 中接入分页 + `spawn_blocking`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs` 实现：

```rust
const DEFAULT_BEFORE_PAGE_LIMIT: usize = 200;
const MAX_READ_ITEMS_LIMIT: usize = 500;

struct ReadItemsSlice {
    items: Vec<crate::protocol::Item>,
    has_older: bool,
    oldest_item_id: Option<String>,
    total_count: usize,
    anchor_missing: bool,
}

fn slice_read_items(
    all: Vec<crate::protocol::Item>,
    after: Option<&str>,
    before: Option<&str>,
    limit: Option<usize>,
) -> ReadItemsSlice {
    let total_count = all.len();
    let clamped_limit = limit.map(|n| n.clamp(1, MAX_READ_ITEMS_LIMIT));

    if let Some(aid) = after {
        return match all.iter().position(|it| item_id(it) == Some(aid)) {
            Some(i) => {
                let items: Vec<_> = all.into_iter().skip(i + 1).collect();
                let oldest_item_id = items.first().and_then(item_id).map(str::to_string);
                ReadItemsSlice {
                    items,
                    has_older: false,
                    oldest_item_id,
                    total_count,
                    anchor_missing: false,
                }
            }
            None => {
                let start = clamped_limit
                    .map(|l| total_count.saturating_sub(l))
                    .unwrap_or(0);
                let items: Vec<_> = all.into_iter().skip(start).collect();
                let oldest_item_id = items.first().and_then(item_id).map(str::to_string);
                ReadItemsSlice {
                    items,
                    has_older: start > 0,
                    oldest_item_id,
                    total_count,
                    anchor_missing: false,
                }
            }
        };
    }

    if let Some(bid) = before {
        return match all.iter().position(|it| item_id(it) == Some(bid)) {
            Some(idx) => {
                let page_limit = clamped_limit.unwrap_or(DEFAULT_BEFORE_PAGE_LIMIT);
                let start = idx.saturating_sub(page_limit);
                let items: Vec<_> = all.into_iter().skip(start).take(idx - start).collect();
                let oldest_item_id = items.first().and_then(item_id).map(str::to_string);
                ReadItemsSlice {
                    items,
                    has_older: start > 0,
                    oldest_item_id,
                    total_count,
                    anchor_missing: false,
                }
            }
            None => ReadItemsSlice {
                items: Vec::new(),
                has_older: false,
                oldest_item_id: None,
                total_count,
                anchor_missing: true,
            },
        };
    }

    if let Some(page_limit) = clamped_limit {
        let start = total_count.saturating_sub(page_limit);
        let items: Vec<_> = all.into_iter().skip(start).collect();
        let oldest_item_id = items.first().and_then(item_id).map(str::to_string);
        return ReadItemsSlice {
            items,
            has_older: start > 0,
            oldest_item_id,
            total_count,
            anchor_missing: false,
        };
    }

    let oldest_item_id = all.first().and_then(item_id).map(str::to_string);
    ReadItemsSlice {
        items: all,
        has_older: false,
        oldest_item_id,
        total_count,
        anchor_missing: false,
    }
}
```

并在 `"thread/readItems"` 分支中：
1. 解析 `afterItemId`、`beforeItemId`、`limit`（`as_u64().map(|n| n as usize)`）。
2. 将 `store.load(&thread_id)` 放入 `tokio::task::spawn_blocking(move || store.load(&tid)).await`，分别处理 `JoinError`、`Ok(Err(e))`、`Ok(Ok(None))`、`Ok(Ok(Some(l)))`。
3. 调用 `slice_read_items(loaded.items, after.as_deref(), before.as_deref(), limit)`，拼装响应 JSON（`items`, `usage`, `totals`, `hasOlder`, `oldestItemId`, `totalCount`, 当 `anchor_missing` 为真时附带 `"anchorMissing": true`）。

- [x] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib read_items_tests`
Expected: PASS (8 passed)

- [x] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs
git commit -m "feat(app-server): add pagination and spawn_blocking to thread/readItems"
```

---

### Task 2: 后端 `thread/resume` 支持 `skipHistory: true` 轻量激活

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:26-77, 152-194, 490-525`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs`

**Interfaces:**
- Produces RPC contract `"thread/resume"`:
  - Request param addition: `skipHistory?: bool` (default `false`)
  - When `skipHistory: true`:
    - If thread is already in `state.threads` and `session.cwd` exists, do NOT interrupt an active turn and do NOT replay history; return current `thread_id`, `cwd`, `model`, `model_ref`, `permission_mode`, `reasoning_effort`, `preserve_thinking` immediately.
    - If thread is cold (not in `state.threads`), load & build agent & register in `state.threads` & promote pending partial & emit `thread/started`, but skip `replay_history` (no `items/completed` frames broadcast).

- [x] **Step 1: 在 `thread_lifecycle.rs` 编写两个失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs` 添加测试：
1. `resume_with_skip_history_activates_without_replaying_items`: 预置包含历史消息的冷会话，发 `thread/resume` 带 `{"threadId": tid, "skipHistory": true}`，断言响应成功且含 `thread_id` / `permission_mode` / `model`，且收到的通知流中**不含任何 `items/completed`**，且之后紧接发 `turn/start` 或检查 `threads` 状态正常工作。
2. `resume_without_skip_history_still_replays_items`: 对照验证不传 `skipHistory` 时仍正常收到 `items/completed`。

（遵循 `thread_lifecycle.rs` 现有 harness 写法，先 grep 该文件已有 `thread/resume` 测试模板复用。）

- [x] **Step 2: 运行新增测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib resume_with_skip_history`
Expected: FAIL（当前实现仍会广播 `items/completed`）

- [x] **Step 3: 在 `resume.rs` 实现 `skipHistory` 逻辑**

1. 解析 `let skip_history = req.params.get("skipHistory").and_then(serde_json::Value::as_bool) == Some(true);`。
2. 在 `cwd` 目录检查之后、调用 `interrupt_and_wait_for_persist` 之前增加「已热且 `skip_history`」快速返回分支：
   - 若 `skip_history` 且 `let Some(existing) = state.threads.get(&thread_id)`：
     - 从 `existing` / `thread_store.read_meta(&thread_id)` 读取生效的 `cwd`、`model`、`model_ref`、`permission_mode`、`reasoning_effort`、`preserve_thinking`，直接 `ok_response` 返回，不调用 `interrupt_and_wait_for_persist`，不打断在途 turn，不重放历史。
3. 在冷加载路径中：`let history_first = !skip_history && ...`；在 `490` 行把 `if !history_first { replay_history(...).await?; }` 改为 `if !history_first && !skip_history { replay_history(...).await?; }`。
4. `if loaded.pending_turn { thread_store.promote_partial(&thread_id) ... }` 保持不变，确保崩溃残留的未收尾 turn 仍安全升格落盘。

- [x] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib resume_with_skip_history && cargo test -p yi-agent-app-server --lib thread_lifecycle`
Expected: PASS

- [x] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs
git commit -m "feat(app-server): add skipHistory option to thread/resume for lazy activation"
```

---

### Task 3: 前端 `Session.prependItems` 与 `ThreadView` 分页/运行态字段

**Files:**
- Modify: `desktop/src/lib/session.ts`
- Modify: `desktop/src/lib/threadStore.ts`
- Test: `desktop/src/lib/session.test.ts`
- Test: `desktop/src/lib/threadStore.test.ts`

**Interfaces:**
- Produces on `Session`:
  - `prependItems(items: Item[]): number`（返回实际插入的新条目数；按 `id` 去重，保持从旧到新插在头部，递增 `structuralVersion`，**不修改** `lastServerItemId`）
  - `firstServerItemId(): string | null`（返回 `this.items` 中第一条非 `notice` 且非 `local-` 的 item id）
- Produces on `ThreadView` (`desktop/src/lib/threadStore.ts`):
  - `export type RuntimeState = "cold" | "activating" | "active";`
  - `runtimeState: RuntimeState;`（默认 `"active"`，远端会话由调用方按冷/热初始化或重连重置）
  - `hasOlder: boolean;`（默认 `false`）
  - `oldestItemId: string | null;`（默认 `null`）
  - `loadingOlder: boolean;`（默认 `false`）
  - `olderError: string | null;`（默认 `null`）
  - `ThreadStore.resetPagination(id: string): void`
  - `ThreadStore.resetAllRuntimeStates(state: RuntimeState): void`

- [x] **Step 1: 在 `session.test.ts` 和 `threadStore.test.ts` 写失败测试**

在 `desktop/src/lib/session.test.ts` 添加：

```ts
describe("Session.prependItems", () => {
  it("prepends older items in chronological order without touching lastServerItemId", () => {
    const s = new Session();
    s.upsertItems([
      { type: "userMessage", id: "i-3", text: "third" },
      { type: "agentMessage", id: "i-4", text: "fourth" },
    ]);
    const prevVersion = s.structuralVersion;
    const inserted = s.prependItems([
      { type: "userMessage", id: "i-1", text: "first" },
      { type: "agentMessage", id: "i-2", text: "second" },
      { type: "userMessage", id: "i-3", text: "dup-third" },
    ]);
    expect(inserted).toBe(2);
    expect(s.items.map((i) => i.id)).toEqual(["i-1", "i-2", "i-3", "i-4"]);
    expect(s.lastServerItemId).toBe("i-4");
    expect(s.firstServerItemId()).toBe("i-1");
    expect(s.structuralVersion).toBeGreaterThan(prevVersion);
  });

  it("normalizes userInterjection when prepending and skips all-duplicate batches", () => {
    const s = new Session();
    s.upsertItems([{ type: "userMessage", id: "i-2", text: "two" }]);
    const inserted = s.prependItems([
      { type: "userInterjection", id: "i-1", text: "one" } as Item,
    ]);
    expect(inserted).toBe(1);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", text: "one" });
    expect(s.prependItems([{ type: "userMessage", id: "i-1", text: "one" }])).toBe(0);
  });
});
```

在 `desktop/src/lib/threadStore.test.ts` 添加测试验证 `ThreadView` 初始值、`resetPagination` 和 `resetAllRuntimeStates("cold")`。

- [x] **Step 2: 运行前端测试确认失败**

Run: `cd desktop && npx vitest run src/lib/session.test.ts src/lib/threadStore.test.ts`
Expected: FAIL with `s.prependItems is not a function`

- [x] **Step 3: 实现 `Session.prependItems`、`firstServerItemId` 与 `ThreadView` 字段**

在 `desktop/src/lib/session.ts` 实现：

```ts
  firstServerItemId(): string | null {
    for (const item of this.items) {
      if (item.type !== "notice" && item.type !== "reasoning" && !Session.isLocalId(item.id)) {
        return item.id;
      }
    }
    return null;
  }

  prependItems(items: Item[]): number {
    if (items.length === 0) return 0;
    const existing = new Set(this.items.map((i) => i.id));
    const toInsert: Item[] = [];
    for (const item of items) {
      const normalized: Item =
        item.type === "userInterjection"
          ? { type: "userMessage", id: item.id, text: item.text }
          : item;
      if (existing.has(normalized.id)) continue;
      existing.add(normalized.id);
      toInsert.push(normalized);
    }
    if (toInsert.length === 0) return 0;
    this.items.unshift(...toInsert);
    this.structuralVersion += 1;
    return toInsert.length;
  }
```

在 `desktop/src/lib/threadStore.ts` 中：
- 导出 `export type RuntimeState = "cold" | "activating" | "active";`
- 在 `ThreadView` 接口与 `createView` 工厂初始化：`runtimeState: "active"`, `hasOlder: false`, `oldestItemId: null`, `loadingOlder: false`, `olderError: null`。
- 添加 `resetPagination(id: string)` 与 `resetAllRuntimeStates(state: RuntimeState)` 方法。

- [x] **Step 4: 运行测试验证通过**

Run: `cd desktop && npx vitest run src/lib/session.test.ts src/lib/threadStore.test.ts`
Expected: PASS

- [x] **Step 5: 提交**

```bash
git add desktop/src/lib/session.ts desktop/src/lib/session.test.ts desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts
git commit -m "feat(desktop): add Session.prependItems and ThreadView pagination/runtime state"
```

---

### Task 4: 放开裁剪缓存复用（`syncPlan.ts` & `contentStore.ts`）、更新 `SelectPath` 与远端只读分页辅助模块（`remoteHistory.ts`）

**Files:**
- Modify: `desktop/src/lib/syncPlan.ts:50-91`
- Modify: `desktop/src/lib/contentStore.ts:75-100, 307-350`
- Modify: `desktop/src/lib/handshakePerf.ts:1-10`
- Create: `desktop/src/lib/remoteHistory.ts`
- Test: `desktop/src/lib/syncPlan.test.ts`
- Test: `desktop/src/lib/contentStore.test.ts`
- Create Test: `desktop/src/lib/remoteHistory.test.ts`

**Interfaces:**
- Modifies `resolveSyncPlan` (`syncPlan.ts`): 入参 `cached?: { contentEpoch?: number | null; trimmed: boolean } | null`（兼容第一阶段 `ContentMetaItem`）；`verdict === "none"` 时即使 `cached?.trimmed === true` 也返回 `"none"`。
- Modifies `PersistOptions` (`contentStore.ts`): 新增可选 `hasOlder?: boolean`，当 `hasOlder === true` 时写盘的 `entry.trimmed` 置为 `true`（返回 `outcome.meta.trimmed === true`，自动同步至第一阶段 `contentMetaIndex`）。
- Modifies `SelectPath` (`handshakePerf.ts`): 新增 `"readonly_tail"` 联合分支，供 `selectThread` 标记只读尾部冷开路径。
- Produces `desktop/src/lib/remoteHistory.ts`:
  ```ts
  export interface ReadItemsResponse {
    items: Item[];
    usage?: WireUsage | null;
    totals?: WireTotals | null;
    hasOlder?: boolean;
    oldestItemId?: string | null;
    totalCount?: number;
    anchorMissing?: boolean;
  }

  export function derivePaginationFromRead(
    res: ReadItemsResponse,
    fallbackOldestId: string | null,
  ): { hasOlder: boolean; oldestItemId: string | null };
  ```
  当服务端未返回 `hasOlder`（老版电脑端）时，`derivePaginationFromRead` 返回 `{ hasOlder: false, oldestItemId: null }`；当 `res.hasOlder === true` 且 `res.items.length === 0`（异常防死循环）时也返回 `hasOlder: false`。

- [x] **Step 1: 更新 `syncPlan.test.ts`、`contentStore.test.ts` 并新建 `remoteHistory.test.ts`**

1. 在 `desktop/src/lib/syncPlan.test.ts`：把原先断言「`trimmed: true` 覆盖 `none` 为 `full`」的用例更新为断言「`trimmed: true` 保持 `none`（由按需上翻补齐头部）」。
2. 在 `desktop/src/lib/contentStore.test.ts`：新增测试，验证 `persistContent(store, "t1", session, { hasOlder: true })` 即使未触发字节裁剪，写盘的 `entry.trimmed` 仍为 `true`。
3. 新建 `desktop/src/lib/remoteHistory.test.ts`：验证新服务端分页字段解析、老服务端缺失 `hasOlder` 降级、空数组防死循环。

- [x] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/syncPlan.test.ts src/lib/contentStore.test.ts src/lib/remoteHistory.test.ts`
Expected: FAIL

- [x] **Step 3: 实现改动**

1. `desktop/src/lib/syncPlan.ts`：移除 `if (verdict === "none" && opts.cached?.trimmed) return "full";`，同步更新注释说明头部缺口由 `hasOlder` + 向上翻页按需补齐。
2. `desktop/src/lib/contentStore.ts`：在 `PersistOptions` 新增 `hasOlder?: boolean`，写盘时 `const trimmed = rawTrimmed || Boolean(options.hasOlder);`（确保返回的 `outcome.meta.trimmed` 同样为 `true`，供第一阶段 `syncMetaIndex()` 写回 `localStorage`）。
3. `desktop/src/lib/handshakePerf.ts`：在 `SelectPath` 联合类型中新增 `"readonly_tail"`。
4. 新建 `desktop/src/lib/remoteHistory.ts` 实现 `ReadItemsResponse` 与 `derivePaginationFromRead`。

- [x] **Step 4: 运行测试验证通过**

Run: `cd desktop && npx vitest run src/lib/syncPlan.test.ts src/lib/contentStore.test.ts src/lib/remoteHistory.test.ts`
Expected: PASS

- [x] **Step 5: 提交**

```bash
git add desktop/src/lib/syncPlan.ts desktop/src/lib/syncPlan.test.ts desktop/src/lib/contentStore.ts desktop/src/lib/contentStore.test.ts desktop/src/lib/handshakePerf.ts desktop/src/lib/remoteHistory.ts desktop/src/lib/remoteHistory.test.ts
git commit -m "feat(desktop): allow trimmed cache reuse and add remoteHistory pagination helper"
```

---

### Task 5: `ChatView` 顶部向上翻页自动触发与状态条

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:480-540, 695-720, 1035-1085`
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes from `App.tsx` via `ChatView` optional props:
  ```ts
  hasOlder?: boolean;
  loadingOlder?: boolean;
  olderError?: string | null;
  onLoadOlder?: () => void;
  ```
- Behavior:
  - 当 `win.start === 0 && hasOlder && !loadingOlder && !olderError && onLoadOlder` 且滚动容器 `scrollTop <= DEFAULT_LIMITS.bufferPx` 时自动触发 `onLoadOlder()`。
  - 在 `spacerTop` 之前渲染轻量状态条（仅当 `hasOlder || loadingOlder || olderError` 时渲染）：
    - `loadingOlder` → 「正在加载更早消息…」
    - `olderError` → 错误文案 + 「重试」按钮（点击调 `onLoadOlder`）
    - `hasOlder` → 可点击按钮「加载更早消息」（点击调 `onLoadOlder`）
  - 头部 `prependItems` 后通过现有 `findAnchor` / `planLayout` 保持用户当前阅读位置不跳动（无需新增第二条 `scrollTop` 写入路径；确认 `anchorIds` 依赖 `items.length` + `structuralVersion` 已覆盖头部插入）。

- [x] **Step 1: 在 `ChatView.test.tsx` 编写失败测试**

添加测试覆盖：
1. `hasOlder: true` 时渲染「加载更早消息」按钮，点击触发 `onLoadOlder`。
2. `loadingOlder: true` 时渲染「正在加载更早消息…」，不重复触发 `onLoadOlder`。
3. `olderError` 非空时渲染错误提示与「重试」按钮，点击触发 `onLoadOlder`。
4. `hasOlder: false` 且无加载/错误时不渲染任何顶部条（桌面端零视觉变化）。

- [x] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: FAIL

- [x] **Step 3: 在 `ChatView.tsx` 实现 props、自动触发与顶部状态条**

1. 在 `ChatView` props 接口增加 `hasOlder?: boolean`、`loadingOlder?: boolean`、`olderError?: string | null`、`onLoadOlder?: () => void`。
2. 在现有 `onScroll` 监听或独立 `useEffect` 中监听滚动近顶：当 `win.start === 0 && hasOlder && !loadingOlder && !olderError && onLoadOlder && el.scrollTop <= DEFAULT_LIMITS.bufferPx` 时调用 `onLoadOlder()`。
3. 在 `<div ref={spacerTopRef} ... />` 上方渲染顶部状态条（使用 `shrink-0` 防止 flex 压缩）。

- [x] **Step 4: 运行测试验证通过**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS

- [x] **Step 5: 提交**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): add load-older banner and scroll-top trigger in ChatView"
```

---

### Task 6: 远端冷开只读尾部加载 + 向上翻页 + 懒激活运行环境（`App.tsx` & `useDiffState.ts`）

**Files:**
- Modify: `desktop/src/hooks/useDiffState.ts`
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes:
  - Backend `"thread/readItems"` (`limit`, `beforeItemId`, `hasOlder`, `oldestItemId`, `anchorMissing`)
  - Backend `"thread/resume"` (`skipHistory: true`)
  - `Session.prependItems`, `Session.firstServerItemId`
  - `ThreadView.{runtimeState, hasOlder, oldestItemId, loadingOlder, olderError}`
  - `ThreadStore.{resetPagination, resetAllRuntimeStates}`
  - `derivePaginationFromRead` (`remoteHistory.ts`)
  - `ChatView` props (`hasOlder`, `loadingOlder`, `olderError`, `onLoadOlder`)
- Produces in `App.tsx`:
  - `loadOlderItems(threadId: string): Promise<void>`
  - `ensureRuntimeActive(threadId: string): Promise<boolean>`
  - `useDiffState` 新增可选参数 `ensureActive?: (threadId: string) => Promise<boolean>`，在发 `thread/diff/read` / `thread/view/read` 前调用。

- [x] **Step 1: 在 `App.test.tsx` 编写第二阶段端到端交互失败测试**

在 `desktop/src/App.test.tsx` 远端模式测试块中新增 6 个核心测试：
1. **远端冷开只读尾部**：冷开一个未缓存会话时，只发 `thread/readItems({ threadId, limit: 60 })`，**不发 `thread/resume`**；服务端返回 `hasOlder: true, oldestItemId: "i-41"` 后显示「加载更早消息」入口。
2. **裁剪缓存直接复用**：本地缓存 `trimmed: true` 且 `syncPlan` 判 `none` 时，直接渲染缓存、不发 `thread/resume`、保留 `hasOlder = true`，且仍静默补齐尾部 `afterItemId`。
3. **向上翻页**：点击/触发加载更早消息后发 `thread/readItems({ threadId, beforeItemId, limit: 200 })`，将旧条目拼在头部且不改 `lastServerItemId`；当服务端返回 `hasOlder: false` 后入口消失；`anchorMissing: true` 时重置并重新拉尾部 60 条。
4. **首次发送懒激活**：只读态（`runtimeState === "cold"`）点击发送时，先发 `thread/resume({ threadId, skipHistory: true })`，成功后自动续发 `turn/start`；第二次发送不再发 `thread/resume`。
5. **激活等待取消与失败重试**：激活期间切会话或改草稿取消本次发送；激活失败保留草稿且再次点击发送可重试。
6. **重连重置与辅助视图懒激活**：断线重连后 `runtimeState` 重置为 `"cold"`；在只读态打开 Diff 面板时先触发 `thread/resume({ skipHistory: true })` 再发 `thread/diff/read`。

- [x] **Step 2: 运行新增测试确认失败**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "stage2|懒激活|只读尾部|裁剪缓存"`
Expected: FAIL

- [x] **Step 3: 在 `useDiffState.ts` 和 `App.tsx` 实现完整闭环**

1. **`desktop/src/hooks/useDiffState.ts`**：
   - 增加可选回调 `ensureActive?: (threadId: string) => Promise<boolean>`。
   - 在 `loadThreadDiff`、`loadCommitDiff`、`loadViewFrame`、`loadFileDiff` 发起 RPC 前，若 `ensureActive` 存在则先 `const ok = await ensureActive(threadId); if (!ok) return;`（同时检查请求号/归属未变）。

2. **`desktop/src/App.tsx`**：
   - **移除裁剪覆盖**：删除 `selectThread` 中 `resolved === "none" && cached?.trimmed ? "full" : resolved`，直接使用 `const action = resolved;`。
   - **缓存命中设置分页**：当 `action === "none" && cached` 时，若 `cached.trimmed` 为真则置 `view.hasOlder = true`，`view.oldestItemId = view.session.firstServerItemId()`；`flushContent` 调用 `persistContent` 时透传 `hasOlder: view.hasOlder`。
   - **远端冷开改走只读尾部**：
     - 当 `isRemoteClient()` 且冷开（未缓存或 `action === "full"` 或 `opts?.forceResume`）：
       - 若 `action === "full"` 或 `opts?.forceResume`，先 `adoptEpoch` + `store.resetPagination(id)`。
       - 发 `thread/readItems({ threadId: id, limit: DEFAULT_LIMITS.initialSize })`（不再落入下方的 `thread/resume` 路径）。
       - 用 `derivePaginationFromRead(r, v.session.firstServerItemId())` 更新 `v.hasOlder` / `v.oldestItemId`。
       - 若会话在跑/待审批，置 `v.runtimeState = "active"`，否则 `"cold"`。
       - `warm.current.add(id)` 并早退返回 `"readonly_tail"`（匹配 `selectThread: Promise<SelectPath>` 返回类型，供第一阶段 `handshakePerf` 记录），不触发 `thread/resume`。
   - **实现 `loadOlderItems(id)`**：
     - 防重入、记录 `(client, epoch, cursor)` 快照、发 `thread/readItems({ threadId: id, beforeItemId: cursor, limit: DEFAULT_LIMITS.pageSize })`、返回校验快照、处理 `anchorMissing`、`prependItems`、更新 `hasOlder`/`oldestItemId`/`olderError`。
   - **实现 `ensureRuntimeActive(id)`**：
     - 非远端或已 `active` 或 `running`/`awaiting_approval` 立即返回 `true`。
     - 复用 `pendingResumes` 防止并发重复激活。
     - 发 `thread/resume({ threadId: id, skipHistory: true })`，成功后应用 `permission_mode` / `reasoning_effort`、置 `runtimeState = "active"`；失败置 `runtimeState = "cold"` 并记录 `activationError`。
   - **接入触发点**：
     - `send()`：保持第一阶段新增的 `if (isRemoteClient() && !listSyncedRef.current)` 列表对账闸门不变；通过该闸门后，若 `isRemoteClient()` 且 `view.runtimeState === "cold"`，先清旧 `activationError` 并调 `void ensureRuntimeActive(id)`（它会同步把 `pendingResumes` 登记好，`allowWaitingSend: true`），紧接着自动走现有 `pendingResumes` 等待块实现「等待提示 + 保留草稿 + 切会话/改草稿取消 + 就绪自动续发」。
     - `/compact`（`thread/compact`）和子任务详情读取前，若 `isRemoteClient()` 先 `if (!(await ensureRuntimeActive(id))) return;`。
     - `useDiffState` 传入 `ensureActive: isRemoteClient() ? ensureRuntimeActive : undefined`。
     - `thread/start` 成功后置新会话 `runtimeState = "active"`。
     - 连接重建（`connect()` / `useHandshakeRecovery` 新建 client 时）调 `store.resetAllRuntimeStates(isRemoteClient() ? "cold" : "active")`。
   - **透传 `ChatView` props**：`hasOlder={current?.hasOlder}`、`loadingOlder={current?.loadingOlder}`、`olderError={current?.olderError}`、`onLoadOlder={() => currentId && void loadOlderItems(currentId)}`。

- [x] **Step 4: 运行前端全量单测与构建验证**

Run: `cd desktop && npm test && npm run build`
Expected: PASS（全部 vitest 用例绿灯 + Vite 构建成功）

- [x] **Step 5: 提交**

```bash
git add desktop/src/hooks/useDiffState.ts desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): switch remote cold open to paged readItems with lazy runtime activation"
```

---

### Task 7: 端到端回归、文档同步与最终门禁

**Files:**
- Modify: `docs/project-management/` 下对应模块进度（如有登记相关优化项）

- [x] **Step 1: 跑后端完整门禁**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: PASS（23 道门禁全绿）

- [x] **Step 2: 跑前端完整测试与构建**

Run: `cd desktop && npm test && npm run build`
Expected: PASS

- [x] **Step 3: 检查 git diff 确认无敏感信息、无意外修改 `DEFAULT_LIMITS`**

Run: `git diff main -- desktop/src/lib/transcriptWindow.ts`
Expected: 空 diff（未改动已确认参数）
