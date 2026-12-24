# CES Demo 模式自动启用历史图片上限为 1 设计文档

- **日期**：2026-12-24
- **状态**：已确认，待实现
- **关联设计**：`docs/superpowers/specs/2026-12-24-ces-demo-mode-design.md`

---

## 1. 背景与目标

在 CES 现场演示环境（单并发、显存/上下文受限的端侧板卡）中，每次模型请求若携带多张历史图片（或同一轮通过 `view_image` 并行返回多张图片），容易触发上游推理服务显存溢出、延迟飙升或超过图片张数限制。

当前项目已经具备完整的「历史图片张数上限（`vision.max_history_images`）」请求投影与热生效链路：当 `vision.max_history_images = 1` 时，`AgentConfig::effective_request_max_images` 会把本次发往模型的图片张数收窄到 `1`，无论单轮查看多张图还是多轮累积历史图片，请求体中都只会保留最近 1 张图，其余图片自动投影为占位文本。

但目前打开「CES Demo 模式」开关并不会自动联动 `vision.max_history_images`，需要操作员手动去「运行参数」页修改。本设计的目标是：

1. **开启 CES Demo 模式时自动生效**：运行期自动将 `vision.max_history_images` 的生效上限收窄为 `1`（对主会话请求投影、子代理、`/context` 上下文卡片统一生效），且**不改写**用户的 `settings.json`。
2. **关闭 CES Demo 模式时自动还原**：关闭开关后立刻恢复用户原本的 `vision.max_history_images` 配置（未配置则恢复为默认不额外限制），不留脏数据。
3. **支持重启持久化与运行期热切换**：重启时随 `preferences.json` 中的 `ces_demo_enabled` 自动恢复；运行期拨动开关后，下一次请求 / 下一次 `/context` 读取立即生效，无需重启。
4. **开关下方注释同步说明**：在桌面端「设置 → 特色功能」的「CES Demo 模式」开关下方提示文案（中英文）中明确写出该行为（包括历史图片数量上限自动设为 1）。

---

## 2. 非目标

- **不改写 `settings.json`**：开启或关闭 CES Demo 模式不得向 `settings.json` 写入或删除 `vision.max_history_images`，避免覆盖或污染用户的个人运行参数。
- **不拦截 `view_image` 工具调用**：模型仍可正常调用 `view_image`；张数约束统一由现有的请求体图片投影链路（`effective_request_max_images` + `image_projection.rs`）保证每次发往模型最多携带 1 张图。
- **不新增独立的 UI 开关或配置键**：完全复用现有的「CES Demo 模式」开关（`ces_demo_enabled`）。
- **不影响 CLI 默认行为**：CLI 不加载桌面端的 `preferences.json` 开关，进程级闸门默认为 `false`，行为与现状逐字节一致。

---

## 3. 总体方案（方案 A：运行期动态收窄）

### 3.1 为什么下沉到 `yi-agent-runtime`

`vision.max_history_images` 的所有运行期消费者都通过 `yi-agent-runtime` 的 `RuntimeSettingsBinding` 解析当前有效值：

- 主会话 Agent 的每轮热快照：`RuntimeSettingsBinding::agent_source()` → `SessionSettingsSource::snapshot_inner()` → `resolve_operation()` → `LiveAgentSnapshot.max_history_images` → `yi-agent-core` `merge_static_and_live()` → `AgentConfig.user_max_history_images` → `effective_request_max_images()`。
- 切模型 / 后台探测热应用：`live_user_max_history_images()` → `source.snapshot()` → `AgentConfig.user_max_history_images`。
- `/context` 上下文卡片（热态与冷态）：`binding.max_history_images()` → `resolve_operation()`。
- 委派子代理：`yi-agent-subagent` 共享同一个 `RuntimeSettingsBinding`，通过 `agent_source()` 读同一份 `resolve_operation()`。

目前 `ces_demo_gate` 位于 `yi-agent-app-server/src/ces_demo_gate.rs`。将进程级 `AtomicBool` 闸门下沉到 `yi-agent-runtime::ces_demo_gate`（由 `yi-agent-app-server::ces_demo_gate` 重新导出），再在 `resolve_operation()` 中统一读取该闸门，就能用**一处唯一真源**同时覆盖以上全部消费者，且不破坏 crate 依赖方向（`yi-agent-app-server` 本就依赖 `yi-agent-runtime`）。

### 3.2 模块与行为设计

#### 1) `yi-agent-runtime::ces_demo_gate`（新建）

- 将进程级闸门 `AtomicBool` 与常量 `CES_DEMO_MAX_HISTORY_IMAGES: u32 = 1` 定义在 `yi-agent-runtime/src/ces_demo_gate.rs`，导出：
  - `pub const CES_DEMO_MAX_HISTORY_IMAGES: u32 = 1;`
  - `pub fn set_ces_demo_enabled(enabled: bool)`
  - `pub fn is_process_ces_demo_enabled() -> bool`
  - 辅助函数 `pub fn effective_max_history_images(configured: Option<u32>) -> Option<u32>`：
    - 当 `is_process_ces_demo_enabled()` 为 `true` 时，返回 `Some(CES_DEMO_MAX_HISTORY_IMAGES)`（即强制 `Some(1)`，即便用户手动配置过 `5` 也会压到 `1`，确保现场演示绝不超限；若用户未配置 `None` 同样为 `Some(1)`）。
    - 当 `is_process_ces_demo_enabled()` 为 `false` 时，原样返回 `configured`。
- 测试隔离：在 `yi-agent-runtime` 的 `#[cfg(test)]` 中提供 `CES_DEMO_GATE_TEST_LOCK` 和 `CesDemoGateGuard`；`yi-agent-app-server/src/ces_demo_gate.rs` 通过 `pub use yi_agent_runtime::ces_demo_gate::{CES_DEMO_MAX_HISTORY_IMAGES, effective_max_history_images, is_process_ces_demo_enabled, set_ces_demo_enabled};` 复用同一份进程级 `AtomicBool`（避免出现两份独立 static），同时保留其 `#[cfg(test)]` 内的 `CES_DEMO_GATE_TEST_LOCK` 与 `CesDemoGateGuard`。

#### 2) `yi-agent-runtime::live_settings::binding`（`resolve_operation`）

在 `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs` 的 `resolve_operation()` 中：

```rust
let configured_max_history_images = value("vision.max_history_images")
    .as_u64()
    .and_then(|value| u32::try_from(value).ok());
```

改为：

```rust
max_history_images: crate::ces_demo_gate::effective_max_history_images(
    value("vision.max_history_images")
        .as_u64()
        .and_then(|value| u32::try_from(value).ok()),
),
```

效果：
- `SessionSettingsSource::snapshot_inner()` 每次发请求前都会重新调用 `resolve_operation()`，因此开启/关闭 CES Demo 后，**下一次模型请求**立即按新上限裁剪图片，无需重启或重建会话。
- `RuntimeSettingsBinding::max_history_images()` 也走 `resolve_operation()`，因此 `/context`（热态与冷态）自动同步显示 `request_max_images = 1`；关闭后冷态立即恢复，热态在下一次请求/切模型后恢复。
- `settings/read` 读的是 `settings.json` 与 `FrozenRuntimeSources`，不会把用户的持久化配置改写为 `1`，关闭 CES Demo 后用户的原配置毫发无损。

#### 3) 无 `RuntimeSettingsBinding` 的冷态兜底（`yi-agent-app-server`）

在 `yi-agent-app-server/src/rpc/thread/content/context_read.rs` 的冷态分支中，如果宿主没有挂载 `live_settings` 绑定（测试夹具或静态装配场景）：

```rust
let live_user_cap = state
    .live_settings
    .map(|binding| binding.max_history_images())
    .unwrap_or_else(|| {
        crate::ces_demo_gate::effective_max_history_images(cfg.max_history_images)
    });
```

热态分支（第 122 行）：

```rust
let effective_user_cap = state
    .live_settings
    .map(|b| b.max_history_images())
    .unwrap_or_else(|| crate::ces_demo_gate::effective_max_history_images(None));
if let Some(user_cap) = effective_user_cap {
    status.request_max_images = match status.request_max_images {
        Some(current) => Some(current.min(user_cap)),
        None => Some(user_cap),
    };
}
```

以及无 `live_settings` 绑定时的静态装配兜底：在 `yi-agent-runtime/src/bootstrap.rs` 的 `build_agent_config` 中，仍保留 `cfg.max_history_images`，同时 `app-server` 生产路径始终挂载 `RuntimeSettingsBinding`，每次 `think_phase` 都会从 `live_settings` 拉取最新 `LiveAgentSnapshot`，覆盖 `effective.user_max_history_images`。

#### 4) 桌面端开关下方注释（i18n 文案）

更新 `SettingsFeaturesTab.tsx` 渲染的 `settings.features.cesDemoHint`（位于「CES Demo 模式」开关正下方的 `<p className="mt-1 text-xs text-fg-subtle">`）：

- **中文**（`desktop/src/lib/i18n/messages/zh/settings.ts`）：
  > `"为 CES 现场演示启用专用限制与约束：开启后在单并发板卡下首轮会话自动重命名将推迟到主回复结束后执行，且历史图片数量上限自动设为 1（不改写运行参数，关闭后恢复原设置）。默认关闭。"`
- **英文**（`desktop/src/lib/i18n/messages/en/settings.ts`）：
  > `"Applies dedicated constraints for CES live demos: defers first-turn automatic session renaming until after the main reply completes on single-concurrency hardware, and automatically caps history images at 1 (without overwriting runtime settings; restores your previous setting when turned off). Off by default."`

---

## 4. 关键边界与一致性检查

| 场景 | 预期行为 |
|---|---|
| CES Demo 关闭，用户未配置 `vision.max_history_images` | `effective_max_history_images(None)` 返回 `None`，与现状完全一致 |
| CES Demo 关闭，用户配置 `vision.max_history_images = 5` | 返回 `Some(5)`，与现状完全一致 |
| CES Demo 开启，用户未配置 `vision.max_history_images` | 返回 `Some(1)`，`settings.json` 保持未设置 |
| CES Demo 开启，用户配置 `vision.max_history_images = 5` | 返回 `Some(1)`（强制压到 1），`settings.json` 仍保留 `5` |
| CES Demo 开启，模型探测上限为 `3` | `effective_request_max_images` = `min(1, 3) = 1` |
| CES Demo 开启后，再关闭 | 立刻恢复为 `None`（或用户原配置的 `5`），无需重启 |
| 重启 `app-server` 且 `preferences.json` 中 `ces_demo_enabled: true` | 启动入口（`scoped.rs` / `single_project.rs`）已调用 `set_ces_demo_enabled(true)`，首轮即生效 `1` |
| 同一轮并行调用多次 `view_image` | `image_projection` 按 `max_images = 1` 裁剪请求体，发往模型的请求仅保留最近 1 张图 |
| 并行运行单元测试 | 所有拨动进程级 `CES_DEMO_ENABLED` 的测试均需持有 `CES_DEMO_GATE_TEST_LOCK` 并用 `CesDemoGateGuard` 自动复位 |

---

## 5. 验证策略

1. **`yi-agent-runtime` 单元测试**：
   - `ces_demo_gate` 模块测试：`effective_max_history_images` 在开关关闭/开启、配置为 `None` / `Some(5)` 时的返回值，以及 `CesDemoGateGuard` 退出复位。
   - `live_settings::binding` 单元测试：开启 CES Demo 时 `binding.max_history_images()` 与 `agent_source().snapshot().max_history_images` 均返回 `Some(1)`（覆盖用户未配置和已配置为 `6` 两种情况）；关闭后立即恢复为 `None` / `Some(6)`，且 `settings.json` 原文未被修改。
2. **`yi-agent-app-server` 集成测试**：
   - `context_read.rs`：通过 `ui/settings/write` 开启 `ces_demo_enabled: true` 后，读取 `/context` 返回 `request_max_images = 1`；关闭 `ces_demo_enabled: false` 后，恢复为原上限（且 `settings.json` 不被改写）。
   - `ces_demo_gate.rs`：确认 re-export 后 `set_ces_demo_enabled` 与 `yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled` 共享同一份原子状态。
3. **`desktop` 前端测试**：
   - `SettingsFeaturesTab.test.tsx`：断言 CES Demo 开关下方渲染的注释文案包含历史图片数量上限自动设为 1 的说明。
   - `cd desktop && npm test` 与 `cd desktop && npm run typecheck`。
4. **Rust CI**：
   - `cd yi-agent-rs && cargo fmt --all && just ci` 全绿。
