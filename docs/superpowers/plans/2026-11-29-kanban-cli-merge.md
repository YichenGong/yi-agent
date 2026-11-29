# Kanban CLI 并入主二进制与 Skill 内置实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将独立二进制 `superpowers-kanban` 彻底收口为 `yi-agent kanban <verb> ...` 子命令，将 `superpowers-kanban/SKILL.md` 内置到 `yi-agent-skills` 并全版本释放，同时完成宿主清单自动升级、prompt/文档/本地脚本收口与全链路测试。

**Architecture:** `yi-agent-kanban-runner` 删除 `[[bin]]` 并将原 `src/main.rs` 转为库模块 `src/cli.rs` 导出 `run_from_args(Vec<String>) -> i32`；主二进制 `yi-agent` 新增 `Command::Kanban` 透传子命令并跳过 tracing 初始化以保证 stdout 纯净；`yi-agent-skills` 收编 `superpowers-kanban/SKILL.md` 为系统内置资产；`yi-agent-app-server` 直接解析 `current_exe()` 并在启动时原地升级已添加项目的旧 supervisor 清单。

**Tech Stack:** Rust (`clap`, `serde_json`, `include_dir`, `sha2`, `tempfile`), Bash (`scripts/rebuild.sh`), `just` / `cargo test` / `cargo nextest`。

## Global Constraints

- **保持 dev-only 开关**：`superpowers_kanban` 在 `yi-agent-flags` 中继续为 dev-only（`build_kind == "dev"`），本次不放开到 release。
- **直接砍掉独立二进制**：删除 `yi-agent-kanban-runner` 的 `[[bin]] name = "superpowers-kanban"`，不保留独立二进制、兼容软链或包装脚本。
- **全版本释放内置 Skill**：`yi-agent-skills::install_system_skills` 在 dev 与 release 下统一释放 `superpowers-kanban/SKILL.md`，不做构建类型区分。
- **既有磁盘数据与标识不变量（绝不可改）**：
  - 清单名：`superpowers-kanban`
  - 状态目录：`<project>/.yi-agent/superpowers-kanban/`
  - 查询 socket：`{state_dir}/superpowers-kanban.sock`
  - worktree 命名空间：`<project>/.worktrees/kanban/<slug>`
  - Feature flag / `switch_key`：`superpowers_kanban`
  - 环境变量：`SUPERPOWERS_KANBAN_STATE_DIR`、`SUPERPOWERS_KANBAN_CARD`、`YI_AGENT_THREAD_ID`、`YI_AGENT_HOME`、`YI_AGENT_PLUGIN_INSTANCE`、`YI_AGENT_PLUGIN_BINDING`
  - Skill 名称：`superpowers-kanban`
- **Commit 与格式门禁**：所有修改在 worktree 分支上进行；每次提交前在 `yi-agent-rs/` 下执行 `cargo fmt --all`；禁止在 commit message 中写 `Co-Authored-By: Claude ...`；收尾前必须通过 `just kanban-workspace-check` 与全量 `just ci`。

---

## 文件变更总览

| 文件 | 动作 | 职责 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md` | 新建（迁移自 `kanban/skills/`） | 系统内置看板 skill，命令面更新为 `yi-agent kanban <verb>` |
| `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md` | 删除 | 移除旧副本，确保单一真相源 |
| `yi-agent-rs/crates/yi-agent-skills/src/system.rs` | 修改 | 补充内置 `superpowers-kanban` skill 释放测试 |
| `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml` | 修改 | 删除 `[[bin]] name = "superpowers-kanban"` |
| `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs` | 修改 | 导出 `pub mod cli;` |
| `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs` | 新建（由 `src/main.rs` 迁移） | 导出 `pub fn run_from_args(args: Vec<String>) -> i32`，命令面改为 `yi-agent kanban`，更新 `manifest_json` 与回归锁测试 |
| `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs` | 删除 | 原二进制入口已迁入 `src/cli.rs` |
| `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs` | 修改 | 卡片执行/合并 prompt 中的命令由 `superpowers-kanban` 改为 `yi-agent kanban` |
| `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs` | 修改 | 错误指引文案改为 `yi-agent kanban` |
| `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` | 修改 | 错误指引文案改为 `yi-agent kanban` |
| `yi-agent-rs/kanban/supervisors/superpowers-kanban.json` | 修改 | 参考清单：`command: "yi-agent"`, `args: ["kanban", "run", ...]` |
| `yi-agent-rs/kanban/README.md` | 修改 | 命令全景与说明改为 `yi-agent kanban` |
| `yi-agent-rs/kanban/INSTALL.md` | 修改 | 命令全景与安装说明改为 `yi-agent kanban` |
| `yi-agent-rs/crates/yi-agent/Cargo.toml` | 修改 | 增加 `yi-agent-kanban-runner` 依赖（及集成测试所需的 `yi-agent-kanban-core` / `yi-agent-kanban-ipc` / `sha2` dev-dependency） |
| `yi-agent-rs/crates/yi-agent/src/config.rs` | 修改 | `Command::Kanban { args: Vec<String> }`（禁用 clap help 拦截） |
| `yi-agent-rs/crates/yi-agent/src/main.rs` | 修改 | `Command::Kanban` 跳过 tracing 与 managed context，调用 `yi_agent_kanban_runner::cli::run_from_args` 并以返回码退出 |
| `yi-agent-rs/crates/yi-agent/tests/kanban_cli.rs` | 新建 | 端到端测试 `yi-agent kanban manifest` / `--help` / `workdir` / `list` 与纯 stdout |
| `yi-agent-rs/crates/yi-agent/tests/kanban_daemon_liveness.rs` | 新建（迁移自 `yi-agent-kanban-runner/tests/daemon_liveness.rs`） | 使用 `CARGO_BIN_EXE_yi-agent` + `["kanban", "run", ...]` 运行真实进程探活回归 |
| `yi-agent-rs/crates/yi-agent/tests/support/kanban_daemon.rs` | 新建（迁移自 `yi-agent-kanban-runner/tests/support/daemon.rs`） | `yi-agent kanban run` 进程测试脚手架 |
| `yi-agent-rs/crates/yi-agent-kanban-runner/tests/daemon_liveness.rs` | 删除 | 已迁移至 `yi-agent/tests/kanban_daemon_liveness.rs` |
| `yi-agent-rs/crates/yi-agent-kanban-runner/tests/support/daemon.rs` | 删除 | 已迁移至 `yi-agent/tests/support/kanban_daemon.rs` |
| `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs` | 修改 | `resolve_kanban_binary()` 直接返回 `current_exe().ok()`；`manifest_json()` 的 `args` 前置 `"kanban"`；新增 `upgrade_added_manifests` |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` | 修改 | 启动阶段紧邻 `sweep_orphan_manifests` 调用 `upgrade_added_manifests` |
| `scripts/rebuild.sh` | 修改 | 移除 `plugin` / `build_kanban` / `KANBAN_BIN_DEST` / 手工拷 skill，保留残留进程停止并增加旧二进制与用户层旧 skill 清理 |
| `docs/project-management/superpowers-kanban.md` | 修改 | 同步架构收口完成状态与可验证判据 |
| `docs/project-management/README.md` | 修改 | 同步模块索引计数（如有变动） |

---

### Task 1: 将 `superpowers-kanban/SKILL.md` 迁入 `yi-agent-skills` 系统内置资产

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`
- Delete: `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/system.rs:73-157`

**Interfaces:**
- Produces: 系统内置资产路径 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`（Task 2 的回归锁测试将通过 `include_str!` 读取该文件）；`yi_agent_skills::install_system_skills(cache_root)` 全版本释放 `<cache_root>/superpowers-kanban/SKILL.md`。

- [ ] **Step 1: 在 `yi-agent-skills/src/system.rs` 写入失败测试**

在 `yi-agent-rs/crates/yi-agent-skills/src/system.rs` 的 `mod tests` 末尾新增测试：

```rust
    #[test]
    fn installs_the_superpowers_kanban_skill() {
        let tmp = tempfile::tempdir().unwrap();
        install_system_skills(tmp.path()).unwrap();
        let path = tmp.path().join("superpowers-kanban/SKILL.md");
        assert!(path.is_file(), "superpowers-kanban skill must be bundled");
        let body = std::fs::read_to_string(path).unwrap();
        assert!(
            body.contains("yi-agent kanban add"),
            "bundled skill must teach `yi-agent kanban` commands"
        );
        assert!(
            !body.contains("superpowers-kanban add"),
            "bundled skill must not reference the removed standalone binary"
        );
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-skills --lib installs_the_superpowers_kanban_skill`
Expected: FAIL (`superpowers-kanban skill must be bundled`)

- [ ] **Step 3: 迁移并更新 `SKILL.md`**

1. 将 `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md` 移动到 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`（并删除原目录中的旧文件）。
2. 更新正文中的命令面：
   - 所有命令调用 `superpowers-kanban <verb>`（涵盖全部 17 个动词：`run`、`add`、`add-prequeued`、`promote`、`add-merge`、`merge-request`、`merge-finish`、`merge-cancel`、`done`、`state`、`archive`、`purge`、`list`、`on`、`off`、`workdir`、`manifest`）统一改为 `yi-agent kanban <verb>`。
   - 保留所有数据路径、环境变量、状态枚举名与 skill 名称不变：`.yi-agent/superpowers-kanban`、`superpowers-kanban.toml`、`SUPERPOWERS_KANBAN_CARD`、`SUPERPOWERS_KANBAN_STATE_DIR`、frontmatter `name: superpowers-kanban`。
   - 更新“安装与升级 / 卸载 / 失败时”中关于独立二进制与手工复制 `~/.yi-agent/skills/superpowers-kanban/SKILL.md` 的过时描述，说明看板 CLI 与 skill 已内置于 `yi-agent`，开箱即用。

- [ ] **Step 4: 运行 `yi-agent-skills` 全部测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-skills`
Expected: PASS（含 `installs_the_superpowers_kanban_skill` 及全部既有测试）

- [ ] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-skills/ yi-agent-rs/kanban/skills/
git commit -m "feat(skills): bundle superpowers-kanban skill as built-in system asset"
```

---

### Task 2: 将 `yi-agent-kanban-runner` 从独立二进制转为库入口并更新 Prompt/文档

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs` (迁移自 `src/main.rs`)
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
- Modify: `yi-agent-rs/kanban/supervisors/superpowers-kanban.json`
- Modify: `yi-agent-rs/kanban/README.md`
- Modify: `yi-agent-rs/kanban/INSTALL.md`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/tests/daemon_liveness.rs`（Task 3 移入 `yi-agent/tests/`）
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/tests/support/daemon.rs`（Task 3 移入 `yi-agent/tests/`）

**Interfaces:**
- Consumes: Task 1 创建的 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`
- Produces:
  - `yi_agent_kanban_runner::cli::run_from_args(args: Vec<String>) -> i32`（Task 3 的 `yi-agent` 主程序调用）
  - `yi_agent_kanban_runner::cli::manifest_json(command: &std::path::Path) -> serde_json::Value`（含 `args: ["kanban", "run", ...]`）

- [ ] **Step 1: 迁移 `src/main.rs` 到 `src/cli.rs` 并改造为库函数**

1. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml` 中删除：
   ```toml
   [[bin]]
   name = "superpowers-kanban"
   path = "src/main.rs"
   ```
2. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs` 添加 `pub mod cli;`。
3. 将 `src/main.rs` 移为 `src/cli.rs`：
   - 将所有 `yi_agent_kanban_runner::...` 路径改为 `crate::...`；
   - 将 `parse_args()` 改为接受 `args: &[String]`（不再读 `std::env::args().skip(1)`），保留 `parse_args_from` 语义，方便单测与 `run_from_args` 共用；
   - 将原 `fn main()` 改造为 `pub fn run_from_args(args: Vec<String>) -> i32`，并将 `run_daemon(args: Args) -> i32` 中所有 `std::process::exit(code)` 改为 `return code`：

```rust
pub fn run_from_args(args: Vec<String>) -> i32 {
    let subcommand = match parse_args_from(args.into_iter()) {
        Ok(subcommand) => subcommand,
        Err(message) => {
            eprintln!("yi-agent kanban: {message}");
            return 2;
        }
    };
    let outcome = match subcommand {
        Subcommand::Run(args) => return run_daemon(args),
        Subcommand::Add { state_dir, spec, plan } => command_add(&state_dir, &spec, &plan),
        // ... 其余分支与原 main.rs 完全一致 ...
        Subcommand::Manifest => command_manifest(),
    };
    match outcome {
        Ok(message) => {
            if !message.is_empty() {
                println!("{message}");
            }
            0
        }
        Err(message) => {
            eprintln!("yi-agent kanban: {message}");
            1
        }
    }
}
```

   - 注意处理 `yi-agent kanban` 无参数或 `--help` / `-h`：打印 `USAGE` 并返回退出码 `2`（与原 CLI 行为一致）。

- [ ] **Step 2: 更新 `cli.rs`、`tick.rs`、`merge_attempt.rs`、`service.rs` 中的命令面与自述清单**

1. `cli.rs`：
   - `USAGE` 开头改为 `usage: yi-agent kanban <run|add|add-prequeued|promote|add-merge|merge-request|merge-finish|merge-cancel|done|state|archive|purge|list|on|off|workdir|manifest> [...]`。
   - `manifest_json(command: &std::path::Path)` 的 `args` 改为：
     ```rust
     "args": [
         "kanban",
         "run",
         "--runtime-dir",
         "{runtime_dir}",
         "--state-dir",
         "{state_dir}",
         "--project-root",
         "{workdir}"
     ],
     ```
   - 所有面向用户/模型的提示文案（`merge-finish`、`state`、`archive`、`--recover` 等）中的 `superpowers-kanban <verb>` 替换为 `yi-agent kanban <verb>`。
   - 回归锁测试更新：
     - `const SKILL: &str = include_str!("../../yi-agent-skills/src/assets/superpowers-kanban/SKILL.md");`
     - `the_skill_documents_every_cli_verb` 断言 `format!("yi-agent kanban {verb}")`；
     - `the_release_docs_list_exactly_the_cli_verbs` 断言 `format!("yi-agent kanban <{inside}>")`；
     - `the_self_described_manifest_matches_the_shipped_reference` 传入 `Path::new("/abs/yi-agent")` 并断言 `args[0] == "kanban"` 且 `args[1] == "run"`。
2. `tick.rs`、`merge_attempt.rs`、`service.rs`：
   - 将所有给模型或用户的命令行示例 `superpowers-kanban <verb>` 替换为 `yi-agent kanban <verb>`，同步更新对应单测断言。
   - 保留 `superpowers-kanban` 作为状态目录名、socket 名、清单名与环境变量前缀（`SUPERPOWERS_KANBAN_*`）不动。

- [ ] **Step 3: 同步更新参考清单与文档**

1. `yi-agent-rs/kanban/supervisors/superpowers-kanban.json`：
   - `"command": "yi-agent"`
   - `"args": ["kanban", "run", "--runtime-dir", "{runtime_dir}", "--state-dir", "{state_dir}", "--project-root", "{workdir}"]`
2. `yi-agent-rs/kanban/README.md` 与 `yi-agent-rs/kanban/INSTALL.md`：
   - 更新动词全景为 `yi-agent kanban <run|add|...>`，更新命令示例与安装说明（指向主程序 `yi-agent`）。

- [ ] **Step 4: 删除旧的依赖 `CARGO_BIN_EXE_superpowers-kanban` 的测试文件（将在 Task 3 迁入 `yi-agent/tests/`）**

先备份其内容（或直接使用 `git mv` 到 Task 3 目标位置的前一步）：删除 `yi-agent-rs/crates/yi-agent-kanban-runner/tests/daemon_liveness.rs` 与 `yi-agent-rs/crates/yi-agent-kanban-runner/tests/support/daemon.rs`（保留 `tests/managed_migration.rs`，它只用库 API）。

- [ ] **Step 5: 运行看板三个 crate 的全部测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core -p yi-agent-kanban-ipc -p yi-agent-kanban-runner`
Expected: PASS（含全部 `cli.rs` 回归锁、`tick.rs`、`managed_migration` 测试）

- [ ] **Step 6: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-kanban-runner/ yi-agent-rs/kanban/
git commit -m "feat(kanban): convert kanban runner binary into library CLI entry"
```

---

### Task 3: 在 `yi-agent` 主二进制接入 `yi-agent kanban` 子命令并迁移进程级集成测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs:235-245`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:93-195`
- Create: `yi-agent-rs/crates/yi-agent/tests/kanban_cli.rs`
- Create: `yi-agent-rs/crates/yi-agent/tests/kanban_daemon_liveness.rs`
- Create: `yi-agent-rs/crates/yi-agent/tests/support/kanban_daemon.rs`

**Interfaces:**
- Consumes: Task 2 的 `yi_agent_kanban_runner::cli::run_from_args(args: Vec<String>) -> i32`
- Produces: 可执行子命令 `yi-agent kanban <verb> [...]`（纯 stdout，不初始化主程序 tracing 与 managed context）

- [ ] **Step 1: 在 `yi-agent/tests/kanban_cli.rs` 写入失败的端到端测试**

创建 `yi-agent-rs/crates/yi-agent/tests/kanban_cli.rs`：

```rust
use std::process::Command;

fn yi_agent() -> Command {
    Command::new(env!("CARGO_BIN_EXE_yi-agent"))
}

#[test]
fn kanban_manifest_prints_pure_json_with_kanban_run_args() {
    let output = yi_agent().args(["kanban", "manifest"]).output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("valid utf-8 stdout");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be pure JSON with no tracing lines");
    assert_eq!(parsed["name"], "superpowers-kanban");
    let args = parsed["args"].as_array().expect("args array");
    assert_eq!(args[0], "kanban");
    assert_eq!(args[1], "run");
    let command = parsed["command"].as_str().expect("command string");
    assert!(
        std::path::Path::new(command).is_absolute(),
        "manifest command must be absolute: {command}"
    );
}

#[test]
fn kanban_help_prints_kanban_usage_not_clap_help() {
    let output = yi_agent().args(["kanban", "--help"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("usage: yi-agent kanban <run|add|"),
        "expected kanban usage, got stderr:\n{stderr}"
    );
}

#[test]
fn kanban_workdir_prints_project_root_purely() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join(".yi-agent/superpowers-kanban");
    let output = yi_agent()
        .args(["kanban", "workdir", "--state-dir"])
        .arg(&state_dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.trim(), tmp.path().display().to_string());
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent --test kanban_cli`
Expected: FAIL（`yi-agent` 尚无 `kanban` 子命令）

- [ ] **Step 3: 接线 `yi-agent` 依赖、`Command::Kanban` 与 `main.rs` 分发**

1. `yi-agent-rs/crates/yi-agent/Cargo.toml`：
   - `[dependencies]` 新增 `yi-agent-kanban-runner = { path = "../yi-agent-kanban-runner" }`
   - `[dev-dependencies]` 确认包含 `yi-agent-kanban-core = { path = "../yi-agent-kanban-core" }`、`yi-agent-kanban-ipc = { path = "../yi-agent-kanban-ipc" }`、`sha2 = "0.10"`、`tempfile = "3"`（已有则复用）。
2. `yi-agent-rs/crates/yi-agent/src/config.rs` 在 `pub enum Command` 中新增：
   ```rust
   /// Superpowers 看板 CLI（队列管理与推进循环）。
   #[command(disable_help_flag = true)]
   Kanban {
       #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
       args: Vec<String>,
   },
   ```
3. `yi-agent-rs/crates/yi-agent/src/main.rs`：
   - 在 `fn main()` 解析 `let cli = Cli::parse();` 后、调用 `install_managed_context` 与 `tracing_init::init` 之前，直接早退分发 `Command::Kanban`：
   ```rust
   if let Some(Command::Kanban { args }) = cli.command {
       let code = yi_agent_kanban_runner::cli::run_from_args(args);
       std::process::exit(code);
   }
   ```
   - 并在 `match cli.command` 中补上 `Some(Command::Kanban { .. }) => unreachable!("handled before tracing init"),`。

- [ ] **Step 4: 迁移进程级探活回归测试到 `yi-agent/tests/`**

1. 创建 `yi-agent-rs/crates/yi-agent/tests/support/kanban_daemon.rs`（基于原 `yi-agent-kanban-runner/tests/support/daemon.rs`），将启动命令改为：
   ```rust
   let mut command = Command::new(env!("CARGO_BIN_EXE_yi-agent"));
   command
       .args(["kanban", "run", "--interval-secs", "1"])
   ```
2. 创建 `yi-agent-rs/crates/yi-agent/tests/kanban_daemon_liveness.rs`（基于原 `yi-agent-kanban-runner/tests/daemon_liveness.rs`），`#[path = "support/kanban_daemon.rs"] mod support;`。

- [ ] **Step 5: 运行 `kanban_cli` 与 `kanban_daemon_liveness` 测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent --test kanban_cli --test kanban_daemon_liveness`
Expected: PASS

- [ ] **Step 6: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent/
git commit -m "feat(cli): integrate yi-agent kanban subcommand and migrate daemon liveness tests"
```

---

### Task 4: 更新 `yi-agent-app-server` 二进制解析、清单格式与启动自动升级

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs:335-425`（及相关单测）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:615-630`

**Interfaces:**
- Consumes: `yi-agent kanban run ...` 子命令（Task 3）；`crate::kanban_install::is_added`；`crate::kanban_rpc::ensure_supervisor_manifest`
- Produces:
  - `resolve_kanban_binary() -> Option<PathBuf>`（返回 `std::env::current_exe().ok()`）
  - `manifest_json(kanban_bin: &Path) -> Value`（`args` 以 `["kanban", "run", ...]` 开头）
  - `pub(crate) fn upgrade_added_manifests(projects: &[PathBuf], kanban_bin: &Path) -> Vec<String>`

- [ ] **Step 1: 在 `kanban_rpc.rs` 写入失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs` 的 `#[cfg(test)] mod tests` 中新增/更新测试：

```rust
    #[test]
    fn manifest_args_invoke_yi_agent_kanban_run() {
        let manifest = manifest_json(Path::new("/usr/local/bin/yi-agent"));
        assert_eq!(manifest["command"], "/usr/local/bin/yi-agent");
        let args = manifest["args"].as_array().expect("args array");
        assert_eq!(args[0], "kanban");
        assert_eq!(args[1], "run");
    }

    #[test]
    fn resolve_kanban_binary_returns_current_executable() {
        let resolved = resolve_kanban_binary().expect("current_exe must resolve");
        let current = std::env::current_exe().expect("current_exe");
        assert_eq!(resolved, current);
    }

    #[test]
    fn upgrade_added_manifests_rewrites_legacy_binary_and_skips_unadded_projects() {
        let added_proj = tempfile::tempdir().unwrap();
        let unadded_proj = tempfile::tempdir().unwrap();
        let legacy_bin = Path::new("/opt/homebrew/bin/superpowers-kanban");
        let current_bin = Path::new("/Applications/yi-agent.app/Contents/MacOS/yi-agent");

        // 模拟旧版已添加项目：写一份旧格式的 manifest + added.json
        let dir = yi_agent_supervisors::supervisor::Layout::for_workdir(added_proj.path())
            .manifests_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let legacy_manifest = serde_json::json!({
            "name": "superpowers-kanban",
            "command": legacy_bin.to_string_lossy(),
            "args": ["run", "--runtime-dir", "{runtime_dir}", "--state-dir", "{state_dir}", "--project-root", "{workdir}"],
            "switch_key": "superpowers_kanban",
            "stop_when_disabled": true,
            "session_driver": true,
            "restart_backoff_ms": 1000,
            "restart_backoff_max_ms": 30000,
            "query_socket": "{state_dir}/superpowers-kanban.sock"
        });
        let manifest_path = dir.join("superpowers-kanban.json");
        std::fs::write(&manifest_path, serde_json::to_string_pretty(&legacy_manifest).unwrap())
            .unwrap();
        crate::kanban_install::mark_added(added_proj.path(), true).unwrap();

        let upgraded = upgrade_added_manifests(
            &[added_proj.path().to_path_buf(), unadded_proj.path().to_path_buf()],
            current_bin,
        );
        assert_eq!(upgraded.len(), 1);

        let updated: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(updated["command"], current_bin.to_string_lossy().as_ref());
        assert_eq!(updated["args"][0], "kanban");
        assert_eq!(updated["args"][1], "run");

        // 未添加项目不应被创建清单
        let unadded_manifest =
            yi_agent_supervisors::supervisor::Layout::for_workdir(unadded_proj.path())
                .manifests_dir()
                .join("superpowers-kanban.json");
        assert!(!unadded_manifest.exists());

        // 二次运行应幂等（返回空）
        let second = upgrade_added_manifests(
            &[added_proj.path().to_path_buf(), unadded_proj.path().to_path_buf()],
            current_bin,
        );
        assert!(second.is_empty());
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_rpc::tests`
Expected: FAIL（`manifest_args_invoke_yi_agent_kanban_run`、`upgrade_added_manifests` 不存在）

- [ ] **Step 3: 实现 `kanban_rpc.rs` 与 `transport/mod.rs` 接线**

1. `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`：
   - 简化 `resolve_kanban_binary()` 为 `std::env::current_exe().ok()`（若 `resolve_named_binary` 无其他调用方则一并清理，避免 `dead_code` 告警）。
   - `manifest_json(kanban_bin: &Path)` 的 `args` 开头加入 `"kanban"`。
   - 新增 `upgrade_added_manifests`：

```rust
/// 启动升级：把所有「已添加看板」项目的 supervisor 清单原地更新为指向当前
/// `yi-agent` 二进制与 `["kanban", "run", ...]` 参数。
///
/// 幂等：内容已一致则跳过；未添加的项目一律不动；单个项目写失败只记 warn，
/// 不阻断 app-server 启动。返回本次实际更新的项目路径列表。
pub(crate) fn upgrade_added_manifests(
    projects: &[std::path::PathBuf],
    kanban_bin: &Path,
) -> Vec<String> {
    let mut upgraded = Vec::new();
    for project in projects {
        if !crate::kanban_install::is_added(project) {
            continue;
        }
        match ensure_supervisor_manifest(project, kanban_bin) {
            Ok(ManifestOutcome::Deployed { .. }) => {
                upgraded.push(project.display().to_string());
            }
            Ok(ManifestOutcome::AlreadyCurrent { .. }) => {}
            Err(error) => {
                tracing::warn!(
                    project = %project.display(),
                    %error,
                    "failed to upgrade kanban supervisor manifest"
                );
            }
        }
    }
    upgraded
}
```

2. `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`：
   紧邻 `sweep_orphan_manifests(&orphan_projects)` 之后调用：
   ```rust
   if let Some(kanban_bin) = crate::kanban_rpc::resolve_kanban_binary() {
       let upgraded = crate::kanban_rpc::upgrade_added_manifests(&orphan_projects, &kanban_bin);
       if !upgraded.is_empty() {
           tracing::info!(
               count = upgraded.len(),
               projects = ?upgraded,
               "upgraded kanban supervisor manifests to built-in cli"
           );
       }
   }
   ```
3. 同步更新 `kanban_rpc.rs` 与 `server/tests/kanban.rs` 中若有断言旧 `args[0] == "run"` 或旧 `superpowers-kanban` 二进制名的既有测试。

- [ ] **Step 4: 运行 `yi-agent-app-server` 看板相关测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server kanban`
Expected: PASS

- [ ] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): point kanban manifests to built-in cli and auto-upgrade on startup"
```

---

### Task 5: 收口本地开发脚本 `scripts/rebuild.sh`

**Files:**
- Modify: `scripts/rebuild.sh`

**Interfaces:**
- Consumes: `yi-agent` 单二进制已内置看板 CLI 与 skill（Tasks 1-3）
- Produces: 精简后的 `scripts/rebuild.sh`（支持 `all|cli|desktop|stop`，不再构建独立 `superpowers-kanban`；自动停掉旧独立进程并清理 `/opt/homebrew/bin/superpowers-kanban` 与 `~/.yi-agent/skills/superpowers-kanban/SKILL.md` 遗留）

- [ ] **Step 1: 审阅并更新 `scripts/rebuild.sh`**

1. 移除文件顶部注释、`usage`、`CMD` 解析中的 `plugin` 单元与 `build_kanban()` 函数。
2. 保留 `is_target_command` 中的 `superpowers-kanban` 匹配（确保首次 rebuild 能自动停掉仍在运行的旧独立进程）。
3. 新增 `cleanup_legacy_kanban()` 函数，并在 `build_cli` / `all` 末尾调用：
   ```bash
   cleanup_legacy_kanban() {
     if [[ -e "/opt/homebrew/bin/superpowers-kanban" || -L "/opt/homebrew/bin/superpowers-kanban" ]]; then
       rm -f "/opt/homebrew/bin/superpowers-kanban"
       echo "已清理旧独立二进制: /opt/homebrew/bin/superpowers-kanban（现已并入 yi-agent kanban）"
     fi
     local legacy_skill="$HOME/.yi-agent/skills/superpowers-kanban/SKILL.md"
     if [[ -f "$legacy_skill" ]]; then
       rm -f "$legacy_skill"
       rmdir "$(dirname "$legacy_skill")" 2>/dev/null || true
       echo "已清理用户层旧 skill 副本: ${legacy_skill}（现已由 yi-agent 自动内置释放）"
     fi
   }
   ```
4. 更新 `summary` 输出，不再列出 `target/release/superpowers-kanban`。

- [ ] **Step 2: 语法与帮助输出检查**

Run: `bash -n scripts/rebuild.sh && bash scripts/rebuild.sh --help`
Expected: exit 0，输出不含 `plugin` 独立构建单元

- [ ] **Step 3: 提交**

```bash
git add scripts/rebuild.sh
git commit -m "chore(scripts): remove standalone kanban build from rebuild.sh and clean legacy artifacts"
```

---

### Task 6: 同步项目管理文档与全量 CI 验收

**Files:**
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Tasks 1-5 全部代码与测试落地

- [ ] **Step 1: 更新 `docs/project-management/superpowers-kanban.md` 与 `README.md`**

在 `docs/project-management/superpowers-kanban.md` 记录本次单二进制收口与内置 skill 完成条目（使用 `[x]` 状态并附可验证判据：代码位置与 `yi-agent kanban manifest` / `cargo test -p yi-agent --test kanban_cli`），如条数变化则同步 `docs/project-management/README.md` 索引计数。

- [ ] **Step 2: 运行 `kanban-workspace-check` 与全量 `just ci`**

Run:
```bash
cd yi-agent-rs
cargo fmt --all
just kanban-workspace-check
just ci
```
Expected: 全部 24 道门禁与看板 workspace 测试全绿（exit 0）。

- [ ] **Step 3: 提交文档更新**

```bash
git add docs/project-management/superpowers-kanban.md docs/project-management/README.md
git commit -m "docs(pm): record kanban CLI merge and built-in skill completion"
```

---

## 自检核对（Plan Self-Review）

- **Spec 覆盖**：
  - `yi-agent-kanban-runner` 转库 + 删 `[[bin]]` → Task 2
  - `yi-agent kanban` 透传 + 纯 stdout + 跳过 tracing → Task 3
  - `superpowers-kanban/SKILL.md` 迁入 `yi-agent-skills` 全版本释放 + 回归锁 → Task 1 & Task 2
  - `app-server` 直接用 `current_exe()` + 启动自动升级已添加项目旧清单 → Task 4
  - Prompt / 错误提示 / 参考清单 / `README.md` / `INSTALL.md` 同步 → Task 2
  - `scripts/rebuild.sh` 移除 `plugin` 与遗留清理 → Task 5
  - 进程级探活测试迁移 + 新增端到端测试 + `just ci` + 项目管理文档 → Task 3, 4, 6
- **无占位符**：每个任务均给出明确文件路径、函数签名、测试代码与验证命令。
- **接口一致**：Task 2 导出的 `yi_agent_kanban_runner::cli::run_from_args(Vec<String>) -> i32` 与 Task 3 调用签名完全一致；Task 1 的内置 skill 路径与 Task 2 的 `include_str!` 路径完全一致。
