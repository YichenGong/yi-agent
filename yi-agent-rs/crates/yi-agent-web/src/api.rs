use std::path::PathBuf;

use axum::Json;
use axum::extract::State;
use axum::response::{Html, IntoResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use yi_agent_runtime::settings::{self, FieldType, SettingsError};

/// 共享状态：`settings.json` 路径（唯一）。
#[derive(Clone)]
pub struct AppState {
    pub settings_path: PathBuf,
}

/// GET / — 返回内嵌 HTML 页面
pub async fn index_html() -> Html<&'static str> {
    Html(include_str!("assets/index.html"))
}

/// GET /api/config — 返回所有字段的元数据 + 当前值。
///
/// `value: null` 表示未设置；`source` 是它的派生（`"default"` / `"local"`）。
/// **不要**把 `null` 归一成 `default`：旧实现这么做过，结果是「保存一次后所有
/// 字段都显示成已设置」。
pub async fn get_config(State(state): State<AppState>) -> impl IntoResponse {
    let current = settings::load_from(&state.settings_path);

    let mut groups: Vec<Value> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for spec in settings::FIELDS {
        if !seen.contains(&spec.group) {
            seen.push(spec.group);
        }
    }
    for group in seen {
        let vars: Vec<Value> = settings::FIELDS
            .iter()
            .filter(|spec| spec.group == group)
            .map(|spec| {
                let value = field_value(&current, spec);
                json!({
                    "key": spec.key,
                    "label": spec.label,
                    "value": value,
                    "default": spec.default_display,
                    "type": match spec.field_type {
                        FieldType::Number => "number",
                        FieldType::Text => "text",
                        FieldType::Select => "select",
                    },
                    "group": spec.group,
                    "description": spec.description,
                    "options": spec.options,
                    "min": spec.min,
                    "max": spec.max,
                    "source": if value.is_null() { "default" } else { "local" },
                })
            })
            .collect();
        groups.push(json!({ "name": group, "vars": vars }));
    }

    // Additive metadata, never a replacement. The phone UI reads `groups` and
    // `vars[].source`; those stay exactly as they were. The live block only lets
    // a new client say "configuration is degraded" or "this host serves live
    // settings", instead of silently rendering stale-looking values.
    let live = yi_agent_runtime::live_settings::LiveSettings::shared(state.settings_path.clone());
    let snapshot = live.refresh();
    let health = json!({
        "state": match snapshot.health.state {
            yi_agent_runtime::live_settings::HealthState::Healthy => "healthy",
            yi_agent_runtime::live_settings::HealthState::Degraded => "degraded",
        },
        "code": snapshot.health.code,
        "invalid_keys": snapshot.health.invalid_keys,
    });

    (
        axum::http::StatusCode::OK,
        Json(json!({
            "groups": groups,
            "path": state.settings_path.display().to_string(),
            "live_apply_version": 1,
            "revision": snapshot.revision,
            "snapshot_origin": match snapshot.origin {
                yi_agent_runtime::live_settings::SnapshotOrigin::Current => "current",
                yi_agent_runtime::live_settings::SnapshotOrigin::LastKnownGood => "last_known_good",
                yi_agent_runtime::live_settings::SnapshotOrigin::StartupFallback => {
                    "startup_fallback"
                }
            },
            "health": health,
        })),
    )
}

/// 从 `Settings` 取某个字段的 JSON 值（`None` → `null`）。
///
/// 与 `settings_rpc::current_value` 同一个 match 结构。两处都覆盖全部 `FIELDS`，
/// 各有一条测试遍历断言「每个键都能读回非 null 值」，漏一个键会红。
///
/// 这里说的是**读回非 null 值**，不是「label 对得上」。`label` 直接来自
/// `spec.label`、与本 match 无关，拿它当守卫会让漏分支静默通过——
/// `tui.terminal_title` 就是这么漏掉的。守卫分别在：
/// `yi-agent-web/tests/api_test.rs::get_config_reports_a_value_for_every_field`
/// 与 `settings_rpc::tests::every_field_in_fields_can_be_read_back`。
fn field_value(current: &settings::Settings, spec: &settings::FieldSpec) -> Value {
    let opt = |value: Option<Value>| value.unwrap_or(Value::Null);
    match spec.key {
        "agent.max_turns" => opt(current.agent.max_turns.map(Value::from)),
        "agent.max_direct_children" => opt(current.agent.max_direct_children.map(Value::from)),
        "agent.max_resident_subagents" => {
            opt(current.agent.max_resident_subagents.map(Value::from))
        }
        "agent.system_prompt" => opt(current.agent.system_prompt.clone().map(Value::from)),
        "agent.skills_catalog_budget" => opt(current.agent.skills_catalog_budget.map(Value::from)),
        settings::PREVENT_IDLE_SLEEP_KEY => {
            opt(current.power.prevent_idle_sleep.clone().map(Value::from))
        }
        "power.idle_grace_minutes" => opt(current.power.idle_grace_minutes.map(Value::from)),
        "power.remote_touch_minutes" => opt(current.power.remote_touch_minutes.map(Value::from)),
        "compact.ratio" => opt(current.compact.ratio.map(Value::from)),
        "compact.user_budget_tokens" => opt(current.compact.user_budget_tokens.map(Value::from)),
        "compact.tool_budget_tokens" => opt(current.compact.tool_budget_tokens.map(Value::from)),
        "startup.sandbox" => opt(current.startup.sandbox.clone().map(Value::from)),
        "vision.max_history_images" => opt(current.vision.max_history_images.map(Value::from)),
        "vision.max_image_dimension" => opt(current.vision.max_image_dimension.map(Value::from)),
        "tui.notifications" => opt(current.tui.notifications.clone().map(Value::from)),
        "tui.terminal_title" => opt(current.tui.terminal_title.clone().map(Value::from)),
        "tui.notification_method" => opt(current.tui.notification_method.clone().map(Value::from)),
        "tui.notification_condition" => {
            opt(current.tui.notification_condition.clone().map(Value::from))
        }
        _ => Value::Null,
    }
}

#[derive(Deserialize)]
pub struct UpdateItem {
    pub key: String,
    /// `None` 与 `Some("")` 都表示删键（由 `settings::write_to` 统一判定）。
    ///
    /// 用 `Option` 而非 `String` 是为了让前端能显式表达「恢复默认」：直接发
    /// JSON `null`，不必借用「空串恰好被当成删键」这个巧合。
    ///
    /// 注意 serde 对 `Option<T>` 在字段缺失时也解析成 `None`，因此**省略
    /// `value` 等价于发 `null`**。这是有意接受的行为，有测试固定
    /// （`put_config_treats_a_missing_value_as_null`）。
    pub value: Option<String>,
}

#[derive(Deserialize)]
pub struct PutConfigRequest {
    pub updates: Vec<UpdateItem>,
}

/// PUT /api/config — 接收部分更新。
///
/// 空串与全空白串都表示「删掉这个键、回退默认」——由统一受管写入
/// （`settings::store::commit_patch`）处理，这里不另写一份判据。
///
/// **收敛在 `spawn_blocking` 里执行**：提交可能为了实例写锁最多等 5 秒，直接在
/// async 任务里做会占住 reactor 线程。响应形状与错误分类保持不变。
pub async fn put_config(
    State(state): State<AppState>,
    Json(request): Json<PutConfigRequest>,
) -> impl IntoResponse {
    let mut patch = serde_json::Map::new();
    for item in request.updates {
        let value = match item.value {
            Some(text) => Value::from(text),
            None => Value::Null,
        };
        patch.insert(item.key, value);
    }

    let path = state.settings_path;
    let patch = Value::Object(patch);
    let committed = tokio::task::spawn_blocking(move || settings::write_to(&path, &patch))
        .await
        .unwrap_or_else(|error| {
            // `spawn_blocking` 的 JoinError：任务 panic 或运行时关闭。这不是
            // 一次「零提交」的证明，但响应只能报内部错误；不要让 panic 冒到
            // 连接层而丢掉 JSON 响应。
            Err(SettingsError::Io(format!(
                "settings write task failed: {error}"
            )))
        });

    match committed {
        Ok(()) => (axum::http::StatusCode::OK, Json(json!({ "ok": true }))),
        Err(SettingsError::InvalidSetting { key, reason }) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({ "code": "invalid_setting", "key": key, "error": reason })),
        ),
        Err(SettingsError::InvalidDocument { keys }) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({ "code": "invalid_document", "keys": keys })),
        ),
        Err(SettingsError::LockTimeout) => (
            axum::http::StatusCode::CONFLICT,
            Json(json!({ "code": "settings_lock_timeout" })),
        ),
        Err(SettingsError::TooLarge) => (
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "code": "settings_too_large" })),
        ),
        Err(error) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        ),
    }
}
