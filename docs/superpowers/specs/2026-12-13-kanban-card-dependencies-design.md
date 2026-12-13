# Superpowers 看板卡片依赖关系设计

**日期**：2026-12-13
**状态**：待审阅

## 1. 背景与目标

目前 Superpowers 看板的调度器只按 `order` 从 `CardState::Queued` 中挑选队首卡片启动，彼此之间没有先后约束。但在实际研发中，许多需求存在明确的串行依赖：例如卡片 B 依赖卡片 A 先完成实现并合入主分支后，B 才能基于包含 A 改动的新 `main` 创建 worktree 并开始开发。

本次设计为同项目看板引入**卡片间依赖关系（DAG）**，达成四个目标：

1. **严格满足再启动**：支持多对多 DAG（`depends_on: Vec<CardId>`）；仅当一张卡的全部前置卡均进入 `CardState::Done`（开发完成且已合入）后，调度器才允许启动该卡。
2. **不堵队、无冗余状态**：采用 `depends_on` 落盘 + 阻塞态实时派生，不新增 `CardState` 枚举值；队首卡被阻塞时调度器自动跳过它去启动后续就绪卡。
3. **异常阻塞可感知但不自动级联**：前置卡进入 `Failed` / `Cancelled` 或被 `purge` 物理删除时，下游卡保持阻塞并在所有展示面明确高亮异常，由人工决定后续处理。
4. **CLI 与桌面端双向可编辑、全视图充分可视化**：CLI（含 Agent skill）与桌面端卡片详情抽屉均支持查看与编辑依赖；桌面端卡片、移动端视图、详情抽屉与 TUI 均清晰表达卡片的等待、异常阻塞与下游影响状态。

---

## 2. 核心数据模型、规则与调度语义

### 2.1 数据模型（`yi-agent-kanban-core`）

`Card` 结构体新增一个持久化字段：

```rust
/// 本卡启动前必须已进入 `Done`（开发完成并合入）的同项目前置卡片 ID 列表。
/// 顺序稳定且无重复；旧版 board.json 缺失此字段时反序列化为空数组。
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub depends_on: Vec<CardId>,
```

- 依赖关系始终限定在**同一项目看板**内。
- 写入时自动去重并保留首次出现的顺序。
- 不新增 `CardState` 枚举值，避免状态冗余与级联更新竞态。

### 2.2 参与范围与编辑锁

仅限正式卡片参与依赖，不涉及 `PreQueued`：

- **可声明 `depends_on` 的卡片**：仅限 `CardState::Queued` 且 `CardKind::Implementation` 的卡片。
  - `PreQueued` 卡和 `CardKind::Merge` 卡不允许设置 `depends_on`。
  - 卡片一旦离开 `Queued`（进入 `Running`、`NeedsYou`、`AwaitingMerge`、`MergeQueued` 或终态），其 `depends_on` 锁定为只读，任何修改请求均被拒绝。
- **可被依赖的前置卡片**：同项目看板中**已存在且状态不是 `PreQueued`** 的卡片（含 `Queued`、`Running`、`NeedsYou`、`AwaitingMerge`、`MergeQueued`、`Done`、`Failed`、`Cancelled`，以及已 `archived` 的卡片）。
- **合法性校验（所有写入口共用同一纯函数）**：
  - 拒绝自环（`dep_id == card_id`）。
  - 拒绝不存在的前置 ID（在 `add` / `promote` 投递预检时，允许引用同目录 `inbox/` 中待消费的非 `PreQueued` 投递；真正落盘消费时以 `Board` 为准）。
  - 拒绝状态为 `PreQueued` 的前置卡。
  - 拒绝任何有向环：对目标 `depends_on` 做 DFS 可达性检查，若从任一前置沿 `depends_on` 可回到 `card_id`，拒绝写入并返回具体环路径（例如 `cycle detected: card-a -> card-b -> card-a`）。

### 2.3 实时派生的依赖与阻塞判定

在 `Board` 上提供纯函数查询接口，供调度器、`list` 快照与 CLI 共用（单一事实源）：

1. **单条前置状态 `DependencyStatus`**：
   - `Satisfied`：前置卡存在于 `Board` 中且 `state == CardState::Done`（无论 `archived` 为 `true` 或 `false`）。
   - `Waiting`：前置卡存在于 `Board` 中且为非终态、非 `PreQueued`（`Queued` / `Running` / `NeedsYou` / `AwaitingMerge` / `MergeQueued`）。
   - `Failed`：前置卡存在于 `Board` 中且 `state == CardState::Failed`。
   - `Cancelled`：前置卡存在于 `Board` 中且 `state == CardState::Cancelled`。
   - `Missing`：前置卡在 `Board` 中不存在（已被 `purge` 物理删除）或异常处于 `PreQueued`。

2. **单卡阻塞判定（针对 `CardState::Queued`）**：
   - **Ready（可调度）**：`depends_on` 为空，或全部条目的 `DependencyStatus` 均为 `Satisfied`。
   - **Blocked - Waiting（正常等待前置）**：存在未满足条目，且所有未满足条目均为 `Waiting`。
   - **Blocked - Attention（异常阻塞）**：存在任一条目为 `Failed`、`Cancelled` 或 `Missing`。

3. **下游关系 `dependents(card_id)`**：
   - 返回所有未归档且 `depends_on` 包含 `card_id` 的卡片列表（按 `order` 排序），用于提示「谁在等本卡合并」。

### 2.4 调度行为

- `Board::next_startable()` 在筛选 `card.state == CardState::Queued` 的基础上，增加 `self.is_ready_to_start(card)` 过滤，再取 `order` 最小的一张。
- **不堵队**：若队首卡 B 被前置卡 A 阻塞，调度器直接跳过 B 并启动排在后面且已 Ready 的卡 C。
- **自动解锁**：一旦 A 合并完成并写回 `CardState::Done`，下一次 `driver/next` tick 时 B 自动变为 Ready，按既有流程基于最新 `main` 创建 worktree 并启动会话。
- **合并队列不受影响**：B 在开跑前已要求 A 进入 `Done`，合并队列 `MergeQueued` 保持现有 FIFO 规则不变。

---

## 3. CLI、IPC / RPC 协议与契约

### 3.1 CLI 命令（`yi-agent kanban`）

1. **入队与提升时声明依赖**：
   - `yi-agent kanban add <spec> <plan> [--depends-on <card-id>]... [--state-dir <dir>]`
   - `yi-agent kanban promote <id> <spec> <plan> [--title <t>] [--depends-on <card-id>]... [--state-dir <dir>]`
   - `--depends-on` 可重复传入多次。
   - `add-prequeued` 与 `add-merge` 不接受 `--depends-on`。
   - 投递前先结合 `board.json` 与 `inbox/` 待消费的非预排队文件做前置校验；校验失败不写盘，以非零退出码返回明确原因。

2. **新增 `deps` 动词（查看与事后编辑）**：
   - `yi-agent kanban deps <id> [--state-dir <dir>]`：输出该卡的前置依赖（含各前置当前状态与是否满足）以及被它阻塞的下游卡片列表。
   - `yi-agent kanban deps <id> --add <dep-id>... [--state-dir <dir>]`：追加前置依赖。
   - `yi-agent kanban deps <id> --remove <dep-id>... [--state-dir <dir>]`：移除指定前置依赖。
   - `yi-agent kanban deps <id> --set <dep-id>... [--state-dir <dir>]`：整表替换为指定依赖列表。
   - `yi-agent kanban deps <id> --clear [--state-dir <dir>]`：清空全部前置依赖。
   - 互斥约束：`--add`、`--remove`、`--set`、`--clear` 单次调用只能选其一；全部参数均省略时为只读查看。
   - 写路径与 `state` 命令同构：daemon 在线时走 IPC `card.deps`，离线时在 `persist::with_board` 文件锁内原子校验并写盘。

3. **`list` 终端输出增强**：
   - 对被阻塞的 `Queued` 卡附加可读摘要，例如 `[waiting: card-a (running)]` 或 `[blocked: card-a (failed)]`。

### 3.2 Inbox 消费两阶段保障（同 tick 依赖）

- `inbox::deliver_card` 与 `inbox::deliver_promote_card` 的投递 JSON 增加可选字段 `"depends_on": [...]`。
- `inbox::consume` 在完成「第一趟建卡」与「第二趟 promote」后，对本批携带 `depends_on` 的卡片按投递内容统一校验并写入 `depends_on`：
  - 允许同一 tick 内先投递 A 再投递依赖 A 的 B（不受文件名排序影响）。
  - 若某张卡的依赖校验失败（例如前置卡 A 同 tick 因校验失败被 reject，或引入成环），则回滚该新卡（若是 `add`）或撤回提升（若是 `promote`）并将该投递移入 `inbox/rejected/`，记录明确拒绝原因。

### 3.3 `list` 快照结构扩展

`BoardService::list()` 返回的每张卡片 JSON 新增以下向后兼容字段：

```json
{
  "depends_on": ["card-a", "card-b"],
  "dependency_items": [
    {
      "id": "card-a",
      "title": "卡片 A 标题",
      "state": "done",
      "archived": true,
      "status": "satisfied"
    },
    {
      "id": "card-b",
      "title": "卡片 B 标题",
      "state": "failed",
      "archived": false,
      "status": "failed"
    }
  ],
  "blocked_by": [
    {
      "id": "card-b",
      "title": "卡片 B 标题",
      "state": "failed",
      "reason": "failed"
    }
  ],
  "dependents": [
    {
      "id": "card-c",
      "title": "卡片 C 标题",
      "state": "queued"
    }
  ]
}
```

- `depends_on`：持久化的前置 ID 列表。
- `dependency_items`：`depends_on` 每一项的完整解析结果（含已归档 `Done` 前置卡的标题与 `archived: true`），前端抽屉直接渲染，无需自己从 `cards[]` 拼装（已归档卡不在 `cards[]` 中）。
- `blocked_by`：仅包含未满足的前置条目（`status != satisfied`），`reason` 取值 `waiting | failed | cancelled | missing`；当卡片不是 `queued` 或已全部满足时为空数组 `[]`。
- `dependents`：所有未归档且依赖本卡的下游卡片简要信息（`id`、`title`、`state`）。

### 3.4 Runner IPC、App-Server RPC 与受管契约

- **Runner IPC（`dispatch.rs`）**：
  - 新增 `card.deps`（受管清单名 `board/setDeps`，`is_write = true`，接入 `request_id` 幂等账本）。
  - 入参：`{ "id": "<card-id>", "depends_on": ["..."] }`（整表替换语义，避免并发增删产生状态分歧）。
  - 返回：`{ "id": "<card-id>", "depends_on": ["..."] }`。
  - 扩展 `enqueue`（`board/enqueue`）与 `promote`（`board/promote`）接受可选 `depends_on?: string[]`。
- **App-Server RPC（`rpc/kanban.rs`）**：
  - 新增 `kanban/setDeps`，要求 `Scope::Control`，校验 `project`、`card_id`、`depends_on` 后转发到对应项目 daemon 的 `card.deps`。
- **受管契约与 Skill**：
  - `yi-agent-rs/kanban/contract/managed-v1.json` 登记 `cli.deps`（`effect: Write`，`requiresProject: true`，`idempotent: false`）与 `ipc["card.deps"]`（`effect: Write`，`idempotent: true`），并同步更新 `dispatch.rs` 中的 `bare_method` 与 `is_write` 映射。
  - 更新 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`，在命令全景与操作说明中补充 `--depends-on` 和 `deps` 用法。

---

## 4. 卡片可视化状态表达与交互设计

桌面端、移动端、详情抽屉与 TUI 共用同一套状态语义与中英文 i18n 文案，确保「为什么没开跑」「在等哪张卡」「前置是否异常」「本卡阻塞了谁」四个问题一目了然。

### 4.1 卡片列表可视化（桌面 `KanbanCardItem` + 移动 `MobileKanbanView`）

被阻塞的卡片继续留在「排队中（`queued`）」列，通过三层视觉信号充分表达状态：

1. **状态徽章细分 `queued` 的三种子态**（统一在 `cardStatusMeta(card)` 中实现）：
   - **就绪排队中**（`blockedBy.length === 0`）：维持「排队中」+ 中性色点（`neutral`），`needsAttention: false`。
   - **等待前置**（`blockedBy.length > 0` 且全为 `waiting`）：显示「等待前置」+ 链条/锁形小图标 + `neutral` 色点（避免与真正需要人介入的 `warning` 混淆），`needsAttention: false`。
   - **前置异常阻塞**（`blockedBy` 中含任一 `failed` / `cancelled` / `missing`）：
     - 单一原因精确提示：「前置已失败」/「前置已取消」/「前置已删除」；混合异常时显示「前置异常」；
     - 使用红色色点（`danger`），且 **`needsAttention: true`**——自动计入顶部「需关注」角标，并可被「需关注」筛选器一键筛出。

2. **卡片内紧凑依赖摘要行**（无依赖且无下游的普通卡完全不渲染，零视觉噪音）：
   - **当本卡存在未满足前置（`blockedBy.length > 0`）**：在状态行下方显示一行紧凑摘要（单行截断，hover tooltip 展示全部未满足前置标题与状态）：
     - 正常等待（1 项）：`等「<A 标题>」合并`
     - 正常等待（多项）：`等「<A 标题>」等 N 项合并`
     - 异常阻塞：异常项优先排在首位并用 `danger` 色点/轻红文字提示，如 `前置「<A 标题>」已失败` 或 `前置「<A 标题>」已失败，另等 M 项`
   - **当本卡尚未 `Done` 且存在下游依赖（`dependents.length > 0`）**：在卡片元信息区显示轻量角标 `阻塞 N 项`（tooltip 列出下游卡片标题），提示用户该卡在关键路径上，优先合并可解锁下游。

3. **选中关联高亮**：
   - 当在看板上点击某张卡打开详情抽屉时，板面上它的**直接前置卡**与**直接下游卡**加上柔和描边高亮，无需画复杂连线即可一眼识别上下游。

### 4.2 详情抽屉（`KanbanCardDrawer`）

在详情抽屉的状态/详情区块下方新增「依赖关系」区块：

1. **前置依赖列表（`dependencyItems`）**：
   - 逐条展示前置卡标题 + 语义状态徽章（`已满足` / `进行中` / `待合并` / `排队中` / `已失败` / `已取消` / `已删除`）。
   - 若前置卡当前在可见板面上，整行可点击直接把抽屉切换到该前置卡；若已归档或已删除，显示静态徽章「已归档」/「已删除」且不可跳转。
   - **编辑态（仅 `card.state === "queued" && card.kind === "implementation"`）**：
     - 每条前置右侧提供「移除」按钮；
     - 下方提供「+ 添加前置依赖」选择器（支持按标题/ID 过滤搜索）；候选列表在前端自动过滤掉：本卡自身、`pre_queued` 卡、已在 `depends_on` 中的卡、以及添加后会构成环的卡（前端做一次同样的图可达性过滤，保证可选即合法，服务端仍兜底校验）；
     - 增删操作直接调用 `kanban/setDeps`，按钮显示提交态并禁用重复点击，成功后立即 `refresh()` 刷新板面；失败时在区块内就地展示错误提示。
   - **只读态（非 `queued` 或合并卡）**：隐藏添加/移除控件，保留前置清单供追溯；若 `dependencyItems` 为空且 `dependents` 为空且处于只读态，可隐藏整个依赖区块以保持抽屉简洁。

2. **下游卡片列表（`dependents`）**：
   - 展示所有依赖本卡的未归档卡片（标题 + 当前状态徽章），点击可直接切换抽屉到对应下游卡。

### 4.3 TUI 看板弹窗（`kanban_popup.rs`）

- 列表视图：对被阻塞的 `Queued` 卡在状态标签处标注 `[等前置]`（正常等待）或 `[前置异常]`（失败/取消/缺失）；对存在未归档下游的未完成卡标注下游数量提示。
- 详情视图：新增「前置依赖」与「下游卡片」两个段落，逐行展示 ID、标题与状态（本期 TUI 为只读展示）。

---

## 5. 边界情况与错误处理

1. **成环拦截**：自环、二元环、任意深度环均在核心层 `Board::validate_depends_on` 统一拒绝并返回环路径。
2. **并发状态竞争**：桌面端点击保存依赖的瞬间，若卡片恰好已被调度器认领为 `Running`，`card.deps` 在 `persist::with_board` 锁内二次检查状态并拒绝（`card <id> is no longer queued (state: running)`），前端收到错误后提示并刷新板面。
3. **前置卡归档 vs 删除**：
   - `archive` 保留在 `board.json` 中，已 `Done` 且归档的前置卡保持 `Satisfied`，不影响下游卡解锁；
   - `purge` 物理删除记录，若仍有 `Queued` 下游卡引用它，该前置自动派生为 `Missing`，触发异常阻塞高亮，用户可在抽屉或 CLI 中移除该依赖。
4. **旧数据与旧 daemon 兼容**：
   - 旧 `board.json` 缺 `depends_on` → 默认空列表；
   - 旧 daemon 未返回新字段 → 前端 `toCards` 与 TUI 客户端均默认回落为空数组，行为与改版前完全一致。

---

## 6. 测试与验收策略

1. **`yi-agent-kanban-core` 单元测试**：
   - `depends_on` 序列化往返与旧 `board.json` 兼容；
   - 校验规则全覆盖：自环、二跳/三跳环、前置不存在、前置为 `PreQueued`、本卡非 `Queued` 或 `Merge` 卡、重复前置去重；
   - 派生状态全覆盖：`Satisfied`（含已归档 `Done`）、`Waiting`、`Failed`、`Cancelled`、`Missing`、`dependents` 列表；
   - 调度测试：`next_startable` 跳过阻塞卡启动后续就绪卡、前置全 `Done` 后立即解锁、全部阻塞返回 `None`。
2. **`yi-agent-kanban-runner` 测试**：
   - `inbox::consume` 同 tick 建 A + 建依赖 A 的 B 成功；A 被 reject 时 B 同步被 reject；
   - `list()` 快照字段完整性（含已归档前置卡标题解析）；
   - `card.deps` IPC 测试（含 `request_id` 幂等、成环拒绝、非 `Queued` 拒绝）；
   - CLI `add --depends-on`、`promote --depends-on`、`deps` 各子参数与 `list` 阻塞输出。
3. **`yi-agent-app-server` 与契约测试**：
   - `kanban/setDeps` 权限校验（非 `Control` 拒绝）与 daemon 透传；
   - `managed-v1.json` 契约检查通过。
4. **桌面端与 TUI 测试**：
   - `kanbanColumns.test.ts`：新字段解析与 3 种 `queued` 子态（含 `needsAttention`）；
   - `KanbanCardItem.test.tsx` / `MobileKanbanView.test.tsx`：正常等待、异常阻塞、下游角标、关联高亮；
   - `KanbanCardDrawer.test.tsx`：前置/下游列表与点击跳转、`queued` 态添加/移除（含过滤 `pre_queued` 与成环候选）、非 `queued` 只读锁定；
   - `kanban_popup.rs`：TUI 列表标记与详情页依赖段落渲染；
   - 实现阶段完成后使用 `ui-screenshot` 实测卡片与抽屉在等待前置、前置失败、下游阻塞等状态下的视觉渲染效果。
