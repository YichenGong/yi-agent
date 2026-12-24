# CES Demo 模式开关与首轮延迟重命名设计文档

## 1. 背景与目标

在 CES 现场演示环境中，桌面端后端连接的推理板卡仅支持单并发（concurrency = 1）。当前当用户在新建会话中发出第一条消息时，`yi-agent-app-server` 会在 turn 开始阶段同时发起两个 LLM 请求：

1. 主对话 turn 请求（`agent.run_tracked_blocks`）；
2. 首轮会话自动重命名请求（`tokio::spawn(generate_title_for_first_input(...))`）。

这两个请求在单并发板卡上会产生竞争，导致超时、排队卡顿或首字延迟异常。

本需求的目标是：
1. 在桌面端「设置 -> 特色功能」中新增「CES Demo 模式」开关，作为后续 CES 展示专用限制与约束的统一总开关。
2. 当该开关开启时，首轮会话自动重命名请求不再与主 turn 并发发起，而是推迟到首轮主 turn **正常完成并落盘**之后再异步发起；若首轮 turn 启动失败、执行出错或被用户中断，则跳过重命名并保留兜底截断标题。
3. 当该开关关闭（默认）时，行为与现状完全一致。

## 2. 总体架构与方案选择

沿用现有「特色功能」宿主偏好体系（与 `inference_telemetry_enabled`、`live_stage_enabled` 同构）：

- **持久化层**：`<workdir>/.yi-agent/preferences.json` 新增顶层布尔键 `ces_demo_enabled`，默认 `false`（缺文件 / 损坏 JSON / 缺键 / 非布尔一律 fail-closed 为 `false`）。
- **协议层**：复用现有 `ui/settings/read` 与 `ui/settings/write` JSON-RPC 方法，无需改动 `turn/start` 协议。
- **后端运行期闸门**：在 `yi-agent-app-server` 新增独立模块 `ces_demo_gate`（仿 `preview_gate`），维护进程级 `AtomicBool`，支持启动时从 `preferences.json` 载入与 `ui/settings/write` 写入时热切换。未来新增其他 CES Demo 限制或约束时，后端各模块只需查询同一个 `ces_demo_gate`。
- **首轮重命名分流**：在 `turn_driver.rs` 中根据 `ces_demo_gate::is_process_ces_demo_enabled()` 决定是立刻 `tokio::spawn` 重命名，还是延迟到本轮 `persist_and_finish_turn` 之后按终态条件触发。

## 3. 详细设计

### 3.1 持久化与配置键（`yi-agent-app-server/src/settings_store.rs`）

新增常量与读写函数：
- `pub const CES_DEMO_KEY: &str = "ces_demo_enabled";`
- `pub fn load_ces_demo_enabled(workdir: &Path) -> bool`：从 `preferences_path(workdir)` 读取 `CES_DEMO_KEY`，仅当值为 JSON 布尔 `true` 时返回 `true`，其余一律 fail-closed 返回 `false`。
- `pub fn save_ces_demo_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`：通过 `set_object_value(workdir, CES_DEMO_KEY, serde_json::Value::Bool(enabled))` 读-改-写并原子替换，保留其他顶层键。

### 3.2 进程级运行期闸门（`yi-agent-app-server/src/ces_demo_gate.rs`）

新增模块 `pub mod ces_demo_gate;`（在 `lib.rs` 中声明）：
- `static CES_DEMO_ENABLED: AtomicBool = AtomicBool::new(false);`
- `pub fn set_ces_demo_enabled(enabled: bool)`
- `pub fn is_process_ces_demo_enabled() -> bool`
- 测试隔离辅助（`#[cfg(test)]`）：
  - `pub(crate) static CES_DEMO_GATE_TEST_LOCK: tokio::sync::Mutex<()>`
  - `pub(crate) struct CesDemoGateGuard`（RAII 守卫，构造时设置值、Drop 时复位为 `false`，防止并行或失败用例泄漏进程级状态）

启动载入点（全部与 `set_live_preview_enabled` / `set_inference_telemetry_enabled` 对齐）：
1. `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`（两处初始化点）
2. `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
3. `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`

每处启动时调用：
```rust
crate::ces_demo_gate::set_ces_demo_enabled(
    crate::settings_store::load_ces_demo_enabled(&cfg.workdir),
);
```

### 3.3 JSON-RPC 读写与热切换（`yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`）

- **`ui/settings/read`**：
  - 读取 `let ces_demo_enabled = crate::settings_store::load_ces_demo_enabled(workdir);`
  - 在返回 JSON 中增加 `crate::settings_store::CES_DEMO_KEY: ces_demo_enabled`。
- **`ui/settings/write`**：
  - 在统一校验阶段解析 `req.params.get(crate::settings_store::CES_DEMO_KEY)`：
    - 缺省 -> `None`
    - 布尔 -> `Some(enabled)`
    - 非布尔 -> 立即返回 `RpcError::invalid_params("ces_demo_enabled must be a boolean")`（错误码 `-32602`），不得部分落盘同一请求中的其他键。
  - 在统一落盘阶段：若为 `Some(enabled)`，先调用 `save_ces_demo_enabled(workdir, enabled)` 落盘，成功后立即调用 `crate::ces_demo_gate::set_ces_demo_enabled(enabled)` 热切换。

### 3.4 首轮延迟重命名逻辑（`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`）

1. **首轮触发与分流**（原 `store.touch` 处）：
   - 声明 `let mut deferred_title_fallback: Option<String> = None;`
   - 当 `!user_prompt.trim().is_empty()` 且 `store.touch(&thread_id, Some(&user_prompt))` 返回 `Ok(true)` 时：
     - `let fallback = crate::thread_store::title_from(&user_prompt);`
     - 若 `crate::ces_demo_gate::is_process_ces_demo_enabled()` 为 `true`：不立即 `tokio::spawn`，而是设置 `deferred_title_fallback = Some(fallback);`
     - 若为 `false`：保持原有逻辑，立即 `tokio::spawn(generate_title_for_first_input(...))`。
   - **中途切换边界**：是否延迟以首轮 `touch` 时刻的开关状态为准，避免同一轮出现重复触发或漏触发。
2. **终态判定**：
   - 在本轮执行前声明 `let mut turn_completed_normally = false;`
   - 在内层事件消费循环中遍历 `translator.on_event(event)` 产出的通知 `n` 时，检查：
     ```rust
     if let crate::protocol::Notification::TurnCompleted {
         status: crate::protocol::TurnStatus::Completed,
         ..
     } = &n
     {
         turn_completed_normally = true;
     }
     ```
   - 凡以下路径，`turn_completed_normally` 均保持 `false`：
     - `agent.run_tracked_blocks(blocks).await` 返回 `Err(e)`（启动失败，直接 `continue`）；
     - turn 以 `TurnStatus::Failed` 结束；
     - turn 以 `TurnStatus::Interrupted` 结束（用户手动 `turn/interrupt` 或中断）；
     - 写帧失败等提前 `return` 路径。
3. **收尾异步触发（方案 B）**：
   - 在 `persist_and_finish_turn(...)` 执行完成之后（此时本轮已落盘、`TurnEvent::Finished` 已发出、会话状态已恢复 Idle），检查：
     ```rust
     if turn_completed_normally
         && let Some(fallback) = deferred_title_fallback.take()
     {
         tokio::spawn(generate_title_for_first_input(
             thread_id.clone(),
             user_prompt.clone(),
             fallback,
             Arc::clone(&provider),
             config.clone(),
             Arc::clone(&store),
             Arc::clone(&hub),
         ));
     }
     ```
   - 既有语义完全保留：5 秒超时（`TITLE_TIMEOUT`）、CAS 竞争保护（`set_title_if_unchanged`，若用户在 turn 期间手动改名则手动标题胜出）、成功后广播 `Notification::TitleChanged`、任何失败静默保留兜底截断标题。

### 3.5 桌面端 UI 与状态同步（`desktop/`）

1. **工具模块 `desktop/src/lib/cesDemo.ts`**：
   - `export const CES_DEMO_KEY = "ces_demo_enabled";`
   - `export function parseCesDemo(raw: unknown): boolean`（严格 `raw === true`）
   - `export function cesDemoFromSettings(settings: Record<string, unknown> | null | undefined): boolean`
   - `export async function writeCesDemo(call, enabled: boolean): Promise<void>`（调用 `RPC.uiSettingsWrite`）
2. **状态与握手**：
   - `desktop/src/App.tsx`：新增 `cesDemoEnabled` state（初始 `false`）、`cesDemoTouchedRef`（初始 `false`）、`onToggleCesDemo`（先置 `cesDemoTouchedRef.current = true`，调用 `writeCesDemo` 成功后更新 state）。
   - `desktop/src/hooks/useHandshakeRecovery.ts`：握手 `ui/settings/read` 响应类型补充 `ces_demo_enabled?: unknown`，并在 `!cesDemoTouchedRef.current` 时通过 `setCesDemoEnabled(cesDemoFromSettings(settings))` 恢复。
3. **设置页展示与透传**：
   - `MainLayout.tsx` -> `SettingsDialog.tsx` -> `SettingsFeaturesTab.tsx` 透传 `cesDemoEnabled` 与 `onToggleCesDemo`（与 `inferenceTelemetryEnabled`、`liveStageEnabled` 一致：非移动端渲染，移动端不传/不渲染）。
   - `SettingsFeaturesTab.tsx` 新增 checkbox 区块，样式与现有特色功能开关完全一致。
4. **i18n 文案**：
   - `desktop/src/lib/i18n/messages/zh/settings.ts`：
     - `"settings.features.cesDemo": "CES Demo 模式"`
     - `"settings.features.cesDemoToggle": "CES Demo 模式开关"`
     - `"settings.features.cesDemoHint": "为 CES 现场演示启用专用限制与约束（例如在单并发板卡下，首轮会话自动重命名将推迟到主回复结束后执行）。默认关闭。"`
   - `desktop/src/lib/i18n/messages/en/settings.ts`：
     - `"settings.features.cesDemo": "CES Demo Mode"`
     - `"settings.features.cesDemoToggle": "CES Demo Mode toggle"`
     - `"settings.features.cesDemoHint": "Applies dedicated constraints for CES live demos (for example, deferring first-turn automatic session renaming until after the main reply completes on single-concurrency hardware). Off by default."`

## 4. 错误处理与边界条件

- `preferences.json` 缺失、损坏或 `ces_demo_enabled` 非布尔 -> 读路径 fail-closed 返回 `false`。
- `ui/settings/write` 传入非布尔 `ces_demo_enabled` -> 返回 `-32602 Invalid params`，不污染磁盘或其他同时传入的键。
- 开启 CES Demo 且首轮 turn 失败/被中断 -> 跳过重命名，meta 保留 `touch` 写入的兜底截断标题，不发起额外的 LLM 请求。
- 开启 CES Demo 且用户在首轮 turn 运行期间手动重命名会话 -> turn 结束后即使触发重命名，CAS `set_title_if_unchanged` 检测到标题已被改写，手动标题胜出且不广播覆盖。
- 前端切换开关时若 `ui/settings/write` 失败 -> 不更新本地 UI state（与 `onToggleInferenceTelemetry`、`onToggleLiveStage` 一致）。

## 5. 测试与验收标准

### 后端（`yi-agent-app-server`）
1. `settings_store.rs` 单测：默认 `false`、读写往返、损坏/非布尔 fail-closed、与其它键共存。
2. `server/tests/model_settings.rs` 集成测试：`ui/settings/read` 默认返回 `ces_demo_enabled: false`；`ui/settings/write` 写入 `true`/`false` 往返成功并热更新 `ces_demo_gate`；非布尔值返回 `-32602` 且不污染磁盘。
3. `server/tests/title.rs` 集成测试：
   - **开启 CES Demo，正常完成**：使用可观测并发/时序的测试 Provider，验证主 turn 执行期间**没有**发起重命名请求（并发请求数为 1，无并发）；主 turn 完成后再发起重命名请求、更新 meta 标题并广播 `thread/titleChanged`。
   - **开启 CES Demo，首轮失败**：主 turn 返回 Error 结束后，验证重命名请求次数为 0，meta 保留截断兜底标题。
   - **开启 CES Demo，首轮被用户中断**：主 turn 进行中发 `turn/interrupt`，结束后验证重命名请求次数为 0，meta 保留截断兜底标题。
   - **关闭 CES Demo**：既有并发重命名用例全部继续通过。

### 前端（`desktop`）
1. `desktop/src/lib/cesDemo.test.ts`：`parseCesDemo`、`cesDemoFromSettings`、`writeCesDemo` 单测。
2. `desktop/src/components/SettingsFeaturesTab.test.tsx`：非移动端渲染 CES Demo 开关与文案、点击触发回调；未传 prop 或移动端不渲染。
3. `desktop/src/components/SettingsDialog.test.tsx` / `desktop/src/App.test.tsx`：设置弹窗透传、切换触发 `ui/settings/write({ ces_demo_enabled: true })`、握手 `ui/settings/read` 恢复 `ces_demo_enabled`。

### 项目进度文档
- 按项目规范同步更新 `docs/project-management/` 对应模块进度文件与 `docs/project-management/README.md`。
