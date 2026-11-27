# Prefill 估算与 compact 判据的 CoT 口径修正设计

**日期：** 2026-11-27
**状态：** 设计已确认，待实现
**前序调查：** `scripts/prefill_accuracy.py` 是本设计的量化验收工具（见 §5.2）

## 0. 结论摘要

回答用户的两个问题：

| 问题 | 答案 |
| --- | --- |
| TUI 的 `prefill` 数字是否包含 CoT？ | **结构上包含，但实际恒为 0。** 见 §1.2 |
| prefill 的计算是否准确？ | **不准确：系统性偏低约 12%。** 见 §1.6 |
| compact 的 limit 是否考虑 CoT？ | **触发判据间接考虑（贴近真实），预算侧刻意不考虑。这个取舍是对的。** 见 §1.5 |

**本设计最重要的一个结论，是从数据里推翻了一个看似合理的假设：**

> OpenAI Responses 通道的 `encrypted_content` 上游**不按 prompt token 计费**。

实测证据见 §1.4。这意味着任何"把密文按字符折算成 token"的修补都会让估算**更不准**，而不是更准。本设计因此**拒绝**了"按 `ThinkingToken` 变体给 CoT 定价"的方案——那是调查初期的假设，已被数据证伪。

真实缺口是另外三处：**字符单价偏离实测密度**、**图片漏算**、**`ToolResult` 递归不全**。

---

## 1. 问题

### 1.1 两个估算器互相打架

- `agent.rs::estimate_tokens`（`yi-agent-core/src/agent.rs:2744`）：`ascii/4.0 + non_ascii/1.5`，走 `f32` 后截断。
- `compact.rs::estimate_text_tokens`（`yi-agent-core/src/compact.rs:75`）：`ascii.div_ceil(4) + (non_ascii*2).div_ceil(3)`。

同一段文本两者结果不同。例：5 个 ASCII 字符 → 前者 `1`（`1.25` 截断），后者 `2`（`div_ceil`）。

后果：**状态栏显示的量**与**compact 认为该压缩的量**不是同一把尺子。前者偏小（截断），后者偏大（向上取整），在阈值附近可能一个已经超、另一个还没超。

### 1.2 prefill 是否包含 CoT：结构上包含，实际恒为 0

`estimate_prefill_tokens`（`agent.rs:2794`）对 `Thinking` 只取明文：

```rust
// 与 compact 的 estimate_block_tokens 口径一致：只按明文估算，
// 凭证不计入，否则状态栏估算与实际上下文漂移（spec §3.3）。
ContentBlock::Thinking { text, .. } => { total += estimate_tokens(text); }
```

注释里的判断是**对的**，但代码没写到点子上：真正该问的不是"要不要算 CoT"，而是"**这个变体在上行时到底占多少 token**"。

四种 `ThinkingToken` 变体的实际上行形态（`yi-agent-core/src/message.rs:61-80`）：

| 变体 | 上行内容 | 明文 `text` 上行 | 是否占 prompt token |
| --- | --- | --- | --- |
| `Signature(text)` | thinking 明文 + signature | 是 | 明文占，**signature 也占**（现实现漏算 signature） |
| `Redacted(data)` | 仅不透明 `data` | 否 | `data` 占（现实现按明文算 = 0，**低估**） |
| `Encrypted { encrypted_content, summary }` | `encrypted_content` + `summary` | 否 | **实测不占**（见 §1.4） |
| `None` | 仅当消息带 tool_use 时以 `reasoning_content` 上行 | 是 | 占（现实现正确） |

**本机实测分布：** `.yi-agent/threads` 与 `~/.yi-agent/threads` 共 55 个会话、**1424 个 thinking 块**，**全部是 `Encrypted`，且 `text` 全为空**（`text` 由 `summary` 拼出，而 summary 实际多为 `[]`）。

所以当前状态栏回答用户的问题是：**"结构上把 CoT 算进了 prefill，但因为全部是 `Encrypted` 且明文为空，该项恒加 0。"** 这不是 bug，而是**恰好正确**。

### 1.3 `ToolResult` 里的图片被完全漏算

```rust
ContentBlock::ToolResult { content, .. } => {
    for b in content {
        if let ContentBlock::Text(t) = b { total += estimate_tokens(t); }
    }
}
```

只认 `Text`。而 `view_image` 恰恰把图片塞进 `ToolResult`（`yi-agent-tools/src/fs/view_image.rs:111-118`，`ToolResult::with_content(vec![Text(label), Image{..}])`）。

每看一张图，估算少 1844 token。这是**真实缺陷**：本机 8 张图片样本即可观察到明显缺口。

`compact.rs::estimate_block_tokens` 的同类函数是正确的（`content.iter().map(estimate_block_tokens).sum()`，递归），所以这纯粹是**实现分叉**而非有意设计。

### 1.4 加密 CoT 不被计费：实测证据

这是本设计的关键事实，用两种独立方法验证。

**方法一：组间对比（同口径，仅加密 CoT 有无不同）**

| 分组 | n | `est(仅消息) / real` 中位 |
| --- | --- | --- |
| 无加密 CoT | 458 | **0.733** |
| 有加密 CoT | 48 | **0.743** |

加密 CoT 占真实 prompt 的中位份额是 **32.5%**（median 119,303 字符 ≈ 29,826 token，对 median 95,970 的真实 input）。若它真被计费，含 CoT 组的比值应显著高于无 CoT 组。实测差值只有 **+0.010**，在噪声内。

**方法二：相邻轮差分回归（消掉固定开销）**

同一线程内相邻两轮取差分，固定开销（system + tools）自动抵消，再用最小二乘分离两个系数：

```
Δreal = -64 + 1.185 × Δplain + 0.038 × Δencrypted_cot
                          (n=73 deltas)
```

- `β = 1.185` → 正文真实密度 ≈ **3.38 字符/token**（不是 4.0）
- `γ = 0.038` → **加密 CoT 的系数是 0**，不是 1，也不是 0.25

两种方法都指向同一结论：**`encrypted_content` 不按 prompt token 计费**。（合理推测：上游把它当作可校验的回放凭证，结构与正文不同源。）

**因此：任何"把密文按字符折算计入 prefill"的改动都会让估算偏离真实值。本设计明确不做。**

### 1.5 compact 的 limit 与 CoT

用户追问的第二点。分两处看，结论**不同**，且这个不同是**对的**：

**(a) 触发判据：间接计入，且贴近真实。**

`maybe_auto_compact` 比较 `session.last_input_tokens()` 与 `compact_threshold`（`agent.rs:2552`）。`last_input_tokens` 来自 `usage.input_tokens`（`agent.rs:1716`），即 **provider 返回的真实值**，不是本地估算。

provider 既然不为加密 CoT 计费，真实 `input_tokens` 里就不含它——**判据自动正确**。这正是"用真实值而非估算值"的价值。

**(b) 压缩预算：刻意不计入，且必须保持不计入。**

`compact.rs::estimate_block_tokens` 对 `Thinking` 只按 `text` 计（`compact.rs:97`）；保留的工具后缀会被 `strip_thinking` 剥掉（`compact.rs:271`）；摘要请求把 `Thinking` 换成 `"[思考]"` 占位（`compact.rs:431`）。

这是**有意的**设计：摘要模型不该重现推理明文，否则会出现"摘要声称有、实际凭证已丢"的语义错位。压缩后的历史也确实不带这些块，所以预算里不算它们是对的。

**结论：compact 的 CoT 口径不需要改。** 要改的是另外三个真实缺口（见 §1.6、§3.5）。

### 1.6 量化基线：真实缺口在哪

TUI 的 `estimate_prefill_tokens` 统计口径是 **system + tools schema + 全部消息**。要评价它准不准，必须按同一口径重构真实请求体，否则会得出错误结论。

口径校准（本机实测，见 §5.2 脚本）：

| 分量 | ASCII 字符 | CJK 字符 | `@/4, /1.5` |
| --- | --- | --- | --- |
| base system prompt | 4,200 | 6 | 1,054 |
| 项目指令（`CLAUDE.md`） | 11,801 | 4,252 | 5,785 |
| skills catalog（18 个） | 4,219 | 25 | 1,071 |
| tools 描述 + schema（26 个） | 12,960 | 1 | 3,241 |
| **固定开销合计** | **33,180** | **4,284** | **11,151** |

真实值取自 140 个 `cache_read == 0` 的 turn（此时 `input_tokens` 就是纯未缓存 prompt 大小，无缓存干扰）。

**当前实现（`/4, /1.5`）：**

| 统计范围 | `est / real` 中位 | p10 | p90 | 判定 |
| --- | --- | --- | --- | --- |
| **仅消息**（漏掉固定开销） | **0.755** | — | — | 假象 |
| **含固定开销**（真实口径） | **0.881** | 0.752 | 0.978 | 未达标 |

**这里有一个必须点明的陷阱：** 只统计消息得到 0.755，看起来"严重偏低"；但代码实际**包含** system 与 tools，真实口径是 **0.881**。把前者当成 TUI 的表现会得出"低估 25%"的错误结论，进而做出错误的修复（例如给 CoT 定价）。真实偏差是**约 12%**。

**偏差的成因用回归分离：** 对 140 个未缓存 turn 做四元回归（截距 + ASCII + CJK + 图片）得到 ASCII 除数 **3.79**、CJK 除数 **1.13**、每图 **873**。即：

- 代码假定 **4.0** 字符/token，真实是 **3.8** 左右 → **系统性低估约 5%**
- 代码假定 CJK **1.5** 字符/token，真实是 **1.13** → **低估约 25%**（现代 tokenizer 对中文更密）
- 图片按 1844 计，实测拟合 873，但样本仅 8 张，不足以支撑改动 → **保守不动**

### 1.7 Anthropic 原生的缓存口径（当前不发生，但要留对）

`last_input_tokens` 只取 `usage.input_tokens`（`agent.rs:1716`），从不合并缓存字段。两种 provider 语义相反：

- **OpenAI 系**：`prompt_tokens` **已含**缓存。本机 367 条同时带 `cache_read` 的记录，**367/367** 满足 `input_tokens >= cache_read`，非缓存部分中位仅 548。
- **Anthropic 原生**：`input_tokens` **不含**缓存，真实 prompt 总量 = `input_tokens + cache_read + cache_creation`。

**但本仓库当前不发送 `cache_control`**（全仓库 `grep cache_control` 无生产代码命中），所以 Anthropic 原生通道**不会产生缓存命中**，这个缺口暂时不触发。

保留这条修正的理由是**正确性**而非紧急缺陷：一旦将来启用 prompt caching，长会话（命中率可达 95%）的自动压缩会几乎永不触发，且症状隐蔽（估算永远偏低、永不压缩）。

### 1.8 provider 不报 usage 时压缩静默失效

`maybe_auto_compact` 的判据是 `Some(tokens) if tokens >= threshold`，`None` 直接跳过（`agent.rs:2552-2555`）。不返回 usage 的网关会让自动压缩**永久不触发**，且没有任何本地兜底。

---

## 2. 目标与非目标

**目标：**

- 全仓只有一个 token 估算器，prefill 显示与 compact 预算共用。
- 字符单价按实测密度校准，消除系统性低估。
- `ToolResult` 内的图片与文本一视同仁（修真实漏算）。
- 区分「计费口径」与「上下文占用口径」，让 Anthropic 原生通道下 compact 判据正确。
- provider 不报 usage 时，compact 有本地兜底而不是静默失效。
- 桌面端的上下文占用与 TUI 显示同一口径。

**非目标（每条都有明确理由）：**

- **不给 CoT 按变体定价。** 数据证明加密 CoT 不计费（§1.4），给它定价会让估算更差。`Signature` 漏算 signature、`Redacted` 按明文算——这两处在**当前通道组合下影响为 0**（本机 1424 块全是 `Encrypted`），改动无验收信号，留待 Anthropic 原生 + prompt caching 启用时再评估。
- **不改 `input_tokens` 的存储与计费语义。** `yi-agent-store` 把它当计费量累加，`/cost` 按三列分别展示（`tui/cost.rs:29-31`）。归一化会污染这两处。
- **不改 compact 预算对 CoT 的处理。** 见 §1.5(b)。
- **不引入真实 tokenizer。** 仍为字符启发式；本次只校准常数。
- **不改图片单价。** 样本量不足以支撑，保留 1844（偏高是安全方向：宁可早压缩）。
- 不改变 usage 落盘既有字段语义（只做向后兼容追加）。

---

## 3. 设计与实现

### 3.1 新模块 `yi-agent-core/src/token_estimate.rs`

**唯一真相源。** 常数按 §1.6 的实测校准：

```rust
/// ASCII 字符/token。实测 3.79（n=140 未缓存 turn），取 3.6 并留余量：
/// 低估 prompt 会让 compact 晚触发（上下文溢出风险），高估只是早压缩。
/// 取 3.6 使 est/real 中位落在 0.984（目标区间 0.90–1.15 的中部）。
const ASCII_CHARS_PER_TOKEN_NUM: usize = 18;   // 3.6 = 18/5
const ASCII_CHARS_PER_TOKEN_DEN: usize = 5;

/// CJK 字符/token。实测 1.13，取 1.3 与 ASCII 同步保守化。
const CJK_CHARS_PER_TOKEN_NUM: usize = 13;     // 1.3 = 13/10
const CJK_CHARS_PER_TOKEN_DEN: usize = 10;

/// 每张图片的估算 token。实测拟合 873，但样本仅 8 张，
/// 保留 compact 现用的 1844（偏高 = 早压缩，安全方向）。
pub const IMAGE_TOKEN_ESTIMATE: usize = 1844;

/// 整数运算，不用浮点：避免 `f32` 截断造成的 A/B 不一致。
pub fn estimate_text_tokens(text: &str) -> usize {
    let mut ascii = 0usize;
    let mut non_ascii = 0usize;
    for c in text.chars() {
        if c.is_ascii() { ascii += 1 } else { non_ascii += 1 }
    }
    div_ceil(ascii * ASCII_CHARS_PER_TOKEN_DEN, ASCII_CHARS_PER_TOKEN_NUM)
        + div_ceil(non_ascii * CJK_CHARS_PER_TOKEN_DEN, CJK_CHARS_PER_TOKEN_NUM)
}

fn div_ceil(a: usize, b: usize) -> usize { a.div_ceil(b) }
```

**用整数分子/分母而非浮点**，是本设计对 §1.1 的直接修复：两个估算器打架的根因之一就是 `f32` 截断 vs `div_ceil`。统一到整数 `div_ceil` 后，"同一文本必然同一结果"成为类型层面的保证，可以写成断言。

**`estimate_block_tokens(block: &ContentBlock) -> usize`** 按块分派：

| 块 | 计价 |
| --- | --- |
| `Text(t)` | `estimate_text_tokens(t)` |
| `ToolUse { name, input, .. }` | `estimate_text_tokens(name) + estimate_text_tokens(&input.to_string())` |
| `ToolResult { content, .. }` | `content.iter().map(estimate_block_tokens).sum()` ← **递归，图片一并计入** |
| `Image { .. }` | `IMAGE_TOKEN_ESTIMATE` |
| `Thinking { text, token }` | `estimate_thinking_tokens(text, token)`（见 3.2） |

另提供 `estimate_message_tokens(&Message)`、`estimate_messages_tokens(&[Message])`。

**迁移方式：**

- `compact.rs` 三处私有实现（`estimate_text_tokens` / `estimate_block_tokens` / `estimate_message_tokens`）删除，改为 `use crate::token_estimate::*`。
- `agent.rs::estimate_tokens` 删除；`estimate_prefill_tokens` 改为调用 `estimate_messages_tokens`。
- **`compact.rs` 的常数变化会改变预算行为**（这是有意的，但要明确）：`DEFAULT_COMPACT_USER_BUDGET_TOKENS = 20_000`、`DEFAULT_COMPACT_TOOL_BUDGET_TOKENS = 12_000`（`compact.rs:29-31`）是按旧单价定的。单价收紧 10%~13% 后，同样的字节数会被估成更多 token，压缩会**更早**触发。方向安全，但需在 §5.1 加一条断言：**对同一历史，plan_compaction 选出的保留集合不会变大**（预算更紧只会少留，不会多留）。

### 3.2 `Thinking` 的定价：保持现状

```rust
fn estimate_thinking_tokens(text: &str, token: &ThinkingToken) -> usize {
    match token {
        // 明文不上行，如实不上行。
        ThinkingToken::Encrypted { .. } => 0,
        // 只上行 data。
        ThinkingToken::Redacted(data) => estimate_text_tokens(data),
        // 明文上行；signature 的上行开销未建模（见 §2 非目标）。
        ThinkingToken::Signature(_) => estimate_text_tokens(text),
        // 仅带 tool_use 时上行，按全量明文计是上界（宁可早压缩）。
        ThinkingToken::None => estimate_text_tokens(text),
    }
}
```

与现状的差别只有一处：**`Encrypted` 从"按 `text` 计"显式改为 `0`**。本机 `text` 恒空，故行为无变化；但这是个**语义澄清**——如果将来上游开始填充 `summary`，旧代码会因 `text` 变长而虚增估算，新代码不会。同时 `Redacted` 从"按 `text` 计"改为"按 `data` 计"（`text` 恒空，故现在也是 0 vs 0，但语义正确）。

**为什么 `Signature` 不给 signature 计价：** 数据无法验证（本机 0 个 `Signature` 样本），新增计价无验收信号，且 `Signature` 只在 Anthropic 原生 + 非 redacted 场景出现。列为非目标，避免无证据的改动。

### 3.3 `TokenUsage` 增加计费口径标记

`yi-agent-core/src/provider.rs` 的 `TokenUsage` 追加：

```rust
/// `input_tokens` 是否**不含**缓存命中。
///
/// Anthropic 原生为 true（真实 prompt 总量 = input + cache_read + cache_creation）；
/// OpenAI 系为 false（`prompt_tokens` 已含缓存，实测 367/367 满足 input >= cache_read）。
/// 只用于派生上下文占用口径，不参与计费、不落盘、不上线协议。
#[serde(skip)]
pub input_tokens_exclude_cache: bool,
```

派生访问器：

```rust
impl TokenUsage {
    /// 本次请求的**完整 prompt 总量**（上下文占用口径）。
    pub fn prompt_total_tokens(&self) -> u32 {
        if !self.input_tokens_exclude_cache {
            return self.input_tokens;
        }
        self.input_tokens
            .saturating_add(self.cache_read_input_tokens.unwrap_or(0))
            .saturating_add(self.cache_creation_input_tokens.unwrap_or(0))
    }
}
```

赋值点（生产代码仅两处，其余为测试替身，`Default` 即 `false`）：

- `yi-agent-llm/src/anthropic/stream.rs:267-273`（`message_start`）：置 `true`。
- `yi-agent-llm/src/openai/stream.rs:224-230`、`openai/responses/stream.rs:292-309`：保持 `false`。

`merge_snapshot` 同步该标记：后到的 `true` 覆盖 `false`（同通道内恒定，合并只是防御）。

**新增字段的编译影响（必须一次改完，否则全仓编译失败）：**

`TokenUsage` 只有 `Clone/Default/PartialEq/Serialize`，**没有 `Deserialize`**，所以不存在反序列化遗漏。但以下**逐字段穷举构造**必须补 `input_tokens_exclude_cache: false`：

- `yi-agent-core/src/provider.rs:903`、`:924`、`:1309`
- `yi-agent-app-server/src/server/tests/mod.rs:64`
- `yi-agent-app-server/src/server/tests/side.rs:628`
- `yi-agent-app-server/src/translate.rs` 内多处测试构造

**边界：** 该字段**不得**进入 `thread/tokenUsage/updated` 的 `input_tokens` 语义，也**不得**落盘（`#[serde(skip)]` 已保证后者；前者由 §3.6 的派生字段承担）。

### 3.4 prefill 显示的取值

`tui/app.rs:3214`：

```rust
statusbar.set_token_target(usage.prompt_total_tokens() as u64, usage.output_tokens as u64);
```

`EstimatedPrefill` 的估算值本身已是「完整请求体」口径（system + tools + 投影后 messages），无需再调整。`statusbar.rs:37` 的 `max` 语义保持不变。

### 3.5 compact 判据的三处修正

**(a) 用完整 prompt 总量。** `agent.rs:1716` 的写入改为 `usage.prompt_total_tokens()`。字段名与类型不变，只在来源处归一。（§1.7）

**(b) 补上下一轮会带上的 assistant 回复。** 记录的语义是"上一轮请求的完整 prompt"，但下一轮请求还会带上那一轮的 assistant 回复：

```rust
let tokens = usage.prompt_total_tokens().saturating_add(usage.output_tokens);
```

**(c) 无 usage 时用估算兜底。** `Session` 增加 `last_request_estimate: Option<u32>`，在发出 `AgentEvent::EstimatedPrefill` 的同一处写入（`agent.rs:1548-1549`）。`maybe_auto_compact` 取值改为：

```rust
let observed = snapshot.last_input_tokens().or(snapshot.last_request_estimate());
match observed {
    Some(tokens) if tokens >= threshold => {}
    _ => return (AutoCompact::Skipped, false),
}
```

兜底值天然包含 system 与 tools schema（估算点持有完整 `ProviderRequest`，而 `maybe_auto_compact` 拿不到），无需新增参数。

走兜底路径时打一条日志：`tracing::info!(threshold, estimate, "compact judge falling back to local estimate: provider reported no usage")`。

**(d) 压缩成功后的清理。** `replace_messages` 后仍 `set_last_input_tokens(None)`，同时清 `last_request_estimate`（否则会用旧估算立即二次触发）。

### 3.6 桌面端同步

**服务端通知**（`app-server/src/protocol.rs:619` 的 `TokenUsage` 变体）追加派生字段：

```rust
/// 本轮最后一次调用的**完整 prompt 总量**（上下文占用口径）。
/// 与 `input_tokens` 的区别仅在 Anthropic 原生通道（后者不含缓存）。
#[ts(type = "number")]
prompt_total_tokens: u32,
```

**派生点必须用合并后的快照，不能用单个事件。** `UsageSnapshot`（`translate.rs:31-39`）当前**不保存** `input_tokens_exclude_cache`。必须：

1. `UsageSnapshot` 增加 `input_tokens_exclude_cache: bool`；
2. `merge()` 的两个分支都写入该标记；
3. `usage_notification()` 用**快照上的**四个字段计算派生值：

```rust
prompt_total_tokens: if self.usage.input_tokens_exclude_cache {
    self.usage.input_tokens
        .saturating_add(self.usage.cache_read_input_tokens)
        .saturating_add(self.usage.cache_creation_input_tokens)
} else {
    self.usage.input_tokens
},
```

不能用 `usage.prompt_total_tokens()` 直接取单个事件：Anthropic 的缓存字段在 `message_start` 到达，若该事件被后续 `message_delta` 判为「新调用」就会丢字段——按快照计算才与 `input_tokens` 的口径一致。

`total_*` 四个累计字段**不变**（计费口径）。

**落盘**（`thread_store.rs:205` 的 `TurnUsage`）追加：

```rust
/// 完整 prompt 总量；旧日志缺失时回退到 `input_tokens`。
#[serde(default, skip_serializing_if = "Option::is_none")]
pub prompt_total_tokens: Option<u32>,
```

**注意 `TurnUsage` 的 derive 与 `TokenUsage` 不同**：`TurnUsage` 实现了 `Deserialize`（`thread_store.rs:204`），所以新字段必须带 `#[serde(default)]`，否则旧日志整条记录反序列化失败。`TokenUsage` 没有 `Deserialize`，其新字段的 `#[serde(skip)]` 只是防御性写法。

唯一生产构造点是 `server/driver/turn_driver.rs:924`（从 `Notification::TokenUsage` 解构构建），在那里一并写入。使冷会话恢复（`thread/readItems` / `thread/resume` 回放 `usage`）也能显示正确占用。

**前端：**

- `desktop/src/lib/protocol.ts`：`Usage`（`:174`）加 `promptTotal?: number`；`WireUsage`（`:188`）加 `prompt_total_tokens?: number`；`wireUsageToUsage`（`:246`）映射 `promptTotal: u.prompt_total_tokens`。三者都在同一个文件里，无需改 `session.ts`。
- `desktop/src/lib/usageCommand.ts:93` 的 `context.used` 改为 `snapshot.promptTotal ?? snapshot.input`。
- 计费行（`sessionRowsFrom` / `estimateCost`，`usageCommand.ts:56-89`）**继续用 `input`**，不受影响。

---

## 4. 边界与错误处理

- **`prompt_total_tokens` 溢出**：三个 `u32` 相加用 `saturating_add`。真实上下文远超 `u32` 上限前会先触发压缩。
- **旧日志兼容**：`TurnUsage` 新字段 `Option` + `serde(default)`；缺失时前端回退 `input`，行为与今天一致。
- **`#[serde(skip)]` 的传播**：`TokenUsage` 用于 app-server 线协议与 thread 落盘。标记字段不进 wire，不影响协议兼容；`translate.rs` 在进程内直接读该字段，不依赖序列化。
- **测试替身**：`Default::default()` 给出 `false`，全部现有 `impl Provider` 替身无需改动。
- **整数溢出**：`ascii * 5` 在 64 位平台下对 4GB 文本才溢出，远超实际；`div_ceil` 不产生 `a+b` 溢出风险。
- **常数变更的连锁效应**：`compact` 的预算常数未变，但单价收紧会让压缩更早触发。详见 §3.1 的迁移断言与 §5.1。

---

## 5. 验收

### 5.1 单元测试

**`token_estimate` 模块：**

- `estimate_text_tokens` 与旧公式**不等价**（这是有意的常数变更）。改为断言 **单调不降**：对 `ascii ∈ [0,5000]` 与 `cjk ∈ [0,5000]` 的穷举，新值 **≥ `compact.rs` 旧公式** 且 **≥ `agent.rs` 旧公式**。已实测穷举无例外（`div_ceil` 与两套有理数除数在这个范围内单调），故此断言是严格可满足的，不会日后"随机失败"。
- 纯 ASCII 1,000 字符 → 278（`1000*5` 除 18 向上取整）。纯 CJK 1,000 字符 → 770。
- 幂等性：同一文本多次调用结果相同（替代原先的"两估算器等价"断言）。
- `ToolResult` 含 `Image` 时计入 1844（`view_image` 的实际产出形态）。
- `Thinking` 四变体：`Encrypted` 恒 0（无论 `text` 多长）；`None` / `Signature` 随 `text` 增长；`Redacted` 随 `data` 增长且与 `text` 无关。

**`provider.rs`：**

- `prompt_total_tokens()`：`exclude_cache=false` 时等于 `input_tokens`；`true` 时等于三项之和；`None` 缓存字段按 0。

**`agent.rs`：**

- 无 usage 时 `maybe_auto_compact` 用 `last_request_estimate` 触发（构造只发 Delta、不发 Usage 的 `Provider`，断言 `AutoCompacting` 仍出现）。
- 压缩成功后 `last_request_estimate` 被清空，不会立即二次压缩。

**`compact.rs`：**

- 对同一输入历史，新实现选出的保留集合**不大于**旧实现（预算更紧只少留不多留）。

**`translate.rs` / `usageCommand.test.ts`：**

- 通知携带 `prompt_total_tokens`；`context.used` 取该字段；旧日志（无该字段）回退 `input`。
- Anthropic 快照（`exclude_cache = true`）派生值为三项之和；OpenAI 快照等于 `input_tokens`。

### 5.2 真机量化回归

`scripts/prefill_accuracy.py` 按真实请求体结构（system + tools + 历史的投影消息）逐轮比对 `估算 / 真实`。

**关键实现要求（调查中踩过的坑，必须遵守）：**

1. **配对规则**：`usage` 对应本轮**最后一次** provider 调用，其请求历史 = 本轮 `messages` 快照**去掉末尾连续的 `Assistant`**。用"上一轮快照"会严重错配（含工具循环的轮次尤其离谱）。
2. **必须重构固定开销**（system prompt + 项目指令 + skills catalog + tools schema），否则只能测到消息部分，得到 0.755 这个假象（§1.6）。
3. **只用 `cache_read == 0` 的 turn** 做精度评价，此时 `input_tokens` 就是纯未缓存 prompt，无缓存口径干扰。
4. **CJK 与 ASCII 必须分开计数**，合成一个"字符数"会掩盖 CJK 单价偏差。

**判定标准：**

| 分组 | 当前 | 修复后要求 |
| --- | --- | --- |
| 含固定开销 · 全集（n=140） | **0.881** | **0.90 – 1.15** |
| 含加密 CoT 子集 | 0.881 量级 | **0.90 – 1.15**，且与无 CoT 组无显著差异 |
| 无加密 CoT 子集 | 0.881 量级 | **0.90 – 1.15** |

预期落点：`/3.6, /1.3` 给出中位 **0.984**（p10 0.843、p90 1.096）。

留出验证（按线程哈希奇偶二分，train 79 / test 61）已确认常数不是过拟合：test 集中位 **0.994**。

区间外的样本需逐条说明原因（压缩后首轮、图片占位降级等）。

### 5.3 手工验证

- **OpenAI 兼容通道**（当前主要通道）：确认真实值到达前后 `prefill` 无跳变（`prompt_total_tokens == input_tokens`，行为应与今天完全一致），且绝对值比修复前**略高**（单价收紧），更接近 provider 返回值。
- **Anthropic 原生通道**：本轮不产生缓存（仓库不发 `cache_control`），验证券商路径不 panic、`prompt_total_tokens == input_tokens + 0 + 0`。
- **compact 兜底**：用一个不返回 usage 的假 provider 跑长会话，确认 `AutoCompacting` 仍出现（修复前永不出现）。

---

## 6. 影响面清单

| 文件 | 改动 |
| --- | --- |
| `yi-agent-core/src/token_estimate.rs` | **新增**：唯一估算器（校准后的整数常数） |
| `yi-agent-core/src/lib.rs` | 导出模块 |
| `yi-agent-core/src/compact.rs` | 删三处私有估算，改调用新模块；`IMAGE_TOKEN_ESTIMATE` 移入新模块 |
| `yi-agent-core/src/agent.rs` | 删 `estimate_tokens`；改 `estimate_prefill_tokens`；`Session` 加 `last_request_estimate`；`maybe_auto_compact` 取值与兜底 |
| `yi-agent-core/src/provider.rs` | `TokenUsage` 加标记字段与 `prompt_total_tokens()`；`merge_snapshot` 同步标记 |
| `yi-agent-llm/src/anthropic/stream.rs` | 置 `input_tokens_exclude_cache = true` |
| `yi-agent-app-server/src/protocol.rs` | 通知加 `prompt_total_tokens` |
| `yi-agent-app-server/src/translate.rs` | `UsageSnapshot` 携带标记并派生 |
| `yi-agent-app-server/src/thread_store.rs` | `TurnUsage` 加 `prompt_total_tokens`（兼容可选） |
| `yi-agent-app-server/src/server/driver/turn_driver.rs` | 构造 `TurnUsage` 时写入新字段 |
| `yi-agent/src/tui/app.rs` | 状态栏取 `prompt_total_tokens()` |
| `desktop/src/lib/protocol.ts` | `Usage` / `WireUsage` 加字段 |
| `desktop/src/lib/protocol.ts` | `wireUsageToUsage` 映射（该函数在 protocol.ts:246，不在 session.ts） |
| `desktop/src/lib/usageCommand.ts` | `context.used` 取派生字段 |
| `scripts/prefill_accuracy.py` | 落地本设计的量化回归工具（需按 §5.2 的四条要求修正） |

`yi-agent-store` 的计费累加路径**不动**。

---

## 7. 数据来源与方法学

所有量化结论可复现，输入是本机真实会话日志：

- 日志位置：`<repo>/.yi-agent/threads/*.jsonl`、`~/.yi-agent/threads/*.jsonl`
- 记录结构：`type: "turn"`，字段 `items`、`usage`、`usage_total`、`messages`
- 样本：55 个会话；507 条带 usage 的 turn；其中 140 条 `cache_read == 0` 用于精度评价
- 日志**不记录** system prompt 与 tools schema，故 §1.6 的固定开销由源码实测重构（`system_prompt.rs`、`CLAUDE.md`、skills frontmatter、tools `description()` + `schema()`）

**三条方法论修正（都是调查中先错后对的，实现时不要再犯）：**

1. 用"上一轮 messages"当本轮请求历史是错的（§5.2 要求 1）。
2. 只统计消息、不重构固定开销，会得到 0.755 的假象（§5.2 要求 2）。
3. 把含 CoT 与不含 CoT 直接比 `est/real` 而不控制固定开销，会误判 CoT 被计费——差分回归（§1.4 方法二）才是正确的分离手段。
