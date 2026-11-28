# 卡片会话自主切换看板状态（`awaiting_merge` 等）设计

日期：2026-11-28
状态：待实施
范围：修复卡片会话在 worktree 中调用 `superpowers-kanban state --self awaiting_merge` 找不到主仓库看板的问题，并强化首轮提示词与 `superpowers-kanban` skill，让会话能够稳定、自主地切换卡片状态。

## 1. 背景与根因（实测确认）

看板架构的设计前提是：**看板 daemon 永不猜测卡片是否已经完成开发或需要人工介入**，只负责排队、启动成功与启动失败；`awaiting_merge` / `needs_you` / `done` / `failed` 等状态一律由卡片会话内的模型主动声明。

但在 2026-11-28 的实测中，卡片会话执行 `superpowers-kanban state --self awaiting_merge` 持续失败，导致已完成计划的卡片一直停在 `Running`，无法进入 `awaiting_merge`：

1. **只注入了卡号，没有注入状态目录**：`BoardService` 在生成 `DriverAction::Launch` 与 `DriverAction::ResumeAppend` 时，只在 `env` 中注入了 `SUPERPOWERS_KANBAN_CARD=<card_id>`（`service.rs:848, 1546, 1648`），没有注入看板状态目录。
2. **CLI 在 worktree 下退回到了 cwd**：插件平台移除后，宿主不再注入 `YI_AGENT_PLUGIN_BINDING`。`main.rs` 中的 `default_state_dir()` 因此退回 `current_dir()/.yi-agent/superpowers-kanban`。卡片会话的 cwd 是 `.worktrees/kanban/<card_id>`，于是 CLI 查到一块不存在的空看板，报 `superpowers-kanban: unknown card: <card_id>`。
3. **首轮提示词缺少 `--state-dir` 兜底且状态切换指令不够强**：`tick.rs` 的 `engagement_objective` 只写了 `superpowers-kanban state --self <state>`，没有给出带显式卡号与 `--state-dir` 的完整命令（相比之下，合并轮 `queued_merge_objective` 显式给出了 `--state-dir` 与卡号，因此可以成功写回 `done`）。在冷恢复或 shell 环境丢失时，仅靠 `--self` 也不可靠。
4. **Skill 文档与当前运行方式漂移**：`yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md` 仍以已移除的 `YI_AGENT_PLUGIN_BINDING` 作为卡片会话定位看板的唯一机制，未说明 `SUPERPOWERS_KANBAN_STATE_DIR` 与显式 `--state-dir` 兜底。

## 2. 目标与非目标

### 2.1 目标

1. **环境变量双注入**：`BoardService` 派发 `Launch` 与 `ResumeAppend` 时，在 `env` 中同时注入 `SUPERPOWERS_KANBAN_CARD` 和 `SUPERPOWERS_KANBAN_STATE_DIR`（主仓库看板状态目录的绝对路径）。
2. **CLI 自动定位主仓库看板**：`superpowers-kanban` CLI 的 `default_state_dir()` 识别 `SUPERPOWERS_KANBAN_STATE_DIR`，让卡片会话在 `.worktrees/kanban/<card_id>` 下执行 `superpowers-kanban state --self awaiting_merge`（以及 `list`、`merge-request` 等其他子命令）直接命中主仓库看板。
3. **首轮提示词强约束 + 双保险**：强化 `engagement_objective`，明确告知模型「看板不会自动判断 `awaiting_merge`，必须由本会话在结束回合前主动切换状态」，并同时给出 `state --self <state>` 与带显式 `<card_id>` + `--state-dir '<state_dir>'` 的完整命令。
4. **Skill 文档同步**：更新仓库内的 `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md`，与上述机制对齐。

### 2.2 非目标

- **不让 daemon 猜测 `awaiting_merge`**：保持「模型拥有卡片状态」的架构边界不变。
- **不在 CLI 中调用 `git rev-parse` 猜测主仓库**：采用显式环境变量契约，避免隐式子进程猜测与跨项目 `--state-dir` 歧义。
- **不修改宿主 `ServeLauncher` 协议**：`DriverAction.env` 已经是 `Vec<(String, String)>`，宿主已将其透传给会话 shell，无需改宿主侧代码。
- **不改 `managed::RESERVED_ENV`**：`SUPERPOWERS_KANBAN_STATE_DIR` 是插件自有环境键，与宿主保留键正交。

## 3. 详细设计

### 3.1 环境变量契约

卡片会话由 `BoardService` 注入两个环境变量：

| 变量名 | 值 | 作用 |
|---|---|---|
| `SUPERPOWERS_KANBAN_CARD` | `card_id` | `state --self` 解析当前卡号 |
| `SUPERPOWERS_KANBAN_STATE_DIR` | `self.state_dir` 绝对路径（如 `<project>/.yi-agent/superpowers-kanban`） | CLI 在 worktree cwd 下定位主仓库看板 |

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` 中，抽一个私有辅助方法：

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

三处构造 `DriverAction` 的位置统一使用 `self.session_env(...)`：
- `driver_step` 中 `DriverAction::Launch`（`service.rs` 原 848 行）
- `dispatch_resume` 中 `DriverAction::ResumeAppend`（`service.rs` 原 1546 行）
- `dispatch_standalone` 中 `DriverAction::Launch`（`service.rs` 原 1648 行）

### 3.2 CLI `default_state_dir` 解析顺序

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs` 中，解析状态目录的优先级为：

1. 命令行显式传入 `--state-dir <path>`（由 `parse_state_dir` 优先处理，不调用 `default_state_dir`）。
2. 受管绑定 `managed_project()`（若 `YI_AGENT_PLUGIN_BINDING` 等三个宿主变量完整存在，则 `<project>/.yi-agent/superpowers-kanban`；若半套残缺仍按原语义报错）。
3. 环境变量 `SUPERPOWERS_KANBAN_STATE_DIR`（若存在且非空，直接作为 `PathBuf` 返回）。
4. 回退 `std::env::current_dir()?.join(".yi-agent").join("superpowers-kanban")`（standalone 默认行为）。

为便于单元测试不污染进程环境，将解析核心抽成纯函数 `resolve_default_state_dir(lookup, cwd)`，`default_state_dir()` 仅做真实环境绑定。

### 3.3 首轮提示词（`tick.rs`）

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs` 中：

- 新增 `engagement_objective_in(card: &Card, state_dir: &Path) -> String` 与 `engagement_objective_for_paths_in(plan_path: &str, spec_path: &str, card_id: &str, state_dir: &Path) -> String`。
- 保留既有 `engagement_objective(card)`、`engagement_objective_for_paths(plan_path, spec_path)`、`objective_for(card)` 签名作为兼容包装，避免破坏外部调用方；`service.rs` 改为调用 `engagement_objective_in(card, &self.state_dir)`（退化路径调用 `engagement_objective_for_paths_in("", "", &claim.card_id, &self.state_dir)`）。
- 提示词第一段保留所有既有契约约束：
  - `Implement the plan at {plan_path} following its spec at {spec_path}.`
  - `Work only in this worktree.`
  - `Use superpowers:subagent-driven-development (or superpowers:executing-plans) to execute it, then superpowers:finishing-a-development-branch to present the integration options to the user.`
  - `Prefer parallelism: when tasks can be developed by subagents independently, dispatch them in parallel unless a real dependency or shared mutable state forces serial order.`
  - `Never merge yourself. If you are blocked, report BLOCKED.`
- 提示词第二段强化状态切换要求：
  - 明确说明看板不会自动检测或切换到 `awaiting_merge` 等状态，必须由本会话在结束回合回复用户之前主动调用 CLI 更新卡片状态。
  - 明确列出状态映射：
    - 计划实现和验证完成后，必须执行 `awaiting_merge`
    - 需要用户决策、澄清或人工介入时，执行 `needs_you --detail '<reason>'`
    - 环境阻塞无法继续时，执行 `failed --detail '<reason>'`
    - 只有在真正合并进目标分支后才写 `done`（本轮禁止自行合并，不要写 `done`）
  - 给出首选命令：`superpowers-kanban state --self <state>`（同时注明已注入 `SUPERPOWERS_KANBAN_CARD` 与 `SUPERPOWERS_KANBAN_STATE_DIR`）。
  - 当传入非空 `card_id` 与 `state_dir` 时，附上 `shell_quote` 转义后的显式兜底命令：
    `superpowers-kanban state {quoted_card} <state> --state-dir {quoted_state_dir}`，供冷恢复或环境变量缺失时使用。

### 3.4 Skill 文档更新

更新 `yi-agent-rs/kanban/skills/superpowers-kanban/SKILL.md`：
- 在「命令怎么被调起来」与 §0「先确认状态目录」中补充 `SUPERPOWERS_KANBAN_CARD` 与 `SUPERPOWERS_KANBAN_STATE_DIR` 的说明，明确卡片会话由这两个环境变量定位卡号与主仓库看板，不再在 worktree 里落到空看板；同时保留 `YI_AGENT_PLUGIN_BINDING` 的受管模式兼容说明。
- 在 §2d「维护卡片状态」中明确强调：看板无法自动判断 `awaiting_merge`，实现完计划后、结束回合回复用户之前必须主动执行 `superpowers-kanban state --self awaiting_merge`；若环境变量缺失（例如冷恢复），使用显式 `superpowers-kanban state <card-id> <state> --state-dir <主仓库/.yi-agent/superpowers-kanban>`。

## 4. 测试策略

1. **`main.rs` 单测**：
   - `SUPERPOWERS_KANBAN_STATE_DIR` 存在时，即使 cwd 在 worktree，也返回该环境变量路径。
   - 显式 `--state-dir` 优先于 `SUPERPOWERS_KANBAN_STATE_DIR`。
   - 受管 `YI_AGENT_PLUGIN_BINDING` 完整时优先于 `SUPERPOWERS_KANBAN_STATE_DIR`。
   - 空字符串 `SUPERPOWERS_KANBAN_STATE_DIR=""` 视为未设置，回退到 cwd。
   - 端到端调用 `command_state` + `parse_subcommand`：在独立 worktree 目录作为 cwd、设置 `SUPERPOWERS_KANBAN_CARD` 和 `SUPERPOWERS_KANBAN_STATE_DIR` 指向主仓库状态目录时，执行 `state --self awaiting_merge` 成功把主仓库 `board.json` 中的卡片切到 `AwaitingMerge`。
2. **`service.rs` 单测**：
   - `driver_step` 产出 `Launch` 时，`env` 同时包含 `SUPERPOWERS_KANBAN_CARD` 和 `SUPERPOWERS_KANBAN_STATE_DIR`（值等于 `state_dir`），且 `objective` 包含显式 `--state-dir` 兜底命令。
   - `promote_merge_queue` 产出 `ResumeAppend` 与独立合并卡 `Launch` 时，`env` 同样包含 `SUPERPOWERS_KANBAN_STATE_DIR`。
3. **`tick.rs` 单测**：
   - 锁定 `engagement_objective_in` 包含原有全部约束（`Never merge yourself`、`BLOCKED`、`Prefer parallelism` 及其例外）、明确要求在结束回合前切换 `awaiting_merge` / `needs_you` / `failed`、包含 `--self` 与 `SUPERPOWERS_KANBAN_STATE_DIR` 说明、以及经 `shell_quote` 转义的显式 `state '<card>' <state> --state-dir '<dir>'` 命令。
   - 验证 `state_dir` 含空格或单引号时转义安全。
4. **全量门禁**：合入前在 `yi-agent-rs/` 运行 `cargo fmt --all` 与 `just ci`。
