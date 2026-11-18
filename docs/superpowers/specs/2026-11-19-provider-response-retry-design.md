# Provider response 临时故障重试修复设计

日期：2026-11-19
分支：`fix/provider-response-retry`
状态：已实施（Task 1 `51bb6421`/`1ed6d5a5`/`35eeac26`，Task 2 见 [实施与验收记录](../reports/2026-11-19-provider-response-retry-implementation.md)）。

## 目标

可恢复的 provider 故障，无论发生在响应开始前还是 SSE 流中，都使用有界自动重试。默认首次尝试之外最多重试 3 次，采用现有 2/4/8 秒退避；最终失败才结束当前轮。鉴权与确定性的无效参数仍立即失败。

## 已确认原因

- `yi-agent-core/src/agent.rs` 的请求建立失败分支已重试 RateLimited、Server、Network；默认 provider 与 stall 重试上限均为 3。
- 同文件的流内失败分支只重试 Network（当前约定代表超时）与 Stalled，其他流内失败直接终止。
- `yi-agent-llm/src/anthropic/stream.rs` 把协议内 error 无差别映射为 Stream，导致 overloaded 等临时服务端故障无法恢复。
- `yi-agent-llm/src/openai/responses/stream.rs` 未处理 response.failed 与 error，导致原始错误丢失。流自然关闭且无 Stop 时，core 当前返回 Other("stream ended without stop")，不进入重试。
- 现有测试明确断言 connection reset 不重试，需要随新策略修改；非法 SSE 不重试的断言应保留。

以上路径均相对于 `yi-agent-rs/crates/`。

## 方案比较

1. 推荐：协议层保留结构化分类，core 共用有界重试策略。覆盖临时服务端及网络故障，避免重试确定性错误。
2. 所有错误统一重试：改动表面较小，但密钥、参数、协议错误也白等三轮，不采用。
3. 仅修 Anthropic overloaded：遗漏 Responses 失败事件及网络断流，不采用。

## 修复范围与错误策略

- 请求前的 HTTP 429/5xx/网络错误保留已有行为。
- Anthropic SSE error 使用 error.type 分类：overloaded_error、api_error 为临时服务端错误，rate_limit_error 为限流；认证/权限及 invalid_request 类为不可恢复错误；未识别的协议错误保留诊断信息但不盲目重试。
- OpenAI Responses 显式处理 response.failed、error；从相应事件的 error 对象读取 code/type/message，并归一化到已有错误类型。server_error 与限流重试，认证/参数及未知错误不盲目重试。处理 response.incomplete 时区分正常 max_output_tokens 截断与失败，不能把 token 上限作为网络故障重试。
- OpenAI Chat 流内 error 若存在，也必须显式分类，避免只修 Responses。
- 真正的网络断流（如 connection reset）属于可恢复故障；非法 UTF-8、损坏 SSE JSON、协议结构错误仍不可恢复。分类依赖结构化信息，不依赖在 core 中搜索错误字符串。
- 流未收到合法 Stop 就自然关闭，按不完整响应失败处理，可进行有界重试；不作为成功回答提交。
- core 将流内临时服务端错误、限流与网络故障纳入现有重试循环。保留默认共享计数，不新增内外两层重试；本设计不改变 provider 内已有兼容性回退/网关特殊拒绝逻辑。
- 保留配置上限及 0 禁用重试的语义，不把 3 硬编码成不可配置常量。默认混合故障累计最多 3 次重试。

## 会话与副作用安全

- 重试重用当前 THINK 请求快照，不能从整个用户轮重新执行已完成工具调用。
- 本次失败积累的文本、thinking 和半截工具调用不加入 session，不执行其中任何工具。
- 之前成功的消息与工具往返保留，用户输入只记录一次。
- 退避前释放 provider 准入 lease，下次尝试重新准入；取消在等待与请求中仍及时生效。
- 复用 ProviderRetry 通知，原因必须与真实故障匹配；若需要新增结构化原因，同步所有 exhaustive match 与相关 bindings。
- 不新增前端重置协议。沿用已有超时/stall 重试的展示方式；最终失败只结束当前轮，不销毁会话。

## 验收与测试

采用 mock/provider contract 测试，不调用真实 LLM API。

1. 协议解析测试：Anthropic overloaded/api_error/限流，Responses response.failed/error，Chat error，均保留分类和错误消息。
2. 认证、无效参数、未知协议错误、损坏 SSE 不重试；Responses 正常 max_output_tokens 截断不重试。
3. core 流内临时故障后成功；首次 + 3 次持续失败共 4 次 provider 调用，恰好 3 条 ProviderRetry，最终一次终止通知。
4. 请求前错误、流内故障、idle stall 混合共享预算；取消退避及 0 禁用重试保持有效。
5. connection reset 和无 Stop 的 EOF 能重试；失败的 partial 不进入历史、不执行半截工具调用，用户输入不重复，前面完成的工具调用不重放。
6. 现有 app-server ProviderRetry 与最终失败翻译仍正确。
7. 实施前先跑相关基线测试，按 TDD 先证实新回归测试失败再修复。提交前 `cargo fmt --all` 与 `just ci` 全绿，合并结果再次 `just ci`。
8. 同一修复提交同步 `docs/project-management/yi-agent-core.md`、`yi-agent-llm.md` 与索引计数；其他模块只有实际变更时才登记。

## 非目标

不自动切换模型/provider，不重试工具自身的副作用，不更改 live 测试入口，不打包或替换正在运行的桌面 app，不做与错误处理无关的重构。

## 自检

- 3 次指首次之外的重试，不是总调用次数；以默认配置为准。
- 临时错误与确定性错误分开，不因为处于 SSE 流中就失去分类。
- 重试局限于当前请求，不重跑整个对话或已完成工具。
- 未知错误不凭 message 猜测其可恢复性；非正常 EOF 明确失败，不提交半截响应。
- 范围限制在 provider 解析、core 重试及必要通知匹配/测试，验收全部可通过 mock 执行。
