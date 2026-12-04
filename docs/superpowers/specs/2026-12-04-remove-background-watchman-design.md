# 移除「后台值守（开机自启）」功能、开关与历史登录项清理设计

**日期**：2026-12-04
**状态**：设计定稿，待按计划实现

## 1. 背景与目标

桌面端「设置 → 通用」里的「后台值守（开机自启）」开关原本用于向 macOS `launchd` 安装常驻 LaunchAgent（`ai.yi-agent.resident-daemon-watchman`，再早之前为 `ai.yi-agent.board-watchman`），开机/登录后周期运行 `yi-agent resident watch`，按 `$HOME/.yi-agent/resident-daemons.json` 确保已登记项目的 daemon 存活。

当前该能力已经失去实际价值且与界面文案不一致：

1. 新添加看板的项目走 `added.json` + 打开时按需唤醒（`kanban/board` 自愈），不再往常驻登记表写记录；只有老版本迁移过来的项目仍在表里。
2. 驱动看板推进会话的 `driver_tick` 活在桌面 app-server 进程里，不在 `daemon serve` 里；即使重启后拉起 daemon，不开桌面应用也不会推进任务。
3. 原自动安装触发点（插件平台安装流程）已移除，新机器界面默认显示「开」，但实际未装任何 LaunchAgent。

**目标**：

1. 彻底移除「后台值守（开机自启）」UI 开关、前端状态/模块、RPC 读写字段与偏好存取逻辑。
2. 移除 CLI `yi-agent resident watch` 子命令、LaunchAgent 安装逻辑，以及只服务于该能力的环境变量 `YI_AGENT_DISABLE_WATCHMAN`。
3. 保留应用打开期间的常规常驻自愈与项目级 daemon 能力（`spawn_resident_watch_loop`、`resident/list`、`yi-agent-store::resident`、`daemon serve` 等均不动）。
4. 对历史机器上可能已安装的 macOS LaunchAgent（`ai.yi-agent.resident-daemon-watchman` 与 `ai.yi-agent.board-watchman`）提供**启动期静默自动清理**以及**安装/升级脚本清理**，确保老机器不会残留指向已删子命令的崩溃循环登录项。

## 2. 范围边界（做什么 / 不做什么）

### 做什么

- **前端（`desktop/src/`）**：
  - 删除 `SettingsGeneralTab` 中的「后台值守（开机自启）」复选框、文案、警告与相关 props。
  - 删除 `SettingsDialog`、`App.tsx`、`useHandshakeRecovery.ts` 中与 `watchman` 相关的 state、ref、handler、props。
  - 删除 `desktop/src/lib/watchman.ts`（并检查 `dynamicIsland.ts` 等引用，把 `RpcCallFn` 独立留在需要它的地方或原位定义）。
  - 更新或删除对应前端单测（`SettingsGeneralTab.test.tsx`、`SettingsDialog.test.tsx`、`App.test.tsx`、`useHandshakeRecovery.test.ts`）。
- **后端 RPC 与设置存储（`yi-agent-app-server`）**：
  - `ui/settings/read` 不再返回 `resident_daemon_watchman_enabled`。
  - `ui/settings/write` 不再处理 `resident_daemon_watchman_enabled` / `board_watchman_enabled`；旧客户端如果仍携带这些键，按未知键忽略并返回 `{ "ok": true }`，不报错、不写盘、不碰 launchd。
  - 删除 `settings_store.rs` 中的 `WATCHMAN_KEY`、`LEGACY_WATCHMAN_KEY`、`load_watchman_enabled`、`save_watchman_enabled` 及对应测试；既有 `preferences.json` 中若残留这两个旧键，其它键的读-改-写保持原样保留（不破坏同文件其它配置）。
  - 删除 `RuntimeAttachments` / `AppState` / `Harness` 中的 `watchman_install`、`watchman_uninstall`、`watchman_home` 字段与 `WatchmanInstall` / `WatchmanUninstall` 类型别名；删除 `production_watchman_install`、`production_watchman_uninstall`、`ensure_watchman_installed_in`、`watchman_home_from` 以及 `watchman_install_tests.rs`。
  - 保留 `server/watchman.rs` 中仍被使用的无关函数（如 `should_evict`、`project_has_plugin_manifest`、`skills_home_from`、`agent_trace_row`），或保持在原文件仅移除 watchman 专属部分。
- **Supervisor 与历史登录项清理（`yi-agent-supervisors` + `yi-agent-app-server`）**：
  - `yi-agent-supervisors::watchman` 收敛为**纯清理模块**：
    - 保留 `LABEL`（`ai.yi-agent.resident-daemon-watchman`）、`LEGACY_LABEL`（`ai.yi-agent.board-watchman`）、`plist_path`、`legacy_plist_path` 与清理入口 `cleanup_legacy_launch_agents(home: &Path)`（及可注入 `launchctl` 替身的可测版本 `cleanup_legacy_launch_agents_with`）。
    - 删除 `plist_contents`、`write_plist`、`is_installed`、`is_installed_for`、`install`、`install_with`、`install_until`、`install_until_with` 等安装逻辑。
  - 在 `yi-agent-app-server` 全部三条生产启动入口（`run_with_binding`、`serve_stdio_with_relay_and_binding`、`serve_ws_with_binding`）调用一次静默清理 `cleanup_legacy_watchman_on_startup()`，**不**在测试接缝（`serve_stdio`、`serve_scoped`、`serve_ws_body`、`Harness`）里调用。
- **CLI（`yi-agent`）**：
  - 删除 `Command::Resident`、`ResidentAction::Watch` 与 `run_resident_watch` 及其单测。
  - 删除 `crates/yi-agent/tests/common/mod.rs` 中的 `.env("YI_AGENT_DISABLE_WATCHMAN", "1")` 及过时注释。
- **脚本与文档**：
  - `desktop/packaging/install.sh`：移除 `restart_own_watchman`，改为在安装/升级流程中卸载并删除遗留的 `ai.yi-agent.resident-daemon-watchman` 与 `ai.yi-agent.board-watchman` LaunchAgent；保留 `dead_plists` 或合并进统一清理，并同步更新 `desktop/scripts/test_install_sh.sh`。
  - `yi-agent-rs/scripts/dev-env.sh` 与 `yi-agent-rs/scripts/test_dev_env.sh`：移除 `YI_AGENT_DISABLE_WATCHMAN=1` 及相关断言。
  - 更新 `yi-agent-rs/crates/yi-agent-app-server/src/legacy_compat.rs` 注释表与 `yi-agent-rs/kanban/README.md`、`yi-agent-rs/kanban/INSTALL.md` 中过时的后台值守说明。

### 不做什么

- **不删除** `yi-agent-store::resident`（常驻项目登记表读写）、`resident/list` RPC、`spawn_resident_watch_loop`（app 打开期间每 30 秒的会话期自愈循环）、`yi-agent-supervisors::watch`（该循环的底层逻辑）、`yi-agent-supervisors::daemon`（项目级 daemon 启停）、`driver_tick` 与 `evict_idle_runtimes`。
- **不删除** `migrate_legacy_resident_requests_on_startup`（老机器 `boards.json` 迁移）。
- **不修改** `desktop/src-tauri/src/bridge.rs` 的读-改-写通用逻辑（测试夹具里若用到 `board_watchman_enabled` 作为“无关历史键保留”示例可保留或更新注释）。

## 3. 历史 macOS 登录项清理设计

### 3.1 清理对象

两个已知的历史 LaunchAgent 标签与对应 plist：

1. `ai.yi-agent.resident-daemon-watchman` → `$HOME/Library/LaunchAgents/ai.yi-agent.resident-daemon-watchman.plist`
2. `ai.yi-agent.board-watchman` → `$HOME/Library/LaunchAgents/ai.yi-agent.board-watchman.plist`

### 3.2 幂等快速路径（零开销常态）

清理函数 `cleanup_legacy_launch_agents_with(home, launchctl)` 按以下顺序执行：

1. 先检查两个 plist 文件是否**均不存在**（`!plist_path(home).exists() && !legacy_plist_path(home).exists()`）：
   - 若两者都不存在，直接返回 `Ok(false)`（表示无需清理），**绝不调用 `launchctl`**。这是绝大多数新机器及已清理机器的常态路径，只有两次 `stat`，零子进程开销。
2. 只要任一 plist 存在（逐个处理，互不阻断）：
   - 在 macOS 上（`#[cfg(target_os = "macos")]`）对该标签执行 `launchctl bootout gui/<uid>/<label>`，使用有界等待（`Deadline` 5 秒上限），防止卡死的 `launchctl` 拖住进程；`bootout` 失败（例如本就未加载）视为正常继续。
   - 删除对应的 `.plist` 文件；`NotFound` 视为成功，其它 IO 错误记录后返回错误（但不跳过第二个标签的清理）。
   - 若执行了任一实际清理，返回 `Ok(true)`。

### 3.3 生产启动入口触发策略

- 在 `yi-agent-app-server` 的 `server/migration.rs` 中新增 `cleanup_legacy_watchman_on_startup()`：
  - 仅在 `#[cfg(target_os = "macos")]` 下执行实际清理（非 macOS 为 no-op）。
  - 解析真实 `$HOME`（`std::env::var_os("HOME")`；缺失则直接返回，不跟随 `YI_AGENT_HOME`，因为 macOS `~/Library/LaunchAgents` 永远在真实 `$HOME` 下）。
  - 放到 `tokio::task::spawn_blocking`（或独立阻塞任务）中**非阻塞**执行：绝不拖慢 app-server 首屏握手；即使内部有 `launchctl` 调用也不会阻塞 Tokio reactor。
  - 返回 `Ok(true)` 记一条 `tracing::info!`；返回 `Err(e)` 只记 `tracing::warn!`，绝不阻断启动。
- 三个生产入口统一调用：
  1. `server/transport/scoped.rs::run_with_binding`
  2. `server/transport/scoped.rs::serve_stdio_with_relay_and_binding`
  3. `ws.rs::serve_ws_with_binding`
- 测试接缝（`serve_stdio`、`serve_scoped`、`serve_ws_body`、`Harness`）**绝不调用**，保证单元测试永远不碰宿主 `~/Library/LaunchAgents`。

### 3.4 安装脚本清理（`desktop/packaging/install.sh`）

- 移除 `restart_own_watchman`。
- 新增 `cleanup_legacy_watchman`：遍历 `$HOME/Library/LaunchAgents`（测试中由 `YI_AGENT_LAUNCH_AGENTS_DIR` 覆盖）下的 `ai.yi-agent.resident-daemon-watchman.plist` 与 `ai.yi-agent.board-watchman.plist`：
  - 若文件存在：执行 `launchctl_run bootout "gui/$(id -u)/$label" >/dev/null 2>&1 || true`，再 `rm -f "$plist"`，打印一行 `已清理历史后台值守登录项：$label`。
- 在安装流程步骤 3（停旧 daemon 之前）调用 `cleanup_legacy_watchman`，确保旧值守先退出、不会在停旧 daemon 后又把旧 daemon 拉起。

## 4. 兼容性与风险

- **旧前端连接新后端**：
  - 旧前端 `ui/settings/read` 收到响应时不再包含 `resident_daemon_watchman_enabled`，其 `watchmanFromSettings` 会回退默认值；
  - 若旧前端用户拨动开关发出 `ui/settings/write { resident_daemon_watchman_enabled: false }`，新后端静默忽略该未知键并返回 `{ "ok": true }`，旧前端不会报错崩溃。
- **新前端连接旧后端**：
  - 旧后端仍返回 `resident_daemon_watchman_enabled`，新前端直接忽略，不受影响。
- **已装过旧登录项的老机器**：
  - 升级后无论是通过 `install.sh` 安装还是直接打开新版本 App，首次启动都会自动 `bootout` 并删掉两个历史 plist；此后每次启动仅做两次 `stat` 即跳过。
- **多实例/开发实例安全性**：
  - 开发实例不再需要 `YI_AGENT_DISABLE_WATCHMAN`，因为应用已经不再安装任何 LaunchAgent；唯一触碰 `~/Library/LaunchAgents` 的操作是幂等清理两个历史 plist（不存在即不执行 `launchctl`）。

## 5. 验证标准

1. **前端**：
   - 「设置 → 通用」仅包含「主题」与「字体大小」，不再出现「后台值守（开机自启）」文字、复选框或警告。
   - `cd desktop && npm test` 全绿，`npm run build` 成功。
2. **后端与 CLI**：
   - `yi-agent resident watch` 不再被 CLI 接受（解析失败）。
   - `ui/settings/read` 响应 JSON 不含 `resident_daemon_watchman_enabled` 与 `board_watchman_enabled`。
   - `ui/settings/write` 收到 `{ "resident_daemon_watchman_enabled": false }` 或 `{ "board_watchman_enabled": false }` 返回 `{ "ok": true }` 且不报错。
   - `cleanup_legacy_launch_agents_with` 单测覆盖：
     - 两个 plist 都不存在时零次调用 `launchctl`、返回 `Ok(false)`；
     - 存在新 plist 或旧 plist 或两者皆存在时，对存在的标签调用 `bootout` 并删除对应 plist、返回 `Ok(true)`；
     - `bootout` 返回错误时仍删除 plist。
   - 三个生产入口调用 `cleanup_legacy_watchman_on_startup()`，测试接缝不调用。
3. **脚本**：
   - `desktop/scripts/test_install_sh.sh` 通过，验证安装脚本清理两个历史 plist 且不重新 `bootstrap`。
   - `yi-agent-rs/scripts/test_dev_env.sh` 通过。
4. **全量门禁**：
   - 在 `yi-agent-rs/` 下 `cargo fmt --all` 与 `just ci` 全绿。
