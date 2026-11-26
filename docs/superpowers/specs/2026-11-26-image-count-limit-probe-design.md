# 单请求图片张数上限的探测式适配设计

日期：2026-11-26
分支：`feat/llm-image-count-probe`
状态：设计已确认，待实施

## 目标

上游对「一次请求里最多几张图片」有硬上限，超了直接 400，且该上限**因模型而异、事先不可知**（例如 horizon 网关对 `gemini-4-neon` 报 `too many images: maximum allowed for model gemini-4-neon is 10, got 11`）。

本设计让 `yi-agent` **通过探测获知这个上限**，写回模型条目，再在发送副本上按张数裁剪，从而不把任何具体数字硬编码进代码。

明确不做的事：

- 不做「撞到 400 就地读出上限并重投」的运行时自适应（用户已否决，只做探测）。
- 不按模型名硬编码上限表。
- 不在未知时套一个猜测的默认值。

## 已确认原因

1. `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs` 的请求体降级阶梯只有**字节**维度（软 2 MiB 去重、硬 8 MiB 缩放/占位），没有任何「张数」概念。11 张小截图的字节数远低于软阈值，于是原样发出。
2. 该 400 的形态是 `{"error":{"message":"too many images ...","type":"upstream_error","code":"invalid_request_body"}}`：
   - 不含 `400001` / `internal MaaS component`，`openai/error.rs::is_transient_gateway_rejection` 不命中；
   - 不含 `param: "reasoning_effort"`，`is_effort_rejection` 不命中；
   - 落到 `map_status_error_from` 的 `400 => InvalidRequest`，而 core 对 `InvalidRequest` 明确不重试（`AgentConfig::provider_error_retry_limit` 的文档），整轮直接终止。
3. 历史里的图片在压缩触发前不会被替换，**每轮都随请求重发**。因此历史攒到第 11 张后，此后每一轮都必然 400，只能靠恢复上下文脱身（与 `750fde64` 修的「同轮图片切断工具序列」同属粘滞故障）。
4. 现有能力探测设施已完整：`yi-agent-runtime/src/reasoning_probe.rs` 编排、`yi-agent-llm/src/probe.rs` 发裸 HTTP、`yi-agent-app-server/src/rpc/model.rs::spawn_probe` 后台跑并在 `apply_probe_result` 里带指纹复核写回、`Notification::ModelCapabilitiesChanged` 广播。新探测挂在这条链上，不新增 RPC。

以上路径均相对于 `yi-agent-rs/crates/`。

## 方案

探测 → 写回条目 → 经既有配置链注入运行时 → 投影阶梯按张数裁剪。五段，逐段说明。

### 1. 条目字段

`yi-agent-runtime/src/models.rs` 的 `ModelEntry` 增加一个字段：

```rust
/// 单请求图片张数上限的探测结果；`None` = 从未探测。
#[serde(default, deserialize_with = "de_optional_limits")]
pub limits: Option<ModelLimits>,

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimits {
    /// 探测得出的单请求图片张数上限；`None` = 本轮探测没有结论。
    pub max_images: Option<u32>,
    /// 探测完成时间（Unix 秒）。
    #[serde(default, deserialize_with = "de_u64_lossy")]
    pub probed_at: u64,
    /// 非空 = 本轮探测未能得出结论（鉴权/网络/无法归因），`max_images` 不可信。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub error: Option<String>,
}
```

- 只存一份，不按 chat/responses/anthropic 分槽：张数上限是**模型**属性，不是通道属性；探测一次即可（与 `probe_entry` 只测一条生效通道的口径一致）。
- 反序列化沿用文件里已有的宽容风格：坏值按「未探测」处理，不让整条模型被跳过（对齐 `de_optional_capabilities`）。

### 2. 探测

新增 `yi-agent-llm/src/probe.rs` 里的图片计数探测：

```rust
pub struct ImageCountProbeTarget<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    pub channel: ProbeChannel,
}

pub enum ImageCountVerdict {
    /// 网关点名了确切上限（从错误体里读出来的数字）。
    Limit(u32),
    /// 该张数通过。
    Accepted,
    /// 该张数被拒，但错误体没给数字。
    Rejected,
    /// 鉴权/网络/服务端错误：本轮探测应中止。
    Fatal(String),
}

pub async fn probe_image_count(
    target: &ImageCountProbeTarget<'_>,
    count: u32,
    timeout: Duration,
) -> ImageCountVerdict;
```

探测请求的形状：

- 8×8 的极小 PNG（内联 ~150 字节 base64），`content` 是 `[text, image, image, ...]`，共 `count` 张；`max_tokens: 1`（只要判定通过/拒绝，不读内容）。
- 带 `probe_tools()` 的 noop tool：真实 agent 请求永远带 tools，探测必须同形，否则结论在真实对话里不成立（与 effort 探测同一理由，见 `probe.rs` 顶部注释）。
- chat 通道用 `messages[0].content` 的 parts 数组；responses 通道用 `input[0].content` 的 `input_image` 项；anthropic 用 `content` 的 `image` 块。三个通道都构造对应 body。
- 只读状态码与错误体，不读流（2xx 即丢弃连接）。

阶梯（上限封顶 64）：

```
4 → 8 → 16 → 32 → 64
```

- 任一档返回 `Limit(n)`：**直接采信 n**，探测结束。这是最省请求的路径，也是唯一能覆盖「上限不是 2 的幂」的情况。
- 某档 `Accepted` 后下一档 `Rejected`（无数字）：在两者之间二分，收敛到「最后一个通过的值」，最多 6 次请求。
- 全档 `Accepted` 到 64：记 `max_images = Some(64)`，并在 `error` 里不记任何东西；文档中注明这是**探测下界**（真实上限可能更高），不会再往上加码。
- 任一档 `Fatal`：记 `error`，`max_images = None`。**不写默认值，不写 0**。
- 第一档（4 张）就 `Rejected` 且无数字：向上二分到 2、1，收敛到「最后一个通过的值」；连 1 张都被拒才记 `error`（无法归因），`max_images = None`。这条覆盖「上限小于 4」的模型，不能直接放弃。

单请求超时 10s，整轮预算 30s（沿用 `reasoning_probe::PROBE_REQUEST_TIMEOUT` / `PROBE_TOTAL_BUDGET`）。

### 3. 编排与写回

`yi-agent-runtime/src/reasoning_probe.rs` 的 `probe_entry` 返回的 `ProbeOutcome` 增一个 `limits: Option<ModelLimits>` 字段；在现有 effort 探测之后串行跑图片计数探测，共用通道判定结果（`detect_openai_channel` 已跑过一次，不重复判定）。

`yi-agent-app-server/src/model_rpc.rs::apply_probe_result` 在同一把 `update_catalog_if` 里写入 `entry.limits`，指纹复核逻辑不变（`entry_fingerprint` 只含连接字段，探测期间改 `name` 键不影响写入，改连接字段则整条作废——语义正确）。

`spawn_probe` 的广播：`Notification::ModelCapabilitiesChanged` 的载荷增 `limits` 字段，让 UI 一次拿到全部能力。前端若暂不消费，序列化多一个字段即可，不破坏现有消费方。

> 注：`spawn_probe` 的现有注释写明「一轮探测最长 30s」，加入图片计数探测后总预算可能到 60s（两个 30s 预算串行）。实现时把整轮预算按「effort ≤30s、图片计数 ≤30s」分别记账并在日志里分别打印，不把它们合成一个总预算。

### 4. 注入

`ModelEntry.limits.max_images` → `yi-agent-runtime/src/models.rs::resolve_effective`（与 `context_length` 同一位置）→ `RuntimeConfig.model_max_images: Option<u32>` → `yi-agent-runtime/src/bootstrap.rs::build_agent_config` → `AgentConfig.request_max_images: Option<u32>`。

- `AgentConfig` 里默认 `None`（= 不设限），零回归。
- **已知边界（刻意不覆盖）**：该值与会话启动/切模型时解析，探测在会话开着时完成，要到下次切模型或新会话才生效。热更新需要把字段挂进 `LiveAgentSnapshot` 并改 `merge_static_and_live`，本设计不做；若要，另开设计。

### 5. 投影裁剪

`yi-agent-core/src/image_projection.rs`：

- `ProjectionLimits` 增 `max_images: Option<usize>`（`Default` 为 `None`）。
- `ProjectionStep` 增一个 `Trimmed`，表示「因张数超限而裁剪」，与因字节超限的去重/缩放/占位区分开（日志与提示语要能说清原因）。
- `project_with` 在字节阶梯**之前**先做张数裁剪：按出现顺序保留**最新** N 张（有 `path` 的按 path 计名额，同一张图的重复副本只占一个；**无 `path` 的图每张各占一个名额**，因为它们无法按需重取），更旧的替换为 `[图片已省略: path]` 占位，`placeheld` 计数累加。
  - 无 `path` 的图在张数裁剪里允许被替换，不违反字节阶梯那条「无 path 图永不替换」的不变式：后者约束的是「为省字节而丢不可重取的信息」；张数上限是硬约束，超了请求根本发不出去，留占位至少能让模型知道这里原本有图。
  - 为什么最新优先：用户刚贴/刚看的图最可能是当前要讨论的对象；旧图的信息价值随时间衰减。
  - 为什么在字节阶梯之前：张数上限是硬性协议约束，字节上限是容量约束；先削掉硬约束再谈容量，避免「为了压字节把该看的图缩了，却仍因张数超限被拒」。
- 只改**发送副本**，`Session` 与落盘 `.jsonl` 逐字不变；桌面端按 `path` 走 `image/read` 读回原图，界面零影响（与现有字节投影同一不变式）。

`yi-agent-core/src/agent.rs` 的调用点把 `effective.request_max_images` 传进 `ProjectionLimits`；`merge_static_and_live` 不涉及（静态配置字段）。

## 验收与测试

采用 mock 测试，不调用真实 LLM API。

1. 探测：wiremock 在 `count = 11` 时返回 `too many images: maximum allowed for model X is 10, got 11`，断言得出 `10`（不是 11）、且探到 10 后不再发更大张数的请求；在 `count = 4` 时要求 body 里确有 4 个 image part。
2. 探测：只拒不说数字时走二分，断言请求次数有界（≤ 6 次）且结果是「最后一个通过的值」。
3. 探测：401 → `error` 非空、`max_images` 为 `None`，且**不写任何默认值**（断言 models.json 里该字段为 `null`）。
4. 探测：全档通过 → `max_images = Some(64)`。
5. 写回：探测期间改连接字段，`apply_probe_result` 不落盘（沿用并补测指纹作废路径）。
6. 投影：`max_images = Some(3)`、4 张不同 path 的图 → 最旧那张变占位、后 3 张原样、`step == Trimmed`、`placeheld == 1`。
7. 投影：`max_images = None` → 输出与改动前逐字相同（防回归断言）。
8. 投影：张数裁剪与字节去重同时触发时，结果满足两者（张数 ≤ N 且字节台阶继续生效）。
9. 配置链：`ModelEntry.limits.max_images = Some(7)` 经 `resolve_effective` + `build_agent_config` 后 `AgentConfig.request_max_images == Some(7)`。
10. 提交前 `cargo fmt --all` 与 `just ci` 全绿，合并到 `main` 后在合并结果上再跑一次。
11. 同一提交同步 `docs/project-management/yi-agent-llm.md`、`yi-agent-core.md`、`yi-agent-runtime.md`、`yi-agent-app-server.md` 的相关条目与索引计数。

## 风险

- 探测结论与真实请求不完全同形（图片尺寸不同、可能被网关按像素而非张数计），可能探出乐观值。**不掩盖**：一旦真实请求仍被拒，`InvalidRequest` 会带着上游原话报给用户，用户可手动重探或改用更小批次。
- 封顶 64：上限高于 64 的模型只会拿到「至少 64」这个保守结论，行为是正确的（少放图），不会误拒。
- `ModelCapabilitiesChanged` 载荷扩展需要同步 app-server 的 exhaustive match 与 desktop 的 TypeScript 类型；这是本设计唯一跨端改动，实施时优先完成并跑 `bindings-check`。
