# 过时 Crate 边界、手写轮子与死依赖清理设计

**日期：** 2026-12-13
**状态：** 已批准
**适用范围：** `yi-agent-rs` workspace（`yi-agent-kanban-runner`、`yi-agent-web`、`yi-agent-runtime`、`yi-agent-app-server`、`yi-agent` 及若干 crate 的 `Cargo.toml`）

---

## 1. 背景与目标

2026-12-13 全仓架构扫描与一手源码核验识别出四类因历史演进遗留的结构债务：

1. **手写 CLI 解析器轮子**：`yi-agent-kanban-runner/src/cli.rs`（4,466 行）中包含 805 行手写参数解析器（17 个动词），且历史合入时将 2,388 行 `#[cfg(test)] mod tests` 嵌套在 `fn run_daemon` 之后但未对解析层引入 `clap`。当时 `2026-11-29-kanban-cli-merge-design.md` 将其列为非目标以避开迁移风险，而实测显示 `cli.rs` 的 84 条单测中仅 18 条覆盖解析器、仅 1 处 exact match（空参 = `USAGE`），完全可以用 `clap` derive 平滑替换。
2. **过时单消费方薄壳与重复投影**：`yi-agent-web` 仅剩 250 行 Rust 源码（`lib.rs` 36 行 + `api.rs` 214 行）和 1 份内嵌 `index.html`，全仓唯一生产调用方是 `yi-agent/src/main.rs`。同时，`yi-agent-web/src/api.rs` 与 `yi-agent-app-server/src/settings_rpc.rs` 各维护一份完全重复的 18 键 `Settings` → `serde_json::Value` `match`，每次新增配置项必须同步两处。
3. **手写日期/时间轮子**：`yi-agent/Cargo.toml` 已在 `[dev-dependencies]` 中引入 `chrono = { workspace = true }`，但 `src/resume.rs:90` 仍保留 `unsafe { libc::localtime_r(...) }`、`src/tracing_init.rs:83` 仍保留手写 Howard Hinnant `days_to_ymd` 及过时的"避免引入 chrono"注释。
4. **死依赖与重复 `[dev-dependencies]`**：多个 crate 保留了已不再引用的 `dirs`、`tokio-util`、`syntect`（及死 feature `syntax-highlight`）、`serde`、`tar`/`flate2`/`base64`、`tempfile`，以及在 `[dependencies]` 与 `[dev-dependencies]` 重复声明的 crate。

### 非目标

- **不将 `yi-agent-kanban-runner` 合并进 `yi-agent`**：`yi-agent-kanban-runner` 约 22k 行、`yi-agent` 约 61k 行；由于 Cargo 依赖方向是 `yi-agent -> yi-agent-kanban-runner`，保留独立库 crate 可维持修改 TUI/CLI 时不重编看板引擎，并保留 `just test-crate yi-agent-kanban-runner` 的 L1 隔离。
- **不删除 `yi-agent-tools` 的 `clap` 依赖**：`yi-agent/src/config.rs:75` 直接将 `Option<yi_agent_tools::SandboxMode>` 用作 `clap::Parser` 字段，依赖 `#[derive(clap::ValueEnum)]`。
- **不改动已完成的清理项**：`yi-agent-web` 对 `yi-agent-store` 的死依赖已由 `86c6c47b` 移除；`yi-agent-kanban-runner` 的 `libc::flock` 已收敛为 `src/file_lock.rs`。

---

## 2. 全局约束

- **MSRV 不变**：不引入 workspace 之外的新 crate，不抬高 `rust-version.workspace`。
- **CLI 零破坏**：`yi-agent kanban <verb>` 的退出码（0 成功 / 1 运行时错 / 2 用法错）、`yi-agent kanban: ` stderr 前缀、`list`/`workdir`/`manifest` 纯净 stdout、`kanban:` 动词命名空间前缀、`--state-dir` 全局位置语义、`USAGE` 与 `the_skill_*` 三条回归锁全部保持兼容。
- **HTTP API 零破坏**：`yi-agent web` 的路由（`/`、`GET /api/config`、`PUT /api/config`）、JSON 响应结构（含 `groups`、`vars[].source`、`live_apply_version`、`revision`、`snapshot_origin`、`health`）与原 `yi-agent-web/tests/api_test.rs` 14 条测试断言保持一致。
- **门禁**：交付前 `cargo fmt --all` 与 `just ci`（含 `fmt-check`、`lint`、`test`、`build`、`bindings-check`、`msrv-check`、`affected-check`、`audit`）全绿。

---

## 3. 详细设计

### 模块 1：`yi-agent-kanban-runner` CLI `clap` 改造

1. **依赖**：`yi-agent-kanban-runner/Cargo.toml` `[dependencies]` 新增 `clap = { workspace = true }`。
2. **入口预处理（`parse_subcommand`）**：
   - 输入 `args: Vec<String>`。
   - 空参，或首参为 `-h` / `--help` / `help`：返回 `Err(USAGE.to_string())`（调用方按既有路径打印到 stderr 并以 **2** 退出）。
   - 命名空间兼容：在首个非 `--state-dir` / 值 token 位置，若以 `"kanban:"` 开头则剥离该前缀（保留 `VERB_NAMESPACE` 常量与行为）。
   - 构造 `["yi-agent kanban", ...normalized]` 调用 `KanbanCli::try_parse_from`。
   - `clap::Error` 转换：
     - `ErrorKind::DisplayHelp` → `Err(USAGE.to_string())`。
     - 其余解析错误 → `Err(format_clap_error(err))`（确保 `merge-finish` 的非法组合仍包含 `"only meaningful with --recover"` 短语，满足 `cli.rs:2861` 断言）。
   - `run_from_args` 维持退出码契约：解析错退出 **2**、运行时错退出 **1**、成功退出 **0**。
3. **`clap` Derive 定义**：
   - 顶层 `KanbanCli`：
     - `#[command(name = "yi-agent kanban", disable_help_subcommand = true)]`
     - `#[arg(long = "state-dir", global = true)] state_dir: Option<PathBuf>`
     - `#[command(subcommand)] cmd: KanbanVerb`
   - 17 个子命令逐一映射：
     - `Run`：必填 `--runtime-dir <PathBuf>`（保留死字段维持 supervisor 清单兼容）、必填 `--state-dir <PathBuf>`（覆盖全局选项，避免缺省回退）、可选 `--project-root <PathBuf>`（默认 cwd）、可选 `--interval-secs <u64>`（默认 `DEFAULT_INTERVAL_SECS`）。
     - `Add { spec: PathBuf, plan: PathBuf, #[arg(long = "depends-on")] depends_on: Vec<String> }`
     - `AddPrequeued { title: String }`
     - `Promote { card_id: String, spec: PathBuf, plan: PathBuf, #[arg(long)] title: Option<String>, #[arg(long = "depends-on")] depends_on: Vec<String> }`
     - `AddMerge { source: String, #[arg(long)] base: Option<String> }`
     - `List { #[arg(long)] all: bool }`
     - `Done { card_id: String }`
     - `State`：支持 `<card-id> <state>` 或 `--self <state>`（互斥），加可选 `--detail <String>`。
     - `Deps`：`card_id: String`，加 `--add` / `--remove` / `--set`（`num_args = 1..`, `action = ArgAction::Append`）与 `--clear`，四者放入互斥 `ArgGroup`（不传任何 flag 时为只读查看）。
     - `MergeRequest { card_id: String }`、`MergeCancel { card_id: String }`
     - `MergeFinish`：`card_id: String` + 可选 `--recover`、`--attempt <String>`、`--ack-stopped`、`--state <String>`；校验规则：`--attempt`/`--ack-stopped`/`--state` 仅允许与 `--recover` 同用（违者报含 `"only meaningful with --recover"` 的错），`--recover` 必须提供 `--attempt`。
     - `Archive`：`card_id: Option<String>` 与 `--all-terminal` 组成 `ArgGroup(required = true, multiple = false)`。
     - `Purge`：`card_id: Option<String>` 与 `--all-archived` 组成 `ArgGroup(required = true, multiple = false)`。
     - `Workdir`、`On`、`Off`（无额外参数，继承全局 `--state-dir`）。
     - `Manifest`（无参数；若顶层传入了 `--state-dir` 则返回 usage 错误，维持既有契约）。
4. **防漂移回归锁**：
   - 保留 `USAGE` 常量和现有 `the_skill_*` 三条测试。
   - 新增单测 `clap_subcommands_match_usage_verbs`，比对 `KanbanCli::command().get_subcommands()` 名称集合与 `usage_verbs()` 完全一致。
5. **模块结构**：
   - 将解析器结构体与 `parse_subcommand` 保持在 `cli.rs`（或拆为 `cli/parse.rs` 仅当 `cli.rs` 仍过大；本次优先精简 `cli.rs` 内 805 行手写代码为 ~220 行 `clap` derive，并核查 `#[cfg(test)] mod tests` 位于模块顶层、不在任何函数体内）。

### 模块 2：收口 `yi-agent-web` 与去重 `Settings` JSON 投影

1. **`yi-agent-runtime/src/settings.rs` 统一投影**：
   - 在 `impl Settings` 中新增：
     ```rust
     pub fn field_value(&self, key: &str) -> serde_json::Value
     ```
     覆蓋 `FIELDS` 中全部 18 个键（含 `PREVENT_IDLE_SLEEP_KEY`），未知键返回 `Value::Null`。
   - 新增单测 `field_value_covers_every_declared_field`：构造所有字段均 `Some(...)` 的 `Settings`，遍历 `FIELDS` 断言 `settings.field_value(spec.key)` 均不为 `Value::Null`。
   - `yi-agent-app-server/src/settings_rpc.rs` 删除本地 `current_value` 和 `option_to_json`，改调 `current.field_value(spec.key)`。
2. **并入 `yi-agent/src/web/`**：
   - 新建 `yi-agent/src/web/mod.rs`（原 `yi-agent-web/src/lib.rs`）、`yi-agent/src/web/api.rs`（原 `yi-agent-web/src/api.rs`，删除本地 `field_value` match 改调 `current.field_value(spec.key)`，`include_str!("index.html")`）、`yi-agent/src/web/index.html`（原 `yi-agent-web/src/assets/index.html`）。
   - 原 `yi-agent-web/tests/api_test.rs` 14 条测试迁入 `yi-agent/src/web/tests.rs`（在 `web/mod.rs` 以 `#[cfg(test)] mod tests;` 挂载），保持全部断言不变。
   - `yi-agent/src/main.rs` 声明 `mod web;` 并将 `yi_agent_web::serve` 改为 `web::serve`。
   - `yi-agent/Cargo.toml` 移除 `yi-agent-web`，`[dependencies]` 新增 `axum = { workspace = true }`，`[dev-dependencies]` 新增 `tower = { version = "0.5", features = ["util"] }` 与 `http-body-util = "0.1"`。
   - 删除 `yi-agent-rs/crates/yi-agent-web/` 目录；从 `yi-agent-rs/Cargo.toml` 移除 `crates/yi-agent-web` 成员和 `yi-agent-web` workspace 依赖。
   - `yi-agent-rs/scripts/test_test_tiers.sh:18,30` 的 mock crate 名由 `yi-agent-web` 换为 `yi-agent-store`。
   - 更新 `docs/project-management/README.md` 与 `docs/project-management/yi-agent-web.md`（归并记录至 `yi-agent.md` 或标注已并入 `yi-agent/src/web/` 并更新索引表计数）。

### 模块 3：`chrono` 替换手写日期/时间轮子

1. **`yi-agent/Cargo.toml`**：将 `chrono = { workspace = true }` 从 `[dev-dependencies]` 移至 `[dependencies]`。
2. **`yi-agent/src/resume.rs`**：
   - 重写 `format_millis_local(ms: i64) -> String`：
     ```rust
     pub fn format_millis_local(ms: i64) -> String {
         let Some(utc) = chrono::DateTime::from_timestamp_millis(ms) else {
             return format!("{}", ms / 1000);
         };
         utc.with_timezone(&chrono::Local)
             .format("%Y-%m-%d %H:%M")
             .to_string()
     }
     ```
   - 删除该处的 `unsafe { std::mem::zeroed() }` 与 `unsafe { libc::localtime_r(...) }` 以及过时注释。
   - 保留 `yi-agent/Cargo.toml` 的 `libc` 依赖（TUI OSC 11 探测使用 `libc::poll`）。
3. **`yi-agent/src/tracing_init.rs`**：
   - 重写 `chrono_local_timestamp() -> String`：
     ```rust
     fn chrono_local_timestamp() -> String {
         chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string()
     }
     ```
   - 删除 `days_to_ymd` 与测试中的 `days_for` / `days_to_ymd_known_dates`，将 `timestamp_format_matches_expected_pattern` 改为直接校验 `chrono_local_timestamp()` 长度为 15、第 9 位为 `'-'`、其余位均为 ASCII 数字。

### 模块 4：死依赖与重复 `[dev-dependencies]` 清理

| 文件 | 操作 | 依据 |
|---|---|---|
| `yi-agent-rs/Cargo.toml` | 移除 `syntect` | 全仓零引用 |
| `yi-agent/Cargo.toml` | `[dependencies]` 移除 `dirs`、`tokio-util`、`syntect`；`[features]` 移除 `syntax-highlight`；`[dev-dependencies]` 移除 `tar`、`flate2`、`base64`、`chrono`（已升至 `[dependencies]`） | 源码与测试零引用 |
| `yi-agent-runtime/Cargo.toml` | `[dependencies]` 移除 `dirs` | 源码零引用 |
| `yi-agent-tools/Cargo.toml` | `[dependencies]` 移除 `tokio-util`（保留 `clap`） | 源码零引用 |
| `yi-agent-app-server/Cargo.toml` | `[dependencies]` 移除 `tokio-util`（含过时注释）；`[dev-dependencies]` 移除重复的 `sha2`、`base64`、`tempfile` | 源码零引用 / 已在 `[dependencies]` 声明 |
| `yi-agent-subagent/Cargo.toml` | `[dependencies]` 移除 `serde`；`[dev-dependencies]` 移除重复的 `yi-agent-runtime` | 仅用 `serde_json` / 已在 `[dependencies]` 声明 |
| `yi-agent-supervisors/Cargo.toml` | `[dev-dependencies]` 移除重复的 `sha2` | 已在 `[dependencies]` 声明 |
| `yi-agent-power/Cargo.toml` | `[dev-dependencies]` 移除 `tempfile` | 测试零引用 |

---

## 4. 验证计划

1. **模块 1**：`just test-crate yi-agent-kanban-runner` 与 `cargo test --manifest-path yi-agent-rs/Cargo.toml -p yi-agent --test kanban_cli` 全绿；`clap_subcommands_match_usage_verbs` 与 `the_skill_*` 通过。
2. **模块 2**：`just test-crate yi-agent-runtime`、`just test-crate yi-agent-app-server`、`cargo test --manifest-path yi-agent-rs/Cargo.toml -p yi-agent --bin yi-agent web::tests`（14 passed）、`just affected-check`（29 passed）。
3. **模块 3**：`cargo test --manifest-path yi-agent-rs/Cargo.toml -p yi-agent --bin yi-agent resume::tests` 与 `tracing_init::tests` 全绿；`grep -n "localtime_r\|days_to_ymd" yi-agent-rs/crates/yi-agent/src/` 零命中。
4. **模块 4 & 终验**：`cd yi-agent-rs && cargo fmt --all && just ci` 24 道门禁全绿。
