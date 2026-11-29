# Kanban 从实验功能转正为默认功能设计

日期：2026-11-30

## 1. 背景与目标

看板（Superpowers Kanban）此前作为 dev-only 实验功能登记在 `yi-agent-flags` 注册表中（键名 `superpowers_kanban`，默认 `false`，`build_kind != "dev"` 硬闸恒关）。目前看板已完全内建进 `yi-agent` 主二进制（`yi-agent kanban <verb>`）、具备项目级显式安装（`added.json`）、桌面入口与引导弹窗、按需自愈等完整能力，具备在正式版（`release`）与开发版（`dev`）默认可用的条件。

本次改造目标：

1. **移除全局实验开关**：将 `superpowers_kanban` 从 `yi-agent-flags` 注册表删除，设置页「实验功能」Tab 自动不再出现该勾选项。
2. **正式版与开发版同等可用**：解除 `kanban/add`、`kanban/remove`、supervisor 进程拉起、`kanban/board`、`kanban/merge*` 等全链路的 `build_kind == "dev"` 与 `flags.json` 门控。
3. **保留项目级显式装配边界**：未添加看板的项目依然保持干净（无 `added.json`、无清单、无常驻侧栏行、不启动进程）；只有在用户显式对某个项目点击「添加看板」后，该项目才装配清单并启动看板。
4. **保留项目级暂停能力**：看板进程自身默认开启推进，但仍尊重项目层/全局层 `preferences.json` 的显式 `superpowers_kanban: false`（例如 `yi-agent kanban off` / `on`），允许用户在不移除看板的前提下暂停单个项目的调度推进。
5. **平滑升级既有项目**：已添加过看板（存在 `added.json`）的既有项目，在 app-server 启动时由既有的 `upgrade_added_manifests` 自动把旧清单原地升级为新格式（带 `"always_on": true`），无需用户重新「添加看板」。

## 2. 非目标

- 不在设置页新增「看板全局开关」或迁移到「特色功能」Tab（看板已经是按项目显式「添加/移除」的默认功能，不需要全局总开关）。
- 不修改其它实验开关（`lead_agent`、`remote_ssh`、`side_conversation`）及 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸机制。
- 不修改看板核心状态机、合并队列、worktree 管理、引导弹窗（`KanbanGuideModal`）和 `superpowers-kanban` 的业务动词面。
- 不删除 `UnavailableReason::Disabled` 的线协议枚举值（前端与协议保留解析兼容旧后端，但新后端在默认路径下不再因全局开关返回 `Disabled`）。

## 3. 总体架构与关键决策

### 3.1 `yi-agent-flags`：遵循既有毕业规范

参照 `session_search` 与 `dynamic_island` 毕业先例：

- 删除 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中的 `KANBAN_FLAG` 常量与 `REGISTRY` 条目。
- 将 `the_kanban_flag_is_registered` 改为负向断言 `superpowers_kanban_is_not_a_flag`，显式断言 `find("superpowers_kanban").is_none()`，防止未来误重新登记成实验功能页的死开关。
- 更新 `yi-agent-rs/crates/yi-agent-flags/src/store.rs` 中 `status_for_switch_at` 的文档注释（不再引用 `KANBAN_FLAG`，继续保留该函数与 `a_manifest_declared_switch_needs_no_registry_entry`、`a_manifest_switch_is_still_subject_to_the_build_kind_gate` 测试，守住第三方/实验清单的安全属性）。

### 3.2 `yi-agent-supervisors`：清单新增显式 `always_on: bool`

为什么选择 `always_on: bool`（默认 `false`）而不是把 `switch_key` 改为 `Option<String>`：

- `switch_key` 保持必填非空，第三方/实验插件拼错字段名依然会解析失败（fail-closed），不破坏现有安全约束和大量测试夹具。
- 常开语义需要显式声明 `"always_on": true`，避免静默放行。
- `Supervisor::desired_on` 逻辑为：
  ```rust
  pub fn desired_on(&self, manifest: &SupervisorManifest) -> bool {
      manifest.always_on || self.flag_on(&manifest.switch_key)
  }
  ```
- 即使在 `build_kind == "release"` 且无 `flags.json` 的环境下，`always_on: true` 的清单也会被正常拉起；而 `always_on: false`（默认）的受控清单在 `release` 下仍然恒关。
- 既有 `refresh` 与 `upgrade_added_manifests` 机制天然按内容比对重写清单：看板清单加上 `"always_on": true` 后，app-server 启动时会自动把已添加项目的旧清单原地更新为带 `"always_on": true` 的新清单。

### 3.3 `yi-agent-kanban-core` 与 `yi-agent-kanban-runner`：默认开启推进，保留项目层暂停

看板进程自身在 `run_daemon` 主循环与 `BoardService::driver_step` 中解析调度开关：

- 原有规则：`resolve(global.or(host), project)`，两层都缺失时默认 `BoardSwitch::Disabled`；依赖读取宿主 `flags.json` 的 `superpowers_kanban: true` 才开启。
- 新规则：
  - 不再读取宿主 `flags.json`（看板已非实验 flag，正式版不存在 `flags.json` 里的该键）。
  - `yi_agent_kanban_core::switch::resolve(global, project)` 改为：**项目层覆盖全局层；两层都缺失时默认 `BoardSwitch::Enabled`**。
  - 若项目层 `.yi-agent/preferences.json` 显式写了 `{"superpowers_kanban": false}`（通过 `yi-agent kanban off`），则 `resolve` 返回 `BoardSwitch::Disabled`，该项目的推进与派发停止，但观测与 tick 序号照常推进；执行 `yi-agent kanban on` 后恢复 `BoardSwitch::Enabled`。
  - 若全局层 `~/.yi-agent/preferences.json` 显式写了 `{"superpowers_kanban": false}`，同样作为全局层生效，项目层可覆盖之。
  - `yi-agent-kanban-runner` 的 `manifest_json` 与参考清单 `yi-agent-rs/kanban/supervisors/superpowers-kanban.json` 均增加 `"always_on": true`，保持两边逐字一致（`the_self_described_manifest_matches_the_shipped_reference` 钉住）。
  - `read_host_flag` 与 `host_flags_path` 若不再有任何生产调用者，从 `yi-agent-kanban-core::switch` 中清理，避免死代码（触发 clippy / dead_code）。

### 3.4 `yi-agent-app-server`：解除 dev-only 与全局开关门控

1. **`kanban_gate.rs`**：
   - `from_process_environment()` 直接返回 `true`（看板为默认功能，所有构建类型恒开）。
   - 保留 `KanbanGate` 类型别名与注入点（`Arc<dyn Fn() -> bool + Send + Sync>`），使现有针对 `switch_on == false` 的防御性单测与向后兼容契约测试继续可测，同时不扩大重构范围。
   - 更新 `kanban_gate::tests`：删除依赖 `yi_agent_flags::find(KANBAN_FLAG).is_some()` 的断言，改为断言 `yi_agent_flags::find("superpowers_kanban").is_none()` 与 `from_process_environment() == true`。
2. **`rpc/kanban.rs`**：
   - `kanban/add` 与 `kanban/remove` 删除 `if yi_agent_flags::build_kind() != "dev" { return method_not_found }` 门控，使正式版与开发版同样支持添加/移除项目看板。
   - `install_project` 错误文案去除「请确认这是 dev 构建」字样。
   - `kanban/board`、`kanban/mergeRequest`、`kanban/mergeCancel`、`kanban/mergeRecover` 经由 `state.kanban_gate` 在生产环境恒为 `true`，正常执行按需自愈与命令转发。
3. **`kanban_rpc.rs`**：
   - `manifest_json` 新增 `"always_on": true`，与 `yi-agent-kanban-runner` 的自述清单和参考清单完全一致。
   - `upgrade_added_manifests` 在 app-server 启动时自动把已有项目的旧清单原地补上 `"always_on": true`。
   - 保留 `UnavailableReason::Disabled` 及 `board_outcome_for(..., switch_on: false, ...)` 分支作为显式关闭态的防御性契约。

### 3.5 `desktop` 前端：默认展示入口，移除全局开关依赖

1. **`desktop/src/hooks/useHandshakeRecovery.ts`**：
   - 删除 `setKanbanEnabled` 依赖、`flags/list` 中对 `superpowers_kanban` 的读取及 catch 中的 `setKanbanEnabled(false)`。
   - 保留 `flags/list` 请求本身（仍服务于 `lead_agent`）。
2. **`desktop/src/App.tsx`**：
   - 删除 `kanbanEnabled` state 与 `flagsCall` 中对 `superpowers_kanban` 的回灌。
   - `ThreadSidebar` 直接传 `onAddKanban={addKanban}`，不再传 `kanbanPaused`。
   - `ProjectKanban` 不再传 `paused`。
   - `refreshKanbanAdded` 仍在连接和 `sess.groups` 变化时正常执行。
3. **`desktop/src/components/ThreadSidebar.tsx`**：
   - 删除 `kanbanPaused` prop 及右键菜单中的「看板已暂停」不可点击项；已添加项目直接显示「打开看板」与「移除看板」，未添加项目直接显示「添加看板」。
4. **`desktop/src/components/ProjectKanban.tsx`**：
   - 删除 `paused` prop。
   - 保留 `reason === "disabled"` 渲染分支以兼容旧版后端或显式禁用应答，但将文案从「全局开关已关闭，在设置里重新打开开关即可恢复」改为客观表述：「看板当前已暂停。卡片数据仍然保留，恢复看板服务后即可继续使用。」
5. **设置页**：
   - `SettingsFlagsTab.tsx` 为通用渲染，后端不再返回 `superpowers_kanban` 后该项自动消失，无需改 UI。
   - `SettingsDialog.tsx`、`SettingsFeaturesTab.tsx`、`KanbanGuideModal.tsx` 无需改动。

### 3.6 文档与 Skill 同步

- `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`：更新 §5 开关说明，标明看板默认开启推进，项目层 `on`/`off` 可单独控制单个项目。
- `docs/project-management/yi-agent-flags.md`：登记 `superpowers_kanban` 毕业条目（与 `dynamic_island` 同格式）。
- `docs/project-management/superpowers-kanban.md`：更新顶部模块说明（移除 dev-only 实验开关描述，写明默认功能与 `always_on: true`、项目层偏好可暂停）。
- `docs/project-management/README.md`：同步模块索引计数（如有新增条目）。

## 4. 数据流与边界场景

| 场景 | 预期行为 |
|---|---|
| 正式版（`release`）全新安装，未添加看板的项目 | 右键菜单有「添加看板」；无常驻看板行；无 `added.json` 和清单；不启动看板进程 |
| 正式版对某项目点「添加看板」 | `kanban/add` 正常成功（不再 `method_not_found`），写入带 `always_on: true` 的清单与 `added.json`，拉起 daemon，自动打开看板并弹引导 |
| 正式版已添加项目的看板进程 | supervisor 看到 `always_on: true`，在 `release` 下照常拉起；runner 看到 `preferences.json` 缺失，默认 `Enabled` 正常消费 inbox 与派发 |
| 旧版本已添加看板的项目升级到新版 | app-server 启动时 `upgrade_added_manifests` 自动把旧清单重写为带 `always_on: true` 的新清单，daemon 正常拉起 |
| 某项目执行 `yi-agent kanban off` | 写 `<project>/.yi-agent/preferences.json` 的 `superpowers_kanban: false`；runner 停止消费与派发，观测照常推进，执行 `yi-agent kanban on` 恢复 |
| 正式版/开发版「设置 → 实验功能」 | 开发版不再出现 `superpowers_kanban`；正式版仍不显示「实验功能」Tab |
| 其它实验开关（`lead_agent` / `remote_ssh` / `side_conversation`） | 行为零变化，`release` 硬闸仍生效 |

## 5. 验证策略

- Rust 侧：
  - `cargo test -p yi-agent-flags`
  - `cargo test -p yi-agent-supervisors`
  - `cargo test -p yi-agent-kanban-core`
  - `cargo test -p yi-agent-kanban-runner`
  - `cargo test -p yi-agent-app-server`
  - `cargo fmt --all` 与 `just ci` 全绿
- 前端侧：
  - `cd desktop && npx tsc --noEmit && npx vitest run`
- 跨端契约核对：
  - 确认 `yi-agent-kanban-runner` 自述清单、`yi-agent-app-server/src/kanban_rpc.rs` 生成清单、`yi-agent-rs/kanban/supervisors/superpowers-kanban.json` 三份清单在除 `command` 外全部字段完全一致（均含 `"always_on": true`）。
