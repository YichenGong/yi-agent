# Crate 边界、手写轮子与死依赖清理实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 完成 `yi-agent-rs` workspace 四项架构清理：统一 `Settings` JSON 投影并收口 `yi-agent-web` 进 `yi-agent/src/web/`、用 `chrono` 替换两处手写时间轮子、用 `clap` 替换 `yi-agent-kanban-runner` 的 805 行手写 CLI 解析器、并清理全仓死依赖与重复 `[dev-dependencies]`。

**Architecture:** 按依赖自底向上分 5 个自包含任务推进：先在 `yi-agent-runtime` 落地单一事实源 `Settings::field_value`，再把 `yi-agent-web` 合并入 `yi-agent/src/web/` 并移除多余 crate；接着在 `yi-agent` 内用 `chrono` 消除 `unsafe libc::localtime_r` 与 `days_to_ymd`；随后给 `yi-agent-kanban-runner` 接入 `clap` derive 替换手写解析层同时锁死 `USAGE` 与退出码契约；最后清理各 crate 的死依赖与重复 `[dev-dependencies]` 并以全量 `just ci` 验收。

**Tech Stack:** Rust workspace、`clap`（workspace）、`chrono`（workspace）、`axum`（workspace）、`serde_json`、`cargo nextest`、`just ci`。

## Global Constraints

- **MSRV 不变**：不引入 workspace 之外的新 crate，不抬高 `rust-version.workspace`。
- **CLI 零破坏**：`yi-agent kanban <verb>` 的退出码（0 成功 / 1 运行时错 / 2 用法错）、`yi-agent kanban: ` stderr 前缀、`list`/`workdir`/`manifest` 纯净 stdout、`kanban:` 动词命名空间前缀、`--state-dir` 全局位置语义、`USAGE` 与 `the_skill_*` 三条回归锁全部保持兼容。
- **HTTP API 零破坏**：`yi-agent web` 的路由（`/`、`GET /api/config`、`PUT /api/config`）、JSON 响应结构（含 `groups`、`vars[].source`、`live_apply_version`、`revision`、`snapshot_origin`、`health`）与原 `yi-agent-web/tests/api_test.rs` 14 条测试断言保持一致。
- **保留边界**：不合并 `yi-agent-kanban-runner` 进 `yi-agent`；不删除 `yi-agent-tools` 的 `clap` 依赖（`yi-agent/src/config.rs:75` 需要 `SandboxMode` 的 `ValueEnum`）。
- **门禁**：每个任务提交前跑对应 L1/L2 测试；收尾在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci`（24 道门禁全绿）。

---

### Task 1: 将 `Settings::field_value` 统一到 `yi-agent-runtime` 并去重 `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs`（`impl Settings` 块末尾与 `#[cfg(test)] mod tests`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_rpc.rs:260-325`

**Interfaces:**
- Produces: `yi_agent_runtime::settings::Settings::field_value(&self, key: &str) -> serde_json::Value`

- [ ] **Step 1: 在 `yi-agent-runtime/src/settings.rs` 编写失败测试**

在 `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs` 的 `#[cfg(test)] mod tests` 末尾追加：

```rust
#[test]
fn field_value_covers_every_declared_field() {
    let mut s = Settings::default();
    s.agent.max_turns = Some(42);
    s.agent.max_direct_children = Some(4);
    s.agent.max_resident_subagents = Some(2);
    s.agent.system_prompt = Some("custom".to_string());
    s.agent.skills_catalog_budget = Some(8192);
    s.power.prevent_idle_sleep = Some("always".to_string());
    s.power.idle_grace_minutes = Some(5);
    s.power.remote_touch_minutes = Some(10);
    s.compact.ratio = Some(0.8);
    s.compact.user_budget_tokens = Some(1000);
    s.compact.tool_budget_tokens = Some(2000);
    s.startup.sandbox = Some("read-only".to_string());
    s.tui.notifications = Some("on".to_string());
    s.tui.notification_method = Some("osc9".to_string());
    s.tui.notification_condition = Some("always".to_string());
    s.tui.terminal_title = Some("on".to_string());
    s.vision.max_history_images = Some(6);
    s.vision.max_image_dimension = Some(1024);

    for spec in FIELDS {
        assert!(
            !s.field_value(spec.key).is_null(),
            "Settings::field_value returned null for populated key {}",
            spec.key
        );
    }
    assert!(s.field_value("unknown.key").is_null());
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-runtime --lib field_value_covers_every_declared_field`
Expected: FAIL with `no method named 'field_value' found for struct 'Settings'`

- [ ] **Step 3: 在 `yi-agent-runtime/src/settings.rs` 实现 `Settings::field_value`**

在 `impl Settings` 中新增：

```rust
    /// 按 `FIELDS` 中的点分键名投影当前字段为 JSON 值；未设置或未知键返回 `Value::Null`。
    pub fn field_value(&self, key: &str) -> serde_json::Value {
        fn opt<T: Into<serde_json::Value>>(v: Option<T>) -> serde_json::Value {
            v.map(Into::into).unwrap_or(serde_json::Value::Null)
        }
        match key {
            "agent.max_turns" => opt(self.agent.max_turns),
            "agent.max_direct_children" => opt(self.agent.max_direct_children),
            "agent.max_resident_subagents" => opt(self.agent.max_resident_subagents),
            "agent.system_prompt" => opt(self.agent.system_prompt.as_deref()),
            "agent.skills_catalog_budget" => opt(self.agent.skills_catalog_budget),
            PREVENT_IDLE_SLEEP_KEY => opt(self.power.prevent_idle_sleep.as_deref()),
            "power.idle_grace_minutes" => opt(self.power.idle_grace_minutes),
            "power.remote_touch_minutes" => opt(self.power.remote_touch_minutes),
            "compact.ratio" => opt(self.compact.ratio),
            "compact.user_budget_tokens" => opt(self.compact.user_budget_tokens),
            "compact.tool_budget_tokens" => opt(self.compact.tool_budget_tokens),
            "startup.sandbox" => opt(self.startup.sandbox.as_deref()),
            "tui.notifications" => opt(self.tui.notifications.as_deref()),
            "tui.notification_method" => opt(self.tui.notification_method.as_deref()),
            "tui.notification_condition" => opt(self.tui.notification_condition.as_deref()),
            "tui.terminal_title" => opt(self.tui.terminal_title.as_deref()),
            "vision.max_history_images" => opt(self.vision.max_history_images),
            "vision.max_image_dimension" => opt(self.vision.max_image_dimension),
            _ => serde_json::Value::Null,
        }
    }
```

- [ ] **Step 4: 在 `yi-agent-app-server/src/settings_rpc.rs` 移除重复的 `current_value` 与 `option_to_json`**

将 `settings_rpc.rs` 中调用 `current_value(&current, spec)` 处改为 `current.field_value(spec.key)`，并删除本地 `fn current_value` 和 `fn option_to_json`。

- [ ] **Step 5: 运行测试验证**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-runtime && cargo test --all-features -p yi-agent-app-server --lib settings_rpc
```
Expected: PASS

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-runtime/src/settings.rs yi-agent-rs/crates/yi-agent-app-server/src/settings_rpc.rs
git commit -m "refactor(runtime): centralize Settings::field_value projection"
```

---

### Task 2: 收口 `yi-agent-web` 进 `yi-agent/src/web/` 并清理 workspace 成员与文档

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/web/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent/src/web/api.rs`
- Create: `yi-agent-rs/crates/yi-agent/src/web/index.html`
- Create: `yi-agent-rs/crates/yi-agent/src/web/tests.rs`
- Delete: `yi-agent-rs/crates/yi-agent-web/`（整目录）
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`（声明 `mod web;`、替换 `yi_agent_web::serve` 为 `web::serve`）
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml`
- Modify: `yi-agent-rs/Cargo.toml`
- Modify: `yi-agent-rs/scripts/test_test_tiers.sh:18,30`
- Modify: `docs/project-management/README.md`、`docs/project-management/yi-agent-web.md`

**Interfaces:**
- Consumes: `yi_agent_runtime::settings::Settings::field_value(&self, key: &str) -> serde_json::Value`（来自 Task 1）
- Produces: `crate::web::serve(host: &str, port: u16, settings_path: PathBuf) -> anyhow::Result<()>` 与 `crate::web::router(settings_path: PathBuf) -> axum::Router`

- [ ] **Step 1: 迁移 `yi-agent-web` 源码与静态页面到 `yi-agent/src/web/`**

1. 复制 `yi-agent-web/src/assets/index.html` → `yi-agent/src/web/index.html`。
2. 创建 `yi-agent/src/web/mod.rs`，内容为原 `yi-agent-web/src/lib.rs` 并在末尾加：
   ```rust
   #[cfg(test)]
   mod tests;
   ```
3. 创建 `yi-agent/src/web/api.rs`，内容为原 `yi-agent-web/src/api.rs`，做两处调整：
   - `include_str!("assets/index.html")` → `include_str!("index.html")`；
   - 删除本地 `field_value` 与 `option_to_json`，把 `let value = field_value(&current, spec);` 改为 `let value = current.field_value(spec.key);`。
4. 创建 `yi-agent/src/web/tests.rs`，内容为原 `yi-agent-web/tests/api_test.rs`，将 `yi_agent_web::router` 改为 `super::router`（以及 `yi_agent_web::` → `super::`）。

- [ ] **Step 2: 切换 `yi-agent` 主入口与 `Cargo.toml`，移除 `yi-agent-web` crate**

1. 在 `yi-agent-rs/crates/yi-agent/src/main.rs` 顶部模块列表加 `mod web;`，并将 `yi_agent_web::serve(...)` 改为 `web::serve(...)`。
2. 在 `yi-agent-rs/crates/yi-agent/Cargo.toml`：
   - `[dependencies]` 移除 `yi-agent-web = { workspace = true }`，新增 `axum = { workspace = true }`；
   - `[dev-dependencies]` 新增：
     ```toml
     tower = { version = "0.5", features = ["util"] }
     http-body-util = "0.1"
     ```
3. 删除 `yi-agent-rs/crates/yi-agent-web/` 目录。
4. 在 `yi-agent-rs/Cargo.toml`：
   - `workspace.members` 移除 `"crates/yi-agent-web"`；
   - `workspace.dependencies` 移除 `yi-agent-web = { path = "crates/yi-agent-web" }`。
5. 在 `yi-agent-rs/scripts/test_test_tiers.sh` 第 18、30 行将 mock 名称 `yi-agent-web` 换为 `yi-agent-store`。
6. 更新 `docs/project-management/yi-agent-web.md`（标注已于 2026-12-13 并入 `yi-agent/src/web/`，更新验证命令为 `cargo test -p yi-agent --bin yi-agent web::tests`）并在 `docs/project-management/README.md` 同步索引表说明。

- [ ] **Step 3: 运行测试验证 14 条 Web 测试与 `affected-check`**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent --bin yi-agent web::tests && just affected-check
```
Expected: `web::tests` 14 passed, 0 failed；`affected-check` 29 passed。

- [ ] **Step 4: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add -A yi-agent-rs/Cargo.toml yi-agent-rs/Cargo.lock yi-agent-rs/crates/yi-agent yi-agent-rs/crates/yi-agent-web yi-agent-rs/scripts/test_test_tiers.sh docs/project-management/README.md docs/project-management/yi-agent-web.md
git commit -m "refactor(web): fold yi-agent-web into yi-agent::web and reuse Settings::field_value"
```

---

### Task 3: 用 `chrono` 替换 `yi-agent` 的两处手写日期/时间轮子

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent/src/resume.rs:85-107`
- Modify: `yi-agent-rs/crates/yi-agent/src/tracing_init.rs:82-160`

**Interfaces:**
- Preserves: `pub fn format_millis_local(ms: i64) -> String`（`resume.rs`）
- Preserves: `fn chrono_local_timestamp() -> String`（`tracing_init.rs`）

- [ ] **Step 1: 在 `yi-agent/Cargo.toml` 提升 `chrono` 到 `[dependencies]`**

在 `yi-agent-rs/crates/yi-agent/Cargo.toml` 中：
- `[dependencies]` 新增 `chrono = { workspace = true }`；
- `[dev-dependencies]` 删除重复的 `chrono = { workspace = true }`（以及其上方仅解释 dev-dep 历史的注释，若无其它 dev-dep 依赖该注释）。

- [ ] **Step 2: 替换 `yi-agent/src/resume.rs` 的 `format_millis_local`**

将 `yi-agent-rs/crates/yi-agent/src/resume.rs:85-106` 替换为：

```rust
/// `updated_at` 是 Unix 毫秒，按本地时区渲染为 `YYYY-MM-DD HH:MM`。
pub fn format_millis_local(ms: i64) -> String {
    let Some(utc) = chrono::DateTime::from_timestamp_millis(ms) else {
        return format!("{}", ms / 1000);
    };
    utc.with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}
```

- [ ] **Step 3: 替换 `yi-agent/src/tracing_init.rs` 的 `chrono_local_timestamp` 并更新单测**

1. 将 `yi-agent-rs/crates/yi-agent/src/tracing_init.rs:82-116` 替换为：
   ```rust
   /// 生成 UTC 时间戳字符串 `YYYYMMDD-HHMMSS`（用于日志文件名排序）。
   fn chrono_local_timestamp() -> String {
       chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string()
   }
   ```
2. 删除 `days_to_ymd` 及测试中的 `days_for`、`days_to_ymd_known_dates`，将 `timestamp_format_matches_expected_pattern` 改为：
   ```rust
   #[test]
   fn timestamp_format_matches_expected_pattern() {
       let ts = chrono_local_timestamp();
       let bytes = ts.as_bytes();
       assert_eq!(bytes.len(), 15, "unexpected timestamp: {ts}");
       assert_eq!(bytes[8], b'-', "unexpected timestamp: {ts}");
       for (i, &b) in bytes.iter().enumerate() {
           if i != 8 {
               assert!(b.is_ascii_digit(), "non-digit at {i} in {ts}");
           }
       }
   }
   ```

- [ ] **Step 4: 运行测试并核实零残留**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent --bin yi-agent resume::tests && cargo test --all-features -p yi-agent --bin yi-agent tracing_init::tests && ! rg -n "localtime_r|days_to_ymd" crates/yi-agent/src/
```
Expected: 两组测试全部 PASS，且 `rg` 返回无匹配。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/Cargo.toml yi-agent-rs/crates/yi-agent/src/resume.rs yi-agent-rs/crates/yi-agent/src/tracing_init.rs
git commit -m "refactor(cli): replace hand-rolled date/time formatting with chrono"
```

---

### Task 4: 用 `clap` derive 替换 `yi-agent-kanban-runner` 的手写 CLI 解析器

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`（`:170-835` 解析器层 + `#[cfg(test)] mod tests` 结构核查与新增防漂移测试）

**Interfaces:**
- Preserves: `pub fn run_from_args(args: Vec<String>) -> i32`
- Preserves: `fn parse_subcommand<I: IntoIterator<Item = String>>(args: I) -> Result<Subcommand, String>`（供内部 84 条单测继续直接调用）

- [ ] **Step 1: 添加 `clap = { workspace = true }` 并先写防漂移失败测试**

1. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml` 的 `[dependencies]` 新增 `clap = { workspace = true }`。
2. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs` 的 `mod tests` 中先新增测试（使用 `use clap::CommandFactory;`）：
   ```rust
   #[test]
   fn clap_subcommands_match_usage_verbs() {
       let mut clap_verbs: Vec<String> = KanbanCli::command()
           .get_subcommands()
           .map(|c| c.get_name().to_string())
           .collect();
       clap_verbs.sort();
       let mut usage: Vec<String> = usage_verbs();
       usage.sort();
       assert_eq!(clap_verbs, usage, "KanbanCli subcommands drifted from USAGE");
   }
   ```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib clap_subcommands_match_usage_verbs`
Expected: FAIL with `cannot find type 'KanbanCli'`

- [ ] **Step 3: 用 `clap` derive 替换 `cli.rs` 中的手写解析器**

保留 `Subcommand`、`DepsOp`、`RecoverArgs`、`Args`、`USAGE`、`VERB_NAMESPACE` 与全部 `command_*` / `run_daemon` 实现不动；替换 `parse_subcommand` 及其 805 行手写辅助函数为：

1. **预处理函数 `normalize_args(raw: Vec<String>) -> Result<Vec<String>, String>`**：
   - 若 `raw.is_empty()` 或 `matches!(raw[0].as_str(), "-h" | "--help" | "help")` → `return Err(USAGE.to_string())`。
   - 扫描首个非 `--state-dir` / 值（含 `--state-dir=...`）的位置，若该 token 以 `VERB_NAMESPACE`（`"kanban:"`）开头，剥离前缀。
   - 在头部插入 `"yi-agent kanban".to_string()` 返回给 `KanbanCli::try_parse_from`。
2. **`#[derive(clap::Parser)] struct KanbanCli`**：
   - `#[command(name = "yi-agent kanban", disable_help_subcommand = true)]`
   - `#[arg(long = "state-dir", global = true)] state_dir: Option<PathBuf>`
   - `#[command(subcommand)] cmd: KanbanVerb`
3. **`#[derive(clap::Subcommand)] enum KanbanVerb`**：按 spec §3 模块 1 精确定义 17 个子命令（`Run`、`Add`、`AddPrequeued`、`Promote`、`AddMerge`、`MergeRequest`、`MergeFinish`、`MergeCancel`、`Done`、`State`、`Deps`、`Archive`、`Purge`、`List`、`On`、`Off`、`Workdir`、`Manifest`）。
   - `Run` 定义独立必填 `#[arg(long = "runtime-dir")] runtime_dir: PathBuf`、`#[arg(long = "state-dir")] state_dir: PathBuf`、`#[arg(long = "project-root")] project_root: Option<PathBuf>`、`#[arg(long = "interval-secs")] interval_secs: Option<u64>`（`run` 专用，不回退 `default_state_dir()`）。
   - `Manifest` 若检测到顶层 `cli.state_dir.is_some()`，返回 `Err("manifest takes no arguments".to_string())`。
   - `State` 校验 `self_flag` 与 `card_id` 互斥：传 `--self` 时位置参数只有 1 个 `<state>`；否则必须有 `<card-id>` 和 `<state>` 2 个位置参数。
   - `Deps` 使用 `#[command(group(ArgGroup::new("deps_op").args(["add", "remove", "set", "clear"]).multiple(false)))]`，其中 `add` / `remove` / `set` 为 `#[arg(long, num_args = 1.., action = clap::ArgAction::Append)]`（按 clap 扁平化后映射为 `DepsOp::{Add,Remove,Set}`），`clear` 为 `#[arg(long)]`，均未传则映射为 `DepsOp::Show`。
   - `MergeFinish` 后置校验：
     ```rust
     if !recover && (attempt.is_some() || ack_stopped || state.is_some()) {
         return Err(
             "--attempt, --ack-stopped, and --state are only meaningful with --recover".to_string(),
         );
     }
     if recover {
         let attempt = attempt.ok_or_else(|| "merge-finish --recover requires --attempt <action-id>".to_string())?;
         // 构造 RecoverArgs
     }
     ```
   - `Archive` / `Purge` 用 `ArgGroup(required = true, multiple = false)` 互斥 `<card-id>` 与 `--all-terminal` / `--all-archived`。
4. **错误映射**：
   - `clap::error::ErrorKind::DisplayHelp` → `Err(USAGE.to_string())`；
   - 其它 `clap::Error` → `Err(err.to_string())`。
5. **结构核查**：确认 `#[cfg(test)] mod tests` 位于模块顶层（不在 `fn run_daemon` 函数体内），并删除不再使用的手写 `parse_*` 辅助函数。

- [ ] **Step 4: 运行全量看板单测与 CLI 集成测试**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-kanban-runner && cargo test --all-features -p yi-agent --test kanban_cli
```
Expected: `yi-agent-kanban-runner` 全部单测（含 `clap_subcommands_match_usage_verbs` 与 `the_skill_*`）与 `kanban_cli` 集成测试全部 PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs yi-agent-rs/Cargo.lock
git commit -m "refactor(kanban-runner): replace hand-rolled CLI parser with clap derive"
```

---

### Task 5: 清理全仓死依赖与重复 `[dev-dependencies]` + 全量 `just ci` 收尾

**Files:**
- Modify: `yi-agent-rs/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-tools/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-power/Cargo.toml`

**Interfaces:** 无对外接口变更。

- [ ] **Step 1: 按清单清理各 `Cargo.toml`**

逐文件删除以下死依赖与重复 `[dev-dependencies]`（注意保留 `yi-agent-tools/Cargo.toml` 中的 `clap`）：

1. `yi-agent-rs/Cargo.toml`：从 `[workspace.dependencies]` 删除 `syntect`。
2. `yi-agent-rs/crates/yi-agent/Cargo.toml`：
   - `[dependencies]` 删除 `dirs = "5"`、`tokio-util = ...`、`syntect = { workspace = true, optional = true }`；
   - `[features]` 删除 `syntax-highlight = ["dep:syntect"]`（若 `[features]` 仅剩 `default = []` 可一并移除整个空段）；
   - `[dev-dependencies]` 删除 `tar = "0.4"`、`flate2 = "1"`、`base64 = "0.22"`（同步清理仅说明这三个测试依赖的过期注释）。
3. `yi-agent-rs/crates/yi-agent-runtime/Cargo.toml`：`[dependencies]` 删除 `dirs = "5"`。
4. `yi-agent-rs/crates/yi-agent-tools/Cargo.toml`：`[dependencies]` 删除 `tokio-util`。
5. `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`：
   - `[dependencies]` 删除 `tokio-util` 及上方过时注释；
   - `[dev-dependencies]` 删除重复的 `sha2`、`base64`、`tempfile`。
6. `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`：
   - `[dependencies]` 删除 `serde`；
   - `[dev-dependencies]` 删除重复的 `yi-agent-runtime`。
7. `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`：`[dev-dependencies]` 删除重复的 `sha2`。
8. `yi-agent-rs/crates/yi-agent-power/Cargo.toml`：`[dev-dependencies]` 删除 `tempfile`。

- [ ] **Step 2: 快速编译检查（L0）**

Run:
```bash
cd yi-agent-rs && just check-fast
```
Expected: `cargo check --workspace --all-targets --all-features` 零错误、零警告。

- [ ] **Step 3: 格式化并提交依赖清理**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/Cargo.toml yi-agent-rs/Cargo.lock \
  yi-agent-rs/crates/yi-agent/Cargo.toml \
  yi-agent-rs/crates/yi-agent-runtime/Cargo.toml \
  yi-agent-rs/crates/yi-agent-tools/Cargo.toml \
  yi-agent-rs/crates/yi-agent-app-server/Cargo.toml \
  yi-agent-rs/crates/yi-agent-subagent/Cargo.toml \
  yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml \
  yi-agent-rs/crates/yi-agent-power/Cargo.toml
git commit -m "chore(deps): remove dead dependencies and duplicate dev-dependencies"
```

- [ ] **Step 4: 运行完整 `just ci`（24 道门禁）验收**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: 全部 24 道门禁（`fmt-check`、`lint`、`test`、`build`、`bindings-check`、`secret-check`、`msrv-check`、`affected-check`、`audit` 等）全部 PASS，exit 0。
