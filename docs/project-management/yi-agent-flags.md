# yi-agent-flags

## 实验功能：持久模式（long-running persistent mode）（spec 2026-12-26-persistent-mode-experimental-design）

设计见 [实验功能：Persistent Mode（长跑持久模式）设计](../superpowers/specs/2026-12-26-persistent-mode-experimental-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-26-persistent-mode-experimental.md)。`persistent_mode` 是 dev-only 实验开关（默认关，release 构建恒关）：开启后用户可在主会话内用 `/persistent` 临时进入长跑持久模式（滚动时间预算 + `sleep` 工具），控制器在 `yi-agent-core`，门控在 `yi-agent-app-server` / TUI / desktop。

- [x] `persistent_mode` 进注册表 — `registry.rs:27` 新增 `pub const PERSISTENT_MODE_FLAG: &str = "persistent_mode"`（`registry.rs` 顶层 `REGISTRY`，非 re-export），`registry.rs:51-57` 的 `FlagDef`：`summary` = 「长跑持久模式：允许在主会话中通过 /persistent 临时开启滚动时间预算与 sleep 工具」、`owner: "yichen"`、`expires_on: "2027-06-30"`、`default: false`。判据：`cargo test -p yi-agent-flags --lib registered_flags_carry_complete_metadata`、`just test-crate yi-agent-flags`（20 passed）

## 模块说明

功能开关（feature flags）的唯一判定点。让功能可以先合入 `main`、默认对用户不可见，
只有 `-dev` 构建能逐项打开。设计见
[2026-10-20-feature-flags-design.md](../superpowers/specs/2026-10-20-feature-flags-design.md)，
实现计划见 [2026-10-20-feature-flags-impl.md](../superpowers/plans/2026-10-20-feature-flags-impl.md)。

## 范围边界

**做什么：**
- `registry.rs`：全部 flag 的静态注册表（名字、说明、责任人、过期日、默认值）
- `store.rs`：`$YI_AGENT_HOME/flags.json` 的读写与取值链
- `error.rs`：未注册键、落盘失败

**不做什么：**
- 不做 CLI / RPC / UI 入口（分别在 `yi-agent`、`yi-agent-app-server`、`desktop`）
- 不做按用户/租户的开关分群，不做 A/B 实验度量

## Features

## 推理速度可视化（spec 2026-12-09-inference-speed-visualization）

设计见 [推理速度可视化侧栏设计](../superpowers/specs/2026-12-09-inference-speed-visualization-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-09-inference-speed-visualization.md)。**2026-12-21 毕业**：`inference_telemetry` 已从注册表移除，改为 `<workdir>/.yi-agent/preferences.json` 的 `inference_telemetry_enabled` 偏好（设置页「特色功能」Tab，release 构建同样可用、默认关）；下方条目保留为历史并已改写为毕业记录。

- [x] `inference_telemetry` 已从注册表毕业（2026-12-21）— 原 `INFERENCE_TELEMETRY_FLAG` 常量与 `REGISTRY` 条目（及正向用例 `the_inference_telemetry_flag_is_registered`）已删除，改由 `registry.rs 的 `graduated_flags_are_not_re_registered` 反向断言 `find("inference_telemetry").is_none()`，因此设置页「实验功能」Tab 不再出现这一项（`flags/list` 由 `REGISTRY` 动态产出）；既有 `flags.json` 里的残留 `"inference_telemetry"` 键读时被忽略、不阻断启动。功能转为正式版内建可选功能：偏好持久化在 `preferences.json` 的 `inference_telemetry_enabled`（默认关、fail-closed，dev 与 release 同等可用），入口在设置页「特色功能」Tab，宿主侧落点见 app-server 与 desktop 模块文档。历史注册形态：原条目 `default: false`、`expires_on: "2027-06-30"`、`owner: "yichen"`，由 `store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)` 强制 fail-closed。设计见 [推理速度可视化毕业设计](../superpowers/specs/2026-12-21-inference-telemetry-features-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-21-inference-telemetry-features.md)。判据：`cargo test -p yi-agent-flags --lib graduated_flags_are_not_re_registered`；`cargo test -p yi-agent-flags --lib`（20 passed，含 `every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`）；`! grep -rn "INFERENCE_TELEMETRY_FLAG" yi-agent-rs/`。

- [x] 注册表是唯一真源 — `src/registry.rs` 的 `REGISTRY`；未登记的键读时忽略、写时 `FlagError::UnknownFlag`。判据：`cargo test -p yi-agent-flags`（17 passed）含 `writing_an_unregistered_name_is_refused`、`unknown_keys_in_the_file_are_ignored`
- [x] 默认全关 — `registry.rs` 的 `every_flag_defaults_to_off` 钉住：`default: true` 的注册项会让测试失败（合并即改用户可见行为是不允许的）。判据：新增一个 `default: true` 的项后 `cargo test -p yi-agent-flags` 失败
- [x] 过期日强制 — 每项必填 `expires_on: "YYYY-MM-DD"`；`no_flag_is_past_its_expiry_date` 到期即失败，失败信息同时给出「删掉」与「续期」两条出路；`expiry_dates_are_iso_formatted` 钉住格式。判据：把任一 `expires_on` 改成过去日期后 `cargo test -p yi-agent-flags` 失败且信息含 flag 名
- [x] 取值链与来源可查 — `store.rs` 的 `status_at` 顺序为「构建类型硬闸 → 环境变量 `YI_AGENT_FLAG_<NAME>` → `flags.json` → 默认」，`Source::{BuildKind,Env,File,Default}` 说明值来自哪一层。判据：`cargo test -p yi-agent-flags` 的 `an_env_override_beats_the_file`、`a_dev_build_reads_the_file`、`the_build_kind_gate_wins_over_everything`
- [x] stable 硬闸无逃生口 — `status_at` 第一行 `if build_kind != "dev" { return (false, Source::BuildKind) }`，放在取值链内部而不是调用点（调用点分散一定会漏）。构建类型由 binary 启动时 `set_build_info()` 注入，未注入按 `release` 处理（fail-closed）。判据：`cargo test -p yi-agent-flags` 的 `a_nogit_build_is_treated_like_release`、`the_build_kind_gate_wins_over_everything`；端到端 `YI_AGENT_BUILD_KIND=release cargo build -p yi-agent && ./target/debug/yi-agent flags status x` 报 `source: build-kind`
- [x] 坏文件不阻断启动 — `flags.json` 读不出来或不是合法 JSON 时当作空表，下一次写入覆盖为合法结构。判据：`cargo test -p yi-agent-flags` 的 `a_corrupt_file_reads_as_empty_instead_of_failing_startup`
- [x] 写入是原子替换 — 先写 `flags.json.tmp` 再 `rename`，避免读者看到半截 JSON。判据：`store.rs` 的 `write_at`；`a_saved_value_round_trips` 覆盖读写往返
- [x] 第二个 flag：`superpowers_kanban` — 已于 2026-11-30 毕业，见下条 `superpowers_kanban 已从注册表毕业`。当时它管的是**进程起停**（`Supervisor::desired_on` 只读全局 `flags.json`），关掉即停掉整个看板 daemon 含调度。
- [x] `superpowers_kanban` 已从注册表毕业（2026-11-30）— 原 `KANBAN_FLAG` 常量与 `REGISTRY` 条目（及 `the_kanban_flag_is_registered` 正向用例）已删除，改由 `registry.rs` 的 `graduated_flags_are_not_re_registered`（原 `superpowers_kanban_is_not_a_flag`，2026-12-28 表驱动化）反向断言 `find("superpowers_kanban").is_none()`，因此设置页「实验功能」Tab 不再出现这一项；`status_for_switch_at` 与其两条安全用例（`a_manifest_declared_switch_needs_no_registry_entry`、`a_manifest_switch_is_still_subject_to_the_build_kind_gate`，`store.rs`）保留（监督器仍用它读**清单声明的** `switch_key`，这是通用能力、不再是看板专属 flag）。看板默认功能的落点：`yi-agent-supervisors` 清单新增 `always_on`（JSON 键 `"always_on"`，默认 `false`），`desired_on` = `manifest.always_on || flag_on(switch_key)`，故正式版无 `flags.json` 也起进程；`crates/yi-agent-kanban-core/src/switch.rs:40` 的 `resolve` 两层偏好都缺失时默认 `Enabled`，并删除了 `host_flags_path` / `read_host_flag`，不再读宿主 `flags.json`；项目层 `preferences.json` 写 `{"superpowers_kanban": false}`（`yi-agent kanban off`）仍可暂停派发。判据：`cargo test -p yi-agent-flags --lib graduated_flags_are_not_re_registered`；`cargo test -p yi-agent-supervisors --lib always_on_defaults_to_false_and_can_be_opted_in` 与 `--test supervisor a_release_build_starts_an_always_on_manifest`；`cargo test -p yi-agent-kanban-core --lib switch::tests::both_layers_missing_defaults_to_enabled`
- [x] `side_conversation` 进注册表（旁问转实验功能）— 已于 2026-12-02 毕业，见下条 `side_conversation 已从注册表毕业`。当初（2026-11-30）它是与 `remote_ssh` 同构的 dev-only 实验开关：`registry.rs` 的 `SIDE_CONVERSATION_FLAG`，默认 `false`、release 硬闸下恒关、dev 构建可在设置页「实验功能」逐项打开；能力位自 2026-11-30 起已收敛为单一 `capabilities.side_conversation_v2`。
- [x] `side_conversation` 已从注册表毕业（2026-12-02）— 原 `SIDE_CONVERSATION_FLAG` 常量与 `REGISTRY` 条目（及 `the_side_conversation_flag_is_registered` 正向用例）已删除，改由 `registry.rs` 的 `graduated_flags_are_not_re_registered`（原 `side_conversation_is_not_a_flag`，2026-12-28 表驱动化）反向断言 `find("side_conversation").is_none()`，因此设置页「实验功能」Tab 不再出现这一项（`flags/list` 由 `REGISTRY` 动态产出）；既有 `flags.json` 里的残留 `"side_conversation"` 键读时被忽略、不阻断启动。旁问转为正式版与开发版同等默认常开、不新增设置开关：`yi-agent-app-server` 的 `side_gate::from_process_environment` 恒返回 `true`（dev/release 一致），`rpc/flags.rs` 的「关掉开关即 `close_all`」分支随之删除；`yi-agent` TUI 的 `SideRuntime` 去掉运行期 flag 判读（`channels.side.is_some()` 即能力），`/help` 无条件展示旁问段；`desktop` 前端移除 `flagsCall` 的开关热同步与 `SideCapabilityRegistry.updateSupported`，保留 `initialize` 与 `-32010` 自愈的能力位协商。能力位 `capabilities.side_conversation_v2` 与 `yi-agent-runtime` 的 `SideManager::close_all`/`CloseReason::FeatureDisabled` 保持不动（用于兼容旧版远端宿主与显式关闭态契约）。判据：`cargo test -p yi-agent-flags --lib graduated_flags_are_not_re_registered`；`cargo test -p yi-agent-app-server --lib side_gate`（含 `side_conversation_is_no_longer_an_experimental_flag`、`the_process_environment_entry_is_always_on`）；`cargo test -p yi-agent --bin yi-agent help`；`cd desktop && npx vitest run src/lib/sideCapability.test.ts`。
- [x] `dynamic_island` 已从注册表毕业（2026-11-27）— 原 `DYNAMIC_ISLAND_FLAG` 与 `REGISTRY` 条目已删除，改为正式版本内建功能（`preferences.json` 的 `dynamic_island_enabled`，默认关，入口在设置页「特色功能」Tab）。判据：`cargo test -p yi-agent-flags --lib graduated_flags_are_not_re_registered` 反向断言 `find("dynamic_island").is_none()`
- [x] 首个真实 flag：`lead_agent` — `registry.rs` 的 `LEAD_AGENT_FLAG`，默认 `false`、`expires_on: "2027-01-31"`。判据：`cargo test -p yi-agent-flags` 的 `registered_flags_carry_complete_metadata`（20 passed）；端到端 `cargo test -p yi-agent-app-server --lib lead_tools`（3 passed）证明关掉时两类会话都没有组长工具

## 实时预览台实验开关（spec 2026-12-12-live-preview-studio-design）

设计见 [实时预览台设计](../superpowers/specs/2026-12-12-live-preview-studio-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-12-live-preview-studio.md)。**2026-12-21 毕业**：`live_preview` 已从注册表移除，更名「实时演播台」/「Live Stage」，改为 `<workdir>/.yi-agent/preferences.json` 的 `live_stage_enabled` 偏好（设置页「特色功能」Tab，release 构建同样可用、默认关）；下方条目保留为历史并已改写为毕业记录。

- [x] `live_preview` 已从注册表毕业（2026-12-21）— 原 `LIVE_PREVIEW_FLAG` 常量与 `REGISTRY` 条目（及正向用例 `the_live_preview_flag_is_registered`）已删除，改由 `registry.rs 的 `graduated_flags_are_not_re_registered` 反向断言 `find("live_preview").is_none()`（`! grep -rn "LIVE_PREVIEW_FLAG" yi-agent-rs/` 无命中），因此设置页「实验功能」Tab 不再出现这一项（`flags/list` 由 `REGISTRY` 动态产出）；既有 `flags.json` 里的残留 `"live_preview"` 键读时被忽略、不阻断启动。功能转为正式版内建可选功能：偏好持久化在 `preferences.json` 的 `live_stage_enabled`（默认关、fail-closed，dev 与 release 同等可用），入口在设置页「特色功能」Tab，宿主侧落点见 app-server 与 desktop 模块文档。历史注册形态：原条目 `default: false`、`expires_on: "2027-06-30"`、`owner: "yichen"`，由 `store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)` 强制 fail-closed。设计见 [实时演播台毕业设计](../superpowers/specs/2026-12-21-live-stage-features-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-21-live-stage-features.md)。判据：`cargo test -p yi-agent-flags --lib graduated_flags_are_not_re_registered`；`cargo test -p yi-agent-flags --lib`（20 passed，含 `every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`）；`! grep -rn "LIVE_PREVIEW_FLAG" yi-agent-rs/`。

- [x] `live_preview` 进注册表（历史，2026-12-21 已毕业，见上条）— `registry.rs` 原 `pub const LIVE_PREVIEW_FLAG: &str = "live_preview"`（经 `yi_agent_flags` re-export）与 `REGISTRY` 条目：`summary` 说明「右侧详情栏本地 dev server 热重载预览 / 多文件快照节点 / 历史倒带回放」，`owner: "yichen"`，`expires_on: "2027-06-30"`，`default: false`。原判据 `the_live_preview_flag_is_registered` 已随毕业改为 `graduated_flags_are_not_re_registered`。

## 折叠执行过程实验开关（历史，2026-12-30 已毕业，见「折叠执行过程转正默认功能」）（spec 2026-12-27-collapsible-turn-process-design）

设计见 2026-12-27-collapsible-turn-process-design（设计文档暂未入库，勿以相对链接引用）。dev-only 实验开关：`collapsible_turn_process` 控制主对话流是否把每轮的过程项（思考、工具调用、中间播报）收进可折叠区，并在完成后展示本轮耗时；默认关、release 硬闸下恒关。

- [x] `collapsible_turn_process` 进注册表 — `registry.rs` 的 `COLLAPSIBLE_TURN_PROCESS_FLAG` 与 `REGISTRY` 条目：`summary` 说明「折叠执行过程：执行中展开完整过程，完成后自动折叠并展示本轮开发耗时，仅保留用户输入与最终报告」，`owner: "yichen"`，`expires_on: "2027-06-30"`，`default: false`；dev-only（`store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)` 强制 fail-closed）。判据：`cargo test -p yi-agent-flags --lib registered_flags_carry_complete_metadata`；`cargo test -p yi-agent-flags --lib`（含 `every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`）
- [x] 前端全链路接线（desktop）— 握手从**本机槽位** `flags/list` 读 `collapsible_turn_process`（活动槽位即本机时复用同一次 `flags/list` 响应，不多发 RPC；活动槽位是远端时单独问本机槽位一次；失败 / `-32601` 一律 fail-closed 为 `false`；`collapsibleTurnProcessTouchedRef` 防迟到的握手回包覆盖用户拨动）→ `App.collapsibleTurnProcessEnabled`（默认 `false`）→ `MainLayout` → 仅主 `ChatView`（传 `collapsibleTurnProcess` / `turnActive` / `activeTurnId` / `turnTimings`；旁支 `ChatView` 不启用）；设置「实验功能」拨动后 `flagsCall` 写后重读 `flags/list` 回灌，主对话流热切换进入/退出折叠，无需重启。判据：`cd desktop && npx vitest run src/hooks/handshakeRecovery.test.ts -t collapsible_turn_process`；`cd desktop && npx vitest run src/App.test.tsx -t collapsible_turn_process`；`cd desktop && npx tsc --noEmit`

## Windows 平台优化：`flags.json` 写盘走 `replace_file_atomic`（spec 2026-12-27-windows-optimization-design Task 10）

设计见 [Windows 平台全面优化设计](../superpowers/specs/2026-12-27-windows-optimization-design.md) 模块 A.2，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-optimization.md)。

- [x] **`flags.json` 原子替换迁移** — `crates/yi-agent-flags/src/store.rs:170` 写盘改调 `yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path)`。判据：`cargo test -p yi-agent-flags --lib store`

## 冗余测试精简（spec 2026-12-28-prune-redundant-tests-kanban-misc-design）

- [x] **注册表用例表驱动化** — 6 个 `*_is_not_a_flag` 合并为 `graduated_flags_are_not_re_registered`（6 行表），5 个 `*_is_registered` 合并为 `registered_flags_carry_complete_metadata`（5 行表），日期格式合并为 `dates_are_formatted_as_iso_yyyy_mm_dd`，删除常量默认值自证 `an_uninjected_build_kind_is_fail_closed`（原测试名，已删）；四条全局不变量与 `store.rs` build-kind 门控原样保留。判据：`cargo nextest run --all-features -p yi-agent-flags`（20 passed）
## 重启自动续跑实验开关（历史，2027-01-02 已毕业，见「重启自动续跑转正默认功能」）（spec 2026-12-28-auto-resume-on-restart-design）

设计见 [重启自动续跑运行中会话设计](../superpowers/specs/2026-12-28-auto-resume-on-restart-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-28-auto-resume-on-restart.md)。dev-only 实验开关：`auto_resume_on_restart` 控制 app-server 意外重启后是否自动恢复并续跑关闭前仍在运行的会话；默认关、release 硬闸下恒关。（2027-01-02 起该开关已转正为默认功能、原 `AUTO_RESUME_ON_RESTART_FLAG` 常量已从 `registry.rs` 删除，下方条目保留为该实验开关时期的历史记录。）

- [x] `auto_resume_on_restart` 进注册表 — `crates/yi-agent-flags/src/registry.rs:33` 新增 `pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart"`，`REGISTRY` 条目（`:71-77`）：`summary` 说明 app-server 意外关闭重启时自动恢复并续跑普通、组长与看板会话（不含等待审批中的会话），`owner: "yichen"`，`expires_on: "2027-06-30"`，`default: false`；dev-only（`store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)` 强制 fail-closed）。判据：`cd yi-agent-rs && cargo test -p yi-agent-flags --lib auto_resume_on_restart_flag_is_registered_and_default_off`、`cargo test -p yi-agent-flags --lib`（含 `every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`）

## 会话互聊转正默认功能（spec 2026-12-29-session-messaging-default-feature-design）

设计见 [会话互聊转正默认功能设计](../superpowers/specs/2026-12-29-session-messaging-default-feature-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-29-session-messaging-default-feature.md)。**2026-12-29 毕业**：`session_messaging` 已从注册表移除，转为正式版与开发版同等默认常开的正式功能（不新增设置开关）。

- [x] `session_messaging` 已从注册表毕业（2026-12-29）— 原 `SESSION_MESSAGING_FLAG` 常量与 `REGISTRY` 条目已删除，改由 `registry.rs` 的 `graduated_flags_are_not_re_registered` 反向断言 `find("session_messaging").is_none()`，因此设置页「实验功能」Tab 不再出现这一项（`flags/list` 由 `REGISTRY` 动态产出）；既有 `flags.json` 里的残留 `"session_messaging"` 键读时被忽略、不阻断启动。会话互聊转为正式版与开发版同等默认常开、不新增设置开关（不进「设置 → 特色功能」，也不写 `preferences.json`）：`yi-agent-app-server` 生产装配点 `server/startup.rs::production_attachments` 的 `peer_gate` 改为 `feature_gates::always_on()`（dev/release 一致），`feature_gates.rs` 保留历史字面量常量 `SESSION_MESSAGING_FLAG = "session_messaging"` 与 `session_messaging_is_no_longer_an_experimental_flag` 守护；`server/driver/single_project.rs`（无头单项目驱动）继续注入 `feature_gates::constant(false)`，工具与 `handle_peer_message` 保留 `is_enabled` 防御判定，关闭态文案改为「会话互聊功能未开启。」。历史注册形态：原条目 `summary` =「会话互聊：允许不同项目的普通会话互相发现并异步发送消息」、`owner: "yichen"`、`expires_on: "2027-06-30"`、`default: false`，由 `store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)` 强制 fail-closed。判据：`cargo test -p yi-agent-flags --lib graduated_flags_are_not_re_registered`；`cargo nextest run --all-features -p yi-agent-app-server -E 'test(session_messaging_is_no_longer_an_experimental_flag) | test(production_attachments_enables_peer_messaging_by_default)'`。 — [设计](../superpowers/specs/2026-12-29-session-messaging-default-feature-design.md) · [计划](../superpowers/plans/2026-12-29-session-messaging-default-feature.md)

## 折叠执行过程转正默认功能（spec 2026-12-30-collapsible-turn-process-default-feature-design）

设计见 [折叠执行过程转正为默认功能与摘要分隔符设计](../superpowers/specs/2026-12-30-collapsible-turn-process-default-feature-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-30-collapsible-turn-process-default-feature.md)。**2026-12-30 毕业**：`collapsible_turn_process` 已从注册表移除，转为正式版与开发版同等默认常开的正式功能（不新增设置开关，不进「设置 → 特色功能」或 `preferences.json`）。

- [x] `collapsible_turn_process` 已从注册表毕业（2026-12-30）— 原 `COLLAPSIBLE_TURN_PROCESS_FLAG` 常量与 `REGISTRY` 条目已删除，改由 `registry.rs` 的 `graduated_flags_are_not_re_registered` 反向断言 `find("collapsible_turn_process").is_none()`（`yi-agent-rs/crates/yi-agent-flags/src/registry.rs:89-96`，表项 `:93`），`registered_flags_carry_complete_metadata` 的 `expected` 数组（`:137`）不再含该项，因此设置页「实验功能」Tab 不再出现这一项（`flags/list` 由 `REGISTRY` 动态产出）；既有 `flags.json` 里的残留 `"collapsible_turn_process"` 键读时被忽略、不阻断启动。历史注册形态：原条目 `summary` =「折叠执行过程：执行中展开完整过程，完成后自动折叠并展示本轮开发耗时，仅保留用户输入与最终报告」、`owner: "yichen"`，`expires_on: "2027-06-30"`、`default: false`，由 `store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)` 强制 fail-closed。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-flags`。 — [设计](../superpowers/specs/2026-12-30-collapsible-turn-process-default-feature-design.md) · [计划](../superpowers/plans/2026-12-30-collapsible-turn-process-default-feature.md)

## ChatGPT 订阅 OAuth 实验开关（spec 2027-01-01-chatgpt-subscription-oauth-design）

设计见 [ChatGPT 订阅模型原生 OAuth 接入（实验功能）设计](../superpowers/specs/2027-01-01-chatgpt-subscription-oauth-design.md)，计划见[同名 plan](../superpowers/plans/2027-01-01-chatgpt-subscription-oauth.md)。dev-only 实验开关：`chatgpt_subscription_oauth` 管「Sign in with ChatGPT」OAuth 登录、`openai_chatgpt` 模型条目的写入与 provider 装配；默认关、release 硬闸下恒关（`store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)`）。门控落点见 [yi-agent-runtime](./yi-agent-runtime.md) 与 [yi-agent-app-server](./yi-agent-app-server.md)。

- [x] `chatgpt_subscription_oauth` 进注册表 — `crates/yi-agent-flags/src/registry.rs:30` 新增 `pub const CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str = "chatgpt_subscription_oauth"`（注释标明 dev-only、默认关闭），`REGISTRY` 条目在 `:61-67`：`summary` =「ChatGPT 订阅 OAuth：通过 Sign in with ChatGPT 登录并使用个人订阅模型」、`owner: "yichen"`、`expires_on: "2027-06-30"`、`default: false`；元数据表项落在 `registered_flags_carry_complete_metadata` 的 `expected`（`:153-156`）。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-flags`（含 `registered_flags_carry_complete_metadata`、`every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`）

## 重启自动续跑转正默认功能（spec 2027-01-02-auto-resume-on-restart-default-feature-design）

设计见 [重启自动续跑转正默认功能设计](../superpowers/specs/2027-01-02-auto-resume-on-restart-default-feature-design.md)，计划见[同名 plan](../superpowers/plans/2027-01-02-auto-resume-on-restart-default-feature.md)。**2027-01-02 毕业**：`auto_resume_on_restart` 已从注册表移除，转为正式版与开发版同等默认常开的正式功能（不新增设置开关，不进「设置 → 特色功能」，也不写 `preferences.json`）。

- [x] `auto_resume_on_restart` 已从注册表毕业（2027-01-02）— 原 `AUTO_RESUME_ON_RESTART_FLAG` 常量、`REGISTRY` 条目与正向单测 `auto_resume_on_restart_flag_is_registered_and_default_off` 已删除，`registered_flags_carry_complete_metadata` 的 `expected` 数组不再含该项；改由 `registry.rs` 的 `graduated_flags_are_not_re_registered` 反向断言 `find("auto_resume_on_restart").is_none()`（`yi-agent-rs/crates/yi-agent-flags/src/registry.rs:91` 的 9 行表，表项 `:93`），因此设置页「实验功能」Tab 不再出现这一项（`flags/list` 由 `REGISTRY` 动态产出）；既有 `flags.json` 里的残留 `"auto_resume_on_restart"` 键读时被忽略、不阻断启动。历史注册形态：原条目 `summary` =「重启自动续跑：app-server 意外关闭并重启时，自动恢复并续跑关闭前仍在运行的普通、组长与看板会话（不含等待审批中的会话）」、`owner: "yichen"`、`expires_on: "2027-06-30"`、`default: false`，由 `store.rs` 的 `status_at` 对 `build_kind != "dev"` 返回 `(false, Source::BuildKind)` 强制 fail-closed。生产常开装配与 `auto_resume_gate.rs` 收敛进 `feature_gates.rs` 见 [yi-agent-app-server](./yi-agent-app-server.md)。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-flags`（20 passed，含 `graduated_flags_are_not_re_registered`）；`! grep -rn "AUTO_RESUME_ON_RESTART_FLAG" yi-agent-rs/crates/yi-agent-flags/`。 — [设计](../superpowers/specs/2027-01-02-auto-resume-on-restart-default-feature-design.md) · [计划](../superpowers/plans/2027-01-02-auto-resume-on-restart-default-feature.md)
