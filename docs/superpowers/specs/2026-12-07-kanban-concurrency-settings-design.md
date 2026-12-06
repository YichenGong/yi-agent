# 看板时段并发设置设计文档

**日期**：2026-12-07
**目标**：在桌面设置页新增「看板」Tab（并在看板顶栏加「并发设置」快捷按钮），支持按星期 + 24 小时时段配置全机并发上限与默认并发数，允许设为 `0` 以在高峰期暂停看板自动派发，同时确保并发统计合计「普通会话 + 看板任务」。

---

## 1. 背景与现状

本仓库已有大部分底层调度能力，但桌面端缺少设置入口，且并发下界尚不支持 `0`：

1. **后端时段日历模型已存在**（`yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs`）：
   - `ConcurrencyCalendar` 包含 `default_max_tasks`（默认并发）和 `windows: Vec<ConcurrencyWindow>`（星期多选 + 24 小时左闭右开 `[start, end)` / `all_day` + `max_tasks`）。
   - 全局配置落盘在 `$HOME/.yi-agent/plugins/superpowers-kanban/superpowers-kanban.toml`（并发字段只认全局层，项目层忽略）。
   - `limit_at(now)` 按窗口列表从上到下命中第一个匹配窗口，未命中回退到 `default_max_tasks`。
2. **「普通会话 + 看板任务」合计口径已存在**：
   - `yi-agent-app-server` 的 `session_driver::running_sessions` 统计本进程 `threads` 表中所有活跃会话（手工开的、看板起的、其他插件起的都在同一张表里）。
   - `yi-agent-kanban-runner` 的 `BoardService::machine_usage` 对整机活动表（`quota::observe_machine`）与宿主上报的 `sessions.running` 取 `max`（不相加，避免重复扣减），`launch_budget = limit_at(now).saturating_sub(machine_usage)`。
3. **当前缺口**：
   - `ConcurrencyCalendar::from_settings_json` 和 `decode_window` 拒绝 `0`（要求 `>= 1`），无法在高峰期暂停看板自动派发。
   - `yi-agent-app-server/src/rpc/kanban.rs` 尚无读写全局并发设置的 RPC。
   - 桌面端 `SettingsDialog` 无「看板」Tab，`KanbanHeader` 无设置跳转入口。

---

## 2. 需求与约束

1. **入口**：
   - 桌面设置页（`SettingsDialog`）新增「看板」Tab（桌面和手机端均可见，所有构建类型可见）。
   - 看板顶栏（`KanbanHeader`）在「使用说明」旁新增「并发设置」按钮，点击打开主设置页并直接定位到「看板」Tab。
2. **并发配置规则**：
   - 支持**默认并发数**（`default_max_tasks`）与多条**时段并发窗口**（`windows`）。
   - 每条窗口支持：星期多选（周一到周日，至少保留一天）、全天开关（`all_day`）、24 小时制起止时间（左闭右开 `[start, end)`，`end` 支持 `24:00` 表示当天结束，不支持跨午夜写法）、该时段并发上限（`max_tasks`）。
   - 默认并发数与时段并发上限均允许设为 `0`（合法范围 `0..=65535`）。设为 `0` 表示暂停看板自动派发新任务与合并回合，不强杀已运行会话，不影响用户手动发起普通会话。
   - 多条窗口重叠时，按列表顺序命中**从上到下的第一条**；因此 UI 必须支持调整窗口顺序（上移/下移）。
   - 时段按运行服务的机器本地时间判定；UI 无条件提示这一点。
3. **统计口径**：
   - 并发上限约束的是**整机普通会话 + 看板任务的总活跃数**，不是仅看板内并发。
   - 设置页顶部展示当前生效上限（`effective_limit`）与当前活跃会话总数（`running_sessions`），便于用户按服务负载实时对照调整。
4. **架构约束**：
   - `yi-agent-app-server` 直接依赖 workspace 内部 crate `yi-agent-kanban-core`，通过新增 `kanban/settingsRead` / `kanban/settingsWrite` RPC 读写全局配置文件（方案一）。不依赖项目或 daemon 是否启动，也不与 `kanban-core` 出现双份校验逻辑。
   - 调度器每拍重读全局 TOML，保存后下一拍自动热生效。
   - 写路径严格校验、原子落盘（tmp + rename），校验失败零落盘且保留前端用户输入。
   - 样式严格遵守桌面端 Tailwind v4 语义 token（`surface / panel / raised / line / line-strong / fg / fg-muted / fg-subtle / fg-faint`），兼容深浅主题与手机端 44px 触控目标。

---

## 3. 架构与数据流

```text
Desktop UI (SettingsKanbanTab / KanbanHeader)
  │  client.request("kanban/settingsRead" | "kanban/settingsWrite", params)
  ▼
yi-agent-app-server (rpc/kanban.rs)
  ├─ 复用 yi_agent_kanban_core::ConcurrencyCalendar 读写全局 TOML
  ├─ 读出 session_driver::running_sessions(state.threads) 作为实时负载
  └─ 原子写入 $HOME/.yi-agent/plugins/superpowers-kanban/superpowers-kanban.toml
  │
  ▼ (磁盘单一真源，每拍热读)
yi-agent-kanban-runner (service.rs)
  ├─ calendar().limit_at(Local::now())
  ├─ launch_budget = limit.saturating_sub(machine_usage)
  └─ budget == 0 时不派发新卡、不启动合并回合
```

---

## 4. 详细设计

### 4.1 `yi-agent-kanban-core`：允许并发上限为 `0`

文件：`yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs`

- `from_settings_json`：
  - `default_max_tasks` 去掉 `< 1` 拒绝分支，允许 `0..=u16::MAX`；缺失或非非负整数时报错 `"default_max_tasks must be a non-negative integer"`。
  - `interval_secs` 在本次 RPC 写路径中可缺省（见 4.2）：若 `from_settings_json` 仍要求 `interval_secs`（保持与 `kanban-runner` 现有调用方契约一致），则 `app-server` 在构造写入 JSON 或合并字段时保留原有 `interval_secs` / `archive_grace_hours` / `instance_wait_secs`。
- `decode_window`：
  - `max_tasks` 去掉 `< 1` 拒绝分支，允许 `0..=u16::MAX`；缺失或非非负整数时报错 `"max_tasks must be a non-negative integer"`。
- `ConcurrencyCalendar::from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError>`（新增辅助方法）：
  - 基于当前已加载的 `self`（保留 `interval_secs`、`archive_grace_hours`、`instance_wait_secs`），仅解析并严格校验 `default_max_tasks`（`0..=u16::MAX`）和 `windows`（数组，逐项 `decode_window`）。
  - 返回校验后的新 `ConcurrencyCalendar`，供 `app-server` 直接 `save_global_in(&home)`。
  - 这样既不破坏 `kanban-runner` 既有 `from_settings_json` 的完整字段契约，又避免 `app-server` 暴露或意外覆盖项目运行参数。

### 4.2 `yi-agent-kanban-runner`：确认 `limit = 0` 与合计口径行为

文件：`yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`、`yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs`

- 核对现有路径：
  - `limit_at(now) == 0` → `launch_budget` 返回 `0` → `driver_step_with_loaded` 中 `if budget > 0 && !settled_merge` 为假（不启动合并），`next_launch(budget, ...)` 因 `budget == 0` 直接返回 `None`（不派发新卡）；`lease::acquire_in(_, 0)` 也直接返回 `None`。
  - 手工通道 `board.next_launch` 同理：`budget = limit.saturating_sub(running)`，为 `0` 时不派发。
- 在 `yi-agent-kanban-runner/src/dispatch.rs` 补充回归测试：
  1. `default_max_tasks = 0` 或命中 `max_tasks = 0` 窗口时，即使 `sessions.running = 0` 且有排队卡/待合并卡，看板也不派发任何动作。
  2. 命中 `max_tasks = 5` 窗口时，宿主上报 `sessions.running = 5`（例如 2 个普通会话 + 3 个看板会话），看板不派发；上报 `sessions.running = 4` 时允许派发 1 个。

### 4.3 `yi-agent-app-server`：新增 `kanban/settingsRead` 与 `kanban/settingsWrite`

文件：
- `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`：添加 `yi-agent-kanban-core = { path = "../yi-agent-kanban-core" }`。
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`：新增两个 RPC 分支。

#### `kanban/settingsRead`
- **Scope**：`Observe`（任意可读客户端均可查看，与 `kanban/board` 同档）。
- **参数**：无必填参数（忽略多余参数）。
- **行为**：
  1. 解析 `home`（优先测试注入或 `std::env::var_os("HOME")` 非空；与 `ConcurrencyCalendar::load_merged` / `layout::global_settings_path` 保持同一来源，确保与 `kanban-runner` 读写同一份文件）。若无 `HOME`，回退 `ConcurrencyCalendar::default()`。
  2. 调用 `ConcurrencyCalendar::load_global_in(&home)` 读取全局配置。
  3. 计算 `effective_limit = calendar.limit_at(chrono::Local::now())`。
  4. 计算 `running_sessions = crate::session_driver::running_sessions(state.threads)`。
- **返回**：
  ```json
  {
    "default_max_tasks": 3,
    "windows": [
      {
        "days": "Mon-Fri",
        "start": "00:00",
        "end": "09:00",
        "all_day": false,
        "max_tasks": 5
      }
    ],
    "effective_limit": 5,
    "running_sessions": 2
  }
  ```

#### `kanban/settingsWrite`
- **Scope**：`Control`（不足返回 `RpcError::insufficient_scope(Scope::Control)`，与 `kanban/add` 同档）。
- **参数**：
  ```json
  {
    "default_max_tasks": 3,
    "windows": [
      {
        "days": "Mon-Fri",
        "start": "00:00",
        "end": "09:00",
        "all_day": false,
        "max_tasks": 5
      }
    ]
  }
  ```
- **行为**：
  1. 权限检查：`state.client_scope < Scope::Control` 直接拒。
  2. 解析 `home`：缺失时返回 `RpcError::internal("HOME 未设置，无法保存全局看板设置")`。
  3. 读出当前全局配置 `existing = ConcurrencyCalendar::load_global_in(&home)`。
  4. 调用 `existing.from_global_patch_json(&req.params)` 校验并合并；校验失败返回 `RpcError::invalid_params(err.to_string())`，**零落盘**。
  5. 调用 `updated.save_global_in(&home)` 原子落盘；IO 失败返回 `RpcError::internal(...)`。
  6. 返回归一化后的最新设置（与 `kanban/settingsRead` 相同结构，含最新 `effective_limit` 与 `running_sessions`）。

> **可测性设计**：将读写逻辑抽成可传入 `home: Option<&Path>` 与 `now: DateTime<Local>` 的纯辅助函数（如 `read_global_settings_in`、`write_global_settings_in`），单元测试用 `TempDir` 隔离，绝不污染真实 `$HOME`。

### 4.4 桌面前端：`desktop/`

#### 4.4.1 数据层 `desktop/src/lib/kanbanSettings.ts`（新建）
- 导出类型：
  - `KanbanConcurrencyWindow { days: string; start: string; end: string; all_day: boolean; max_tasks: number }`
  - `KanbanConcurrencySettings { default_max_tasks: number; windows: KanbanConcurrencyWindow[]; effective_limit: number; running_sessions: number }`
  - `KanbanSettingsCall = (method: "kanban/settingsRead" | "kanban/settingsWrite", params?: Record<string, unknown>) => Promise<unknown>`
- 星期工具：
  - `WEEKDAYS`（`Mon..Sun` 及中文简称 `一..日`）
  - `parseDays(spec: string): boolean[]`（解析 `Mon-Fri,Sun` 为 7 元布尔数组）
  - `renderDays(flags: readonly boolean[]): string`（将 7 元布尔数组压缩为 `Mon-Fri` / `Sat,Sun` 等规范串）
- 时间与数字校验：
  - `TIME_PATTERN = /^([01]\d|2[0-3]):[0-5]\d$/`、`END_TIME_PATTERN = /^(([01]\d|2[0-3]):[0-5]\d|24:00)$/`
  - `validateKanbanSettings(draft): string | null`：校验 `default_max_tasks` 为 `0..=65535` 整数；每条窗口至少选一天、`max_tasks` 为 `0..=65535` 整数、非全天时 `start`/`end` 格式合法且 `start < end`（`end === "24:00"` 恒大于合法 `start`）。
- 响应收敛：
  - `parseKanbanSettings(raw: unknown): KanbanConcurrencySettings`：不信任服务端 JSON，坏窗口过滤、缺失字段补安全默认值。
- 读写封装：
  - `readKanbanSettings(call)` → `call("kanban/settingsRead", {})` → `parseKanbanSettings`
  - `writeKanbanSettings(call, draft)` → `call("kanban/settingsWrite", { default_max_tasks, windows })` → `parseKanbanSettings`

#### 4.4.2 设置面板 `desktop/src/components/SettingsKanbanTab.tsx`（新建）
- Props：`{ call?: KanbanSettingsCall; isMobile?: boolean }`。
- 挂起加载：`useEffect` 调 `readKanbanSettings(call)`，保留 `savedSnapshot` 用于判断是否有未保存改动（`dirty`）。
- 界面分四块（全部使用 Tailwind v4 语义 token，无硬编码色值）：
  1. **当前负载状态卡片**：展示「当前生效上限：`effective_limit`」和「当前活跃会话：`running_sessions`（普通会话 + 看板）」，右上角带「刷新」按钮可重读实时状态。
  2. **默认并发数**：
     - 数字输入（`min={0}`、`max={65535}`、`step={1}`），支持直接输入 `0`。
     - 说明文案：「所有项目的看板任务与普通会话共用此上限；设为 0 时暂停看板自动派发，不影响手动会话。」
  3. **时段并发规则**：
     - 说明文案：「按运行服务的机器本地时间判定；多个时段重叠时命中从上到下的第一条，未命中则使用默认并发数。」
     - 每条规则卡片包含：
       - 星期 7 个切换按钮（一 二 三 四 五 六 日，`aria-pressed`，最后一个选中项 `disabled` 防空选）
       - 「全天」复选框（勾选时隐藏/禁用起止时间输入）
       - 24 小时制开始/结束时间输入（`type="text"` + `inputMode="numeric"` + `placeholder="00:00"` / `"24:00"`，比原生 `<input type="time">` 更可控，原生 time 控件无法输入 `24:00` 且在部分区域设置下强制显示 12 小时 AM/PM）
       - 并发上限数字输入（`min={0}`，`max={65535}`）
       - 操作按钮：上移（首条禁用）、下移（末条禁用）、删除
     - 「添加时段」按钮：新增一条默认规则 `{ days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 }`。
  4. **底部保存条**：
     - 「保存」按钮（`disabled={saving || !dirty}`），点击先走客户端 `validateKanbanSettings`，通过再发 `writeKanbanSettings`。
     - 失败时展示内联错误（`role="alert"`），**不清空用户输入**；成功时用后端归一化结果更新状态并显示短暂「已保存」提示。
- 手机端适配：按钮与输入框在 `isMobile` 下保持 `min-h-11`（44px 触控目标），规则卡片内控件自动换行。

#### 4.4.3 接入 `SettingsDialog`、`KanbanHeader`、`ProjectKanban`、`App.tsx`
- `desktop/src/components/SettingsDialog.tsx`：
  - `TABS` 在 `runtime` 后（或 `websearch` 后）新增 `{ id: "kanban", label: "看板" }`；导出 `type SettingsTabId = (typeof TABS)[number]["id"]`。
  - 新增可选 props：`initialTab?: SettingsTabId`、`kanbanSettingsCall?: KanbanSettingsCall`。
  - 当 `open` 由 `false` 变为 `true` 时，若传入 `initialTab` 且它在 `visibleTabs` 中，则将 `active` 设为 `initialTab`（手机端同时切入子页 `mobileLevel = "detail"`）。
  - 面板分支增加 `active === "kanban" && kanbanSettingsCall ? <SettingsKanbanTab call={kanbanSettingsCall} isMobile={isMobile} /> : null`。
- `desktop/src/components/KanbanHeader.tsx`：
  - 新增可选 prop `onOpenSettings?: () => void`。
  - 在「使用说明」按钮前渲染「并发设置」按钮（仅当 `onOpenSettings` 存在时显示）。
- `desktop/src/components/ProjectKanban.tsx`：
  - 新增可选 prop `onOpenSettings?: () => void`，透传给 `KanbanHeader`。
- `desktop/src/App.tsx`：
  - 新增状态 `const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTabId | undefined>(undefined)`。
  - 新增稳定回调 `kanbanSettingsCall`（复用 `clientRef` 调 `request(method, params)`，与 `kanbanCall` 同模式）。
  - `ProjectKanban` 传 `onOpenSettings={() => { setSettingsInitialTab("kanban"); prefs.setSettingsOpen(true); }}`。
  - `SettingsDialog` 传 `initialTab={settingsInitialTab}`、`kanbanSettingsCall={kanbanSettingsCall}`，并在 `onClose` 时重置 `setSettingsInitialTab(undefined)`。

---

## 5. 错误处理与边界情况

1. **后端未配置全局 TOML**：`kanban/settingsRead` 返回默认值（`default_max_tasks: 3, windows: []`），不报错。
2. **输入非法值（负数、`> 65535`、`start >= end`、非法时间如 `25:00`、空星期）**：前端保存前拦截并提示具体原因；后端同样独立校验并返回 `invalid_params`，保证零落盘。
3. **只读客户端（`Observe` 权限）**：可正常查看设置与实时负载；点保存时后端返回 `insufficient_scope`，前端原样提示权限不足。
4. **规则冲突/重叠**：按列表顺序命中第一条，UI 提供上移/下移按钮并在说明文案中写明优先级。
5. **并发设为 `0`**：仅阻止看板自动派发新任务和合并回合；已有运行中的会话继续执行；用户手动开启的普通会话不受任何限制。
6. **多项目与普通会话共享**：全局配置只有一份，所有项目的看板共享同一份上限；普通会话与看板会话由宿主统一计数，避免超发与重复扣减。

---

## 6. 验证标准

- **Rust**：
  - `cargo test -p yi-agent-kanban-core`：覆盖 `0` 并发、`from_global_patch_json`（保留运行参数 + 校验拒绝非法值）、TOML 往返。
  - `cargo test -p yi-agent-kanban-runner`：覆盖 `limit = 0` 不派发/不合并，以及普通会话 + 看板会话合计占满窗口上限时不派发。
  - `cargo test -p yi-agent-app-server`：覆盖 `kanban/settingsRead`、`kanban/settingsWrite`（默认回退、实时负载、Control 权限、非法零落盘、归一化回写）。
- **前端**：
  - `cd desktop && npm test`：覆盖 `kanbanSettings.ts` 工具函数、`SettingsKanbanTab` 交互（含设为 0、增删改排序、错误保留输入）、`SettingsDialog` 的 `kanban` Tab 与 `initialTab`、`KanbanHeader` 的「并发设置」按钮。
- **CI 门禁**：合并前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿，前端 `npm run build` 无类型/打包错误。
