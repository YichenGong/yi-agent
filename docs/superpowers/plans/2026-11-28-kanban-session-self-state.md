# 卡片会话自主切换看板状态（`awaiting_merge` 等）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让看板卡片会话在 worktree 内能够可靠调用 `superpowers-kanban state` 自主切换 `awaiting_merge` / `needs_you` / `failed` / `done` 等状态，消除 `unknown card` 失败并强化提示词与 skill 约束。

**Architecture:** `BoardService` 在派发 `Launch` 与 `ResumeAppend` 时同步注入 `SUPERPOWERS_KANBAN_CARD` 与 `SUPERPOWERS_KANBAN_STATE_DIR`；`superpowers-kanban` CLI 的 `default_state_dir()` 优先识别受管绑定，其次识别 `SUPERPOWERS_KANBAN_STATE_DIR`，再回退 cwd；`tick.rs` 的 `engagement_objective_in` 同时给出 `--self` 写法和经 `shell_quote` 转义的显式 `<card-id> --state-dir <state_dir>` 兜底命令，并同步更新仓库内的 `SKILL.md`。

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-kanban-core`), Markdown (`yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md`), `cargo nextest`, `just ci`.

## Global Constraints

- 所有代码改动都在当前 worktree 分支完成，绝不在 `main` 上直接改代码。
- 看板 daemon 绝不自动猜测 `awaiting_merge`；状态变更全部由会话模型或用户显式触发。
- 不修改 `managed::RESERVED_ENV`（仍只有 `YI_AGENT_HOME`、`YI_AGENT_PLUGIN_INSTANCE`、`YI_AGENT_PLUGIN_BINDING`），也不修改宿主 `ServeLauncher` 协议。
- `engagement_objective` 必须保留既有硬约束：`Work only in this worktree`、`Prefer parallelism` 及其例外（`developed by subagents independently`、`dependency or shared mutable state`）、`Never merge yourself`、`BLOCKED`。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just test-crate yi-agent-kanban-runner`，最终收尾跑 `just ci`。

---

### Task 1: CLI `default_state_dir` 支持 `SUPERPOWERS_KANBAN_STATE_DIR`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs:70-103`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs`（`#[cfg(test)] mod tests`）

**Interfaces:**
- Consumes: `yi_agent_kanban_runner::managed::context_from_env`
- Produces: `fn resolve_default_state_dir(lookup: impl Fn(&str) -> Option<String>, cwd: impl FnOnce() -> Result<PathBuf, String>) -> Result<PathBuf, String>` 与 `default_state_dir() -> Result<PathBuf, String>`，使 `SUPERPOWERS_KANBAN_STATE_DIR` 在无受管绑定且未传 `--state-dir` 时生效。

- [ ] **Step 1: 写失败测试，覆盖优先级与 worktree 下的 `state --self awaiting_merge`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs` 的 `#[cfg(test)] mod tests` 末尾追加以下测试：

```rust
    #[test]
    fn default_state_dir_uses_superpowers_kanban_state_dir_over_cwd() {
        let dir = resolve_default_state_dir(
            |name| match name {
                "SUPERPOWERS_KANBAN_STATE_DIR" => Some("/repo/.yi-agent/superpowers-kanban".into()),
                _ => None,
            },
            || Ok(PathBuf::from("/repo/.worktrees/kanban/card-1")),
        )
        .unwrap();
        assert_eq!(dir, PathBuf::from("/repo/.yi-agent/superpowers-kanban"));
    }

    #[test]
    fn default_state_dir_ignores_empty_superpowers_kanban_state_dir() {
        let dir = resolve_default_state_dir(
            |name| match name {
                "SUPERPOWERS_KANBAN_STATE_DIR" => Some(String::new()),
                _ => None,
            },
            || Ok(PathBuf::from("/repo")),
        )
        .unwrap();
        assert_eq!(dir, PathBuf::from("/repo/.yi-agent/superpowers-kanban"));
    }

    #[test]
    fn default_state_dir_prefers_managed_binding_over_state_dir_env() {
        let dir = resolve_default_state_dir(
            |name| match name {
                "YI_AGENT_HOME" => Some("/home/.yi-agent".into()),
                "YI_AGENT_PLUGIN_INSTANCE" => Some("inst-1".into()),
                "YI_AGENT_PLUGIN_BINDING" => Some("/bound-repo:1:1:Write".into()),
                "SUPERPOWERS_KANBAN_STATE_DIR" => Some("/other/.yi-agent/superpowers-kanban".into()),
                _ => None,
            },
            || Ok(PathBuf::from("/cwd")),
        )
        .unwrap();
        assert_eq!(
            dir,
            PathBuf::from("/bound-repo/.yi-agent/superpowers-kanban")
        );
    }

    #[test]
    fn cli_state_dir_flag_overrides_superpowers_kanban_state_dir_env() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::set(
            "SUPERPOWERS_KANBAN_STATE_DIR",
            "/env/.yi-agent/superpowers-kanban",
        );
        let parsed = parse(&[
            "state",
            "--self",
            "awaiting_merge",
            "--state-dir",
            "/flag/.yi-agent/superpowers-kanban",
        ])
        .unwrap();
        match parsed {
            Subcommand::State { state_dir, .. } => {
                assert_eq!(
                    state_dir,
                    PathBuf::from("/flag/.yi-agent/superpowers-kanban")
                );
            }
            other => panic!("expected State, got {other:?}"),
        }
    }

    #[test]
    fn state_self_from_worktree_updates_main_board_via_state_dir_env() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let main_state_dir = dir.path().join("repo/.yi-agent/superpowers-kanban");
        std::fs::create_dir_all(&main_state_dir).unwrap();
        let worktree = dir.path().join("repo/.worktrees/kanban/card-1");
        std::fs::create_dir_all(&worktree).unwrap();

        yi_agent_kanban_runner::persist::with_board(&main_state_dir, |board| {
            let id = yi_agent_kanban_core::card::CardId::new("card-1");
            board.enqueue(
                id.clone(),
                PathBuf::from("spec.md"),
                PathBuf::from("plan.md"),
                chrono::Local::now(),
            );
            board
                .transition(&id, yi_agent_kanban_core::card::CardState::Running)
                .map_err(|e| e.to_string())?;
            Ok(())
        })
        .unwrap();

        let _card = EnvGuard::set("SUPERPOWERS_KANBAN_CARD", "card-1");
        let _state_env = EnvGuard::set(
            "SUPERPOWERS_KANBAN_STATE_DIR",
            main_state_dir.to_str().unwrap(),
        );
        let parsed = parse(&["state", "--self", "awaiting_merge"]).unwrap();
        let (resolved_state_dir, card_id, state, detail) = match parsed {
            Subcommand::State {
                state_dir,
                card_id,
                state,
                detail,
            } => (state_dir, card_id, state, detail),
            other => panic!("expected State, got {other:?}"),
        };
        assert_eq!(resolved_state_dir, main_state_dir);
        let out = command_state(
            &resolved_state_dir,
            card_id.as_deref(),
            &state,
            detail.as_deref(),
        )
        .unwrap();
        assert_eq!(out, "card-1 -> awaiting_merge");

        let board = yi_agent_kanban_runner::persist::load_board(&main_state_dir).unwrap();
        assert_eq!(
            board
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::AwaitingMerge
        );
    }
```

（注意：先检查 `main.rs` 的测试模块里是否已有 `EnvGuard` 辅助结构体；若名称不同，沿用已有辅助或在该测试块内定义最小 RAII `EnvGuard`。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(default_state_dir_uses_superpowers_kanban_state_dir_over_cwd)'`
Expected: FAIL（`resolve_default_state_dir` 未定义）。

- [ ] **Step 3: 实现 `resolve_default_state_dir` 并接入 `default_state_dir`**

修改 `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs` 中的 `default_state_dir()`：

```rust
const STATE_DIR_ENV: &str = "SUPERPOWERS_KANBAN_STATE_DIR";

fn resolve_default_state_dir(
    lookup: impl Fn(&str) -> Option<String>,
    cwd: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    match yi_agent_kanban_runner::managed::context_from_env(&lookup) {
        Ok(Some(context)) => {
            return Ok(context
                .binding
                .project
                .join(".yi-agent")
                .join("superpowers-kanban"));
        }
        Ok(None) => {}
        Err(error) => return Err(error.to_string()),
    }
    if let Some(dir) = lookup(STATE_DIR_ENV).filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(cwd()?.join(".yi-agent").join("superpowers-kanban"))
}

fn default_state_dir() -> Result<PathBuf, String> {
    resolve_default_state_dir(
        |name| std::env::var(name).ok(),
        || {
            std::env::current_dir()
                .map_err(|error| format!("could not read the current directory: {error}"))
        },
    )
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(default_state_dir_) | test(cli_state_dir_flag_overrides) | test(state_self_from_worktree_updates_main_board)'`
Expected: PASS（5 tests passed）。

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs
git commit -m "fix(kanban): resolve state dir from SUPERPOWERS_KANBAN_STATE_DIR"
```

---

### Task 2: 强化首轮提示词 `engagement_objective_in`（显式状态切换 + `--state-dir` 兜底）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:10-44, 171-235`

**Interfaces:**
- Consumes: `tick::shell_quote`
- Produces:
  - `pub fn engagement_objective_in(card: &yi_agent_kanban_core::card::Card, state_dir: &Path) -> String`
  - `pub fn engagement_objective_for_paths_in(plan_path: &str, spec_path: &str, card_id: &str, state_dir: &Path) -> String`
  - 保留 `engagement_objective(card)`、`engagement_objective_for_paths(plan_path, spec_path)`、`objective_for(card)` 向后兼容。

- [ ] **Step 1: 写失败测试，锁定新的状态切换提示词契约与引号转义**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs` 的 `mod tests` 中添加：

```rust
    #[test]
    fn engagement_objective_in_includes_explicit_state_dir_fallback_and_awaiting_merge_rule() {
        let board = board_with(&["card-1"]);
        let card = board.get(&CardId::new("card-1")).unwrap().clone();
        let objective = engagement_objective_in(&card, Path::new("/repo with space/.yi-agent/superpowers-kanban"));

        assert!(objective.contains("Never merge yourself"), "{objective}");
        assert!(objective.contains("BLOCKED"), "{objective}");
        assert!(objective.contains("Prefer parallelism"), "{objective}");
        assert!(objective.contains("SUPERPOWERS_KANBAN_CARD"), "{objective}");
        assert!(objective.contains("SUPERPOWERS_KANBAN_STATE_DIR"), "{objective}");
        assert!(
            objective.contains("superpowers-kanban state --self awaiting_merge"),
            "{objective}"
        );
        assert!(
            objective.contains("superpowers-kanban state 'card-1' <state> --state-dir '/repo with space/.yi-agent/superpowers-kanban'"),
            "{objective}"
        );
        assert!(objective.contains("needs_you"), "{objective}");
        assert!(objective.contains("failed"), "{objective}");
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(engagement_objective_in_includes_explicit_state_dir_fallback)'`
Expected: FAIL（`engagement_objective_in` 未定义）。

- [ ] **Step 3: 实现 `engagement_objective_in` 与 `engagement_objective_for_paths_in`，并同步更新 `the_engagement_objective_is_verbatim`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs` 中更新：

```rust
pub fn engagement_objective(card: &yi_agent_kanban_core::card::Card) -> String {
    engagement_objective_for_paths(
        &card.plan_path.display().to_string(),
        &card.spec_path.display().to_string(),
    )
}

pub fn engagement_objective_in(
    card: &yi_agent_kanban_core::card::Card,
    state_dir: &Path,
) -> String {
    engagement_objective_for_paths_in(
        &card.plan_path.display().to_string(),
        &card.spec_path.display().to_string(),
        &card.id.0,
        state_dir,
    )
}

pub fn engagement_objective_for_paths(plan_path: &str, spec_path: &str) -> String {
    engagement_objective_for_paths_in(plan_path, spec_path, "", Path::new(""))
}

pub fn engagement_objective_for_paths_in(
    plan_path: &str,
    spec_path: &str,
    card_id: &str,
    state_dir: &Path,
) -> String {
    let fallback = if !card_id.is_empty() && !state_dir.as_os_str().is_empty() {
        let quoted_card = shell_quote(card_id);
        let quoted_state = shell_quote(&state_dir.display().to_string());
        format!(
            " If those env vars are missing (for example after a session restore), run \
             `superpowers-kanban state {quoted_card} <state> --state-dir {quoted_state}`."
        )
    } else {
        String::new()
    };
    format!(
        "Implement the plan at {plan_path} following its spec at {spec_path}. \
         Work only in this worktree. Use superpowers:subagent-driven-development \
         (or superpowers:executing-plans) to execute it, then \
         superpowers:finishing-a-development-branch to present the integration \
         options to the user. Prefer parallelism: when tasks can be developed by \
         subagents independently, dispatch them in parallel unless a real \
         dependency or shared mutable state forces serial order. \
         Never merge yourself. If you are blocked, report BLOCKED.\n\n\
         You own this card's kanban state. The board cannot detect `awaiting_merge` \
         or any other state on its own, and never guesses it. Before ending your \
         turn, you MUST update the card state via CLI: run \
         `superpowers-kanban state --self <state>` (the plugin injects \
         SUPERPOWERS_KANBAN_CARD and SUPERPOWERS_KANBAN_STATE_DIR into your shell).{fallback} \
         Specifically: run `superpowers-kanban state --self awaiting_merge` as soon \
         as the plan implementation and verification are complete and ready for \
         review/merge; run `superpowers-kanban state --self needs_you --detail '<reason>'` \
         when you are waiting on a user decision or intervention; run \
         `superpowers-kanban state --self failed --detail '<reason>'` when an \
         environment blocker prevents progress; and only use `done` once the branch \
         is actually merged (do not write `done` in this implementation turn)."
    )
}
```

同步更新 `tick.rs` 中 `the_engagement_objective_is_verbatim` 的期望字符串，使其与 `engagement_objective(&card)`（空 `fallback`）逐字对齐。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(tick::tests)'`
Expected: PASS（`tick::tests` 全部通过）。

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs
git commit -m "feat(kanban): require explicit awaiting_merge state update with state-dir fallback in launch objective"
```

---

### Task 3: `BoardService` 注入 `SUPERPOWERS_KANBAN_STATE_DIR` 并使用 `engagement_objective_in`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:820-860, 1530-1555, 1630-1655`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`

**Interfaces:**
- Consumes: `crate::tick::engagement_objective_in`, `crate::tick::engagement_objective_for_paths_in`
- Produces: `BoardService::session_env(&self, card_id: &str) -> Vec<(String, String)>`，所有由 `BoardService` 产出的 `DriverAction::Launch` 与 `DriverAction::ResumeAppend` 的 `env` 均包含 `SUPERPOWERS_KANBAN_CARD` 与 `SUPERPOWERS_KANBAN_STATE_DIR`。

- [ ] **Step 1: 写失败测试，验证 `Launch` 与 `ResumeAppend` 的 `env` 与 `objective`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` 的测试模块中添加：

```rust
    #[test]
    fn launch_action_injects_state_dir_env_and_fallback_in_objective() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        let expected_state_dir = service.state_dir.to_string_lossy().into_owned();

        let action = service
            .driver_step(
                &[],
                &[],
                &[],
                DriverCapabilities::all(),
                None,
                1,
                0,
                chrono::Local::now(),
            )
            .unwrap()
            .expect("should launch queued card");

        match action {
            DriverAction::Launch {
                card_id,
                objective,
                env,
                ..
            } => {
                assert!(
                    env.contains(&("SUPERPOWERS_KANBAN_CARD".to_string(), card_id.clone())),
                    "{env:?}"
                );
                assert!(
                    env.contains(&(
                        "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
                        expected_state_dir.clone()
                    )),
                    "{env:?}"
                );
                assert!(
                    objective.contains(&format!("--state-dir '{expected_state_dir}'")),
                    "{objective}"
                );
                assert!(
                    crate::managed::rejected_env(
                        env.iter().map(|(k, v)| (k.as_str(), v.as_str()))
                    )
                    .is_empty()
                );
            }
            other => panic!("expected Launch, got {other:?}"),
        }
    }
```

（注意：根据 `service.rs` 中实际测试夹具 `driver_step` 的签名对齐参数列表——先读 `service.rs` 中现有 `driver_step` 测试写法再落盘。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(launch_action_injects_state_dir_env_and_fallback_in_objective)'`
Expected: FAIL（`env` 中缺少 `SUPERPOWERS_KANBAN_STATE_DIR`）。

- [ ] **Step 3: 实现 `session_env` 并替换三处 `env` 构造与 `engagement_objective_in` 调用**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` 中：
1. 添加辅助方法：
```rust
    fn session_env(&self, card_id: &str) -> Vec<(String, String)> {
        vec![
            ("SUPERPOWERS_KANBAN_CARD".to_string(), card_id.to_string()),
            (
                "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
                self.state_dir.to_string_lossy().into_owned(),
            ),
        ]
    }
```
2. `driver_step` 中实现卡分支改为：
```rust
                    card.map(|card| crate::tick::engagement_objective_in(card, &self.state_dir))
                        .unwrap_or_else(|| {
                            crate::tick::engagement_objective_for_paths_in(
                                "",
                                "",
                                &claim.card_id,
                                &self.state_dir,
                            )
                        })
```
并将 `env: vec![("SUPERPOWERS_KANBAN_CARD".to_string(), claim.card_id)]` 替换为 `env: self.session_env(&claim.card_id)`。
3. `dispatch_resume`（约 1546 行）和 `dispatch_standalone`（约 1648 行）中，将 `env: vec![("SUPERPOWERS_KANBAN_CARD".to_string(), card.id.0.clone())]` 替换为 `env: self.session_env(&card.id.0)`。
4. 检查 `service.rs` 中是否有既有测试断言 `env == vec![("SUPERPOWERS_KANBAN_CARD", ...)]` 并一并更新。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner`
Expected: PASS（全部通过）。

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "feat(kanban): inject SUPERPOWERS_KANBAN_STATE_DIR into card sessions"
```

---

### Task 4: 同步更新 `superpowers-kanban` Skill 文档并跑全量门禁

**Files:**
- Modify: `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md`

**Interfaces:**
- Consumes: Task 1-3 的环境变量契约（`SUPERPOWERS_KANBAN_CARD`、`SUPERPOWERS_KANBAN_STATE_DIR`）与 `state` 兜底用法。
- Produces: 更新后的 `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md`。

- [ ] **Step 1: 更新 `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md`**

修改三处：
1. 「命令怎么被调起来」小节：补充说明卡片会话的 shell 会注入 `SUPERPOWERS_KANBAN_CARD` 与 `SUPERPOWERS_KANBAN_STATE_DIR`（主仓库看板状态目录），使在 worktree 里直接执行 `superpowers-kanban state --self <state>`、`list` 等命令自动命中主仓库看板；保留 `YI_AGENT_PLUGIN_BINDING` 的受管模式兼容说明。
2. §0「先确认状态目录」：将状态目录解析顺序写清为：`--state-dir` > 受管绑定（若有） > `SUPERPOWERS_KANBAN_STATE_DIR` > 当前目录（standalone）。
3. §2d「维护卡片状态」：明确强调「看板无法自动判断 `awaiting_merge`，实现和验证完计划后、结束回合前必须主动执行 `superpowers-kanban state --self awaiting_merge`」，并补充环境变量缺失（如冷恢复）时的显式兜底命令：
   `superpowers-kanban state <card-id> <state> --state-dir <主仓库/.yi-agent/superpowers-kanban>`。

- [ ] **Step 2: 格式化与运行 `just ci`**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 全量门禁 PASS，exit 0。

- [ ] **Step 3: 提交**

```bash
git add yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md
git commit -m "docs(kanban): document SUPERPOWERS_KANBAN_STATE_DIR and awaiting_merge self-reporting"
```
