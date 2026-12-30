# Git 子目录会话工作区主根保真修复设计（Subdir Workspace Root Preservation）

**日期**：2026-12-31
**状态**：Draft -> Ready for Plan
**关联问题**：在任意 git 仓库的子目录启动 `yi-agent`（app-server / CLI headless / TUI）且 subagent delegation attach 成功时，内置工具（`bash`/`write`/`read`/`glob`/`grep`）、`mcp_reload` 项目根、权限检查器主根以及 `read_only` 子 agent 工作目录被静默抬升到外层 git 仓库根目录（`git rev-parse --show-toplevel`）。

---

## 1. 背景与现象

当用户在 git 仓库的子目录（例如 `/repo/packages/app` 或 E2E 隔离工作区 `/repo/e2e/results/<run>/ws_12`）启动会话时：

- **委派降级路径**（未 attach daemon）：`ensure_fallback_tools_attached` / `build_headless_setup` 使用会话 `cwd`（`cfg.workdir`）作为 `roots[0]`，相对路径读写与 `bash` 初始 `cwd` 均正常落在子目录。
- **委派正常路径**（attach daemon 成功）：
  1. `bash` 每次执行返回的 `cwd:` 被抬升为外层 `/repo`；
  2. `write("build.js")`、`read("src/main.js")`、`glob`、`grep` 等内置工具基于 `roots[0]` 解析相对路径，全部读写到外层 `/repo`；
  3. 权限检查器主根与 TUI 的 `mcp_reload` 项目根同样漂移到外层 `/repo`；
  4. 主会话调用 `spawn_agent(mode="read_only")`（不传 `workdir`）时，子 agent 也被放到外层 `/repo`，与主会话所在子目录分裂。

---

## 2. 根因分析

问题由两层共同造成：

### 2.1 根源层：`DaemonWorkspaceService` 丢弃了传入的子目录路径

`yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:648-664, 760-795`：

```rust
pub struct DaemonWorkspaceService {
    repository_root: PathBuf,
    ...
}

impl DaemonWorkspaceService {
    pub fn new(workspace: PathBuf) -> Self {
        let repository_root = git_output(&workspace, &["rev-parse", "--show-toplevel"])
            .map_or(workspace, PathBuf::from);
        Self { repository_root, ... }
    }
}
```

- `DaemonWorkspaceService::new(workspace)` 计算 `repository_root` 后直接丢弃了 `workspace` 子目录本身。
- `in_place_workspace()` 构造 `WorkerWorkspace` 时将 `repository_root` 与 `path` 都填为 `self.repository_root`（外层 git toplevel）。
- `read_only_workspace()` 继承 `parent.path`（无 parent 时回退 `self.repository_root`），导致 `read_only` 子 agent 也运行在外层 git toplevel。
- 事实上 `WorkerWorkspace` 已具备语义分明的双字段（`register_workdir` 第 707-714 行已经区分）：
  - `repository_root`：git 仓库根（用于 `project_workspace_matches` 仓库身份识别与 worktree 基准）；
  - `path`：该会话/任务实际所在的工作区目录。

### 2.2 宿主装配层：所有附着路径把 `workspace_root` / `attached_root.workspace.path` 当成工具主根

早期架构（commit `254c387b5`）曾设想由 daemon 为根会话创建独立 checkout，因此宿主在 attach 成功后将内置工具和权限根从 `cfg.workdir` 搬到 `attached.workspace.path`。根会话后来改为 in-place，但这批绑定逻辑遗留了下来：

1. `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs:212-217`：`build_runtime_tooling` 取 `root.handle()?.workspace_root` 作为 `roots[0]`（而同一文件第 228 行 `ThreadStore`、第 573 行降级路径 `ensure_fallback_tools_attached` 均使用 `cfg.workdir`）。
2. `yi-agent-rs/crates/yi-agent/src/main.rs:1064`：`build_headless_root_tools` 将 `&attached_root.workspace.path` 传为 `roots[0]`。
3. `yi-agent-rs/crates/yi-agent/src/main.rs:1235, 1251`：`build_tui_root_tools` 将 `&attached_root.workspace.path` 传给 `register_mcp_reload_tool` 和 `register_builtin_tools_...`。
4. `yi-agent-rs/crates/yi-agent/src/main.rs:2706-2711`：`run_headless` 用 `attached_root.workspace.path` 初始化 `PermissionChecker`。
5. `yi-agent-rs/crates/yi-agent/src/main.rs:3709, 3722`：TUI driver attach 成功后用 `attached_root.workspace.path` 重新加载 `PermissionChecker`。

---

## 3. 设计方案

采用「根源层 + 宿主装配层」两层协同修复，确保**仓库身份（`repository_root`）**与**会话工作目录（`workspace_path` / `cfg.workdir`）**彻底解耦。

### 3.1 `yi-agent-subagent`：`DaemonWorkspaceService` 保留 `workspace_path`

- 在 `DaemonWorkspaceService` 中增加字段 `workspace_path: PathBuf`：
  - `workspace_path`：`workspace.canonicalize().unwrap_or_else(|_| workspace.clone())`（保留传入目录本身，canonicalize 以消除 macOS `/var` vs `/private/var` 差异）；
  - `repository_root`：`git_output(&workspace, &["rev-parse", "--show-toplevel"]).map(PathBuf::from).unwrap_or_else(|| workspace_path.clone())`。
- `in_place_workspace()` 返回：
  - `repository_root: self.repository_root.clone()`
  - `path: self.workspace_path.clone()`
- `read_only_workspace()`：
  - `path = parent.map(|w| w.path.clone()).unwrap_or_else(|| self.workspace_path.clone())`
  - `repository_root: self.repository_root.clone()`
- `project_workspace_matches()` 保持不变（继续按 `recorded.repository_root` 识别 git 仓库，非 git 目录按 `canonical_or_self` 比较）。
- 效果：
  - `attached.workspace.repository_root` 始终是 git 仓库根（无 git 时为目录本身）；
  - `attached.workspace.path`（以及 `AttachedProjectRuntime.workspace_root`）始终是会话实际工作目录（canonical 后的子目录）；
  - `spawn_agent(mode="read_only")` 不传 `workdir` 时自动继承 `parent.path`，与主会话处于同一子目录。

### 3.2 `yi-agent-app-server`：`build_runtime_tooling` 显式锚定 `cfg.workdir`

- 在 `crates/yi-agent-app-server/src/server/assembly.rs` 的 `build_runtime_tooling` 中：
  - 保留 `let _ = root.handle()?;`（或仍校验 `root.handle()` 就绪，保持句柄不可用时的错误语义不变）；
  - `let mut roots = vec![cfg.workdir.clone()];`
  - `roots.extend(ctx.extra_roots.iter().cloned());`
  - **禁止**把外层 `repository_root` 自动加入 `roots[1..]`：否则 `bootstrap.rs:337-340` 会把外层仓库自动纳入 FS 可写根和 shell 沙箱 `sandbox_writable`，破坏子目录工作区隔离（需要跨目录访问时由用户通过 `extra_roots` / `sandbox_writable_roots` 显式授权）。
  - 同步更新函数文档注释与行内注释，移除已过时的「只有内置工具与权限根搬到 checkout」表述。

### 3.3 `yi-agent`（CLI headless / TUI）：统一锚定 `config.workdir`

在 `crates/yi-agent/src/main.rs` 中全部 4 处统一改为 `config.workdir`：
1. `build_headless_root_tools`（第 1064 行）：`std::slice::from_ref(&config.workdir)`
2. `build_tui_root_tools`（第 1235、1251 行）：`register_mcp_reload_tool(..., &config.workdir, ...)` 与 `vec![config.workdir.clone()]`
3. `run_headless`（第 2706-2711 行）：`load_permission_checker(&config.workdir, true)`
4. TUI driver attach（第 3709、3722 行）：`load_permission_checker_for_workdir_async(config.workdir.clone(), &config)`

### 3.4 既有测试与新增回归测试

- **既有测试调整**：`crates/yi-agent-app-server/src/server/tests/lead.rs` 中 `a_lead_in_a_repo_subdirectory_sees_the_memory_tools`（第 287-323 行）原本断言 `attached.workspace_root == toplevel` 与 `canonical(subdir) != attached.workspace_root`（用于证明旧行为下 `workspace_root` 会漂移到 toplevel，测试组长 store 不受影响）。修复后应更新该前提断言：
  - `attached.attached_root.workspace.repository_root == toplevel`
  - `attached.workspace_root == canonical(subdir)`
  - `attached.attached_root.workspace.repository_root != canonical(subdir)`
  - 保持「toplevel store 里没有该组长、子目录 store 里有该组长、装配后组长仍看到记忆工具」的核心断言不变。
- **新增回归测试**：
  1. `yi-agent-subagent`：`DaemonWorkspaceService` 在 git 子目录下构造时，`in_place_workspace` 与 `read_only_workspace` 的 `path` 为 `canonical(subdir)`，`repository_root` 为 `canonical(repo)`。
  2. `yi-agent-app-server`：git 子目录下 attach 后调用 `build_runtime_tooling`，执行 `write("note.txt", ...)` 与 `bash("pwd")` 均落在子目录内，外层父仓库根无对应文件。
  3. `yi-agent`：`build_headless_root_tools` 与 `build_tui_root_tools` 在 `attached_root.workspace.path` 与 `config.workdir` 不同时，内置工具（`write`/`bash`）仍以 `config.workdir` 为主根。

---

## 4. 非目标与约束

- **不修改** `coding` 子 agent 的 `workdir` 校验规则（`register_workdir` 仍要求传入已存在且至少有一次 commit 的 git worktree）。
- **不自动放宽**子目录会话的沙箱可写边界（不自动将外层 `.git` 或父仓库根加入 `roots[1..]`）。
- **不引入**任何新依赖；不改变 `rust-version`；不改变任何公开 JSON-RPC / CLI 协议字段。
- 平台兼容性：`canonicalize` 路径比较遵循仓库现有做法（含 Windows / macOS `/var` -> `/private/var`），不手写平台特定字符串拼接。
