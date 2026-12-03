# 角色模型路由新增 `Chore`（杂活）角色设计

**日期**：2026-12-03
**状态**：设计已确认

## 1. 目标与背景

当前 `yi-agent` 的角色模型路由体系（供 `spawn_agent` 子代理与 `lead_create_thread` 项目组长派发会话共用）包含 4 个角色：`explore`、`plan`、`coding`、`review`。

在实际使用中，存在大量低复杂度、偏机械执行或日常运维类的事务——例如清理已合并的 worktree 与分支、检查磁盘或服务状态、整理/归档文档与清单、执行固定格式的批量替换或巡检脚本。这类任务不属于以上四个角色：
- 不适合标为 `explore`（常常需要实际执行命令/写操作，而非只读调研）；
- 不适合标为 `coding`（没有复杂软件工程设计与调试需求，用高配编码模型浪费成本）；
- 省略 `role` 时，子代理回落到 `subagent_model`（或全局默认），而组长派发的会话会直接继承组长自身的高配模型，既不贴切也增加成本。

本设计在现有 `SubagentRole` 体系中新增第 5 个角色 **`chore`（杂活）**，保持与现有 4 个角色完全一致的架构、回退语义与零配置兼容策略：
- 用户可在桌面设置页（含移动端响应式视图）与 TUI `/model` 选择器中，为 `Chore` 单独绑定轻量、低成本模型；
- `spawn_agent` 与 `lead_create_thread` 同步开放 `role: "chore"`，并给出清晰的使用边界指引；
- 未配置 `chore` 时完全沿用既有回退链（`spawn_agent` 回落 `subagent_model → default_model → cfg`；`lead_create_thread` 跳过 `subagent_model` 直接继承组长模型）；
- 零数据库迁移，100% 向后兼容旧配置、旧客户端与旧 daemon。

---

## 2. 命名、展示与职责边界

### 2.1 命名决策

| 维度 | 选定方案 | 说明 |
|---|---|---|
| Rust 枚举变体 | `SubagentRole::Chore` | 与 `Explore` / `Plan` / `Coding` / `Review` 同属简洁英文单词 |
| 线格式 / JSON / `models.json` key | `"chore"` | 与 git conventional commits 的 `chore:` 约定一致，对 LLM 语义辨识度最高 |
| 英文展示名（`display_name()` / 角标 / 卡片徽标 / TUI） | `"Chore"` | 与 `Explore` / `Plan` / `Coding` / `Review` 保持统一风格 |
| 设置页展示标签 | `Chore` | 与现有四行一致（英文标签 + 中文副标题） |
| 设置页中文副标题 | `日常运维、清理与机械性整理` | 与现有四行长度和语气一致 |
| 排序位置 | 置于末尾：`["explore", "plan", "coding", "review", "chore"]` | 保持既有 4 个核心研发角色的相对顺序不变，新增项追加在末尾，降低老用户视觉跳动 |

不选用 `ops`（偏向生产运维，覆盖面窄于“文档整理/机械替换”）、不选用 `misc` / `general`（容易与“省略 `role` 走通用默认”混淆）。

### 2.2 职责边界与使用引导

- **适用场景（选用 `chore`）**：清理已合并 worktree/分支、磁盘/环境/服务状态例行检查、固定模板的文档归档或机械性整理、简单命令执行与重复性杂务。
- **不适用场景（不要用 `chore`）**：
  - 需要深入代码库调研分析 → 用 `explore`；
  - 需要架构设计、方案权衡或拆解 → 用 `plan`；
  - 需要功能实现、复杂重构或 bug 调试 → 用 `coding`；
  - 需要代码审校、风险检查与验收 → 用 `review`；
  - 无法归类或希望沿用默认/组长模型 → 省略 `role`。
- **与 `mode` 正交**：与既有 4 个角色一致，`role: "chore"` 仅决定模型路由与可观测元数据，不改写 `spawn_agent` 的 `mode`（`read_only` / `coding`）权限与 worktree 约束，也不改写 `lead_create_thread` 的权限继承规则。

---

## 3. 全链路设计

### 3.1 核心枚举（`yi-agent-core`）

文件：`yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs`

- `SubagentRole` 新增变体 `Chore`（排在 `Review` 之后）。
- `SubagentRole::ALL` 从 `[Self; 4]` 扩展为 `[Self; 5]`：
  ```rust
  pub const ALL: [Self; 5] = [
      Self::Explore,
      Self::Plan,
      Self::Coding,
      Self::Review,
      Self::Chore,
  ];
  ```
- `as_str()` 新增 `Self::Chore => "chore"`。
- `parse()` 新增 `"chore" => Some(Self::Chore)`（沿用大小写不敏感 + trim）。
- `display_name()` 新增 `Self::Chore => "Chore"`。

### 3.2 配置持久化与向后兼容（`yi-agent-runtime`）

文件：`yi-agent-rs/crates/yi-agent-runtime/src/models.rs`

- `ModelCatalog.subagent_role_models` 类型为 `BTreeMap<SubagentRole, String>`，底层读写、容错反序列化（`role_models_from_value`）和 `set_subagent_role_model` 均直接依赖 `SubagentRole::parse` 与泛型 map，**无需修改数据结构或序列化格式**。
- 仅更新注释中“四档”为“五档”并补充 `Chore` 相关单元测试。
- **向后兼容**：
  - **旧 `models.json`（无 `chore` 键，或无 `subagent_role_models` 字段）**：反序列化后 `subagent_role_models.get(&SubagentRole::Chore)` 为 `None`，自动走既有回退链，行为零变化。
  - **新 `models.json` 被旧版二进制读取**：旧版 `role_models_from_value` 对未知 key（`"chore"`）仅打 `tracing::warn!` 并忽略，不会导致整份 `models.json` 失效。
  - **删除模型清理悬空引用**：`model_rpc.rs::delete_model` 使用 `catalog.subagent_role_models.retain(|_, model| model != &name)`，自动覆盖 `Chore`。

### 3.3 回退规则（与现有角色完全一致）

1. **`spawn_agent` 路径**（`yi-agent-runtime::models::resolve_subagent_effective`）：
   - `subagent_role_models[Chore]`（且条目存在于 `catalog.models`）→ `subagent_model` →（若 `!cfg.model_injected`）`default_model` → 进程启动 `cfg`。
   - `WorkerRefresh` 的按角色分槽缓存 `HashMap<Option<SubagentRole>, (EffectiveKey, Arc<WorkerParts>)>` 自动支持 `Some(SubagentRole::Chore)`，无需结构改动。
2. **`lead_create_thread` 路径**（`yi-agent-app-server/src/server/driver/lead_actions.rs::resolve_lead_thread_model`）：
   - `subagent_role_models[Chore]`（且条目存在于 `catalog.models`）→ 继承组长当前模型（`model_ref` + `reasoning_effort` + `preserve_thinking`），**跳过 `subagent_model`**。
   - 命中 `Chore` 对应有效条目时，`reasoning_effort = None`、`preserve_thinking = true`（不串用组长原模型的推理档位）。
   - 未配置 `Chore` 或条目悬空时，平滑回落继承组长当前模型与推理参数。

### 3.4 工具 Schema、参数校验与提示词

1. **`spawn_agent`**（`yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`）：
   - `subagent_role_enum()` 与 `subagent_role_names()` 已从 `SubagentRole::ALL` 动态生成，枚举数组与拒绝文案会自动包含 `"chore"`。
   - 更新 `spawn_agent_description()`：将角色列表更新为 `'explore', 'plan', 'coding', 'review', 'chore'`。
   - 更新 `spawn_agent_schema()` 中 `role.description`：
     ```text
     Optional specialization that selects the configured model for this child: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification), 'chore' (routine maintenance, cleanup, and mechanical tasks). Omit for general tasks.
     ```
2. **`lead_create_thread`**（`yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`）：
   - 将 `LeadCreateThreadTool::schema()` 中硬编码的 `"enum": ["explore", "plan", "coding", "review"]` 改为由 `SubagentRole::ALL` 派生（或显式包含 `"chore"`，推荐统一由 `SubagentRole::ALL` 生成，防止未来再次漏改）。
   - 同步更新 `LeadCreateThreadTool::call()` 中的错误文案，由 `SubagentRole::ALL` 动态拼接（结果为 `"role must be one of: explore, plan, coding, review, chore"`）。
   - 更新 `LeadCreateThreadTool::description()`：角色列表更新为 `explore / plan / coding / review / chore`。
   - 更新 `role.description`：
     ```text
     Optional specialization that selects the configured model for this conversation from subagent role settings: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification), 'chore' (routine maintenance, cleanup, and mechanical tasks). Omit (or if that role is not configured) to inherit the lead's current model.
     ```

### 3.5 App-Server RPC、存储与协议绑定

1. **SQLite 与 IPC**（`yi-agent-store`）：
   - `tasks.subagent_role` 为 `TEXT` 列，存 `SubagentRole::as_str()`；IPC 字段直接序列化 `SubagentRole`。**无需数据库迁移**（保持当前 schema 版本不变）。
2. **Model RPC**（`yi-agent-app-server/src/model_rpc.rs`）：
   - `set_subagent_role` 已通过 `SubagentRole::parse(raw)` 校验，自动接受 `"chore"`。
   - 将 `InvalidParams` 错误提示中的硬编码列表改为由 `SubagentRole::ALL` 拼接（`expected one of explore, plan, coding, review, chore`），避免再出现文档/代码漂移。
3. **协议与 TS Bindings**（`yi-agent-app-server/src/protocol.rs` & `desktop/src/lib/generated/AgentChild.ts`）：
   - `AgentChild.subagent_role` 类型为 `Option<String>`，无需结构变更；更新字段文档注释补充 `chore`，并重新导出 TS bindings 确保 `just bindings-check` 通过。

### 3.6 前端 UI 与类型（桌面端与移动端响应式视图）

桌面端设置页（`SettingsModelsTab.tsx`、`SettingsModelList.tsx`）通过 `isMobile` prop 同时服务桌面端与移动端视图，两者共用同一套角色元数据常量。

1. **`desktop/src/lib/models.ts`**：
   - `SubagentRole` 联合类型新增 `"chore"`：
     ```ts
     export type SubagentRole = "explore" | "plan" | "coding" | "review" | "chore";
     ```
   - `SUBAGENT_ROLES` 追加 `"chore"`。
   - `SUBAGENT_ROLE_META` 追加：
     ```ts
     { role: "chore", label: "Chore", description: "日常运维、清理与机械性整理" },
     ```
2. **`desktop/src/components/SettingsModelsTab.tsx` & `SettingsModelList.tsx`**：
   - 均已遍历 `SUBAGENT_ROLES` / `SUBAGENT_ROLE_META` 渲染，自动获得：
     - 第 5 行 `<select id="models-role-chore-select">`，标签 `Chore`，副标题 `日常运维、清理与机械性整理`，首项 `跟随子 agent 默认`；
     - 折叠态 `overrideCount` 统计自动包含 `chore`；
     - 模型清单角标区按顺序展示 `Chore` 角标。
   - 无需额外布局改造，桌面端与 `isMobile` 视图均自动适配。
3. **`desktop/src/lib/subagents.ts` & `TraceTimeline.tsx`**：
   - `ROLE_LABELS` 新增 `["chore", "Chore"]`，保证显式映射（不依赖首字母大写兜底），并更新注释。

### 3.7 TUI `/model` 选择器（`yi-agent`）

文件：`yi-agent-rs/crates/yi-agent/src/tui/app.rs`

- `ModelPicker::new_subagent_roles` 已遍历 `SubagentRole::ALL`，自动渲染第 5 行 `Chore` 并支持 `Enter` 进入单角色选择、`Esc` 退回角色列表、保存与清除。
- 更新注释中的“4 个角色 / 4 角色”为“各角色 / 角色列表”，并补充测试断言。

---

## 4. 错误处理与边界情况

| 场景 | 预期行为 |
|---|---|
| 旧 `models.json` 缺少 `chore` 键 | 反序列化正常，读取为 `None`，`spawn_agent` 回落 `subagent_model → default_model → cfg`，`lead_create_thread` 回落组长模型 |
| 旧版二进制读取含 `"chore"` 的新 `models.json` | 忽略未知 key 并记录 warn，不破坏其余配置 |
| `model/setSubagentRole` 传入 `role: "chore"` + 存在的 `name` | 原子写入 `subagent_role_models.chore`，返回 `{ "ok": true }` |
| `model/setSubagentRole` 传入 `role: "chore"` + `name: null` / `""` | 清除 `chore` 覆写，退回跟随默认 |
| 删除正在被 `chore` 引用的模型条目 | `model/delete` 锁内原子清理 `subagent_role_models.chore` |
| `spawn_agent` 或 `lead_create_thread` 传入非法 `role` | 立即返回参数错误，错误文案列出全部 5 个合法角色名，不创建任务或会话 |
| `lead_create_thread` 传 `role: "chore"` 且未配置（但 `subagent_model` 已配） | 跳过 `subagent_model`，直接继承组长模型与推理参数 |

---

## 5. 测试与验收计划

1. **Rust 单元测试与集成测试**：
   - `yi-agent-core`：`subagent_role_roundtrip_and_parse` 断言 `SubagentRole::ALL.len() == 5`，覆盖 `Chore` 的 `as_str`、`display_name`、`parse`（含大小写与空白）及 serde 往返。
   - `yi-agent-runtime`：验证 `models.json` 对 `chore` 的读写、缺省回退链（`resolve_subagent_effective`）、`set_subagent_role_model(..., SubagentRole::Chore, ...)` 与清除。
   - `yi-agent-subagent`：验证 `spawn_agent` schema 包含 `"chore"`、`spawn_role` 接受 `"chore"`、非法值报错包含 `"chore"`、`WorkerRefresh` 能将 `SubagentRole::Chore` 路由到独立模型。
   - `yi-agent-app-server`：
     - `lead.rs`：`LeadCreateThreadTool` schema 枚举含 5 项、解析 `"chore"`（含大小写与空白）、非法值错误文案含 `chore`。
     - `lead_actions.rs`：`resolve_lead_thread_model` 覆盖 `SubagentRole::Chore` 命中（清空 `reasoning_effort`、重置 `preserve_thinking = true`）与未配置/悬空回落组长模型。
     - `model_rpc.rs` & `model_settings.rs`：`model/setSubagentRole` 设置/清除 `chore`、`model/delete` 清理 `chore` 引用、非法 role 错误文案含 `chore`。
     - 重新生成 TS bindings 并验证 `just bindings-check` 通过。
   - `yi-agent`（TUI）：验证 `SubagentRoles` 面板展示 5 个角色（含 `Chore`）及选择/写盘流程。
2. **前端测试**：
   - `desktop/src/lib/models.test.ts` 与 `desktop/src/lib/subagents.test.ts`：覆盖 `chore` 枚举顺序与 `formatSubagentRoleLabel("chore") === "Chore"`。
   - `desktop/src/components/SettingsModelsTab.test.tsx`：展开后断言 5 个角色下拉框（含 `Chore`、`id="models-role-chore-select"`）、覆写计数、保存与清除 `chore`。
   - `desktop/src/components/SettingsModelList.test.tsx`：断言 `chore` 绑定模型的 `Chore` 角标展示与顺序。
3. **全量门禁与文档同步**：
   - 业务代码实现阶段须通过 `cd yi-agent-rs && cargo fmt --all && just ci` 与 `cd desktop && npm test`。
   - 同步更新 `docs/project-management/` 对应模块条目与完成判据。
