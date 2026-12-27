//! OpenAI Chat Completions API request types and conversion from core types.

use serde::Serialize;
use serde_json::Value;

use yi_agent_core::{
    ContentBlock, ImageSource, ProviderRequest, Role, ToolSchema, message_has_tool_use,
};

/// OpenAI /v1/chat/completions request body.
#[derive(Serialize)]
pub struct OpenaiRequest {
    pub model: String,
    pub messages: Vec<OpenaiMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<OpenaiTool>,
    /// Always true — we always stream.
    pub stream: bool,
    /// Request usage in the final stream chunk.
    pub stream_options: OpenaiStreamOptions,
    #[serde(flatten)]
    pub params: OpenaiGenParams,
}

#[derive(Serialize)]
pub struct OpenaiStreamOptions {
    pub include_usage: bool,
}

#[derive(Serialize)]
pub struct OpenaiMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<OpenaiContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<OpenaiToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// DeepSeek thinking mode 的思维链。**仅在有 tool_calls 时回传**——
    /// 无工具调用时官方要求用后即弃。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

#[derive(Serialize, Debug)]
#[serde(untagged)]
pub enum OpenaiContent {
    Text(String),
    Parts(Vec<OpenaiContentPart>),
    ToolCalls(Vec<OpenaiToolCall>),
}

/// A content part inside a user message. Only user messages may carry image
/// parts — tool messages are restricted to text by the Chat Completions API.
#[derive(Serialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OpenaiContentPart {
    Text { text: String },
    ImageUrl { image_url: OpenaiImageUrl },
}

#[derive(Serialize, Debug)]
pub struct OpenaiImageUrl {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Serialize, Debug)]
pub struct OpenaiToolCall {
    pub id: String,
    pub r#type: String,
    pub function: OpenaiToolCallFunction,
}

#[derive(Serialize, Debug)]
pub struct OpenaiToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Serialize, Default)]
pub struct OpenaiGenParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "stop")]
    pub stop_sequences: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

#[derive(Serialize)]
pub struct OpenaiTool {
    pub r#type: String,
    pub function: OpenaiToolFunction,
}

#[derive(Serialize)]
pub struct OpenaiToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl From<ToolSchema> for OpenaiTool {
    fn from(t: ToolSchema) -> Self {
        Self {
            r#type: "function".to_string(),
            function: OpenaiToolFunction {
                name: t.name,
                description: t.description,
                parameters: t.input_schema,
            },
        }
    }
}

fn extract_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Build an `image_url` part from an image content block.
fn image_part(block: &ContentBlock) -> Option<OpenaiContentPart> {
    match block {
        ContentBlock::Image { source, detail, .. } => {
            let url = match source {
                ImageSource::Base64 { media_type, data } => {
                    format!("data:{media_type};base64,{data}")
                }
                ImageSource::Url(url) => url.clone(),
            };
            Some(OpenaiContentPart::ImageUrl {
                image_url: OpenaiImageUrl {
                    url,
                    detail: Some(detail.as_wire_str().to_string()),
                },
            })
        }
        _ => None,
    }
}

/// User-message content: a bare string when there are no images, otherwise a
/// content-part array (OpenAI only accepts image parts in user messages).
fn user_content(blocks: &[ContentBlock]) -> OpenaiContent {
    let has_image = blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::Image { .. }));
    if !has_image {
        return OpenaiContent::Text(extract_text(blocks));
    }
    let mut parts: Vec<OpenaiContentPart> = Vec::new();
    let text = extract_text(blocks);
    if !text.is_empty() {
        parts.push(OpenaiContentPart::Text { text });
    }
    parts.extend(blocks.iter().filter_map(image_part));
    OpenaiContent::Parts(parts)
}

impl From<ProviderRequest> for OpenaiRequest {
    fn from(req: ProviderRequest) -> Self {
        let mut messages: Vec<OpenaiMessage> = Vec::new();
        // 一轮工具结果里的图片先攒着，等整轮 `tool` 消息写完再发一条 user 消息。
        // OpenAI 要求同一轮的全部 tool 消息连续：图片夹在中间会被网关按
        // `invalid_request_body` 拒掉（实测稳定 400）。
        let mut pending_images: Vec<OpenaiContentPart> = Vec::new();

        if let Some(s) = req.system {
            messages.push(OpenaiMessage {
                role: "system".to_string(),
                name: None,
                content: Some(OpenaiContent::Text(s)),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            });
        }

        for m in req.messages {
            // 进入非 Tool 消息就把上一轮攒的图片一次性补发。
            if m.role != Role::Tool && !pending_images.is_empty() {
                messages.push(OpenaiMessage {
                    role: "user".to_string(),
                    name: None,
                    content: Some(OpenaiContent::Parts(std::mem::take(&mut pending_images))),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                });
            }
            match m.role {
                Role::System => {
                    for block in &m.content {
                        if let ContentBlock::Text(t) = block {
                            messages.push(OpenaiMessage {
                                role: "system".to_string(),
                                name: None,
                                content: Some(OpenaiContent::Text(t.clone())),
                                tool_calls: None,
                                tool_call_id: None,
                                reasoning_content: None,
                            });
                        }
                    }
                }
                Role::User => {
                    messages.push(OpenaiMessage {
                        role: "user".to_string(),
                        name: None,
                        content: Some(user_content(&m.content)),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                    });
                }
                Role::Assistant => {
                    let text_parts: Vec<String> = m
                        .content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text(t) => Some(t.clone()),
                            _ => None,
                        })
                        .collect();
                    let tool_calls: Vec<OpenaiToolCall> = m
                        .content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::ToolUse { id, name, input } => Some(OpenaiToolCall {
                                id: id.clone(),
                                r#type: "function".to_string(),
                                function: OpenaiToolCallFunction {
                                    name: name.clone(),
                                    arguments: input.to_string(),
                                },
                            }),
                            _ => None,
                        })
                        .collect();

                    let content = if !text_parts.is_empty() {
                        Some(OpenaiContent::Text(text_parts.join("")))
                    } else {
                        None
                    };

                    // DeepSeek thinking mode 的思维链：只有 `ThinkingToken::None`
                    // （无凭证）的明文参与回传；其他凭证形态（Anthropic signature /
                    // redacted / OpenAI encrypted）不是 `reasoning_content` 的语义。
                    let reasoning: String = m
                        .content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Thinking {
                                text,
                                token: yi_agent_core::ThinkingToken::None,
                            } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();

                    messages.push(OpenaiMessage {
                        role: "assistant".to_string(),
                        name: None,
                        content,
                        tool_calls: if tool_calls.is_empty() {
                            None
                        } else {
                            Some(tool_calls)
                        },
                        tool_call_id: None,
                        // 仅在有工具调用时回传——无工具调用时官方要求用后即弃。
                        reasoning_content: (message_has_tool_use(&m) && !reasoning.is_empty())
                            .then_some(reasoning),
                    });
                }
                Role::Tool => {
                    // OpenAI tool messages may only carry text, and all tool
                    // messages for one assistant turn must be contiguous.
                    // Images therefore accumulate in `pending_images` and are
                    // emitted once the whole round is written — emitting them
                    // per message splits the contiguous tool block.
                    for block in m.content {
                        if let ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } = block
                        {
                            let text = extract_text(&content);
                            let has_image = content
                                .iter()
                                .any(|b| matches!(b, ContentBlock::Image { .. }));
                            if has_image {
                                pending_images.extend(content.iter().filter_map(image_part));
                            }

                            let mut body = if is_error {
                                format!("error: {}", text)
                            } else {
                                text
                            };
                            if has_image {
                                body.push_str("\n[image attached in the following message]");
                            }

                            messages.push(OpenaiMessage {
                                role: "tool".to_string(),
                                name: None,
                                content: Some(OpenaiContent::Text(body)),
                                tool_calls: None,
                                tool_call_id: Some(tool_use_id),
                                reasoning_content: None,
                            });
                        }
                    }
                }
            }
        }
        if !pending_images.is_empty() {
            messages.push(OpenaiMessage {
                role: "user".to_string(),
                name: None,
                content: Some(OpenaiContent::Parts(pending_images)),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            });
        }

        Self {
            model: req.model,
            messages,
            tools: req.tools.into_iter().map(Into::into).collect(),
            stream: true,
            stream_options: OpenaiStreamOptions {
                include_usage: true,
            },
            params: OpenaiGenParams {
                temperature: req.params.temperature,
                max_tokens: req.params.max_tokens,
                top_p: req.params.top_p,
                stop_sequences: req.params.stop_sequences,
                // 关思考在 OpenAI 兼容通道上就是 `effort: "none"`（没有布尔字段）。
                // 显式设置时以它为准，盖掉调用方可能带来的档位。
                reasoning_effort: if req.params.disable_thinking == Some(true) {
                    Some("none".to_string())
                } else {
                    req.params.reasoning_effort.clone()
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_core::{GenParams, ImageDetail, ImageSource, Message, Role};

    #[test]
    fn converts_simple_user_text_request() {
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::user("hello")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        assert_eq!(o.model, "gpt-4o");
        assert_eq!(o.messages.len(), 1);
        assert_eq!(o.messages[0].role, "user");
        assert!(o.tools.is_empty());
        assert!(o.stream);
    }

    #[test]
    fn system_message_becomes_role_system() {
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::system("be helpful"), Message::user("hi")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        assert_eq!(o.messages.len(), 2);
        assert_eq!(o.messages[0].role, "system");
        match &o.messages[0].content {
            Some(OpenaiContent::Text(t)) => assert_eq!(t, "be helpful"),
            _ => panic!("expected Text content"),
        }
    }

    #[test]
    fn merges_provider_request_system_field() {
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: Some("base prompt".to_string()),
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        assert_eq!(o.messages.len(), 2);
        assert_eq!(o.messages[0].role, "system");
        match &o.messages[0].content {
            Some(OpenaiContent::Text(t)) => assert_eq!(t, "base prompt"),
            _ => panic!("expected Text content"),
        }
    }

    #[test]
    fn tool_use_block_maps_to_tool_call() {
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::assistant(vec![ContentBlock::ToolUse {
                id: "call_01".into(),
                name: "read".into(),
                input: serde_json::json!({"path": "/a"}),
            }])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        assert_eq!(o.messages.len(), 1);
        assert_eq!(o.messages[0].role, "assistant");
        match &o.messages[0].tool_calls {
            Some(calls) => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].id, "call_01");
                assert_eq!(calls[0].function.name, "read");
                assert_eq!(calls[0].function.arguments, r#"{"path":"/a"}"#);
            }
            _ => panic!("expected tool_calls"),
        }
    }

    #[test]
    fn tool_result_maps_to_role_tool_message() {
        let result = ContentBlock::ToolResult {
            tool_use_id: "call_01".into(),
            content: vec![ContentBlock::Text("ok".into())],
            is_error: false,
        };
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::tool_results(vec![result])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        assert_eq!(o.messages.len(), 1);
        assert_eq!(o.messages[0].role, "tool");
        // OpenAI requires tool message content to be a string, with
        // tool_call_id as a top-level field (not nested in content).
        match &o.messages[0].content {
            Some(OpenaiContent::Text(t)) => assert_eq!(t, "ok"),
            other => panic!("expected Text content, got {other:?}"),
        }
        assert_eq!(o.messages[0].tool_call_id.as_deref(), Some("call_01"));
    }

    #[test]
    fn tool_result_message_serializes_content_as_string() {
        let result = ContentBlock::ToolResult {
            tool_use_id: "call_01".into(),
            content: vec![ContentBlock::Text("ok".into())],
            is_error: false,
        };
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::tool_results(vec![result])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        let msg = &json["messages"][0];
        assert_eq!(msg["role"], "tool");
        assert_eq!(msg["content"], "ok", "content must be a string");
        assert_eq!(msg["tool_call_id"], "call_01");
    }

    #[test]
    fn tool_result_error_message_serializes_with_error_prefix() {
        let result = ContentBlock::ToolResult {
            tool_use_id: "call_02".into(),
            content: vec![ContentBlock::Text("boom".into())],
            is_error: true,
        };
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::tool_results(vec![result])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        let msg = &json["messages"][0];
        assert_eq!(msg["role"], "tool");
        assert_eq!(msg["content"], "error: boom");
        assert_eq!(msg["tool_call_id"], "call_02");
    }

    #[test]
    fn compacted_tool_history_preserves_openai_roles_and_pairing() {
        let req = ProviderRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![
                Message::user("[用户消息]\nfix the test"),
                Message::assistant(vec![
                    ContentBlock::Text("[对话摘要]\nprevious work".into()),
                    ContentBlock::ToolUse {
                        id: "call_1".into(),
                        name: "read".into(),
                        input: serde_json::json!({"path":"src/lib.rs"}),
                    },
                ]),
                Message::tool_results(vec![ContentBlock::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: vec![ContentBlock::Text("contents".into())],
                    is_error: false,
                }]),
            ],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let request: OpenaiRequest = req.into();
        let json = serde_json::to_value(request).unwrap();
        assert_eq!(json["messages"][0]["role"], "user");
        assert_eq!(json["messages"][1]["role"], "assistant");
        assert_eq!(json["messages"][2]["role"], "tool");
        assert_eq!(json["messages"][1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(json["messages"][2]["tool_call_id"], "call_1");
    }

    #[test]
    fn serializes_request_json_correctly() {
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![ToolSchema {
                name: "read".into(),
                description: "Read a file".into(),
                input_schema: serde_json::json!({"type":"object"}),
            }],
            params: GenParams {
                temperature: Some(0.5),
                max_tokens: Some(1024),
                ..Default::default()
            },
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        assert_eq!(json["model"], "gpt-4o");
        assert_eq!(json["stream"], true);
        assert_eq!(json["temperature"], 0.5);
        assert_eq!(json["max_tokens"], 1024);
        assert!(json.get("stop").is_none() || json["stop"].is_null());
        assert_eq!(json["tools"][0]["type"], "function");
        assert_eq!(json["tools"][0]["function"]["name"], "read");
        assert_eq!(json["stream_options"]["include_usage"], true);
    }

    /// `disable_thinking` 必须在 chat 通道翻译成 `reasoning_effort: "none"`。
    ///
    /// OpenAI 兼容网关里没有「不思考」的布尔字段，`"none"` 是既有的关闭档位
    /// （实测 DeepSeek 系模型传它后 `reasoning_tokens` 归零）。
    #[test]
    fn disable_thinking_serializes_effort_none() {
        let req = ProviderRequest {
            model: "HORIZON-DeepSeek".to_string(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams {
                max_tokens: Some(512),
                disable_thinking: Some(true),
                ..Default::default()
            },
            request_id: None,
        };
        let json = serde_json::to_value(OpenaiRequest::from(req)).unwrap();
        assert_eq!(
            json["reasoning_effort"], "none",
            "chat 通道用 effort=none 表达「不思考」: {json}"
        );
    }

    /// 缺省（`None`）不得凭空多出 `reasoning_effort`。零回归。
    #[test]
    fn absent_disable_thinking_sends_no_effort() {
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let json = serde_json::to_value(OpenaiRequest::from(req)).unwrap();
        assert!(json.get("reasoning_effort").is_none(), "{json}");
    }

    #[test]
    fn stop_sequences_serialize_as_stop() {
        let req = ProviderRequest {
            model: "gpt-4o".to_string(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams {
                stop_sequences: Some(vec!["END".into()]),
                ..Default::default()
            },
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        assert_eq!(json["stop"], serde_json::json!(["END"]));
    }

    #[test]
    fn user_message_with_image_serializes_content_parts() {
        let req = ProviderRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![Message {
                role: Role::User,
                content: vec![
                    ContentBlock::Text("what is this?".into()),
                    ContentBlock::Image {
                        source: ImageSource::Base64 {
                            media_type: "image/png".into(),
                            data: "AAA".into(),
                        },
                        detail: ImageDetail::High,
                        path: None,
                    },
                ],
            }],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        let content = &json["messages"][0]["content"];
        assert!(
            content.is_array(),
            "content must be an array when it has an image"
        );
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "what is this?");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[1]["image_url"]["url"], "data:image/png;base64,AAA");
        assert_eq!(content[1]["image_url"]["detail"], "high");
    }

    #[test]
    fn user_message_without_image_stays_string() {
        // Regression: plain text user content must still serialize as a bare string.
        let req = ProviderRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        assert_eq!(json["messages"][0]["content"], "hi");
    }

    #[test]
    fn tool_result_with_image_splits_into_tool_then_user() {
        let result = ContentBlock::ToolResult {
            tool_use_id: "call_01".into(),
            content: vec![
                ContentBlock::Text("viewed logo.png (8x8, image/png)".into()),
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "AAA".into(),
                    },
                    detail: ImageDetail::High,
                    path: None,
                },
            ],
            is_error: false,
        };
        let req = ProviderRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![Message::tool_results(vec![result])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        let msgs = json["messages"].as_array().unwrap();
        assert_eq!(
            msgs.len(),
            2,
            "expected tool message + follow-up user message"
        );

        // 1) tool message: string content, image replaced by placeholder
        assert_eq!(msgs[0]["role"], "tool");
        assert_eq!(msgs[0]["tool_call_id"], "call_01");
        let body = msgs[0]["content"]
            .as_str()
            .expect("tool content must be a string");
        assert!(body.contains("viewed logo.png"));
        assert!(body.contains("image attached"));

        // 2) user message: image_url part
        assert_eq!(msgs[1]["role"], "user");
        let content = &msgs[1]["content"];
        assert!(content.is_array());
        assert_eq!(content[0]["type"], "image_url");
        assert_eq!(content[0]["image_url"]["url"], "data:image/png;base64,AAA");
    }

    #[test]
    fn tool_results_with_images_emit_all_tools_before_user() {
        // Two tool results, both with images: both tool messages must precede
        // the single user message, or OpenAI rejects the pairing.
        let mk = |id: &str, data: &str| ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: vec![
                ContentBlock::Text("viewed".into()),
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: data.into(),
                    },
                    detail: ImageDetail::High,
                    path: None,
                },
            ],
            is_error: false,
        };
        let req = ProviderRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![Message::tool_results(vec![
                mk("c1", "AAA"),
                mk("c2", "BBB"),
            ])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        let msgs = json["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], "tool");
        assert_eq!(msgs[0]["tool_call_id"], "c1");
        assert_eq!(msgs[1]["role"], "tool");
        assert_eq!(msgs[1]["tool_call_id"], "c2");
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn consecutive_tool_messages_keep_tools_contiguous_across_images() {
        // 连续两条 `Tool` 消息（压缩/续跑后常见）同属一轮：图片必须攒到该轮
        // 结束再发一条 user 消息，否则中间插入的 user 会切断 tool 消息序列，
        // 上游按 `invalid_request_body` 拒绝（实测稳定 400）。
        let mk = |id: &str, data: &str| {
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: vec![
                    ContentBlock::Text("viewed".into()),
                    ContentBlock::Image {
                        source: ImageSource::Base64 {
                            media_type: "image/png".into(),
                            data: data.into(),
                        },
                        detail: ImageDetail::High,
                        path: None,
                    },
                ],
                is_error: false,
            }])
        };
        let req = ProviderRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![mk("c1", "AAA"), mk("c2", "BBB"), Message::user("next")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        let msgs = json["messages"].as_array().unwrap();

        let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(
            roles,
            vec!["tool", "tool", "user", "user"],
            "both tool messages must precede the single image user message"
        );
        assert_eq!(msgs[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(msgs[3]["content"], "next");
    }

    #[test]
    fn tool_result_without_image_stays_string() {
        let result = ContentBlock::ToolResult {
            tool_use_id: "call_01".into(),
            content: vec![ContentBlock::Text("ok".into())],
            is_error: false,
        };
        let req = ProviderRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![Message::tool_results(vec![result])],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let o: OpenaiRequest = req.into();
        let json = serde_json::to_value(&o).unwrap();
        assert_eq!(json["messages"].as_array().unwrap().len(), 1);
        assert_eq!(json["messages"][0]["content"], "ok");
    }

    #[test]
    fn reasoning_content_emitted_only_when_tool_calls_present() {
        use yi_agent_core::{ContentBlock, ThinkingToken};
        let base = |blocks: Vec<ContentBlock>| ProviderRequest {
            model: "deepseek-v4".into(),
            system: None,
            messages: vec![Message::assistant(blocks)],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };

        // 有 tool_calls：reasoning_content 必须回传。
        let with_tool = base(vec![
            ContentBlock::Thinking {
                text: "cot".into(),
                token: ThinkingToken::None,
            },
            ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "read".into(),
                input: serde_json::json!({}),
            },
        ]);
        let json = serde_json::to_value(OpenaiRequest::from(with_tool)).unwrap();
        assert_eq!(json["messages"][0]["reasoning_content"], "cot");

        // 无 tool_calls：用后即弃，不得回传。
        let without_tool = base(vec![
            ContentBlock::Thinking {
                text: "cot".into(),
                token: ThinkingToken::None,
            },
            ContentBlock::Text("answer".into()),
        ]);
        let json = serde_json::to_value(OpenaiRequest::from(without_tool)).unwrap();
        assert!(
            json["messages"][0].get("reasoning_content").is_none(),
            "无工具调用时 reasoning_content 不得回传"
        );
    }
}
