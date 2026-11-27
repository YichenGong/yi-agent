# Git Linked Worktree 复用主仓库 Runtime Scope 设计

## 背景与问题

在受管模式（Managed Mode）下，桌面壳启动时仅为主仓库 scope 向其 guardian 注册了前端租约（`client_run_id`）。当用户在主仓库的 git linked worktree（例如 kanban 卡片工作区 `.worktrees/kanban/<slug>` 或开发者手工创建的 `.worktrees/<branch>`）里打开或恢复会话时：

1. `project_runtime_directory(cwd)` 机械拼接 `<cwd>/.yi-agent/runtime`，为该 worktree 生成了一个独立的 runtime scope。
2. 受管启动流程（`ensure_managed`）在 worktree 内拉起了一套全新的 guardian + daemon，但该过程不注册前端租约。
3. sidecar 携带主仓库的 `client_run_id` 向 worktree 的 daemon 发送 `AttachApplicationRoot`，后者因从未收到该 `client_run_id` 的 `ClientLeased` 而返回 `authority_denied`，重试耗尽 30 秒预算后会话降级为无子 agent 委派能力（`spawn_agent` 不可用）。

## 目标与非目标

**目标：**
- 同一 git 仓库下的所有 linked worktree（含其子目录）与主仓库复用同一个 runtime scope（同一个 `.yi-agent/runtime` 目录与同一个 `project_key`），共享桌面壳已注册好租约的 guardian + daemon。
- 消除 `yi-agent-lifecycle`、`yi-agent-subagent`、`yi-agent-app-server` 之间重复拼接 `.yi-agent/runtime` 的分叉点，统一由 `yi_agent_lifecycle::scope` 提供单一真相源。
- 保持会话工作目录与权限隔离不变：`AttachApplicationRoot` 和 `ThreadRoot` 仍传递 worktree 自身的 `cwd` 作为 `workspace`。

**非目标：**
- 不引入跨任意独立项目的动态多 scope 租约管理。
- 不修改 kanban 卡片在侧栏中的目录归属（另行处理）。
- 不为 `yi-agent-lifecycle` 引入额外外部依赖或 fork `git` 子进程。

## 设计方案

### 1. 纯文件解析 `runtime_project_root(project: &Path) -> PathBuf`

在 `yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs` 新增公开函数 `runtime_project_root(project: &Path) -> PathBuf`：

1. 先按 `canonicalize_allowing_missing(project)` 得到规范化起始路径 `start`（失败时退回 `project.to_path_buf()`），避免相对路径或符号链接影响回溯。
2. 从 `start` 开始逐级向上检查 `dir.join(".git")`：
   - 若存在且是**目录**（普通 git 主仓库）：停止查找，直接返回 `project.to_path_buf()`（保持普通仓库及其子目录的既有语义不变）。
   - 若存在且是**普通文件**：读取首行，去除首尾空白并剥离 `"gitdir:"` 前缀，得到 `gitdir_raw`：
     - 将 `gitdir_raw` 解析为路径（若为相对路径，则相对 `dir` 拼接）。
     - 检查 `<gitdir>/commondir` 文件是否存在并读取内容（git linked worktree 总是存在 `commondir`；git submodule 不存在 `commondir`，因此 submodule 会自然回退，不会误归并到父仓库）。
     - 将 `commondir` 内容按相对 `gitdir`（若非绝对路径）拼接并经 `canonicalize_allowing_missing` 规范化，得到 `common_dir`。
     - 若 `common_dir.file_name() == Some(OsStr::new(".git"))` 且存在 `parent()`，则返回该 `parent()`（主仓库根目录）。
     - 其余异常情况（空文件、格式不合法、bare 仓库等）一律安全回退，返回 `project.to_path_buf()`。
3. 向上遍历至根目录仍未命中 `.git`（非 git 目录或尚不存在的目录）：返回 `project.to_path_buf()`。

### 2. 统一 `runtime_directory` 与 `resolve`

在 `yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs`：

- `runtime_directory(project: &Path) -> PathBuf`：
  - 若 `YI_AGENT_RUNTIME_DIR` 环境变量非空，原样返回该覆写路径（显式隔离逃生口不变）。
  - 否则返回 `runtime_project_root(project).join(".yi-agent").join("runtime")`。
- `resolve(runtime: &Path, project: &Path, instance_home: &Path) -> io::Result<RuntimeScope>`：
  - 使用 `runtime_project_root(project)` 计算 `project_key`。
  - 效果：主仓库与它的 linked worktree 解析出相同的 `runtime_dir`、`key` 与 `project_key`，`scope.json` 的 `ScopeClaim::conflict_with` 校验通过；而两个不同项目共用同一 `runtime_dir` 依然会触发冲突拒绝。

### 3. 收拢各处重复拼接点

- `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`：
  - `project_runtime_directory(workdir: &Path) -> PathBuf` 直接委托给 `yi_agent_lifecycle::scope::runtime_directory(workdir)`。
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`：
  - `wake_project_daemon_with_policy` 中手写的 `project.join(".yi-agent").join("runtime")` 改为调用 `yi_agent_subagent::attach::project_runtime_directory(project)`。
- `desktop/src-tauri/src/runtime_lifecycle.rs`：
  - 已经通过 `yi_agent_lifecycle::scope::runtime_directory` 和 `yi_agent_lifecycle::scope::resolve` 解析，自动与 sidecar 对齐，无需修改。

## 边界与错误处理

- **目录不存在**：测试中常见的虚拟路径（如 `/tmp/project-a`）无 `.git`，直接返回原路径，零回归。
- **Git Submodule**：`.git` 文件指向 `.git/modules/<name>` 且无 `commondir` 文件，返回原路径，不会错误共享宿主管仓库的 runtime。
- **Bare 仓库**：`commondir` 目录名不是 `.git`，返回原路径，避免在 bare 仓库内写入 `.yi-agent/runtime`。
- **`YI_AGENT_RUNTIME_DIR` 覆盖**：保留最高优先级，允许测试和开发实例显式隔离。
- **工作目录隔离**：`AttachApplicationRoot` 仍携带 worktree 的 `cwd`，daemon 内每个会话的 `ThreadRoot` 与子 agent 仍在各自的 worktree 内执行。

## 测试策略

1. **`yi-agent-lifecycle` 单元测试**：
   - linked worktree 根目录（绝对 `gitdir` 与相对 `gitdir`）均解析到主仓库根；
   - linked worktree 子目录解析到主仓库根；
   - 普通 git 仓库与非 git 目录保持原路径；
   - git submodule（无 `commondir`）保持原路径；
   - 主仓库与 linked worktree 经 `runtime_directory` + `resolve` 得到完全一致的 `RuntimeScope`（`key`、`runtime_dir`、`project_key` 全等，无 `conflict_with`）。
2. **`yi-agent-subagent` 单元测试**：
   - `project_runtime_directory` 对真实 `git worktree add` 建出的 linked worktree 返回与主仓库相同的 runtime 目录。
3. **`yi-agent` 集成测试**（`managed_production_integration.rs`）：
   - 在真实 git 仓库的 linked worktree 上调用 `runtime_directory` 与 `scope::resolve`，验证与主仓库指向同一 scope（与 `a_symlinked_project_path_resolves_to_the_same_scope` 互补）。
