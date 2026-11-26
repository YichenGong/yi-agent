# 单请求图片张数上限探测式适配 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 通过探测得知每个模型单请求的图片张数上限，写回 `models.json`，并在发送副本上按该上限裁剪历史图片，从而不把任何具体数字硬编码进代码。

**Architecture:** 复用现有能力探测链路（`reasoning_probe` → `probe.rs` → `spawn_probe` → `apply_probe_result`）多跑一段「图片计数探测」，结果写进 `ModelEntry.limits`；再经 `resolve_effective` → `RuntimeConfig` → `AgentConfig` 注入运行期，由 `image_projection` 在字节阶梯之前先做张数裁剪。会话历史与落盘文件逐字不变。

**Tech Stack:** Rust 2024 edition、serde、tokio、reqwest、wiremock（测试）、cargo nextest、TypeScript（desktop 类型同步）。

## Global Constraints

- 探测上限封顶 **64**；档位为 `4 → 8 → 16 → 32 → 64`。
- 未探测到（`None`）时**不设限**，行为与改动前逐字一致；严禁写入任何猜测的默认值或 `0`。
- 不做运行时「撞 400 读出上限再重投」的自适应。
- 不按模型名硬编码上限表。
- 投影只改**发送副本**；`Session` 与落盘 `.jsonl` 必须逐字不变。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all`，并跑 `just ci` 全绿。
- 严禁在 `main` 上直接提交；所有改动在本 worktree 的 `feat/llm-image-count-probe` 分支。
- Commit message 用 conventional commits，不加 `Co-Authored-By`。
- 探测/投影的结论必须可解释：探测失败写 `error`，不伪装成「无限制」或「0 张」。

## File Structure

| 文件 | 职责 | 动作 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` | `ModelLimits` 类型、`ModelEntry.limits` 字段、宽容反序列化、`resolve_effective` 透传 | 修改 |
| `yi-agent-rs/crates/yi-agent-llm/src/probe.rs` | 图片计数探测：构造多图请求、读状态码与错误体、二分收敛 | 修改 |
| `yi-agent-rs/crates/yi-agent-runtime/src/reasoning_probe.rs` | 编排：effort 探测之后串行跑图片计数探测，填 `ProbeOutcome.limits` | 修改 |
| `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs` | `apply_probe_result` 写回 `limits`、`entry_view` 暴露 `limits` | 修改 |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model.rs` | 广播载荷带 `limits` | 修改 |
| `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` | `ModelCapabilitiesChanged` 增 `limits` | 修改 |
| `yi-agent-rs/crates/yi-agent-runtime/src/config.rs` | `RuntimeConfig.model_max_images` | 修改 |
| `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs` | 注入 `AgentConfig.request_max_images` | 修改 |
| `yi-agent-rs/crates/yi-agent-core/src/agent.rs` | `AgentConfig.request_max_images` 字段 + 调用点传参 | 修改 |
| `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs` | `ProjectionLimits.max_images`、`ProjectionStep::Trimmed`、张数裁剪 | 修改 |
| `desktop/src/lib/models.ts` | `ModelEntryView.limits` 类型 | 修改 |

---

### Task 1: 条目字段与反序列化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs:61-95`（`ModelEntry`）、`:218-265`（deserializer 区）
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`（`#[cfg(test)] mod tests`，现有 `reasoning_capabilities_roundtrip_and_drop_unknown_tiers` 附近）

**Interfaces:**
- Consumes: 现有 `de_u64_lossy`、`de_optional_string`。
- Produces: `pub struct ModelLimits { pub max_images: Option<u32>, pub probed_at: u64, pub error: Option<String> }`；`ModelEntry.limits: Option<ModelLimits>`；`fn de_optional_limits<'de, D>(...) -> Result<Option<ModelLimits>, D::Error>`。

- [ ] **Step 1: 写失败的测试**

在 `models.rs` 的 `mod tests` 里加：

```rust
#[test]
fn limits_roundtrip_and_bad_values_read_as_unprobed() {
    // 正常值
    let raw = r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a","model":"m",
        "limits":{"max_images":10,"probed_at":42}}]}"#;
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    std::fs::write(&path, raw).unwrap();
    let catalog = load_catalog_from(&path);
    let limits = catalog.models[0].limits.as_ref().expect("limits must parse");
    assert_eq!(limits.max_images, Some(10));
    assert_eq!(limits.probed_at, 42);
    assert_eq!(limits.error, None);

    // 探测失败：max_images 无、error 有
    let raw = r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a","model":"m",
        "limits":{"probed_at":7,"error":"HTTP 401"}}]}"#;
    std::fs::write(&path, raw).unwrap();
    let limits = load_catalog_from(&path).models[0].limits.clone().unwrap();
    assert_eq!(limits.max_images, None);
    assert_eq!(limits.error.as_deref(), Some("HTTP 401"));
}

#[test]
fn limits_with_non_object_value_read_as_unprobed_not_dropped() {
    // 坏值不能让整条模型被跳过（对齐 reasoning_capabilities 的宽容语义）。
    let raw = r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a","model":"m",
        "limits":"nope"}]}"#;
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    std::fs::write(&path, raw).unwrap();
    let catalog = load_catalog_from(&path);
    assert_eq!(catalog.models.len(), 1, "model entry must survive a bad limits value");
    assert_eq!(catalog.models[0].limits, None);
}
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(limits_)'
```
Expected: 编译失败，`no field 'limits' on type 'ModelEntry'`。

- [ ] **Step 3: 实现**

在 `ModelEntry` 里加字段（放在 `context_length` 之后）：

```rust
    /// 单请求图片张数上限的探测结果；`None` = 从未探测（行为与探测上线前一致）。
    /// 坏值按「未探测」处理，不让整条被跳过（见 `de_optional_limits`）。
    #[serde(default, deserialize_with = "de_optional_limits")]
    pub limits: Option<ModelLimits>,
```

新增类型（放在 `ReasoningCapabilities` 之后）：

```rust
/// 单请求图片张数上限的探测结论。
///
/// 与 effort 能力不同，这是**模型**属性而非通道属性，故只存一份。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimits {
    /// 探测得出的上限；`None` = 本轮探测没得出结论（见 `error`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_images: Option<u32>,
    /// 探测完成时间（Unix 秒）。坏值读作 0。
    #[serde(default, deserialize_with = "de_u64_lossy")]
    pub probed_at: u64,
    /// 非空 = 该轮探测未能完成（鉴权/网络/无法归因），`max_images` 不可信。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub error: Option<String>,
}
```

新增 deserializer（放在 `de_optional_capabilities` 之后）：

```rust
/// 非对象 / `null` → `None`；对象 → `Some(ModelLimits)`。
fn de_optional_limits<'de, D>(deserializer: D) -> Result<Option<ModelLimits>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        Some(serde_json::Value::Object(_)) => serde_json::from_value(value.unwrap())
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Ok(None),
    }
}
```

**注意**：`ModelEntry` 没有 `impl Default`，全仓有 42 处 `ModelEntry { .. }` 字面构造。编译会逐处报缺字段。对**测试**与**生产**构造点统一补 `limits: None,`（`cargo nextest run --no-run -p yi-agent-runtime` 会把它们全列出来）：

```bash
cd yi-agent-rs && cargo nextest run --all-features --no-run -p yi-agent-runtime 2>&1 | grep -E "^error|-->" | head -60
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(limits_)'
```
Expected: PASS（2 tests）。

- [ ] **Step 5: 跑该 crate 全量测试，确认没有别的构造点漏改**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime
```
Expected: 全绿。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd .. && git add -A && git commit -m "feat(runtime): 模型条目新增单请求图片张数上限字段"
```

---

### Task 2: 图片计数探测（单次请求）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/probe.rs`（新增探测类型与单次探测函数）
- Test: `yi-agent-rs/crates/yi-agent-llm/src/probe.rs`（`mod tests`，现有 wiremock 测试之后）

**Interfaces:**
- Consumes: `ProbeChannel`、`probe_tools()`、`truncate()`。
- Produces:
  - `pub struct ImageCountProbeTarget<'a> { pub base_url: &'a str, pub api_key: &'a str, pub model: &'a str, pub channel: ProbeChannel }`
  - `pub enum ImageCountVerdict { Limit(u32), Accepted, Rejected, Fatal(String) }`
  - `pub async fn probe_image_count(target: &ImageCountProbeTarget<'_>, count: u32, timeout: Duration) -> ImageCountVerdict`
  - `pub fn parse_image_limit(body: &str) -> Option<u32>`

- [ ] **Step 1: 写失败的测试**

在 `probe.rs` 的 `mod tests` 里加：

```rust
#[test]
fn a_named_limit_is_read_from_the_body() {
    // 线上真实形态：too many images: maximum allowed for model X is 10, got 11
    let body = r#"{"error":{"message":"too many images: maximum allowed for model gemini-4-neon is 10, got 11","type":"upstream_error","code":"invalid_request_body"}}"#;
    assert_eq!(parse_image_limit(body), Some(10));
}

#[test]
fn a_body_without_a_number_yields_no_limit() {
    let body = r#"{"error":{"message":"too many images in request","type":"upstream_error","code":"invalid_request_body"}}"#;
    assert_eq!(parse_image_limit(body), None);
}

#[tokio::test]
async fn a_2xx_means_accepted_and_the_request_carries_n_images() {
    let server = MockServer::start().await;
    let body = "data: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("image_url"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    let v = probe_image_count(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-test",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        3,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(v, ImageCountVerdict::Accepted);
}

#[tokio::test]
async fn a_400_naming_the_limit_returns_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"error":{"message":"too many images: maximum allowed for model m is 2, got 3","type":"upstream_error","code":"invalid_request_body"}}"#,
        ))
        .mount(&server)
        .await;
    let v = probe_image_count(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-test",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        3,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(v, ImageCountVerdict::Limit(2));
}

#[tokio::test]
async fn a_400_without_a_number_is_rejected_not_fatal() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"error":{"message":"too many images in request","type":"upstream_error"}}"#,
        ))
        .mount(&server)
        .await;
    let v = probe_image_count(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-test",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        3,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(v, ImageCountVerdict::Rejected);
}

#[tokio::test]
async fn a_401_is_fatal() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string(r#"{"error":"bad key"}"#))
        .mount(&server)
        .await;
    let v = probe_image_count(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-bad",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        3,
        Duration::from_secs(5),
    )
    .await;
    assert!(matches!(v, ImageCountVerdict::Fatal(_)));
}
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(image_count) | test(named_limit) | test(without_a_number) | test(2xx_means_accepted) | test(401_is_fatal)'
```
Expected: 编译失败，`cannot find function 'probe_image_count'`。

- [ ] **Step 3: 实现**

在 `probe.rs` 里（`EffortProbeTarget` 之后）加：

```rust
/// 图片计数探测的目标。与 effort 探测分开：一次请求只问「这么多张行不行」。
pub struct ImageCountProbeTarget<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    pub channel: ProbeChannel,
}

/// 单次图片计数探测的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageCountVerdict {
    /// 网关点名了确切上限（从错误体读出）。
    Limit(u32),
    /// 该张数被接受。
    Accepted,
    /// 该张数被拒，但错误体没给数字。
    Rejected,
    /// 鉴权/网络/服务端错误：本轮探测应中止。
    Fatal(String),
}

/// 8×8 的极小 PNG（内联 base64）。只用于探测计数上限，模型不会真去读它。
/// 8×8 灰度 PNG（内联 base64，96 字符）。只用于探测计数上限，模型不会真去读它。
///
/// 已用 python3 + zlib 生成并校验：8×8、8bit、RGB、filter 0。换图时必须确认
/// 它仍能被上游解码，否则会得到与张数无关的 400。
const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAD0lEQVR42mNowAEYhpYEAILzYAEllbNjAAAAAElFTkSuQmCC";
```


```rust
/// 从错误体里读「maximum allowed ... is N」。读不出返回 `None`。
///
/// 线上形态：`too many images: maximum allowed for model gemini-4-neon is 10, got 11`。
/// 只认紧跟在 maximum allowed 之后的第一个十进制整数，避免把 `got 11` 误当上限。
pub fn parse_image_limit(body: &str) -> Option<u32> {
    let lower = body.to_ascii_lowercase();
    let marker = "maximum allowed";
    let start = lower.find(marker)? + marker.len();
    // 从 marker 之后找第一个数字串，但要排除 "got N" —— 故要求数字出现在
    // marker 与后续 "got" 之间。
    let rest = &lower[start..];
    let window = rest.split("got").next().unwrap_or(rest);
    let digits: String = window
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn image_part(channel: ProbeChannel, b64: &str) -> serde_json::Value {
    match channel {
        ProbeChannel::Chat => serde_json::json!({
            "type": "image_url",
            "image_url": { "url": format!("data:image/png;base64,{b64}") }
        }),
        ProbeChannel::Responses => serde_json::json!({
            "type": "input_image",
            "image_url": format!("data:image/png;base64,{b64}")
        }),
        ProbeChannel::Anthropic => serde_json::json!({
            "type": "image",
            "source": { "type": "base64", "media_type": "image/png", "data": b64 }
        }),
    }
}

/// 发一次「带 `count` 张图」的最小请求，只看状态码与错误体。
pub async fn probe_image_count(
    target: &ImageCountProbeTarget<'_>,
    count: u32,
    timeout: Duration,
) -> ImageCountVerdict {
    let client = match reqwest::Client::builder().timeout(timeout).build() {
        Ok(c) => c,
        Err(e) => return ImageCountVerdict::Fatal(format!("failed to build HTTP client: {e}")),
    };
    let base = target.base_url.trim_end_matches('/');

    let mut parts: Vec<serde_json::Value> = Vec::with_capacity(count as usize + 1);
    // 末位放一句文字：某些网关拒绝「纯图片、无文本」的消息形态。
    let placeholder_text = "count probe";
    match target.channel {
        ProbeChannel::Chat => {
            parts.push(serde_json::json!({"type":"text","text":placeholder_text}));
            for _ in 0..count {
                parts.push(image_part(target.channel, TINY_PNG_B64));
            }
        }
        ProbeChannel::Responses => {
            parts.push(serde_json::json!({"type":"input_text","text":placeholder_text}));
            for _ in 0..count {
                parts.push(image_part(target.channel, TINY_PNG_B64));
            }
        }
        ProbeChannel::Anthropic => {
            parts.push(serde_json::json!({"type":"text","text":placeholder_text}));
            for _ in 0..count {
                parts.push(image_part(target.channel, TINY_PNG_B64));
            }
        }
    }

    let noop_tool = match target.channel {
        ProbeChannel::Chat => serde_json::json!([{
            "type":"function",
            "function":{"name":"noop","description":"noop","parameters":{"type":"object","properties":{}}}
        }]),
        ProbeChannel::Responses => serde_json::json!([{
            "type":"function","name":"noop","description":"noop",
            "parameters":{"type":"object","properties":{}}
        }]),
        ProbeChannel::Anthropic => serde_json::json!([{
            "name":"noop","description":"noop","input_schema":{"type":"object","properties":{}}
        }]),
    };

    let (url, body) = match target.channel {
        ProbeChannel::Chat => (
            format!("{base}/chat/completions"),
            serde_json::json!({
                "model": target.model,
                "messages": [{"role":"user","content": parts}],
                "tools": noop_tool,
                "max_tokens": 1,
                "stream": false,
            }),
        ),
        ProbeChannel::Responses => (
            format!("{base}/responses"),
            serde_json::json!({
                "model": target.model,
                "input": [{"role":"user","content": parts}],
                "tools": noop_tool,
                "max_output_tokens": 1,
                "stream": false,
            }),
        ),
        ProbeChannel::Anthropic => (
            format!("{base}/v1/messages"),
            serde_json::json!({
                "model": target.model,
                "messages": [{"role":"user","content": parts}],
                "tools": noop_tool,
                "max_tokens": 1,
            }),
        ),
    };

    let mut builder = client
        .post(url)
        .header("content-type", "application/json")
        .json(&body);
    builder = match target.channel {
        ProbeChannel::Chat | ProbeChannel::Responses => {
            builder.header("Authorization", format!("Bearer {}", target.api_key))
        }
        ProbeChannel::Anthropic => builder
            .header("x-api-key", target.api_key)
            .header("anthropic-version", "2023-06-01"),
    };

    let resp = match builder.send().await {
        Ok(r) => r,
        Err(e) => return ImageCountVerdict::Fatal(format!("network error: {e}")),
    };
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        drop(resp);
        return ImageCountVerdict::Accepted;
    }
    let text = resp.text().await.unwrap_or_default();
    if status == 400 || status == 422 {
        if let Some(limit) = parse_image_limit(&text) {
            return ImageCountVerdict::Limit(limit);
        }
        return ImageCountVerdict::Rejected;
    }
    ImageCountVerdict::Fatal(format!("HTTP {status}: {}", truncate(&text, 160)))
}
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(image_count) | test(named_limit) | test(without_a_number) | test(2xx_means_accepted) | test(401_is_fatal)'
```
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd .. && git add -A && git commit -m "feat(llm): 新增单请求图片张数探测（单次请求）"
```

---

### Task 3: 图片计数探测的阶梯与二分

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/probe.rs`（新增收敛函数）
- Test: `yi-agent-rs/crates/yi-agent-llm/src/probe.rs`

**Interfaces:**
- Consumes: Task 2 的 `probe_image_count`、`ImageCountProbeTarget`、`ImageCountVerdict`。
- Produces:
  - `pub struct ImageLimitProbeOutcome { pub max_images: Option<u32>, pub error: Option<String> }`
  - `pub async fn probe_image_limit(target: &ImageCountProbeTarget<'_>, timeout: Duration) -> ImageLimitProbeOutcome`
  - 常量 `pub const IMAGE_PROBE_STEPS: [u32; 5] = [4, 8, 16, 32, 64];`

- [ ] **Step 1: 写失败的测试**

```rust
#[tokio::test]
async fn a_named_limit_on_the_first_step_stops_immediately() {
    // 4 张就点名上限 2：采信 2，且不再发更大张数的请求。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("data:image/png;base64"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"error":{"message":"too many images: maximum allowed for model m is 2, got 4"}}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    let out = probe_image_limit(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-test",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(out.max_images, Some(2));
    assert_eq!(out.error, None);
}

#[tokio::test]
async fn all_steps_accepted_caps_at_64() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
        .mount(&server)
        .await;
    let out = probe_image_limit(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-test",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(out.max_images, Some(64));
    assert_eq!(out.error, None);
}

#[tokio::test]
async fn a_fatal_stops_with_an_error_and_no_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string(r#"{"error":"bad key"}"#))
        .mount(&server)
        .await;
    let out = probe_image_limit(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-bad",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(out.max_images, None);
    assert!(out.error.is_some(), "a fatal probe must be recorded as an error");
}
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(named_limit_on_the_first_step) | test(all_steps_accepted) | test(a_fatal_stops)'
```
Expected: 编译失败，`cannot find function 'probe_image_limit'`。

- [ ] **Step 3: 实现**

```rust
/// 探测张数上限时依次尝试的张数（封顶 64）。
pub const IMAGE_PROBE_STEPS: [u32; 5] = [4, 8, 16, 32, 64];

/// 图片计数探测的最终结论。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageLimitProbeOutcome {
    /// 探测得出的上限；`None` = 没得出结论（见 `error`）。
    pub max_images: Option<u32>,
    /// 非空 = 本轮未能完成（鉴权/网络/无法归因）。
    pub error: Option<String>,
}

/// 阶梯探测 + 二分收敛「最后一个通过的值」。
///
/// 优先级：网关点名上限 > 二分 > 全通过封顶。
pub async fn probe_image_limit(
    target: &ImageCountProbeTarget<'_>,
    timeout: Duration,
) -> ImageLimitProbeOutcome {
    let mut last_ok: Option<u32> = None;
    let mut first_reject: Option<u32> = None;

    for count in IMAGE_PROBE_STEPS {
        match probe_image_count(target, count, timeout).await {
            ImageCountVerdict::Limit(n) => {
                return ImageLimitProbeOutcome {
                    max_images: Some(n),
                    error: None,
                };
            }
            ImageCountVerdict::Accepted => last_ok = Some(count),
            ImageCountVerdict::Rejected => {
                first_reject = Some(count);
                break;
            }
            ImageCountVerdict::Fatal(e) => {
                return ImageLimitProbeOutcome {
                    max_images: None,
                    error: Some(e),
                };
            }
        }
    }

    let Some(reject) = first_reject else {
        // 全部通过：记 64 这个「探测下界」。真实上限可能更高，但保守值是正确的
        // （少放图 ≠ 误拒），且不再往上加码浪费请求。
        return ImageLimitProbeOutcome {
            max_images: Some(*IMAGE_PROBE_STEPS.last().unwrap()),
            error: None,
        };
    };

    // 最小张数就被拒：继续往下 bisect（2、1），连 1 张都被拒才记无法归因。
    let mut low = last_ok.unwrap_or(0);
    let mut high = reject;
    if low == 0 {
        // 4 张就拒：试 1 张作基线。
        match probe_image_count(target, 1, timeout).await {
            ImageCountVerdict::Limit(n) => {
                return ImageLimitProbeOutcome { max_images: Some(n), error: None };
            }
            ImageCountVerdict::Accepted => low = 1,
            ImageCountVerdict::Rejected => {
                return ImageLimitProbeOutcome {
                    max_images: None,
                    error: Some("1 张图片的请求也被拒绝，无法归因".into()),
                };
            }
            ImageCountVerdict::Fatal(e) => {
                return ImageLimitProbeOutcome { max_images: None, error: Some(e) };
            }
        }
    }

    // 不变式：low 已知通过（≥1），high 已知被拒，收敛到最后一个通过值。
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        match probe_image_count(target, mid, timeout).await {
            ImageCountVerdict::Limit(n) => {
                return ImageLimitProbeOutcome { max_images: Some(n), error: None };
            }
            ImageCountVerdict::Accepted => low = mid,
            ImageCountVerdict::Rejected => high = mid,
            ImageCountVerdict::Fatal(e) => {
                return ImageLimitProbeOutcome { max_images: None, error: Some(e) };
            }
        }
    }

    ImageLimitProbeOutcome {
        max_images: Some(low),
        error: None,
    }
}
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(named_limit_on_the_first_step) | test(all_steps_accepted) | test(a_fatal_stops)'
```
Expected: PASS。

- [ ] **Step 5: 补一条二分用例**

```rust
#[tokio::test]
async fn a_reject_without_a_number_bisects_to_the_last_accepted() {
    // 约定：≤3 张通过，≥4 张被拒且不给数字 → 收敛到 3，且请求次数有界。
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let server = MockServer::start().await;
    let counter = hits.clone();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(move |req: &wiremock::Request| {
            counter.fetch_add(1, Ordering::SeqCst);
            let body = String::from_utf8_lossy(&req.body);
            let n = body.matches("data:image/png;base64").count();
            if n <= 3 {
                ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n")
            } else {
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"error":{"message":"too many images in request"}}"#)
            }
        })
        .mount(&server)
        .await;
    let out = probe_image_limit(
        &ImageCountProbeTarget {
            base_url: &server.uri(),
            api_key: "sk-test",
            model: "m",
            channel: ProbeChannel::Chat,
        },
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(out.max_images, Some(3));
    assert!(
        hits.load(Ordering::SeqCst) <= 10,
        "bisecting must stay bounded, got {} requests",
        hits.load(Ordering::SeqCst)
    );
}
```

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(bisects_to_the_last_accepted)'
```
Expected: PASS。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd .. && git add -A && git commit -m "feat(llm): 图片张数上限的阶梯探测与二分收敛"
```

---

### Task 4: 编排与写回

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/reasoning_probe.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs:90-112`（`apply_probe_result`）、`:184-200`（`entry_view`）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs`（`mod tests`）

**Interfaces:**
- Consumes: Task 3 的 `probe_image_limit`、`ImageCountProbeTarget`、`ImageLimitProbeOutcome`。
- Produces: `ProbeOutcome.limits: Option<ModelLimits>`；`entry_view` 输出新增 `"limits"` 键。

- [ ] **Step 1: 写失败的测试**

在 `model_rpc.rs` 的 `mod tests` 里加：

```rust
#[test]
fn apply_probe_result_writes_limits() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    call(&path, "model/upsert", entry_json("A"));
    let entry = load_catalog_from(&path).models[0].clone();
    let fingerprint = entry_fingerprint(&entry);
    let applied = apply_probe_result(
        &path,
        "A",
        &fingerprint,
        yi_agent_runtime::reasoning_probe::ProbeOutcome {
            channel: "chat".into(),
            capability: yi_agent_runtime::models::ChannelCapability {
                supported: Vec::new(),
                probed_at: 0,
                error: None,
            },
            limits: Some(yi_agent_runtime::models::ModelLimits {
                max_images: Some(10),
                probed_at: 42,
                error: None,
            }),
        },
    );
    assert!(applied);
    let landed = load_catalog_from(&path).models[0].limits.clone().unwrap();
    assert_eq!(landed.max_images, Some(10));
}

#[test]
fn entry_view_exposes_limits() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    call(&path, "model/upsert", entry_json("A"));
    let entry = load_catalog_from(&path).models[0].clone();
    let view = entry_view(&entry);
    assert!(view.get("limits").is_some(), "the wire view must carry limits");
}
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(apply_probe_result_writes_limits) | test(entry_view_exposes_limits)'
```
Expected: 编译失败，`ProbeOutcome` 无 `limits` 字段。

- [ ] **Step 3: 实现**

`reasoning_probe.rs`：`ProbeOutcome` 加字段，`probe_entry` 里跑完 effort 后跑图片计数：

```rust
#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    /// `"chat"` / `"responses"` / `"anthropic"`。
    pub channel: String,
    pub capability: ChannelCapability,
    /// 图片张数上限的探测结论；`None` = 本轮没跑（如通道判定失败）。
    pub limits: Option<crate::models::ModelLimits>,
}
```

`probe_entry` 在两个返回分支里都要填 `limits`（成功那条跑探测，失败那条填 `None`）。成功分支在 effort 探测结论确定后：

```rust
    // effort 结论已定，再探图片张数上限。两者互相独立：effort 探测失败
    // 不影响张数探测，反之亦然。
    let limits = {
        let target = yi_agent_llm::probe::ImageCountProbeTarget {
            base_url: api_url,
            api_key,
            model,
            channel,
        };
        let outcome =
            yi_agent_llm::probe::probe_image_limit(&target, PROBE_REQUEST_TIMEOUT).await;
        Some(crate::models::ModelLimits {
            max_images: outcome.max_images,
            probed_at: now_secs(),
            error: outcome.error,
        })
    };
```

> 注意：`probe_image_limit` 用的是 `PROBE_REQUEST_TIMEOUT`（单请求 10s），整轮最坏 6~10 次请求。现有 `spawn_probe` 的注释说「一轮最长 30s」需要同步改为「effort 与图片计数各自记账」。在 `probe_entry` 内对图片计数部分加一个总预算检查：累计耗时超过 `PROBE_TOTAL_BUDGET` 就提前返回当前 `last_ok`（或 `error: Some("探测预算耗尽")`）。

**必须先处理的交接坑（Task 1 评审发现）**：`model_rpc.rs::upsert` 用整体替换
（`catalog.models[i] = entry`）写入条目，且对 `reasoning_capabilities` 已有「连接字段
未变则保留」的规则。`limits` 目前在那里被写死成 `None`——一旦本任务开始持久化探测
结果，用户每次在设置里「编辑模型」或 `model/importEnv` 都会**静默清掉**已探测的上限。

本任务必须同步给 `upsert` 加上同样的保留规则（与 `reasoning_capabilities` 并列）：

```rust
        let limits = match existing {
            Some(i) => {
                let old = &catalog.models[i];
                let changed = old.provider != provider
                    || old.api_url != api_url
                    || old.model != model
                    || old.api_style != api_style;
                if changed { None } else { old.limits.clone() }
            }
            None => None,
        };
```

并把构造点里的 `limits: None,` 改成 `limits,`。同时检查 `onboarding.rs` 与
`tui/app.rs` 里同类「整体替换/新建」构造点：新建（原本不存在该条目）用 `None` 是对的，
**替换已有条目**的必须继承旧值。`import_env` 若也是替换语义，一并处理。

`model_rpc.rs::apply_probe_result`：在同一闭包里写 `limits`：

```rust
        let entry = catalog.models.iter_mut().find(|m| m.name == name)?;
        if entry_fingerprint(entry) != fingerprint {
            return None;
        }
        if let Some(limits) = outcome.limits {
            entry.limits = Some(limits);
        }
        // 未知通道名：宁可丢弃，也不把数据写到错误的槽位。
        let slot = entry
            .reasoning_capabilities
            .get_or_insert_with(Default::default)
            .channel_mut(&outcome.channel)?;
```

`entry_view` 加一行：

```rust
        "limits": entry.limits,
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(apply_probe_result_writes_limits) | test(entry_view_exposes_limits)'
```
Expected: PASS。

- [ ] **Step 5: 跑两个 crate 的全量测试**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime && cargo nextest run --all-features -p yi-agent-app-server
```
Expected: 全绿（尤其现有 `ProbeOutcome` 构造点需要补 `limits: None`）。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd .. && git add -A && git commit -m "feat: 图片张数探测接入能力探测链路并写回清单"
```

---

### Task 5: 广播与桌面端类型

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:486`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model.rs:196-210`
- Modify: `desktop/src/lib/models.ts`（`ModelEntryView`）

**Interfaces:**
- Consumes: Task 4 的 `entry.limits`。
- Produces: `Notification::ModelCapabilitiesChanged { name, reasoning_capabilities, limits }`；TS 侧 `ModelEntryView.limits?: ModelLimits | null`。

- [ ] **Step 1: 写失败的测试**

在 `protocol.rs` 现有 `model_capabilities_changed_notification_carries_method_and_payload` 测试旁加（注意现有测试用 `NotificationEnvelope::new(&n)` 包裹，`to_value` 也要包）：

```rust
#[test]
fn capabilities_changed_carries_limits() {
    let n = Notification::ModelCapabilitiesChanged {
        name: "A".into(),
        reasoning_capabilities: None,
        limits: Some(serde_json::json!({"max_images": 10, "probed_at": 42})),
    };
    let value = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
    assert_eq!(
        value["params"]["limits"]["max_images"],
        serde_json::json!(10)
    );
}
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(capabilities_changed_carries_limits)'
```
Expected: 编译失败，`missing field 'limits'`。

- [ ] **Step 3: 实现**

`protocol.rs` 的变体加字段：

```rust
    ModelCapabilitiesChanged {
        name: String,
        reasoning_capabilities: Option<yi_agent_runtime::models::ReasoningCapabilities>,
        /// 图片张数上限的探测结论；`None` = 尚未探测。
        limits: Option<yi_agent_runtime::models::ModelLimits>,
    },
```

`rpc/model.rs::spawn_probe` 里构造处补：

```rust
            &crate::protocol::Notification::ModelCapabilitiesChanged {
                name,
                reasoning_capabilities: caps,
                limits,
            },
```

其中 `limits` 与 `caps` 一样从重读的清单里取：

```rust
        let entry = yi_agent_runtime::models::load_catalog_from(&path)
            .models
            .into_iter()
            .find(|m| m.name == name);
        let caps = entry.as_ref().and_then(|m| m.reasoning_capabilities.clone());
        let limits = entry.and_then(|m| m.limits);
```

`desktop/src/lib/models.ts` 的 `ModelEntryView` 加：

```ts
  /**
   * 该条目单请求图片张数上限的**实测**结论（宿主后台探测写入）。
   *
   * **缺省/null = 尚未探测**，此时不做张数裁剪；`max_images` 为 null 表示探测
   * 失败（`error` 里有原因），同样不裁剪——绝不把「探测失败」当成「0 张」。
   */
  limits?: ModelLimits | null;
```

并在 `ChannelCapability` 之后加：

```ts
/** 单请求图片张数上限的探测结论。 */
export type ModelLimits = {
  /** 上限；null = 本轮探测没得出结论。 */
  max_images?: number | null;
  /** epoch 秒。0 = 老数据/坏数据，只用于展示。 */
  probed_at: number;
  /** 非空 = 本轮探测未能完成（鉴权失败、超时、无法归因）。 */
  error?: string | null;
};
```

- [ ] **Step 4: 跑测试与绑定门禁**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(capabilities_changed_carries_limits)' && just bindings-check
```
Expected: PASS；`bindings-check` 若因自动生成的 `Notification.ts` 变化而报 diff，执行 `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server export_bindings` 重新生成后一并提交。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd .. && git add -A && git commit -m "feat(app-server): 能力变更广播携带图片张数上限"
```

---

### Task 6: 投影按张数裁剪

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs`
- Test: 同文件 `mod tests`

**Interfaces:**
- Consumes: 现有 `collect_images`、`placeholder_at`、`placeholder`、`image_path_at`。
- Produces: `ProjectionLimits.max_images: Option<usize>`；`ProjectionStep::Trimmed`。

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn a_count_limit_placeholds_the_oldest_images() {
    // 4 张不同 path，上限 3 → 最旧那张变占位，后 3 张原样。
    let messages = vec![Message::user("look"), {
        let mut m = Message::user("imgs");
        m.content = vec![
            image("a.png", 100),
            image("b.png", 100),
            image("c.png", 100),
            image("d.png", 100),
        ];
        m
    }];
    let limits = ProjectionLimits {
        soft_limit: usize::MAX,
        hard_limit: usize::MAX,
        keep_full_images: 0,
        max_images: Some(3),
    };
    let projection = project_with(&messages, &limits, None);
    assert_eq!(projection.step, ProjectionStep::Trimmed);
    assert_eq!(projection.placeheld, 1);
    let text = serde_json::to_string(&projection.messages).unwrap();
    assert!(text.contains("[图片已省略: a.png]"), "the oldest image must be placeheld");
    assert!(text.contains("d.png"), "the newest image must survive");
}

#[test]
fn no_count_limit_is_byte_identical_to_before() {
    let messages = vec![{
        let mut m = Message::user("imgs");
        m.content = vec![image("a.png", 100), image("b.png", 100)];
        m
    }];
    let limits = ProjectionLimits {
        soft_limit: usize::MAX,
        hard_limit: usize::MAX,
        keep_full_images: 0,
        max_images: None,
    };
    let projection = project_with(&messages, &limits, None);
    assert_eq!(projection.step, ProjectionStep::AsIs);
    assert_eq!(projection.messages, messages);
}
```

> 现有测试里的 `ProjectionLimits { .. }` 字面构造有 10 处，新增字段后全部需要补 `max_images: None,`。用 `cargo nextest run --no-run -p yi-agent-core` 列出全部报错点。

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(count_limit_placeholds) | test(no_count_limit_is_byte_identical)'
```
Expected: 编译失败，`no field 'max_images'`。

- [ ] **Step 3: 实现**

`ProjectionLimits` 加字段（`Default` 里 `max_images: None`）：

```rust
    /// 单请求图片张数上限；`None` = 不限（未探测）。超过它时按「最新优先」
    /// 把更旧的图换成占位文字。
    pub max_images: Option<usize>,
```

`ProjectionStep` 加变体：

```rust
    /// 因张数超限而裁剪（执行于字节阶梯之前）。
    Trimmed,
```

`project_with` 开头（`let mut projected = messages.to_vec();` 之后、字节去重之前）插入张数裁剪：

```rust
    let mut placeheld = 0usize;
    let mut freed = 0usize;
    let mut step = ProjectionStep::AsIs;

    // 张数上限是硬协议约束，先于字节阶梯执行。
    //
    // 保留规则（从**最新**往旧数，名额用满即止）：
    // - 有 path 的图按 path 计名额：同一张图的多个副本只占一个（更旧的副本
    //   是重复信息，与字节阶梯的去重口径一致）；
    // - 无 path 的图**每张各占一个名额**：它们无法按需重取，不能互相顶替。
    //
    // 名额用满后，其余图一律换成占位。这**不违反**「无 path 的图永不替换」
    // 那条字节阶梯的不变式：那条约束的是「为了省字节而丢掉不可重取的信息」；
    // 张数上限是硬约束，超了请求根本发不出去，保留占位至少能让模型知道
    // 「这里原本有图」。
    if let Some(max_images) = limits.max_images {
        let occurrences = collect_images(&projected);
        let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut slots = 0usize;
        let mut keep: std::collections::HashSet<(usize, usize, Option<usize>)> =
            std::collections::HashSet::new();
        for occurrence in occurrences.iter().rev() {
            let key = (occurrence.message, occurrence.block, occurrence.inner);
            let path = image_path_at(&projected, occurrence);
            let identity = path
                .clone()
                .unwrap_or_else(|| format!("unpath:{}:{:?}", occurrence.message, key));
            let fresh_slot = if path.is_some() {
                // 有 path：同一 path 不重复占名额。
                used.insert(identity)
            } else {
                // 无 path：每张各占一个名额。
                true
            };
            if fresh_slot && slots < max_images {
                slots += 1;
                keep.insert(key);
            }
        }
        for occurrence in collect_images(&projected) {
            let key = (occurrence.message, occurrence.block, occurrence.inner);
            if keep.contains(&key) {
                continue;
            }
            let label = image_path_at(&projected, &occurrence)
                .map(|p| placeholder(&p))
                .unwrap_or_else(|| "[图片已省略]".to_string());
            if let Some(bytes) = placeholder_at(&mut projected, &occurrence, &label) {
                freed += bytes;
                placeheld += 1;
                step = ProjectionStep::Trimmed;
            }
        }
    }
```

并把后面原有的 `let mut placeheld = 0usize; let mut freed = 0usize; let mut step = ...` 改成复用上面已初始化的变量（删掉重复声明，后续赋值保持不变）。

> `ImageOccurrence` 是 `Copy` 且字段可见（同模块私有），`(message, block, inner)` 足以唯一确定一处图片位置。`placeholder_at` 的第三个参数是**替换文本本身**，已有 `placeholder(path)` 负责拼 `[图片已省略: path]`；无 path 时用固定文案。

- [ ] **Step 4: 跑测试确认通过**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(count_limit_placeholds) | test(no_count_limit_is_byte_identical)'
```
Expected: PASS。

- [ ] **Step 5: 跑整个 image_projection 测试模块**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(image_projection)'
```
Expected: 全绿（含原有 10 条投影用例）。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd .. && git add -A && git commit -m "feat(core): 请求体投影支持按图片张数上限裁剪"
```

---

### Task 7: 配置链贯通

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`（`RuntimeConfig` 字段 + `Default`/构造点）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`（`resolve_effective`）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs:456-490`（`build_agent_config`）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`（`AgentConfig` 字段 + 调用点）
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`（现有 `build_agent_config_maps_all_fields` 旁）、`yi-agent-rs/crates/yi-agent-runtime/src/models.rs`

**Interfaces:**
- Consumes: Task 1 的 `ModelEntry.limits`、Task 6 的 `ProjectionLimits.max_images`。
- Produces: `RuntimeConfig.model_max_images: Option<u32>`；`AgentConfig.request_max_images: Option<u32>`。

- [ ] **Step 1: 写失败的测试**

`models.rs` 的 `mod tests` 加（用同文件已有的 `cfg()` 与 `entry()` 辅助函数，**不要**写 `RuntimeConfig::default()`——`RuntimeConfig` 没有实现 `Default`）：

```rust
#[test]
fn resolve_effective_carries_the_image_limit() {
    let catalog = ModelCatalog {
        models: vec![ModelEntry {
            limits: Some(ModelLimits {
                max_images: Some(10),
                probed_at: 1,
                error: None,
            }),
            ..entry("a")
        }],
        default_model: Some("a".into()),
        subagent_model: None,
    };
    let resolved = resolve_effective(&cfg(), &catalog, None);
    assert_eq!(resolved.model_max_images, Some(10));
}
```

`bootstrap.rs` 的 `mod tests` 加（用同文件已有的 `sample_config()`）：

```rust
#[test]
fn build_agent_config_carries_the_image_limit() {
    let mut cfg = sample_config();
    cfg.model_max_images = Some(7);
    let ac = build_agent_config(&cfg, None);
    assert_eq!(ac.request_max_images, Some(7));
}
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(resolve_effective_carries_the_image_limit) | test(build_agent_config_carries_the_image_limit)'
```
Expected: 编译失败，`no field 'model_max_images'`。

- [ ] **Step 3: 实现**

`RuntimeConfig` 加字段（放在 `model_context_length` 之后）：

```rust
    /// 单请求图片张数上限（来自条目探测）；`None` = 未探测，不做张数裁剪。
    pub model_max_images: Option<u32>,
```

`RuntimeConfig::default()` 与其它构造点补 `model_max_images: None`（`load()` 里保持 `None` 默认；只有 `resolve_effective` 会填它）。

`resolve_effective` 里（`context_length` 处理之后）：

```rust
            if let Some(limit) = entry.limits.as_ref().and_then(|l| l.max_images) {
                out.model_max_images = Some(limit);
            }
```

`build_agent_config` 里：

```rust
        request_max_images: cfg.model_max_images.map(|n| n as usize),
```

`AgentConfig` 加字段（放在 `request_keep_full_images` 之后）：

```rust
    /// 单请求图片张数上限；`None` = 不限（未探测）。见 `image_projection`。
    pub request_max_images: Option<usize>,
```

`AgentConfig::default()` 补 `request_max_images: None`。

`agent.rs` 的投影调用点：

```rust
                &crate::image_projection::ProjectionLimits {
                    soft_limit: effective.request_body_soft_limit,
                    hard_limit: effective.request_body_hard_limit,
                    keep_full_images: effective.request_keep_full_images,
                    max_images: effective.request_max_images,
                },
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(resolve_effective_carries_the_image_limit) | test(build_agent_config_carries_the_image_limit)'
```
Expected: PASS。

- [ ] **Step 5: 跑相关 crate 全量**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime && cargo nextest run --all-features -p yi-agent-core
```
Expected: 全绿。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd .. && git add -A && git commit -m "feat: 图片张数上限经配置链注入请求投影"
```

---

### Task 8: 端到端回归与文档

**Files:**
- Modify: `docs/project-management/yi-agent-llm.md`、`yi-agent-core.md`、`yi-agent-runtime.md`、`yi-agent-app-server.md`、`docs/project-management/README.md`
- Test: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`（现有 `RequestTooLarge` 测试旁）

**Interfaces:**
- Consumes: Task 1-7 的全部产出。

- [ ] **Step 1: 写一条端到端行为测试**

`agent.rs` 已有 `ScriptedProvider` + `provider.recorded_requests()`（见同文件 `oversized_body_is_refused_locally_instead_of_hitting_the_gateway` 与 `session_history_is_not_mutated_by_projection`），直接复用这套 harness，**不要**新造：

```rust
/// 请求体必须遵守图片张数上限：超出的旧图变占位，且会话历史逐字不变。
#[tokio::test]
async fn the_request_body_respects_the_image_limit() {
    let provider = Arc::new(ScriptedProvider::new(vec![]));
    let config = AgentConfig {
        // 字节闸放到很宽，确保这条用例只测张数维度。
        request_body_soft_limit: usize::MAX,
        request_body_hard_limit: usize::MAX,
        request_keep_full_images: 0,
        request_max_images: Some(3),
        ..Default::default()
    };
    let mut session = Session::new();
    session.replace_messages(vec![{
        let mut m = Message::user("imgs");
        m.content = vec![
            image_block("a.png"),
            image_block("b.png"),
            image_block("c.png"),
            image_block("d.png"),
        ];
        m
    }]);
    let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
        .with_session(session);

    let _ = collect_events_async(agent.run("continue".into()).await.unwrap()).await;

    // 捕获实际发出的请求：图片块数量必须 ≤ 3，且最旧的 a.png 已变占位文字。
    let requests = provider.recorded_requests();
    let sent = requests.last().expect("a request must be sent");
    let images = count_images(&sent.messages);
    assert!(images <= 3, "sent request carried {images} images, cap is 3");
    let text = serde_json::to_string(&sent.messages).unwrap();
    assert!(text.contains("[图片已省略: a.png]"), "the oldest image must be placeheld");
    assert!(text.contains("d.png"), "the newest image must survive");
}
```

同文件测试模块内补两个小辅助函数（若已有同名则复用，不要重复定义）：

```rust
fn image_block(path: &str) -> ContentBlock {
    ContentBlock::Image {
        source: crate::message::ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "A".repeat(64),
        },
        detail: Default::default(),
        path: Some(path.to_string()),
    }
}

fn count_images(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| {
            m.content
                .iter()
                .map(|b| match b {
                    ContentBlock::Image { .. } => 1,
                    ContentBlock::ToolResult { content, .. } => {
                        content.iter().filter(|c| matches!(c, ContentBlock::Image { .. })).count()
                    }
                    _ => 0,
                })
                .sum::<usize>()
        })
        .sum()
}
```

- [ ] **Step 2: 跑测试**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(the_request_body_respects_the_image_limit)'
```
Expected: PASS。

- [ ] **Step 3: 更新项目进度文档**

在四个模块文件里各加一条 feature 行，带可验证判据（代码位置或命令），并在 `docs/project-management/README.md` 同步「完成 / 总计」计数。

- [ ] **Step 4: 跑全量门禁**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: 23 道门禁全绿。

- [ ] **Step 5: 提交**

```bash
cd .. && git add -A && git commit -m "test+docs: 图片张数上限的端到端回归与进度登记"
```

---

## Self-Review

**1. Spec coverage**

| Spec 章节 | 对应任务 |
|---|---|
| 1. 条目字段 `ModelLimits` | Task 1 |
| 2. 探测（含采信原话、二分、封顶 64、Fatal 记 error、<4 张也往下探） | Task 2、Task 3 |
| 3. 编排与写回（`ProbeOutcome.limits`、`apply_probe_result`、预算法账） | Task 4 |
| 3. 广播载荷扩展 | Task 5 |
| 4. 注入链（`resolve_effective` → `RuntimeConfig` → `build_agent_config`） | Task 7 |
| 5. 投影裁剪（`Trimmed`、最新优先、字节阶梯之前、只改副本） | Task 6 |
| 验收 1-4（探测各类结论） | Task 2、Task 3 |
| 验收 5（指纹作废） | Task 4（沿用现有 `apply_probe_result` 测试，补一条 `limits` 路径） |
| 验收 6-8（投影） | Task 6 |
| 验收 9（配置链） | Task 7 |
| 验收 10-11（CI、进度文档） | Task 8 |
| 风险：跨端类型同步 | Task 5 |

**2. Placeholder scan**：无占位。`TINY_PNG_B64` 已是实测可用的真实 8×8 PNG base64；Task 8 的端到端用例已改成可编译的具体代码，复用同文件已有的 `ScriptedProvider` / `recorded_requests()`。

**3. Type consistency**：`ModelLimits`（Task 1）在 Task 4/5/7 使用一致；`ImageCountVerdict` / `ImageLimitProbeOutcome` / `probe_image_count` / `probe_image_limit`（Task 2、3）在 Task 4 使用一致；`ProjectionStep::Trimmed`（Task 6）与 `request_max_images`（Task 7）命名前后一致。
