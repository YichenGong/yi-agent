# yi-agent-subagent（共享子 Agent 运行时装配）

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
  `cargo test -p yi-agent-subagent --test attach_delegation`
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

- [x] `BringUpPolicy` 与受管 attach 分支（Task 11） — `src/attach.rs::attach_managed_project_runtime`：与 embedded 路径共用同一个 `AttachApplicationRoot` 请求（`attach_to_answer`），差别只在**谁也不拥有 daemon**——`embedded_daemon: None`、`for_daemon_ownership(..., false)`，所以客户端退出带不走 runtime；这正是受管模式存在的理由。`VersionChoiceRequired` 与 `ManualActionRequired` 都转成带说明的 `AttachFailure`（「必须显式切换或暂用」），不当成可重试的偶发错误。`BringUpPolicy::default_for_build()` 刻意仍为 `Embedded`：受管路径端到端验证（Task 18）之前切默认，等于让每个用户当测试。判据：`cargo test -p yi-agent-subagent --test bringup_policy`（3 passed，含 `the_default_path_is_still_the_embedded_one`）；`cargo test -p yi-agent-subagent`（100 lib + 集成全绿）
- [x] 按客户端隔离的 worker executor（Task 7）— `yi-agent-rs/crates/yi-agent-subagent/src/executor/`。四件事各自防一种具体的错：**① 进程边界**（`serve.rs`、`proxy.rs`）：worker 不再跑在 daemon 线程里。daemon 经继承的私有 FD 向 sibling executor 发 `Start`，事件回传，回收时杀整个进程组——线程忽略 cancel 令牌后无法强停，进程组可以。**② 一次只发一个 Start**（`ExecutorProxy::send_start`）：`(command_id, generation, owner, task)` 重复即 `AlreadyExists`；重连不得重放，否则同一 attempt 跑两遍、客户端付两份钱。**③ 事件如实回传**（`factory.rs::apply_event`）：`Worker`/`Watchdog`/`Trace` 逐 variant 映射后投进与本地事件**同一个**队列（`WorkerHandle::report_transported_event`），`Completed` 不等于 `Stopped`——停止证明仍只由 executor 自己的 observer 在 join 之后发出。**④ gate 不阻塞读循环**（`ClientExecutor::run`）：provider turn 的 acquire 可能排队到全局限额腾出，而读循环是 Cancel 与 `Stopped` 的唯一通路，因此 gate 应答在独立线程用 `answer_gate_for`；排队期间 attempt 已结束则当场丢弃 permit 并回 `Denied`（`a_late_grant_for_a_finished_attempt_is_released`），通道关闭时 `fail_all` 唤醒等待者而不是永久 park。**⑤ 准入先于进程**（`factory.rs` 的 `ExecutionAdmissionCheck`）：被 guardian 拒绝的 client 不会先起一个它永远用不上的 executor。关键判据：`cargo test -p yi-agent-subagent`（100 lib + 16 attach_delegation + 9 executor_bridge + 5 executor_gate + 6 executor_isolation），其中 `two_executors_share_one_global_limit` 用两个真实 executor 证明限额不被进程边界乘倍，`a_queued_turn_does_not_delay_a_cancel` 在**同一** executor 的两个 attempt 上钉住读循环不被 gate 阻塞，`a_worker_that_ignores_cancel_is_stopped_only_by_killing_its_executor` 用忽略了 `TERM` 的真实 shell 与后台子进程证明整组回收 — [设计](../superpowers/specs/2026-11-02-shared-daemon-lifecycle-and-upgrade-design.md)、[计划](../superpowers/plans/2026-11-02-shared-daemon-lifecycle-and-upgrade.md)

- [x] 委派工具常驻：会话内工具不再因准备失败消失 — `src/delegation.rs` 的
  `install_turn_tools` 先 `remove(DELEGATION_TOOL_NAMES)` 再**无条件**注册五个
  slot 绑定工具，返回 `Option<DelegationFailure>` 只用于 `DelegationStatusUpdated.ready`；
  `src/turn_slot.rs` 的 `TurnSlot` 每回合新建、`OnceLock` 保证一回合只建立一次
  （失败也缓存到回合末，避免重放 `begin_session_turn` 这类写）。准备失败后用调用
  惰性建立的 turn 同样会在回合末退役：`session_spawn_always_available_lazily_established_turn_is_retired_on_a_failed_prepare_turn`
  （`tests/attach_delegation.rs`，真实 daemon；实测跳过退役即变红）。验证
  `cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available)'`

- [x] 移除客户端 `unconfirmed_turn` / `unclosed` 阻断闸门（2026-11-28）— `SessionHost`
  不再因 `EndSessionTurn` 丢回执而 latch `unclosed`（`src/session_delegation.rs`：字段、
  `begin_turn` 开头的检查、`has_unconfirmed_turn`、`end_turn`、`close_turn` 全部删除，
  `finish_turn` 只做「本地先关 + 尽力通知 + 返回错误供日志」）；`ThreadDelegation` 同样
  删除 `unconfirmed_turn` 与 `confirm_previous_close`，改为非阻塞的
  `flush_unrecorded_stop`（`src/delegation.rs`），`TurnSlot::new` 的准备闭包改调它
  （`src/turn_slot.rs`）。**为什么不需要闸门**：`turn.close_locally()` 在发 IPC 之前就
  同步封死旧回合的工具写权限，daemon 的 `begin_session_turn` 又会用新 capability 原子
  覆盖旧回合（旧凭证的写入被 `StaleTurn` 拒），两重保护无条件成立，所以「上一回合关闭
  未确认」不构成开新回合的理由。收益：`turn_driver` 直接调 `prepare_turn` 时不再因一条
  丢掉的回执弹出虚假的 `delegationStatus { ready: false }`，daemon 重启后也不会被永久
  卡死。`unrecorded_stop` 的补报语义完整保留。判据：
  `session_spawn_always_available_unconfirmed_close_does_not_block_next_prepare`、
  `session_spawn_always_available_slot_establishment_recovers_after_unconfirmed_close`、
  `session_spawn_always_available_unregistered_turn_close_failure_does_not_lock_out_next_turn`、
  `session_spawn_always_available_rejected_close_does_not_block_next_prepare`
  （`tests/attach_delegation.rs`；第 1、3、4 条覆盖传输断连 / 登记失败补偿 / 拒绝回执三条路径且在把闸门加回去时变红，第 2 条覆盖 `TurnSlot` 端到端恢复）；验证
  `cargo nextest run --all-features -p yi-agent-subagent`（298 passed）—
  [spec](../superpowers/specs/2026-11-28-remove-unconfirmed-turn-gate-design.md) ·
  [plan](../superpowers/plans/2026-11-28-remove-unconfirmed-turn-gate.md)

**验证命令：** `cargo test -p yi-agent-subagent`（含 `binding::` 单测与
`application_tools_share_one_binding`；依赖真 socket 的 `probe_reports_healthy_on_status`
需在可 bind Unix socket 的环境运行）
- [x] 前台驱动被 `authority_denied` 拒绝时丢弃缓存授权，下一轮 attach 重新 broker（2026-11-27）— 判据 `refused_the_cached_authority`（`crates/yi-agent-subagent/src/thread_root.rs`）只把 `Rejected(AuthorityDenied)` 当作「凭据不再被接受」，命中即在 `bind_foreground_driver` 里 `revoke_thread`；`Transport`/`Protocol` 不丢。验证：`cargo test -p yi-agent-subagent --lib only_a_refusal_costs_the_conversation_its_cached_authority`（变异：放宽成 `Rejected(_)` 即红）。

