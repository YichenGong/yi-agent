# Bug 列表

- [ ] Process 受管 waiter/kill 句柄竞争（源码审查，2026-11-16；尚未做 guardian barrier 实测）— `process/manager.rs::spawn_waiter` 在 managed `try_exit().await` 期间 take 掉唯一 child，kill 可能看到空句柄并先报 Killed；改为 clone watcher 的方向需用阻塞 TryWait 响应的真 guardian 回归证明 kill 返回时已完成整组终止。不得靠伪造本地 child 状态宣称复现。[证据](testing/process-tools-audit-2026-11-16.md#additional-audit-findings-not-fixed-in-this-patch)。
  **注（2026-11-29，remove-managed-runtime Phase 3/4）**：本条描述的受管运行时（guardian / managed channel / `managed_production_integration` / `managed_attach_authority`）已整体删除，所述代码不再存在；保留原条目作为历史记录，未标记为已修复。

- [ ] Process 受管 IPC 错误被当作退出、终止错误未回报（源码审查，2026-11-16）— `process/manager.rs::SpawnedChild::try_exit` 把 managed `Err(_)` 映射为 `Some(None)`；`terminate` 忽略 guardian 终止错误。IPC 失败不等于进程退出，需明确状态/错误传播政策并通过失效 guardian channel 回归验证，不在本轮参数兼容 patch 内推断修复。[证据](testing/process-tools-audit-2026-11-16.md#additional-audit-findings-not-fixed-in-this-patch)。
  **注（2026-11-29，remove-managed-runtime Phase 3/4）**：本条描述的受管运行时（guardian / managed channel / `managed_production_integration` / `managed_attach_authority`）已整体删除，所述代码不再存在；保留原条目作为历史记录，未标记为已修复。

- [ ] 桌面 ProcessDetail 终止失败无 catch、确认按钮不能重试（源码审查，2026-11-16）— `desktop/src/components/ProcessDetail.tsx` 的确认回调在设 submitted 后 await `onKill`，失败跳过关闭且无 rejection 处理；App callback 只有 try/finally。完成判据：加入失败后显示错误且可重试的真实组件测试，消除未处理 promise rejection；尚未实现。[证据](testing/process-tools-audit-2026-11-16.md#additional-audit-findings-not-fixed-in-this-patch)。

- [ ] Session 仍可能内容不全、切出去再切回来才显示更多正文或状态（2026-11-08）。本轮独立复现了历史窗口补页停顿和 cold running 会话被 live 游标跳过旧历史；验证了切回补正文/摘要的机制，队列满丢帧有代码证据但未证明用户现场发生。首次补偿异常已观察，唯一根因仍需判别性用例。修复方向及完成判据见 [spec](superpowers/specs/2026-11-08-session-completeness-repair-design.md) §4–§8（D01–D09、S01–S12、R01–R05），证据见 [诊断记录](superpowers/reports/2026-11-08-session-completeness-diagnosis.md)。**Spec 已完成三轮复核并修订为 rev2，配套 [数据 Plan](superpowers/plans/2026-11-08-session-completeness-repair-impl.md)、[显示 Plan](superpowers/plans/2026-11-08-session-display-convergence-impl.md)、[复核记录](superpowers/reports/2026-11-08-session-completeness-spec-review.md) 已写出；未修代码、未部署**；以下旧 spacer/窗口 owner 缺陷不反勾、不替代本轮验收。

- [ ] P3 桌面端 `vitest run` 偶发以 rc=1 退出但全部用例通过（`Errors 2 errors`，`Uncaught Exception: ReferenceError: window is not defined`）。**根因**：`src/hooks/usePluginDemand.test.tsx` 里 `usePluginDemand.ts:132` 的 `setTimeout(() => setAttempt(...), retryMs)` 在**测试环境拆除之后**才触发：定时器没被 `clearTimeout` 收掉，jsdom 已销毁，`requestUpdateLane` 读 `window` 抛错。**判别证据**：在主仓库基线提交 `fc22022b` 上连跑 5 次，1 次复现同一文件同一错误（`Errors 1 error`）——与本轮任何改动无关，是既存 flake。**影响**：用例本身全绿，但 CI `just desktop-check` 会因此判红，属非阻塞但会误导的噪声。**待修方向**：在 `usePluginDemand.test.tsx` 用 fake timers 或 `afterEach` 清理未决重试定时器（并把 `retries`/`attempt` 的定时器存进 ref 供清理）。未在本次提交中处理。

- [ ] iOS 远程配对页已有相机画面，但识别二维码时黑屏（2026-11-07 用户报告）。已确认生命周期缺陷：`desktop/src/lib/qrScanner.ts:131–133` 命中即停轨道；`PairingScreen.tsx:151–173、183–191` 在兑换结束前保留黑色全屏扫码层；`QrScanner.tsx:14–19` 依赖每次渲染新建的回调导致相机重启。本地真实组件 + 模拟相机/解码、pending 兑换验证：取流 1→2 次，旧轨道已停、覆盖层仍在且无可见进度；未验证真机 WebKit 黑画面或 App 崩溃。已写 [修复 spec](superpowers/specs/2026-11-07-ios-qr-recognition-black-screen-design.md)、[实施 plan](superpowers/plans/2026-11-07-ios-qr-recognition-black-screen-impl.md) 与 [多轮审查记录](superpowers/reports/2026-11-07-ios-qr-recognition-spec-review.md) · [plan 审查记录](superpowers/reports/2026-11-07-ios-qr-recognition-plan-review.md)，当前无未解决审查意见，**未实现、未做真机验收**。完成判据：spec §6 A01–A18（含真实组件回归、无效码不停流、重复兑换守卫与旧回调隔离）及 §7 I01–I07；不以历史“扫码启动失败”修复替代本项。

- [ ] P1 看板查询持续/间歇“无法读取”：插件 `superpowers-kanban-ipc/src/server.rs` 对 macOS 继承 `O_NONBLOCK` 的 accepted socket 直接 `read_until` / `write_all`，请求未到或回复背压时 `WouldBlock` 提前关闭连接。现场延迟 30ms 请求 12/12 断管；小回复经 daemon 12/12 成功，大回复 12/12 `validation`，直连非空回复截断于 8192 字节。独立 macOS 实验复现非阻塞继承与部分写；当前 11 张可见卡回复下界 8392 字节。仅完成[修复 spec 与自检](superpowers/specs/2026-11-03-kanban-query-io-design.md)，未实现/未部署；完成判据为该 spec §7 A01–A15 与 §8，含 poll 等待、统一 deadline/停止、有界完整帧、回退必红及真实 daemon 大回复验收。过去每次短暂闪现没有逐次日志归因，不以本项替代所有网络故障排查。

- [ ] P2 看板 running 卡误报“会话已经不在”：2026-11-03 现场两卡 `observations.json` 为 alive=false，但当前 sidecar 持有同 ID writer lock，meta/jsonl/partial 均仍存在。根因：`server/driver/tick.rs` 只刷新进程内 DriverState 已登记子集，重启后普通 RPC 恢复的热会话未被重新发现；插件 `service.rs::write_observations` 将未上报旧 ID 写为 false；桌面把“未观测到”错误表述为“已不存在”，把轮询时间表述为“最后活动”。根因调查、三轮 [spec](superpowers/specs/2026-11-03-kanban-stale-observation-design.md) 复核与 [plan](superpowers/plans/2026-11-03-kanban-stale-observation-impl.md) 已完成；**修复代码已全部落地并通过全部 mock 门禁**（宿主完整 `loaded_threads` 快照、插件严格解析与归一化、前置落盘后才消费回报、三态投影与诚实文案、租约/合并安全回归），**唯隔离实例真机验收未跑，故不勾完成**。证据表见 [plan 的 K1–K17 证据表](superpowers/plans/2026-11-03-kanban-stale-observation-impl.md#k1k17-证据表2026-11-03)。完成判据：spec K1–K17，包含空 DriverState + 已恢复热会话的真 tick 回归、冷会话诚实文案、旧协议兼容及租约/合并安全测试。

- [ ] 当前一些测试需要手工测试验证，无法自动化验证
- [ ] 命令行需要输入密码的话，TUI会出现显示故障。
- [ ] 我希望在运行的时候能够切换模型。目前看起来没什么选择
- [ ] 如果输入框输入的是一个路径开始的内容。系统会把他当成slash command，然后会反馈说“未知命令”
- [ ] 当遇到一系列的待确认项的时候，最好有进度条。
- [ ] 出现多次连续自动压缩的情况
- [ ] subagent 如果一直不停。怎么办。
- [ ] 权限被拒的工具只发 `ToolResult` 无 `ToolCall`，app-server `translate` 层按未知 id 丢弃，UI 看不到该次拒绝（待 C5 处理）
- [ ] app-server `render_content` 不截断工具输出，超大工具结果可能超过 `MAX_FRAME_BYTES`（1MB）导致客户端拒收该帧
- [ ] IPC 集成测试在 Linux CI 上无法覆盖 `accept` 继承 `O_NONBLOCK` 的平台差异（`ci.yml` 跑 `ubuntu-latest`，而 `release.yml` 已有 `self-hosted` Mac runner）；此类平台相关缺陷会继续漏网
- [ ] app-server 解析失败/传输错误响应使用 id 0，而 JSON-RPC 2.0 要求 id 为 null；RequestId 需支持 Null 变体
- [ ] 基于superpowers的skill，按道理是先写spec再写plan，最后再去实现。但是当前会遇到先完整实现一遍，确认没问题了之后再去写spec和plan的情况。这个有点本末倒置了。这个应该是模型的问题而不是skill的问题？但是这个问题在相同的模型情况下，claude code里面就没有出现。
- [ ] 检查 OS 沙箱 状态。
- [ ] slash可用命令这部分，细节不详。
- [ ] 中文对话着对话着就开始说英文。这个应该是模型的问题。
- [ ] 对话过程中，实现细节信息太多，对用户的描述更应该说实现之上的抽象的设计内容。
- [ ] 桌面侧栏目录组右键「New thread here」在目录失效（`exists:false`）时未禁用，点击会拿到 server `-32602` 错误而非置灰（`desktop/src/components/ThreadSidebar.tsx` 组头菜单只按 `busy` 禁用）
- [ ] 如果遇到 entry too big问题。当前没有办法维持上下文，也不能compact（因为compact依赖合理上下文长度）。遇到这个情况只能丢弃session重来。
- [ ] `compact_tool_budget_tokens` 默认值不一致：`agent.rs:118` 与 `runtime/config.rs:357` 为 `12_000`，但 `yi-agent/src/main.rs:1568` 覆写为 `4096`。非阻塞，但属潜在意外，需确认哪一个是期望默认。
- [ ] 长会话性能：远程客户端不做 delta 合并（**第五项，本 spec 明确未做**）。服务端只在「存在订阅客户端」时合并逐字流（`yi-agent-app-server/src/server.rs:4482` 的 `hub.has_subscribed_clients()`），而**桌面端恒不订阅**（订阅由 `isRemoteClient()` 门控，`desktop/src/App.tsx:566`），故每个 provider 文本块发一帧——实测 1 字节 delta 的帧为 162 字节（162 倍放大，复现：`cd desktop && node scripts/perf/wire.mjs`）。它改的是**帧边界与时序**（非「越用越慢」），故从 [长会话性能 spec](./superpowers/specs/2026-10-18-long-session-perf-design.md) §8.1 单列出来待办；触发条件：需要压缩桌面/手机帧数与流量时，把合并条件从「存在订阅者」改为「存在任何客户端」，并逐一核对 `broadcast.rs` 的「无订阅者时等价于全广播」字节不变承诺与相关断言。
- [ ]  希望有一个kanban能自动按照已经写好确认的spec 和 plan顺序执行。
- [ ]  当前的文件变更，希望在同一个窗口里边就能看到它的变化，而不是需要去另外一个APP里边去找。
- [ ] new thread 理论上可以打开ssh 链接的云上面的内容。交互逻辑可以参考VSCode逻辑。分本地还是ssh，ssh也可以开对应目录。
- [ ] Mac desktop app 的设置界面需要补充。

- [ ] 手机端从竖向转到横向（收缩方向）时，会话贴底仍差约 174px 且不自愈（`ChatView` 的贴底改用 `useStickToBottom` 后，竖→横→竖的主场景已精确贴底，但**单方向收缩**残留此偏差）。真实引擎实测（无头 Chrome + 真实 `dist` CSS + 真实打包的 `useStickToBottom` + 关 scroll anchoring 模拟 WKWebView）：竖（贴底 `scrollTop` 13333）→横，稳定值恒为 8693，而底部应为 8867，差 174px；等待 3s 不自愈。推断：高度变化时的单帧 `requestAnimationFrame` 早于内容变矮后的 `scrollHeight` 重排完成，`scrollTop = scrollHeight` 写入的是一个偏大的旧值、随即被 clamp 到当时（尚未收缩到位）的最大值。jsdom 无布局，此残留**无自动化覆盖**。相关修复见 `desktop/src/lib/useStickToBottom.ts` 及设计 [2026-10-11-chat-anchor-on-rotate-design.md](superpowers/specs/2026-10-11-chat-anchor-on-rotate-design.md)。可能方向：在 rAF 之后再补一次贴底（或等两帧 / 用 `ResizeObserver` 的后续回调收敛），并补一条能在真实引擎跑的回归。非阻塞。）

- [ ] 【方向性】看板合并希望改为**在开发会话里由模型执行**，而不是插件用裸 git 命令直接合——「用模型合并会灵活一些」。现状是**两条互不相通的路**，且当前契约与本诉求**正好相反**：(A) **插件裸 git 自动合并（仍活着）**——daemon 每个 tick 调 `service.merge_next()`（`plugins/superpowers-kanban/crates/superpowers-kanban-runner/src/main.rs:840`），它在 base 工作树里直接合（`service.rs` `merge_next()` → `merge::run()`：`git -C <base_wt> merge --no-ff <source> -m "merge <source> into <base> (kanban)"`），遇冲突/脏/失败一律收成 `NeedsYou`（即上一条 bug 的现场）。(B) **会话驱动（只有收尾、没有执行）**——「名额」路径 `merge_request`/`merge_finish` **只由 CLI/skill 调用，宿主从不自动调**（`service.rs:488` 注释原话：「只有 CLI/skill 会调 merge_request，宿主从不自动调」）；app-server 侧确已定义 `CardAction::RequestMerge`（`yi-agent-rs/crates/yi-agent-app-server/src/card_scheduler.rs:35`），但其语义是「卡处于 `merging` 且其会话已空闲 → 宿主**代调 `merge_finish` 收尾复核**」（`card_scheduler.rs` 的 `run_once` 分支），**并不驱动模型去合并**。更关键：卡片会话首轮的 objective **明文禁止模型合并**——`objective_for()` 产出 `… then superpowers:finishing-a-development-branch to present the integration options to the user. **Never merge yourself.**`（`card_scheduler.rs`），即今天的契约是「模型只出选项、插件用裸 git 合」。诉求的实测支撑：本次 text-completion 卡的合并，需要先判断出「挡住合并的是一个与本卡无关的未跟踪文件」、把它 **stash → 合并 → pop 复原**（并 `cmp` 校验逐字节相同），再走名额 + `merge --no-ff` + `merge_finish` 复核——这一串判断与善后是裸 git 的「拒/合」两态分支**结构上做不到**的。建议方向：(1) 把 `merge_next()` 的裸 git 自动合并**退役**（如同 `ffd6e8f7` 退役自动派生合并卡那样），改为插件把「该卡待合并」交给宿主；(2) 宿主向**该卡的开发会话**发一个「执行合并」的 turn（取代 objective 里的 `Never merge yourself`，或作为该会话的后续 turn），由模型在**已 checkout 的 base 工作树**里合并——脏/未跟踪文件、冲突、源分支分叉都按上下文判断与善后，且**每一步都在可见会话里**，可追问、可干预；(3) 模型合并完仍调 `merge_finish`，由插件用 git **复核**（保住「合并以 git 事实为准、模型自述不作数」这条不变量）；(4) 名额（`merge.lock` + 卡片 `Merging` 状态）保留，只是持有者从插件进程变成那个会话的合并轮。待确认：迁移期是否保留 `merge_next` 作兜底（例如会话不可用时）。

- [ ] **客户端状态协商 · 真机三判据待人工验证**（`feat/client-state-negotiation` 分支，spec §10 测试 19-21）。以下三条依赖**真实 iOS 设备 + 中继**，无法自动化，尚无实测结论；代码侧的等价不变量已由单元/集成测试覆盖（列在每条后面），但真机链路（WKWebView + `wss://relay` 桥接）未跑过。验证者需在真机上确认：
  1. **clear 后手机重连必须整段刷新** —— 桌面 `thread/clear` 一个会话 → 手机重连 → 手机屏上**不再**残留清空前的任何内容（spec §1.2 那条「永不清理」的缺口）。代码侧等价覆盖：`cargo test -p yi-agent-app-server --lib clearing_a_thread_bumps_its_content_epoch`、前端 `vitest run src/App.test.tsx -t "drops the ghost content"`。
  2. **running 会话重连时先见「正在同步…」** —— 桌面正在跑一个 turn → 手机重连该会话 → 先出现「正在同步…」、此期间发送被拦；补完自动转正常、提示消失、发送放行。代码侧等价覆盖：`vitest run src/App.test.tsx -t "until its catch-up lands"`、`-t "converges out of syncing even when the catch-up fails"`。
  3. **两端并存不产生 stale_context** —— 桌面与手机同时正常使用（一端跑 turn、一端发消息、交替切会话），全程**不出现** `stale_context`（§7.2「落后放行」的现场验证）。代码侧等价覆盖：`cargo test -p yi-agent-app-server --lib turn_start_with_an_anchor_behind_the_tail_is_accepted`。
  实测通过后把本条改为 `[x]` 并补上「实测环境 + 结论」；若失败，按 `docs/bug-list.md` 既有格式补一条带根因的 bug。

- [ ] 进程环境里残留 `MODEL_API_KEY` 会硬性阻断启动，即使 `~/.yi-agent/models.json` 里已有可用模型（根因：`yi-agent-runtime/src/config.rs:266-277` 的「整包注入」判定把**任意**一个模型键的出现都当作注入意图，然后要求 provider 与 api_key **同时**给全，否则 `bail!("incomplete model override...")`。而 `MODEL_API_KEY` 是 README 旧快速开始教用户 `export` 的变量，一旦写进 shell 配置就会长期残留；此时 `model_injected` 为假、`injection_present` 为真，加载器在 `resolve_effective` 读清单**之前**就 bail，清单里的 key 永远没有机会生效。实测（release 二进制、`models.json` 完整、临时 `HOME`）：`HOME=$T MODEL_API_KEY=sk-ant-stale yi-agent app-server` 直接 `Error: incomplete model override: provide both provider and api_key (got provider=false, api_key=true)`，去掉该变量即正常握手；`yi-agent run` 与交互式 TUI 同样受影响。这与「清单是模型设置唯一真相源」的设计直接冲突：清单已配好时，零散残留的模型环境变量不该能废掉一台可用机器。定位：`cargo run -p yi-agent -- app-server` 配上面 env；修法建议见下——(1) 清单能解析出可用条目时，把「整包注入」判定降级为忽略孤立的模型键（记一条 warn，不 bail）；(2) 或把 `injection_present` 收窄为「provider 或 model 出现」——单独 key 不构成整包意图；(3) 无论哪种都要保留「provider/key 给了一半」的真错报错（那是用户显式覆盖的笔误）。属实测确认、尚未修

- [ ] `settings.json` 的空壳分组清理写死了组名，与 `FIELDS` 不同源（发现于 2026-11-01 修 web 设置页时的同源排查，未在本轮处理）。根因：`write_to` 清理「只剩空对象」的分组时遍历的是硬编码数组 `["agent", "compact", "startup"]`（`yi-agent-rs/crates/yi-agent-runtime/src/settings.rs:509`），而分组的唯一真相源是 `settings::FIELDS` 里的 `group` 字段。往 `FIELDS` 里新增一个分组后，该组被清空时会留下 `{"foo":{}}` 这类噪音——不报错、不影响读写，只是文件越来越脏，且与「删掉空壳」这段注释的意图相悖。修法：组名从 `FIELDS` 派生（`FIELDS.iter().map(|f| f.group).collect::<BTreeSet<_>>()`）再遍历，不另写一份。判据：新增一条单测——往 `FIELDS` 注入一个只含该新组的空操作写入后，断言 `settings.json` 里不出现该组的空对象；把遍历改回硬编码数组即红。影响面：仅丑，不影响功能。

- [ ] P3 `just ci` 偶发：`yi-agent --test managed_production_integration` 的 `quitting_one_frontend_leaves_the_others_work_running` 失败（A06：一个前端退出后不得回收别的前端的进程）。
  **定性：并发 flake，非逻辑错误。** 单独跑 **3/3 通过**（14.68s / 14.35s / 14.65s，`cargo test -p yi-agent --test managed_production_integration quitting_one_frontend_leaves_the_others_work_running`），每次远低于用例自己的 60s 预算；只在 `--workspace` 全量并发时命中，属既有 flake 而非本轮改动引入（本轮图片修复未触及 lifecycle/lease/reclaim 任何代码）。
  **触发形状：** 该用例是重型集成测试——会真的拉起 TUI（pty）与 headless 两个前端、两个 mock tool-calling 网关，并按**事实**等待 `await_two_owners_in_journal`（60s 预算）与 `wait_for_reclaim(..., RELEASE_BUDGET)`。全量并发时 guardian 记账与进程回收被其它 5000+ 用例挤占 CPU，等待预算用尽即断言失败。它的失败信息本身已经区分了「TUI 偷了 run 的工作」与「run 自己停了」，所以红的时候看 `failures`/`run_alive` 字段即可判定是不是预算耗尽。
  **未做：** 未改等待预算、未加串行标记。把预算调大只会掩盖问题并拖慢全部 CI；真要收敛应把它挪到独立的串行 profile（`just ci` 之外的重集成入口），那是独立决策，不在本次范围。复现只需全量并发跑几次；定性只需上面那条单跑命令 3/3 通过。
  **注（2026-11-29，remove-managed-runtime Phase 3/4）**：本条描述的受管运行时（guardian / managed channel / `managed_production_integration` / `managed_attach_authority`）已整体删除，所述代码不再存在；保留原条目作为历史记录，未标记为已修复。

- [ ] P3 `yi-agent-store::runtime_ipc a_wait_longer_than_the_client_deadline_still_completes` 在高负载全量的 `just ci` 里偶发失败（2026-11-27 发现）。
  **定性：时序余量不足，不是等待逻辑回归。** 失败断言是 `this test only proves anything if the wait crossed the old bound: 26.759109292s`——它要求实测等待**超过 30s**，而这次只等到 26.76s。同一环境下单独跑该用例 `PASS [31.293s]`，说明等待本身能跨过旧上限；差值来自负载抖动。
  **机制：** 用例靠 `std::thread::sleep(31_000ms)` 让子任务在旧上限之后才上报完成，再用 `elapsed > 30s` 断言等待确实跨过了旧边界（否则这条用例证明不了任何东西）。31s 与 30s 之间只有 1s 余量，而全量并发（本机 18 核、load average 28+，Chrome 占满核）下时钟与调度抖动足以把 31s 的 sleep 与等待完成挤到 26.76s 同一侧，断言随即失败。
  **未做：** 未调大余量、未加串行标记。真收敛应把「供应商上报时刻」从真实 sleep 改成可控的注入点（让子任务完成时刻由测试显式驱动，而不是睡 31 秒），那是独立改造，不在本次范围。判定方法：单独跑 `cargo nextest run --all-features -p yi-agent-store -E 'test(a_wait_longer_than_the_client_deadline_still_completes)'` 通过即属本条。

- [ ] P3 `yi-agent-app-server` 全量 lib 测试（1500+ 用例）偶发 1~3 个 ws/turn 用例失败，且每次失败集合不同。
  **定性：并发 flake，非逻辑错误。** 实测四轮全量（`cargo test -p yi-agent-app-server --lib`）的失败集合互不重叠：`resume_append_rolls_back_only_its_own_placeholder`、`a_failed_append_still_records_the_completion`、`a_pair_code_minted_by_another_instance_redeems_over_the_ws`（同一轮 3 个）→ 只有 `resume_append_rolls_back_only_its_own_placeholder` → 只有 `a_pair_code_is_redeemed_over_the_ws_and_yields_a_usable_token` → 全绿。**失败集合逐轮漂移本身就是并发 flake 的判别证据**：真缺陷会稳定复现同一组。
  **单跑对照（逐条实测）：** `cargo test -p yi-agent-app-server --lib -- <test_name>` 每条 **3/3 通过**（0.50~0.51s），带与不带继承的 `YI_AGENT_LOCAL_MANAGEMENT` 均通过。ws 用例的失败形态是 `transport error while waiting for the initialize response: Protocol(ResetWithoutClosingHandshake)`（`src/test_support.rs:54`）——握手期间对端连接被重置，典型的高负载下 accept/握手竞态，不是断言逻辑错。
  **触发形状：** 这些用例都真的开 ws 监听、走完整 initialize 握手或拉起 driver；全量时 1500+ 用例共享线程池，握手窗口被挤占即重置。**未做**：未加串行标记、未调超时。收敛应走独立串行 profile（`just ci` 之外的重集成入口），属独立决策。判定方法：全量红了先看失败集合是否与上一轮相同——相同才值得查代码。

- [ ] P1 App subagent 启动与端到端恢复尚未闭环 — [2026-11-09 修复 spec](superpowers/specs/2026-11-09-app-subagent-startup-repair-design.md)、[实施 plan](superpowers/plans/2026-11-09-app-subagent-startup-repair-impl.md)、[多轮自审记录](superpowers/reviews/2026-11-09-app-subagent-startup-spec-review.md)、[plan 源码复审](superpowers/reviews/2026-11-09-app-subagent-startup-plan-review.md)（2026-11-11 已在隔离分支补充稳定 root 重连、客户端撤销准入、owner 隔离、managed 装配失败显式报错与桌面准备/重试提示；见[本轮计划](superpowers/plans/2026-11-11-desktop-subagent-reconnect-repair.md)。桌面 2919、native 292、store 598、lifecycle 149、app-server 1637 条测试通过；最终完整 CI 6442 passed / 41 skipped，真实 managed sidecar 首次及历史重开后的 child shell/wait 均通过。隔离 App 窗口验收仍需辅助功能授权，正式 App 未替换）。范围：统一有效 bring-up policy 与所有 embedded 自动启动入口；阻止 managed 宿主中的远程 plugin/install 恢复旧自愈；存量 daemon 选择与当前 daemon 认证就绪；让准备失败可见。完成判据：spec A1–A11 有适用验证证据，真实 App 完成 `spawn_agent → 子代理 echo hello → wait_agent`，不得用 CLI 或 `_shell/prepare` 成功替代。用户要求不得自行合并。
  **注（2026-11-29，remove-managed-runtime Phase 3/4）**：本条描述的受管运行时（guardian / managed channel / `managed_production_integration` / `managed_attach_authority`）已整体删除，所述代码不再存在；保留原条目作为历史记录，未标记为已修复。

- [ ] 看板面板长时间显示「看板不可用 / `plugin-b16a6326f33a64c5.sock: cannot connect to the query socket at …: Connection refused (os error 61)`」，用户报告「持续了很久，后来又自己消失了」（2026-11-27 现场定位，**未修复**）。

  **现象与归属判定。** 这条文案的唯一组装点是 `yi-agent-app-server/src/kanban_rpc.rs:88`（`format!("{}: {error}", socket.display())` 包住 `yi-agent-supervisors/src/query_client.rs:83` 的 `QueryError::Connect`），调用链是 `desktop/src/App.tsx:4028` → `ProjectKanban` → `useKanbanBoard`（5s 定频轮询，`useKanbanBoard.ts:23`）→ `rpc/kanban.rs:239` → `board_payload_for`。**不是** CLI 直连（该 crate 的 `query_client::query` 只有这三处调用点），也**不是**已随插件平台于 11-25 删除的 `plugin/query` 转发。`os error 61`（而非 `os error 2` / ENOENT）是关键指纹：socket 文件在、但没有 listener——因为监督器停进程用的是 `child.kill()`（`supervisor.rs:415`，SIGKILL），子进程来不及跑 `serve_with` 退出前的 `remove_file`。

  **时间线（磁盘证据）。** `.yi-agent/logs/superpowers-kanban.log` 只有两行跨越 17 小时：`2026-11-26T22:57:22 stopped superpowers-kanban (switch off)` → `2026-11-27T15:51:55 started superpowers-kanban (pid 66398)`。中间 **16 小时 54 分无人监听该 socket**；`added.json` 的 `added_at` = `2026-11-27T15:51:35`，晚于应用启动（`desktop` 15:51:19），说明恢复靠的是**用户重新「添加看板」**，不是自愈。`processes.json` 同时期只有一个 guardian 记录被回收（`reclaim-guardian-39549`），旧 daemon 12:42 起、12:46 收，之后空到 15:51。

  **根因（结构性，三个条件叠加成死区）。** 插件进程只由「项目 daemon 里的监督线程」按清单拉起（`yi-agent-runtime/src/supervise.rs:16`，500ms 对账，首轮立即执行）；而 daemon 只在三处被拉起，现场三条全不成立：
  1. **应用内自愈循环被设计成跳过。** `resident_watch.rs:42` 算出 `embedded`，`watch.rs:138` 在 `!embedded` 时**直接 `return None`**——受管前端（本机 /Applications 版即如此）一个 daemon 都不起，理由是避免与 guardian 抢同一个 runtime socket。见本文件 11-09 那条 P1 的同一处判据。
  2. **值守 watchman 被用户关掉。** `~/.yi-agent/preferences.json` 里 `resident_daemon_watchman_enabled: false`（`settings_store.rs:93` 是当时的键；旧键 `board_watchman_enabled: true` 只作兜底读）。现在只在用户对该项目执行 `kanban/add` 时才写监督清单。**注（2026-12-04）：`resident_daemon_watchman_enabled` 键本身已随「后台值守」整体移除**（`settings_store.rs` 不再读它，`ui/settings/write` 当作未知键忽略），所以今天这条判据不再有「开关被关」这一支——但「项目无活跃会话 + 无人拉起 daemon」的死区仍成立，本条其余部分与修复判据不变。
  3. **桌面 build kind 虽为 dev（`0.1.15-dev+f2eb5b4a`，故 `kanban/add` 可用、`store.rs:114` 的 dev 闸门未拦），但看板数据查询走的是纯只读路径**：`kanban/board` 只调 `board_payload_for`，链上没有 `ensure_running`，不会自愈。

  于是「开关为真 + 进程不在 + 该项目无活跃会话 + 值守关闭」时没有任何通道触发 reconcile；UI 每 5s 重读一次、无退避、永不放弃，把同一条底层错误稳定刷了 17 小时。另一个**独立的可观测缺口**：开关曾被关过（日志写 `switch off`），而 `ProjectKanban` 的「已暂停」分支依赖 UI 的 `kanbanEnabled`（`App.tsx:4028`），开关为真/未知时这个保护不生效，底层错误就直接露在面板上，把真正原因（进程没起）掩盖成一条 socket 报错。

  **完成判据（修复时须满足）。** ① `kanban/board` 在 `Err(QueryError::Connect{..})` 时做一次有预算的 `ensure_running`（或等价的自愈入口），并新增回退即红的用例：清单在、socket 无人监听时，一次 `kanban/board` 之后 `lsof -U` 能看到该 socket 的 listener；② `Supervisor::stop` 在 kill 后清理清单声明的 query socket（含 `plugin-<hash>.sock` 回退路径），新增用例断言 stop 之后 `connect` 得到 ENOENT 而非 ECONNREFUSED；③ 面板在 `state=unavailable` 且错误为 `Connect` 时，文案指明「进程未在运行」，不把 `os error 61` 原文直接给用户；④ 端到端：隔离实例 + 杀掉插件进程（原「关掉 watchman」这一步已随该功能移除而失效），打开看板，判定在 30s 内自动恢复，而不是等到用户重新添加。
