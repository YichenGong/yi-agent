# yi-agent-power

> 2026-12-13 起 `settings_rpc` 等顶层域已收编进 `yi-agent-app-server` 的 `src/rpc/`（`src/rpc/<domain>.rs` 或 `src/rpc/<domain>/{mod,ops}.rs`），下文出现的 `*_rpc.rs` 路径均为收编前位置。

防空闲休眠：平台电源断言 + 纯策略状态机。设计见
`docs/superpowers/specs/2026-11-01-prevent-idle-sleep-design.md`，实现计划见
`docs/superpowers/plans/2026-11-01-prevent-idle-sleep.md`。

本 crate 只包含纯逻辑层（策略、时钟、探针、平台断言、10s 拍状态机），不含任何
进程装配代码——谁持有断言、多久拍一次、busy 从哪来，都是调用方
（`yi-agent-app-server`）的事。于是这里每一行都能在进程内单测。

## 完成情况

- [x] `policy` 纯状态机：`ok = online && (on_ac || busy)`，单向 15 分钟宽限
      （`GRACE`），边界取 `<`；时钟冻结看门狗 `GRACE + WATCHDOG_SLACK(5min)`。
      入参是双时钟 `Sample { mono, wall }`：宽限用 `mono`，看门狗扛多久用
      `wall`、判「时钟没前进」用 `mono`。验证：
      `cargo test -p yi-agent-power policy`（16 个用例）
- [x] `clock` 睡眠感知时钟：macOS `CLOCK_MONOTONIC_RAW`、Linux
      `CLOCK_BOOTTIME`、Windows `GetTickCount64`（`src/clock.rs:55`，
      毫秒计数、**包含**系统睡眠/休眠时间，与 Linux/macOS 一致，2026-12-27 审计修复由
      `QueryUnbiasedInterruptTime` 切换）；比例判据 `dt_mono * 10 < slept_for` 的墙钟自检，
      连续 3 次降级且单向不可恢复。公开 `Stamp::from_duration` /
      `Stamp::as_duration` 供跨 crate 使用。验证：
      `cargo test -p yi-agent-power clock`
- [x] `assertion` IOKit `PreventUserIdleSystemSleep`，`Drop` 幂等释放；
      Windows 用 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`
      （`src/assertion.rs:47` 的 `windows_impl`，`release` 回到 `ES_CONTINUOUS`）；
      仅 Linux 等其余平台 no-op。验证：`cargo test -p yi-agent-power assertion`；
      真机 `cargo test -p yi-agent-power assertion -- --ignored`
- [x] `probe` 电源（UPS/未知算插电；Windows 走 `GetSystemPowerStatus` 的
      `ACLineStatus == 1`，`src/probe.rs:191` 的 `windows_impl`，查询失败按插电处理）
      与网络**被动双栈资格**（2026-11-03 起：
      一次 `getifaddrs` 快照，不再 `route`/TCP 80 主动探测）。三态
      `NetworkState::{Online,Offline,Unknown}`：`Unknown`（采样失败，无可信快照）
      也提供资格，成功但无合格接口才是 `Offline`。验证：
      `cargo test -p yi-agent-power probe`
- [x] `supervisor` 10s 拍状态机，只在迁移边沿调 FFI（`Hold` 边沿才
      `acquire`，`Idle` 与 `Drop` 都 `release`）。验证：
      `cargo test -p yi-agent-power supervisor`
- [x] `power.prevent_idle_sleep` 开关，四处读取点同步（`FIELDS` /
      `PowerSettings` / `settings_rpc::current_value` / `web::api::field_value`）。
      默认开，`false`（大小写不敏感）关，未知值与坏文件回落默认开。旧键
      `agent.prevent_idle_sleep` 在 `serde_json::Value` 阶段迁到新组。
      验证：`cargo test -p yi-agent-runtime prevent_idle_sleep`
- [x] app-server 主循环接线：10s `power_ticker`、三路 busy 并集（本地会话 /
      项目 daemon / 远端近期交互）、非 local 客户端刷新远端时间戳；
      整条 power tick 在 `power_guard` 独立线程里跑。验证：
      `cargo test -p yi-agent-app-server power_busy`
- [x] 休眠参数进设置界面：`power` 分组开放「条件消失后再保活多久」
      （1–120 分钟）与「远端交互有效窗口」（1–60 分钟），开关迁到
      `power.prevent_idle_sleep`
  - 字段定义：`yi-agent-rs/crates/yi-agent-runtime/src/settings.rs` 的 `FIELDS`
    （`power.idle_grace_minutes` / `power.remote_touch_minutes`）
  - 窗口参数化：`yi-agent-rs/crates/yi-agent-power/src/policy.rs` 的
    `Policy::with_windows` / `set_windows`，`decide` 每拍现读字段，故缩窗下一拍
    即生效；返回 `Idle` 时同时清 `last_ok`，避免调长窗口让已释放的 hold 复活。
    判据 `cargo test -p yi-agent-power policy`
  - 看门狗余量随宽限缩放：
    `yi-agent-rs/crates/yi-agent-app-server/src/power_guard.rs` 的
    `slack_for(grace) = max(5min, grace/3)`。判据
    `cargo test -p yi-agent-app-server power_guard`
  - 迁移：同文件 `migrate_legacy_keys`；判据 `cargo test -p yi-agent-runtime migrate`
  - 跨字段拒绝：同文件 `write_to`（远端窗口 > 宽限时返回 `InvalidSetting`，
    零写入）；只在本次 patch 触碰这两个键时拒绝，否则既有倒挂会把用户锁在
    文件外面。判据 `cargo test -p yi-agent-runtime power_windows`
  - 前端分组：`desktop/src/components/SettingsRuntimeTab.tsx`；判据
    `npx vitest run src/components/SettingsRuntimeTab.test.tsx`

## 待实现加固（2026-11-03）

设计：[任务运行防休眠加固 spec](../superpowers/specs/2026-11-03-idle-sleep-hardening-design.md)；
计划：[实施 plan](../superpowers/plans/2026-11-03-idle-sleep-hardening-impl.md)。仅文档审查完成，以下产品需求尚未实现。

- [x] P1 被动双栈链路资格，移除 route/TCP 80 判据。完成判据（自动化已通过）：
      `cargo test -p yi-agent-power sleep_hardening_` 19 项，其中
      `probe::tests::sleep_hardening_ipv6_only_is_online` /
      `_usable_single_addresses_are_online`（v4 公网、v4 私网、v6 global、v6 ULA）/
      `_unusable_addresses_do_not_qualify`（N3 地址）/ `_interfaces_without_a_live_link_are_offline`
      （N4 DOWN、只有 UP、loopback、utun/awdl/llw/bridge）/
      `_successful_empty_snapshot_is_offline`（N5）/ `_sockaddr_bytes_round_trip`（2026-12-28 由 v4/v6 两条合并为一条参数化表）、`_same_interface_keeps_both_families`、
      `_snapshot_holder_releases_exactly_once`（N7）/
      `supervisor::tests::sleep_hardening_unknown_network_still_holds`、
      `_unknown_does_not_bypass_the_other_conditions`、
      `_offline_network_releases_after_the_grace`、
      `_entered_unknown_logs_only_on_the_edge`、`_unknown_edge_after_recovery_logs_again`（N8）。
      保 API 变异证据：把 `network_state` 改成只认 IPv4（旧 `has_v4` 行为）后，
      `sleep_hardening_ipv6_only_is_online`、`_usable_single_addresses_are_online`、
      `_one_qualifying_interface_is_enough` 三条失败（`2001:db8::1234 alone must be online`），
      恢复后 19/19 绿。
      词义边界：资格 = **本机存在可用本地链路**，不表示互联网/provider 可达；局域网有地址、
      上游断开时仍保活。虚拟/旁路前缀（utun/awdl/llw/bridge/anpi/ap/tun/tap/docker/br-/veth/virbr/lo）
      保持原规则——当它们是唯一出口时仍判 Offline，本轮不解决该拓扑。
      真机网络边界（IPv6-only、网关 80 丢包、Wi-Fi 断开）仍待 Task 7 人工验收。
- [x] P2 RPC/插件/cold lead 启动失败按 turn_id 回滚并收口。完成判据（自动化已通过）：
      `cargo test -p yi-agent-app-server --lib sleep_hardening_` 17 项；
      共享收口在 `crates/yi-agent-app-server/src/server/turn/failure.rs`
      （`rollback_turn` 按 `active_turn_id` 身份回滚、`fail_announced_turn` 一次
      `now_millis` 同时落完成水位与广播 failed、通知/落盘失败不阻止内存回滚）。
      - RPC（T1–T3/T7）：`turn::failure_tests::sleep_hardening_rpc_start_with_closed_receiver_settles_once`
        （真实关掉的 receiver → 成功响应仍在、failed 恰一次、无第二个同 id 响应、
        回 Idle 且 `local_busy` 为 false；基线该测试红）、
        `..._rollback_by_identity_spares_the_new_turn` / `..._rollback_clears_its_own_placeholder`、
        `..._failed_completion_matches_the_stored_watermark`、
        `..._store_failure_still_rolls_back` / `..._notify_failure_still_rolls_back`。
      - 出站注入（T2）：`..._opening_failure_settles_the_turn` /
        `..._running_failure_settles_the_turn` / `..._response_failure_settles_the_turn`
        复用同一 `start_turn_core_inner`，仅 `fault: Option<StartStage>` 不同。
      - 插件 / cold lead / warm（T4–T6）：
        `session_driver_tests::sleep_hardening_launch_prompt_failure_settles_the_announced_turn`、
        `..._cold_lead_prompt_failure_rolls_back_without_fabricating_events`、
        `..._warm_append_failure_leaves_the_live_turn_alone`。
      变异证据：send 失败只清占位不发 failed → T1 红（断言 "the session must return to Idle"）；
      `rollback_turn` 去掉身份比较 → `..._by_identity_spares...` 红；
      水位改用 `now_millis()+1` → `..._matches_the_stored_watermark` 红；
      删 cold lead 的 `rollback_turn` → T5 红；插件改回"只广播不写水位" → T4 红。
      真机/IOKit 无关；warm 排队语义未改。
- [x] P3 一致输入与可通知电源线程、真实已持断言停机测试。完成判据（自动化已通过）：
      `cargo test -p yi-agent-app-server --lib sleep_hardening_` 6 项
      （`power_guard::tests::sleep_hardening_` 前缀）：
      `drop_releases_once_without_waiting_a_tick`（G1：enabled=true 且已 acquire 后 Drop，
      预算 1 秒、release 恰一次）/ `disable_wakes_the_worker_and_skips_the_grace`（G2）/
      `drop_during_a_blocked_tick_waits_then_stops`（G3：Barrier 卡住一次本地调用后
      另线程 Drop，调用返回后不再新拍、释放一次）/
      `repeated_identical_updates_do_not_tick`（G4：100 次相同 update 不额外 tick）/
      `grace_changes_reach_the_policy`（G5）/ `spawn_and_drop_are_bounded`。
      实现：`PowerGuard::spawn(enabled, grace_secs)` + `update(busy, enabled, grace_secs)`
      一次提交一致快照；`Mutex<GuardInputs>` + `Condvar::wait_timeout_while`，
      谓词同时处理「输入换版 / stop / 伪唤醒」，锁不跨任何 probe 或 FFI。
      变异证据：`update` 去掉 `notify_one` → `repeated_identical_updates_do_not_tick` 红；
      等待改回纯 `wait_timeout`（忽略谓词）→ `disable_wakes...`（"disable must release
      immediately"）与 `grace_changes...`（Timeout）红；恢复后 6/6 绿。
      预算语义：1 秒/2 秒是**测试预算**，不是 OS 调度或系统调用永不挂起的硬实时承诺；
      stop 落进一次正在执行的本地 tick 时，join 等该调用返回。
      真机 `#[ignore] disabling_the_guard_releases_the_real_assertion` 仍需手动
      `--ignored` 跑并配合 Task 7 人工验收，本轮不声称 IOKit 实证。
- [x] P4 显式后台进程意图，默认 false、活跃才参与 busy。完成判据（自动化已通过）：
      `cargo test -p yi-agent-tools --lib sleep_hardening` 6 项 +
      `cargo test -p yi-agent-app-server --lib sleep_hardening_`（含 `power_busy`
      与 `server::tests::process`）+ `cargo test -p yi-agent-power --lib
      sleep_hardening_background`；desktop `npx tsc --noEmit` 与
      `npx vitest run`（2049 passed）。
      - B1：`process::tools::sleep_hardening_tests::sleep_hardening_schema_exposes_explicit_boolean`、
        `..._omitted_false_true_deserialize_as_expected`、`..._non_boolean_is_rejected`
        （`"true"` / `null` / `1` 全部拒绝）。
      - B2/B3/B4：`process::manager::sleep_hardening_tests::sleep_hardening_predicate_covers_every_status`
        （6 态逐一；终态仍保留原意图）、`..._gated_process_reports_the_intent_end_to_end`
        （临时文件门闩的有限后台工作：Ready 时 `list`/`read`/`start` 都读回 true，
        写门闩后有界等到终态、谓词变 false）、`..._default_false_process_is_not_busy`。
      - B5/B6/B8：`power_busy::tests::sleep_hardening_idle_session_with_background_work_is_busy`
        （会话 Idle/无 turn，仅因 opted-in 后台上限任务判 busy；终态后回 false；
        删会话后不再聚合）、`..._with_opted_out_work_is_not_busy`。
      - B6 宽限边界：`supervisor::tests::sleep_hardening_background_busy_follows_the_grace_boundary`
        （FakeClock：两拍 Hold、宽限 899s 仍持、恰 900s 释放、另一路 busy 仍 true 则不释放）。
      - B7：`server::tests::process::sleep_hardening_process_dtos_expose_the_retained_intent`
        （`process/list` 与 `process/read` 都带 true/false；缺省读回 false），
        desktop `src/lib/processes.test.ts` 的 "prevent_idle_sleep backward
        compatibility" 两个用例（旧 sidecar 缺字段 ⇒ `?? false` 为 false）。
      变异证据：去掉 `local_busy` 的 `has_sleep_preventing_processes()` → B5 红；
      `ProcessStartOptions` 丢 `prevent_idle_sleep` 字段 → 端到端读回红。
      实现：`ProcessStartOptions` / `ManagedProcess` / `ManagedProcessSnapshot` /
      `ProcessStartResult` / `ProcessReadResult` 都携带意图，只在构造时写、
      不按状态改写；`ProcessManager::has_sleep_preventing_processes` 只遍历内存表
      （Starting/Running/Ready），主循环 10s 采样不变。desktop 两个手写 DTO 加
      `prevent_idle_sleep?: boolean`，当前无 UI 消费者。

这四项只在本模块计数，tools/app-server 交叉引用不重复增加需求数。通过 spec/plan 不表示产品修复；原已完成项记录基线行为，实施后再同步替换旧探针说明。

## Windows 原生 API（spec 2026-12-19-windows-support-design Task 9）

设计见 [Windows 支持与双端共存版本设计](../superpowers/specs/2026-12-19-windows-support-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-19-windows-support.md)。Windows 上三条平台原语从「编译成 no-op」改为真实 Win32 调用（`windows-sys` 0.59，`[target.'cfg(windows)'.dependencies]` 见 `Cargo.toml`）。

- [x] 防休眠断言 `WindowsAssertion` — `src/assertion.rs:47` 的 `windows_impl`：`acquire` 调 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`，`release` 回到 `ES_CONTINUOUS`，`held` 保证 `Drop` 幂等；`platform_assertion`（`src/assertion.rs:8`）在 Windows 上返回它。判据：`cargo test -p yi-agent-power assertion`（2 passed，`a_real_assertion_can_be_acquired_and_released`；`acquire_then_release_flips_state` 与 `release_is_idempotent_when_guarded_by_is_held` 属 `FakeAssertion` 自证用例，2026-12-28 随冗余测试精简删除，`!Send`/`!Sync` 编译期证明保留）
- [x] 电源状态 `on_ac()` — `src/probe.rs:191` 的 `windows_impl::on_ac` 调 `GetSystemPowerStatus`，`ACLineStatus == 1` 算接交流电，查询失败按插电处理（宁可不误判掉保活）；`probe.rs:120` 的 `on_ac()` 在 Windows 转到这里。判据：`cargo test -p yi-agent-power probe`（17 passed）
- [x] 单调时钟 `platform_monotonic()` — `src/clock.rs:55` 调 `GetTickCount64`（`Win32_System_SystemInformation`，`Cargo.toml:24`）返回自开机以来的毫秒数（**包含**系统睡眠/休眠时间，与 Linux `CLOCK_BOOTTIME` / macOS `CLOCK_MONOTONIC_RAW` 语义一致，宽限期跨睡眠照常推进；2026-12-27 审计修复由 `QueryUnbiasedInterruptTime` 切换，见下方「Windows 全仓审计缺陷修复」一节）。判据：`cargo test -p yi-agent-power clock`（12 passed）

## 非目标

- 不实现唤醒后续跑（需独立 spec）。
- 不阻止合盖 / 手动睡眠 / 系统更新重启。
- 不为孤儿 daemon 保活（宿主 app-server 退出即无断言）。
- 不覆盖 `yi-agent run` / TUI 入口（交互式，人就在键盘前）。
- 不覆盖 Linux 的真实断言（编译成 no-op）。Windows 自 2026-12-19 起是真实实现（`SetThreadExecutionState` / `GetSystemPowerStatus` / `GetTickCount64`，见下方 Windows 原生 API 一节），不再是 no-op。

## 已知边界

- `daemon_busy` 只看**已挂载过**的项目（`ProjectRuntimes` 里的 binding）。看板在
  用户从没在本进程打开过的项目上推卡片时探测不到；为覆盖率去扫磁盘上所有
  `runtime.sock` 会把 10s tick 撑坏。
- `state_counts_as_busy` 用白名单（只认 `running` / `waiting_for_*`），未知新状态
  一律按「不算」——判错的代价是睡一觉（醒来可续），反过来是整夜不睡且无人察觉。

## Windows 平台优化：网络探测、`ACLineStatus=255` 与 `!Send` 断言（spec 2026-12-27-windows-optimization-design Task 9）

设计见 [Windows 平台全面优化设计](../superpowers/specs/2026-12-27-windows-optimization-design.md) 模块 E，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-optimization.md)。

- [x] **Windows 网络探测与 `ACLineStatus` 判据** — `src/probe.rs:372` 的 `collect_interfaces` 调用 `GetAdaptersAddresses`（过滤 loopback/tunnel、要求 `IfOperStatusUp` 且非 link-local 单播）；`src/probe.rs:110` 的 `ac_line_status_is_on_ac(status)` 仅 `0` 视为电池，`255`（未知）按接电处理。判据：`cargo test -p yi-agent-power --lib probe`（全 crate 68 passed，含 `ac_line_status_treats_only_zero_as_battery`）
- [x] **`WindowsAssertion` 去 `Send` 与采样总预算** — `src/assertion.rs:65` 的 `WindowsAssertion` 不再 `unsafe impl Send`，编译期断言 `!Send` 与 `!Sync`（`windows_assertion_is_thread_affine` 等两个测试）；`yi-agent-app-server/src/power_busy.rs:65` 为全量 binding 探测加总预算（超预算即返回已汇总结果）。判据：`cargo test -p yi-agent-power --lib assertion`；`cargo nextest run --all-features -p yi-agent-app-server -E 'test(power_busy)'`（26 passed）

## Windows 全仓审计缺陷修复：睡眠感知时钟与虚拟网卡过滤（spec 2026-12-27-windows-audit-bugfixes-design M5 Task 8）

设计见 [Windows 全仓审计缺陷修复设计](../superpowers/specs/2026-12-27-windows-audit-bugfixes-design.md) M5，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-audit-bugfixes.md) Task 8。

- [x] **Windows 单调时钟改用含睡眠的 `GetTickCount64`** — `src/clock.rs:55` 的 `platform_monotonic()` 调 `GetTickCount64`（`Win32_System_SystemInformation`，`Cargo.toml:24`）返回毫秒并换算 `Duration`；含系统睡眠/休眠时间，与 Linux `CLOCK_BOOTTIME` / macOS `CLOCK_MONOTONIC_RAW` 一致，宽限期跨睡眠推进、不再因睡眠停走触发 `is_suspicious` 误降级。判据：`cargo test -p yi-agent-power clock`
- [x] **Windows 虚拟网卡过滤（FriendlyName + Description）** — `src/probe.rs:46` 的 `is_virtual_interface(name)` 增加大小写不敏感子串表 `WINDOWS_VIRTUAL_TOKENS`（`:54`：`vethernet`、`hyper-v virtual`、`vmware network adapter`、`vmware virtual`、`virtualbox host-only`、`tailscale`、`zerotier`、`wintun`、`wireguard`、`npcap loopback`、`km-test loopback`、`pseudo-interface`、`nordlynx`）；`src/probe.rs:418` 的 `windows_net::collect_interfaces` 遍历适配器时同时过滤 `FriendlyName` 与 `:513` 的 `adapter_description`（`:477`/`:478`），用户重命名虚拟网卡也绕不过。判据：`cargo test -p yi-agent-power probe`（`windows_virtual_adapters_are_filtered` `probe.rs:764`）

## 冗余测试精简（spec 2026-12-28-prune-redundant-tests-kanban-misc-design）

- [x] **删 fake-only / 常量自证 / 重复策略用例并表驱动化** — 删除 `assertion.rs` 的 3 条 `FakeAssertion` 用例（保留 `!Send`/`!Sync` 编译期证明）、`probe.rs` 的无断言冒烟、`supervisor.rs` 的 `the_snapshot_reflects_the_injected_probes` 与两条宽限重复用例；`policy.rs` 宽限/窗口/资格三表（`grace_boundary_is_table_driven`、`runtime_window_changes_are_table_driven`、`eligibility_table_decides_the_first_tick`）、`clock.rs` `is_suspicious_is_table_driven`、`probe.rs` `sockaddr_bytes_round_trip` / `sleep_hardening_sockaddr_bytes_round_trip`。判据：`cargo nextest run --all-features -p yi-agent-power`（57 passed）
