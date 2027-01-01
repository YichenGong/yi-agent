//! `chatgptAuth/*` 域：ChatGPT 订阅 OAuth 的登录、状态与模型目录（spec §4.5）。
//!
//! 六个方法全部受 `chatgpt_subscription_oauth` 实验开关门控，且**先查开关再查
//! 权限**：开关关闭时方法在这条连接上「不存在」（`-32601`），客户端据此把整块
//! UI 藏掉，不需要任何权限判断。
//!
//! 本模块不碰令牌：凭证、刷新与 PKCE 都在 `yi_agent_runtime::chatgpt_oauth` 的
//! [`ChatgptTokenManager`] 里，这里只把 RPC 参数翻译成对它的调用，再把它的脱敏
//! 结果装成响应结构体。所有路径都不回传 access_token / refresh_token / id_token
//! / code_verifier —— 响应结构体里根本没有这些字段。
//!
//! 分派逻辑收在 [`dispatch`]：只吃一个 `&ChatgptTokenManager` 和一个 `bool`，
//! 不依赖完整 [`AppState`]。这样单测能直接驱动全部六个方法（管理器用
//! `with_callback_port(0)` 的临时端口、端点指向不可达的本地地址），不必起
//! 传输层、也不必抢产品端口 1455。

use serde::Serialize;
use serde_json::Value;
use yi_agent_runtime::chatgpt_oauth::ChatgptTokenManager;

use crate::protocol::{
    ChatgptAuthStatusResult, ChatgptLoginCancelResult, ChatgptLoginStartResult,
    ChatgptLogoutResult, ChatgptModelsResult, RequestEnvelope, RequestId, RpcError, Scope,
};
use crate::rpc::{AppState, Flow};

/// 开关关闭时的 `-32601` 文案。spec §4.5 允许 `-32601` 或专用码；这里沿用
/// 「方法不存在」语义——前端只要看错误码就能判定整块能力不可用。
pub(crate) const DISABLED_MESSAGE: &str = "chatgpt_subscription_oauth is disabled";

/// 方法对连接权限的要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    /// 只读（`Observe` 足够）：状态查询与模型目录。
    Read,
    /// 改状态（需要 `Control`）：登录/取消/提交回调/退出登录。
    Control,
}

/// `chatgptAuth/*` 的方法表：认不出就 `None`（交回 `serve()` 的兜底）。
fn access_for(method: &str) -> Option<Access> {
    match method {
        "chatgptAuth/status" | "chatgptAuth/models" => Some(Access::Read),
        "chatgptAuth/loginStart"
        | "chatgptAuth/loginSubmitCallback"
        | "chatgptAuth/loginCancel"
        | "chatgptAuth/logout" => Some(Access::Control),
        _ => None,
    }
}

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    let method = req.method.as_str();
    let Some(access) = access_for(method) else {
        return Ok(Flow::Unknown);
    };
    let gate_enabled =
        crate::feature_gates::is_enabled(Some(state.chatgpt_subscription_oauth_gate));
    // 权限门在开关之后：开关关闭时无论调用方是什么权限都回 `-32601`，客户端
    // 因此不必先升级权限才发现能力不存在。开关开启时，改状态的方法与
    // `model/upsert` 同档（需要 `Control`）；只读方法只需连接的 `Observe` 底限。
    if gate_enabled
        && access == Access::Control
        && !state.require_scope(&id, Scope::Control).await?
    {
        return Ok(Flow::Continue);
    }
    match dispatch(
        state.chatgpt_token_manager.as_ref(),
        method,
        &req.params,
        gate_enabled,
    )
    .await
    {
        Some(outcome) => state.respond(id, outcome).await?,
        None => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

pub(crate) async fn dispatch(
    manager: &ChatgptTokenManager,
    method: &str,
    params: &Value,
    gate_enabled: bool,
) -> Option<Result<Value, RpcError>> {
    // 方法表之外的请求不归本域：返回 `None`，交回 `serve()` 的兜底。
    access_for(method)?;
    // 开关门在**任何**其它判断之前：关闭时方法于这条连接上「不存在」。
    if !gate_enabled {
        return Some(Err(RpcError::method_not_found(DISABLED_MESSAGE)));
    }
    Some(match method {
        "chatgptAuth/status" => to_value(&ChatgptAuthStatusResult::from(manager.status().await)),
        "chatgptAuth/loginStart" => match manager.start_login().await {
            Ok(outcome) => to_value(&ChatgptLoginStartResult::from(outcome)),
            // `start_login` 的错误来自端口绑定或 UUID 生成，不含令牌材料
            // （PKCE verifier 与 state 只留在管理器的待完成登录里）。
            Err(error) => Err(RpcError::internal(format!(
                "无法发起 ChatGPT 登录: {error}"
            ))),
        },
        "chatgptAuth/loginSubmitCallback" => submit_callback(manager, params).await,
        "chatgptAuth/loginCancel" => {
            let session_id = match params.get("session_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => Some(id.clone()),
                // 给了非字符串：这是调用形状错（-32602），不是「没给」。
                Some(_) => {
                    return Some(Err(RpcError::invalid_params(
                        "`session_id` must be a string or null",
                    )));
                }
            };
            to_value(&ChatgptLoginCancelResult {
                cancelled: manager.cancel_login(session_id.as_deref()).await,
            })
        }
        "chatgptAuth/logout" => to_value(&ChatgptLogoutResult {
            logged_out: manager.logout().await,
        }),
        "chatgptAuth/models" => to_value(&ChatgptModelsResult::from(manager.list_models().await)),
        // `access_for` 已把方法表钉死，故上面必然命中；这条只为穷尽匹配。
        _ => return None,
    })
}

/// `chatgptAuth/loginSubmitCallback`：校验参数形状 → 交管理器换码。
///
/// 管理器的拒绝（回调里没有授权码 / `state` 不匹配 / 会话对不上 / 换码失败）
/// 一律回 `-32602` 并把它的文案透出去——这些都是「这次提交的输入不对」，用户
/// 可以改粘贴内容再试。上游错误文本已由 `yi-agent-llm` 侧脱敏（`code` /
/// `code_verifier` 不在其中）。
async fn submit_callback(manager: &ChatgptTokenManager, params: &Value) -> Result<Value, RpcError> {
    let session_id = required_string(params, "session_id")?;
    let callback_input = required_string(params, "callback_input")?;
    match manager.submit_callback(&session_id, &callback_input).await {
        Ok(status) => to_value(&ChatgptAuthStatusResult::from(status)),
        Err(error) => Err(RpcError::invalid_params(format!(
            "ChatGPT 回调未被接受: {error}"
        ))),
    }
}

/// 必填字符串参数：缺失 / `null` / 非字符串 → `-32602`。
fn required_string(params: &Value, field: &str) -> Result<String, RpcError> {
    params
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            RpcError::invalid_params(format!("`{field}` is required and must be a string"))
        })
}

/// 响应结构体 → JSON 值。`Serialize` 失败（理论上不可能）回 `-32603`，绝不 panic。
fn to_value<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value)
        .map_err(|error| RpcError::internal(format!("无法序列化 chatgptAuth 响应: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    /// 一个绝不联网的管理器：端点指向不可达的本地地址，回调端口交给内核分配
    /// （`0` = 临时端口），因此既不会打真实上游，也不会抢产品端口 1455。
    fn manager(dir: &Path) -> ChatgptTokenManager {
        ChatgptTokenManager::with_endpoints(
            dir.to_path_buf(),
            "http://127.0.0.1:1/oauth/token".to_string(),
            "http://127.0.0.1:1/backend-api/codex".to_string(),
        )
        .with_callback_port(0)
    }

    /// 调一次分派；`None`（未知方法）与 `Ok` 都直接 panic —— 每个用例都期望
    /// 这一轮分派自己给出结论。
    async fn call(
        manager: &ChatgptTokenManager,
        method: &str,
        params: Value,
        gate_enabled: bool,
    ) -> Result<Value, RpcError> {
        dispatch(manager, method, &params, gate_enabled)
            .await
            .unwrap_or_else(|| panic!("`{method}` must be handled by the chatgptAuth domain"))
    }

    /// 开关关闭：六个方法都必须回 `-32601`，且文案点名开关名（前端要靠它判断
    /// 「是这块能力被关了」而不是「方法名打错了」）。
    #[tokio::test]
    async fn chatgpt_auth_gate_off_rejects_all_six_methods() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        for (method, params) in [
            ("chatgptAuth/status", json!({})),
            ("chatgptAuth/loginStart", json!({})),
            (
                "chatgptAuth/loginSubmitCallback",
                json!({ "session_id": "s", "callback_input": "c" }),
            ),
            ("chatgptAuth/loginCancel", json!({ "session_id": "s" })),
            ("chatgptAuth/logout", json!({})),
            ("chatgptAuth/models", json!({})),
        ] {
            let error = call(&manager, method, params, false)
                .await
                .expect_err("gate off must reject");
            assert_eq!(error.code, -32601, "{method}: must be method-not-found");
            assert!(
                error.message.contains("chatgpt_subscription_oauth"),
                "{method}: the message must name the flag, got {:?}",
                error.message
            );
        }
    }

    /// 认不出的方法交回 `serve()`：返回 `None`，绝不在这里编造响应。
    #[tokio::test]
    async fn chatgpt_auth_unknown_method_is_delegated() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        for method in ["chatgptAuth/bogus", "chatgptauth/status", "model/list"] {
            assert!(
                dispatch(&manager, method, &json!({}), true).await.is_none(),
                "`{method}` must not be handled by the chatgptAuth domain"
            );
        }
    }

    /// 全新实例目录（没有凭证文件）：未登录、`logged_out`、无待完成登录。
    #[tokio::test]
    async fn chatgpt_auth_status_on_a_fresh_home_reports_logged_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        let status = call(&manager, "chatgptAuth/status", json!({}), true)
            .await
            .unwrap();
        assert_eq!(status["logged_in"], json!(false));
        assert_eq!(status["token_state"], json!("logged_out"));
        assert_eq!(status["login_pending"], json!(false));
        // 未登录时这些键仍然在，值是 null（TS 侧 `?` 可选可空，但线上恒发）。
        for key in ["email", "account_id_masked", "plan_type", "reauth_reason"] {
            assert!(status.get(key).is_some(), "`{key}` must be present");
            assert!(
                status[key].is_null(),
                "`{key}` must be null when logged out"
            );
        }
    }

    /// 没登录过就退出：没有凭证文件可删 → `logged_out: false`。
    #[tokio::test]
    async fn chatgpt_auth_logout_without_credentials_reports_false() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        let out = call(&manager, "chatgptAuth/logout", json!({}), true)
            .await
            .unwrap();
        assert_eq!(out, json!({ "logged_out": false }));
    }

    /// 没有进行中的登录时取消 → `cancelled: false`（不是错误）。
    #[tokio::test]
    async fn chatgpt_auth_login_cancel_without_pending_login_reports_false() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        for params in [
            json!({}),
            json!({ "session_id": "nope" }),
            json!({ "session_id": null }),
        ] {
            let out = call(&manager, "chatgptAuth/loginCancel", params, true)
                .await
                .unwrap();
            assert_eq!(out, json!({ "cancelled": false }));
        }
    }

    /// `loginStart` 生成的 authorize URL 必须是 PKCE S256 授权码流程：带
    /// `client_id` / `response_type=code` / `code_challenge_method=S256` /
    /// `state`；随后 `loginCancel` 用该 session id 必须真的取消并放掉端口。
    #[tokio::test]
    async fn chatgpt_auth_login_start_builds_pkce_url_and_cancel_cleans_up() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        let started = call(&manager, "chatgptAuth/loginStart", json!({}), true)
            .await
            .unwrap();
        let session_id = started["session_id"]
            .as_str()
            .expect("session_id must be a string");
        assert!(!session_id.is_empty(), "session_id must not be empty");
        let auth_url = started["auth_url"]
            .as_str()
            .expect("auth_url must be a string");
        assert!(
            auth_url.starts_with("https://auth.openai.com/oauth/authorize?"),
            "unexpected authorize URL: {auth_url}"
        );
        for needle in [
            "code_challenge_method=S256",
            "response_type=code",
            "client_id=app_EMoamEEZ73f0CkXaXp7hrann",
            "state=",
        ] {
            assert!(
                auth_url.contains(needle),
                "authorize URL must contain `{needle}`: {auth_url}"
            );
        }
        // 临时期端口绑得上，故 `callback_listening` 应为 true；这里只断言它是
        // 布尔值（环境可能不允许绑端口，那样就是 false 走手动粘贴路径）。
        assert!(started["callback_listening"].is_boolean());

        // 进行中：`status` 必须看得见 `login_pending`。
        let pending = call(&manager, "chatgptAuth/status", json!({}), true)
            .await
            .unwrap();
        assert_eq!(pending["login_pending"], json!(true));

        let cancelled = call(
            &manager,
            "chatgptAuth/loginCancel",
            json!({ "session_id": session_id }),
            true,
        )
        .await
        .unwrap();
        assert_eq!(cancelled, json!({ "cancelled": true }));

        // 取消后端口要还回去、待完成登录要清掉。
        let after = call(&manager, "chatgptAuth/status", json!({}), true)
            .await
            .unwrap();
        assert_eq!(after["login_pending"], json!(false));
        assert_eq!(
            call(&manager, "chatgptAuth/loginCancel", json!({}), true)
                .await
                .unwrap(),
            json!({ "cancelled": false }),
            "the cancelled session must not be cancellable twice"
        );
    }

    /// `loginCancel` 带错 session id 不得取消别人的会话。
    #[tokio::test]
    async fn chatgpt_auth_login_cancel_with_a_foreign_session_keeps_the_pending_login() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        let started = call(&manager, "chatgptAuth/loginStart", json!({}), true)
            .await
            .unwrap();
        assert!(started["session_id"].is_string());

        let out = call(
            &manager,
            "chatgptAuth/loginCancel",
            json!({ "session_id": "someone-else" }),
            true,
        )
        .await
        .unwrap();
        assert_eq!(out, json!({ "cancelled": false }));

        let pending = call(&manager, "chatgptAuth/status", json!({}), true)
            .await
            .unwrap();
        assert_eq!(pending["login_pending"], json!(true));

        // 收尾：放掉监听端口。
        manager.cancel_login(None).await;
    }

    /// `loginSubmitCallback` 参数缺失 → `-32602`；state 不匹配 → 错误，且**一个
    /// 字节都不落盘**（没有凭证文件）。
    #[tokio::test]
    async fn chatgpt_auth_login_submit_callback_requires_params_and_rejects_bad_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());

        for params in [
            json!({}),
            json!({ "session_id": "s" }),
            json!({ "callback_input": "code=abc" }),
            json!({ "session_id": 1, "callback_input": "c" }),
        ] {
            let error = call(&manager, "chatgptAuth/loginSubmitCallback", params, true)
                .await
                .expect_err("missing or mistyped params must be rejected");
            assert_eq!(error.code, -32602, "must be invalid-params");
        }

        let started = call(&manager, "chatgptAuth/loginStart", json!({}), true)
            .await
            .unwrap();
        let session_id = started["session_id"].as_str().unwrap().to_string();

        let error = call(
            &manager,
            "chatgptAuth/loginSubmitCallback",
            json!({
                "session_id": session_id,
                "callback_input": "http://localhost:1455/auth/callback?code=abc&state=not-the-state",
            }),
            true,
        )
        .await
        .expect_err("a mismatched state must be rejected");
        assert_eq!(error.code, -32602, "bad callback input is invalid params");

        let creds = yi_agent_runtime::chatgpt_oauth::credentials_path(dir.path());
        assert!(
            !creds.exists(),
            "a rejected callback must not write credentials: {}",
            creds.display()
        );

        // 进行中的登录保留（用户可以重贴），收尾时放掉端口。
        let pending = call(&manager, "chatgptAuth/status", json!({}), true)
            .await
            .unwrap();
        assert_eq!(pending["login_pending"], json!(true));
        manager.cancel_login(None).await;
    }

    /// 未登录时拉模型目录：不发网络请求，直接回内置回退清单（6 条，`is_fallback`）。
    #[tokio::test]
    async fn chatgpt_auth_models_logged_out_falls_back_to_the_builtin_slugs() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        let out = call(&manager, "chatgptAuth/models", json!({}), true)
            .await
            .unwrap();
        assert_eq!(out["is_fallback"], json!(true));
        let models = out["models"].as_array().expect("models must be an array");
        let slugs: Vec<&str> = models
            .iter()
            .map(|m| m["slug"].as_str().expect("slug must be a string"))
            .collect();
        assert_eq!(
            slugs,
            vec![
                "gpt-5.3-codex",
                "gpt-5.2-codex",
                "gpt-5.2",
                "gpt-5.1-codex",
                "gpt-5.1-codex-mini",
                "gpt-5",
            ]
        );
        // 每条都带齐 TS 侧声明的字段（`description` / `context_window` 可空但恒发）。
        for model in models {
            assert!(model["display_name"].is_string());
            assert!(model["priority"].is_number());
            assert!(model.get("description").is_some());
            assert!(model.get("context_window").is_some());
        }
    }

    /// 响应里绝不允许出现任何令牌材料（防御性回归：以后有人图省事往里塞字段）。
    #[tokio::test]
    async fn chatgpt_auth_responses_never_carry_token_material() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = manager(dir.path());
        for method in [
            "chatgptAuth/status",
            "chatgptAuth/logout",
            "chatgptAuth/loginCancel",
            "chatgptAuth/models",
        ] {
            let value = call(&manager, method, json!({}), true).await.unwrap();
            let text = value.to_string();
            for needle in ["access_token", "refresh_token", "id_token", "code_verifier"] {
                assert!(
                    !text.contains(needle),
                    "`{method}` response must not carry `{needle}`: {text}"
                );
            }
        }
    }
}
