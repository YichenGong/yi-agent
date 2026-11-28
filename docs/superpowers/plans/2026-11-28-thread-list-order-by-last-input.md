# 侧栏会话列表按「用户最后一次输入时间」排序 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让侧栏会话列表按「用户最后一次输入时间」倒序，用户一发消息该会话就排到最前，而不是等模型把这一轮跑完。

**Architecture:** `ThreadMeta` 新增 `last_input_at`（`#[serde(default)]`，0 = 未知），用 `ThreadMeta::sort_key()` 把「有输入时间就用它、否则回落 `updated_at`」收敛成唯一定义，三处排序（`ThreadStore::list` / `ThreadMetaCache::list_dir` / `collect_pinned`）全部改用它；写入点收敛到 `prepare_turn_core` 与 `turn/interject`；前端补两处刷新触发并把侧栏相对时间改用同一口径。

**Tech Stack:** Rust（`yi-agent-app-server`，tokio + serde + tempfile）、TypeScript（React + vitest + ts-rs 手写 wire 类型）。

## Global Constraints

- 所有 Rust 改动结束后必须 `cd yi-agent-rs && cargo fmt --all`。
- 合并前必须 `cd yi-agent-rs && just ci` 全绿（23 项门禁）。
- 严禁在 `main` 上直接改动；本计划的全部工作在一个 worktree 的 `feat/thread-list-order-by-last-input` 分支内完成。
- `updated_at` 的既有刷新点**一个都不删**（改名 / 换模型 / 回合开始 / 回合结束）。
- 未读判定 `last_completed_at > last_read_at` 不改。
- 置顶分区 `pin_seq` 仍是第一优先，`sort_key` 只用于同一 `pin_seq` 档位内。
- 新增字段的 `#[serde(default)]` 值必须是 `0`（缺省即 `0`），不得用 `Option`。
- 旧 meta（`last_input_at == 0`）必须回落 `updated_at`，升级后不得重排。
- 前端回落必须用 `||`（同时吃 `undefined` 与 `0`），不得用 `??`。
- commit message 不含 `Co-Authored-By`，首行 ≤ 72 字符。

---

## File Structure

**修改：**
- `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` — 字段、`sort_key()`、`mark_input()`、`list()` 排序、`fork_thread` / `rebuild_meta` 字面量、测试
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs` — `list_dir` 排序、测试
- `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs` — `collect_pinned` 排序、`thread_summary_json_with_status` 出 `last_input_at`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs` — `prepare_turn_core` 落盘
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs` — 组长热路径 `deliver_to_lead` 补落盘
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs` — `turn/interject` 落盘
- `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` — `ThreadMeta` 字面量补字段
- 其余 `ThreadMeta` 字面量（`lead.rs` / `lead_memory.rs` / `lead_index.rs` / `side_cold/tests.rs` / `side_conversation/*/tests.rs` / `session_driver_tests.rs` / `server/tests/*.rs` / `yi-agent/src/resume.rs` / `yi-agent/src/session_store.rs`）— 机械补 `last_input_at: 0`
- `desktop/src/lib/protocol.ts` — `ThreadSummary.last_input_at`
- `desktop/src/hooks/useNotificationRouter.ts` — `running` 放宽
- `desktop/src/App.tsx` — `send` 成功后重拉
- `desktop/src/components/ThreadSidebar.tsx` — 时间标签口径（2 处调用点）
- `docs/project-management/yi-agent-app-server.md`、`docs/project-management/desktop.md` — 登记

**测试文件：**
- `thread_store.rs` 的 `mod tests`（内联）
- `meta_cache.rs` 的 `mod tests`（内联）
- `server/tests/thread_index.rs`（`collect_pinned`、`listAll` wire）
- `server/tests/turn.rs`（两个时序测试）
- `desktop/src/hooks/useNotificationRouter.test.ts`
- `desktop/src/App.test.tsx`
- `desktop/src/components/ThreadSidebar.test.tsx`

---

### Task 1: `ThreadMeta.last_input_at` + `sort_key()`（纯数据与定义）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:39-159`（`ThreadMeta` 定义，字段加在 `last_completed_at` 之后）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:176-184`（`impl ThreadMeta`，`is_unread` 之后）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` 的 `mod tests`

**Interfaces:**
- Produces: `ThreadMeta.last_input_at: i64`、`ThreadMeta::sort_key(&self) -> i64`
- Consumes: 无

- [ ] **Step 1: 先写会失败的测试**

在 `thread_store.rs` 的 `mod tests` 里、`list_returns_meta_sorted_by_updated_at_desc` 之后插入：

```rust
    #[test]
    fn sort_key_prefers_last_input_when_present() {
        let mut m = meta("thread-a");
        m.updated_at = 20;
        m.last_input_at = 10;
        assert_eq!(m.sort_key(), 10, "an input stamp outranks updated_at");

        m.last_input_at = 0;
        assert_eq!(
            m.sort_key(),
            20,
            "legacy meta (no input stamp) falls back to updated_at"
        );
    }
```

- [ ] **Step 2: 跑测试确认它失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::tests::sort_key_prefers_last_input_when_present`

Expected: 编译错误 `no field 'last_input_at' on type 'ThreadMeta'`（字段与 `sort_key` 都还不存在）。

- [ ] **Step 3: 加字段**

在 `ThreadMeta` 里、`pub last_completed_at: i64,`（`thread_store.rs:133`）之后插入：

```rust
    /// 用户**最后一次输入**的时间（epoch 毫秒）。`0` = 未知（本字段上线前的旧 meta）。
    ///
    /// 与 `updated_at` 分开记：`updated_at` 在回合**结束**落盘时也会刷新，故它实质是
    /// 「模型最后输出时间」；而侧栏要的是「我最后一次跟它说话的时间」。两者在一轮里
    /// 必然不同（结束晚于开始），这就是「发消息不跳、跑完才跳」的根因。
    /// 旧 meta 缺字段读成 0，由 `sort_key()` 回落 `updated_at`（零迁移）。
    #[serde(default)]
    pub last_input_at: i64,
```

- [ ] **Step 4: 加 `sort_key()`**

在 `impl ThreadMeta` 里、`is_unread` 之后插入：

```rust
    /// 列表排序键。
    ///
    /// **全系统唯一**的列表顺序定义：`ThreadStore::list`、`ThreadMetaCache::list_dir`
    /// 与 `collect_pinned` 都必须用它，缺一处就会有一条列表路径顺序不一致。
    ///
    /// 旧 meta 没有 `last_input_at`（= 0）时回落 `updated_at`，保证升级后既有会话的
    /// 相对顺序不变——不能因为新增字段就让所有旧会话按 id 重排。
    pub fn sort_key(&self) -> i64 {
        if self.last_input_at > 0 {
            self.last_input_at
        } else {
            self.updated_at
        }
    }
```

- [ ] **Step 5: 修三处生产构造点（否则整包编译不过）**

`thread_store.rs:528`（`fork_thread`）与 `thread_store.rs:1828`（`rebuild_meta`）的 `ThreadMeta { ... last_completed_at: 0, ... }` 之后各补一行：

```rust
            last_input_at: 0,
```

`server/turn/start.rs:213`（新会话 meta）同样补：

```rust
        last_input_at: 0,
```

`fork_thread` 的位置还有一个语义说明，加注释：

```rust
            // 新会话的用户输入时间为空：策略同 `last_completed_at`——不继承源会话的
            // 「最后一次说话」，新会话在用户第一次对它说话前不参与排序。
```

- [ ] **Step 6: 修其余测试构造点**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib --no-run 2>&1 | grep -E "^error|missing field" | head -40`

对输出的每一处 `missing field 'last_input_at'`，在其 `ThreadMeta { ... }` 字面量里 `last_completed_at:` 之后补 `last_input_at: 0,`。

**以编译器报错为准，不要凭本清单的记忆（行号会漂）。** 需要改的文件（`grep -rl "last_completed_at: 0" crates/` 的实际结果，共 17 个）：

```
crates/yi-agent-app-server/src/thread_store.rs            # 生产 2 处 + 测试夹具多处
crates/yi-agent-app-server/src/server/turn/start.rs       # 生产 1 处（:213）
crates/yi-agent-app-server/src/side_conversation/source/tests.rs
crates/yi-agent-app-server/src/side_conversation/registry/tests.rs
crates/yi-agent-app-server/src/server/tests/mod.rs
crates/yi-agent-app-server/src/server/tests/thread_index.rs
crates/yi-agent-app-server/src/server/tests/turn.rs
crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs
crates/yi-agent-app-server/src/server/tests/lead.rs
crates/yi-agent-app-server/src/server/session_driver_tests.rs
crates/yi-agent-app-server/src/lead_memory.rs
crates/yi-agent-app-server/src/lead_index.rs
crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs
crates/yi-agent-app-server/src/side_cold/tests.rs
crates/yi-agent-app-server/src/lead.rs
crates/yi-agent/src/session_store.rs
crates/yi-agent/src/resume.rs
```

一次只跑一个 crate，报错条数可控：先 `cargo test -p yi-agent-app-server --lib --no-run`，再
`cargo test -p yi-agent --no-run`（`crates/yi-agent` 的两处，若它依赖 app-server 则一并在前面被带出来）。

- [ ] **Step 7: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::tests::sort_key_prefers_last_input_when_present`

Expected: PASS 1 test。

- [ ] **Step 8: 确认整包仍编译、既有列表测试不变**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::tests::list_`

Expected: PASS（含既有的 `list_returns_meta_sorted_by_updated_at_desc`——此时排序还没改，它必须仍然通过）。

- [ ] **Step 9: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): add ThreadMeta.last_input_at and sort_key"
```

---

### Task 2: `ThreadStore::list()` 改用 `sort_key()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:1065-1069`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 1 的 `ThreadMeta::sort_key()`
- Produces: 无（行为变更）

- [ ] **Step 1: 写会失败的测试**

在 `mod tests` 里、`list_returns_meta_sorted_by_updated_at_desc` 之后插入两个测试：

```rust
    /// 核心判据：排序键是「用户最后一次输入」，不是 `updated_at`。
    ///
    /// 构造：A 的 `updated_at` 更晚（模型刚跑完），但用户更早跟它说话；
    /// B 的 `updated_at` 更早，但用户刚刚跟它说话。用户视角 B 应该排前面。
    /// 回退 `list()` 的 `sort_key()`（改回比 `updated_at`）即红。
    #[test]
    fn list_orders_by_last_input_at_not_updated_at() {
        let (_d, s) = store();

        let mut a = meta("thread-a");
        a.updated_at = 9_000;
        a.last_input_at = 1_000;
        s.create(&a).unwrap();

        let mut b = meta("thread-b");
        b.updated_at = 5_000;
        b.last_input_at = 8_000;
        s.create(&b).unwrap();

        let ids: Vec<String> = s.list().unwrap().into_iter().map(|m| m.thread_id).collect();
        assert_eq!(
            ids,
            vec!["thread-b", "thread-a"],
            "the thread the user spoke to most recently must come first"
        );
    }

    /// 旧 meta（无 `last_input_at`）必须回落到 `updated_at`，升级不得重排。
    ///
    /// 两条都是 0；如果实现改成直接比 `last_input_at`，两者会退化成按
    /// `thread_id` 排序，`thread-new`（updated_at 更大）就不再排第一 —— 即红。
    #[test]
    fn list_falls_back_to_updated_at_for_legacy_meta() {
        let (_d, s) = store();
        for (id, updated) in [("thread-old", 10), ("thread-new", 30)] {
            let mut m = meta(id);
            m.updated_at = updated;
            m.last_input_at = 0;
            s.create(&m).unwrap();
        }
        let ids: Vec<String> = s.list().unwrap().into_iter().map(|m| m.thread_id).collect();
        assert_eq!(
            ids,
            vec!["thread-new", "thread-old"],
            "legacy meta must keep the updated_at order"
        );
    }
```

- [ ] **Step 2: 跑测试确认第一个失败、第二个通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::tests::list_orders_by_last_input_at_not_updated_at thread_store::tests::list_falls_back_to_updated_at_for_legacy_meta`

Expected: `list_orders_by_last_input_at_not_updated_at` FAIL（断言拿到 `["thread-a", "thread-b"]`）；`list_falls_back_to_updated_at_for_legacy_meta` PASS（回落行为本来就等价于旧实现）。

- [ ] **Step 3: 改排序**

把 `thread_store.rs:1065-1069` 的：

```rust
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
```

改成：

```rust
        out.sort_by(|a, b| {
            b.sort_key()
                .cmp(&a.sort_key())
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
```

并同步函数文档注释（`thread_store.rs:1042`）：

```rust
    /// 列出所有 thread 的 meta，按 [`ThreadMeta::sort_key`] 降序（用户最后一次输入
    /// 时间；旧 meta 回落 `updated_at`）。
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::tests::list`

Expected: PASS（含既有的 `list_returns_meta_sorted_by_updated_at_desc`——它构造的 meta 都是 `last_input_at == 0`，走回落分支，语义不变）。

- [ ] **Step 5: 跑整个 `thread_store::tests` 确认没有连带破坏**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::`

Expected: PASS 全部。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "fix(app-server): order thread list by last_input_at"
```

---

### Task 3: `ThreadMetaCache::list_dir` 也改用 `sort_key()`

> **这一条是 `thread/listAll` 的真实排序路径。漏掉它，桌面与 iOS 主列表完全不受 Task 2 影响。**

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs:186-190`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 1 的 `ThreadMeta::sort_key()`
- Produces: 无

- [ ] **Step 1: 写会失败的测试**

在 `meta_cache.rs` 的 `mod tests` 里、`first_list_reads_disk_and_sorts_by_updated_at_desc_then_id_asc`
之后插入。复用已有的 `meta(id, updated_at, title)` 夹具（`meta_cache.rs:292`）写一份带
`last_input_at` 的 meta：

```rust
    /// 写一份带 `last_input_at` 的 meta。复用 `meta()` 夹具，只覆盖该字段——
    /// 不另造一份完整字面量，否则以后每加一个字段都要改两处。
    fn write_meta_with_input(dir: &Path, id: &str, updated_at: i64, last_input_at: i64) {
        std::fs::create_dir_all(dir).unwrap();
        let mut m = meta(id, updated_at, id);
        m.last_input_at = last_input_at;
        std::fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
    }

    /// `thread/listAll` 走这里，不走 `ThreadStore::list()`。
    ///
    /// 只改 `list()` 不改这里时，主列表顺序完全不变——这正是本设计要求
    /// 三处排序收敛的原因。回退 `list_dir` 的 `sort_key()` 即红。
    #[test]
    fn list_dir_orders_by_last_input_at() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path();
        // a: updated_at 很新、输入很早；b: updated_at 很旧、输入很新。
        write_meta_with_input(threads, "thread-a", 9_000, 1_000);
        write_meta_with_input(threads, "thread-b", 5_000, 8_000);

        let cache = ThreadMetaCache::new();
        let metas = cache.list_dir(threads).unwrap();
        assert_eq!(
            ids(&metas),
            vec!["thread-b", "thread-a"],
            "the cached listing must use the same order as ThreadStore::list"
        );
    }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib meta_cache::tests::list_dir_orders_by_last_input_at`

Expected: FAIL，断言拿到 `["thread-a", "thread-b"]`。

- [ ] **Step 3: 改排序**

把 `meta_cache.rs:186-190` 的：

```rust
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
```

改成：

```rust
        out.sort_by(|a, b| {
            b.sort_key()
                .cmp(&a.sort_key())
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
```

同步 `list_dir` 的文档注释（`meta_cache.rs:79-81`）：

```rust
    /// 列出 `threads_dir` 下的全部 meta，语义与 `ThreadStore::list()` 逐字一致：
    /// 只认 `*.meta.json`、损坏文件打一行 stderr 后跳过、按
    /// `(sort_key desc, thread_id asc)` 排序。
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib meta_cache::`

Expected: PASS 全部（既有 `first_list_reads_disk_and_sorts_by_updated_at_desc_then_id_asc` 构造的 meta 都是 `last_input_at == 0`，走回落，不受影响）。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "fix(app-server): use sort_key in meta cache listing"
```

---

### Task 4: `collect_pinned` 的第二排序键改用 `sort_key()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs:539-560`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

**Interfaces:**
- Consumes: Task 1 的 `ThreadMeta::sort_key()`
- Produces: 无

- [ ] **Step 1: 写会失败的测试**

在 `server/tests/thread_index.rs` 末尾插入（纯函数级，不需要起 server）：

```rust
/// 置顶分区内部也必须按「用户最后一次输入」排序，且 `pin_seq` 仍是第一优先。
///
/// 回退 `collect_pinned` 的第二键（改回比 `updated_at`）即红；把 `pin_seq`
/// 从第一优先降级同样红（那是另一条不该被牵连的契约）。
#[test]
fn collect_pinned_orders_by_last_input_inside_the_pinned_partition() {
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path();
    let store = crate::thread_store::ThreadStore::new(workdir);

    // 带置顶档位写一条 meta。`cwd` 必须是 workdir 本身，否则
    // `ThreadStore::new(path).list()` 不会在它下面找到这条。
    let mk = |id: &str, pin: i64, updated: i64, input: i64| {
        let mut m = thread_store::ThreadMeta {
            thread_id: id.to_string(),
            cwd: workdir.to_string_lossy().into_owned(),
            model: "m".into(),
            created_at: 1,
            updated_at: updated,
            title: Some(id.to_string()),
            permission_mode: thread_store::ThreadMode::Normal,
            pin_seq: Some(pin),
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
            last_input_at: input,
            forked_from: None,
            sandbox_baseline: None,
        };
        store.create(&m).unwrap();
    };

    // 同一 pin 档位：按输入时间，不按 updated_at。
    mk("thread-late-input", 5, 9_000, 1_000);
    mk("thread-recent-input", 5, 5_000, 8_000);
    // 更高 pin 档位：必须排在最前，无论输入时间多早。
    mk("thread-top", 9, 1_000, 500);

    let idx = crate::workspace_index::WorkspaceIndex::new(dir.path().join("workspaces.json"));
    idx.add(workdir).unwrap();

    let ids: Vec<String> = collect_pinned(&idx)
        .into_iter()
        .map(|m| m.thread_id)
        .collect();
    assert_eq!(
        ids,
        vec!["thread-top", "thread-recent-input", "thread-late-input"],
        "pin_seq stays first, then last_input_at"
    );
}
```

> `collect_pinned` 与 `thread_store` 都已由 `use super::*` 带入（`tests/mod.rs` 顶层已
> `use crate::server::*` / `use crate::thread_store`）。若 `thread_store::` 路径不解析，
> 改用 `crate::thread_store::`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib collect_pinned_orders_by_last_input_inside_the_pinned_partition`

Expected: FAIL，拿到 `["thread-top", "thread-late-input", "thread-recent-input"]`。

- [ ] **Step 3: 改排序**

把 `thread_index.rs:553-558` 的：

```rust
    out.sort_by(|a, b| {
        b.pin_seq
            .cmp(&a.pin_seq)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
```

改成：

```rust
    out.sort_by(|a, b| {
        b.pin_seq
            .cmp(&a.pin_seq)
            .then_with(|| b.sort_key().cmp(&a.sort_key()))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
```

同步文档注释（`thread_index.rs:539-540`）：

```rust
/// 跨工作目录收集已置顶的 thread meta，按置顶分区契约排序：
/// `pin_seq` 降序（越大越靠前），[`ThreadMeta::sort_key`] 降序，`thread_id` 升序。
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib collect_pinned`

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "fix(app-server): order pinned threads by last_input_at"
```

---

### Task 5: `ThreadStore::mark_input`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`（`mark_turn_completed` 之后，约 `:1436`）
- Test: `thread_store.rs` 的 `mod tests`

**Interfaces:**
- Produces: `ThreadStore::mark_input(&self, id: &str) -> io::Result<Option<i64>>`（`None` = 未知 thread / meta 不可读）
- Consumes: `update_meta_with`、`now_millis`

- [ ] **Step 1: 写会失败的测试**

在 `mod tests` 里插入：

```rust
    #[test]
    fn mark_input_is_monotonic_and_no_op_for_unknown_id() {
        let (_d, s) = store();
        s.create(&meta("thread-a")).unwrap();

        let first = s.mark_input("thread-a").unwrap().expect("known thread");
        assert!(first > 0, "an input stamp must be a real timestamp");

        // 把盘上的值回拨到更早，再标记一次：必须取 max，不得倒退。
        s.update_meta("thread-a", |m| m.last_input_at = first - 1_000)
            .unwrap();
        let second = s.mark_input("thread-a").unwrap().expect("known thread");
        assert!(
            second >= first,
            "last_input_at must never move backwards: {second} < {first}"
        );

        // 未知 id：`Ok(None)`，且不得凭空造出 meta 文件。
        assert!(s.mark_input("thread-missing").unwrap().is_none());
        assert!(
            !s.meta_path("thread-missing").exists(),
            "marking an unknown thread must not create a meta file"
        );
    }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::tests::mark_input_is_monotonic_and_no_op_for_unknown_id`

Expected: 编译错误 `no method named 'mark_input'`。

- [ ] **Step 3: 实现**

在 `mark_turn_completed`（`thread_store.rs:1423-1435`）之后插入：

```rust
    /// 记录一次**用户输入**（回合开始或中途追加），返回写入后的值。
    ///
    /// 与 [`Self::mark_turn_completed`] 同口径：取 `max(旧值, now)`，故乱序调用、
    /// 时钟回拨、同一轮的两条路径都走一遍，都不会让排序键倒退。
    ///
    /// 有意**不**刷新 `updated_at`：那个字段的语义是「会话最近活跃」，仍被
    /// `lead_loop` 的唤醒判据与其它读取方使用，混合进来只会让两处语义都失真。
    ///
    /// 返回 `None` 表示 thread 不存在或 meta 不可读。
    pub fn mark_input(&self, id: &str) -> io::Result<Option<i64>> {
        let mut new_value = 0;
        let updated = self.update_meta_with(id, |meta| {
            let next = meta.last_input_at.max(now_millis());
            let advanced = next != meta.last_input_at;
            meta.last_input_at = next;
            new_value = meta.last_input_at;
            advanced
        })?;
        Ok(updated.map(|_| new_value))
    }
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store::tests::mark_input`

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): add ThreadStore::mark_input"
```

---

### Task 6: 在 `prepare_turn_core` 与组长热路径 `deliver_to_lead` 里落盘

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs:270-280`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs:639-667`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- Consumes: Task 5 的 `ThreadStore::mark_input`、`ThreadSession.store`
- Produces: 无（副作用）

- [ ] **Step 1: 写会失败的测试**

在 `server/tests/turn.rs` 末尾插入：

```rust
/// **客户端收到 `turn/started` 时，`last_input_at` 必须已经在盘上。**
///
/// 这是「发完消息立刻重拉列表就能读到新顺序」的唯一保证：如果落盘点被挪到
/// 响应之后、或挪到 driver 里，客户端收到 `turn/started` 再拉列表就会读到旧值，
/// 侧栏于是要等下一轮才跳。把落盘从 `prepare_turn_core` 移到别处即红。
#[tokio::test(flavor = "multi_thread")]
async fn turn_started_arrives_after_last_input_at_is_persisted() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 800, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hello" }] },
        })
        .to_string(),
    )
    .await;

    // 精确卡在 `turn/started` 到达的那一刻读磁盘——后面发生的任何写入都不算数。
    let started = read_notification(&mut h, "turn/started").await;
    assert_eq!(started["params"]["thread_id"].as_str(), Some(tid.as_str()));

    let meta = read_meta(dir.path(), &tid);
    assert!(
        meta["last_input_at"].as_i64().unwrap_or(0) > 0,
        "last_input_at must already be on disk when turn/started arrives: {meta}"
    );

    h.shutdown().await;
}

/// **回合结束的 `touch` 不得再推动排序键。**
///
/// 这是「钉住回合结束不再重排」的反向判据：排序键只在输入时刻写一次，
/// 否则窗口长时间的会话仍会在跑完时跳回最前，正是要修的旧行为。
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_turn_does_not_bump_last_input_at() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 810, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hello" }] },
        })
        .to_string(),
    )
    .await;
    let _ = read_notification(&mut h, "turn/started").await;
    let at_input = read_meta(dir.path(), &tid)["last_input_at"]
        .as_i64()
        .expect("stamped at turn start");

    // 同一轮继续读到 `turn/completed`，再轮询等落盘彻底完成——不能另起一轮
    // （那会撞 `TurnInProgress`，且新的一轮本该再写一次排序键），也不用固定 sleep。
    h.read_until_turn_completed().await;
    let deadline = std::time::Instant::now() + EVENT_WAIT;
    let after = loop {
        let meta = read_meta(dir.path(), &tid);
        if meta["last_completed_at"].as_i64().unwrap_or(0) > 0 {
            break meta;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the turn must finish persisting last_completed_at within EVENT_WAIT: {meta}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert_eq!(
        after["last_input_at"].as_i64(),
        Some(at_input),
        "finishing a turn must not move the ordering key: {after}"
    );

    h.shutdown().await;
}
```

- [ ] **Step 2: 跑测试确认两个都失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib turn_started_arrives_after_last_input_at_is_persisted a_finished_turn_does_not_bump_last_input_at`

Expected: `turn_started_arrives_after_last_input_at_is_persisted` FAIL（`last_input_at` 为 0）；`a_finished_turn_does_not_bump_last_input_at` FAIL（`expect("stamped at turn start")` panic，同样是 0）。

- [ ] **Step 3: 在占位块内落盘**

把 `server/turn/mod.rs:270-279` 的占位块：

```rust
    // 占位(复制成功之后)。
    {
        let Some(session) = threads.get_mut(&thread_id) else {
            return Err(TurnPrepareError::UnknownThread(thread_id));
        };
        if session.active_turn_id.is_some() {
            return Err(TurnPrepareError::TurnInProgress(thread_id));
        }
        session.active_turn_id = Some(turn_id.clone());
    }
```

改成：

```rust
    // 占位(复制成功之后)。
    let store = {
        let Some(session) = threads.get_mut(&thread_id) else {
            return Err(TurnPrepareError::UnknownThread(thread_id));
        };
        if session.active_turn_id.is_some() {
            return Err(TurnPrepareError::TurnInProgress(thread_id));
        }
        session.active_turn_id = Some(turn_id.clone());
        Arc::clone(&session.store)
    };
    // 记录「用户最后一次输入」——侧栏排序键。
    //
    // **必须在这里**，有两个理由：
    // 1. 本函数是 `turn/start`（RPC）、看板 `launch`、组长投递三条起轮路径的
    //    唯一汇聚点；放在任何调用方都会漏掉另外两条。
    // 2. 必须在占位**之后**：之前的所有失败返回（未知会话 / 撞上在跑的轮 /
    //    附件或图片不可用）都不该算「用户输入有效」。占位之后到返回之间没有
    //    任何失败点，故「占位成功 ⇔ 这一轮真的会起」。
    //
    // 同步落盘、且在所有帧发出之前完成，因此客户端收到 `turn/started` 再重拉
    // 列表绝不读到旧顺序。写失败不阻断起轮（与 `touch` 同口径）。
    if let Err(e) = store.mark_input(&thread_id) {
        eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
    }
```

- [ ] **Step 3b: 补组长热路径 `deliver_to_lead`（`launcher.rs:639-667`）**

`deliver_to_lead` 在组长已在线时直接 `session.prompt_tx.send(...)` 返回，绕过 `prepare_turn_core`。
把 `launcher.rs:663-666` 的：

```rust
            return match send {
                Ok(()) => Ok(target.thread_id),
                Err(_) => Err(anyhow::anyhow!("lead driver is gone")),
            };
```

改成：

```rust
            return match send {
                Ok(()) => {
                    // 组长热路径绕过 `prepare_turn_core`；按方案 B 补记排序键。
                    if let Err(e) = session.store.mark_input(&target.thread_id) {
                        eprintln!(
                            "[app-server] failed to record last_input_at for {}: {e}",
                            target.thread_id
                        );
                    }
                    Ok(target.thread_id)
                }
                Err(_) => Err(anyhow::anyhow!("lead driver is gone")),
            };
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib turn_started_arrives_after_last_input_at_is_persisted a_finished_turn_does_not_bump_last_input_at`

Expected: PASS 2 tests。

- [ ] **Step 5: 确认看板/驱动路径也覆盖（回归）**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib the_launcher_starts_a_registered_session_with_a_title_and_a_first_turn a_launch_action_records_the_driver_origin_and_still_starts_a_turn`

Expected: PASS 2 tests（`session_driver_tests.rs:187` / `:595`）。它们走 `launcher` →
`prepare_turn_core`，故自动带上新写入点；这一跑是为了确认没有引入回归。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): stamp last_input_at in prepare_turn_core"
```

---

### Task 7: `turn/interject` 投递成功后落盘

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs:162-190`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- Consumes: Task 5 的 `ThreadStore::mark_input`
- Produces: 无

- [ ] **Step 1: 写会失败的测试**

在 `server/tests/turn.rs` 末尾插入。复用已有的 `GatedToolProvider` 夹具（`:1798` 附近，`conversation_calls` + `entered`/`release` 两个 `Notify` + `later_messages`）：

```rust
/// 中途追加也是「用户输入」，同样要把会话顶到最前。
///
/// `turn/interject` 不开新轮、不发 `turn/started` 也不重推 `running`，前端只靠 `send` 成功分支重拉；
/// 它——只有服务端这个写入点能让它参与排序。删掉本次落盘即红。
#[tokio::test(flavor = "multi_thread")]
async fn interjecting_records_last_input_at() {
    let dir = tempfile::TempDir::new().unwrap();
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // `gated_lead_factory`（`tests/mod.rs:2584`）只做一件事：把 provider 包进
    // `build_test_agent_with_provider`。名字带 lead 但逻辑与组长无关，直接复用，
    // 不另写一个同形闭包。
    let mut h = Harness::with_config(
        cfg,
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
    );
    let tid = start_thread(&mut h).await;

    // 起一轮并等它进到 provider 调用（即 `active_turn_id` 已占、turn 在跑）。
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 820, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "first" }] },
        })
        .to_string(),
    )
    .await;
    let _ = read_notification(&mut h, "turn/started").await;
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the turn must reach the provider");

    let before = read_meta(dir.path(), &tid)["last_input_at"]
        .as_i64()
        .expect("stamped by turn/start");
    // 让时间戳确实能前进：毫秒精度下同一次 tick 内两次写入可能相等。
    tokio::time::sleep(Duration::from_millis(5)).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 821, "method": "turn/interject",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "mid" }] },
        })
        .to_string(),
    )
    .await;
    let accepted = read_response(&mut h, 821).await;
    assert!(
        accepted.get("error").is_none(),
        "the interjection must be accepted: {accepted}"
    );

    let after = read_meta(dir.path(), &tid)["last_input_at"]
        .as_i64()
        .expect("still stamped");
    assert!(
        after > before,
        "an interjection is user input and must advance the ordering key: {after} <= {before}"
    );

    provider.release.notify_waiters();
    h.shutdown().await;
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib interjecting_records_last_input_at`

Expected: FAIL，`after == before`（`turn/interject` 目前不写 `last_input_at`）。

- [ ] **Step 3: 在投递成功后落盘**

把 `rpc/turn.rs:162-186` 的：

```rust
            let interjection_id = format!("interject-{}-{}", turn_id, uuid::Uuid::new_v4());
            if tx
                .send(InterjectionRequest {
                    turn_id: turn_id.clone(),
                    interjection_id: interjection_id.clone(),
                    text,
                })
                .await
                .is_err()
            {
                // driver 已退出:没有接收方,按"没有活跃 turn"报。
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::not_running()),
                )
                .await?;
                return Ok(Flow::Continue);
            }
```

改成（只在 `send` 成功后加落盘，失败分支原样保留）：

```rust
            let interjection_id = format!("interject-{}-{}", turn_id, uuid::Uuid::new_v4());
            if tx
                .send(InterjectionRequest {
                    turn_id: turn_id.clone(),
                    interjection_id: interjection_id.clone(),
                    text,
                })
                .await
                .is_err()
            {
                // driver 已退出:没有接收方,按"没有活跃 turn"报。
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::not_running()),
                )
                .await?;
                return Ok(Flow::Continue);
            }
            // 中途追加也是「用户输入」：让这条会话立刻排到侧栏最前。
            //
            // 这条路径**不发 `turn/started`**（不开新轮，只是往在途回合里追加），
            // 故前端那两处刷新触发都覆盖不到它——排序信号只能由服务端在这里落盘。
            // 失败不写：`send` 已经失败说明 driver 不在了，这一句没有送达。
            if let Some(session) = state.threads.get(&thread_id)
                && let Err(e) = session.store.mark_input(&thread_id)
            {
                eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
            }
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib interjecting_records_last_input_at`

Expected: PASS。

- [ ] **Step 5: 确认既有的 interject 语义没被破坏**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib interject`

Expected: PASS 全部（含 `a_foreground_request_makes_the_background_turn_yield`）。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): stamp last_input_at on interjection"
```

---

### Task 8: wire 出 `last_input_at`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs:729-749`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

**Interfaces:**
- Produces: wire 字段 `last_input_at`（`thread/list` / `thread/listAll` / `collect_pinned` 同时生效）
- Consumes: Task 1 的字段

- [ ] **Step 1: 写会失败的测试**

在 `server/tests/thread_index.rs` 里、`list_all_reports_the_read_watermarks` 之后插入：

```rust
/// 排序键必须随列表下发，否则客户端无法解释顺序、也无法把相对时间显示对齐。
#[tokio::test(flavor = "multi_thread")]
async fn list_all_reports_last_input_at() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let listed = list_all(&mut h).await;
    assert_eq!(
        watermark_of(&listed, &tid, "last_input_at"),
        0,
        "a fresh thread has no user input yet: {listed}"
    );

    run_a_turn_and_wait_for_persist(&mut h, dir.path(), &tid, "hello").await;
    let listed = list_all(&mut h).await;
    assert!(
        watermark_of(&listed, &tid, "last_input_at") > 0,
        "a turn stamps the user's input time: {listed}"
    );

    h.shutdown().await;
}

/// 顺序也要经 wire 体现出来（不能只有字段、顺序还是旧的）。
///
/// 刻意**不**靠「跑两轮再比先后」：两轮间隔可能小于 `updated_at` 的毫秒精度，
/// 那样新旧两种排序都会给出同一个结果，测试会恒真。这里直接落两条 meta，
/// 让 `updated_at` 与 `last_input_at` 的先后**相反**，结论唯一确定。
#[tokio::test(flavor = "multi_thread")]
async fn list_all_orders_by_last_input_at() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // 让目录先进入工作区索引，`thread/listAll` 才会扫到它。
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let _ = start_thread(&mut h).await;

    let store = crate::thread_store::ThreadStore::new(dir.path());
    let mk = |id: &str, updated: i64, input: i64| {
        let mut m = crate::thread_store::ThreadMeta {
            thread_id: id.to_string(),
            cwd: dir.path().to_string_lossy().into_owned(),
            model: "m".into(),
            created_at: 1,
            updated_at: updated,
            title: Some(id.to_string()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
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
            last_input_at: input,
            forked_from: None,
            sandbox_baseline: None,
        };
        m.thread_id = id.to_string();
        store.create(&m).unwrap();
    };
    // `thread-old-input` 的 updated_at 更新（模型刚跑完），但用户早已不再说话；
    // `thread-fresh-input` 的 updated_at 更旧，但用户刚刚说话 ⇒ 它必须排前。
    mk("thread-old-input", 9_000, 1_000);
    mk("thread-fresh-input", 5_000, 8_000);

    let listed = list_all(&mut h).await;
    let order: Vec<String> = listed["result"]["groups"]
        .as_array()
        .expect("thread/listAll must answer with groups")
        .iter()
        .flat_map(|g| g["threads"].as_array().cloned().unwrap_or_default())
        .map(|t| t["thread_id"].as_str().unwrap().to_string())
        .collect();
    let pos = |id: &str| order.iter().position(|x| x == id).expect("listed");
    assert!(
        pos("thread-fresh-input") < pos("thread-old-input"),
        "the thread with the newest user input must come first: {order:?}"
    );

    h.shutdown().await;
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib list_all_reports_last_input_at list_all_orders_by_last_input_at`

Expected:

- `list_all_reports_last_input_at`：FAIL，`watermark_of` 在 `find_listed(...)["last_input_at"]` 上 panic（字段尚未经 wire 输出）。
- `list_all_orders_by_last_input_at`：PASS（`meta_cache::list_dir` 的排序已在 Task 3 改完，本条是 `thread/listAll` 端到端顺序回归断言，不要求此处先红）。

- [ ] **Step 3: 加 wire 字段**

在 `thread_index.rs:740` 的 `"updated_at": m.updated_at,` 之后插入：

```rust
        // 侧栏排序键（用户最后一次输入时间）。客户端据此把相对时间显示与
        // 服务端顺序对齐；`0` = 旧 meta，客户端须回落 `updated_at`。
        "last_input_at": m.last_input_at,
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib list_all_reports_last_input_at list_all_orders_by_last_input_at`

Expected: PASS 2 tests。

- [ ] **Step 5: 跑既有列表测试确认零回归**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib -- list_all thread_list thread_ops`

Expected: PASS。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): expose last_input_at on the wire"
```

---

### Task 9: 前端类型与侧栏时间标签

**Files:**
- Modify: `desktop/src/lib/protocol.ts:120-171`
- Modify: `desktop/src/components/ThreadSidebar.tsx:40-53`（`sidebarAge`）、`:1200`、`:1482`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: Task 8 的 wire 字段
- Produces: `ThreadSummary.last_input_at?: number | null`

- [ ] **Step 1: 写会失败的测试**

在 `ThreadSidebar.test.tsx` 末尾的 `describe("ThreadSidebar relative time", ...)` 块内、
`still renders a normal age` 之后插入：

```tsx
  /**
   * 排序键换成 `last_input_at` 之后，显示口径必须跟着换。
   *
   * 不换的话会出现「显示 1 分钟前的排在显示 5 分钟前的下面」——顺序与显示
   * 自相矛盾，用户会认为排序坏了。回退 `sidebarAge(t.updated_at)` 即红。
   */
  it("prefers last_input_at for the row age", () => {
    const now = Date.now();
    const { container } = renderSidebar({
      groups: [
        {
          workspace: "/work/projA",
          exists: true,
          threads: [
            {
              ...thread("1", "fresh", "/work/projA"),
              // 模型 5 分钟前才收尾，但用户 1 分钟前说过话 ⇒ 显示 1m。
              updated_at: now - 5 * 60_000,
              last_input_at: now - 60_000,
            },
          ],
        },
      ],
    });
    expect(container.textContent).toContain("1m");
    expect(container.textContent).not.toContain("5m");
  });

  it("falls back to updated_at when last_input_at is missing or zero", () => {
    const now = Date.now();
    const base = { ...thread("1", "legacy", "/work/projA"), updated_at: now - 5 * 60_000 };
    const { container } = renderSidebar({
      groups: [{ workspace: "/work/projA", exists: true, threads: [base] }],
    });
    expect(container.textContent).toContain("5m");
    cleanup();

    // 新服务端对旧 meta 发的是数值 0：`??` 不会回落，`||` 才会。
    const { container: zero } = renderSidebar({
      groups: [
        { workspace: "/work/projA", exists: true, threads: [{ ...base, last_input_at: 0 }] },
      ],
    });
    expect(zero.textContent).toContain("5m");
  });
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "prefers last_input_at for the row timestamp"`

Expected: FAIL（渲染的是 5m 而非 1m）。

- [ ] **Step 3: 加类型**

在 `protocol.ts` 的 `ThreadSummary` 里、`last_completed_at` 之后插入：

```ts
  /**
   * 用户**最后一次输入**的时间（epoch 毫秒），**侧栏排序键**。
   *
   * 与 `updated_at` 分开：`updated_at` 实质是「模型最后输出时间」，而这一列
   * 要回答的是「我最后一次跟它说话是什么时候」。`0` 或缺失 = 旧服务端/旧 meta，
   * 必须回落 `updated_at`（用 `||`，不能用 `??`）。
   */
  last_input_at?: number | null;
```

- [ ] **Step 4: 改 `sidebarAge` 的入参语义并更新两处调用**

把 `ThreadSidebar.tsx:40-53` 的：

```tsx
function sidebarAge(updatedAt: number): string {
  const label = formatRelativeTime(updatedAt);
  return label === RELATIVE_TIME_UNKNOWN ? "" : label;
}
```

改成：

```tsx
function sidebarAge(t: ThreadSummary): string {
  // 排序键与服务端一致：有输入时间就用它，否则回落 `updated_at`。
  // 必须用 `||`：旧服务端不发该字段（undefined）与新服务端对旧 meta 发 0
  // 都要回落，`??` 只处理前者。
  const at = t.last_input_at || t.updated_at;
  const label = formatRelativeTime(at);
  return label === RELATIVE_TIME_UNKNOWN ? "" : label;
}
```

两处调用点（`:1200`、`:1482`）的 `{sidebarAge(t.updated_at)}` 改成 `{sidebarAge(t)}`。

- [ ] **Step 5: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`

Expected: PASS 全部（含既有的「时间未知不显示天数」用例）。

- [ ] **Step 6: 提交**

```bash
git add -A && git commit -m "feat(desktop): show last_input_at in the sidebar row age"
```

---

### Task 10: 前端两处列表刷新触发

**Files:**
- Modify: `desktop/src/hooks/useNotificationRouter.ts:207-219`（放宽 running 条件）
- Modify: `desktop/src/App.tsx:3486-3491`（`send` 成功分支）
- Test: `desktop/src/hooks/useNotificationRouter.test.ts`、`desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: Task 6 / 7 的服务端落盘时序
- Produces: 无

- [ ] **Step 1: 写会失败的测试（路由层）**

`useNotificationRouter.test.ts` 的 `harness()` 把 `sess` 直接写成内联字面量（`:55-62`），
`refreshThreads: () => {}` 无法断言。先把它提成变量、允许注入、并随返回值暴露：

把该处的：

```ts
  const router = createNotificationRouter({
    activeSlotRef: { current: LOCAL_SLOT },
    sess: {
      groupsRef: { current: [] },
      pinnedRef: { current: [] },
      currentIdRef: { current: "t1" },
      refreshThreads: () => {},
    } as never,
```

改成：

```ts
  const sess = {
    groupsRef: { current: [] as WorkspaceGroup[] },
    pinnedRef: { current: [] as ThreadSummary[] },
    currentIdRef: { current: "t1" },
    refreshThreads: vi.fn(),
  };
  const router = createNotificationRouter({
    activeSlotRef: { current: LOCAL_SLOT },
    sess: sess as never,
```

并把 `harness()` 的返回值（`:88`）改成 `return { trace, railStore, handlers, connection, client, router, sess };`
（`WorkspaceGroup` / `ThreadSummary` 从 `../lib/protocol` 导入，若该文件尚未导入则补上 type import）。

然后在文件里插入用例：

```ts
  /**
   * 任何端发起 `turn/start` 或看板驱动轮启动时，服务端都会经 `Delivery::List`
   * 全端推 `thread/status/updated(running)`。旧条件要求「该 thread 还不在列表里」，
   * 于是已知会话起轮时不重拉——顺序滞后到 turn/completed。
   */
  it("re-lists threads when a known thread starts running", () => {
    const { handlers, sess } = harness();
    sess.groupsRef.current = [
      { workspace: "/w", exists: true, threads: [{ thread_id: "t1" } as never] },
    ];

    handlers.notification!({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });

    expect(sess.refreshThreads).toHaveBeenCalled();
  });
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useNotificationRouter.test.ts -t "re-lists threads when a known thread starts running"`

Expected: FAIL（`refreshThreads` 未被调用）。

- [ ] **Step 3: 放宽 `running` 的重拉条件**

把 `useNotificationRouter.ts:207-219` 的：

```ts
        if (
          n.method === "thread/status/updated" &&
          n.params.status === "running" &&
          !sess.groupsRef.current.some((g) =>
            g.threads.some((t) => t.thread_id === n.params.thread_id),
          ) &&
          !sess.pinnedRef.current.some(
            (t) => t.thread_id === n.params.thread_id,
          )
        ) {
          void sess.refreshThreads();
        }
```

改成：

```ts
        if (n.method === "thread/status/updated" && n.params.status === "running") {
          // 起轮即重拉：**所有**客户端都会收到这条帧（`Delivery::List`），
          // 而侧栏顺序的键是「用户最后一次输入」，起轮正是它变化的时刻。
          //
          // 不再要求「该 thread 还不在列表里」：看板/远端起轮时 `turn/started`
          // 按订阅过滤（`Delivery::Content`），只有这条帧能全端覆盖；也刻意不在
          // `turn/started` 上重复触发（否则一次发送并发打出多余请求，且绝不能在
          // `turn/started` 上提前 return 跳过 `store.applyNotification`）。
          // `thread/listAll` 走 `ThreadMetaCache`（按 mtime+len 命中），代价可接受。
          void sess.refreshThreads();
        }
```

- [ ] **Step 4: 跑路由测试确认通过**

Run: `cd desktop && npx vitest run src/hooks/useNotificationRouter.test.ts`

Expected: PASS 全部。

- [ ] **Step 5: 写 App 层的发送后重拉测试（成功重拉 + 失败不重拉）**

在 `App.test.tsx` 里、`still uses turn/start when the thread is idle` 之后插入：

```tsx
  /**
   * 发完消息立刻重排：不等 `turn/completed`，也不依赖 `running` 通知
   * （`turn/interject` 时会话已在 running，不再重推）。
   * 服务端在 `prepare_turn_core` / `turn/interject` 里就落了盘，响应返回时新顺序已可读。
   */
  it("re-lists threads right after a successful send", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const listAllCount = () =>
      clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    const before = listAllCount();
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    await waitFor(() => expect(listAllCount()).toBeGreaterThan(before));
  });

  it("does not re-list threads when send fails", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const origRequest = clients[0].request.bind(clients[0]);
    clients[0].request = async (method: string, params?: unknown) => {
      if (method === "turn/start") throw { code: -32010, message: "turn in progress" };
      return origRequest(method, params);
    };
    const listAllCount = () =>
      clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    const before = listAllCount();
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    await waitFor(() => expect(screen.getByText(/turn in progress/i)).toBeTruthy());
    expect(listAllCount()).toBe(before);
  });
```

> 计数照抄本文件既有写法（`:974` 用 `clients[0].requests.filter((r) => r.method === "thread/listAll").length`），
> 不要新造 helper。

- [ ] **Step 6: 跑确认失败**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "re-lists threads right after a successful send"`

Expected: FAIL。

- [ ] **Step 7: 在 `send` 成功分支加重拉**

把 `App.tsx:3486-3491` 的：

```tsx
        // 成功才清空该会话的待发附件（本地路径），服务端已把它们落库。
        setPending((prev) => ({ ...prev, [id]: [] }));
        if (store.peek(id)?.draft === text) store.setDraft(id, "");
        force(v => v + 1);
        return true;
```

改成：

```tsx
        // 成功才清空该会话的待发附件（本地路径），服务端已把它们落库。
        setPending((prev) => ({ ...prev, [id]: [] }));
        if (store.peek(id)?.draft === text) store.setDraft(id, "");
        // 侧栏顺序的键是「用户最后一次输入」，服务端在 `prepare_turn_core` /
        // `turn/interject` 里就落了盘，此刻重拉即读到新顺序（尤其 `turn/interject`
        // 时会话已在 running，不再重推 `thread/status/updated`）。
        void sess.refreshThreads();
        force(v => v + 1);
        return true;
```

- [ ] **Step 8: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "re-lists threads right after a successful send|does not re-list threads when send fails"`

Expected: PASS 2 tests。

- [ ] **Step 9: 提交**

```bash
git add -A && git commit -m "feat(desktop): re-list threads as soon as a turn starts"
```

---

### Task 11: 全量验收、`just ci`、文档同步

**Files:**
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`

**Interfaces:**
- Consumes: Task 1-10 全部
- Produces: 无

- [ ] **Step 1: 跑后端全量测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib`

Expected: 全绿，且总数 ≥ 既有的 1000+。

- [ ] **Step 2: 跑前端全量**

Run: `cd desktop && npx vitest run && npx tsc --noEmit`

Expected: 全绿，`tsc` 无报错。

- [ ] **Step 3: 格式与门禁**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`

Expected: 23 项全绿。

- [ ] **Step 4: 变异自检（确认测试真的能抓到）**

逐条手工回退并跑对应测试，确认变红后恢复：

1. `thread_store.rs` 的 `list()` 排序键改回 `updated_at` ⇒ `list_orders_by_last_input_at_not_updated_at` 红。
2. `meta_cache.rs` 的 `list_dir` 排序键改回 `updated_at` ⇒ `list_dir_orders_by_last_input_at` 红。
3. 删掉 `prepare_turn_core` 的 `store.mark_input` ⇒ `turn_started_arrives_after_last_input_at_is_persisted` 红。
4. 删掉 `rpc/turn.rs` 的 `mark_input` ⇒ `interjecting_records_last_input_at` 红。
5. `ThreadSidebar.tsx` 的时间标签改回 `t.updated_at` ⇒ `prefers last_input_at for the row timestamp` 红。

> 只报告实测结果，不写「应该会红」。

- [ ] **Step 5: 更新 app-server 模块文档**

在 `docs/project-management/yi-agent-app-server.md` 的会话/列表小节插入一条 `[x]`（与既有条目同格式，附代码位置与可执行判据），至少覆盖：

- `ThreadMeta.last_input_at`（`#[serde(default)]`，0 = 旧 meta）与 `ThreadMeta::sort_key()`
- **三处**排序收敛：`ThreadStore::list`、`ThreadMetaCache::list_dir`、`collect_pinned`（写明「只改一处会让 `thread/listAll` 不生效」）
- `ThreadStore::mark_input`（`max(旧值, now)` 单调）
- 两个写入点：`prepare_turn_core`（占位之后、发帧之前）、`turn/interject` 投递成功后
- 刻意不动：`updated_at` 刷新点、`lead_loop` 判据、`pin_seq` 优先、未读判定
- 判据命令：本文 Task 11 Step 1 的两条 `cargo test` 选择器

- [ ] **Step 6: 更新 desktop 模块文档**

在 `docs/project-management/desktop.md` 插入对应 `[x]` 条目，覆盖：

- `ThreadSummary.last_input_at`（可选，`0`/缺失回落 `updated_at`，用 `||` 不用 `??`）
- 两处刷新：`send` 成功、`thread/status/updated(running)`（说明后者是全端覆盖远端/驱动轮的触发，刻意不在 `turn/started` 上重复触发）
- 侧栏时间标签改口径（`sidebarAge(t)` 两处调用点）
- 判据：`npx vitest run src/hooks/useNotificationRouter.test.ts src/components/ThreadSidebar.test.tsx src/App.test.tsx && npx tsc --noEmit`

- [ ] **Step 7: 提交**

```bash
git add -A && git commit -m "docs: record last_input_at sidebar ordering"
```

- [ ] **Step 8: 合并回 main**

按项目规范：回主仓库，`git merge --no-ff feat/thread-list-order-by-last-input`，在合并结果上再跑一次 `just ci`，然后删分支 + `git worktree remove`。

---

## 自检记录

**Spec 覆盖：**

| Spec 小节 | 对应 Task |
|---|---|
| §4.1 新字段 | Task 1 |
| §4.2 排序收敛（三处） | Task 2、3、4 |
| §4.3 `mark_input` | Task 5 |
| §5.1 `prepare_turn_core` + 组长热路径写入点 | Task 6 |
| §5.2 `turn/interject` 写入点 | Task 7 |
| §5.3 刻意不动 | Task 1 Step 5 注释、Task 11 Step 5 文档 |
| §5.4 前端两处刷新 | Task 10 |
| §5.5 时间标签 | Task 9 |
| §6 wire 与类型 | Task 8、Task 9 Step 3 |
| §7 已知限制 | Task 11 Step 5、6 文档 |
| §8 测试判据 | 每个 Task 的 Step 1 |
| §9 验收命令 | Task 11 Step 1-3 |

**类型一致性：** `mark_input` 在 Task 5 定义 `(&self, id: &str) -> io::Result<Option<i64>>`，Task 6、7 的调用都只 `if let Err(e)`，与返回类型一致。`sort_key()` 在 Task 1 定义为 `&self -> i64`，Task 2、3、4 都按 `i64` 比较。`ThreadStore::new(&Path)`、`WorkspaceIndex::new(PathBuf)` / `add(&Path)`、`ThreadSession.store: Arc<ThreadStore>`、`collect_pinned(&WorkspaceIndex)` 均已核对签名。

**已核实的既有设施（写计划时逐个 grep 确认，非推测）：**

| 依赖 | 实测位置 / 形状 |
|---|---|
| `store()` / `meta(id)` 夹具 | `thread_store.rs:2031` / `:2038` |
| `update_meta`（私有，tests 子模块可访问） | `thread_store.rs:1138` |
| `meta_path`（`pub(crate)`） | `thread_store.rs:459` |
| `now_millis()`（`pub`） | `thread_store.rs:1727` |
| `write_meta(dir,id,updated_at,title)` + `meta()` + `ids()` | `meta_cache.rs:323` / `:292` / `:332` |
| `Harness::with_config(cfg, factory, PERMISSION_TIMEOUT)` | `tests/mod.rs:679` 附近；`test_config` @ `:610` |
| `read_notification` / `read_meta` / `watermark_of` / `list_all` | `:2933` / `:3299` / `:3313` / `:2110` |
| `run_a_turn_and_wait_for_persist` | `:2685` |
| `Harness::read_until_turn_completed` | `:1577` |
| `GatedToolProvider`（4 字段）+ `gated_lead_factory` | `:2524` / `:2584`；唯一用例 `turn.rs:1854` |
| `EVENT_WAIT` | `crate::test_support`（`tests/mod.rs:6` 已导入） |
| `listAll` 的 `result.groups[].threads[]` | `list_all.rs:208-216` |
| `update_status` 无条件推 `thread/status/updated` | `thread_index.rs:513-528` |
| `renderSidebar(overrides)` + `container.textContent` | `ThreadSidebar.test.tsx:77` / `:2323` 附近 |
| `clients[0].requests.filter(r => r.method === "thread/listAll")` | `App.test.tsx:974` |
| `harness()` 的 `sess` 是内联字面量 | `useNotificationRouter.test.ts:55-62`（Task 10 Step 1 要求提成变量） |

**刻意保留的实现期弹性（不影响计划成立）：**
- Task 6 Step 5 的回归测试选择器（`a_launch_action_records_...`）按实际存在的测试名替换——只需确认「看板/驱动起轮仍绿」。
- `yi-agent` crate 的两处字面量由编译器定位，不依赖行号。
