//! ChatGPT 订阅（Codex 后端）的请求体白名单与工具 `call_id` 归一化。
//!
//! 订阅后端只接受一小撮字段，且会对超长 `call_id` 直接 400。这里把
//! [`ProviderRequest`] 收敛成 [`ChatgptResponsesRequest`]：复用
//! [`crate::openai::responses::types::responses_request_from`] 已验证的无状态
//! `input` / `tools` 转换，再套上白名单（`store: false`、`stream: true`、
//! `include: ["reasoning.encrypted_content"]`），并把 `input` 里成对的
//! `function_call` / `function_call_output` 的 `call_id` 一起归一化。

use serde::Serialize;
use serde_json::Value;
use yi_agent_core::ProviderRequest;

use crate::openai::responses::types::{Reasoning, responses_request_from};

/// 订阅后端接受的 `call_id` 长度上限；超长直接 400。
const MAX_CALL_ID_LEN: usize = 64;
/// 归一化结果的十六进制长度：`call_` + 40 = 45 字符，安全落在 64 以内。
const NORMALIZED_HEX_LEN: usize = 40;

/// 128-bit FNV-1a 的偏移基数与前缀素数（纯标准库、跨进程完全确定）。
const FNV128_OFFSET_FORWARD: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
/// 反向车道用另一个偏移基数，避免正反读同一串时撞出相同结果。
const FNV128_OFFSET_BACKWARD: u128 = 0x9e37_79b9_7f4a_7c15_9e37_79b9_7f4a_7c15;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// 一次 ChatGPT 订阅（Codex 后端）推理请求体的白名单视图。
///
/// 字段集合就是白名单本身：`max_output_tokens` / `temperature` / `top_p` /
/// `metadata` / `truncation` / `user` / `previous_response_id` / `background` /
/// `conversation` / `max_tool_calls` / `moderation` / `prompt` /
/// `prompt_cache_retention` / `safety_identifier` / `top_logprobs` 在这里没有
/// 立锥之地，因此不可能被误序列化出去。`store: false`、`stream: true`、
/// `include: ["reasoning.encrypted_content"]` 是无条件强制的三件套。
#[derive(Serialize)]
pub struct ChatgptResponsesRequest {
    pub model: String,
    /// 永远是字符串（`system` 缺席时为空串），绝不降级成 `role: "system"` item。
    pub instructions: String,
    pub input: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    pub store: bool,
    pub stream: bool,
    pub include: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
}

/// 把 [`ProviderRequest`] 收敛成订阅后端能接受的请求体。
///
/// `input` / `tools` 直接复用 [`responses_request_from`]（已验证的无状态重放：
/// 连续工具图片拆分、加密推理回放、`type: "message"`），额外做两件事：
/// 归一化 `function_call` / `function_call_output` 的 `call_id`（两侧同映射，
/// 保证仍然配对），以及套上白名单字段。
///
/// 推理档位：`params.reasoning_effort` 优先，其次 `default_effort`；`ultra` 降级
/// 成 `max`；`disable_thinking == Some(true)` 时完全不发 `reasoning` 块。
pub fn chatgpt_responses_request_from(
    req: ProviderRequest,
    default_effort: Option<&str>,
    prompt_cache_key: Option<String>,
) -> ChatgptResponsesRequest {
    // `disable_thinking` 优先于任何 effort：关思考时不得再带 reasoning 块。
    let requested_effort = match req.params.disable_thinking {
        Some(true) => None,
        _ => req
            .params
            .reasoning_effort
            .clone()
            .or_else(|| default_effort.map(str::to_owned)),
    };
    let base = responses_request_from(req);
    // 复用 base 的 summary 取值（当前固定 "auto"），将来若 types.rs 改口径也不会脱节。
    let summary = base
        .reasoning
        .as_ref()
        .map(|r| r.summary.clone())
        .unwrap_or_else(|| "auto".to_owned());
    let reasoning = requested_effort.map(|effort| Reasoning {
        effort: downgrade_effort(&effort),
        summary,
    });
    let mut input = base.input;
    normalize_input_call_ids(&mut input);
    ChatgptResponsesRequest {
        model: base.model,
        instructions: base.instructions.unwrap_or_default(),
        input,
        tools: base.tools,
        reasoning,
        store: false,
        stream: true,
        include: vec!["reasoning.encrypted_content".to_owned()],
        prompt_cache_key,
    }
}

/// 归一化超长的工具 `call_id`（`<= 64` 字符原样返回）。
///
/// 订阅后端拒绝超长 `call_id`。用两条 128-bit FNV-1a 车道（正向 + 反向，偏移
/// 基数不同）拼出确定性摘要，取前 40 个小写十六进制字符，输出 `call_<hex>`
/// （45 字符）。同一输入在任何进程/任何一次运行里都得到同一结果（不使用
/// `DefaultHasher` 之类的随机种子），因此 `function_call` 与其配对的
/// `function_call_output` 归一化后仍然相等。
pub fn normalize_call_id(id: &str) -> String {
    if id.len() <= MAX_CALL_ID_LEN {
        return id.to_owned();
    }
    let forward = fnv1a_128(id.bytes(), FNV128_OFFSET_FORWARD);
    let backward = fnv1a_128(id.bytes().rev(), FNV128_OFFSET_BACKWARD);
    let mut hex = format!("{forward:032x}{backward:032x}");
    hex.truncate(NORMALIZED_HEX_LEN);
    format!("call_{hex}")
}

/// 128-bit FNV-1a：`h = (h ^ byte) * prime`，纯标准库、确定性。
fn fnv1a_128(bytes: impl Iterator<Item = u8>, offset: u128) -> u128 {
    let mut h = offset;
    for b in bytes {
        h ^= u128::from(b);
        h = h.wrapping_mul(FNV128_PRIME);
    }
    h
}

/// `ultra` 是 Codex CLI 内部的最高档别名，订阅后端只认 `max`；其余档位统一小写。
fn downgrade_effort(effort: &str) -> String {
    let trimmed = effort.trim();
    if trimmed.eq_ignore_ascii_case("ultra") {
        "max".to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// 对 `input` 里所有 `function_call` / `function_call_output` 的 `call_id` 应用
/// [`normalize_call_id`]（短 id 不变，因此只在超长时才真正改写）。
fn normalize_input_call_ids(input: &mut [Value]) {
    for item in input.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let is_call = matches!(
            obj.get("type").and_then(Value::as_str),
            Some("function_call") | Some("function_call_output")
        );
        if !is_call {
            continue;
        }
        if let Some(Value::String(id)) = obj.get_mut("call_id") {
            let normalized = normalize_call_id(id.as_str());
            *id = normalized;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_core::{ContentBlock, GenParams, Message};

    fn base_request() -> ProviderRequest {
        ProviderRequest {
            model: "gpt-5.3-codex".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        }
    }

    #[test]
    fn chatgpt_request_enforces_allowlist_and_omits_rejected_fields() {
        let req = ProviderRequest {
            params: GenParams {
                max_tokens: Some(4096),
                temperature: Some(0.7),
                top_p: Some(0.9),
                reasoning_effort: Some("high".into()),
                ..Default::default()
            },
            ..base_request()
        };
        let wire = chatgpt_responses_request_from(req, None, Some("sess_1".into()));
        let v = serde_json::to_value(&wire).unwrap();
        let obj = v.as_object().unwrap();

        assert_eq!(obj.get("store"), Some(&serde_json::json!(false)));
        assert_eq!(obj.get("stream"), Some(&serde_json::json!(true)));
        assert_eq!(obj.get("instructions"), Some(&serde_json::json!("")));
        assert_eq!(
            obj.get("include"),
            Some(&serde_json::json!(["reasoning.encrypted_content"]))
        );
        assert_eq!(
            obj.get("prompt_cache_key"),
            Some(&serde_json::json!("sess_1"))
        );
        assert_eq!(
            obj.get("reasoning"),
            Some(&serde_json::json!({"effort": "high", "summary": "auto"}))
        );
        for forbidden in [
            "max_output_tokens",
            "temperature",
            "top_p",
            "metadata",
            "truncation",
            "user",
            "previous_response_id",
            "background",
            "conversation",
            "max_tool_calls",
            "moderation",
            "prompt",
            "prompt_cache_retention",
            "safety_identifier",
            "top_logprobs",
        ] {
            assert!(
                !obj.contains_key(forbidden),
                "forbidden key present: {forbidden}"
            );
        }
    }

    #[test]
    fn normalize_call_id_keeps_short_and_hashes_long_deterministically() {
        assert_eq!(normalize_call_id("call_abc123"), "call_abc123");
        let long = "call_".to_string() + &"x".repeat(80);
        let n1 = normalize_call_id(&long);
        let n2 = normalize_call_id(&long);
        assert_eq!(n1, n2);
        assert!(n1.len() <= 64);
        assert!(n1.starts_with("call_"));
    }

    #[test]
    fn tools_allowlist_drops_none_of_the_base_fields_it_should() {
        let req = ProviderRequest {
            tools: vec![yi_agent_core::ToolSchema {
                name: "bash".into(),
                description: "run a command".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            ..base_request()
        };
        let wire = chatgpt_responses_request_from(req, None, None);
        let v = serde_json::to_value(&wire).unwrap();
        assert_eq!(v["tools"][0]["type"], "function");
        assert_eq!(v["tools"][0]["name"], "bash");
        // prompt_cache_key absent when None.
        assert!(v.get("prompt_cache_key").is_none());
    }

    #[test]
    fn system_prompt_becomes_instructions_and_never_a_system_item() {
        let req = ProviderRequest {
            system: Some("be terse".into()),
            messages: vec![
                Message::user("hi"),
                Message::assistant(vec![ContentBlock::Text("hello".into())]),
            ],
            ..base_request()
        };
        let wire = chatgpt_responses_request_from(req, None, None);
        let v = serde_json::to_value(&wire).unwrap();
        assert_eq!(v["instructions"], "be terse");
        let input = v["input"].as_array().unwrap();
        assert!(
            !input.iter().any(|i| i["role"] == "system"),
            "no system item may appear in input: {input:?}"
        );
    }

    #[test]
    fn reasoning_effort_prefers_params_then_default_and_downgrades_ultra() {
        // params wins over default.
        let wire = chatgpt_responses_request_from(
            ProviderRequest {
                params: GenParams {
                    reasoning_effort: Some("medium".into()),
                    ..Default::default()
                },
                ..base_request()
            },
            Some("high"),
            None,
        );
        assert_eq!(
            serde_json::to_value(&wire).unwrap()["reasoning"]["effort"],
            "medium"
        );

        // default_effort used when params carries none.
        let wire = chatgpt_responses_request_from(base_request(), Some("high"), None);
        assert_eq!(
            serde_json::to_value(&wire).unwrap()["reasoning"]["effort"],
            "high"
        );

        // "ultra" downgrades to "max" from either source.
        for (params_effort, default_effort) in [(Some("ultra"), None), (None, Some("ultra"))] {
            let wire = chatgpt_responses_request_from(
                ProviderRequest {
                    params: GenParams {
                        reasoning_effort: params_effort.map(str::to_owned),
                        ..Default::default()
                    },
                    ..base_request()
                },
                default_effort,
                None,
            );
            let v = serde_json::to_value(&wire).unwrap();
            assert_eq!(
                v["reasoning"],
                serde_json::json!({"effort": "max", "summary": "auto"}),
                "ultra must downgrade to max"
            );
        }

        // disable_thinking suppresses the reasoning block entirely.
        let wire = chatgpt_responses_request_from(
            ProviderRequest {
                params: GenParams {
                    disable_thinking: Some(true),
                    reasoning_effort: Some("high".into()),
                    ..Default::default()
                },
                ..base_request()
            },
            Some("high"),
            None,
        );
        let v = serde_json::to_value(&wire).unwrap();
        assert!(v.get("reasoning").is_none(), "no reasoning when disabled");
    }

    #[test]
    fn long_call_ids_are_normalized_in_pairs_and_still_match() {
        let long = "call_".to_string() + &"y".repeat(90);
        let expected = normalize_call_id(&long);
        let req = ProviderRequest {
            messages: vec![
                Message::user("run ls"),
                Message::assistant(vec![ContentBlock::ToolUse {
                    id: long.clone(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "ls"}),
                }]),
                Message::tool_results(vec![ContentBlock::ToolResult {
                    tool_use_id: long.clone(),
                    content: vec![ContentBlock::Text("a.txt".into())],
                    is_error: false,
                }]),
            ],
            ..base_request()
        };
        let wire = chatgpt_responses_request_from(req, None, None);
        let v = serde_json::to_value(&wire).unwrap();
        let input = v["input"].as_array().unwrap();
        let call = input.iter().find(|i| i["type"] == "function_call").unwrap();
        let out = input
            .iter()
            .find(|i| i["type"] == "function_call_output")
            .unwrap();
        assert_eq!(call["call_id"], expected);
        assert_eq!(out["call_id"], expected);
        assert_eq!(call["call_id"], out["call_id"], "pair must still match");
        assert!(call["call_id"].as_str().unwrap().len() <= 64);
    }

    #[test]
    fn distinct_long_ids_normalize_to_distinct_values() {
        let a = "call_".to_string() + &"z".repeat(80) + "a";
        let b = "call_".to_string() + &"z".repeat(80) + "b";
        let na = normalize_call_id(&a);
        let nb = normalize_call_id(&b);
        assert_ne!(na, nb);
        assert!(na.len() <= 64 && nb.len() <= 64);
        assert!(na.starts_with("call_") && nb.starts_with("call_"));
    }

    /// 归一化结果必须是跨进程/跨次运行完全一致的固定向量（不能用
    /// `DefaultHasher` 之类的随机种子），并且形如 `call_` + 40 个小写十六进制。
    #[test]
    fn normalize_call_id_is_pinned_to_a_stable_vector() {
        let long = "call_".to_string() + &"x".repeat(80);
        let normalized = normalize_call_id(&long);
        assert_eq!(
            normalized, "call_f28cfd88dbe5b83ea1aaf46e17c08502ca52e431",
            "hash must not depend on process/run (no random seed)"
        );
        assert_eq!(normalized.len(), 45);
        let hex = normalized.strip_prefix("call_").unwrap();
        assert_eq!(hex.len(), 40);
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "hex suffix must be lowercase: {hex}"
        );
    }

    /// `call_id` 恰好 64 字符时不得归一化（边界条件）。
    #[test]
    fn call_id_at_limit_is_untouched() {
        let exact = "call_".to_string() + &"q".repeat(59);
        assert_eq!(exact.len(), 64);
        assert_eq!(normalize_call_id(&exact), exact);
        let over = exact.clone() + "q";
        assert_ne!(normalize_call_id(&over), over);
    }
}
