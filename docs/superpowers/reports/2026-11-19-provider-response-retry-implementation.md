# Provider 响应失败有界重试 — 实施与验收记录（2026-11-19）

关联：[设计 spec](../specs/2026-11-19-provider-response-retry-design.md) ·
[实施计划](../plans/2026-11-19-provider-response-retry-impl.md) ·
[Task 1 报告](../../../.superpowers/sdd/2026-11-19-provider-response-retry-impl/task-1-report.md)

分支 `fix/provider-response-retry`，worktree
`.worktrees/provider-response-retry`。Task 1 已交付
（`51bb6421` / `1ed6d5a5` / `35eeac26`），本记录覆盖 **Task 2**：
core 的共用流内重试循环、无 Stop EOF 的处理、以及会话副作用安全。

状态口径只有三种：`pass` / `fail` / `not_run`。`not_run` 不等于通过。

实现 BASE：`35eeac2606d102e3fd7ae734c862c553d76c581b`。

---

## 1. 改了什么（以及为什么这样改）

### 1.1 一份分类器，两个失败点

重试的判定此前分散在两处、规则不同：**请求前**被拒（`call_stream` 返回
`Err`）走 `retryable_provider_error_cause`，而**流内**发现失败
（`StreamEnd::Failed`）只认 `Network`（超时）和合成的 `Stalled`。于是一个
在流内到达的 5xx / 限流 / 连接中断，明明分类器已认得，却直接终结整个轮次。

Task 2 把两处收敛到同一条规则：

| 失败点 | 判定 |
|---|---|
| 请求前 `Err(e)` | `retryable_provider_error_cause(&e)` |
| 流内 `Failed(Network)` | `RequestTimeout`（保持既有中断提示措辞） |
| 流内 `Stalled` | `IdleStall` |
| 流内 `Failed(e)` | `retryable_provider_error_cause(&e)` |

`retryable_provider_error_cause` 新增 `ProviderError::Connection(_) =>
Some(RetryCause::NetworkError)`。**刻意复用既有 `RetryCause::NetworkError`，
不新增 variant**：现有枚举已经表达了「请求没拿到可用的响应」，新增一个会让
所有穷尽匹配（含 desktop bindings 与前端）为一个不增加信息的区分而改动。

### 1.2 共享一个有界预算

`wait_for_retry` 是唯一的退避出口：序号递增、`ProviderRetry` 公告、释放
turn lease、`tokio::select!` 睡眠与取消，全部只写一次。请求前失败用
`provider_error_retry_limit`，流内停滞/超时用 `think_stall_retry_limit`，
**都消耗同一个 `stall_retries`**——原因切换不会重置预算。默认 3 次重试 +
首次 = 4 次调用，`0` 在每个 limit 上仍然表示禁用。

lease 在睡眠**之前**释放，退避期间不占 provider 容量；重试重新取 lease，但
沿用调用方不可变的 operation 请求快照。

### 1.3 无 Stop 的 EOF 是失败，不是正常结束

`accumulate_stream` 此前把「流结束但没收到终止 Stop」记为
`Stopped(StopReason::Other("stream ended without stop"))`，agent 会把它当正常
收尾，于是**半个回答（可能还是半截 tool_use）被提交进会话**。现在改为
`StreamEnd::Failed(ProviderError::Connection(..))`：语义是「传输层上这个响应
从未完成」，走与其它中断一致的重试路径。partial 仍会返回给调用方展示，但
不会 commit。

### 1.4 失败在 commit / 执行之前处理

`think_phase` 现在在任何 commit 之前判定：`Failed(_)` 与耗尽的 `Stalled`
一律不写入 session、不执行工具。流内耗尽后：

- 超时（`Failed(Network)`）保留既有 `Done::Interrupted` 的
  「request timeout after N retries」措辞（兼容性）；
- 其它失败把**原始** `ProviderError` 恰好报告一次。

失败的文本 / thinking / 半截 tool_use 都不进会话；已完成工具不重放；user
消息不重复（同一 operation 快照重发，测试直接比对 4 次请求的 Debug 表示）。

---

## 2. 验收：spec 条目 → 测试

`yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 unit tests（新用例）：

| spec 验收点 | 测试 |
|---|---|
| 流内 5xx 可重试并最终成功、partial 不提交 | `agent_retries_a_stream_server_error_and_completes` |
| 流内限流可重试 | `agent_retries_a_stream_rate_limit_and_completes` |
| 流内连接中断可重试（`Connection` ⇒ `NetworkError`） | `agent_retries_a_stream_connection_break_and_completes` |
| 无 Stop EOF 视为不完整响应并重试 | `agent_retries_a_stream_that_ends_without_a_stop` |
| 持续失败：首次 + 3 次重试 = 4 次调用，错误恰好报告一次 | `agent_exhausts_stream_retries_then_reports_the_original_error` |
| 混合原因共享同一预算、切换不重置、快照不变 | `agent_shares_one_budget_across_request_and_stream_failures` |
| `provider_error_retry_limit = 0` 禁用 | `a_zero_provider_error_limit_disables_stream_retries` |
| `think_stall_retry_limit = 0` 禁用流内超时重试 | `a_zero_stall_limit_disables_stream_timeout_retries` |
| `think_stall_retry_limit = 1`（非默认非零）直接约束流内超时路径：2 次调用、1 条 `ProviderRetry{RequestTimeout, attempt 1, max 1}`、最终 `Interrupted("request timeout after 1 retries")`、恰好 1 个 `Done`、无 `Error`、无 assistant 提交 | `a_non_default_stall_limit_bounds_stream_timeout_retries` |
| 有界性：第 3 次调用本会成功也必须不发（`calls() == 2`，成功内容不进 session） | `a_stall_retry_bound_is_not_exceeded_when_a_later_call_would_succeed` |
| 非默认预算生效（有界） | `a_non_default_provider_error_limit_bounds_stream_retries` |
| 退避期间取消仍然安全（流内） | `agent_cancels_during_stream_failure_backoff` |
| 请求前拒绝的退避期间取消：只 `Cancelled`，不额外报错 | `agent_cancels_during_request_rejection_backoff_without_reporting_an_error` |
| 失败 partial 不提交、已完成工具不重放 | `a_stream_failure_never_commits_partial_or_replays_completed_tools` |
| 正常 `MaxTokens` 停止不被当作失败重试 | `a_stream_max_tokens_stop_is_not_retried` |
| 分类器边界：瞬时可重试、malformed `Stream` 保持终结 | `retry_cause_covers_transient_breaks_but_not_malformed_streams` |

`yi-agent-rs/crates/yi-agent-core/src/provider.rs`：

| 验收点 | 测试 |
|---|---|
| 缺 Stop 的 EOF ⇒ `Failed(Connection)`，且 partial 仍返回 | `accumulate_stream_eof_without_stop_is_a_connection_failure` |
| 空流缺 Stop 同样是不完整响应 | `accumulate_stream_empty_without_stop_is_a_connection_failure` |

`yi-agent-rs/crates/yi-agent-llm/tests/provider_contract.rs`（真实 Provider +
真实 Agent，wiremock 驱动，三协议各跑一遍）：

| 验收点 | 测试 |
|---|---|
| 流内瞬时故障 ⇒ 重发一次、最终 `EndTurn`、无 `Interrupted/Error`、session 仅 1 条 user、只保留重试成功的文本 | `contract_agent_retries_a_stream_failure_then_completes` |
| 确定性 400 不重试、仅 1 次请求、原始 `InvalidRequest` 上报 | `contract_agent_does_not_retry_a_deterministic_stream_error` |

`yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`：

| 验收点 | 测试 |
|---|---|
| 重试只公告 `TurnRetry`，不结束轮次 | `provider_retry_does_not_finish_the_turn` |
| 最终失败只 `TurnCompleted` 一次，且保留原始错误信息 | `a_stream_failure_finishes_the_turn_exactly_once_after_retries` |

---

## 3. TDD 证据（red → green）

环境：每次都用 `clean-env.sh`（剥离所有继承的 `YI_AGENT_*`）+
`LC_ALL=C` + `TMPDIR=/tmp` + worktree 自有 `target/`。日志在
`.superpowers/sdd/2026-11-19-provider-response-retry-impl/logs/`。

| 用例 | red | green |
|---|---|---|
| `agent_retries_a_stream_server_error_and_completes` | `t2-red-core-canonical.log`：`test result: FAILED. 0 passed; 1 failed`，panic 断言「没有 `ProviderRetry{ServerError}`」 | `t2-green-core-canonical.log`：`1 passed` |
| 批量 core red | `t2-red-all-new.log`：`406 passed; 12 failed`。12 条 = **8 条新行为用例**（`agent_retries_a_stream_server_error_and_completes`、`…rate_limit…`、`agent_retries_a_stream_that_ends_without_a_stop`、`agent_exhausts_stream_retries_then_reports_the_original_error`、`agent_shares_one_budget_across_request_and_stream_failures`、`a_non_default_provider_error_limit_bounds_stream_retries`、`agent_cancels_during_stream_failure_backoff`、`a_stream_failure_never_commits_partial_or_replays_completed_tools`）+ **4 条改名的旧用例**（`agent_retries_a_stream_connection_break_and_completes` 由 `agent_does_not_retry_a_connection_reset` 改名、`retry_cause_covers_transient_breaks_but_not_malformed_streams` 由 `a_connection_break_is_classified_but_not_retried_yet` 改名、`provider::…eof_without_stop_is_a_connection_failure`、`provider::…empty_without_stop_is_a_connection_failure`）。3 条 guard 用例（`a_zero_provider_error_limit_…`、`a_zero_stall_limit_…`、`a_stream_max_tokens_stop_is_not_retried`）**按设计在实现前就通过**，不在该批失败列表里 | `t2-green-core-iter1.log`/`iter2.log`、`t2-green-core-integration.log` 全绿 |
| `contract_agent_retries_a_stream_failure_then_completes` | 首轮是**编译错误**（`collect_events` 助手缺失、`RetryCause` 解引用、`attempt: u16`），不是断言失败。**该编译错误的原始日志未保留**：当时写往 `logs/t2-red-contract.log`，随后同一命令的绿色复跑覆盖了该路径，现在该文件里是一次 `9 passed` 的 green 运行。此处只如实描述该阶段，不声称保有任何 red 日志副本 | `t2-green-core-canonical.log` 之后 `cargo test -p yi-agent-llm --test provider_contract`：**9 passed** |
| app-server 两条新用例 | 同上（`attempt` 类型不匹配） | `t2-green-appserver-translate.log`：`translate::` 57 passed，含 3 条 retry/turn 用例 |
| `agent_cancels_during_request_rejection_backoff_without_reporting_an_error` | `t2-red-cancel-rejection-backoff.log`：exit 101，事件序列 `ProviderRetry, Cancelled, Error(Provider(Server("overloaded")))`——取消后仍报错 | `t2-green-cancel-backoff.log`：3 passed（stall / stream / request 三条取消用例） |

> 说明（诚实口径）：`provider_contract.rs` 与 `translate.rs` 的新用例在**首轮**
> 是编译错误而非断言失败——它们断言的是 core 侧行为，在 core 尚未实现前无法
> 进入运行阶段；且这两条的 red 日志**没有被保留**（`t2-red-contract.log` 已被
> 同命令的 green 复跑覆盖，现存内容为 `9 passed`）。core 的 red 是真正的断言
> 失败，先于实现跑出。新增的会话安全断言（4 次请求快照一致）是在实现完成后
> 补强到已有 green 用例里的，属覆盖加固，不单独作为 red 证据。

---

## 4. 覆盖测试与门禁

| 检查 | 结果 |
|---|---|
| `cargo test --all-features -p yi-agent-core --lib` | pass，**421 passed**（`logs/t2fix1-green-core-lib.log`；Task 2 fix round 1 在此新增 2 条用例，原 419；另有 1 条新增用例在 llm crate，见 §4.2） |
| `cargo test --all-features -p yi-agent-llm --test provider_contract` | pass，9 passed（`logs/t2fix1-green-contract.log`） |
| `cargo test --all-features -p yi-agent-app-server --lib translate::` | pass，57 passed（`logs/t2fix1-green-appserver-translate.log`） |
| `just test-affected`（首轮） | 6060 passed / 1 failed；失败者是 stop-less 流夹具 `compact_reuses_the_session_handle_and_drops_the_stale_token_count`（正被新语义命中），报 `Provider(Connection("stream ended without a terminal stop"))`。夹具补上终止 `Stop` 后单测 pass（`t2-green-compact-fixture.log`） |
| `cargo fmt --all` | exit 0 |

`just ci` 的逐门禁结果见 §5（同一节还会记录 `just test-affected` 的复跑结果）。

---

## 4.1 自检发现并修复的一处真实回归

把请求前重试折进 `wait_for_retry` 后，「退避期间被取消」返回 `false`，而请求前
路径无法区分它与「不可重试/预算耗尽」，于是继续往下走到了 `Error` 分支：
一次被用户取消的运行会**同时**发出 `Cancelled` 和 `Error(Provider(..))`。
HEAD 上旧的实现是从退避内部直接 `return ThinkOutcome::Stopped`，所以这是本次
改动引入的回归。

修法是让 `wait_for_retry` 返回三态 `RetryWait::{Retry, Stopped}`（"不重试"仍
由调用方在调用前判定），请求前路径在 `Stopped` 时直接返回、不再补发错误。
回归用例 `agent_cancels_during_request_rejection_backoff_without_reporting_an_error`
先红（`t2-red-cancel-rejection-backoff.log`）后绿（`t2-green-cancel-backoff.log`）。

---

## 4.2 Task 2 fix round 1（独立审查 I1/I2 及可立即处理的 M1–M3 收口）

独立审查（`task-2-review.log`）判 **Needs fixes**：I1 模块文档与实现相反、I2 缺少
非默认非零 `think_stall_retry_limit` 的直接验收；M1 索引计数待核、M2/M3 终端事件
断言缺失。本轮只改测试与文档，未改生产策略。

| 问题 | 处理 | 证据 |
|---|---|---|
| I1 `yi-agent-llm.md` 仍写「`Connection` 返回 `None`（后续工作）」 | 改为「`Connection` 归入 `RetryCause::NetworkError`，由 core 的有界重试循环重发；本条只描述 llm crate 的分类职责」；保留下方「流断连重连（llm crate 内）」仍为 `[ ]` 的区分 | `docs/project-management/yi-agent-llm.md` 第 32、43 行 |
| I2 无非默认非零 stall 上限验收 | 新增两条：`a_non_default_stall_limit_bounds_stream_timeout_retries`（`think_stall_retry_limit = 1`，断言 2 次调用、恰好 1 条 `ProviderRetry{RequestTimeout, attempt 1, max 1}`、末事件 `Interrupted("request timeout after 1 retries")`、恰好 1 个 `Done`、无 `Error`、无 assistant 提交）与 `a_stall_retry_bound_is_not_exceeded_when_a_later_call_would_succeed`（第 3 次本会成功也不发） | `cargo test -p yi-agent-core --lib a_non_default_stall_limit_bounds --jobs 2`：1 passed（只匹配主用例；`a_stall_retry_bound_is_not_exceeded_when_a_later_call_would_succeed` 由整包 421 passed 覆盖） |
| I2 非空泛 | 变异验证：把流内 `Failed(Network)` 的 limit 强制为 0，该用例立即 `FAILED`（`left: 1, right: 2`），证明断言不是恒真 | `logs/t2fix1-red-mutation-stall-bound.log` |
| M1 索引计数 | 模块文件实际 33 个 checkbox，其中 2 条明确标注「交叉引用…**不重复计数**」，故 30 完成 / 31 计入；索引由误写的 `30 / 33`（只把 total 改动、未按「不重复计数」口径回算）改回 `30 / 31` | `grep -cE '^\s*[-*] \[[ x-]\]' docs/project-management/yi-agent-core.md` = 33 |
| M2 耗尽用例无「无 Done」断言 | 补 `!events.any(Done)`，双终止事件会被钉住 | `agent_exhausts_stream_retries_then_reports_the_original_error` |
| M3 流内取消无「无 Error」断言 | 补 `!events.any(Error)`，与请求前路径对称 | `agent_cancels_during_stream_failure_backoff` |
| 遗留 `invalid_request_error` 通用占位注释 | `stream_error.rs` 文档改为说明它是确定性参数错误、在第 2 步被认领，不再列入通用占位（纯注释，无行为变更） | `src/stream_error.rs` 优先级注释第 4 条 |
| Task 1「原 157 baseline」措辞 | 已在 `task-1-report.md` §3 追加更正：157 是**实现后**的数量，未捕获真实改动前基线，审查的 134 未当作真实数字使用 | `task-1-report.md` §3 更正块 |
| M4 `wait_for_retry` 12 参数 / 无 lease 观测用例 | **未做**，按 brief 明确要求不引入 `RetryCtx` 重构（无缺陷证据）；仅在报告中保留该建议 | 本报告，未改代码 |
| M5 报告红批次措辞（改名旧用例 vs 新用例） | 已更正：`t2-red-all-new.log` 的 12 条拆为 8 条新行为用例 + 4 条改名旧用例，3 条 guard 用例按设计预通过；并明确 `t2-red-contract.log` 已被同命令 green 复跑覆盖、**未保留**任何 red 副本 | 本报告 §3 |
| 诊断 payload 用例仅覆盖 `Server`（可选） | 新增 `every_carrying_variant_keeps_every_structured_discriminator`，覆盖 `Auth` 与 `InvalidRequest` 的 code/type/status/message 全字段 | `cargo test -p yi-agent-llm --lib stream_error`：15 passed |

> 覆盖性质说明（诚实口径）：I2 的两条用例是**补覆盖**，生产代码本来就正确，
> 因此它们在新增后**立即通过**，不存在「先红后绿」。它们不是空断言这件事由上面
> 的变异运行证明（把上限改成 0 即变红），而不是由初始失败证明。

本轮覆盖运行（同一 `clean-env.sh` + `LC_ALL=C` + `TMPDIR=/tmp` + worktree target）：

| 命令 | 结果 |
|---|---|
| `cargo test --all-features -p yi-agent-core --lib --jobs 2` | 421 passed（新增 2 条） |
| `cargo test --all-features -p yi-agent-llm --lib --jobs 2` | 173 passed（新增 1 条） |
| `cargo test --all-features -p yi-agent-llm --test provider_contract --jobs 2` | 9 passed |
| `cargo test --all-features -p yi-agent-app-server --lib translate:: --jobs 2` | 57 passed |
| `cargo fmt --all` | exit 0 |
| `just ci`（22 门禁全量） | exit **0**，`CI passed`；`6592 tests run: 6592 passed, 41 skipped`；bindings 50 passed |

---

## 5. `just ci` 逐门禁结果

环境：`clean-env.sh`（剥离全部 `YI_AGENT_*`）+ `LC_ALL=C` + `TMPDIR=/tmp` +
worktree 自有 `target/`。

权威日志：`logs/t2-ci-final2.log`，退出码 `0`（`logs/t2-ci-final2.exit`），
末尾 `CI passed`。同一棵代码树的 `logs/t2-ci-2.log` 也是 `CI passed`。

> 中间一次 `logs/t2-ci-final.log` 退出码 100，唯一失败是
> `yi-agent-runtime` 的 `side_conversation::resources::tests::side_cleanup_failure_keeps_the_slot_and_a_retry_can_finish_it`
> （`assert_eq!(host.slots_in_use(), 0)` 得到 1）。该 crate 本任务**零改动**
> （`git status` 无 runtime 文件），单测连跑 8/8 通过，属既有对时序敏感的
> flake；随后整条 `just ci` 复跑全绿。按规范先独占复跑再判断，未改任何门禁
> 或测试来「修」它。

| 门禁 | 结果 | 证据 |
|---|---|---|
| `fmt-check` | pass | `cargo fmt --all -- --check`（无输出） |
| `lint` | pass | `cargo clippy --all-targets --all-features -- -D warnings`，13.83s 完成 |
| `test-count-check` | pass | app-server 基线 1652 / 实际 1655，「多出 3 条未入基线」+「基线中的测试全部可被调度」（新增用例只增不减，符合门禁设计） |
| `test` | pass | `cargo nextest run --all-features --workspace --profile ci`：**6589 tests run: 6589 passed, 41 skipped**（91.4s，`t2-ci-final2.log`） |
| `build` | pass | `cargo build --workspace` |
| `bindings-check` | pass | `cargo nextest -p yi-agent-app-server export_bindings`：50 passed（无 bindings 变更） |
| `secret-check` | pass | `secret-check passed` |
| `npm-version-check` / `ios-version-check` / `release-env-check` / `tag-gate-check` / `plugin-release-check` / `build-env-check` / `release-targets-check-test` | pass | 各自脚本输出无失败 |
| `model-setup-docs-check` | pass | `check-model-setup-docs.sh` |
| `desktop-target-dir-check` / `rebuild-install-check` | pass | 各自脚本 |
| `msrv-check` | pass | `msrv-check: 1.89 declared, building with rustc 1.89.0` → `msrv-check: ok (1.89)` |
| `eval-baseline-check` | pass | `cargo test -p yi-agent --test eval_baseline -- --skip golden_set_eval` |
| `nightly-workflow-check` | pass | `test_nightly_workflow.sh` |
| `audit-deps-check` | pass | `test_audit_deps.sh` |
| `reclaim-check` | pass | `test_reclaim_target.sh`：49 passed |
| `affected-check` | pass | `test_test_tiers.sh`：29 passed |
| `audit` | pass | `audit-deps.sh`（3 条允许的豁免警告） |

结尾 `CI passed`。`fmt-check`→`audit` 全 22 项依赖全部通过。
