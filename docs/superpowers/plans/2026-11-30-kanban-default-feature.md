# Kanban 从实验功能转正为默认功能 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将看板（Superpowers Kanban）从 dev-only 实验开关移出，使其在正式版（`release`）与开发版（`dev`）默认可用，同时保留项目级显式添加/移除与项目级 `preferences.json` 暂停能力。

**Architecture:** 通过 6 个职责清晰的增量任务串联后端、看板核心、app-server 与桌面前端：① 从 `yi-agent-flags` 移除 `superpowers_kanban` 注册项；② 在 `yi-agent-supervisors` 清单中新增显式 `always_on: bool`（默认 `false`），使 `Supervisor::desired_on` 对常开清单绕过 `build_kind`/`flags.json`；③ 将 `yi-agent-kanban-core` 与 `yi-agent-kanban-runner` 的默认推进开关改为默认开启（尊重项目层/全局层 `preferences.json` 显式关闭）并在自述清单与参考清单中写入 `"always_on": true`；④ 解除 `yi-agent-app-server` 中 `kanban_gate` 与 `kanban/add` / `kanban/remove` 的 dev-only 门控并同步清单模板；⑤ 移除 `desktop` 前端对 `flags/list` 中 `superpowers_kanban` 的读取与 `kanbanPaused`/`paused` 门控；⑥ 同步 SKILL 与项目进度文档并完成全量验证。

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-supervisors`, `yi-agent-kanban-core`, `yi-agent-kanban-runner`, `yi-agent-app-server`), TypeScript / React / Vitest (`desktop`).

## Global Constraints

- 严禁在 `main` 分支直接修改代码；所有修改都在隔离 worktree 分支进行。
- 不修改其它实验开关（`lead_agent`、`remote_ssh`、`side_conversation`）及 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸机制。
- `SupervisorManifest.switch_key` 保持必填非空（fail-closed）；常开必须由 `"always_on": true` 显式声明。
- `yi-agent-kanban-runner` 自述清单、`yi-agent-app-server/src/kanban_rpc.rs` 生成清单、`yi-agent-rs/kanban/supervisors/superpowers-kanban.json` 三份清单在除 `command` 外全部字段必须完全一致。
- 提交前必须执行 `cargo fmt --all` 与 `just ci`（Rust）以及 `npx tsc --noEmit && npx vitest run`（desktop）。
- Commit message 使用 conventional commits，不写 `Co-Authored-By` 行。

---

### Task 1: 从 `yi-agent-flags` 注销 `superpowers_kanban` 实验开关

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs:26-64,217-246`
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/store.rs:102-107`

**Interfaces:**
- Consumes: 无
- Produces: `yi_agent_flags::find("superpowers_kanban") == None`；`KANBAN_FLAG` 常量从 `yi_agent_flags::registry` 移除。

- [ ] **Step 1: 将 `registry.rs` 的正向注册测试改为负向毕业断言（红灯）**

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中将 `the_kanban_flag_is_registered` 替换为：

```rust
    /// `superpowers_kanban` 已于 2026-11-30 从实验功能毕业为默认功能：
    /// 正式版与开发版同等可用，按项目显式「添加看板」启用，不再受
    /// `flags.json` 与 `build_kind == "dev"` 门控。若有人重新登记，会在
    /// 「实验功能」页里造出一个无效的死开关。
    #[test]
    fn superpowers_kanban_is_not_a_flag() {
        assert!(
            find("superpowers_kanban").is_none(),
            "superpowers_kanban graduated to a default feature; do not re-register it"
        );
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags --lib superpowers_kanban_is_not_a_flag`
Expected: FAIL，提示 `superpowers_kanban graduated to a default feature`（因 `REGISTRY` 中仍有该条目）。

- [ ] **Step 3: 删除 `KANBAN_FLAG` 常量与 `REGISTRY` 条目，并更新 `store.rs` 文档注释**

1. 在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中删除 `pub const KANBAN_FLAG: &str = "superpowers_kanban";`（及其上方注释）和 `REGISTRY` 中对应的 `FlagDef { name: KANBAN_FLAG, ... }` 条目。
2. 在 `yi-agent-rs/crates/yi-agent-flags/src/store.rs` 中更新 `status_for_switch_at` 的文档注释（102-107 行），去掉对已删除的 `crate::registry::KANBAN_FLAG` 的 doc link（避免 `cargo doc` / clippy 断链），保留该函数与 `a_manifest_declared_switch_needs_no_registry_entry`、`a_manifest_switch_is_still_subject_to_the_build_kind_gate` 两个测试。

- [ ] **Step 4: 运行 `yi-agent-flags` 全量测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags`
Expected: PASS（含 `superpowers_kanban_is_not_a_flag`、`every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`）。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs yi-agent-rs/crates/yi-agent-flags/src/store.rs
git commit -m "feat(flags): graduate superpowers_kanban out of experimental flags"
```

---

### Task 2: 在 `yi-agent-supervisors` 支持 `always_on: bool` 常开清单

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/manifest.rs:30-115,235-275`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs:178-197`
- Test: `yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs:1096-1121`

**Interfaces:**
- Consumes: 无
- Produces:
  - `SupervisorManifest.always_on: bool`（JSON 字段 `"always_on"`，缺省 `false`）
  - `Supervisor::desired_on(&self, manifest: &SupervisorManifest) -> bool`：当 `manifest.always_on` 为 `true` 时直接返回 `true`（不受 `build_kind` 和 `flags.json` 限制），否则回落 `self.flag_on(&manifest.switch_key)`。

- [ ] **Step 1: 编写失败的单测与集成测试**

1. 在 `yi-agent-rs/crates/yi-agent-supervisors/src/manifest.rs` 的 `#[cfg(test)] mod tests` 中新增测试：

```rust
    #[test]
    fn always_on_defaults_to_false_and_can_be_opted_in() {
        let default_json = r#"{"name":"m","command":"c","args":[],"switch_key":"k"}"#;
        let parsed = SupervisorManifest::parse(default_json).unwrap();
        assert!(!parsed.always_on, "always_on must default to false");

        let opt_in_json =
            r#"{"name":"m","command":"c","args":[],"switch_key":"k","always_on":true}"#;
        let parsed = SupervisorManifest::parse(opt_in_json).unwrap();
        assert!(parsed.always_on);
    }
```

2. 在 `yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs` 中紧邻 `a_release_build_never_starts_a_flagged_manifest` 新增测试：

```rust
/// 显式声明 `always_on: true` 的清单即使在 release 构建且无 flags.json 时也会启动。
#[test]
fn a_release_build_starts_an_always_on_manifest() {
    let _guard = spawn_serial_guard();
    let dir = tempfile::tempdir().unwrap();
    let workdir = dir.path();
    let marker = workdir.join("child.pid");
    let child = write_fake_child(workdir, &marker);
    write_manifest_json(
        &layout_for(workdir).manifests_dir(),
        "demo",
        &child,
        "example_plugin_switch",
        r#","always_on":true"#,
    );

    let mut supervisor = supervisor_for(workdir, "release");
    supervisor.reconcile();
    assert!(
        wait_for_pid_marker(&marker),
        "an always_on manifest must start in release builds without flags.json"
    );
    supervisor.stop_all();
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-supervisors --lib always_on_defaults_to_false_and_can_be_opted_in`
Expected: FAIL（`no field always_on on type SupervisorManifest`）。

- [ ] **Step 3: 实现 `always_on` 字段与 `desired_on` 逻辑**

1. 在 `yi-agent-rs/crates/yi-agent-supervisors/src/manifest.rs`：
   - 在 `SupervisorManifest` 结构体新增：
     ```rust
     /// 是否无条件启用，不依赖 `flags.json` 与 `build_kind == "dev"`。
     /// 默认 `false`，只有已转正为默认功能的内建组件才设为 `true`。
     pub always_on: bool,
     ```
   - 在 `RawManifest` 结构体新增：
     ```rust
     #[serde(default)]
     always_on: bool,
     ```
   - 在 `SupervisorManifest::parse` 构造返回值时填入 `always_on: raw.always_on`。
2. 在 `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs` 中修改 `desired_on`：
   ```rust
   pub fn desired_on(&self, manifest: &SupervisorManifest) -> bool {
       manifest.always_on || self.flag_on(&manifest.switch_key)
   }
   ```

- [ ] **Step 4: 运行 `yi-agent-supervisors` 全量测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-supervisors`
Expected: PASS（含新增的两条测试以及既有 `a_release_build_never_starts_a_flagged_manifest`）。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-supervisors/src/manifest.rs yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs
git commit -m "feat(supervisors): support always_on manifests bypassing experimental flags"
```

---

### Task 3: `yi-agent-kanban-core` 与 `yi-agent-kanban-runner` 默认开启推进并同步清单

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/switch.rs:36-131,170-290`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:435-463,3195-3212,6645-6709`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs:664-732,3152-3190`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs:1359-1383`
- Modify: `yi-agent-rs/kanban/supervisors/superpowers-kanban.json:1-20`

**Interfaces:**
- Consumes: Task 2 的 `always_on: true` 清单字段。
- Produces:
  - `yi_agent_kanban_core::switch::resolve(global: Option<SwitchValue>, project: Option<SwitchValue>) -> BoardSwitch`：两层均缺失时默认 `BoardSwitch::Enabled`；显式 `Disabled`（项目层优先于全局层）返回 `BoardSwitch::Disabled`。
  - `yi-agent-kanban-runner` 自述清单与 `yi-agent-rs/kanban/supervisors/superpowers-kanban.json` 均包含 `"always_on": true`。

- [ ] **Step 1: 在 `yi-agent-kanban-core/src/switch.rs` 更新默认行为测试（红灯）**

1. 将 `both_layers_missing_defaults_to_disabled` 改为：
```rust
    #[test]
    fn both_layers_missing_defaults_to_enabled() {
        assert_eq!(resolve(None, None), BoardSwitch::Enabled);
    }
```
2. 保留 `the_project_layer_overrides_the_global_layer`、`a_missing_project_layer_inherits_the_global_layer` 等测试；删除仅针对已废弃 `read_host_flag` / `host_flags_path` 的单测。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core --lib both_layers_missing_defaults_to_enabled`
Expected: FAIL（当前 `resolve(None, None)` 返回 `Disabled`）。

- [ ] **Step 3: 更新 `switch.rs` 实现**

在 `yi-agent-rs/crates/yi-agent-kanban-core/src/switch.rs`：
1. 修改 `resolve`：
```rust
/// 两层解析：项目层覆盖全局层；两层都缺失 → 默认开启。
///
/// 看板已转正为默认功能，不再依赖宿主 `flags.json`；项目层或全局层
/// `preferences.json` 显式写 `false`（如 `yi-agent kanban off`）仍可暂停推进。
pub fn resolve(global: Option<SwitchValue>, project: Option<SwitchValue>) -> BoardSwitch {
    match project.or(global) {
        Some(SwitchValue::Disabled) => BoardSwitch::Disabled,
        Some(SwitchValue::Enabled) | None => BoardSwitch::Enabled,
    }
}
```
2. 删除不再使用的 `host_flags_path` 与 `read_host_flag` 函数（若 workspace 内无其它引用）。

- [ ] **Step 4: 更新 `yi-agent-kanban-runner` 的开关解析、清单与测试**

1. `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`：
   - 修改 `switch_is_enabled(&self) -> bool`：只读全局层 `preferences.json` 与项目层 `preferences.json`，不再读 `flags.json`：
     ```rust
     fn switch_is_enabled(&self) -> bool {
         use yi_agent_kanban_core::layout::{global_preferences_path, project_preferences_path};
         use yi_agent_kanban_core::switch::{read_layer, resolve};
         let global_path = match self.home.as_ref() {
             Some(home) => Some(home.join(".yi-agent").join("preferences.json")),
             None => global_preferences_path(),
         };
         let global = global_path.as_deref().and_then(read_layer);
         let project = read_layer(&project_preferences_path(&self.state_dir));
         resolve(global, project).is_enabled()
     }
     ```
   - 清理 `service.rs` 测试夹具中多余的 `enable_switch`（写 `flags.json`），并把 `a_closed_switch_stops_dispatch_but_still_records_the_tick` 改为通过写 `home/.yi-agent/preferences.json` 的 `{"superpowers_kanban":false}` 关闭全局偏好层；把 `a_project_layer_off_wins_over_the_host_flag` 改为 `a_project_layer_off_wins_over_the_default_and_global_layer`（写全局 `preferences.json` 为 `true`、项目层为 `false`，断言不派发）。
2. `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`：
   - 清理 `service_with_one_card` 中不再需要的 `flags.json` 写入。
3. `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`：
   - 更新 `board_switch`：
     ```rust
     fn board_switch(state_dir: &std::path::Path) -> BoardSwitch {
         let global = global_preferences_path().as_deref().and_then(read_layer);
         let project = read_layer(&project_preferences_path(state_dir));
         resolve(global, project)
     }
     ```
   - 更新导入（移除 `SWITCH_KEY`, `host_flags_path`, `read_host_flag` 的未使用导入）。
   - 在 `manifest_json` 中增加 `"always_on": true`。
   - 在 `the_self_described_manifest_matches_the_shipped_reference` 测试中显式断言 `described.get("always_on").and_then(|v| v.as_bool()) == Some(true)`。
4. `yi-agent-rs/kanban/supervisors/superpowers-kanban.json`：
   - 增加 `"always_on": true` 字段（与 `cli.rs` 的 `manifest_json` 保持字段完全一致）。

- [ ] **Step 5: 运行 `yi-agent-kanban-core` 与 `yi-agent-kanban-runner` 测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core && cargo test -p yi-agent-kanban-runner`
Expected: PASS。

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core/src/switch.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs \
        yi-agent-rs/kanban/supervisors/superpowers-kanban.json
git commit -m "feat(kanban): default dispatch switch to enabled and mark manifest always_on"
```

---

### Task 4: 解除 `yi-agent-app-server` 的 dev-only 与全局开关门控

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs:1-85`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs:1-9,37-70,150-185,515-530`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs:321-346,555-575`

**Interfaces:**
- Consumes: Task 1（`yi_agent_flags::find("superpowers_kanban").is_none()`）、Task 2（`always_on: true`）。
- Produces:
  - `kanban_gate::from_process_environment() -> bool` 恒返回 `true`。
  - `kanban/add` 与 `kanban/remove` 在 `release` 与 `dev` 构建下均可用（不再返回 `method_not_found`）。
  - `kanban_rpc::manifest_json` 输出包含 `"always_on": true`，与 `yi-agent-kanban-runner` 自述清单一致；`upgrade_added_manifests` 启动时自动升级旧清单。

- [ ] **Step 1: 更新 `kanban_gate.rs` 与 `kanban_rpc.rs` 测试（红灯）**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs` 的 `tests` 中将旧断言替换为：

```rust
    #[test]
    fn kanban_is_no_longer_an_experimental_flag() {
        assert!(
            yi_agent_flags::find(KANBAN_FLAG).is_none(),
            "kanban graduated to a default feature and must not be in the experimental registry"
        );
        assert_eq!(
            KANBAN_FLAG,
            crate::kanban_rpc::switch_key(),
            "the gate and `kanban_rpc` keep the same key name for legacy manifests"
        );
    }

    #[test]
    fn the_process_environment_entry_is_always_on() {
        assert!(
            from_process_environment(),
            "kanban is a default feature in all build kinds"
        );
    }
```

2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs` 的清单测试（约 564 行）中补充断言：

```rust
        assert!(manifest.always_on, "the built-in kanban manifest must be always_on");
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_gate::tests`
Expected: FAIL（`from_process_environment()` 当前返回 `false`）。

- [ ] **Step 3: 实现 `kanban_gate.rs`、`rpc/kanban.rs`、`kanban_rpc.rs` 改动**

1. `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs`：
   - 将 `from_process_environment()` 改为直接返回 `true`，更新模块注释说明看板已转正为默认功能，保留 `KanbanGate` 闭包类型以便测试注入 `false` 验证防御性分支。
2. `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`：
   - 删除 `"kanban/add"` 臂（56-67 行）与 `"kanban/remove"` 臂（170-181 行）中的 `if yi_agent_flags::build_kind() != "dev" { ... method_not_found ... }` 块，并更新对应注释。
   - 更新 `install_project`（520-523 行）的错误文案，删除「请确认这是 dev 构建，或重新安装」中的 dev 构建字样，改为：
     `"看板二进制不存在：{}。请重新安装 yi-agent。"`
3. `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`：
   - 在 `manifest_json`（327-345 行）中增加 `"always_on": true`。
   - 检查 `kanban_rpc.rs` 其它断言 `manifest` 内容的测试，确保与新增 `"always_on": true` 一致。

- [ ] **Step 4: 运行 `yi-agent-app-server` 全量测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs
git commit -m "feat(app-server): enable kanban by default across dev and release builds"
```

---

### Task 5: 移除 `desktop` 前端的看板实验开关门控

- **Files:**
  - Modify: `desktop/src/hooks/useHandshakeRecovery.ts:144-146,248,395-418`
  - Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts:175-185,248-305`
  - Modify: `desktop/src/App.tsx:556-565,1285-1305,3075-3085,4858-4885,4945-4952`
  - Modify: `desktop/src/App.test.tsx:128-135,510-535,715-725,9726-10290`
  - Modify: `desktop/src/components/ThreadSidebar.tsx:175-185,250-265,1757-1805`
  - Modify: `desktop/src/components/ProjectKanban.tsx:180-218,488-500`
  - Modify: `desktop/src/components/ProjectKanban.test.tsx:65-75`

**Interfaces:**
- Consumes: Task 1 & Task 4（后端 `flags/list` 不再返回 `superpowers_kanban`；`kanban/add` / `kanban/remove` 默认可用）。
- Produces:
  - 桌面端在 release 与 dev 下默认对未添加看板的项目显示右键「添加看板」，对已添加看板的项目显示「打开看板」「移除看板」与常驻侧栏行。
  - `ThreadSidebar` 移除 `kanbanPaused` prop；`ProjectKanban` 移除 `paused` prop；`useHandshakeRecovery` 移除 `setKanbanEnabled` 依赖。

- [ ] **Step 1: 更新 `useHandshakeRecovery.test.ts` 与 `App.test.tsx` 的预期测试（红灯）**

1. 在 `desktop/src/hooks/useHandshakeRecovery.test.ts` 中：
   - 移除 `setKanbanEnabled` 桩与原先两条依赖 `superpowers_kanban` 的用例（249-262 行）。
   - 新增反向断言用例（参照 293 行灵动岛的写法）：即使 `flags/list` 返回了 `superpowers_kanban`，握手恢复也不再消费或派发任何看板开关状态。
2. 在 `desktop/src/App.test.tsx` 中：
   - 删除 `kanbanFlagEnabled` 桩状态、`flags/list` 中的 `superpowers_kanban` 行、`flags/set` 中对 `superpowers_kanban` 的写入、`beforeEach` 里的复位，以及 `describe("App 项目看板入口")` 内剩余保留用例开头的 `state.kanbanFlagEnabled = true;` 赋值行（9783-10283 行）。
   - 在 `describe("App 项目看板入口")` 中：
     - 删除 3 条「全局开关关着」旧用例（9852、9866、9893 行）和 1 条「在实验功能 Tab 拨开 `superpowers_kanban` 开关」旧用例（9909 行）。
     - 新增 1 条用例：在 `buildKind: "release"`（无 `flags/list` 接口）下，未添加项目的右键菜单依然有「添加看板」，已添加项目的右键菜单依然有「打开看板」与「移除看板」且常驻行正常显示。

- [ ] **Step 2: 运行前端看板测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts src/App.test.tsx -t '项目看板'`
Expected: FAIL（`App.tsx` 仍门控 `kanbanEnabled === true`）。

- [ ] **Step 3: 移除前端代码中的 `kanbanEnabled` / `kanbanPaused` / `paused` 门控**

1. `desktop/src/hooks/useHandshakeRecovery.ts`：
   - 删除 `setKanbanEnabled` 的类型定义（144-145）、解构（248）、`kanbanOn` 读取与回调（407-410）以及 catch 中的 `setKanbanEnabled(false)`（416）。
   - 保留 `flags/list` 读取 `lead_agent` 的逻辑，并在注释中注明看板已转正为默认功能，不再经 `flags/list` 门控。
2. `desktop/src/App.tsx`：
   - 删除 `kanbanEnabled` state（556-561）与传给 `useHandshakeRecovery` 的 `setKanbanEnabled`（3081）。
   - 删除 `flagsCall` 中 `read("superpowers_kanban")` 与 `setKanbanEnabled`（1290-1298），保留 `refreshKanbanAdded` 或仅在 `sess.groups` / 连接恢复时刷新（删除 `flagsCall` 里与看板无关的 `void refreshKanbanAdded()`）。
   - 在 `ThreadSidebar` 挂载处（4876-4881）：改为 `onAddKanban={addKanban}`，删除 `kanbanPaused={kanbanEnabled !== true}`。
   - 在 `ProjectKanban` 挂载处（4945-4950）：删除 `paused={kanbanEnabled !== true}`。
3. `desktop/src/components/ThreadSidebar.tsx`：
   - 删除 `kanbanPaused` prop 定义与默认值（180、255-260）。
   - 在项目右键菜单（1762-1786）删除 `kanbanPaused ? ...「看板已暂停」... :` 分支，已添加时直接渲染「打开看板」按钮。
4. `desktop/src/components/ProjectKanban.tsx` 与 `ProjectKanban.test.tsx`：
   - 删除 `paused` prop 定义、注释与 `useKanbanBoard` 中的 `&& !paused`（182、186-196、212）。
   - 将 489 行改为 `{reason === "disabled" ? (`，并将 494-497 行文案改为：
     `"看板当前已暂停。卡片数据仍然保留，恢复看板服务后即可继续使用。"`
   - 确认 `ProjectKanban.test.tsx` 的 `reason: "disabled"` 测试仍通过（断言「看板已暂停」）。

- [ ] **Step 4: 运行 TypeScript 类型检查与全量前端测试**

Run: `cd desktop && npx tsc --noEmit && npx vitest run`
Expected: PASS，零类型错误、全部 Vitest 用例通过。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useHandshakeRecovery.ts \
        desktop/src/hooks/useHandshakeRecovery.test.ts \
        desktop/src/App.tsx \
        desktop/src/App.test.tsx \
        desktop/src/components/ThreadSidebar.tsx \
        desktop/src/components/ProjectKanban.tsx \
        desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): expose kanban by default without experimental flag gating"
```

---

### Task 6: 同步 SKILL 与项目进度文档并完成全量 CI 验证

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/README.md`（若模块完成/总计计数变化）

**Interfaces:**
- Consumes: Task 1–5 的全部代码与测试结果。
- Produces: 文档与代码事实完全一致，全仓格式化与 `just ci` 全绿。

- [ ] **Step 1: 更新 `SKILL.md` 与项目进度文档**

1. `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`：
   - 更新 §5「开关」小节：说明看板已默认开启推进，`on`/`off` 用于在项目层 `.yi-agent/preferences.json` 单独暂停或恢复该项目的队列推进。
2. `docs/project-management/yi-agent-flags.md`：
   - 新增已毕业条目：`[x] superpowers_kanban 已从注册表毕业（2026-11-30）`，写明已删除 `KANBAN_FLAG` 与 `REGISTRY` 条目，判据为 `cargo test -p yi-agent-flags --lib superpowers_kanban_is_not_a_flag`。
3. `docs/project-management/superpowers-kanban.md`：
   - 更新顶部说明：看板已从 dev-only 实验开关转正为正式版/开发版默认功能（清单 `"always_on": true`，项目级显式 `added.json` 装配，项目层 `preferences.json` 可单独暂停）。
4. `docs/project-management/README.md`：
   - 核对并同步 `yi-agent-flags.md` 的完成/总计计数。

- [ ] **Step 2: 执行代码格式化与全量验证**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: 23 道门禁全绿（含 `fmt-check`、`lint`、`test`、`build`、`bindings-check`、`msrv-check` 等）。

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run
```
Expected: PASS。

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md \
        docs/project-management/yi-agent-flags.md \
        docs/project-management/superpowers-kanban.md \
        docs/project-management/README.md
git commit -m "docs: record kanban graduation to default feature"
```
