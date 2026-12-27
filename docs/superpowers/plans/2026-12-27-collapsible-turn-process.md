# 可折叠的 Agent 执行过程与耗时展示 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在实验功能开关 `collapsible_turn_process`（dev-only，默认关闭）门控下，实现每回合 Agent 执行过程「执行中展开 + 实时计时、完成后自动折叠并展示本轮耗时、主视野仅保留用户输入与最终报告」的桌面端交互体验，并补齐服务端 per-turn 耗时采集与持久化能力。

**Architecture:** 后端在 `yi-agent-flags` 注册 `collapsible_turn_process` 开关；在 `yi-agent-app-server` 通过 SQLite 幂等表 `thread_turn_timings`、可选协议字段（`TurnStarted.started_at`、`TurnCompleted.started_at/duration_ms`、`thread/readItems.turnTimings`）实现实时、终态与历史重载全场景准确耗时；前端采用纯函数投影层（`turnProcessGroup.ts`）+ 折叠组件（`TurnProcessFold.tsx`）接入 `ChatView`，开关关闭时主线渲染路径逐字节不变。

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, `rusqlite`, `ts-rs`), TypeScript, React 19, Tailwind CSS, Vitest

## Global Constraints

- **绝不直接进主线**：本功能必须严格受 `yi-agent-flags` 中的 `collapsible_turn_process`（`default: false`，`expires_on: "2027-06-30"`，dev-only）门控；release/nogit 构建下恒为关闭；开关关闭时 `ChatView` 不调用分组逻辑、不改变既有 DOM 结构与 memo 行为。
- **100% 协议与存储向后兼容**：后端所有新增 JSON/协议字段必须带 `#[serde(default, skip_serializing_if = "Option::is_none")]`（或空集合跳过序列化），老客户端、老数据库、旧 `.jsonl` 与旧 `.partial.json` 必须无痛兼容。
- **不破坏 `ChatView` 行契约**：`ChatItem` 仍是唯一输出 `data-item-id`、`data-item-index`、`data-transcript-region` 的节点；`TurnProcessFold` 外壳不得复制这些属性。
- **防时钟回拨**：服务端 `duration_ms` 优先使用 `std::time::Instant::elapsed()` 计算，回退墙钟差值时必须饱和为非负整数。
- **分支与 CI 规范**：在 worktree 内开发并验证，提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿；不使用 `Co-Authored-By: Claude ...`。
- **参考设计文档**：`docs/superpowers/specs/2026-12-27-collapsible-turn-process-design.md`。

---

### Task 1: 在 `yi-agent-flags` 注册实验开关 `collapsible_turn_process`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`
- Test: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Consumes: `yi_agent_flags::registry::{FlagDef, REGISTRY, find}`
- Produces: `pub const COLLAPSIBLE_TURN_PROCESS_FLAG: &str = "collapsible_turn_process";` 及 `REGISTRY` 中的对应 `FlagDef` 条目（`default: false`, `expires_on: "2027-06-30"`）。

- [ ] **Step 1: 编写失败单测**

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 的 `mod tests` 中追加测试：

```rust
#[test]
fn the_collapsible_turn_process_flag_is_registered() {
    let def = find(COLLAPSIBLE_TURN_PROCESS_FLAG)
        .expect("collapsible_turn_process must be in the registry");
    assert!(
        !def.default,
        "collapsible_turn_process must default to off (experimental only)"
    );
    assert!(!def.summary.is_empty());
    assert!(!def.owner.is_empty());
}
```

- [ ] **Step 2: 运行测试确认编译/断言失败**

Run: `cd yi-agent-rs && just test-crate yi-agent-flags`
Expected: FAIL（`COLLAPSIBLE_TURN_PROCESS_FLAG` 未定义）

- [ ] **Step 3: 注册常量与 `REGISTRY` 条目**

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中定义常量并追加到 `REGISTRY`：

```rust
/// 对话流中将每轮 Agent 执行过程收进可折叠区域并展示耗时的实验开关。dev-only，默认关闭。
pub const COLLAPSIBLE_TURN_PROCESS_FLAG: &str = "collapsible_turn_process";
```

```rust
    FlagDef {
        name: COLLAPSIBLE_TURN_PROCESS_FLAG,
        summary: "折叠执行过程：执行中展开完整过程，完成后自动折叠并展示本轮开发耗时，仅保留用户输入与最终报告",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

- [ ] **Step 4: 运行测试验证全部通过**

Run: `cd yi-agent-rs && just test-crate yi-agent-flags`
Expected: PASS（含 `every_flag_defaults_to_off`、`names_are_unique_and_snake_case`、`no_flag_is_past_its_expiry_date` 与新增测试）

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): register collapsible_turn_process experimental flag"
```

---

### Task 2: 后端持久化层支持每回合耗时（`thread_turn_timings` 表与 `TurnLine`/`PartialTurn` 扩展）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/fork.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/tests.rs`

**Interfaces:**
- Consumes: `ThreadDb`, `TurnLine`, `PartialTurn`, `LoadedThread`, `ReadItemsPage`
- Produces:
  - `pub struct TurnTimingRecord { pub turn_id: String, pub started_at: i64, pub completed_at: Option<i64>, pub duration_ms: Option<u64> }`
  - `TurnLine::Turn` 新增可选字段 `turn_id`, `started_at`, `completed_at`, `duration_ms`
  - `PartialTurn` 新增可选字段 `started_at: Option<i64>`
  - `ReadItemsPage.turn_timings: Vec<TurnTimingRecord>` 与 `LoadedThread.turn_timings: Vec<TurnTimingRecord>`
  - `ThreadDb::read_turn_timings(&self, thread_id: &str) -> Result<Vec<TurnTimingRecord>, StoreError>`

- [ ] **Step 1: 编写失败测试覆盖写入、读取、删除、分叉与旧数据向后兼容**

在 `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/tests.rs` 中新增测试：
1. `append_turn_persists_and_reads_turn_timings`：写入带 `turn_id/started_at/completed_at/duration_ms` 的 `TurnLine::Turn`，验证 `read_items_page` 与 `load_full` 返回完全一致的 `turn_timings`。
2. `partial_turn_started_at_is_exposed_in_read_items_page`：写入带 `started_at` 的 `PartialTurn`，验证 `read_items_page` 返回一条 `completed_at: None, duration_ms: None` 的进行中记录。
3. `legacy_turn_line_and_partial_without_timing_fields_deserialize`：用不含新字段的旧 JSON 反序列化 `TurnLine` 与 `PartialTurn`，验证全部默认为 `None` 且 `read_items_page` 返回空 `turn_timings`。
4. `delete_and_fork_thread_maintain_turn_timings`：验证删除会话清理 `thread_turn_timings`，分叉会话正确保留历史 `turn_timings`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(turn_timings)'`
Expected: FAIL（字段与方法尚未实现）

- [ ] **Step 3: 实现 `TurnTimingRecord`、`TurnLine`/`PartialTurn` 扩展与 SQLite 读写**

1. 在 `thread_store/turns.rs` 定义 `TurnTimingRecord`，为 `TurnLine::Turn` 增加 4 个带 `#[serde(default, skip_serializing_if = "Option::is_none")]` 的可选字段，为 `PartialTurn` 增加 `started_at: Option<i64>`，为 `LoadedThread` 与 `ReadItemsPage` 增加 `turn_timings: Vec<TurnTimingRecord>`。
2. 在 `thread_db.rs` 的 `open_conn` 幂等建表语句中追加 `thread_turn_timings` 表：
   ```sql
   CREATE TABLE IF NOT EXISTS thread_turn_timings (
       thread_id TEXT NOT NULL,
       turn_id TEXT NOT NULL,
       started_at INTEGER NOT NULL,
       completed_at INTEGER NOT NULL,
       duration_ms INTEGER NOT NULL,
       PRIMARY KEY (thread_id, turn_id)
   );
   ```
3. 更新 `ThreadDb::append_turn`（同事务插入 timing）、新增 `ThreadDb::read_turn_timings`、更新 `load_full_from` / `read_items_page`（合并 `.partial.json` 的进行中 `started_at`）、更新 `delete_thread` 与 `fork.rs` 中全部 `TurnLine::Turn` / `PartialTurn` 构造点（以及 `server/turn/persist.rs` 构造点，先透传 `None` 或参数）。

- [ ] **Step 4: 运行 `thread_store` 测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_store)'`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/thread_store/ \
        yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs
git commit -m "feat(app-server): persist per-turn timings in thread_turn_timings"
```

---

### Task 3: 服务端 Turn 生命周期计时、协议字段与 `thread/readItems` 透传

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- Modify: `desktop/src/lib/generated/Notification.ts`（通过 `ts-rs` 导出测试生成）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`, `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- Consumes: Task 2 的 `TurnTimingRecord`, `TurnLine::Turn`, `PartialTurn`, `ReadItemsPage.turn_timings`
- Produces:
  - `Notification::TurnStarted { thread_id, turn_id, started_at: Option<i64> }`
  - `Notification::TurnCompleted { thread_id, turn_id, status, error, completed_at: Option<i64>, started_at: Option<i64>, duration_ms: Option<u64> }`
  - `thread/readItems` 响应可选字段 `turnTimings?: Array<{ turn_id: string, started_at: number, completed_at?: number, duration_ms?: number }>`（空时不输出该键）

- [ ] **Step 1: 编写失败测试**

1. 在 `translate.rs` 新增单测：
   - `set_turn_resets_completed_at_and_finish_turn_emits_monotonic_duration`：验证复用 `Translator` 时 `set_turn` 会清零旧 `completed_at`，且 `finish_turn` 发出 `started_at` 与非负 `duration_ms`。
2. 在 `server/tests/turn.rs` 新增集成测试：
   - `turn_emits_started_at_duration_ms_and_read_items_returns_turn_timings`：起一轮完整 turn，断言 `turn/started` 带 `started_at > 0`、`turn/completed` 带 `started_at` 与 `duration_ms`、`thread/readItems` 返回包含该 `turn_id` 的 `turnTimings`。
   - `read_items_omits_turn_timings_key_when_empty`：空会话或无 timing 记录时，响应 JSON 不包含 `turnTimings` 键。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(turn_timings) | test(monotonic_duration)'`
Expected: FAIL

- [ ] **Step 3: 实现协议、单调时钟计时与 RPC 输出**

1. `protocol.rs`：
   - `Notification::TurnStarted` 增加 `#[serde(default, skip_serializing_if = "Option::is_none")] #[ts(optional)] started_at: Option<i64>`。
   - `Notification::TurnCompleted` 增加 `started_at: Option<i64>` 与 `duration_ms: Option<u64>`（同样带 `#[serde(default, skip_serializing_if = "Option::is_none")] #[ts(optional)]`）。
2. `server/turn/mod.rs`、`session.rs`、`launcher.rs`、`lead_actions.rs`：
   - 起轮时生成 `started_at = now_millis()` 和 `started_instant = Instant::now()`，存入 `PreparedTurn` 与 `TurnPrompt`，并在发 `Notification::TurnStarted` 时携带 `started_at: Some(started_at)`。
3. `translate.rs`：
   - `Translator` 持有 `started_at: Option<i64>`、`started_instant: Option<Instant>`、`duration_ms: Option<u64>`。
   - `set_turn` 接收 `started_at` / `started_instant` 并重置 `completed_at = 0`、`duration_ms = None`。
   - `finish_turn` 用 `started_instant.elapsed().as_millis() as u64`（回退 `completed_at.saturating_sub(started_at).max(0) as u64`）写入 `duration_ms` 并在 `TurnCompleted` 中发出。
4. `turn_driver.rs` 与 `persist.rs`：
   - `build_partial` 写入 `started_at`；
   - `persist_and_finish_turn` 接收 `started_at` 与 `duration_ms` 并写入 `TurnLine::Turn`，落盘 `thread_turn_timings`。
5. `rpc/thread/content/mod.rs`：
   - `read_items_result` 在 `!page.turn_timings.is_empty()` 时插入 `"turnTimings": page.turn_timings`。
6. 运行 ts-rs 导出测试同步 `desktop/src/lib/generated/Notification.ts`。

- [ ] **Step 4: 运行测试并验证 TS 绑定检查通过**

Run: `cd yi-agent-rs && just test-crate yi-agent-app-server`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/ desktop/src/lib/generated/
git commit -m "feat(app-server): track and expose per-turn started_at and duration_ms"
```

---

### Task 4: 前端 `Session` 维护回合耗时表与 `thread/readItems` 接入

**Files:**
- Modify: `desktop/src/lib/session.ts`
- Modify: `desktop/src/lib/adoptReadItems.ts`
- Modify: `desktop/src/lib/protocol.ts`
- Test: `desktop/src/lib/session.test.ts`

**Interfaces:**
- Consumes: `Notification` (`turn/started`, `turn/completed`), `thread/readItems` response (`turnTimings`)
- Produces:
  - `export interface TurnTiming { turnId: string; startedAt: number; completedAt?: number; durationMs?: number; }`
  - `Session.turnTimings: Map<string, TurnTiming>`
  - `Session.activeTurnId: string | null`
  - `Session.adoptTurnTimings(timings: TurnTiming[]): void`

- [ ] **Step 1: 编写失败单测**

在 `desktop/src/lib/session.test.ts` 中新增测试：
1. `records turn timing from turn/started and turn/completed`：验证收到 `turn/started` 记录 `startedAt` 与 `activeTurnId`；收到 `turn/completed` 补全 `completedAt` 与服务端 `duration_ms`，并清空 `activeTurnId`。
2. `falls back to client elapsed duration when server omits duration_ms`：老服务端不发 `duration_ms` 时，按 `Math.max(0, completed_at - startedAt)` 计算兜底。
3. `adoptTurnTimings merges historical timings without overwriting settled live timing`：验证 `adoptTurnTimings` 合入历史耗时，且不覆盖已有 `durationMs` 的 live 记录；`reset()` 清空 `turnTimings`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/session.test.ts`
Expected: FAIL

- [ ] **Step 3: 实现 `Session.turnTimings` 与 `adoptReadItems` 接线**

1. 在 `desktop/src/lib/session.ts` 中导出 `TurnTiming`，在 `Session` 上新增 `turnTimings`、`activeTurnId`、`adoptTurnTimings`，在 `apply` 的 `turn/started`、`turn/completed` 与 `reset`/`evictTranscript` 中维护状态。
2. 在 `desktop/src/lib/adoptReadItems.ts` 中将 `thread/readItems` 回包里的可选 `turnTimings`（snake_case -> camelCase 映射：`turn_id -> turnId`, `started_at -> startedAt`, `completed_at -> completedAt`, `duration_ms -> durationMs`）传入 `session.adoptTurnTimings(...)`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd desktop && npx vitest run src/lib/session.test.ts`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/session.ts desktop/src/lib/adoptReadItems.ts desktop/src/lib/protocol.ts desktop/src/lib/session.test.ts
git commit -m "feat(desktop): track per-turn timings in Session from live events and readItems"
```

---

### Task 5: 纯函数模块——耗时格式化（`formatDuration.ts`）与回合归组投影（`turnProcessGroup.ts`）

**Files:**
- Create: `desktop/src/lib/formatDuration.ts`
- Create: `desktop/src/lib/formatDuration.test.ts`
- Create: `desktop/src/lib/turnProcessGroup.ts`
- Create: `desktop/src/lib/turnProcessGroup.test.ts`

**Interfaces:**
- Consumes: `Item | NoticeItem | ReasoningItem`, `TurnTiming`
- Produces:
  - `formatWorkDuration(ms: number, locale: "zh" | "en"): string`
  - `export type TranscriptBlock = { kind: "standalone"; index: number } | { kind: "turn"; groupKey: string; userIndex: number; turnId: string | null; processIndices: number[]; finalReportIndex: number | null; trailingIndices: number[]; isActive: boolean; toolCallCount: number; }`
  - `groupTranscriptByTurn(items: readonly (Item | NoticeItem | ReasoningItem)[], options: { turnActive: boolean; activeTurnId: string | null }): TranscriptBlock[]`

- [ ] **Step 1: 编写两个模块的失败单测**

1. `desktop/src/lib/formatDuration.test.ts`：覆盖 `0ms`, `500ms`, `1000ms`, `45_000ms`, `60_000ms`, `154_000ms`, `3_600_000ms`, `4_320_000ms`, 负数输入（钳制到 0）的中英文输出。
2. `desktop/src/lib/turnProcessGroup.test.ts`：覆盖：
   - 空数组 -> 空块列表；
   - 第一个 `userMessage` 之前的前置条目 -> `standalone`；
   - 简单一问一答（`userMessage` + 单条 `agentMessage`，已完成）-> `processIndices: []`, `finalReportIndex: 1`；
   - 完整开发回合（`userMessage` + `thinking` + `agentMessage(中间)` + `toolCall` + `agentMessage(最终报告)`，已完成）-> 中间 3 条进 `processIndices`，最后 1 条为 `finalReportIndex`，`toolCallCount === 1`，`turnId` 从 `user-<id>` 提取；
   - 进行中回合（`turnActive: true`）-> 全部 body 条目进 `processIndices`，`finalReportIndex: null`，`isActive: true`；
   - 中断/失败回合（有 `toolCall` 无 `agentMessage`，已完成）-> `processIndices` 包含工具调用，`finalReportIndex: null`；
   - 最终报告之后的 `notice`（如 `/compact`）-> 落入 `trailingIndices`；
   - 本地乐观气泡 `local-*` 在活跃回合时回退绑定 `activeTurnId`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/formatDuration.test.ts src/lib/turnProcessGroup.test.ts`
Expected: FAIL（模块不存在）

- [ ] **Step 3: 实现 `formatDuration.ts` 与 `turnProcessGroup.ts`**

严格按照 Spec §3.4 与 §3.5.2 实现纯函数，无 DOM 依赖、无副作用、不修改输入数组。

- [ ] **Step 4: 运行测试验证全部通过**

Run: `cd desktop && npx vitest run src/lib/formatDuration.test.ts src/lib/turnProcessGroup.test.ts`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/formatDuration.ts desktop/src/lib/formatDuration.test.ts \
        desktop/src/lib/turnProcessGroup.ts desktop/src/lib/turnProcessGroup.test.ts
git commit -m "feat(desktop): add turn process grouping and duration formatter"
```

---

### Task 6: 折叠区组件 `TurnProcessFold.tsx` 与双语 i18n 文案

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Create: `desktop/src/components/TurnProcessFold.tsx`
- Create: `desktop/src/components/TurnProcessFold.test.tsx`

**Interfaces:**
- Consumes: `formatWorkDuration`, `TurnTiming`, `useI18n`
- Produces:
  - i18n keys: `chat.turnProcess.working`, `chat.turnProcess.workingNoTimer`, `chat.turnProcess.completedWithDuration`, `chat.turnProcess.completedStepsOnly`, `chat.turnProcess.stepsMeta`, `chat.turnProcess.toggleAria`
  - `TurnProcessFold` 组件：
    ```ts
    export interface TurnProcessFoldProps {
      groupKey: string;
      isActive: boolean;
      expanded: boolean;
      onToggle: () => void;
      timing: TurnTiming | null;
      stepCount: number;
      toolCallCount: number;
      children: ReactNode;
    }
    ```

- [ ] **Step 1: 编写 `TurnProcessFold.test.tsx` 失败单测**

覆盖场景：
1. 进行中（`isActive=true, expanded=true`）：显示脉动指示与实时递增计时（配合 `vi.useFakeTimers()` 推进 5 秒断言文本更新），渲染 `children`。
2. 已完成有耗时（`isActive=false, expanded=false, timing={ durationMs: 154_000 }`）：标题展示「已完成开发工作 · 耗时 2 分 34 秒」，不渲染 `children`，`button[aria-expanded="false"]`，点击触发 `onToggle`。
3. 已完成无耗时（`timing=null, stepCount=4`）：降级显示「查看执行过程（4 步）」，不显示伪造的 0 秒。
4. DOM 契约：外壳挂 `data-turn-process-fold={groupKey}` 与 `data-collapsed`，**绝不**挂 `data-item-id`、`data-item-index`、`data-transcript-region`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx`
Expected: FAIL

- [ ] **Step 3: 添加双语 i18n 文案并实现 `TurnProcessFold.tsx`**

1. 在 `zh/shell.ts` 与 `en/shell.ts` 同步添加 6 个 `chat.turnProcess.*` 文案键（保证 `i18nCoverage.test.ts` 通过）。
2. 实现 `TurnProcessFold.tsx`：
   - 仅在 `isActive && timing?.startedAt != null` 时启动 1000ms `setInterval` 刷新实时耗时，组件卸载或 `isActive` 变 `false` 时立即清理。
   - 视觉采用与 `ReasoningBlock` / `ToolCallCard` 一致的柔和语义变量（`border-line`、`bg-raised/40`、`text-fg-muted`、`hover:bg-raised/70`），兼顾暗色与亮色主题对比度。
   - `expanded === false` 时只渲染标题栏按钮；`expanded === true` 时在左侧轻细引导线容器内渲染 `children`。

- [ ] **Step 4: 运行组件测试与 i18n 覆盖测试**

Run: `cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts \
        desktop/src/components/TurnProcessFold.tsx desktop/src/components/TurnProcessFold.test.tsx
git commit -m "feat(desktop): add TurnProcessFold component and i18n strings"
```

---

### Task 7: 将 `TurnProcessFold` 接入 `ChatView`（含自动折叠、搜索展开与主线零侵入守卫）

**Files:**
- Modify: `desktop/src/components/ChatView.tsx`
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `groupTranscriptByTurn`, `TurnProcessFold`, `TurnTiming`
- Produces: `ChatView` 新增可选 props：
  - `collapsibleTurnProcess?: boolean`（默认 `false`）
  - `turnActive?: boolean`（默认 `false`）
  - `activeTurnId?: string | null`（默认 `null`）
  - `turnTimings?: ReadonlyMap<string, TurnTiming>`

- [ ] **Step 1: 编写 `ChatView.test.tsx` 失败单测**

新增 `describe("collapsibleTurnProcess experimental mode")` 测试套件：
1. `flag off (default) renders legacy flat transcript with zero TurnProcessFold nodes`：确认关闭时没有任何 `[data-turn-process-fold]` 节点，与主线完全一致。
2. `active turn expands process items and auto-collapses when turn finishes`：
   - 初始渲染 `turnActive={true}`，含 `userMessage` + `thinking` + `toolCall` + `agentMessage`：断言过程区域展开，工具卡与思考块可见。
   - 重新渲染 `turnActive={false}` 并传入 `turnTimings`（`durationMs: 92_000`）：断言过程区域**自动折叠**，工具卡不再渲染，折叠栏显示耗时，用户气泡与最终 `agentMessage` 报告清晰可见。
   - 点击折叠栏标题：断言展开并重新显示完整过程项；再次点击收起。
3. `simple single-reply turn without process items renders no fold chrome`：仅 1 条 `userMessage` + 1 条 `agentMessage` 时不渲染折叠区。
4. `activeHit inside collapsed process auto-expands that turn fold`：触发 `activeHit` 指向某条被折叠的中间 `agentMessage` 时，该回合自动展开且目标 `mark.search-hit[data-search-active="true"]` 可见。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "collapsibleTurnProcess"`
Expected: FAIL

- [ ] **Step 3: 在 `ChatView.tsx` 中接入分组渲染与自动折叠状态机**

1. 当 `collapsibleTurnProcess` 为 `false` 时，直接走现有 `<HistoryWindow>` + `<LiveTail>` 分支，零变更。
2. 当 `collapsibleTurnProcess` 为 `true` 时：
   - 维护按 `threadId` 隔离的 `manualOverrides: Map<string, boolean>`；
   - 监测 `prevTurnActiveRef` 从 `true -> false` 时清除当前活跃回合的手动覆盖，使回合结束自动收起，并触发 `followIfAtBottom()` / `planLayout()`；
   - 使用 `useMemo(() => groupTranscriptByTurn(items, { turnActive, activeTurnId }), [items, items.length, structuralVersion, turnActive, activeTurnId])` 计算分段；
   - 在已挂载区间内按 `TranscriptBlock` 渲染：
     - `standalone`：原样渲染 `ChatItem`（尾项走 `LiveTail`）；
     - `turn`：先渲染 `userIndex` 对应的 `ChatItem`；若 `processIndices.length > 0` 则渲染 `<TurnProcessFold>` 包裹其中的 `ChatItem`（若最后一条是 `items.length - 1` 则走 `LiveTail` 以保留流式节流与思考走马灯）；再渲染 `finalReportIndex` 与 `trailingIndices` 对应的 `ChatItem`（尾项走 `LiveTail`）。
   - 在 `activeHit` effect 与 `anchor` 恢复 effect 中，若目标 `itemId` 属于某个当前折叠的 `turn.processIndices`，自动在 `manualOverrides` 中展开对应 `groupKey`。

- [ ] **Step 4: 运行全部 `ChatView` 测试验证通过**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS（新增用例与全部既有窗口化/滚动/搜索测试全绿）

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): integrate TurnProcessFold into ChatView behind experimental prop"
```

---

### Task 8: 全链路接线实验 Flag（`useHandshakeRecovery` -> `App` -> `MainLayout` -> `ChatView`）与文档/CI 验收

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `docs/project-management/yi-agent-flags.md`
- Test: `desktop/src/hooks/useHandshakeRecovery.test.ts`, `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `flags/list`, `flags/set` (`collapsible_turn_process`), `Session.turnTimings`, `Session.activeTurnId`, `ChatView` props
- Produces:
  - `App.tsx`：`collapsibleTurnProcessEnabled` 状态 + `flagsCall` 写后热回灌
  - `MainLayoutModel`：透传 `collapsibleTurnProcessEnabled` 及当前会话的 `turnActive` / `activeTurnId` / `turnTimings` 给主 `ChatView`（旁支 `ChatView` 不启用）

- [ ] **Step 1: 编写失败测试覆盖握手加载、热切换与 release 构建 fail-closed**

1. `desktop/src/hooks/useHandshakeRecovery.test.ts`：
   - 验证本机槽位 `flags/list` 返回 `collapsible_turn_process: true` 时回调 `onCollapsibleTurnProcess(true)`；
   - 验证活动槽位为远端时仍从本机槽位（`globalReader`）读该 UI 实验开关；
   - 验证 `flags/list` 返回 `-32601`（release 构建）或失败时一律 fail-closed 为 `false`。
2. `desktop/src/App.test.tsx`：
   - 验证在「设置 -> 实验功能」中拨动 `collapsible_turn_process` 后，主对话流立即热切换进入/退出折叠模式，无需重启。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts src/App.test.tsx -t "collapsible_turn_process"`
Expected: FAIL

- [ ] **Step 3: 完成全链路接线并更新进度文档**

1. `useHandshakeRecovery.ts`：从本机 `globalReader` 读取 `collapsible_turn_process`（若 `globalReader === client` 直接复用同一次 `flags/list` 响应，避免多发一次 RPC），配 `collapsibleTurnProcessTouchedRef` 防迟到覆盖。
2. `App.tsx`：新增 `collapsibleTurnProcessEnabled` state（默认 `false`）与 `collapsibleTurnProcessTouchedRef`；在 `flagsCall` 的 `flags/set` 后重读 `flags/list` 时同步回灌 `setCollapsibleTurnProcessEnabled(read("collapsible_turn_process"))`。
3. `MainLayout.tsx`：将 `collapsibleTurnProcess={collapsibleTurnProcessEnabled}`、`turnActive`、`activeTurnId`、`turnTimings` 仅传给主对话 `ChatView`，旁支 `ChatView` 保持关闭。
4. 更新 `docs/project-management/yi-agent-flags.md` 登记 `collapsible_turn_process` 实验开关。

- [ ] **Step 4: 运行全量检查（格式化 + Rust CI + Desktop Vitest & Typecheck）**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm run test && npx tsc --noEmit
```
Expected: 全部 PASS，零 warning/error

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts \
        desktop/src/App.tsx desktop/src/App.test.tsx desktop/src/components/MainLayout.tsx \
        docs/project-management/yi-agent-flags.md
git commit -m "feat(desktop): wire collapsible_turn_process experimental flag end-to-end"
```
