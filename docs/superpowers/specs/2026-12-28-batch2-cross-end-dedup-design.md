# 第二批清理 C：跨端双份维护收口（设计 Spec）

- 日期：2026-12-28
- 范围：
  1. CLI（`yi-agent`）与 `yi-agent-app-server` 轮次落盘与 `/clear` 清理编排收敛；
  2. 灵动岛（Dynamic Island）前端 TypeScript 与 `desktop/src-tauri` Rust 跨端几何常量、死常量与数据模型契约收口。
- 前置关系：属于 overdesign 体检「第二批」4 个子课题中的第 3 项（C），与子课题 A（看板与插件去重）、子课题 B（后台服务与存储层收敛）及子课题 D（工程脚本与构建收敛）相互独立，无文件冲突。

---

## 1. 背景与实证纠偏

### 1.1 CLI 与 `app-server`：底层存储并未重复，重复在编排层

初筛曾怀疑 CLI 与 `app-server` 存在两套轮次落盘与会话清理实现，需要把共享存储下沉到 `yi-agent-store` 或 `yi-agent-runtime`。经源码核查，实证纠偏如下：

1. **底层存储、目录布局与文件锁本来只有一份实现**：
   - `yi-agent/Cargo.toml:22` 已直接依赖 `yi-agent-app-server`。
   - `yi-agent/src/session_store.rs:3-4, 76-84` 的 `TuiSessionStore` 只是 `yi_agent_app_server::thread_store::ThreadStore` 与 `acquire_thread_lock` 的薄封装，读写同一目录 `<workdir>/.yi-agent/threads/`（`threads.db`、`<id>.meta.json`、`<id>.partial.json`、`<id>.lock`）。
   - `yi-agent/src/resume.rs` 只做 ID 前缀解析与时间展示，不触碰落盘格式。
   - CLI 无 `delete`/`purge` 子命令（`yi-agent/src/config.rs:230-290`），仅支持 TUI `/clear` 与 `/compact`。
2. **明确不下沉 `thread_store` 到 `yi-agent-store` 或 `yi-agent-runtime`**：
   - `yi-agent-store/src/lib.rs:1-7` 明确将 `store` 定位为 daemon/subagent 的 `runtime.db`，与线程历史 `threads.db` 正交。
   - `thread_store` 强依赖 `app-server::protocol::Item`（带 `ts-rs` 派生）与 `preview_snapshot`，强行搬迁会牵动约 1 万行存储实现和 5000 行测试，且破坏 crate 边界。
3. **真正重复且已产生行为漂移的薄层**：
   - **轮次落盘编排**：`yi-agent/src/turn_log.rs:153-174` + `session_store.rs:180-200` 与 `yi-agent-app-server/src/server/turn/persist.rs:116-157` 各自手工补齐 `Item::UserMessage`、各自拼装 `TurnLine::Turn`。这导致 CLI 侧漏掉了 `yi_agent_core::repair_unpaired_tool_uses`（未配对工具调用修复）与 `preserve_thinking == false` 时的 `strip_thinking`。
   - **`/clear` 清理**：`yi-agent/src/session_store.rs:241-245` 只调用 `truncate` + `bump_content_epoch`，漏掉了 `app-server`（`server/turn/command.rs:242-261`）在清空后同步执行的 `set_last_item_id(thread_id, None)`，导致 CLI 清空后的会话在 `thread/listAll` 中仍保留陈旧游标。

### 1.2 灵动岛：死常量、跨端手工对齐常量与无契约双写模型

经核查 `desktop/src/lib/island/{model.ts, notch.ts}`、`desktop/src/island.tsx`、`desktop/island.html` 与 `desktop/src-tauri/src/{island.rs, island_macos.rs}`：

1. **零引用死常量 + 过时注释**：
   - `desktop/src/lib/island/model.ts:87` 导出的 `ISLAND_WIDTH_PX = 472` 在整个 `desktop/` 下零引用；其注释（`:84-85`）仍声称需与 `island.html` 的 `#root` 宽度和 `island.rs` 的 `INITIAL_WIDTH` 对齐，而这两处早已改为 `width: fit-content` 和 `220.0`。前端实际使用的展开宽度常量是 `notch.ts:19` 的 `ISLAND_BODY_WIDTH_PX = 472`。
2. **跨端几何常量双份硬编码**：
   - `desktop/src-tauri/src/island.rs:17-18` 的 `INITIAL_WIDTH = 220.0`、`INITIAL_HEIGHT = 32.0` 与 `desktop/src/lib/island/notch.ts:18, 22-23` 的 `COMPACT_NO_NOTCH_BODY_WIDTH_PX(200) + 2 * ISLAND_EAR_WIDTH_PX(10)`、`COMPACT_MIN_HEIGHT_PX(32)` 仅靠注释和 Rust 单侧断言（`island.rs:1274-1288`）维系。
3. **跨端协议模型双份手写且无联合校验**：
   - `IslandModel`、`IslandAwaiting`、`IslandRunning`、`IslandFinished`、`ScreenNotchInfo` 在 TS 与 `src-tauri` 各手写一份。
   - **硬约束**：`desktop/src-tauri/Cargo.toml:55-59` 刻意保持轻依赖（不引入 `yi-agent-store`、`rusqlite` 或 `ts-rs` 代码生成链），不可为灵动岛引入重依赖或新增 `build.rs` 代码生成器。

---

## 2. 收敛目标与非目标

### 目标

1. **统一轮次记录组装**：在 `yi-agent-app-server::thread_store` 提供无 RPC 依赖的纯函数 `prepare_turn_record`，统一 `Item::UserMessage` 补齐、`repair_unpaired_tool_uses`、`strip_thinking` 与 `TurnLine::Turn` 组装，由 `app-server` 的 `persist_and_finish_turn` 与 CLI 的 `TuiSessionStore` / `TurnLog` 共同调用。
2. **统一 `/clear` 持久化清理**：在 `ThreadStore` 提供统一清理方法 `clear_history`（顺序执行 `truncate` → `bump_content_epoch` → `set_last_item_id(thread_id, None)`），让 `app-server` 的 `SessionCommand::Clear` 与 CLI 的 `TuiSessionStore::clear` 共用，补齐 CLI 遗漏的 `last_item_id` 清理。
3. **删除灵动岛死常量**：移除 `desktop/src/lib/island/model.ts` 中零引用的 `ISLAND_WIDTH_PX` 及其过时注释。
4. **建立灵动岛几何单一真源**：新增 `desktop/src/lib/island/geometry.json`，TS 侧直接 `import` 派生所有尺寸常量，Rust 侧 `desktop/src-tauri/src/island.rs` 通过 `include_str!` 读取并做编译/测试期强校验，零新增 Cargo 依赖。
5. **建立灵动岛跨端模型契约测试**：新增 `desktop/src/lib/island/model-contract.json`，由 Vitest 与 `desktop/src-tauri` `cargo test` 双端共同校验 `IslandModel` 与 `ScreenNotchInfo` 的 wire 形态与缺省语义（含缺 `slot` 默认 `"local"`）。

### 非目标

- 不把 `thread_store` 迁移到 `yi-agent-store` 或 `yi-agent-runtime`。
- 不改变 CLI 的交互语义（例如 `TurnLog::feed` 在 `Cancelled` 时将 open tool 改回 `ToolStatus::Running` 供 TUI 回放；CLI 暂不引入 `.partial.json` 实时 checkpoint，以免扩大行为变更面）。
- 不为 `desktop/src-tauri` 引入 `ts-rs` 或任何新增第三方 crate。
- 不改动灵动岛的视觉尺寸、动画时序或窗口层级行为。

---

## 3. 详细设计

### 3.1 `yi-agent-app-server::thread_store` 公共轮次落盘与清理入口

#### A. 新增模块 `crates/yi-agent-app-server/src/thread_store/turn_commit.rs`

在 `thread_store/mod.rs` 声明并 re-export 以下公开 API（零 RPC / tokio / Broadcaster 依赖）：

```rust
pub struct OpeningUserPrompt<'a> {
    /// 生成的 `Item::UserMessage.id`（例如 `user-<turn_id>` 或 `user-<uuid>`）。
    pub item_id: String,
    pub text: &'a str,
    pub attachments: Vec<crate::protocol::Attachment>,
    pub images: Vec<crate::protocol::ImageRef>,
    pub links: Vec<crate::protocol::InlineLink>,
}

pub struct TurnRecordInput<'a> {
    pub opening_user: Option<OpeningUserPrompt<'a>>,
    pub completed_items: Vec<crate::protocol::Item>,
    pub messages: Vec<yi_agent_core::Message>,
    pub preserve_thinking: bool,
    pub usage: Option<TurnUsage>,
    pub usage_total: Option<TurnUsage>,
    pub turn_id: Option<String>,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub duration_ms: Option<u64>,
}

pub struct PreparedTurnRecord {
    pub record: TurnLine,
    pub repaired_unpaired_tool_uses: usize,
}

pub fn prepare_turn_record(input: TurnRecordInput<'_>) -> PreparedTurnRecord
```

`prepare_turn_record` 的行为（与 `persist.rs:116-157` 逐项对齐）：
1. 构造 `items`：若有 `opening_user`，在队首插入 `Item::UserMessage { id, text, attachments, images, links }`，随后追加 `completed_items`。
2. 对 `input.messages` 调用 `yi_agent_core::repair_unpaired_tool_uses`，记录 `repaired_unpaired_tool_uses`。
3. 若 `!input.preserve_thinking`，调用 `yi_agent_core::strip_thinking(&repaired_messages)`；否则直接使用 `repaired_messages`。
4. 返回 `PreparedTurnRecord { record: TurnLine::Turn { items, usage, usage_total, messages, turn_id, started_at, completed_at, duration_ms }, repaired_unpaired_tool_uses }`。

#### B. 统一 `/clear` 清理入口（`ThreadStore::clear_history`）

在 `thread_store/mod.rs`（或 `turn_commit.rs`）为 `ThreadStore` 增加公开方法：

```rust
/// `/clear` 清理结果：`truncate` 本身失败时直接返回 `Err`；
/// `truncate` 成功后，`content_epoch` 与 `last_item_id` 的元信息收尾结果分别回报，
/// 由调用方决定是记日志继续（app-server 现有容错语义）还是向上传播（CLI）。
pub struct ClearHistoryMetaReport {
    pub bump_epoch_error: Option<std::io::Error>,
    pub clear_last_item_id_error: Option<std::io::Error>,
}

impl ThreadStore {
    pub fn clear_history(&self, thread_id: &str) -> std::io::Result<ClearHistoryMetaReport> {
        self.truncate(thread_id)?;
        let bump_epoch_error = self.bump_content_epoch(thread_id).err();
        let clear_last_item_id_error = self.set_last_item_id(thread_id, None).err();
        Ok(ClearHistoryMetaReport {
            bump_epoch_error,
            clear_last_item_id_error,
        })
    }
}
```

设计理由：
- `app-server` 的 `SessionCommand::Clear`（`server/turn/command.rs:242-261`）有明确注释要求：`truncate` 成功后，`bump_content_epoch` 和 `set_last_item_id` 失败只记 stderr、不让 `/clear` 报错。`ClearHistoryMetaReport` 完整保留了这一容错语义，同时把三步顺序固定在单一真源中。
- CLI 的 `TuiSessionStore::clear`（`yi-agent/src/session_store.rs:241-245`）改为调用 `self.store.clear_history(&self.thread_id)?`，若任一 meta 错误存在则返回第一个 `Err`（与原先 `?` 语义一致，同时补齐了此前遗漏的 `set_last_item_id(thread_id, None)`）。

#### C. 调用方接线

1. **`app-server` 侧**：
   - `server/turn/persist.rs:116-157` 改为构造 `TurnRecordInput` 并调用 `prepare_turn_record`；若 `prepared.repaired_unpaired_tool_uses > 0`，保留原有 `eprintln!` 日志。
   - `server/turn/command.rs:242-261` 改为调用 `store.clear_history(thread_id)`，并按 `ClearHistoryMetaReport` 打印原有 stderr 警告。
2. **CLI 侧**：
   - `yi-agent/src/turn_log.rs` 保留 `TurnLog` 的事件收集与 `Cancelled` 时 open tool 改回 `Running` 的 TUI 专属逻辑；`finish` 不再手工拼 `Item::UserMessage`，改为产出 `TurnLogOutput` 或直接把 `(prompt, completed_items, usage, usage_total)` 交给 `TuiSessionStore::append_turn`（或由 `TurnLog::prepare_record` 调 `prepare_turn_record`，生成 `user-<uuid>`）。
   - `yi-agent/src/session_store.rs::append_turn` 改用 `prepare_turn_record`（传入 `preserve_thinking`；若调用点默认开启跨轮保留则传 `true`，与现有默认 `ThreadMeta.preserve_thinking = true` 一致，同时补上 `repair_unpaired_tool_uses` 保护）。
   - `yi-agent/src/session_store.rs::clear` 改调 `self.store.clear_history(&self.thread_id)`。

---

### 3.2 灵动岛跨端几何单一真源与模型契约

#### A. 删除死常量
- 删除 `desktop/src/lib/island/model.ts:77-87` 的 `ISLAND_WIDTH_PX = 472` 及其过时注释块。

#### B. 共享几何文件 `desktop/src/lib/island/geometry.json`

新增纯 JSON 文件：

```json
{
  "earWidth": 10,
  "bodyWidth": 472,
  "compactWingWidth": 84,
  "compactNoNotchBodyWidth": 200,
  "compactMinHeight": 32,
  "expandedNoNotchTopPadding": 10
}
```

- **TS 侧（`desktop/src/lib/island/notch.ts`）**：
  - 直接 `import geometry from "./geometry.json";`（`desktop/tsconfig.json` 已开启 `resolveJsonModule`；Vite 原生支持）。
  - 所有导出常量由 `geometry` 派生，导出名与数值 100% 不变：
    - `ISLAND_EAR_WIDTH_PX = geometry.earWidth`
    - `ISLAND_BODY_WIDTH_PX = geometry.bodyWidth`
    - `ISLAND_EXPANDED_WIDTH_PX = ISLAND_BODY_WIDTH_PX + ISLAND_EAR_WIDTH_PX * 2`
    - `COMPACT_WING_WIDTH_PX = geometry.compactWingWidth`
    - `COMPACT_NO_NOTCH_BODY_WIDTH_PX = geometry.compactNoNotchBodyWidth`
    - `COMPACT_MIN_HEIGHT_PX = geometry.compactMinHeight`
    - `EXPANDED_NO_NOTCH_TOP_PADDING_PX = geometry.expandedNoNotchTopPadding`
- **Rust 侧（`desktop/src-tauri/src/island.rs`）**：
  - 使用 `include_str!("../../src/lib/island/geometry.json")` 经已有 `serde_json` 反序列化 `IslandGeometry`，并提供 `fn initial_dimensions() -> (f64, f64)`（返回 `(compact_no_notch_body_width + 2.0 * ear_width, compact_min_height)`，可通过 `std::sync::OnceLock` 缓存）替代手写的 `INITIAL_WIDTH` / `INITIAL_HEIGHT` 魔法数字。
  - 更新原有单测 `initial_width_matches_the_compact_no_notch_width`：改为直接断言 `initial_dimensions()` 与 `geometry.json` 解析值一致（不再靠注释口头约定）。
  - **零新增 Cargo 依赖**，`desktop/src-tauri/Cargo.toml` 无需修改。

#### C. 跨端模型契约夹具 `desktop/src/lib/island/model-contract.json`

新增共享契约夹具，包含：
1. `fullModel`：含 `awaiting`（带 `slot` / `threadId` / `title` / `awaitingSince`）、`running`（带 `slot` / `threadId` / `title`）、`finished`（带 `slot` / `threadId` / `title` / `outcome` / `completedAt`）、`finishedOverflow` 的完整 `IslandModel`。
2. `legacyModelWithoutSlot`：不含 `slot` 字段的老版本模型（验证 Rust 侧缺省 `"local"` 反序列化兼容）。
3. `emptyModel`：全空 `IslandModel`。
4. `notchScreen` / `noNotchScreen`：两份 `ScreenNotchInfo` 样本。

双端测试消费：
- **TS 侧**：新增 `desktop/src/lib/island/contract.test.ts`，导入 `model-contract.json` 与 `geometry.json`，验证字段类型、`islandModelIsEmpty`、`computeCompactSize` 与 `geometry.json` 一致性。
- **Rust 侧**：在 `desktop/src-tauri/src/island.rs` 的 `#[cfg(test)] mod tests` 中用 `include_str!("../../src/lib/island/model-contract.json")` 解析所有样本，验证 `IslandModel`、`ScreenNotchInfo` 的反序列化、序列化往返、`is_empty()` 与 `slot` 默认值 `"local"`。

---

## 4. 风险与兼容性

| 风险点 | 缓解措施 |
|---|---|
| CLI `append_turn` 新增 `repair_unpaired_tool_uses` 是否影响现有 TUI/headless 测试 | 仅修复不合法的悬空 `tool_use` 块；正常对话零改动，由 `yi-agent` 与 `yi-agent-app-server` 既有测试全量回归验证 |
| `desktop/tsconfig.json` 是否允许 `import *.json` | 实施第一步确认 `resolveJsonModule: true`，并在 Vitest 与 `tsc --noEmit` / `npm run build` 下验证 |
| `include_str!("../../src/lib/island/geometry.json")` 路径相对 `desktop/src-tauri/src/island.rs` 是否正确 | 路径为 `desktop/src-tauri/src/` → `../../` → `desktop/` → `src/lib/island/geometry.json`，由 `cargo test --manifest-path desktop/src-tauri/Cargo.toml` 实编验证 |
| `app-server` `/clear` 容错语义是否被破坏 | `ClearHistoryMetaReport` 明确保留 `truncate` 成功但 meta 写入失败时不报错的行为，不改变现有 RPC 契约 |

---

## 5. 验收标准

1. `yi-agent-app-server` 提供 `prepare_turn_record` 与 `ThreadStore::clear_history`，`server/turn/persist.rs`、`server/turn/command.rs`、`yi-agent/src/turn_log.rs`、`yi-agent/src/session_store.rs` 均已接入，且 CLI `/clear` 测试覆盖 `last_item_id` 被清空。
2. `desktop/src/lib/island/model.ts` 中不再存在 `ISLAND_WIDTH_PX`；`desktop/src/lib/island/geometry.json` 与 `model-contract.json` 被 TS 与 Rust 双端测试共同校验；`desktop/src-tauri/Cargo.toml` 无新增依赖。
3. 以下命令全绿：
   - `cd yi-agent-rs && just test-crate yi-agent-app-server && just test-crate yi-agent`
   - `cd desktop && npm test -- --run src/lib/island/ src/island.test.tsx src/components/DynamicIsland.test.tsx && npm run build`
   - `cargo test --manifest-path desktop/src-tauri/Cargo.toml island`
   - `cd yi-agent-rs && just ci`
