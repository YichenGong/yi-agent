//! `onboarding/*` 域：RPC 分派与首次安装引导同处一文件。路径可注入，测试不碰
//! 真实 HOME。
//!
//! 与 `rpc::model` 同类：把 `method` + `params` 翻成对 runtime 引导模块的调用。

use serde_json::{Value, json};
use std::path::Path;
use yi_agent_runtime::config::RuntimeConfig;

use crate::protocol::{RequestEnvelope, RequestId, RpcError, Scope};
use crate::rpc::{AppState, Flow};

/// 处理本域的一个 RPC 请求。
///
/// 返回 [`Flow::Continue`] 表示「本域已应答,主循环回到下一轮」(等价于搬移前臂
/// 里的 `continue`);[`Flow::Unknown`] 表示方法不在本域内,交回 `serve()` 的原始
/// dispatch(走既有的 `method_not_found`),响应形状与搬移前一致。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        // 首次安装引导。与 `model/*` 同档:`onboarding/status` 只读
        // (Observe);apply/dismiss/test 都触及密钥或落盘,需 `Control`。
        "onboarding/status" => {
            let result = handle_onboarding_request_at(
                state.onboarding_preferences_path,
                state.models_path,
                req.method.as_str(),
                &req.params,
                state.cfg,
            );
            state.respond(id, result).await?;
        }
        "onboarding/apply" => {
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            let settings = match settings_from_params(&req.params) {
                Ok(s) => s,
                Err(error) => {
                    state.err(id, error).await?;
                    return Ok(Flow::Continue);
                }
            };
            // 门禁在服务端:任何客户端都不能绕过"测试通过"。
            // 空 api_url 在这里补成 provider 默认地址——与落盘同一个解析函数,
            // 否则向导留空唯一合法的配置会被判成失败。
            let resolved = settings.with_default_url();
            let outcome = yi_agent_runtime::onboarding::test_connection(&resolved).await;
            if !outcome.ok {
                state
                    .err(
                        id,
                        RpcError::model_test_failed(
                            outcome.reason.unwrap_or_else(|| "连接测试未通过".into()),
                        ),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            // 探测已通过,这里只剩校验 + 写盘:同步入口不再发第二次网络请求。
            let result = handle_onboarding_request_at(
                state.onboarding_preferences_path,
                state.models_path,
                "onboarding/apply",
                &req.params,
                state.cfg,
            );
            state.respond(id, result).await?;
        }
        "onboarding/dismiss" => {
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            let result = handle_onboarding_request_at(
                state.onboarding_preferences_path,
                state.models_path,
                "onboarding/dismiss",
                &req.params,
                state.cfg,
            );
            state.respond(id, result).await?;
        }
        // 探测只发一次最小请求,**不落盘**:故不走 `handle_onboarding_request_at`
        // (它管路径),而是直接调 runtime 的 `test_connection`(async)。
        "onboarding/test" => {
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            let settings = match settings_from_params(&req.params) {
                Ok(s) => s,
                Err(error) => {
                    state.err(id, error).await?;
                    return Ok(Flow::Continue);
                }
            };
            // 与 apply 同一份解析:留空 URL 时探测的必须真正会落盘的地址。
            let outcome =
                yi_agent_runtime::onboarding::test_connection(&settings.with_default_url()).await;
            let value = serde_json::json!({
                "ok": outcome.ok,
                "reason": outcome.reason,
            });
            state.ok(id, value).await?;
        }
        // 域内兜底:本模块只实现上面列出的方法。若 `domain_for` 把别的同前缀
        // 方法也划给本域,交回 `serve()` 原始 dispatch,而不是在这里自行编造响应。
        _ => return Ok(Flow::Unknown),
    }
    // 臂体走完而**没有** `continue` 的路径,在搬移前同样落到本轮 dispatch 的
    // 末尾、回到主循环下一轮 —— 即与 `continue` 等价,故统一在此收束。
    Ok(Flow::Continue)
}

/// `onboarding/*` 的唯一落盘/读取入口。路径与兜底 cfg 均由调用方注入（测试不碰
/// 真实 HOME）。
fn handle_onboarding_request_at(
    preferences_path: &Path,
    models_path: &Path,
    method: &str,
    params: &Value,
    fallback: &RuntimeConfig,
) -> Result<Value, RpcError> {
    match method {
        "onboarding/status" => {
            let catalog = yi_agent_runtime::models::load_catalog_from(models_path);
            let assessment =
                yi_agent_runtime::onboarding::assess_with_config(Some(&catalog), Some(fallback));
            let dismissed = yi_agent_runtime::onboarding::load_dismissed(preferences_path);
            let (needed, reasons) = match assessment {
                yi_agent_runtime::onboarding::Assessment::Ready => (false, Vec::new()),
                yi_agent_runtime::onboarding::Assessment::Needed { reasons } => (
                    true,
                    reasons
                        .into_iter()
                        .map(missing_name)
                        .map(str::to_string)
                        .collect::<Vec<_>>(),
                ),
            };
            Ok(json!({ "needed": needed, "dismissed": dismissed, "reasons": reasons }))
        }
        "onboarding/apply" => apply(models_path, params, fallback),
        "onboarding/dismiss" => {
            yi_agent_runtime::onboarding::save_dismissed(preferences_path, true)
                .map_err(|e| RpcError::internal(e.to_string()))?;
            Ok(json!({ "ok": true }))
        }
        _ => Err(RpcError::method_not_found(method)),
    }
}

/// 缺失项的内部名。`rpc/thread/lifecycle` 的 `thread/*` 也用同一套命名。
pub(crate) fn missing_name(missing: yi_agent_runtime::onboarding::Missing) -> &'static str {
    use yi_agent_runtime::onboarding::Missing;
    match missing {
        Missing::Provider => "provider",
        Missing::Model => "model",
        Missing::ApiUrl => "api_url",
        Missing::ApiKey => "api_key",
    }
}

/// 把 `params` 翻成 `ModelSettings` 并校验；校验失败 → `invalid_model`、零写入。
/// `onboarding/test` 分支也复用它（本轮不落盘，只探测）。
fn settings_from_params(
    params: &Value,
) -> Result<yi_agent_runtime::onboarding::ModelSettings, RpcError> {
    let settings = yi_agent_runtime::onboarding::ModelSettings {
        provider: string_field(params, "provider").unwrap_or_default(),
        model: string_field(params, "model").unwrap_or_default(),
        api_url: string_field(params, "api_url").unwrap_or_default(),
        api_key: string_field(params, "api_key").unwrap_or_default(),
    };
    yi_agent_runtime::onboarding::validate_settings(&settings)
        .map_err(|e| RpcError::invalid_model(e.to_string()))?;
    Ok(settings)
}

fn apply(models_path: &Path, params: &Value, _fallback: &RuntimeConfig) -> Result<Value, RpcError> {
    // 注意:这里**只做校验 + 写盘**,不做连接探测。
    // 探测是 async 的,必须由 `handle()` 的 async 分支负责:
    // 同步函数里 `block_on` 会在 tokio worker 上 panic,而且会和 RPC 层
    // 各探一次、白发一轮请求。客户端只能经 RPC 到达这里,门禁不会漏。
    let settings = settings_from_params(params)?;
    // 单写清单：`.env` 不再承载模型键，`imported` / `import_error` / `env_written`
    // 这些「双写」时代的字段一并消失。写失败即整个 apply 失败（无半成品）。
    let name = yi_agent_runtime::onboarding::import_settings_into_catalog(models_path, &settings)
        .map_err(RpcError::internal)?;
    Ok(json!({ "ok": true, "name": name }))
}

fn string_field(params: &Value, field: &str) -> Option<String> {
    params
        .get(field)
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    struct Paths {
        _dir: tempfile::TempDir,
        env: PathBuf,
        prefs: PathBuf,
        models: PathBuf,
    }

    fn paths() -> Paths {
        let dir = tempfile::TempDir::new().unwrap();
        let env = dir.path().join(".yi-agent").join(".env");
        let prefs = dir.path().join(".yi-agent").join("preferences.json");
        let models = dir.path().join(".yi-agent").join("models.json");
        Paths {
            _dir: dir,
            env,
            prefs,
            models,
        }
    }

    fn fallback() -> RuntimeConfig {
        RuntimeConfig {
            provider: "anthropic".to_string(),
            api_url: "https://api.anthropic.com".to_string(),
            api_key: String::new(),
            model: "cfg-model".to_string(),
            api_style: yi_agent_core::ApiStyle::Auto,
            reasoning_effort: None,
            max_tokens: None,
            max_turns: 20,
            max_resident_subagents: yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT,
            max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
            subagent_timeout_policy: yi_agent_core::SubagentTimeoutPolicy::default(),
            workdir: PathBuf::from("/tmp/onboarding-rpc-test"),
            system_prompt: None,
            append_system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            max_context_length: None,
            model_max_images: None,
            max_history_images: None,
            max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::WorkspaceWrite,
            sandbox_writable_roots: Vec::new(),
            windows_strict_sandbox: false,
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: false,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
            role_prompt: None,
        }
    }

    fn call(p: &Paths, method: &str, params: Value) -> Result<Value, RpcError> {
        handle_onboarding_request_at(&p.prefs, &p.models, method, &params, &fallback())
    }

    #[test]
    fn status_reports_needed_with_reasons_on_a_blank_machine() {
        let p = paths();
        let out = call(&p, "onboarding/status", json!({})).unwrap();
        assert_eq!(out["needed"], true);
        assert_eq!(out["dismissed"], false);
        let reasons = out["reasons"].as_array().unwrap();
        assert!(reasons.iter().any(|r| r == "api_key"), "got {reasons:?}");
    }

    #[test]
    fn status_reports_ready_once_the_catalog_is_complete() {
        let p = paths();
        call(
            &p,
            "onboarding/apply",
            json!({"provider":"openai","model":"gpt-4o","api_url":"","api_key":"sk-x"}),
        )
        .unwrap();
        let out = call(&p, "onboarding/status", json!({})).unwrap();
        assert_eq!(out["needed"], false);
    }

    #[test]
    fn apply_writes_the_catalog_and_never_the_env() {
        let p = paths();
        let out = call(
            &p,
            "onboarding/apply",
            json!({"provider":"openai","model":"gpt-4o","api_url":"https://u","api_key":"sk-x"}),
        )
        .unwrap();
        assert_eq!(out["ok"], true);
        assert!(out.get("name").is_some());
        assert!(out.get("env_written").is_none());
        assert!(out.get("imported").is_none());
        assert!(out.get("import_error").is_none());

        assert!(
            !p.env.exists()
                || !std::fs::read_to_string(&p.env)
                    .unwrap()
                    .contains("MODEL_API_KEY"),
            "apply must not write model keys into .env"
        );

        let catalog = yi_agent_runtime::models::load_catalog_from(&p.models);
        assert_eq!(catalog.default_model.as_deref(), Some("gpt-4o"));
        assert_eq!(catalog.models[0].api_key, "sk-x");
    }

    #[test]
    fn apply_with_an_invalid_provider_writes_nothing() {
        let p = paths();
        let err = call(
            &p,
            "onboarding/apply",
            json!({"provider":"gemini","model":"m","api_url":"","api_key":"k"}),
        )
        .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "invalid_model");
        assert!(!p.env.exists(), "a rejected apply must not write .env");
        assert!(
            !p.models.exists(),
            "a rejected apply must not write models.json"
        );
    }

    #[test]
    fn apply_never_returns_the_raw_key() {
        let p = paths();
        let out = call(
            &p,
            "onboarding/apply",
            json!({"provider":"openai","model":"gpt-4o","api_url":"","api_key":"sk-secret-1234"}),
        )
        .unwrap();
        assert!(!out.to_string().contains("sk-secret-1234"), "got {out}");
    }

    #[test]
    fn dismiss_marks_and_loads_back() {
        let p = paths();
        call(&p, "onboarding/dismiss", json!({})).unwrap();
        let out = call(&p, "onboarding/status", json!({})).unwrap();
        assert_eq!(out["dismissed"], true);
    }

    #[test]
    fn unknown_method_is_method_not_found() {
        let p = paths();
        let err = call(&p, "onboarding/bogus", json!({})).unwrap_err();
        assert_eq!(err.code, -32601);
    }

    #[test]
    fn status_reports_ready_on_blank_machine_when_model_is_injected() {
        let p = paths();
        let mut cfg = fallback();
        cfg.provider = "openai".to_string();
        cfg.api_url = "http://192.168.111.79:8081/v1".to_string();
        cfg.api_key = "1".to_string();
        cfg.model = "DeepSeek-V4.1".to_string();
        cfg.model_injected = true;

        let out = handle_onboarding_request_at(
            &p.prefs,
            &p.models,
            "onboarding/status",
            &json!({}),
            &cfg,
        )
        .unwrap();
        assert_eq!(out["needed"], false);
        assert_eq!(out["reasons"], json!([]));
    }

    #[test]
    fn status_reports_only_model_missing_when_injected_config_omits_model() {
        let p = paths();
        let mut cfg = fallback();
        cfg.provider = "openai".to_string();
        cfg.api_url = "http://192.168.111.79:8081/v1".to_string();
        cfg.api_key = "1".to_string();
        cfg.model = String::new();
        cfg.model_injected = true;

        let out = handle_onboarding_request_at(
            &p.prefs,
            &p.models,
            "onboarding/status",
            &json!({}),
            &cfg,
        )
        .unwrap();
        assert_eq!(out["needed"], true);
        assert_eq!(out["reasons"], json!(["model"]));
    }
}
