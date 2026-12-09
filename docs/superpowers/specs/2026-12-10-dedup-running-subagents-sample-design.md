# 侧栏运行中智能体计数按 daemon socket 去重设计

## 1. 背景与问题

侧栏底部的运行中指示器展示两项读数：

- 主会话运行数（前端 `countRunningSessions(statuses)`）
- 全局运行中智能体总数（主会话数 + 服务端推送的 `running_subagents`）

服务端 `BusySampler` 在 `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs` 的 `daemon_sample` 中遍历 `ProjectRuntimes` 的全部已挂载 `RuntimeBinding`，对每个 binding 发送一次 `ListTaskSummaries { session_id: None, active_only: true, thread_id: None }` IPC，并把 `count_running_subagents(&tasks)` 累加到 `sample.running_subagents`。

**根因**：`ProjectRuntimes` 的键是每个会话工作目录的规范路径 `project_key(&cfg.workdir)`，但以下场景中多个不同键会连接到**同一个**项目 daemon（即 `handle.socket_path` 完全相同）：

1. 同一个 git 仓库的主检出与任意数量的 linked worktree（例如看板卡片 worktree、开发 worktree）：`yi_agent_store::scope::default_runtime_directory` 会把所有 linked worktree 解析到主仓库的 `.yi-agent/runtime`，共享同一个 `runtime.sock`。
2. 环境变量 `YI_AGENT_RUNTIME_DIR` 覆盖时：多个不同项目都会解析到同一个覆写目录与同一个 `runtime.sock`。

由于 `daemon_sample` 没有按 `handle.socket_path` 去重，同一仓库挂了 `K` 个 worktree 时，会向同一个 daemon 发 `K` 次 `ListTaskSummaries`，并将同一批正在运行的 subagent 重复累加 `K` 遍，导致界面上“N 个智能体运行中 / N agents running”计数被放大为真实值的数倍，同时产生多余的同步阻塞 IPC 往返。

## 2. 目标与非目标

### 目标

1. 在 `daemon_sample` 采样聚合阶段按 daemon `socket_path` 去重：同一轮采样中，每个唯一的 `socket_path` 至多查询一次、累加一次。
2. 保持 `sample.busy` 语义不变（去重后同一 daemon 的任务集仍会被检查一次，结果完全等价）。
3. 补齐能够稳定复现并锁死该缺陷的单元测试（未修复前必红，修复后必绿）。

### 非目标

- 不修改 `ProjectRuntimes` 的键结构（`project_key(&cfg.workdir)` 仍用于 `socket_for_thread`、`evict_idle_runtimes`、`detach_unused_runtimes` 等路径）。
- 不修改前端 `runningSessions.ts` 的展示文案或累加公式（主会话在 daemon 中是 `is_root = true`，不计入 `running_subagents`，与前端主会话数互斥）。
- 不修改 `ListTaskSummaries` 协议或 daemon 内部存储结构。

## 3. 方案设计

在 `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs` 的 `daemon_sample` 中维护一个本轮采样的已访问集合 `seen_sockets: HashSet<PathBuf>`：

1. 遍历 `bindings` 时，先通过 `binding.current_handle_no_touch()` 获取 `handle`（保持不刷新 `last_active` 的既有约束）。
2. 调用 `if !seen_sockets.insert(handle.socket_path.clone()) { continue; }`：若该 `socket_path` 在本轮已经查询过，直接跳过，既不再发起重复 IPC，也不再重复累加 `running_subagents`。
3. `handle.socket_path` 由 `yi_agent_store::ipc::socket_path_for` 生成，底层已经对 `runtime_dir` 与 `instance_home` 做过规范化并哈希为 `<instance_home>/sockets/<16hex>/runtime.sock`，因此同一 daemon 的 `socket_path` 在字节上严格相等，直接作为 `HashSet<PathBuf>` 的键即可。
4. 若某 binding 的首次查询超时或失败，该 socket 已登记在 `seen_sockets` 中，本轮也不必再对其重复阻塞 `DAEMON_PROBE_TIMEOUT`（500ms），避免同一失联 daemon 拖慢采样循环 `K * 500ms`。

## 4. 验证与测试策略

在 `power_busy.rs` 的 `#[cfg(test)] mod tests` 中新增回归测试 `daemon_sample_deduplicates_bindings_sharing_a_socket`：

- 起一个可接受多次连接的假 daemon（使用原子计数器记录收到的请求次数，每次返回 2 个 `is_root = false, state = "running"` 的子任务及 1 个 `is_root = true` 的根任务）。
- 在 `ProjectRuntimes` 中插入 3 个不同 `project_key`（模拟主仓库 + 2 个 linked worktree），三者的 `RuntimeHandle.socket_path` 指向同一个假 daemon socket。
- 同时插入 1 个独立项目的假 daemon（返回 1 个 `running` 子任务），验证跨项目求和不被去重误伤。
- 断言：
  - `sample.running_subagents == 3`（共享 daemon 贡献 2 + 独立 daemon 贡献 1，而非 `2 * 3 + 1 = 7`）。
  - `sample.busy == true`。
  - 共享 daemon 的请求计数 `== 1`（确认没有发起多余 IPC）。

回归门禁：在 `yi-agent-rs/` 下跑 `cargo fmt --all`、`just test-crate yi-agent-app-server` 以及合并前 `just ci`。
