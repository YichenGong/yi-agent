//! OAuth PKCE（S256）、authorize URL 与回调输入解析。
//!
//! 本模块只做纯计算：不碰磁盘、不发网络请求，因此每个分支都能单独测。

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// OAuth 授权端点（spec §4.2.1）。
pub const AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
/// OAuth 令牌端点（换码与刷新共用）。
pub const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
/// Public client id：Codex / ChatGPT 订阅的公开客户端，没有 client secret。
pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// 固定回调地址。监听端口被占用时才退化成手动粘贴。
pub const REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
/// 需要 `offline_access` 才能拿到可轮换的 `refresh_token`。
pub const SCOPE: &str = "openid profile email offline_access";
/// 订阅后端的默认 Base URL（推理与模型目录共用）。
pub const DEFAULT_API_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
/// 模型目录请求的默认 `client_version`。
pub const DEFAULT_CLIENT_VERSION: &str = "0.153.4";

/// PKCE `code_verifier` 的随机字节数：32 字节 base64url 正好 43 字符，
/// 落在 RFC 7636 要求的 43..=128 之间，且不出现需要转义的字符。
const VERIFIER_RANDOM_BYTES: usize = 32;

/// `state` 的随机字节数（spec §4.2.1：32 字节随机 base64url）。
const STATE_RANDOM_BYTES: usize = 32;

/// 生成 PKCE `code_verifier`（43 字符 base64url，熵来自 OS 随机源）。
pub fn generate_code_verifier() -> String {
    URL_SAFE_NO_PAD.encode(os_random_bytes(VERIFIER_RANDOM_BYTES))
}

/// 生成一次性的 `state`，用来把回调绑定到发起的这次登录。
pub fn generate_state() -> String {
    URL_SAFE_NO_PAD.encode(os_random_bytes(STATE_RANDOM_BYTES))
}

/// S256 挑战：`base64url_nopad(sha256(verifier))`。
pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// 构造 spec §4.2.1 的 authorize URL（固定回调地址）。
pub fn build_authorize_url(code_challenge: &str, state: &str) -> String {
    build_authorize_url_with_redirect(code_challenge, state, REDIRECT_URI)
}

/// 构造 authorize URL，回调地址由调用方给定。
///
/// 产品路径永远是 [`REDIRECT_URI`]；注入点只为「监听端口被占用 / 测试用临时端口」
/// 这两种情况存在，且参数集合与 spec §4.2.1 完全一致。
pub fn build_authorize_url_with_redirect(
    code_challenge: &str,
    state: &str,
    redirect_uri: &str,
) -> String {
    let query = [
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", redirect_uri),
        ("scope", SCOPE),
        ("code_challenge", code_challenge),
        ("code_challenge_method", "S256"),
        ("state", state),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "codex_cli_rs"),
    ]
    .iter()
    .map(|(key, value)| {
        format!(
            "{}={}",
            percent_encode_query_component(key),
            percent_encode_query_component(value)
        )
    })
    .collect::<Vec<_>>()
    .join("&");
    format!("{AUTHORIZE_URL}?{query}")
}

/// 用户粘贴（或回调拿到）的授权码与 state。
///
/// `code` 是一次性凭据：`Debug` 手写实现把它脱敏，避免被顺手打进日志。
#[derive(Clone, PartialEq, Eq)]
pub struct CallbackInput {
    pub code: String,
    pub state: Option<String>,
}

impl std::fmt::Debug for CallbackInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackInput")
            .field("code", &"<redacted>")
            .field("state", &self.state)
            .finish()
    }
}

/// 解析回调输入，支持四种粘贴形态：
///
/// 1. 完整回调 URL：`http://localhost:1455/auth/callback?code=...&state=...`；
/// 2. `code#state`；
/// 3. 查询串：`code=...&state=...`；
/// 4. 裸 `code`。
///
/// 错误信息只描述缺什么，**绝不回显输入本身**（里面是授权码）。
pub fn parse_callback_input(input: &str) -> Result<CallbackInput, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("回调输入为空：请粘贴完整的回调链接或授权码".to_string());
    }

    // 1. 完整 URL：参数在查询串里（个别中间页会把 `code#state` 塞进片段）。
    if trimmed.contains("://") {
        let url = url::Url::parse(trimmed).map_err(|_| "回调链接无法解析".to_string())?;
        let (mut code, mut state) = code_and_state_from_query(url.query());
        if code.is_none() {
            let (fragment_code, fragment_state) = match url.fragment() {
                Some(fragment) => split_code_hash_state(fragment),
                None => (None, None),
            };
            code = fragment_code;
            if state.is_none() {
                state = fragment_state;
            }
        }
        return code
            .map(|code| CallbackInput { code, state })
            .ok_or_else(|| "回调链接里没有 code 参数".to_string());
    }

    // 2. `code#state`
    if let Some((code, state)) = trimmed.split_once('#') {
        let code = code.trim();
        if code.is_empty() {
            return Err("回调输入里没有授权码".to_string());
        }
        return Ok(CallbackInput {
            code: code.to_string(),
            state: non_empty(state),
        });
    }

    // 3. 查询串：`code=...&state=...`（允许带前导 `?`）。
    if trimmed.contains("code=") {
        let query = trimmed.strip_prefix('?').unwrap_or(trimmed);
        let (code, state) = code_and_state_from_query(Some(query));
        return code
            .map(|code| CallbackInput { code, state })
            .ok_or_else(|| "回调输入里没有 code 参数".to_string());
    }

    // 明显是查询串但连 `code=` 都没有（`?state=...` 也算）：不要把它当授权码
    // 发给上游。
    if trimmed.starts_with('?') || (trimmed.contains('&') && trimmed.contains('=')) {
        return Err("回调输入里没有 code 参数".to_string());
    }

    // 4. 裸授权码。
    Ok(CallbackInput {
        code: trimmed.to_string(),
        state: None,
    })
}

/// 从 `code#state` 里拆出两段（任一段可为空）。
fn split_code_hash_state(fragment: &str) -> (Option<String>, Option<String>) {
    match fragment.split_once('#') {
        Some((code, state)) => (non_empty(code), non_empty(state)),
        None => (non_empty(fragment), None),
    }
}

/// 从查询串里取 `code` 与 `state`，重复出现时取第一个非空值。
fn code_and_state_from_query(query: Option<&str>) -> (Option<String>, Option<String>) {
    let mut code = None;
    let mut state = None;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        let slot = match key.as_ref() {
            "code" => &mut code,
            "state" => &mut state,
            _ => continue,
        };
        if slot.is_none() {
            *slot = non_empty(&value);
        }
    }
    (code, state)
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 查询串取值编码：只保留 unreserved 字符，其余按 `%XX` 转义（空格是 `%20`
/// 而不是 `+`，这样 authorize URL 在不同解析器下含义一致）。
fn percent_encode_query_component(value: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(*byte));
            }
            _ => {
                // Writing into a String cannot fail.
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// OS 随机源。优先 `/dev/urandom`；拿不到时退到 `uuid` v4（同样由 getrandom
/// 供熵），保证永远不会返回可预测的 verifier。
fn os_random_bytes(len: usize) -> Vec<u8> {
    #[cfg(unix)]
    {
        if let Some(bytes) = read_dev_urandom(len) {
            return bytes;
        }
    }

    let mut out = Vec::with_capacity(len + 16);
    while out.len() < len {
        out.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    out.truncate(len);
    out
}

#[cfg(unix)]
fn read_dev_urandom(len: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;

    let mut file = std::fs::File::open("/dev/urandom").ok()?;
    let mut bytes = vec![0u8; len];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- PKCE 向量与随机源 --------------------------------------------------

    /// RFC 7636 附录 B 的官方向量：挑战值算法一旦偏离，登录会被上游直接拒。
    #[test]
    fn rfc7636_appendix_b_vector_matches() {
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn generated_verifier_is_long_enough_and_url_safe() {
        let first = generate_code_verifier();
        let second = generate_code_verifier();
        assert!(
            first.len() >= 43,
            "RFC 7636 requires at least 43 chars: {} ({first})",
            first.len()
        );
        assert!(first.len() <= 128, "verifier must stay under 128 chars");
        assert!(
            first
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')),
            "verifier must be unreserved: {first}"
        );
        assert_ne!(first, second, "each login needs a fresh verifier");
    }

    #[test]
    fn generated_state_is_32_random_bytes_and_unique() {
        let first = generate_state();
        let second = generate_state();
        let decoded = URL_SAFE_NO_PAD.decode(first.as_bytes()).unwrap();
        assert_eq!(decoded.len(), 32);
        assert_ne!(first, second);
    }

    // ---- Authorize URL -----------------------------------------------------

    #[test]
    fn authorize_url_carries_every_required_parameter() {
        let url = build_authorize_url("challenge_1", "state_1");
        assert!(
            url.starts_with("https://auth.openai.com/oauth/authorize?"),
            "{url}"
        );

        let parsed = url::Url::parse(&url).unwrap();
        let params: std::collections::HashMap<String, String> =
            parsed.query_pairs().into_owned().collect();
        assert_eq!(
            params.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(
            params.get("client_id").map(String::as_str),
            Some("app_EMoamEEZ73f0CkXaXp7hrann")
        );
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some("http://localhost:1455/auth/callback")
        );
        assert_eq!(
            params.get("scope").map(String::as_str),
            Some("openid profile email offline_access")
        );
        assert_eq!(
            params.get("code_challenge").map(String::as_str),
            Some("challenge_1")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(params.get("state").map(String::as_str), Some("state_1"));
        assert_eq!(
            params.get("id_token_add_organizations").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            params.get("codex_cli_simplified_flow").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            params.get("originator").map(String::as_str),
            Some("codex_cli_rs")
        );
        // 参数集合必须与 spec §4.2.1 完全一致，多一个少一个都是协议风险。
        assert_eq!(params.len(), 10, "unexpected extra params: {params:?}");
    }

    #[test]
    fn authorize_url_accepts_an_injected_redirect_uri() {
        let url = build_authorize_url_with_redirect(
            "challenge_1",
            "state_1",
            "http://localhost:54321/auth/callback",
        );
        let parsed = url::Url::parse(&url).unwrap();
        let redirect = parsed
            .query_pairs()
            .find(|(key, _)| key == "redirect_uri")
            .map(|(_, value)| value.into_owned());
        assert_eq!(
            redirect.as_deref(),
            Some("http://localhost:54321/auth/callback")
        );
    }

    // ---- 回调输入解析 -------------------------------------------------------

    #[test]
    fn parses_a_full_callback_url() {
        let input = "http://localhost:1455/auth/callback?code=code_1&state=state_1";
        let parsed = parse_callback_input(input).unwrap();
        assert_eq!(parsed.code, "code_1");
        assert_eq!(parsed.state.as_deref(), Some("state_1"));
    }

    #[test]
    fn parses_a_full_callback_url_without_state() {
        let input = "http://localhost:1455/auth/callback?code=code_1";
        let parsed = parse_callback_input(input).unwrap();
        assert_eq!(parsed.code, "code_1");
        assert_eq!(parsed.state, None);
    }

    #[test]
    fn parses_code_hash_state() {
        let parsed = parse_callback_input("code_1#state_1").unwrap();
        assert_eq!(parsed.code, "code_1");
        assert_eq!(parsed.state.as_deref(), Some("state_1"));

        // `code#` 的空 state 当作没给。
        let parsed = parse_callback_input("code_1#").unwrap();
        assert_eq!(parsed.code, "code_1");
        assert_eq!(parsed.state, None);
    }

    #[test]
    fn parses_a_bare_query_string() {
        let parsed = parse_callback_input("code=code_1&state=state_1").unwrap();
        assert_eq!(parsed.code, "code_1");
        assert_eq!(parsed.state.as_deref(), Some("state_1"));

        let parsed = parse_callback_input("?code=code_1&state=state_1").unwrap();
        assert_eq!(parsed.code, "code_1");
        assert_eq!(parsed.state.as_deref(), Some("state_1"));
    }

    #[test]
    fn parses_a_bare_code() {
        let parsed = parse_callback_input("  code_1  ").unwrap();
        assert_eq!(parsed.code, "code_1");
        assert_eq!(parsed.state, None);
    }

    #[test]
    fn percent_encoded_values_are_decoded() {
        let parsed = parse_callback_input(
            "http://localhost:1455/auth/callback?code=a%2Fb%3D%3D&state=s%201",
        )
        .unwrap();
        assert_eq!(parsed.code, "a/b==");
        assert_eq!(parsed.state.as_deref(), Some("s 1"));
    }

    #[test]
    fn empty_or_codeless_input_is_rejected_without_echoing_it() {
        for input in [
            "",
            "   ",
            "http://localhost:1455/auth/callback?state=state_1",
            "http://localhost:1455/auth/callback",
            "code=&state=state_1",
            "state=state_1&foo=1",
            "http://localhost:1455/auth/callback?code_secret=1",
        ] {
            let error = parse_callback_input(input)
                .expect_err(&format!("input {input:?} must be rejected"));
            let rendered = error.to_string();
            assert!(
                !rendered.contains("state_1") && !rendered.contains("code_secret"),
                "parse error must not echo the input: {rendered}"
            );
        }
    }

    #[test]
    fn a_query_string_without_a_code_is_rejected() {
        for input in ["?state=state_1", "?code_secret=1", "?a=1&b=2"] {
            let error = parse_callback_input(input)
                .expect_err(&format!("input {input:?} must be rejected"));
            let rendered = error.to_string();
            assert!(
                !rendered.contains("state_1") && !rendered.contains("code_secret"),
                "parse error must not echo the input: {rendered}"
            );
        }
    }

    #[test]
    fn debug_of_parsed_callback_redacts_the_code() {
        let parsed = parse_callback_input("code_secret#state_1").unwrap();
        let rendered = format!("{parsed:?}");
        assert!(
            !rendered.contains("code_secret"),
            "authorization code leaked: {rendered}"
        );
        assert!(rendered.contains("state_1"), "{rendered}");
    }
}
