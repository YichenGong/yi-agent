# 项目组长 Agent 收缩重塑设计（Lead Agent Reshape）

日期：2026-12-02
状态：待审阅
替代与修订：
- 修订 [2026-10-17-project-lead-agent-design.md](./2026-10-17-project-lead-agent-design.md)（收缩后台巡检、阻塞回执与写控制）
- 替代 [2026-10-18-project-lead-agent-p3-control-design.md](./2026-10-18-project-lead-agent-p3-control-design.md) 的 P3-B 节（移除写控制工具与反向通道）
- 修订 [2026-10-18-project-lead-agent-p3-view-design.md](./2026-10-18-project-lead-agent-p3-view-design.md)（只读视野扩展至本项目看板卡片）
- 修订 [2026-10-20-lead-agent-flag-design.md](./2026-10-20-lead-agent-flag-design.md)（开关改为实时读取与多槽位生效）

模块：`yi-agent-app-server`、`yi-agent-flags`、`desktop`

## 1. 背景与动因

2026-10 中旬落地的 Project Lead Agent 经过全面代码与产品审查，暴露出**基础设施过重（Overdesign）与核心产品闭环欠缺（Underdesign）并存**的结构问题：

1. **产品定位与看板重叠且不联通**：看板（Kanban）已经转正成为默认的项目级多任务编排与工作树执行能力；而组长仍停留在实验开关后，且视野明确排除了看板卡片，造成多套并行心智。
2. **后台自主能力名不副实且风险高**：
   - 后台 30 秒巡检只接了 `AwaitingApproval` 一种唤醒（其余 4 种均为死代码），组长根本收不到「子会话完工」事件；
   - 写控制动作（`lead_interrupt_thread` / `lead_reject_thread`）在空闲会话上直接起新轮且无乒乓循环熔断，存在无人值守烧钱路径；
   - 4 套并行内存通道（`LeadInbox`/`LeadReplies`/`LeadControlInbox`/`LeadControlReplies`）与 30 字段的 `ServeLauncher` 带来沉重维护成本，且 `pending_lead_replies` 为只写不读的死账本。
3. **高危并发与一致性缺陷**：
   - 主循环 `select!` 分支内对有界队列（容量 8 / 16）做阻塞式 `send().await`，组长繁忙会直接卡死整个 `app-server` 主循环；
   - 阻塞式 `ask_lead` 在组长忙时静默排队并干等满 120 秒；
   - 组长没有角色 system prompt，惰性创建缺失 `sandbox_baseline` 导致重启后静默降级为只读；
   - `lead_agent_enabled` 在装配期拍快照，运行中切换开关不生效（与 `side_gate` / `kanban_gate` 行为不一致）。
4. **前端多项目断裂与口径漂移**：
   - 后端是「每项目一组长」，前端 `findLeadThread` 却在全部项目组里只选全局最早的一条放在侧栏最顶部，导致多项目下其它项目的组长静默降级为普通行；
   - 前端复制的 `isKanbanWorktree` 用前缀匹配 `kanban-*`，直接违背后端 `driver_worktree::is_driver_worktree` 精确匹配的约束；
   - 客户端首屏补建循环与服务端 `listAll` 懒建策略割裂，且远程 SSH 槽位误用本地开关值。

本次设计按**收缩重塑（一步到位）**原则，把 Lead Agent 收敛为**轻量、稳定、与看板互补的项目级常驻对话协调者**。

## 2. 新定位与目标

### 2.1 产品定位

**Lead Agent = 项目级常驻对话协调者（只读观察 + 决策备忘 + 接收单向汇报）。**

- **与看板的分工**：看板负责「任务排队、工作树隔离、自动派发与合流」；组长负责「跨普通会话与看板卡片的全局问答、进度汇总、长期决策与约定备忘」。
- **交互原则**：用户主动找组长对话，或普通会话用 `ask_lead` 发单向汇报；组长**不再**做无人值守的后台定时巡检，也**不再**直接打断或打回其它会话。

### 2.2 目标与非目标

**目标**：
1. 砍掉后台定时巡检、写控制通道/工具、阻塞式回执等待与死账本，消除主循环阻塞风险与无界循环风险。
2. 补齐组长专属系统提示词、惰性创建沙箱基线、以及按请求实时读取的开关门控。
3. 将组长只读视野（`lead_list_threads` / `lead_read_thread`）扩展到归属本项目的看板卡片会话（只读，严格隔离跨项目）。
4. 前端去掉全局单组长顶栏、客户端补建与重复路径判断，将每个项目的组长自然归位到各自项目分组的第一行，并修齐远程 SSH 开关读取与设置页提示。

**非目标**：
- 本次**不**将 `lead_agent` 转正（继续留在实验开关内，待新形态稳定后再单独决策）。
- 本次**不**实现「组长创建普通会话（决策 12）」或 `created_by` 字段。
- 本次**不**对 `memory.md` 做自动归纳压缩（仍维持追加式有界召回）。
- 本次**不**改动 TUI UI 或 daemon 隔离不变量。

## 3. 裁剪清单（删除范围）

| 类别 | 删除内容 | 说明 |
|------|----------|------|
| 后台巡检 | `lead_loop.rs`、`server/driver/lead.rs` 中的 tick 分组与 `lead_digest_latch`、主循环 `lead_ticker` 分支 | 彻底移除无人值守轮询 |
| 写控制 | `lead_control.rs`、`LeadInterruptTool`、`LeadRejectTool`、`apply_lead_control`、主循环 `lead_control_rx` 分支 | 组长回到严格只读观察者 |
| 阻塞回执 | `AskLeadTool` 的 `blocking` / `timeout_ms` 参数、`LeadReplies`、`pending_lead_replies`、`TurnPrompt.lead_request_id`、`settle_pending_lead_replies`、`lead_reply_text` | `ask_lead` 简化为纯单向投递 |
| 前端补偿 | `useHandshakeRecovery.ts` 中的 `ensureLeadBackfill`、`App.tsx` 中的 `leadEnsured`、`lib/leadThread.ts`（`findLeadThread` + `isKanbanWorktree`）、`ThreadSidebar.tsx` 顶部全局组长区与 `renderLeadRow` 副本、reveal 组长早退特例 | 由服务端统一懒建、前端按组内普通行变体渲染 |

## 4. 后端设计

### 4.1 单通道 + 非阻塞单向投递

1. **通道收敛**：
   - 只保留 `LeadInbox`（`broadcast::Sender<LeadEnvelope>`，单向：普通会话 → 组长）。
   - `LeadEnvelope` 精简为 `{ project_key, from_thread_id, message }`（不再携带 `request_id` / `blocking`）。
   - `ServeLauncher` 中的 6 个组长字段收敛为 **2 个**：`lead_inbox: LeadInbox` 与 `lead_gate: LeadGate`（不再携带 `lead_replies`、`lead_target`、`lead_control`、`lead_control_replies`）。
2. **`AskLeadTool` 契约**：
   - 入参收敛为 `{ message: string }`（必填、非空）；工具描述明确为「向本项目组长发送一条异步汇报/留言，立即返回不等待回复」。
   - 注册条件不变：`lead_gate.is_enabled() && !is_lead && !is_driver_worktree(session_cwd)`。
3. **非阻塞投递（根治主循环阻塞）**：
   - 主循环 `lead_rx` 分支收到 `LeadEnvelope` 后，定位或懒建目标项目的组长会话。
   - **热会话路径**（组长已在 `threads` 中）：对 `session.prompt_tx` 使用 **`try_send`** 而非 `send().await`。若返回 `TrySendError::Full`，立即放弃本次投递并记录 stderr 告警，**绝不在 `select!` 臂内等待**。
   - **冷会话路径**（组长未在内存中）：按既有冷启动路径拉起组长并投递（若启动失败记日志返回，不影响主循环其它事件）。
   - **不修改 `threads` 独占不变量**：所有投递决策仍在主循环中完成，但每一步都是非阻塞或快速失败。

### 4.2 服务端统一懒建组长

- 既然删除客户端 `ensureLeadBackfill`，由服务端 `thread/listAll`（`scan_workspace_metas`）成为列表期懒建的**唯一权威**：
  - 条件从 `seed_lead && metas.is_empty() && !is_driver_worktree(path)` 放宽为：`seed_lead && !metas.iter().any(is_lead_meta) && !is_driver_worktree(path)`。
  - 当 `lead_gate.is_enabled()` 为 `false` 时，`seed_lead` 为 `false`，不产生任何磁盘写入。
- `thread/lead` RPC 保留作为显式按项目获取/确保组长的入口（受 `lead_gate` 实时门控，关闭时返回 `-32601`）。

### 4.3 组长专属系统提示词

- 在会话运行时构建路径中（`runtime_binding` / `build_prompt_setup`），当 `is_lead && lead_gate.is_enabled()` 时，在默认 prompt、用户 prompt、项目指令（`AGENTS.md`）之后追加一段固定、简洁的组长角色指令：
  - 说明身份：当前项目的常驻组长（Project Lead），负责跨普通会话与看板卡片汇总进展、解答项目全局问题、沉淀长期决策与约定。
  - 说明工具边界：`lead_list_threads` / `lead_read_thread` 用于按需只读查看本项目会话与看板卡片，避免臆测；`lead_remember` / `lead_recall` 用于读写不可再生的决策理由与跨会话约定（不重复记录可从会话现算的状态）。
  - 说明只读纪律：组长不直接改写或打断其它会话；若需要用户介入某会话，直接在回复中指明会话标题与建议动作。

### 4.4 沙箱基线与工具权限收口

1. **修复惰性创建重启降级只读**：
   - 所有组长元数据创建入口（`thread/listAll`、`thread/lead`、`resolve_lead_target`）统一通过 `ensure_lead_meta_with_baseline` 写入当前宿主配置的默认 `SandboxBaseline`，不再传 `None`。
   - 对磁盘上已存在的历史无基线组长（`role == "lead"` 且 `sandbox_baseline == None`），在恢复路径中回退到当前宿主默认基线而非 `LegacyReadOnlyFallback`，避免存量组长重启后静默变只读。
2. **明确内部状态工具权限边界**：
   - `lead_memory`（读写 `<project>/.yi-agent/lead_memory/memory.md`）与 `lead_index`（只读扫描项目根及归属驱动工作树的会话存储）均强制限定在项目根目录及经 `driver_project` 验证的归属目录内，属于应用内部状态工具；其 `ToolMetadata` 保持 `requires_confirmation: false`（`lead_remember` 为 `read_only: false`，其余 3 个为 `read_only: true`），不受会话文件系统沙箱只读模式阻断。此契约在模块注释与测试中明文固定。

### 4.5 实时开关闭包（`LeadGate`）

- 参照 `side_gate::SideGate` 与 `kanban_gate::KanbanGate`，将 `lead_gate.rs` 中的静态 `bool` 改为可注入的实时判定闭包 `LeadGate = Arc<dyn Fn() -> bool + Send + Sync>`：
  - 生产入口 `from_process_environment()` 每次调用实时读取 `flags.json` / 环境变量 / `build_kind` 硬闸；
  - 测试入口可注入固定值或 `Arc<AtomicBool>` 模拟运行中热切换。
- 判定点统一消费 `lead_gate.is_enabled()`：
  1. `build_runtime_tooling`（决定是否注册 `ask_lead` 与 4 个 `lead_*` 工具）；
  2. `runtime_binding`（决定是否注入组长系统提示词）；
  3. `thread/lead` RPC（关闭时返回 `-32601`）；
  4. `thread/listAll`（决定是否懒建组长元数据）。
- 边界说明（与既有不热重载原则一致）：开关拨动后，RPC、列表下发、新会话和 `thread/resume` 立即按新状态生效；已经打开且未切换的老会话切走再切回（触发 `resume`）即可刷新工具集。

## 5. 组长只读视野扩展至看板卡片会话

### 5.1 发现机制（单一权威，零重复路径规则）

- `LeadListThreadsTool` 与 `LeadReadThreadTool` 在装配期除接收 `project_root: PathBuf` 外，同时接收 `workspaces: Arc<WorkspaceIndex>`（复用 `app-server` 既有全局工作区索引）。
- **归属判定规则**（与 `thread/listAll` 的 `fold_driver_cards` 完全同源）：
  1. 主目录：`project_root` 下的普通会话（跳过 `role == "lead"` 自身，跳过 `driver_project.is_some()` 且指向其它项目的条目）。
  2. 看板卡片目录：遍历 `workspaces.list()` 中当前磁盘存在（`is_dir()`）的目录，读取其会话 meta，筛选出 `meta.driver_project` 规范化后等于 `project_root` 的会话。
  3. 路径比较统一做 canonicalize（失败时回退原路径），确保软链/末尾斜杠不导致漏扫或误判。

### 5.2 工具行为与输出格式

- **`lead_list_threads({ limit? })`**：
  - 合并主目录普通会话与归属本项目的看板卡片会话，按 `updated_at` 降序排序后截取前 `limit` 条（默认 50，上限 200）。
  - 卡片会话在渲染行中附加 `[看板卡]` 标记，格式示例：
    `- <thread_id> [看板卡] 「<title>」 更新 <ts>（<n> 条） 最后：<last>`
  - 头部文案更新为如实声明：「本目录（`<project_root>`）共有 N 个会话（含归属本项目的看板卡片；来自磁盘快照，不含实时运行态）：」——移除原「状态变化会由后台唤醒推送」的过时表述。
  - 单个目录或单个转录读取失败时跳过并记 stderr，不让整个列表失败。
- **`lead_read_thread({ thread_id, limit? })`**：
  - 优先在 `project_root` 自身的 `ThreadStore` 中查找 `thread_id`；
  - 未命中时，在 `workspaces.list()` 对应的活目录中查找 `meta.thread_id == thread_id && canonical(meta.driver_project) == canonical(project_root)` 的目录并只读扫描其尾部窗口；
  - 两者均未命中则报错返回（严格拒绝越权读取其它项目的普通会话或卡片会话）。
  - 仍沿用流式尾部扫描与 `READ_MAX_BYTES = 32 KiB` 硬上限。

## 6. 前端设计

### 6.1 侧栏按项目组内第一行归位

- 移除 `ThreadSidebar.tsx` 顶部的独立组长区块、`renderLeadRow` 副本、以及 `leadId` 双重哨兵逻辑。
- 在每个项目组（`ThreadGroup`）渲染其 `threads` 列表时：
  - 当 `leadAgentEnabled === true` 时，从该组 `threads` 中找出 `role === "lead"` 的会话（若因历史并发存在多条，取 `created_at` 最早的一条作为本组组长）并将其排在本组列表**第一位**；
  - 直接复用现有的普通会话行渲染函数 `renderThread`，传入 `isLead: boolean` 控制三处轻量差异：
    1. 图标位显示 `<LeadAvatar />`；
    2. 隐藏置顶（pin）与删除（delete）操作按钮；
    3. 节点附带 `data-lead-row` 属性，由既有 `sidebarPress.ts` 拦截移动端长按菜单。
  - 当 `leadAgentEnabled === false` 时，不特殊置顶、不显示 `LeadAvatar`，组长会话按普通会话自然呈现（数据不删，符合 L5）。
- **自然消除的既有问题**：
  - 多项目各自拥有独立的组内第一行组长，不再出现「全局只显示一个组长」。
  - 组长行回到 `filterThreadTree` 正常过滤树内，搜索空状态（「无匹配会话」）不再在组长可见时误报。
  - reveal / 滚动定位走常规组内展开路径，删除组长早退特例。
  - `ThreadSidebar` 的 `leadAgentEnabled` prop 默认值改为 `false`（与生产 fail-closed 语义一致），测试显式传入 `true` / `false`。

### 6.2 清理客户端补建与漂移路径判断

- 删除 `useHandshakeRecovery.ts` 中的 `ensureLeadBackfill` 及 `App.tsx` 中的 `leadEnsured` ref。
- 删除 `desktop/src/lib/leadThread.ts`（`findLeadThread` 与 `isKanbanWorktree`）及其不再适用的单测，消除与后端 `driver_worktree::is_driver_worktree` 的口径漂移。

### 6.3 远程 SSH、设置页与工具卡片收口

1. **远程 SSH 按槽位读取开关**：
   - `leadAgentEnabled` 从全局单一布尔改为随当前活跃连接槽位（本地 / 远程）的 `flags/list` 结果读取；远程端未开启或为 release 构建（`-32601`）时，该槽位下 `leadAgentEnabled` 为 `false`，不再用本地开关状态去套远程项目。
2. **设置页提示与文案同步**：
   - `yi-agent-flags/src/registry.rs` 中 `lead_agent` 的 `summary` 更新为：「组长（lead agent）：项目级常驻协调会话，可只读查看本项目会话与看板卡片、接收留言并记录决策」。
   - `SettingsFlagsTab.tsx` 在 `lead_agent` 开关条目下展示一行生效说明：「开启后新会话与列表刷新立即生效；已打开的会话切换一次即可刷新工具集。」
3. **`ask_lead` 工具摘要**：
   - 在聊天流工具摘要映射中为 `ask_lead` 增加可读标签（例如「向组长留言」+ 截断后的消息预览），避免在普通会话中以原始工具名裸露。

## 7. 风险与对策

| 风险 | 对策 |
|------|------|
| 单向 `ask_lead` 在组长队列满时丢弃消息 | 队列容量 8 仅用于极端突发场景，丢弃时打 stderr 日志；相比卡死整个 `app-server` 主循环，丢弃单条异步汇报是明确更优的降级策略 |
| `thread/listAll` 对所有无组长项目懒建组长，首次开启开关时可能为多个旧项目落盘 meta | 仅在 `lead_gate.is_enabled()` 为 `true` 且 `!is_driver_worktree` 时触发；每个目录至多写一个小 meta 文件，走既有 `ensure_lead_meta` 幂等路径且在独立 `spawn_blocking` 任务中执行，不阻塞主循环 |
| `lead_list_threads` 扫描 `workspaces.list()` 带来额外磁盘 IO | 只扫描磁盘上仍存在的目录，且仅对 `driver_project` 命中 `project_root` 的条目才读转录尾部；对不存在或损坏目录宽容跳过 |
| 前端删掉 `ensureLeadBackfill` 后旧集成测试依赖两次 `listAll` | 同步更新 `App.test.tsx` / `useHandshakeRecovery.test.ts`，改为验证单次 `listAll` 即可直接展示服务端种好的组长 |

## 8. 测试与验收判据

1. **后端单测与集成测试（`yi-agent-app-server`、`yi-agent-flags`）**：
   - 编译验证：删除 `lead_loop`、`lead_control`、`LeadReplies`、`pending_lead_replies` 后 `cargo check --all-targets` 全绿。
   - 非阻塞投递：组长 `prompt_tx` 队列满时，`deliver_to_lead` 立即返回且不阻塞主循环处理并发 RPC。
   - 组长系统提示词：开启开关后组长会话装配出的 system prompt 包含组长角色指令；普通会话与关闭开关时不包含。
   - 看板视野打通：`lead_list_threads` 列出本项目普通会话与 `driver_project == project_root` 的看板卡片（带 `[看板卡]` 标记），排除其它项目的普通会话与卡片；`lead_read_thread` 可读本项目卡片尾部，拒绝跨项目 `thread_id`。
   - 沙箱基线：惰性创建的组长重启恢复后保持宿主默认基线，不静默降级为只读。
   - 开关实时生效：通过注入 `AtomicBool` 模拟运行中翻转 `LeadGate`，验证 `thread/lead`、`thread/listAll` 懒建与新会话工具装配即时响应。
2. **前端单测（`desktop`）**：
   - 多项目场景下，每个项目分组各自在第一行渲染本组组长（带 `LeadAvatar`、无 pin/delete 按钮）；
   - 关闭开关时组长回落为普通行；
   - 搜索仅命中组长标题时，不显示「无匹配会话」；
   - 移动端长按组长行仍不弹出操作菜单；
   - 远程槽位关闭开关时，即使本地开关开启也不在远程侧栏展示组长特殊样式；
   - `ask_lead` 在聊天流中渲染可读工具摘要。
3. **全量门禁**：
   - `cd yi-agent-rs && just ci` 全绿；
   - `cd desktop && npm test && npm run build` 全绿；
   - 同步更新 `docs/project-management/yi-agent-app-server.md`、`docs/project-management/desktop.md` 与 `docs/project-management/README.md`。
