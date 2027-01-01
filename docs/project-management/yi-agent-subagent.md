# yi-agent-subagent（共享子 Agent 运行时装配）

## 最大上下文长度设置（spec 2026-12-23-max-context-length-settings-design）

设计见 [最大上下文长度设置设计](../superpowers/specs/2026-12-23-max-context-length-settings-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-23-max-context-length-settings.md)。

- [x] worker 侧模型窗口改为 `Option<u32>` 透传软上限合并 — `crates/yi-agent-subagent/src/lib.rs:89`（`WorkerParts.model_context_length: Option<u32>`，不再预折 `200_000`）+ `:119`（`effective.model_context_length.filter(|&v| v > 0)`）+ `:347`（`live_static` 同口径）；`worker_launch.rs:155`/`:162` 的 `AgentSettingsContext` 原样透传，阈值由 runtime 侧 `combine_context_length` 与实时 `compact.max_context_length` 合并；`attach.rs` / `binding.rs` / `attach_lifecycle.rs` 的 `RuntimeConfig` 字面量补 `max_context_length: None`。判据：`just test-crate yi-agent-subagent`（147 passed）— [spec](../superpowers/specs/2026-12-23-max-context-length-settings-design.md) · [plan](../superpowers/plans/2026-12-23-max-context-length-settings.md) · Task 1


## 模块说明

`yi-agent-subagent` 是「应用侧」子 Agent runtime 的共享 crate：它把项目 daemon 的
worker 工厂、daemon 客户端（attach / activate / detach）与六个委派工具
（`spawn_agent` / `send_message` / `wait_agent` / `inspect_agent` / `cancel_agent` /
`review_agent`）实现一次，供 CLI（`yi-agent`）与桌面 app-server
（`yi-agent-app-server`）共用。

它从 `crates/yi-agent/src/subagent_runtime.rs` 整体平移而来（该文件已删除）。抽取的
动机是**停止漂移**：此前 app-server 完全不知道 daemon 的存在，桌面端因此根本没有
`spawn_agent`，而 TUI 有——同一份能力在两个前端里存在与否，取决于各自的装配代码。

## 范围边界

**做什么：**
- daemon 侧 worker 工厂 `DaemonAgentWorkerFactory`（provider、skills-only registry、
  sandbox、项目 workspace、per-child model）
- daemon 客户端：`attach_project_runtime` / `activate_root` / `detach_root`
  （`AttachFailure` 带失败阶段，供降级路径记录）
- 运行时的探活与归属决策：`probe_runtime`（只读 `Status` 判 `Healthy` / `Wedged` /
  `Dead` / `Unknown`）、`ensure_owned_runtime`（策略 B：健康复用、死或卡死才接管）、
  `retire_if_wedged`（只退休回 `internal` 的 daemon）
- 活绑定 `RuntimeBinding`：工具不再把 socket 与 root 三元组冻结进自身，而是每次调用
  解析当届句柄；连接失效（`is_liveness_error`）时单飞 `repair` 并重试一次
- 六个委派工具的注册：`register_attached_root_tools`（application root 版）与
  `register_application_subagent_tools`
- `AttachedRoot`（session id / root task id / capability / workspace）
- 项目 runtime 目录解析 `project_runtime_directory`（读 `YI_AGENT_RUNTIME_DIR`，
  否则 `<workdir>/.yi-agent/runtime`）与 `ignore_project_local_runtime_state`

**不做什么：**
- 不做 daemon 本身（`yi-agent-store` 负责持久化、IPC、调度）
- 不做「当前 root」的单例：TUI 用进程级单例（一进程一 root），app-server 用 per-cwd
  缓存（一进程多项目），二者刻意不同，故由各应用自己持有
- 不做 attach 的决策（是否启用、何时询问用户）：TUI 启动即无条件 attach（原先
  由 `tui/runtime_prefs.rs` 的三态偏好决定，该模块已删除），app-server 直接尝试并降级

## Features

## 内部结构收敛（2026-12-13）

- [x] `worker_launch.rs` 从 `lib.rs` 抽出启动计划解析与 worker 线程生成 — `WorkerLaunchPlan`（`src/worker_launch.rs:36`）、`resolve_worker_plan`（`:58`，拒绝无 workspace 的请求、强制 read-only 子任务只读）与 `spawn_worker_thread`（`:193`）从 `start_with_provider_turn_gate` 的巨型函数体里剥离；`lib.rs` 只留 `mod worker_launch;` 接线。判据：`cargo test -p yi-agent-subagent --lib worker_launch` — [plan](../superpowers/plans/2026-12-13-core-subagent-convergence.md) Task 5
- [x] 重复的委派工具统一进 `delegation_tools.rs`，删除两个 app 专用工具与转发别名 — 新增 `DelegationDialect`（`src/delegation_tools.rs:33`）在 `Worker`（`SendMessage`/`SpawnChild`）与 `Application`（`SendApplicationMessage`/`SpawnApplicationChild`，带 `capability` + `thread_id`）两种线上形状间选择；`DaemonSendMessageTool`（`:146`）/`DaemonSpawnAgentTool`（`:656`）各只剩一份实现，模型可见的 name/description/schema 按 dialect 逐字保留；`DaemonInspectAgentTool`/`DaemonCancelAgentTool`/`DaemonWaitAgentTool` 与共享解析器（`spawn_mode`/`spawn_workdir`/`spawn_model`/`spawn_role`/`spawn_sandbox`/`spawn_fork_token`/`spawn_outcome`/`drive_fork_upload`）一并迁入。`DaemonApplicationSendMessageTool`、`DaemonApplicationSpawnAgentTool` 与 `register_attached_root_tools_in_thread` 别名删除，app-server 的 4 处调用/注释改指 `register_application_subagent_tools_in_thread`。判据：`cargo test -p yi-agent-subagent --lib delegation_tools`（6 条，断言两 dialect 的线上形状、`thread_id` 只出现在 Application、沙箱按 dialect 解析、`fork_token` 不丢字段、`send_message` 的描述/schema 按 dialect 分别固定、仅 worker 拒绝非 UUID 收件人、`spawn_agent` 两侧模型契约逐字相同） + `cargo test -p yi-agent-app-server --lib`（1604 passed） — [spec](../superpowers/specs/2026-12-13-core-subagent-convergence-design.md) · [plan](../superpowers/plans/2026-12-13-core-subagent-convergence.md) Task 6

- [x] `spawn_agent` 的 `role` 参数与 worker 工厂按角色分槽热加载 — `spawn_role`（`src/lib.rs:2026`）接受省略/`null`/五个枚举值（`explore`/`plan`/`coding`/`review`/`chore`，枚举与拒绝文案由 `subagent_role_enum`（`src/lib.rs:2389`）/`subagent_role_names`（`src/lib.rs:2394`）从 `SubagentRole::ALL` 派生，不会漂移），其余报错；schema 的 `role` 是闭集 `enum` 且 `required` 仍为 `["task"]`；显式 `model` 继续被 `spawn_model`（`src/lib.rs:2010`）拒绝。`WorkerParts.display_model`（`src/lib.rs:76`）记录命中条目名（无命中写 `effective.model`）；`WorkerRefresh` 缓存改为`HashMap<Option<SubagentRole>, RoleSlot>`，每角色独立槽位：命中复用、未命中重建、重建失败保留该角色 last-good 否则回退基线，其余角色不受影响。`start_with_provider_turn_gate` 用 `refresh.parts(request.subagent_role)` 取 part，并在执行开始前经 `TaskModelRecorder` 把 `display_model` 回填 `tasks.model`（写失败只 `warn!`，不阻断启动）。判据：`cargo test -p yi-agent-subagent` → lib 113 + attach_lifecycle 18 passed（含分槽隔离、热更新、坏配置降级、「挂起 provider 仍先回填 model」）— [spec](../superpowers/specs/2026-12-02-subagent-role-models-design.md) · [plan](../superpowers/plans/2026-12-02-subagent-role-models.md)

- [x] `spawn_agent` 的工具描述与 `role` schema 说明补齐 `chore` — `spawn_agent_description()`（`src/lib.rs:2402`）的角色列表改为 `('explore', 'plan', 'coding', 'review', 'chore')`；`spawn_agent_schema()`（`src/lib.rs:2416`）的 `role.description` 追加 `'chore' (routine maintenance, cleanup, and mechanical tasks)`；`subagent_roles()` 上方注释「four」→「five」。`role` 与 `mode` 保持正交：仅决定模型路由，不改写 `mode` 权限/worktree 约束。判据：`cargo nextest run --all-features -p yi-agent-subagent -E 'test(spawn_agent_schema_and_description_include_chore_role)'`（`src/lib.rs:6178`，断言 5 项闭集 enum 与两处描述含 `'chore'`）— [spec](../superpowers/specs/2026-12-03-chore-role-model-design.md) · [plan](../superpowers/plans/2026-12-03-chore-role-model.md)

- [x] crate 骨架 + workspace 注册 — `yi-agent-rs/crates/yi-agent-subagent/`；
  `yi-agent-rs/Cargo.toml` 的 members 与 `workspace.dependencies` 均含本 crate
- [x] daemon 工厂与六个委派工具整体平移 — `src/lib.rs`（`DaemonAgentWorkerFactory`
  `src/lib.rs:42`、`DaemonWorkspaceService` `src/lib.rs:217`、`register_attached_root_tools`
  `src/lib.rs:1062`）；平移前该文件在 `crates/yi-agent/src/subagent_runtime.rs`，无
  `crate::` 内部引用，故可整块搬移；验证：`cargo test -p yi-agent-subagent`
- [x] 共享 attach 客户端 — `src/attach.rs`：`attach_project_runtime(cfg, runtime_dir)`
  （收 **runtime 目录**而非 socket 路径，测试因此能隔离单个项目的 runtime 而不动进程级
  环境变量）、`activate_root`（幂等）、`detach_root`（best-effort，失败只记 trace）；
  `AttachFailure` 的 `stage`（`runtime directory` / `worker factory` / `daemon start`
  / `attach`）让降级路径能说清是哪一步断了；`project_runtime_directory` 的默认位置由本
  crate 的单测钉住（daemon、TUI、app-server 必须落在同一处）；验证：
  `cargo test -p yi-agent-subagent --test attach_lifecycle`
- [x] 运行时归属与自愈原语 — `src/attach.rs` 的 `probe_runtime` / `ensure_owned_runtime` /
  `retire_if_wedged`，与 `src/binding.rs` 的 `RuntimeBinding`（`managed` / `fixed`）：
  委派工具持 `Arc<ThreadRoot>`，每次调用经 `ThreadRoot::send_as_root` 解析当届 socket
  与 root；`send` 遇 liveness 失败时先 `repair`（单飞，避免并发起两个 daemon）再重试
  一次；`activate` 走同一条通道。判据：启动该 runtime 的进程退出后，下一次委派调用仍能
  自愈。`fixed` 绑定（TUI 整个会话自己持有 daemon）行为与过去完全一致。验证：
  `cargo test -p yi-agent-subagent --lib`、`cargo test -p yi-agent-app-server --lib a_dead_runtime_is_repaired_on_the_next_tool_call`
- [x] 端到端装配契约 — `tests/attach_delegation.rs`：干净 git 项目 attach → 激活两次
  （证明幂等）→ 注册的委派工具存在 → `SpawnApplicationChild` 被 daemon 接纳并返回
  child task id → detach；这是 TUI 与 app-server 共用的那条链路的可执行说明
- [x] `spawn_agent` 的 `fork` 参数与调用者上下文 fork — `fork` 现在**默认开启**
  （schema `default:true`，描述改为「子 agent 默认继承你的对话历史，`fork:false`
  是从零开始的逃生口」；`required` 仍只有 `task`，显式非布尔值报错而非忽略），
  省略即 fork；`CallerContext` 持调用者会话的**活
  `Arc<Mutex<Session>>`**，每次调用经 `snapshot()` 读取「此刻」的 `forkable_messages`
  （协议有效性裁剪，末位悬空 `tool_use` 丢弃），故 Agent 重建/compact 不会让工具读到
  陈旧转录；fork 时 `upload_forked_context`（`src/lib.rs:1784`）把 JSON 历史按
  256 KiB 原始切片（`FORK_CHUNK_BYTES`）base64 后逐块
  `BeginForkUpload`/`AppendForkChunk`，返回的 `fork_token` 填进 `SpawnApplicationChild`；
  任何 begin 之后的失败都 `abort_fork_upload` 回收 token（避免 daemon 进程内泄漏载荷）。
  **降级语义按来源区分**（`ForkChoice`，`src/lib.rs:1672`）：显式 `fork:true`
  遇 fork 不可行仍报错（无绑定 caller → `fork requested but no caller context available`）；
  默认路径（省略 `fork`）遇到任何 fork 失败都 `tracing::warn!` 后回落无 fork，
  spawn 照常成功并返回 `forked:false`。注意 `forked:false` 同时覆盖「显式
  `fork:false`」与「默认路径降级」两种情形（字段只证明子 agent 无继承上下文，
  不区分原因，原因只在客户端 `tracing::warn!` 里）。降级**不分类错误、不镜像 daemon 上限**：
  上限是 daemon 策略、可经 `YI_AGENT_FORK_MAX_BYTES` 覆盖，客户端硬编码会漂移；
  且超限在第一个 `BeginForkUpload` 就被拒（分配 token 之前），而 fork 上传发生在
  spawn 请求之前，故降级只需把 `fork_token` 置 `None`，spawn 总共只发一次。
  worker 侧 `start_with_provider_turn_gate`（`src/lib.rs:721`）在
  `with_session(Session::from_messages(fork))` **之后** `worker_caller.bind(session_handle())`，
  把子 worker 自己的委派工具绑到其实时会话（顺带支持子 agent fork 自己）。模型面对
  的规则写在**两处**：工具 schema 的 `fork` 描述，以及系统提示词
  `AgentConfig::default_system_prompt()` 的 "Subagent integration" 段
  （`yi-agent-core/src/agent.rs:218`）。验证：
  `cargo test -p yi-agent-subagent --lib`、`cargo test -p yi-agent-core --lib`、
  `cargo test -p yi-agent --test subagent_fork_e2e`（后者经**真实注册工具 + 真实
  daemon + 真实 worker 工厂**，断言省略 `fork` 时子 worker 首个 provider 请求含父历史、
  `fork:false` 时只含 objective，且两种结果分别报 `forked:true`/`false`）
  — [设计](../superpowers/specs/2026-10-18-subagent-fork-default-on-design.md)
- [x] worker 工厂按 `subagent_model` 解析 provider/model — `worker_factory`（`src/attach.rs:88`）从**调用方注入的**机器级清单路径（新增 `models_path: &Path` 形参，经 `load_catalog_from` 读取；不再自取 `$HOME`）取 `subagent_entry`（缺省回退全局默认、再无则回退进程 cfg），经 `resolve_effective`（`src/attach.rs:113`）得到该条目的 provider/api_url/api_key/model 去 `build_provider`；改完 `subagent_model` 下次项目 daemon 重启生效。该路径经 `attach_project_runtime` / `ensure_owned_runtime` / `RuntimeBinding::managed` 从 app-server 的 `RuntimeAttachments.models_path` 与 CLI 的 `yi_agent_runtime::models::models_path()` 一路传入，使委派链路可被隔离测试（见 `docs/bug-list.md`「委派 worker 工厂重读 $HOME」条）。验证 `cargo test -p yi-agent-subagent --lib the_worker_uses_the_subagent_model_entry`、`cargo test -p yi-agent-subagent --lib the_worker_falls_back_to_the_global_default`、`cargo test -p yi-agent-subagent --lib the_public_worker_factory_reads_the_injected_catalog the_public_worker_factory_never_falls_back_to_home`

**边界（两端口一致，故记在这里）：** attach 与工具注册**不看**项目是不是 git 仓库（非
git 目录原地成 root，`workspace_root == project_root`）。`spawn_agent` 之后按 mode 分流：

- `mode: "read_only"`（默认）— 不写任何文件，因而**不需要** git：非 git 目录下可正常启动、
  原地运行并在文本结果收口时进入终态。仓库层的准入凭据是 `checkpoint_json.kind ==
  "read_only_checkpoint"`（`worktree_lease` 缺失是允许的，但**只**对该 kind 允许，不让
  「丢了 lease 的 coding worker」蒙混过关）。
- `mode: "coding"` — 必须落在**带 HEAD 的 git worktree**里。判据是两道：`git rev-parse
  --show-toplevel` 成功 **且** `git rev-parse HEAD` 成功。只做 `git init` 不做提交会被拒
  （实测：空仓库 `--show-toplevel` 成功、`rev-parse HEAD` 失败），因此提示词里的修复动作是
  `git init` + `git add -A` + `git commit -m "initial commit"`。
- 拒绝发生在**写任务行之前**（`RuntimeCoordinator::spawn_child_with_objective`），不留下
  queued 僵尸行；错误为 `CodingRequiresGit { workdir, reason }`，IPC 上是 `Validation` 且
  消息带 `coding_requires_git:` 前缀，`reason` 为 `not_a_repository` 或 `no_initial_commit`
  （两者的 `remedy.commands` 不同：后者**不含** `git init`，避免提示去重建已有仓库）。
- 工具层（`coding_requires_git_payload`）把该消息翻成结构化 JSON：`code`、`workdir`、
  `reason`、`remedy.commands`、`remedy.requires_initial_commit`、`ask_user`。父 LLM 据此
  征询用户；用户同意后自行用 `bash` 执行命令再重试一次，拒绝后本会话不再起 coding child
  （纯提示词约束，无 daemon 侧状态）。

app-server 侧的钉法是 `cargo test -p yi-agent-app-server
a_non_git_cwd_attaches_in_place_with_the_delegation_tools`（同时断言 read-only 被接受、
coding 被拒且带前缀），store 侧为 `cargo test -p yi-agent-store --test runtime_coordinator
non_git_read_only_child` / `non_git_coding_child_is_refused_without_a_queued_row`。

- [x] daemon 工厂按指纹跟随模型清单（运行期热重载）— `DaemonAgentWorkerFactory::with_catalog_watcher(cfg, watcher)`（`src/lib.rs:231`）装一个 `WorkerRefresh`（`:121`）；worker start 时先用 `EffectiveKey::of`（`:98`，`resolve_effective` 覆盖的 6 字段）比对缓存，命中则复用，未命中则 `WorkerParts::rebuild`（`:55`）按当前清单重建 provider/tools/config/sandbox（装配口径与 `attach::build_worker_factory` 一致：skills-only 注册表 + 同一组 `bootstrap` 构造函数）；重建失败保留上一次可用派生件。**`new()` 签名逐字节不变**，未装刷新器的 22 处既有构造点行为不变（零回归）；`worker_config_model` 仅在无刷新器时生效，有刷新器时模型名来自当前清单条目。生产装配在 `attach.rs:156`（`build_worker_factory` 新增 `models_path` 形参后 `.with_catalog_watcher(cfg.clone(), CatalogWatcher::new(models_path))`）。验证：`cargo test -p yi-agent-subagent`（65 lib + 5 e2e，含 `a_watcher_backed_factory_follows_a_changed_subagent_model`、`a_factory_without_a_watcher_keeps_its_static_config`、`the_attached_worker_factory_follows_a_changed_catalog`、`the_attached_worker_factory_survives_a_corrupt_catalog`）；真机三步判据见 `yi-agent/tests/model_catalog_live_reload_e2e.rs` — [设计](../superpowers/specs/2026-10-17-model-catalog-live-reload-design.md)

- [x] worker 工具注册的根集参数 + 「FS 根集 ≠ 沙箱可写根」 — `DaemonAgentWorkerFactory::worker_tool_registry`（`src/lib.rs:306`）/ `worker_tool_registry_with_base`（`src/lib.rs:328`）新增第 4 个参数 `inherited_roots: Vec<PathBuf>`（父会话下发的关联根，主根除外；空集即今天的单根 worker），把它并进 **FS 根集** `fs_roots = [worktree] + inherited_roots`（`src/lib.rs:339`）。**两个根集刻意分开**：`fs_roots` 进 FS 工具（`read`/`write`/`edit`/`glob`/`grep` 的多根校验），而 `git_writable_roots_for_worktree`（`src/lib.rs:1239`）产出的 git 内部目录**只**并入 shell 沙箱的额外可写根 `writable_roots`（`src/lib.rs:345`），**绝不**进 FS 根集——否则 `write` 能直写 `.git`（该约束写在 `src/lib.rs:355` 的注释里）。接线：`WorkerStart.extra_roots`（`yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs:97`）在 `start_with_provider_turn_gate` 里被取出并下传给注册函数（`src/lib.rs:766`）。ReadOnly 子任务只扩读、不注册写工具。验证：`cargo test -p yi-agent-subagent --lib coding_worker_gets_fs_tools_over_the_inherited_roots`、`--lib read_only_worker_inherits_roots_without_write_tools`、`--lib coding_worker_shell_sandbox_covers_the_inherited_roots`、`--lib fs_roots_stay_clear_of_the_git_roots_the_shell_sandbox_needs`、`--lib worker_start_hands_the_inherited_roots_to_its_fs_tools`（分别钉住 FS 工具覆盖关联根、只读不扩写、沙箱覆盖关联根、两集不混、`WorkerStart` 真到达 FS 工具）— [设计](../superpowers/specs/2026-10-17-linked-workspace-roots-design.md)

- [x] 陈旧 conversation root 的三分类自愈入口 `ThreadRoot::send_as_root` — 六个委派工具（七个 `send_as_root`
  调用点：application 与 worker 两套各有 spawn/send_message）不再各自
  `handle()` + 裸 `send_request`（那条路径**没人**处理失效），统一走
  `ThreadRoot::send_as_root`（`src/thread_root.rs:243`），按失败层分类：传输层
  （`is_liveness_error`，`src/binding.rs:332`，即 socket 没了）先 `binding.repair()`
  （`src/binding.rs:226`，单飞 + 推进 generation）再重读 `handle()` 重发一次；身份层
  （`is_stale_root_response`，`src/binding.rs:360`，即 socket 健在但 `session_id` /
  `root_task_id` / `capability` 在替换后的 daemon 里查不到，稳定返回 `NotFound` /
  `AuthorityDenied`）先丢缓存 root、再 `repair()`，然后 `Idempotent` 重发一次、
  `SingleShot` 返回 `stale_root_hint()`（`src/thread_root.rs:16`）让模型自己重试；
  业务拒绝原样返回、绝不重试。传输层分支**不能**直接 `handle()`：缓存 root 仍属当届
  generation，`attach()` 会短路返回 `Ok`，重发又打向同一个死 socket——这才是原来的 bug。
  `detach()`（`src/thread_root.rs:320`）与 repair 脱钩：缓存里没有属于当届 generation 的
  root 就直接返回，故「回收」不会把已退休的 daemon 冷启动回来。验证：
  `cargo test -p yi-agent-subagent`（87 lib + 14 e2e，含
  `detaching_a_retired_root_does_not_start_a_daemon`、`a_replaced_daemon_invalidates_the_cached_root`、
  `a_non_idempotent_call_reports_the_stale_root_instead_of_replaying`）—
  [设计](../superpowers/specs/2026-10-29-delegation-stale-root-self-heal-design.md)

- [-] `BringUpPolicy` 与受管 attach 分支（Task 11）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。`src/attach.rs::attach_managed_project_runtime`、`BringUpPolicy`、`tests/bringup_policy.rs` 均已不存在；委派只剩 embedded 的 `RuntimeBinding::managed` 自愈路径（`crates/yi-agent-subagent/src/binding.rs:88`），判据：`cargo test --all-features -p yi-agent-subagent`。
- [-] 外部 executor 代理层（原 Task 7）— **已移除（2026-11-29，Task 6）**：`src/executor/`（`factory`/`gate`/`protocol`/`proxy`/`serve`，共 2289 行）连同 `tests/executor_{bridge,gate,isolation}.rs`（9+5+6 条）一并删除；`InternalRuntimeAction::Executor`、`run_internal_executor`、`managed_runtime::{take_executor_control,run_executor_with_control,inherited_descriptor}` 同时删除。Phase 1 之后三端只走 embedded，worker 由 `DaemonAgentWorkerFactory` 在进程内执行，经继承 FD 跨进程跑 executor 的那条路径不再有生产调用点。判据：`test ! -e crates/yi-agent-subagent/src/executor`、`grep -rn "internal-runtime executor" yi-agent-rs/crates --include=*.rs` 零命中、`cargo test -p yi-agent-subagent`（150 lib + 18 + 10 全绿）— 设计 [简化 subagent 协议 spec](../superpowers/specs/2026-11-29-simplify-subagent-protocol-design.md)、[计划](../superpowers/plans/2026-11-29-simplify-subagent-protocol.md)

- [-] 委派工具常驻：会话内工具不再因准备失败消失 — **已移除（2026-11-29，Task 3）**：在按回合签发的 `SessionTurn*Tool` 与 `TurnSlot`/`ThreadDelegation` 删除后，会话内的委派工具只剩 `register_attached_root_tools` 一次注册（`attach` 成功即注册，失败则 `Notification::DelegationStatusUpdated { ready: false }` 报因），不再有 per-turn 的 token 准备/退役机制。判据：`grep -rn "register_session_turn_tools\|TurnSlot" yi-agent-rs/crates --include=*.rs` 只命中那条「这些符号必须不存在」的 guard 测试 — 设计 [简化 subagent 协议 spec](../superpowers/specs/2026-11-29-simplify-subagent-protocol-design.md)、[计划](../superpowers/plans/2026-11-29-simplify-subagent-protocol.md)
- [-] 移除客户端 `unconfirmed_turn` / `unclosed` 阻断闸门（2026-11-28）— **已随机制整体消失（2026-11-29，Task 3）**：该闸门本身删除正确，但它所在的 per-turn 会话委派层（`SessionHost` / `ThreadDelegation` / `TurnSlot` / `EndSessionTurn` 回执）已在协议简化中整层删除，故不再需要「关闭未确认不阻断开新回合」这一讨论。判据：`grep -rn "ThreadDelegation\|SessionHost" yi-agent-rs/crates --include=*.rs` 零命中 — 设计 [简化 subagent 协议 spec](../superpowers/specs/2026-11-29-simplify-subagent-protocol-design.md)、[计划](../superpowers/plans/2026-11-29-simplify-subagent-protocol.md)
**验证命令：** `cargo test -p yi-agent-subagent`（含 `binding::` 单测与
`application_tools_share_one_binding`；依赖真 socket 的 `probe_reports_healthy_on_status`
需在可 bind Unix socket 的环境运行）
- [-] 前台驱动被 `authority_denied` 拒绝时丢弃缓存授权（2026-11-27）— **已随前台驱动层整体消失（2026-11-29，Task 4/5）**：`refused_the_cached_authority` 与 `bind_foreground_driver` 一起删除（`bind_foreground_driver` 是它唯一的调用点）。判据：`grep -rn "refused_the_cached_authority\|bind_foreground_driver" yi-agent-rs/crates --include=*.rs` 零命中


## subagent stall 根因修复（2026-12-13）

- [x] 长工具调用期间保持 worker 存活（看门狗误判 stall） — `DaemonAgentWorkerFactory` 新增每实例 `tool_heartbeat_interval`（默认 `DEFAULT_IN_FLIGHT_TOOL_HEARTBEAT_INTERVAL = 60s`，`src/lib.rs:55`），每个 stream pass 建一个 `tokio::time::interval`（`MissedTickBehavior::Delay`，首拍立即消费），`select!` 里仅在 `!trace_tool_results.is_empty()` 时放行心跳并 `reporter.report_meaningful_progress()`；首次从空变为非空时 `reset()`，避免重叠工具调用饿死计时器。反自旋不变：`AssistantText` 与 `ToolResult { is_error: true }` 都不发 `MeaningfulProgress`。判据：`cargo nextest run --all-features -p yi-agent-subagent -E 'test(tool_call_reports_meaningful_progress_and_failed_tool_result_does_not) | test(in_flight_long_tool_emits_periodic_meaningful_progress_heartbeat) | test(assistant_text_without_in_flight_tool_emits_no_heartbeat)'`（3 passed；去掉心跳分支即超时红）。

## 子进程生命周期与进程组回收：Supervisor 插件子进程隔离（spec 2026-12-29-subprocess-lifecycle-reaping-design）

设计见 [子进程生命周期与孤儿回收设计](../superpowers/specs/2026-12-29-subprocess-lifecycle-reaping-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-29-subprocess-lifecycle-reaping.md) Task 4。

- [x] **Supervisor 插件子进程进程组隔离与整树回收（Task 4）** — `crates/yi-agent-supervisors/src/supervisor.rs` 在 spawn 时 Unix `setpgid(0, 0)`（Linux 加 `PR_SET_PDEATHSIG(SIGKILL)`），`stop()` 与 `Drop` 对 `-pgid` 发 `SIGKILL` 并 `wait()`，插件派生的孙进程一并回收（`daemon.rs` 的 detached daemon 不受影响）。判据：`cargo nextest run --all-features -p yi-agent-supervisors -E 'test(stop_reaps_plugin_grandchildren)'`

## Git 子目录会话工作区主根保真：`DaemonWorkspaceService` 保留 `workspace_path`（spec 2026-12-31-subdir-workspace-root-preservation-design）

设计见 [Git 子目录会话工作区主根保真修复设计](../superpowers/specs/2026-12-31-subdir-workspace-root-preservation-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-31-subdir-workspace-root-preservation.md)。宿主角（app-server / CLI）见 [yi-agent-app-server](./yi-agent-app-server.md) 与 [yi-agent-cli](./yi-agent-cli.md) 同一 spec 条目。

- [x] **子目录会话的原地 / 只读工作区 `path` 保持会话目录** — `DaemonWorkspaceService` 新增 `workspace_path: PathBuf`（`crates/yi-agent-subagent/src/lib.rs:660`，取 `canonical_or_self(&workspace)`；`repository_root` 仍取 `git rev-parse --show-toplevel`，非 git 时回退 `workspace_path`）；`in_place_workspace`（`:786`）与无 parent 的 `read_only_workspace`（`:768`）返回 `path = workspace_path`、`repository_root = 仓库根`，不再把 `path` 抬升到外层 git toplevel。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(in_place_and_read_only_workspaces_preserve_git_subdirectory) | test(a_workdir_outside_any_repository_is_still_accepted)'`（2 passed）— [spec](../superpowers/specs/2026-12-31-subdir-workspace-root-preservation-design.md) §3.1 · [plan](../superpowers/plans/2026-12-31-subdir-workspace-root-preservation.md) Task 1

## Subagent 工作区契约与重启恢复加固（spec 2027-01-01-subagent-workspace-and-recovery-hardening-design）

设计见 [Subagent 工作区契约与重启恢复加固设计](../superpowers/specs/2027-01-01-subagent-workspace-and-recovery-hardening-design.md)，计划见[同名 plan](../superpowers/plans/2027-01-01-subagent-workspace-and-recovery-hardening.md)。核心侧分类类型见 [yi-agent-core](./yi-agent-core.md)，spawn 预检与恢复探针见 [yi-agent-store](./yi-agent-store.md)。

- [x] **`spawn_agent` 工具描述声明工作区必须干净** — `crates/yi-agent-subagent/src/delegation_tools.rs:651` `workdir` 参数说明要求 `coding` 为干净 git worktree（`git status --porcelain` 为空，脏即被 spawn 拒绝，不自动 stash/commit），`:625` 顶层 `spawn_agent` 描述同步加 "clean" 以免两处漂移。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(delegation_tools)'` — [spec](../superpowers/specs/2027-01-01-subagent-workspace-and-recovery-hardening-design.md) §2.1 · [plan](../superpowers/plans/2027-01-01-subagent-workspace-and-recovery-hardening.md) Task 1
- [x] **`WorktreeError` → `DeliveryFailureKind` 单点映射，删除子串匹配 helper** — `crates/yi-agent-subagent/src/lib.rs:1096` `delivery_failure_kind`（`DirtyWorkdir|DirtyChild` → `DirtyWorktree`，`NoCommitsBeyond|EmptyDelivery` → `NoCommitsBeyondBase`，其余 → `Other`），`:737` `inspect_delivery_report` 用 `WorkerError::delivery(kind, err.to_string())`；删除 `is_dirty_delivery_error` / `is_empty_delivery_error`，`worker_launch.rs:507` / `:517` 改用 `error.is_dirty_delivery()` / `error.is_empty_delivery()`。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(delivery_failure_kind) | test(inspect_delivery)'` — [spec](../superpowers/specs/2027-01-01-subagent-workspace-and-recovery-hardening-design.md) §2.2 · [plan](../superpowers/plans/2027-01-01-subagent-workspace-and-recovery-hardening.md) Task 2
- [x] **只读子任务重启恢复跳过 Git HEAD/status 校验** — `crates/yi-agent-subagent/src/lib.rs:613` `recovery_context_for_workspace` 对 `ChildWriteMode::ReadOnly` 提前返回（不跑任何 git 探测、`worktree_lease: None`、`checkpoint_json = {"kind":"read_only_checkpoint"}`、保留 `workspace_lease_id` 与 `tool_state_json`）；`:1214` `validate_recovery_context` 在 `checkpoint["kind"] == "read_only_checkpoint"`（`:1233`）时跳过 worktree lease 与 Git HEAD/status 比对，仅校验工作区目录存在（`canonicalize`）与工具清单（`validate_recorded_tools`，`:1308`），且返回的 attestation 仍保留 `kind: read_only_checkpoint`（否则 `attest_recovery_gate` 覆写 `attempts.checkpoint_json` 后第二次重启会误判冲突）。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(read_only_task_recovers_after_git_head_and_status_change) | test(coding_task_still_blocks_on_recovery_conflict_after_git_change) | test(read_only_checkpoint_still_fails_when_workdir_missing_or_tools_changed) | test(read_only_attestation_still_attests_on_the_next_restart)'`（4 passed）与 `just test-crate yi-agent-subagent` — [spec](../superpowers/specs/2027-01-01-subagent-workspace-and-recovery-hardening-design.md) §2.3 · [plan](../superpowers/plans/2027-01-01-subagent-workspace-and-recovery-hardening.md) Task 3
