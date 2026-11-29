# Kanban CLI 并入主二进制与 Skill 内置设计

- 日期：2026-11-29
- 分支：`feat/kanban-cli-merge`
- 状态：已批准，待进入实施计划

## 1. 背景与目标

### 现状问题

看板功能由独立的第二二进制 `superpowers-kanban`（`yi-agent-kanban-runner` 的 `[[bin]]` 目标）与独立文件 `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md` 组成，仅由本地开发脚本 `scripts/rebuild.sh` 单独编译安装。所有对外发布渠道（GitHub Release、Homebrew Tap、npm 包、GitLab macOS DMG / Tauri sidecar）均只打包 `yi-agent` 单二进制，未包含 `superpowers-kanban` 和看板 skill。

随着看板早已转为内建架构（由 `yi-agent-app-server` 直接写 supervisor 清单、通过 `superpowers_kanban` dev-only 开关控制），继续维护第二二进制和手工拷贝的 skill 只会带来发布断层、路径解析脆弱（`current_exe()` 同目录 / `PATH` 命中旧版）和两份副本漂移。

### 目标与范围

1. **单二进制收口**：彻底移除独立二进制 `superpowers-kanban`，将看板 CLI 作为子命令 `yi-agent kanban <verb> ...` 并入主二进制 `yi-agent`，使所有对外发布渠道天然带齐完整看板能力，无需改动任何发布流水线。
2. **Skill 内置**：将 `superpowers-kanban/SKILL.md` 迁入 `yi-agent-skills` 系统内置资产，全版本（dev 与 release）随主程序自动释放到系统 skill 目录，消除手工拷贝与副本漂移。
3. **保持 dev-only 开关**：本次仅做架构收口，`superpowers_kanban` 继续保持 dev-only（`build_kind == "dev"`），不在正式版放开看板 UI / RPC。
4. **零数据迁移与平滑清单升级**：保留全部既有磁盘状态契约；宿主启动时自动将已添加项目的旧 supervisor 清单原地升级为指向当前 `yi-agent` 的 `["kanban", "run", ...]`。

### 非目标

- 不放开 `superpowers_kanban` 到 release 构建。
- 不保留 `superpowers-kanban` 独立二进制、软链或包装脚本。
- 不重写看板 17 个子命令的手写参数解析器为 clap（避免破坏现有报错文案、退出码与 400+ 条回归测试）。
- 不修改看板核心状态机、IPC 协议、worktree 命名空间或磁盘目录结构。

---

## 2. 不变量（必须保持不变的契约）

为了保证已有项目无需数据迁移、已有运行中卡片不受影响，以下契约保持原样：

| 契约项 | 保持的值 |
|---|---|
| Supervisor 清单名 | `superpowers-kanban`（决定状态目录名） |
| 项目看板状态目录 | `<project>/.yi-agent/superpowers-kanban/` |
| 查询 Unix Socket | `{state_dir}/superpowers-kanban.sock` |
| Worktree 命名空间 | `<project>/.worktrees/kanban/<slug>` |
| Feature Flag / `switch_key` | `superpowers_kanban`（`yi-agent-flags` 中保持 dev-only） |
| 环境变量 | `SUPERPOWERS_KANBAN_STATE_DIR`、`YI_AGENT_THREAD_ID`、`YI_AGENT_HOME`、`YI_AGENT_PLUGIN_INSTANCE`、`YI_AGENT_PLUGIN_BINDING` |
| Skill 名称 | `superpowers-kanban` |

---

## 3. 架构与模块设计

### 3.1 `yi-agent-kanban-runner`：从独立二进制转为库入口

- **移除 `[[bin]]`**：删除 `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml` 中的 `[[bin]] name = "superpowers-kanban"`。
- **代码转库模块**：将 `src/main.rs` 迁移为 `src/cli.rs`（在 `src/lib.rs` 中 `pub mod cli;`），对外导出唯一入口：

```rust
/// Run the `yi-agent kanban ...` CLI with the arguments that follow `kanban`.
/// Returns the process exit code (0 = success, 1 = runtime error, 2 = usage error).
pub fn run_from_args(args: Vec<String>) -> i32
```

- **保留原解析与退出码**：原 `main()` 中的参数分发、`USAGE`、各动词实现、信号处理和单测全部保留在 `cli.rs` 中，但不再直接调用 `std::process::exit`（或仅在独立边界处统一返回 `i32`），便于主二进制统一退出并便于库级测试。
- **自述清单更新**：`cli.rs` 里的 `manifest_json(command: &Path)` 更新为：
  - `command`: `command.to_string_lossy()`（当前 `yi-agent` 的绝对路径）
  - `args`: `["kanban", "run", "--runtime-dir", "{runtime_dir}", "--state-dir", "{state_dir}", "--project-root", "{workdir}"]`
  - 其余字段（`name`、`switch_key`、`stop_when_disabled`、`session_driver`、`restart_backoff_ms`、`restart_backoff_max_ms`、`query_socket`）不变。
- 同步更新参考文件 `yi-agent-rs/kanban/supervisors/superpowers-kanban.json`（`command: "yi-agent"`，`args` 以 `"kanban", "run"` 开头），保持现有自述清单与参考文件一致的回归锁测试通过。

### 3.2 `yi-agent` 主二进制接线与初始化隔离

- **依赖**：`yi-agent-rs/crates/yi-agent/Cargo.toml` 新增 `yi-agent-kanban-runner = { path = "../yi-agent-kanban-runner" }`。
- **子命令定义**（`yi-agent-rs/crates/yi-agent/src/config.rs`）：

```rust
/// Superpowers kanban board CLI
Kanban {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
},
```

  关键点：禁用 clap 对 `Kanban` 子命令的 `-h`/`--help` 拦截（使用 `#[command(disable_help_flag = true)]`），使 `yi-agent kanban --help` 或 `yi-agent kanban` 直接落入 `yi_agent_kanban_runner::cli::run_from_args`，输出看板自己的完整用法说明。
- **初始化隔离**（`yi-agent-rs/crates/yi-agent/src/main.rs`）：
  - 在 `Command::Kanban { args }` 分支中，像 `Command::Completions` 一样**跳过** `tracing_init::init` 和 `install_managed_context`，不向 stdout 输出任何主程序日志（确保 `yi-agent kanban list` / `workdir` / `manifest` 的 stdout 绝对纯净）。
  - 直接执行 `let code = yi_agent_kanban_runner::cli::run_from_args(args); std::process::exit(code);`。
- **全渠道覆盖**：GitHub Release、Homebrew、npm、GitLab macOS DMG / Tauri sidecar 均只打包 `yi-agent`，因此收口后所有发布渠道自动具备 `yi-agent kanban ...`，无需修改打包脚本或发布配置。

### 3.3 Skill 内置与单一真相源

- **迁移资产**：将 `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md` 移动到 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`，删除旧路径。
- **命令面更新**：将 `SKILL.md` 中所有 `superpowers-kanban <verb>` 替换为 `yi-agent kanban <verb>`，正文说明看板 CLI 已内置于 `yi-agent`。
- **全版本释放**：`yi-agent-skills::install_system_skills` 通过 `include_dir!("$CARGO_MANIFEST_DIR/src/assets")` 自动按 SHA-256 增量释放，不区分 dev 与 release，所有版本启动时都会把 `superpowers-kanban/SKILL.md` 写入系统 skill 目录。
- **回归锁迁移**：`yi-agent-kanban-runner/src/cli.rs` 中原有的 `SKILL` 回归锁测试（校验每个 `USAGE` 动词与每个 `CardState` 均出现在 `SKILL.md` 中）改为 `include_str!("../../yi-agent-skills/src/assets/superpowers-kanban/SKILL.md")`，并校验 `yi-agent kanban {verb}`。

### 3.4 宿主接线与既有项目清单自动升级

- **二进制解析**（`yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`）：
  - `resolve_kanban_binary()` 删除搜索同目录与 `PATH` 的逻辑，直接返回 `std::env::current_exe().ok()`。
  - `manifest_json(kanban_bin: &Path)` 的 `args` 开头加入 `"kanban"`，与 `yi-agent-kanban-runner` 自述清单保持完全一致。
- **启动自动升级**：
  - 在 `yi-agent-app-server/src/server/transport/mod.rs` 启动阶段（紧邻现有 `sweep_orphan_manifests` 之后），新增 `upgrade_added_manifests(projects, &current_exe)`：
    - 遍历 `sweep_targets`（所有已登记 workspace + 宿主当前 `cfg.workdir`）；
    - 仅处理 `kanban_install::is_added(project)` 为 `true` 的项目（绝不碰未添加项目）；
    - 调用 `ensure_supervisor_manifest(project, &current_exe)`：内容已一致则跳过，仍指向旧 `superpowers-kanban` 或旧 `yi-agent` 路径则原地写回新清单；
    - 写入失败只记 `tracing::warn!`，不阻断 `app-server` 启动。
  - **对运行中卡片的保护**：更新清单不会强杀正在运行的旧 `superpowers-kanban run` 进程（supervisor 的 `ensure_running` 检测到 `query_socket` 仍在应答时不会重复拉起）；待旧进程自然退出或重启后，supervisor 即按新清单拉起 `yi-agent kanban run`。
- **关于 `yi-agent-supervisors::refresh`**：`refresh_from_plugins*` 在生产代码中已无调用方（仅保留在 `yi-agent-supervisors` 自身测试中），**但 `refresh_and_log_with_budget` 仍由 `yi-agent-runtime/src/supervise.rs:221` 在每次 daemon `serve` 时调用**（`serve` 有生产调用方：`yi-agent/src/main.rs`、`managed_runtime.rs`）。它会对每个清单执行 `<command> manifest` 并把输出写回清单，因此必须确认它不会把新清单改回旧形态：清单 `command` 变成 `yi-agent` 后，`yi-agent manifest` 是未知子命令（clap 退出 2），`describe` 失败 → `RefreshOutcome::Skipped`，在 `write_atomic` 之前返回，清单不被覆盖。结论不变（不会触发协议冲突），但依据是「describe 失败即跳过」而非「无调用方」。⚠️ 残留风险：若某项目清单仍指向**仍安装着**的旧 `superpowers-kanban` 二进制，`refresh` 会成功 describe 并把它按旧形态重写，直到下次 App 启动由 `upgrade_added_manifests` 再改回来——这也是 `scripts/rebuild.sh` 删除旧二进制前必须检查监督清单的原因。

### 3.5 Prompt、错误提示与文档同步

以下文件中的 `superpowers-kanban <verb>` 全部更新为 `yi-agent kanban <verb>`（保留文件/目录/socket 名 `superpowers-kanban` 不动）：

- `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`：卡片执行与合并会话的 system/user prompt 指令；
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`：`USAGE`、合并授予提示、恢复命令提示、归档提示；
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`、`src/service.rs`：错误文案中的命令指引；
- `yi-agent-rs/kanban/README.md`、`yi-agent-rs/kanban/INSTALL.md`：更新动词全景为 `yi-agent kanban <...>` 与安装说明（仍由 `cli.rs` 回归测试钉住一致性）。

### 3.6 本地开发脚本 `scripts/rebuild.sh` 收口

- 移除独立构建单元 `plugin`、`build_kanban()`、`KANBAN_BIN_DEST` 与手工拷贝 `SKILL.md` 到 `~/.yi-agent/skills/superpowers-kanban/` 的逻辑；`cli` / `all` 编好 `yi-agent` 即自带完整看板能力。
- 保留 `is_target_command` 中对 `superpowers-kanban` 的匹配，确保开发者首次 rebuild 时能自动停掉旧的独立进程。
- 在安装收尾阶段增加一次性遗留清理：若发现 `/opt/homebrew/bin/superpowers-kanban` 或用户层旧副本 `~/.yi-agent/skills/superpowers-kanban/SKILL.md`（用户层优先级高于系统层，不清理会遮蔽内置新 skill），自动删除并打印清晰提示。

---

## 4. 测试与验证策略

### 4.1 集成测试迁移

- `yi-agent-rs/crates/yi-agent-kanban-runner/tests/support/daemon.rs` 原先使用 `env!("CARGO_BIN_EXE_superpowers-kanban")` 拉起子进程。移除 `[[bin]]` 后：
  - 将需要真实二进制进程的端到端测试迁移到 `yi-agent-rs/crates/yi-agent/tests/`，使用 `env!("CARGO_BIN_EXE_yi-agent")` 并传参 `["kanban", "run", ...]`，覆盖真实 `yi-agent kanban` 子命令全链路；
  - 保留 `yi-agent-kanban-runner` 内的全部库级单测和 `cli.rs` 参数/回归锁测试。

### 4.2 新增/更新的关键测试

1. **`yi-agent` CLI 测试**：
   - `yi-agent kanban manifest` 输出合法 JSON，`args` 以 `["kanban", "run", ...]` 开头，且 stdout 不混入 tracing 日志；
   - `yi-agent kanban --help` 返回看板自己的 `USAGE` 而非 clap 帮助；
   - `yi-agent kanban list` / `workdir` 等子命令端到端可用。
2. **`yi-agent-app-server` 测试**：
   - `resolve_kanban_binary()` 返回 `std::env::current_exe()`；
   - `manifest_json()` 的 `args` 以 `["kanban", "run", ...]` 开头；
   - `upgrade_added_manifests` 能把已添加项目的旧 `superpowers-kanban` 清单原地更新为新格式，且跳过未添加项目、对已最新清单保持幂等。
3. **`yi-agent-skills` 测试**：
   - `install_system_skills` 释放出 `superpowers-kanban/SKILL.md`，且内容包含 `yi-agent kanban`。
4. **回归锁与 CI**：
   - `yi-agent-kanban-runner` 的 `SKILL.md` / `README.md` / `INSTALL.md` / `supervisors/superpowers-kanban.json` 同步测试全绿；
   - `just kanban-workspace-check` 与全量 `just ci`（24 道门禁）全绿。

### 4.3 项目管理文档同步

实现完成后同步更新 `docs/project-management/superpowers-kanban.md` 与 `docs/project-management/README.md`，记录架构收口完成状态与可验证判据。
