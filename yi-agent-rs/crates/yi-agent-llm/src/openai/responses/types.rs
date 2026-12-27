//! `/v1/responses` 请求体（无状态重放；实测免 previous_response_id 可做工具往返）。

use serde::Serialize;
use serde_json::Value;
use yi_agent_core::{ContentBlock, ImageSource, ProviderRequest, Role};

#[derive(Serialize)]
pub struct ResponsesRequest {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub input: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    pub stream: bool,
}

#[derive(Serialize)]
pub struct Reasoning {
    pub effort: String,
    /// 固定 auto —— 实测只有它能让 GPT-6 返回明文摘要。
    pub summary: String,
}

pub fn responses_request_from(req: ProviderRequest) -> ResponsesRequest {
    let mut input: Vec<Value> = Vec::new();
    // 本轮工具结果里的图片先攒着，等整轮 `function_call_output` 写完再发一条
    // user item。上游要求同一轮的输出项连续：图片夹在中间会被网关按
    // `invalid_request_body` 拒掉（一次并行看多张截图即触发，实测稳定 400）。
    let mut pending_images: Vec<Value> = Vec::new();
    for m in &req.messages {
        // 进入非 Tool 消息（或会话结束）就把上一轮攒的图片一次性补发。
        if m.role != Role::Tool && !pending_images.is_empty() {
            input.push(serde_json::json!({
                "role": "user",
                "content": std::mem::take(&mut pending_images)
            }));
        }
        match m.role {
            Role::User => input.push(user_item(&m.content)),
            Role::Assistant => {
                // reasoning item 必须在 function_call 之前——与服务端返回顺序一致。
                for b in &m.content {
                    if let ContentBlock::Thinking {
                        token:
                            yi_agent_core::ThinkingToken::Encrypted {
                                encrypted_content,
                                summary,
                            },
                        ..
                    } = b
                    {
                        input.push(serde_json::json!({
                            "type": "reasoning",
                            "encrypted_content": encrypted_content,
                            // `summary` 必须显式在场（省略即 400），逐字回放捕获值。
                            "summary": summary
                        }));
                    }
                }
                let text: String = m
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect();
                if !text.is_empty() {
                    // `type: "message"` 必须显式在场：网关对缺少 type 的
                    // assistant 文本 item 会按上游路由分流，部分路由直接
                    // 400 `invalid_model_request`，表现为「第一轮正常、
                    // 第二轮（带 assistant 历史）失败」。
                    input.push(serde_json::json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}]
                    }));
                }
                for b in &m.content {
                    if let ContentBlock::ToolUse {
                        id,
                        name,
                        input: args,
                    } = b
                    {
                        input.push(serde_json::json!({
                            "type": "function_call",
                            "call_id": id,
                            "name": name,
                            "arguments": args.to_string()
                        }));
                    }
                }
            }
            Role::Tool => {
                for b in &m.content {
                    if let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } = b
                    {
                        let text = content
                            .iter()
                            .filter_map(|c| match c {
                                ContentBlock::Text(t) => Some(t.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("");
                        let has_image = content
                            .iter()
                            .any(|c| matches!(c, ContentBlock::Image { .. }));
                        let is_error = *is_error;

                        // The responses `function_call_output` item carries text
                        // only, so images travel in a user item emitted *after*
                        // the whole round (see `pending_images`). Emitting one
                        // per result splits the contiguous output block, which
                        // the gateway rejects as `invalid_request_body`.
                        let mut out = if is_error {
                            format!("error: {text}")
                        } else {
                            text
                        };
                        if has_image {
                            out.push_str("\n[image attached in the following message]");
                        }
                        input.push(serde_json::json!({
                            "type": "function_call_output",
                            "call_id": tool_use_id,
                            "output": out
                        }));
                        if has_image {
                            pending_images.extend(image_parts(content));
                        }
                    }
                }
            }
            Role::System => { /* system 走 instructions */ }
        }
    }
    if !pending_images.is_empty() {
        input.push(serde_json::json!({
            "role": "user",
            "content": pending_images
        }));
    }
    let tools = req
        .tools
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema
            })
        })
        .collect();
    // 关思考 = 整个 `reasoning` 块缺席（responses 通道没有 "none" 档位）。
    let reasoning = match req.params.disable_thinking {
        Some(true) => None,
        _ => req.params.reasoning_effort.map(|effort| Reasoning {
            effort,
            summary: "auto".into(),
        }),
    };
    ResponsesRequest {
        model: req.model,
        instructions: req.system,
        input,
        tools,
        reasoning,
        temperature: req.params.temperature,
        top_p: req.params.top_p,
        max_output_tokens: req.params.max_tokens,
        stream: true,
    }
}

fn user_item(blocks: &[ContentBlock]) -> Value {
    let has_image = blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::Image { .. }));
    if !has_image {
        let text: String = blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        return serde_json::json!({"role": "user", "content": [{"type": "input_text", "text": text}]});
    }
    let mut parts: Vec<Value> = Vec::new();
    let text: String = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    if !text.is_empty() {
        parts.push(serde_json::json!({"type": "input_text", "text": text}));
    }
    for b in blocks {
        if let ContentBlock::Image { source, .. } = b {
            parts.push(image_url_part(source));
        }
    }
    serde_json::json!({"role": "user", "content": parts})
}

/// Build the `input_image` parts for every image block in `blocks`.
fn image_parts(blocks: &[ContentBlock]) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Image { source, .. } => Some(image_url_part(source)),
            _ => None,
        })
        .collect()
}

/// Map an image source to the responses `input_image` wire part.
fn image_url_part(source: &ImageSource) -> Value {
    let url = match source {
        ImageSource::Base64 { media_type, data } => format!("data:{media_type};base64,{data}"),
        ImageSource::Url(u) => u.clone(),
    };
    serde_json::json!({"type": "input_image", "image_url": url})
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_core::{GenParams, ImageDetail, Message, ThinkingToken, ToolSchema};

    const MARKER: &str = "\n[image attached in the following message]";

    fn base_request(messages: Vec<Message>) -> ProviderRequest {
        ProviderRequest {
            model: "m".into(),
            system: None,
            messages,
            tools: Vec::<ToolSchema>::new(),
            params: GenParams::default(),
            request_id: None,
        }
    }

    fn base64_image() -> ContentBlock {
        ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/png".into(),
                data: "aGk=".into(),
            },
            detail: ImageDetail::High,
            path: None,
        }
    }

    #[test]
    fn tool_result_with_image_marks_output_and_appends_user_image_item() {
        let req = base_request(vec![
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "view_image".into(),
                input: serde_json::json!({}),
            }]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text("ok".into()), base64_image()],
                is_error: false,
            }]),
        ]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        // function_call_output keeps text and gains the chat marker.
        assert_eq!(input[1]["type"], "function_call_output");
        assert_eq!(input[1]["call_id"], "call_1");
        assert_eq!(input[1]["output"], format!("ok{MARKER}"));

        // Image travels in a following user item with no text part.
        assert_eq!(input[2]["role"], "user");
        assert_eq!(input[2]["content"][0]["type"], "input_image");
        assert_eq!(
            input[2]["content"][0]["image_url"],
            "data:image/png;base64,aGk="
        );
        assert_eq!(input[2]["content"].as_array().unwrap().len(), 1);
        assert_eq!(input.len(), 3, "no extra items emitted");
    }

    #[test]
    fn tool_result_with_url_image_appends_user_image_item() {
        let req = base_request(vec![Message::tool_results(vec![
            ContentBlock::ToolResult {
                tool_use_id: "call_9".into(),
                content: vec![
                    ContentBlock::Text("see".into()),
                    ContentBlock::Image {
                        source: ImageSource::Url("https://example.com/a.png".into()),
                        detail: ImageDetail::High,
                        path: None,
                    },
                ],
                is_error: false,
            },
        ])]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        assert_eq!(input[0]["type"], "function_call_output");
        assert_eq!(input[0]["output"], format!("see{MARKER}"));
        assert_eq!(input[1]["role"], "user");
        assert_eq!(
            input[1]["content"][0]["image_url"],
            "https://example.com/a.png"
        );
    }

    #[test]
    fn tool_result_without_image_is_unchanged() {
        let req = base_request(vec![Message::tool_results(vec![
            ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text("plain".into())],
                is_error: false,
            },
        ])]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        assert_eq!(input.len(), 1, "no image item");
        assert_eq!(input[0]["output"], "plain");
        assert!(
            !input[0]["output"]
                .as_str()
                .unwrap()
                .contains("[image attached"),
            "no marker for text-only tool result"
        );
    }

    #[test]
    fn error_tool_result_with_image_keeps_error_prefix_and_marker() {
        let req = base_request(vec![Message::tool_results(vec![
            ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text("boom".into()), base64_image()],
                is_error: true,
            },
        ])]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        assert_eq!(input[0]["output"], format!("error: boom{MARKER}"));
        assert_eq!(input[1]["role"], "user");
        assert_eq!(input[1]["content"][0]["type"], "input_image");
    }

    /// 一轮里并行多个带图工具（如一次看 6 张截图）时，上游要求该轮全部
    /// `function_call_output` 连续；图片插在中间会被网关按
    /// `invalid_request_body` 拒掉（实测 400，稳定复现）。
    #[test]
    fn parallel_image_tool_results_keep_outputs_contiguous() {
        let req = base_request(vec![
            Message::user("go"),
            Message::assistant(vec![
                ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "view_image".into(),
                    input: serde_json::json!({}),
                },
                ContentBlock::ToolUse {
                    id: "call_2".into(),
                    name: "view_image".into(),
                    input: serde_json::json!({}),
                },
                ContentBlock::ToolUse {
                    id: "call_3".into(),
                    name: "view_image".into(),
                    input: serde_json::json!({}),
                },
            ]),
            Message::tool_results(vec![
                ContentBlock::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: vec![ContentBlock::Text("a".into()), base64_image()],
                    is_error: false,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "call_2".into(),
                    content: vec![ContentBlock::Text("b".into()), base64_image()],
                    is_error: false,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "call_3".into(),
                    content: vec![ContentBlock::Text("c".into()), base64_image()],
                    is_error: false,
                },
            ]),
        ]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        let kinds: Vec<&str> = input
            .iter()
            .map(|item| {
                if let Some(t) = item["type"].as_str() {
                    t
                } else {
                    item["role"].as_str().unwrap_or("?")
                }
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "function_call",
                "function_call",
                "function_call",
                "function_call_output",
                "function_call_output",
                "function_call_output",
                "user"
            ],
            "all outputs must be contiguous; images travel in one trailing user item"
        );

        // 三张图合并成一条 user item，顺序与调用顺序一致。
        let images = input[7]["content"].as_array().unwrap();
        assert_eq!(images.len(), 3);
        assert!(images.iter().all(|p| p["type"] == "input_image"));
    }

    /// 连续两条 `Tool` 消息（压缩/续跑后常见）同属一轮：图片要一直汇总到最后，
    /// 不能每条消息各发一个 user item，否则输出又被图片切开。
    #[test]
    fn consecutive_tool_messages_share_one_trailing_image_item() {
        let req = base_request(vec![
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text("a".into()), base64_image()],
                is_error: false,
            }]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "call_2".into(),
                content: vec![ContentBlock::Text("b".into()), base64_image()],
                is_error: false,
            }]),
            Message::user("next question"),
        ]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        let kinds: Vec<&str> = input
            .iter()
            .map(|item| {
                item["type"]
                    .as_str()
                    .unwrap_or(item["role"].as_str().unwrap_or("?"))
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "function_call_output",
                "function_call_output",
                "user",
                "user"
            ],
            "images belong to one user item placed after the round, before the next message"
        );
        assert_eq!(input[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(input[3]["content"][0]["text"], "next question");
    }

    #[test]
    fn reasoning_item_is_replayed_before_function_call() {
        use yi_agent_core::{ContentBlock, ThinkingToken};
        let req = ProviderRequest {
            model: "gpt-6-sol".into(),
            system: None,
            messages: vec![Message::assistant(vec![
                ContentBlock::Thinking {
                    text: "".into(),
                    token: ThinkingToken::Encrypted {
                        encrypted_content: "enc-blob".into(),
                        summary: vec![],
                    },
                },
                ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "read".into(),
                    input: serde_json::json!({}),
                },
            ])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();
        let reasoning_at = input
            .iter()
            .position(|i| i["type"] == "reasoning")
            .expect("reasoning item must be present");
        let call_at = input
            .iter()
            .position(|i| i["type"] == "function_call")
            .expect("function_call must be present");
        assert!(
            reasoning_at < call_at,
            "reasoning must precede function_call"
        );
        assert_eq!(input[reasoning_at]["encrypted_content"], "enc-blob");
    }

    #[test]
    fn replayed_reasoning_item_always_carries_a_summary_field() {
        // 上游硬要求：reasoning item 必须带 `summary`，省略即 400
        //（实测 `Missing required parameter: 'input[1].summary'`）。空数组也必须显式发。
        use yi_agent_core::{ContentBlock, ThinkingToken};
        let req = base_request(vec![Message::assistant(vec![
            ContentBlock::Thinking {
                text: "".into(),
                token: ThinkingToken::Encrypted {
                    encrypted_content: "enc-blob".into(),
                    summary: vec![],
                },
            },
            ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "read".into(),
                input: serde_json::json!({}),
            },
        ])]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();
        let reasoning = input
            .iter()
            .find(|i| i["type"] == "reasoning")
            .expect("reasoning item must be present");
        assert!(
            reasoning.get("summary").is_some_and(|s| s.is_array()),
            "reasoning item must carry an array `summary` field: {reasoning:?}"
        );
    }

    #[test]
    fn replayed_reasoning_item_carries_the_captured_summary_verbatim() {
        // B 方案核心：捕获到的 `summary` 必须逐字回放，不能被压成 `[]`。
        use yi_agent_core::{ContentBlock, ThinkingToken};
        let summary = vec![
            serde_json::json!({"type": "summary_text", "text": "first"}),
            serde_json::json!({"type": "summary_text", "text": "second"}),
        ];
        let req = base_request(vec![Message::assistant(vec![ContentBlock::Thinking {
            text: "".into(),
            token: ThinkingToken::Encrypted {
                encrypted_content: "enc-blob".into(),
                summary: summary.clone(),
            },
        }])]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();
        let reasoning = input
            .iter()
            .find(|i| i["type"] == "reasoning")
            .expect("reasoning item must be present");
        assert_eq!(
            reasoning["summary"],
            serde_json::Value::Array(summary),
            "the captured summary must be replayed verbatim"
        );
    }

    /// 第二轮（带历史）时，回放的 assistant 文本 item 必须显式带
    /// `type: "message"`：网关（kev-router）对缺少 type 的 assistant
    /// message 会按上游路由分流，部分路由直接 400 `invalid_model_request`，
    /// 表现为「第一轮正常、第二轮（工具往返后带 assistant 历史）失败」。
    /// user item 缺 type 也能过，但 assistant 文本 item 必须补。
    #[test]
    fn assistant_text_item_carries_explicit_message_type() {
        let req = base_request(vec![
            Message::user("run ls"),
            Message::assistant(vec![ContentBlock::Text("running".into())]),
        ]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        let assistant = input
            .iter()
            .find(|i| i["role"] == "assistant")
            .expect("assistant item present");
        assert_eq!(
            assistant["type"], "message",
            "assistant text item must carry type=message: {assistant:?}"
        );
        assert_eq!(assistant["content"][0]["type"], "output_text");
    }

    /// 真实故障形态：工具往返后回到第二轮，历史里同时有 assistant 文本、
    /// function_call 与 function_call_output，assistant 文本 item 仍必须是
    /// `type=message`，否则整轮被网关 400 拒绝。
    #[test]
    fn assistant_text_item_typed_in_tool_round_trip_history() {
        let req = base_request(vec![
            Message::user("run ls"),
            Message::assistant(vec![
                ContentBlock::Text("running".into()),
                ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "ls"}),
                },
            ]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text("a.txt".into())],
                is_error: false,
            }]),
        ]);
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();

        let assistant = input
            .iter()
            .find(|i| i["role"] == "assistant")
            .expect("assistant item present");
        assert_eq!(assistant["type"], "message", "{assistant:?}");
    }

    // ---- 以下为超出 brief 的防御性用例 ----

    #[test]
    fn non_encrypted_thinking_tokens_yield_no_reasoning_item() {
        // Signature/Redacted/None 都是非本通道凭证，不得伪装成 reasoning item。
        let tokens = vec![
            ThinkingToken::Signature("sig".into()),
            ThinkingToken::Redacted("red".into()),
            ThinkingToken::None,
        ];
        for token in tokens {
            let req = base_request(vec![Message::assistant(vec![ContentBlock::Thinking {
                text: "summary".into(),
                token: token.clone(),
            }])]);
            let body = serde_json::to_value(responses_request_from(req)).unwrap();
            let input = body["input"].as_array().unwrap();
            assert!(
                !input.iter().any(|i| i["type"] == "reasoning"),
                "token {token:?} must not produce a reasoning item: {input:?}"
            );
        }
    }
}
