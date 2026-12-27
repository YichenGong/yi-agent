//! `plugin.query` 线格式信封：插件查询通道的**唯一真相源**。
//!
//! 协议形状（与 `yi-agent-supervisors` / `yi-agent-kanban-ipc` /
//! `yi-agent-kanban-runner` 三个消费方手写的线上格式**语义等价**）：
//!
//! ```text
//! 请求 {"type":"plugin.query","method":"<method>","params":<any>}\n
//! 成功 {"type":"plugin.result","value":<any>}\n
//! 失败 {"type":"plugin.error","error":"<reason>"}\n
//! ```
//!
//! 语义等价指每帧都是同一个 JSON 对象、消费方均按 key 查值解析，不依赖键序。
//! 键序则由本 crate 统一稳定：`type` 在首、其余按声明顺序（既有手写生产方
//! 走 `serde_json::json!()`，其 `Map` 无 `preserve_order` 时为字母序，如
//! `method` 在 `type` 之前）；这是有意为之的规范化，不改变协议语义。
//!
//! **为什么单独立一个 crate**：这套信封原先在 `yi-agent-supervisors`、
//! `yi-agent-kanban-ipc`、`yi-agent-kanban-runner` 三处手写重复（各有一份
//! `MAX_FRAME_BYTES` 与各自的 `plugin.query` / `plugin.result` / `plugin.error`
//! 拼装与解析）。三份副本一旦漂移，症状是「一侧发出去、另一侧看不懂」，
//! 且失败发生在运行期的 socket 上，单测看不出来。收口到本 crate 后，
//! 三处共用同一套强类型编解码与同一个长度上限。
//!
//! **为什么依赖必须极薄**：本 crate 只允许依赖 `serde` + `serde_json`，不含
//! 任何 socket / I/O / 业务逻辑，因此三处消费方（尤其是 `yi-agent-kanban-runner`）
//! 引入它不会连带链进任何重依赖。
//!
//! 共用契约夹具是 `yi-agent-rs/contracts/fixtures/plugin-query-protocol.json`，
//! 本 crate 的单测用 `include_str!` 加载它校验长度上限与三类样例帧。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 单帧字节上限（1 MiB），含行尾换行符。
///
/// 超过它就是对面不是这套协议（或帧已损坏），不能无限读。解码时按**原始行**
/// 长度判断（先查长度、再裁剪行尾），编码时按**含尾 `\n` 的成品帧**长度判断；
/// 两边同为「`<= MAX_FRAME_BYTES` 才放行」，故凡本 crate 编出的帧都能被本 crate 解回。
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// 编解码一帧 `plugin.query` 信封时的失败原因。
///
/// 各变体刻意分开：调用方要把「帧太大」「空行」「压根不是 JSON」
/// 「是 JSON 但不是这套信封」写成不同的日志与错误分类，
/// 压成一句话会让排障时看不出断在哪一环。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// 原始帧超过 [`MAX_FRAME_BYTES`]。`actual` 是观察到的字节数（含换行）。
    FrameTooLarge { actual: usize, limit: usize },
    /// 裁剪行尾 `\r` / `\n` 后一个字节都不剩（对端发了空行就关了，或发了纯换行）。
    EmptyFrame,
    /// 帧不是合法 JSON（语法错误或提前结束）。
    InvalidJson(String),
    /// 是合法 JSON，但不是约定的信封形状（缺 `type` / 未知 `type` / 缺必需字段）。
    UnexpectedEnvelope(String),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::FrameTooLarge { actual, limit } => {
                write!(f, "frame is {actual} bytes, over the {limit}-byte limit")
            }
            WireError::EmptyFrame => write!(f, "frame is empty"),
            WireError::InvalidJson(message) => write!(f, "frame is not valid JSON: {message}"),
            WireError::UnexpectedEnvelope(message) => {
                write!(f, "frame is not a valid plugin envelope: {message}")
            }
        }
    }
}

impl std::error::Error for WireError {}

/// 请求方向（host -> 插件）的信封。
///
/// 线上形状固定为 `{"type":"plugin.query","method":..,"params":..}`：
/// `#[serde(tag = "type")]` 把 `type` 放在对象首位，`method` / `params`
/// 按声明顺序跟随。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PluginQueryRequest {
    /// 一条查询。`params` 缺失时默认反序列化为 `Value::Null`（与既有消费方
    /// 「没有 params 就当 null」的手写行为一致）。
    #[serde(rename = "plugin.query")]
    Query {
        method: String,
        #[serde(default)]
        params: Value,
    },
}

/// 应答方向（插件 -> host）的信封。
///
/// 线上形状为 `{"type":"plugin.result","value":..}` 或
/// `{"type":"plugin.error","error":".."}`，二者互斥。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PluginQueryReply {
    /// 成功应答，携带任意 JSON 值。
    #[serde(rename = "plugin.result")]
    Result { value: Value },
    /// 失败应答，携带人类可读的原因。
    #[serde(rename = "plugin.error")]
    Error { error: String },
}

/// 编码一条 `plugin.query` 请求帧（含尾 `\n`）。
///
/// 成品帧超过 [`MAX_FRAME_BYTES`] 时返回 [`WireError::FrameTooLarge`]，
/// 不把超长帧交给对端。
pub fn encode_request(method: impl Into<String>, params: Value) -> Result<Vec<u8>, WireError> {
    encode_frame(&PluginQueryRequest::Query {
        method: method.into(),
        params,
    })
}

/// 解码一条 `plugin.query` 请求帧，返回 `(method, params)`。
///
/// 顺序固定：先查原始行长（超限即 [`WireError::FrameTooLarge`]），再裁剪行尾
/// `\r` / `\n`（裁空即 [`WireError::EmptyFrame`]），最后反序列化。
pub fn decode_request(line: &[u8]) -> Result<(String, Value), WireError> {
    let body = frame_body(line)?;
    match decode_json::<PluginQueryRequest>(body)? {
        PluginQueryRequest::Query { method, params } => Ok((method, params)),
    }
}

/// 编码一条 `plugin.result` 应答帧（含尾 `\n`）。
pub fn encode_result(value: Value) -> Result<Vec<u8>, WireError> {
    encode_frame(&PluginQueryReply::Result { value })
}

/// 编码一条 `plugin.error` 应答帧（含尾 `\n`）。
pub fn encode_error(error: impl Into<String>) -> Result<Vec<u8>, WireError> {
    encode_frame(&PluginQueryReply::Error {
        error: error.into(),
    })
}

/// 解码一条 `plugin.result` / `plugin.error` 应答帧。
///
/// 长度与空行检查与 [`decode_request`] 完全一致；合法 JSON 若不是这两种信封
/// 之一（缺 `type`、未知 `type`、缺 `value` / `error` 字段）返回
/// [`WireError::UnexpectedEnvelope`]，压根不是 JSON 返回 [`WireError::InvalidJson`]。
pub fn decode_reply(line: &[u8]) -> Result<PluginQueryReply, WireError> {
    let body = frame_body(line)?;
    decode_json::<PluginQueryReply>(body)
}

/// 先查长度、再裁行尾、再判空，返回待反序列化的帧体。
fn frame_body(line: &[u8]) -> Result<&[u8], WireError> {
    if line.len() > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge {
            actual: line.len(),
            limit: MAX_FRAME_BYTES,
        });
    }
    let mut body = line;
    while let [rest @ .., b'\n' | b'\r'] = body {
        body = rest;
    }
    if body.is_empty() {
        return Err(WireError::EmptyFrame);
    }
    Ok(body)
}

/// 反序列化并区分「不是 JSON」与「是 JSON 但不是这套信封」。
///
/// 归类依据是 `serde_json` 的错误分类：语法错误 / 提前结束属于前者，
/// 数据形状不符（缺失字段、未知 `type` 标签、类型不匹配）属于后者。
/// 直接 `from_slice` 而非先转 `Value`，是为了保住 serde_json 报错里的行列号。
fn decode_json<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, WireError> {
    serde_json::from_slice(body).map_err(|error| match error.classify() {
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof => {
            WireError::InvalidJson(error.to_string())
        }
        _ => WireError::UnexpectedEnvelope(error.to_string()),
    })
}

/// 序列化一帧并追加尾 `\n`，同时做长度检查。
fn encode_frame<T: Serialize>(frame: &T) -> Result<Vec<u8>, WireError> {
    // 这些信封类型只含 `String` / `Value`，正常不会序列化失败；真失败只能来自
    // `Value` 内部（例如深度溢出），归到 `InvalidJson` 这个通用 serde 失败变体。
    let mut bytes = serde_json::to_vec(frame)
        .map_err(|error| WireError::InvalidJson(format!("cannot encode frame: {error}")))?;
    bytes.push(b'\n');
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge {
            actual: bytes.len(),
            limit: MAX_FRAME_BYTES,
        });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 共享契约夹具：本 crate 与未来任何消费方读同一份。
    const CONTRACT: &str = include_str!("../../../contracts/fixtures/plugin-query-protocol.json");

    fn contract() -> Value {
        serde_json::from_str(CONTRACT).expect("契约必须是合法 JSON")
    }

    /// 契约里的样例帧按文档形状补上尾 `\n`，作为解码输入。
    fn frame_of(value: &Value) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(value).expect("夹具样例必须可序列化");
        bytes.push(b'\n');
        bytes
    }

    /// 断言某次调用以 `FrameTooLarge { actual, limit: MAX_FRAME_BYTES }` 失败。
    ///
    /// 写成泛型函数而非闭包：`decode_request` 与 `decode_reply` 的 `Ok` 类型不同，
    /// 单态闭包只按首次调用推断，第二次调用会报类型不匹配。
    #[track_caller]
    fn assert_frame_too_large<T: std::fmt::Debug>(result: Result<T, WireError>, actual: usize) {
        assert_eq!(
            result.unwrap_err(),
            WireError::FrameTooLarge {
                actual,
                limit: MAX_FRAME_BYTES,
            }
        );
    }

    #[test]
    fn the_contract_declares_our_frame_limit() {
        let declared = contract()["maxFrameBytes"]
            .as_u64()
            .expect("契约必须声明 maxFrameBytes");
        assert_eq!(
            declared, MAX_FRAME_BYTES as u64,
            "契约说 {declared}、本 crate 说 {MAX_FRAME_BYTES}：一侧改了另一侧没跟上"
        );
    }

    #[test]
    fn the_contract_request_round_trips() {
        let fixture = contract();
        let expected = &fixture["request"];
        let method = expected["method"]
            .as_str()
            .expect("契约请求必须带 method")
            .to_string();
        let params = expected["params"].clone();

        let (decoded_method, decoded_params) = decode_request(&frame_of(expected)).unwrap();
        assert_eq!(decoded_method, method);
        assert_eq!(decoded_params, params);

        let encoded = encode_request(decoded_method, decoded_params).unwrap();
        assert_eq!(encoded.last(), Some(&b'\n'), "编码必须带尾换行");
        let body = &encoded[..encoded.len() - 1];
        assert!(
            !body.contains(&b'\n'),
            "帧体内不得出现换行（否则按行读的对端会收成半帧）"
        );
        let as_value: Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(&as_value, expected, "编码结果必须与契约样例同形");
    }

    #[test]
    fn the_contract_result_round_trips() {
        let fixture = contract();
        let expected = &fixture["result"];
        let value = expected["value"].clone();

        let encoded = encode_result(value.clone()).unwrap();
        let as_value: Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(&as_value, expected, "编码结果必须与契约样例同形");

        assert_eq!(
            decode_reply(&encoded).unwrap(),
            PluginQueryReply::Result { value }
        );
        assert_eq!(
            decode_reply(&frame_of(expected)).unwrap(),
            PluginQueryReply::Result {
                value: expected["value"].clone()
            }
        );
    }

    #[test]
    fn the_contract_error_round_trips() {
        let fixture = contract();
        let expected = &fixture["error"];
        let reason = expected["error"]
            .as_str()
            .expect("契约错误帧必须带 error")
            .to_string();

        let encoded = encode_error(reason.clone()).unwrap();
        let as_value: Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(&as_value, expected, "编码结果必须与契约样例同形");

        assert_eq!(
            decode_reply(&encoded).unwrap(),
            PluginQueryReply::Error {
                error: reason.clone()
            }
        );
        assert_eq!(
            decode_reply(&frame_of(expected)).unwrap(),
            PluginQueryReply::Error { error: reason }
        );
    }

    #[test]
    fn encoded_frames_match_the_documented_wire_shape() {
        // 钉住线上形状：语义上与既有手写生产方等价（消费方按 key 查值解析，
        // 不依赖键序），但键序由本 crate 统一稳定（type 在首、其余按声明序，
        // 而非 json!() 的字母序），便于夹具与日志对照。
        assert_eq!(
            encode_request("board.list", json!({"project": "/tmp/demo"})).unwrap(),
            b"{\"type\":\"plugin.query\",\"method\":\"board.list\",\"params\":{\"project\":\"/tmp/demo\"}}\n"
        );
        assert_eq!(
            encode_result(json!({"cards": []})).unwrap(),
            b"{\"type\":\"plugin.result\",\"value\":{\"cards\":[]}}\n"
        );
        assert_eq!(
            encode_error("board locked").unwrap(),
            b"{\"type\":\"plugin.error\",\"error\":\"board locked\"}\n"
        );
    }

    #[test]
    fn a_frame_over_the_limit_is_refused_before_parsing() {
        // 超限帧的内容无关紧要：长度检查必须先于解析，否则 1 MiB 垃圾会先被解析。
        let oversized = vec![b'x'; MAX_FRAME_BYTES + 1];
        assert_frame_too_large(decode_request(&oversized), oversized.len());
        assert_frame_too_large(decode_reply(&oversized), oversized.len());

        // 编码方向同样设防：超限的成品帧不交给对端。
        let huge = "x".repeat(MAX_FRAME_BYTES);
        for result in [
            encode_request("m", json!({ "blob": huge })),
            encode_result(json!({ "blob": huge })),
            encode_error(huge),
        ] {
            match result {
                Err(WireError::FrameTooLarge { actual, limit }) => {
                    assert!(actual > MAX_FRAME_BYTES);
                    assert_eq!(limit, MAX_FRAME_BYTES);
                }
                other => panic!("expected FrameTooLarge, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_frame_exactly_at_the_limit_passes_the_length_check() {
        // 边界是闭区间：`<= MAX_FRAME_BYTES` 放行（编码同理）。全空格帧应被
        // 交给 JSON 解析并报 InvalidJson，而不是 FrameTooLarge。
        let boundary = vec![b' '; MAX_FRAME_BYTES];
        assert!(matches!(
            decode_request(&boundary),
            Err(WireError::InvalidJson(_))
        ));
        assert!(matches!(
            decode_reply(&boundary),
            Err(WireError::InvalidJson(_))
        ));
    }

    #[test]
    fn an_empty_frame_is_rejected() {
        for empty in [b"".as_slice(), b"\n", b"\r\n", b"\r", b"\n\r\n"] {
            assert_eq!(decode_request(empty), Err(WireError::EmptyFrame));
            assert_eq!(decode_reply(empty), Err(WireError::EmptyFrame));
        }
    }

    #[test]
    fn crlf_line_endings_are_trimmed() {
        let mut crlf = serde_json::to_vec(&contract()["request"]).unwrap();
        crlf.extend_from_slice(b"\r\n");
        let (method, params) = decode_request(&crlf).unwrap();
        assert_eq!(method, "board.list");
        assert_eq!(params, json!({"project": "/tmp/demo"}));
    }

    #[test]
    fn an_unknown_type_tag_is_refused() {
        // 未知 `type` 只能是「不是这套信封」——它连 JSON 都是合法的。
        let unknown_request = br#"{"type":"plugin.unknown","method":"m"}"#;
        assert!(matches!(
            decode_request(unknown_request),
            Err(WireError::UnexpectedEnvelope(_))
        ));
        // 应答方向互相是对方的未知标签：请求帧不能当应答解。
        assert!(matches!(
            decode_reply(br#"{"type":"plugin.query","method":"m"}"#),
            Err(WireError::UnexpectedEnvelope(_))
        ));
        assert!(matches!(
            decode_request(br#"{"type":"plugin.result","value":null}"#),
            Err(WireError::UnexpectedEnvelope(_))
        ));
    }

    #[test]
    fn non_json_is_invalid_json() {
        for body in [b"not json".as_slice(), b"{", b"{\"type\": }"] {
            assert!(matches!(
                decode_request(body),
                Err(WireError::InvalidJson(_))
            ));
            assert!(matches!(decode_reply(body), Err(WireError::InvalidJson(_))));
        }
    }

    #[test]
    fn missing_params_defaults_to_null() {
        let (method, params) =
            decode_request(br#"{"type":"plugin.query","method":"board.list"}"#).unwrap();
        assert_eq!(method, "board.list");
        assert_eq!(params, Value::Null);

        // 显式 null 与缺失同义。
        let (_, explicit) =
            decode_request(br#"{"type":"plugin.query","method":"m","params":null}"#).unwrap();
        assert_eq!(explicit, Value::Null);
    }

    #[test]
    fn an_envelope_missing_its_payload_field_is_refused() {
        assert!(matches!(
            decode_request(br#"{"type":"plugin.query"}"#),
            Err(WireError::UnexpectedEnvelope(_))
        ));
        assert!(matches!(
            decode_reply(br#"{"type":"plugin.result"}"#),
            Err(WireError::UnexpectedEnvelope(_))
        ));
        assert!(matches!(
            decode_reply(br#"{"type":"plugin.error"}"#),
            Err(WireError::UnexpectedEnvelope(_))
        ));
        assert!(matches!(
            decode_reply(br#"{"hello":"world"}"#),
            Err(WireError::UnexpectedEnvelope(_))
        ));
    }

    #[test]
    fn errors_display_and_are_std_errors() {
        let cases = [
            (
                WireError::FrameTooLarge {
                    actual: 2_000_000,
                    limit: 1_048_576,
                },
                "2000000 bytes",
            ),
            (WireError::EmptyFrame, "empty"),
            (
                WireError::InvalidJson("boom".into()),
                "not valid JSON: boom",
            ),
            (
                WireError::UnexpectedEnvelope("nope".into()),
                "not a valid plugin envelope: nope",
            ),
        ];
        for (error, needle) in cases {
            let rendered = error.to_string();
            assert!(
                rendered.contains(needle),
                "{rendered:?} should mention {needle:?}"
            );
            let as_std: &dyn std::error::Error = &error;
            assert!(!as_std.to_string().is_empty());
        }
    }
}
