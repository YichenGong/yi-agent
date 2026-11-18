# Provider Response Retry Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 可恢复 provider response 故障默认首次之外重试 3 次，终止前保留错误原因，且不提交失败 partial 或重执行已完成工具。

**Architecture:** LLM 解析层把协议错误映射到结构化 ProviderError；core 对请求前及流内临时故障复用现有有界重试循环。保持 Network 表示流内 timeout 的已有语义，新增 Connection(String) 表示非 timeout 网络断流与无 Stop 的 EOF，避免 core 用字符串匹配或误报 RequestTimeout。

**Tech Stack:** Rust workspace、Tokio、futures、serde_json、mock SSE、cargo nextest、just。

## Global Constraints

- 设计：`docs/superpowers/specs/2026-11-19-provider-response-retry-design.md`，已获用户批准。
- 默认首次之外最多重试 3 次，退避 2/4/8 秒，混合故障共享计数；保留配置上限与 0 禁用语义。
- 鉴权、无效参数、未知协议错误、非法 UTF-8、损坏 SSE JSON 不重试。
- 重试只重发当前请求快照，不重新执行此前已完成工具；失败 partial 不加入 session、不执行工具。
- 保留取消与准入 lease 释放语义，复用 ProviderRetry 通知。不新增前端重置协议。
- 不调用真实 LLM API，不改依赖或打包 app，不修改 main。
- PATH：`/Users/gongyichen/.rustup/toolchains/stable-aarch64-apple-darwin/bin:/Users/gongyichen/.cargo/bin:/opt/homebrew/bin:$PATH`。目标目录使用本 worktree 自己的 yi-agent-rs/target，不共用主仓库 target。
- 每次代码提交前在 yi-agent-rs 执行 `cargo fmt --all && just ci`，失败需诊断，不能绕过门禁。纯文档提交免 CI。合并结果再次 just ci。
- 同一代码提交同步相关 docs/project-management 模块和 README 计数，不把未验证的功能标成完成。
- 报告必须记载基线、TDD red/green 的命令/退出码/测试数、最终检查结果、提交、风险；报告放指定 git-ignored 路径。

---

### Task 1: 协议错误分类与连接故障类型

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/provider.rs`（ProviderError 类型）
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/lib.rs`（私有 error 模块登记）
- Create: `yi-agent-rs/crates/yi-agent-llm/src/stream_error.rs`（共享协议内错误分类）
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/anthropic/stream.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/sse.rs`
- Modify: 全部必要的 ProviderError exhaustive match 使用点（仅兼容新 variant，不提前实现 Task 2 重试）
- Test: 各解析器现有 unit tests 与 `yi-agent-rs/crates/yi-agent-llm/tests/provider_contract.rs`、`integration.rs`
- Modify: `docs/project-management/yi-agent-llm.md` 与 `docs/project-management/README.md`

**Interfaces:**
- Consumes: `ProviderError`、`ProviderEvent::StreamError(ProviderError)`、现有 SSE parser。
- Produces: `ProviderError::Connection(String)`；私有 `pub(crate) fn classify_stream_error(error: &serde_json::Value) -> ProviderError`。Network 仍用于 timeout；Connection 用于非 timeout 网络故障。

- [ ] **Step 1: 运行 clean baseline**

> 状态（2026-11-19 最终收口）：**这一步未能按原样完成，标 `[ ]` 是如实记录。**
> Task 1 开始时没有捕获改动前的真实基线数字；报告里出现的 `157` 是**实现后**的
> 数量（见 `task-1-report.md` §3 的更正块），不是改动前基线。可用的 red 证据是
> 「实现存在、新测试也在、但解析器被逐字节还原成旧语义」的复跑：
> `139 passed; 18 failed`（`task-1-report.md` §3）。因此该步按「从未真正测量过
> 改动前基线」保留 `[ ]`，不以事后数字冒充。

```bash
export PATH="/Users/gongyichen/.rustup/toolchains/stable-aarch64-apple-darwin/bin:/Users/gongyichen/.cargo/bin:/opt/homebrew/bin:$PATH"
cd yi-agent-rs
cargo test --all-features -p yi-agent-llm --lib --jobs 2
```

基线非零先调查编译/环境/已有失败，不直接修改无关测试。

- [x] **Step 2: 写协议回归测试并运行证明失败**

在 Responses tests 中复用 collect(body)：

```rust
#[tokio::test]
async fn failed_response_preserves_server_error() {
    let events = collect("data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"overloaded\"}}}\n\n").await;
    assert!(matches!(events.as_slice(), [Err(ProviderError::Server(message))] if message.contains("overloaded")));
}
```

添加同样可执行断言的矩阵：Anthropic api_error/overloaded_error/rate_limit_error/authentication_error/permission_error/invalid_request_error/未知类型；OpenAI nested 与 flat error 的 server_error/rate_limit_exceeded/invalid_api_key/invalid_request_error/未知 code。包含 code 与 type 同时存在且 code 更具体的情况；insufficient_quota 不作为可恢复 rate limit。Chat error 不可被忽略。Responses response.incomplete max_output_tokens 发 MaxTokens（usage 在 Stop 前），content_filter 发明确不可重试的停止原因，不完整未知原因保留错误；malformed JSON 不再悄悄忽略。

```bash
cargo test --all-features -p yi-agent-llm --lib failed_response_preserves_server_error --jobs 2
```

预期回归断言 FAIL，记录输出。其余新增测试逐组证明失败。

> 完成情况（2026-11-19）：24 条新测试（Anthropic 4 / Chat 4 / Responses 8 / SSE 1 /
> `stream_error` 7）已写并取得 red：把四个解析器逐字节还原成旧语义后复跑
> `cargo test --all-features -p yi-agent-llm --lib --jobs 2` = `139 passed; 18 failed`，
> 随后按 `md5` 备份还原、复绿 158。详见 `task-1-report.md` §3。**限制如实保留**：
> 这不是「实现前」的首次 red，而是「实现已存在、解析器被还原」的重放 red。

- [x] **Step 3: 最小实现协议分类**

新增类型：

```rust
#[error("connection error: {0}")]
Connection(String),
```

共享分类器只检查结构化 code/type，不在 core 或分类器中匹配 message；保留 code/type/message 诊断。分别准确识别服务端故障、限流、认证/权限、参数；未知错误映射 Stream。Anthropic 使用 error 对象；Chat 检查顶层 error；Responses 处理 response.failed、error 和 response.incomplete，失败不得再发成功 Stop。若已有 stopped guard 可复用，避免失败后继续产生成功事件。SSE core 中 reqwest timeout 保持 Network；非 timeout 网络错误改 Connection。UTF-8/JSON/结构错误保持 Stream。更新 exhaustive matches 以编译，但 Connection 暂不纳入 agent 重试（Task 2 负责）。

- [x] **Step 4: 验证解析器与真实 mock HTTP 到事件链**

```bash
cargo test --all-features -p yi-agent-llm --lib --jobs 2
cargo test --all-features -p yi-agent-llm --test provider_contract --test integration --test openai_integration --jobs 2
```

更新旧 overloaded 分类断言为 Server，保留 malformed SSE 的 Stream 断言。更新 llm 模块进度、准确统计索引。

> 完成情况（2026-11-19）：`cargo test --all-features -p yi-agent-llm --lib` = 158 passed；
> `--test provider_contract --test integration --test openai_integration` = 18 / 18 / 7 passed；
> `yi-agent-core --lib` 406、`yi-agent-subagent --lib` 191 均 green。旧 `overloaded`
> 断言改为匹配 `Server` 诊断，malformed SSE 保留 `Stream`。详见 `task-1-report.md` §4。

- [x] **Step 5: 全门禁、自检、提交**

```bash
cargo fmt --all && just ci
cd ..
git diff --check
git add yi-agent-rs docs/project-management
git commit -m "fix: classify provider stream failures"
```

将命令证据、自检和消费者兼容变更写入 report。不要合并 main。

### Task 2: 共用流内重试循环、EOF 与会话副作用安全

**Files:**
- Modify/Test: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify/Test: `yi-agent-rs/crates/yi-agent-core/src/provider.rs`
- Test: `yi-agent-rs/crates/yi-agent-llm/tests/provider_contract.rs`（跨层 provider + Agent mock 验收）
- Modify/Test if needed: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Modify: `docs/project-management/yi-agent-core.md`、`yi-agent-llm.md` 与 `docs/project-management/README.md`
- Modify: `docs/superpowers/plans/2026-11-19-provider-response-retry-impl.md`（仅已验证步骤标完成）

**Interfaces:**
- Consumes: Task 1 的 `ProviderError::Connection(String)` 及协议分类；现有 `retryable_provider_error_cause(&ProviderError) -> Option<RetryCause>`、`stall_backoff_delay`、`AgentEvent::ProviderRetry`。
- Produces: 临时流内失败遵守共享 retry budget；无 Stop EOF 为 `StreamEnd::Failed(ProviderError::Connection(...))`；超时保持 RequestTimeout 提示，Connection 使用既有 NetworkError 提示。

- [x] **Step 1: 写 core 回归用例、证明 red**

复用 ScriptedProvider、fast_stall_config、collect_events_async。示例：

```rust
#[tokio::test(flavor = "multi_thread")]
async fn agent_retries_a_stream_server_error_and_completes() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        vec![ProviderEvent::TextDelta("stale".into()), ProviderEvent::StreamError(ProviderError::Server("overloaded".into()))],
        vec![ProviderEvent::TextDelta("fresh".into()), ProviderEvent::Stop { reason: StopReason::EndTurn }],
    ]));
    let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), fast_stall_config());
    let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
    assert!(events.iter().any(|event| matches!(event, AgentEvent::ProviderRetry { cause: RetryCause::ServerError, .. })));
    assert!(matches!(events.last(), Some(AgentEvent::Done { reason: DoneReason::EndTurn })));
    assert!(!format!("{:?}", agent.session().messages()).contains("stale"));
}
```

添加流内限流、Connection、无 Stop EOF、持续失败首次+3共4调用、错误计数一次、混合故障共享3预算、各配置0、取消退避。会话安全测试用计数工具：第一轮工具成功调用一次，第二轮流内故障后重试成功；断言工具计数仍1、user消息1、失败的文字/thinking/半截tool_use不在session，request快照重复相同。保留 Auth/InvalidRequest/Stream 不重试以及正常 MaxTokens 不重试。

```bash
cargo test --all-features -p yi-agent-core --lib agent_retries_a_stream_server_error_and_completes --jobs 2
```

预期 FAIL，其他回归先red再green；不能只更改旧断言而不执行。

- [x] **Step 2: 最小实现有界策略**

```rust
ProviderError::Connection(_) => Some(RetryCause::NetworkError),
```

将此加入请求前分类器；流内分类保留 Stalled=>IdleStall 与 Network=>RequestTimeout，其他 Failed(error) 复用分类器。根据原因选择现有 provider_error_retry_limit（Server/RateLimited/Connection）或 think_stall_retry_limit（Stalled/timeout），共用 stall_retries，退避/取消/lease代码复用而非复制整块。

在 accumulator 缺 Stop 的 EOF 分支返回 Connection，而不是 Other。最终 Failed 错误统一在提交session之前处理，维持超时耗尽的现有 interruption提示兼容，其他失败报告原始ProviderError。所有 Failed 与 exhausted stall 的 partial 都不能commit或执行。每次重试保持operation请求快照和前面成功session消息。

- [x] **Step 3: 更新旧策略断言并跨层验收**

connection reset 旧断言替换成可恢复typed Connection重试成功；非法 SSE仍Stream不可恢复。无Stop旧测试更新为失败，确认无其他正常provider依赖缺Stop作为成功。

在 provider_contract 使用 wiremock 连续服务端失败再成功的 SSE 响应驱动真实Provider+Agent，断言重试通知、最终成功和session无失败partial；三协议至少分别覆盖其错误解析链（可与Task1 mock契约用例共同证明）。App-server测试确认重试不finish_turn，而最终错误只finish一次；没有新增RetryCause时不更改bindings。

```bash
cargo test --all-features -p yi-agent-core --lib --jobs 2
cargo test --all-features -p yi-agent-llm --test provider_contract --jobs 2
cargo test --all-features -p yi-agent-app-server --lib provider_retry --jobs 2
just test-affected
```

- [x] **Step 4: 更新文档、完整检查、提交**

同步core与llm模块、索引计数；只在覆盖用例通过后标完成。设计状态从待实施更新为已实施并链接报告证据（持久报告放docs/superpowers/reports）。

```bash
cargo fmt --all && just ci
cd ..
git diff --check
git add yi-agent-rs docs
git commit -m "fix: retry transient provider response failures"
```

自检确认Task1+Task2覆盖整个spec；report列出每个验收项证据与仍存在的环境失败。不合并main。

## 控制者收尾

每个Task交付后生成base..head review package，独立review检查spec与质量，修复Important/Critical后再继续。最终全分支review通过后，控制者运行新鲜 `cargo fmt --all -- --check && just ci`；按项目规范 `git merge --no-ff fix/provider-response-retry` 后在main再just ci，成功后删除branch/worktree。任何门禁无法通过则保留分支、如实报告，不把未通过验证的代码合入main。
