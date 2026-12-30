# yi-agent-mcp

> 2026-12-13 起 `mcp_rpc` 等顶层域已收编进 `yi-agent-app-server` 的 `src/rpc/`（`src/rpc/<domain>.rs` 或 `src/rpc/<domain>/{mod,ops}.rs`），下文出现的 `*_rpc.rs` 路径均为收编前位置。

## 依赖安全维护（2026-11-11）

`Cargo.toml` 的生产/测试 `rmcp` 下限同步提升至 3.9，修复 RUSTSEC-2026-0457/0462/0461（SSRF 地址过滤、响应体与 schema 缓存上限）；未新增审计豁免。完成判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-mcp --profile ci`、`cargo audit`。本次与 store/supervisors/管理通道联合运行 1285 项通过，完整 `just ci` exit 0；Rust 1.89 实编译通过，在线 RustSec 审计无漏洞。

## 模块说明

yi-agent 的 Model Context Protocol（MCP）客户端 crate。目标是连接 MCP server、发现远端工具，并通过 `yi-agent-core::Tool` 将其暴露给 agent。

## 范围边界

**做什么：**
- MCP server 连接与配置
- 远端工具发现、调用和结果映射
- 多 server 生命周期管理

**不做什么：**
- 不实现 MCP server
- 不在本 crate 实现内置文件或 Shell 工具

## Features

- [x] MCP client 与远端 Tool 适配
  - 配置解析：`yi-agent-rs/crates/yi-agent-mcp/src/config.rs`（`.yi-agent/mcp.json`，兼容 Claude Desktop schema）
  - 工具命名：`yi-agent-rs/crates/yi-agent-mcp/src/naming.rs`（`mcp__{server}__{tool}`，字符清洗 + 64 字节截断）
  - schema 缓存：`yi-agent-rs/crates/yi-agent-mcp/src/cache.rs`（`.yi-agent/mcp-cache.json`，按 `ServerConfig` SHA-256 指纹失效）
  - 懒连接 / 调用 / 重连 / 关闭：`yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`
  - Tool 适配与安全注解映射：`yi-agent-rs/crates/yi-agent-mcp/src/tool.rs`
  - 注册入口：`yi-agent-rs/crates/yi-agent-mcp/src/lib.rs` 的 `register_mcp_tools`
  - 运行时开关：`/mcp` slash 命令（`yi-agent-rs/crates/yi-agent/src/tui/slash.rs`）+ agent 热刷新（`ControlCommand::McpRefresh`，`yi-agent-rs/crates/yi-agent/src/main.rs`）
  - 验证：`cargo test -p yi-agent-mcp`（含 duplex 进程内协议往返测试 `manager::tests::probe_then_call_over_duplex`）
- [x] Streamable HTTP transport（仅 POST + JSON）
  - 配置：`ServerConfig` 增加 `type`（`"stdio"` 默认 / `"http"`）、`url`、`headers`；`transport()` 集中校验
  - 展开：http header 值支持 `${ENV_VAR}`，未定义变量丢弃该 header 并 warn；缓存指纹以未展开原文参与
  - 接线：`manager.rs` 的 `connect()` 按 `Transport` 分派 `TokioChildProcess` / `StreamableHttpClientTransport`
  - 指纹：`cache.rs` 缓存指纹扩展为覆盖 `kind`/`url`/`headers`（排除 `enabled`）
  - 验证：`cargo test -p yi-agent-mcp --test http_transport`（wiremock 往返）+ `-- --ignored`（真实 horizon 端点）
- [x] 设置页只读接缝
  - 公开视图：`yi-agent-rs/crates/yi-agent-mcp/src/lib.rs:29` 的 `McpCacheEntry` 与 `:40` 的 `cached_tools_for`（只回名字/描述/read_only，不带 `input_schema`；指纹不匹配回 `None`）
  - RPC：`mcp/list`（`yi-agent-rs/crates/yi-agent-app-server/src/mcp_rpc.rs`），`Observe` 档，读 `.yi-agent/mcp.json` + `.yi-agent/mcp-cache.json`；面板见 [desktop](./desktop.md)
  - 验证：`cargo test -p yi-agent-app-server --lib mcp_rpc`、`cargo test -p yi-agent-app-server mcp_list_is_available_at_observe_scope`
- [x] 会话内自助配置（`mcp_reload`）
  - 工具：`yi-agent-rs/crates/yi-agent-mcp/src/reload_tool.rs`，四个 action（`add`/`enable`/`disable`/`remove`），结构化参数，元数据 `requires_confirmation: true`
  - 纯逻辑：`yi-agent-rs/crates/yi-agent-mcp/src/reload.rs`（名字规则、`${VAR}` 必须已定义、header 名校验、add 重名需 `overwrite`；失败不改配置）
  - 热重载：`yi-agent-rs/crates/yi-agent-mcp/src/manager.rs` 的 `McpManager::reload`（只探测新增/指纹变化的 server；单个失败原文进 `ServerOutcome::error`，不吞）、`needs_reload`（每轮变更检测：一次读盘同时拿到指纹与配置，指纹变了或有「已过期且不在退避窗口」的启用 server 就重载）、`needs_registry_refresh(registry)`（见下一条「下一轮生效」）
  - 原子写盘：`McpConfig::save`（临时文件 + rename，见 `config.rs`）
  - 孤儿清理：`refresh_registry` 按 **registry 自身的实际内容**（`ToolSource::Mcp`）摘除 MCP 工具，再注册当前生效的那批；不能用 manager 上的全局记账集合——app-server 每个 thread 各持一份 registry、共用一个 `McpManager`，全局集合被先刷新的 thread drain 空后，后刷新的 thread 摘不掉自己那份旧工具，远端工具改名后它会一直用旧名调上游并收到 `-32603`。回归测试：`refresh_registry_clears_stale_names_in_a_second_thread`（`manager.rs`）
  - 开关优先级：`reload` 里 server 的 `enabled` **以磁盘为准**，仅当磁盘值未变时沿用内存里的运行时开关（TUI 的 `/mcp disable` 只动内存）；`mcp_reload` 的 enable/disable 会同步内存开关
  - 注册：`register_mcp_reload_tool` **无条件注册**（无 `mcp.json` 时也有入口），接在 `yi-agent-runtime/src/bootstrap.rs` 与 `yi-agent/src/main.rs` 两处
  - 权限：`mcp_reload` 始终 `NeedConfirm`，**不受 yolo 豁免**（`yi-agent-rs/crates/yi-agent-core/src/permission.rs`）
  - 生效时机：下一轮生效（不改 `ToolRegistry` 为 `RwLock`）；返回文案固定写「新工具从下一条消息起可用」
  - **下一轮真能生效的两个前提**（缺任一都表现为「加了 MCP 但模型看不见」，且要重启进程才好）：
    1. driver 每轮开跑前的判定不能只看磁盘指纹——`mcp_reload` 在**本轮内**已经调过 `reload()`，会把 `last_seen` 推进到最新，下一轮 `needs_reload` 必然 false，而 registry 还是旧的。故改为 `needs_reload(..) || needs_registry_refresh(&registry)`，后者直接比对「manager 当前生效工具名集合」与「registry 里 `ToolSource::Mcp` 的名字集合」（`manager.rs::needs_registry_refresh`）。接线：`yi-agent-app-server/src/server/driver/turn_driver.rs`、`yi-agent/src/main.rs`
    2. 没有 `mcp.json` 时 bootstrap 也必须交出 manager：`yi-agent-runtime/src/bootstrap.rs::build_tool_setup_owned` 在 `Ok(None)`/`Err` 时返回 `McpManager::empty()` 而非 `None`，否则 `mcp_reload` 拿着一份只有自己知道的一次性 manager，driver 手上是 `None`，第一次加 MCP 永远不生效
  - 回归测试：`yi-agent-mcp/src/manager.rs::a_tool_added_in_turn_is_missed_by_needs_reload_but_caught_by_registry_check` 等 6 个 `needs_registry_refresh*`；`yi-agent-runtime/src/bootstrap.rs::mcp_reload_writes_into_the_same_manager_the_driver_gets`（无配置时工具写盘后 driver 的 manager 能看到）；`yi-agent-app-server/src/server/tests/turn.rs::a_server_reloaded_during_a_turn_reaches_the_registry_on_the_next_turn`（真实 driver 跑两轮，断言第 2 轮 provider 收到新工具名；去掉第 1 条判定即失败）
  - 验证：`cargo test -p yi-agent-mcp`（当前 122 个 lib 测试，含 `reload_does_not_reprobe_an_unchanged_server`、`reload_reprobes_a_changed_server_and_reports_the_error`、`reload_removes_a_deleted_server`、`reload_honors_a_server_disabled_on_disk`、`reload_keeps_an_in_memory_switch_when_disk_did_not_change`、`disabling_a_server_after_startup_removes_its_tools`、`enable_after_a_runtime_only_disable_takes_effect`、`config_changed_on_disk_*`、`reload_tool::tests::*`）
- [x] 工具清单按 24h TTL 自动重探，失败按 5 分钟退避
  - 判定：`yi-agent-rs/crates/yi-agent-mcp/src/cache.rs` 的 `lookup`（四步顺序：指纹不匹配→`Stale`、`Fresh`、`BackedOff`、`Stale`；**指纹判定必须先于退避**，否则改 `mcp.json` 要等 5 分钟）
  - 常量：`TTL_SECS = 24h`、`RETRY_AFTER_SECS = 5min`（同文件）
  - 时间戳：`CachedServer` 的 `probed_at`（成功探测）与 `failed_at`（失败），均 `#[serde(default)]` 兼容旧缓存
  - 单次读盘：`manager.rs` 的 `fingerprint_and_config` 一次读盘同时给出指纹与配置；`needs_reload(workdir, now)` 据此避免读两遍
  - 分派：`manager.rs` 的 `reload(workdir, now)` 逐变体匹配——`Fresh` 用**磁盘清单**（跨进程同步）、`BackedOff` 用**内存快照**（刚失败，磁盘可能缺失）、`Stale` 探测且失败时回落到内存快照并写 `failed_at`
  - 停用短路：`load_and_probe` 与 `reload` 都不探测停用 server / 总开关关闭的情况（`probe_allowed = cfg.enabled && sc.enabled`）
  - 首次迁移：`backfill_probed_at` 把无 `probed_at` 的存量条目填成 `now`，避免升级首轮集体重探（10 个 server 串行 30~40s）
  - 手动 reload 说明：`ReloadReport::skipped_backoff_names()` + `reload_tool.rs` 渲染「跳过探测（退避窗口内），沿用 N 个工具」；TUI label 列出被跳过的 server
  - 原子写：`McpCache::save` 改为同目录 `tmp + rename`，失败清临时文件
  - 验证：`cargo test -p yi-agent-mcp --lib`（121 个，全绿）；关键回归测试 `reload_refreshes_a_renamed_tool_after_the_ttl`（本 bug）、`a_permanently_dead_server_is_probed_once_per_backoff_window`（10 轮只探 1~2 次）
  - 回归验证：`cd yi-agent-rs && just test-crate yi-agent-mcp`（含 TTL 重探与退避窗口回归）。**注意自愈在下一轮对话前触发，启动时不会**（`manager.rs` 的 `load_and_probe` 刻意不校验 TTL）；headless `yi-agent run` 不走这段，只能用 TUI/桌面端验收
- [-] 可注入的 stdio 启动接缝（`StdioLauncher`） — 托管运行时移除后全仓恒传 `None`，已清理为直接 `TokioChildProcess::new(cmd)`（2026-12-13）；接缝本身及其测试替身 `RecordingLauncher` 一并删除

## Windows 平台优化：`.cmd`/`.bat` 启动与路径校验（spec 2026-12-27-windows-optimization-design Task 4）

设计见 [Windows 平台全面优化设计](../superpowers/specs/2026-12-27-windows-optimization-design.md) 模块 B.3.4，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-optimization.md)。

- [x] **Windows stdio 命令解析与 `cmd.exe` 启动** — `src/manager.rs:883` 的 `resolve_windows_stdio_command(command, args, path_env, pathext_env)` 按 `PATH` + `PATHEXT` 解析 `.exe/.cmd/.bat`；`:983` 的 `cmd_shim_parts` 拆出 `cmd.exe /D /S /C` 前缀，连接处 `:827` 用 `Command::raw_arg` 原样追加命令行；`src/reload_tool.rs:47` 的 `check_command` 把含 `/` 或 `\` 或盘符前缀的串按路径形态校验（要求绝对且存在）；`src/config.rs:62` 可选 `cwd: Option<PathBuf>`（默认继承项目工作目录）。判据：`cargo test -p yi-agent-mcp --lib`（156 passed，含 `cmd_shim_parts_splits_prefix_and_raw_command_line`、`check_command_rejects_relative_windows_path_forms`、`resolve_windows_stdio_command` 矩阵）

## Windows 全仓审计缺陷修复：`.cmd`/`.bat` 引号转义与命令解析（spec 2026-12-27-windows-audit-bugfixes-design M4 Task 7）

设计见 [Windows 全仓审计缺陷修复设计](../superpowers/specs/2026-12-27-windows-audit-bugfixes-design.md) M4，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-audit-bugfixes.md) Task 7。

- [x] **Windows `.cmd`/`.bat` 引号转义与命令解析** — `src/manager.rs:1178` 的 `quote_cmd_arg`：`%` 展开为 `%cd:~,%`（阻断 `%VAR%` 配对）、`"` 用 `""`、引号前 `\`*n 加倍（含尾随反斜杠）；`:1065` 的 `ensure_cmd_safe_input` 拒绝 `\r`/`\n`/`\0`；`:1140` 的 `wrap_cmd_shim` 改为 `cmd.exe /E:ON /V:OFF /D /S /C`（`:1112` 的 `cmd_shim_parts` 拆分前缀与原始命令行）。`:898` 的 `resolve_windows_stdio_command` 支持 `ServerConfig::env` 的 `PATH`/`PATHEXT` 覆盖（`:1048` 的 `windows_path_pathext_from_env`）、`PATH` 项去引号、无扩展名显式路径探测 `<cmd>.exe/.cmd/.bat`（`:978` 的 `pathext_extensions`）、含点命令仅在扩展属于 `PATHEXT` 时跳过补扩展。判据：`cargo test -p yi-agent-mcp manager`（`quote_cmd_arg_prevents_quote_breakout_and_metachar_injection` `:3550`、`quote_cmd_arg_doubles_trailing_backslashes` `:3571`、`quote_cmd_arg_neutralizes_percent_expansion` `:3591`、`ensure_cmd_safe_input_rejects_control_characters` `:3616`、`resolve_windows_stdio_command_handles_extensionless_path_with_cmd_sibling` `:3343`、`resolve_windows_stdio_command_handles_dotted_name_and_quoted_path_and_env_override` `:3372`、`cmd_shim_parts_splits_prefix_and_raw_command_line` `:3247`）

## 子进程生命周期与进程组回收：stdio 子进程隔离（spec 2026-12-29-subprocess-lifecycle-reaping-design）

设计见 [子进程生命周期与孤儿回收设计](../superpowers/specs/2026-12-29-subprocess-lifecycle-reaping-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-29-subprocess-lifecycle-reaping.md) Task 4。

- [x] **MCP stdio 子进程进程组 / Job Object 隔离与 reload 回收（Task 4）** — `src/manager.rs` 在 Unix 以 `setpgid(0, 0)`（Linux 加 `PR_SET_PDEATHSIG(SIGKILL)`）启动 stdio 子进程，Windows 走 `src/win_job.rs` 的 `KILL_ON_JOB_CLOSE` Job Object；`shutdown()` / `probe_tools()` 超时 / `reload()` 替换或删除 server 时按进程组 / Job 整树回收（reload 先收集被替换的旧 `ServerEntry` 再在 `REAP_TIMEOUT` 内关停，保留未变更连接）。判据：`cargo nextest run --all-features -p yi-agent-mcp -E 'test(stdio_shutdown_and_probe_timeout_reap_grandchildren | reload_reaps_changed_and_removed_server_grandchildren)'`
