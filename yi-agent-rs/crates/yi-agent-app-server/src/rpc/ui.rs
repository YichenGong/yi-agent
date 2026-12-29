//! `ui/*` 与 `config/read` 域的 RPC 处理函数。
//!
//! 从 `server.rs` 的 `serve()` dispatch 逐字搬出(Task 3 batch 1)。臂体保持
//! 原样,只有三处改名:主循环局部量改走 [`AppState`] 字段(`hub` -> `state.hub`
//! 等),臂内的 `method.as_str()` 改成 `req.method.as_str()`(本模块的形参不再
//! 叫 `method`),以及 `continue` 换成 `return Ok(Flow::Continue)`——后者的语义由
//! `serve()` 翻回 `continue`,与搬移前逐字一致。
//!
//! `settings/*` 已独立成域(`crate::rpc::settings`),本模块只留 `config/read`
//! 与 `ui/settings/*`。前者对 live 设置上下文的注解仍取自 settings 域,因为
//! 那份知识只该有一处。

use serde_json::json;

use crate::protocol::{Notification, RequestEnvelope, RequestId, RpcError};
use crate::rpc::{AppState, Flow};
use crate::server::{TAG_NAME_MAX_LEN, write_notification};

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
        "config/read" => {
            let mut result = match req.params.get("threadId").and_then(|v| v.as_str()) {
                // 桌面端传当前会话:卡片要的是**这个会话**生效的配置,而不是
                // sidecar 启动快照(workdir = sidecar cwd、model = 清单默认、
                // yolo = 启动 flag)。
                Some(thread_id) => {
                    match crate::server::thread_cwd(
                        state.threads,
                        state.workspaces,
                        state.cfg,
                        thread_id,
                    ) {
                        Some(cwd) => Ok(crate::rpc::thread_config_view(
                            state.cfg,
                            state.threads,
                            state.workspaces,
                            state.models_path,
                            thread_id,
                            &cwd,
                        )),
                        // 未知 thread 绝不静默回退成进程快照:那等于用一个与
                        // 会话无关的配置冒充「当前配置」。
                        None => Err(RpcError::unknown_thread(thread_id)),
                    }
                }
                None => Ok(state.cfg.redacted_view()),
            };
            // A live host restates the plan's runtime tunables from the current
            // effective values and reports where each one comes from. Without a
            // binding the historic redacted view is returned untouched.
            if let (Some(binding), Ok(view)) = (state.live_settings, result.as_mut()) {
                crate::rpc::settings::annotate_live_config_view(view, binding);
            }
            state.respond(id, result).await?;
        }
        "ui/settings/read" => {
            // 以共享句柄的当前值为权威（与 `set_theme` 工具同一实例）;
            // 句柄在构造时已从磁盘载入，故首次读即反映持久化值。
            // 宿主级偏好与 theme 同处一个文件，目录取句柄的 workdir 以保证
            // 读写的是同一个 preferences.json。
            let theme = state.theme_handle.current();
            let workdir = state.theme_handle.workdir();
            // 侧车中继地址（桌面设置页写入）：与 theme 同处一个
            // preferences.json，故一并从同一个 workdir 读。未配置即
            // `null`，桌面首屏据此回填空串。
            let relay_url = crate::settings_store::load_relay_url(workdir);
            // 灵动岛开关（「特色功能」页）：与 theme/中继同处一个
            // preferences.json，故一并从同一个 workdir 读。缺省 `false`。
            let dynamic_island_enabled =
                crate::settings_store::load_dynamic_island_enabled(workdir);
            // 推理速度可视化开关（「特色功能」页）：与 theme/中继同处一个
            // preferences.json，故一并从同一个 workdir 读。缺省 `false`。
            let inference_telemetry_enabled =
                crate::settings_store::load_inference_telemetry_enabled(workdir);
            // 实时演播台开关（「特色功能」页）：与 theme/中继同处一个
            // preferences.json，故一并从同一个 workdir 读。缺省 `false`。
            let live_stage_enabled = crate::settings_store::load_live_stage_enabled(workdir);
            // CES Demo 模式开关（「特色功能」页）：与 theme/中继同处一个
            // preferences.json，故一并从同一个 workdir 读。缺省 `false`。
            let ces_demo_enabled = crate::settings_store::load_ces_demo_enabled(workdir);
            // 标签显示名：与 theme/中继同处一个 preferences.json，
            // 故同样从 workdir 读。只回**用户覆盖项**，默认名由前端持有。
            let tag_names = crate::settings_store::load_tag_names(workdir);
            // 字号档位：两个平台**各一个键**，同时回给客户端，由它按自己的平台
            // 取值。未设置即 `null`——客户端据此回落到平台默认（桌面 standard、
            // 配对手机 small），而不是拿一个恰好看着合理的值。
            let font_scale_desktop = crate::settings_store::load_font_scale(
                workdir,
                crate::settings_store::FontScalePlatform::Desktop,
            );
            let font_scale_ios = crate::settings_store::load_font_scale(
                workdir,
                crate::settings_store::FontScalePlatform::Ios,
            );
            // 连续自动交互上限：与 theme 同处一个 preferences.json。
            // 缺省/坏值一律回落默认值 6（见 `load_lead_max_auto_exchanges`）。
            let lead_max_auto_exchanges =
                crate::settings_store::load_lead_max_auto_exchanges(workdir);
            // 界面语言：与 theme 同处一个 preferences.json。缺省/坏值回落 `auto`，
            // 与 `load` 的容错策略一致。
            let language = crate::settings_store::load_language(workdir);
            state
                .ok(
                    id,
                    json!({
                        "theme": theme.as_str(),
                        "relay_url": relay_url,
                        crate::settings_store::DYNAMIC_ISLAND_KEY: dynamic_island_enabled,
                        crate::settings_store::INFERENCE_TELEMETRY_KEY: inference_telemetry_enabled,
                        crate::settings_store::LIVE_STAGE_KEY: live_stage_enabled,
                        crate::settings_store::CES_DEMO_KEY: ces_demo_enabled,
                        "tag_names": tag_names,
                        crate::settings_store::FONT_SCALE_DESKTOP_KEY: font_scale_desktop
                            .map(crate::settings_store::FontScale::as_str),
                        crate::settings_store::FONT_SCALE_IOS_KEY: font_scale_ios
                            .map(crate::settings_store::FontScale::as_str),
                        crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY: lead_max_auto_exchanges,
                        crate::settings_store::LANGUAGE_KEY: language.as_str(),
                    }),
                )
                .await?;
        }
        "ui/settings/write" => {
            // 连续自动交互上限：先校验再落盘，非法值不该改动磁盘（与字号/主题
            // 同一口径）。单独成一段并在最前处理:它不依赖其它键，且越界必须
            // 立刻失败而不是静默折成上下界——折错会让「我的设置没生效」无从诊断。
            if let Some(raw_limit) = req
                .params
                .get(crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY)
            {
                let Some(limit) = crate::settings_store::parse_lead_max_auto_exchanges(raw_limit)
                else {
                    state
                        .err(
                            id,
                            RpcError::invalid_params(format!(
                                "{} must be an integer between {} and {}",
                                crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY,
                                crate::settings_store::MIN_LEAD_MAX_AUTO_EXCHANGES,
                                crate::settings_store::MAX_LEAD_MAX_AUTO_EXCHANGES,
                            )),
                        )
                        .await?;
                    return Ok(Flow::Continue);
                };
                let workdir = state.theme_handle.workdir();
                if let Err(error) =
                    crate::settings_store::save_lead_max_auto_exchanges(workdir, limit)
                {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
                state
                    .ok(
                        id,
                        json!({
                            "ok": true,
                            crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY: limit,
                        }),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            // 界面语言：先校验后落盘，非法值不改动磁盘（与字号/主题同一口径）。
            // 单独成一段：它不依赖其它键，且未知取值必须立刻失败而不是静默折成
            // `auto`——折错会让「我的设置没生效」无从诊断。
            let requested_language =
                if let Some(value) = req.params.get(crate::settings_store::LANGUAGE_KEY) {
                    let parsed = value
                        .as_str()
                        .and_then(crate::settings_store::Language::parse_strict);
                    match parsed {
                        Some(lang) => Some(lang),
                        None => {
                            let error = RpcError::invalid_params(format!(
                                "unsupported language '{}': expected 'auto', 'zh-CN' or 'en'",
                                value.as_str().unwrap_or("<non-string>")
                            ));
                            state.err(id, error).await?;
                            return Ok(Flow::Continue);
                        }
                    }
                } else {
                    None
                };

            // 字号档位：两个平台的键各自独立，客户端只写自己那一半。先全部校验，
            // 全部合法才落盘——与 theme/tag_names 同一口径：非法值不该把同一请求
            // 里其它有效的键写了一半。未知档位直接失败（`FontScale::parse` 返回
            // `None`），不静默折成某个档：折错会让「我的设置没生效」无从诊断。
            let mut font_scales: Vec<(
                crate::settings_store::FontScalePlatform,
                crate::settings_store::FontScale,
            )> = Vec::new();
            for platform in [
                crate::settings_store::FontScalePlatform::Desktop,
                crate::settings_store::FontScalePlatform::Ios,
            ] {
                let Some(value) = req.params.get(platform.key()) else {
                    continue;
                };
                let parsed = value
                    .as_str()
                    .and_then(crate::settings_store::FontScale::parse);
                match parsed {
                    Some(scale) => font_scales.push((platform, scale)),
                    None => {
                        state
                            .err(
                                id,
                                RpcError::invalid_params(format!(
                                    "unsupported {} '{}': expected 'small', 'standard' or 'large'",
                                    platform.key(),
                                    value.as_str().unwrap_or("<non-string>")
                                )),
                            )
                            .await?;
                        return Ok(Flow::Continue);
                    }
                }
            }
            // theme 只在请求里显式带上时才校验/应用：只写 relay_url
            // 的请求不该因为「没有 theme」而被拒绝。先校验再落盘，
            // 免得非法 theme 把一个有效的 relay_url 写了一半。
            let requested_theme = if req.params.get("theme").is_some() {
                let requested = req
                    .params
                    .get("theme")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match requested.trim().to_ascii_lowercase().as_str() {
                    "auto" => Some(crate::settings_store::Theme::Auto),
                    "dark" => Some(crate::settings_store::Theme::Dark),
                    "light" => Some(crate::settings_store::Theme::Light),
                    other => {
                        let error = RpcError::invalid_params(format!(
                            "unsupported theme '{other}': expected 'auto', 'dark' or 'light'"
                        ));
                        state.err(id, error).await?;
                        return Ok(Flow::Continue);
                    }
                }
            } else {
                None
            };

            // 标签显示名：键必须是 6 色之一，值 trim 后非空且不超 24 字符。
            // 校验先于落盘——非法名字不该把一次有效的 relay_url 写了一半。
            let tag_updates: Option<std::collections::BTreeMap<String, String>> =
                match req.params.get("tag_names") {
                    None => None,
                    Some(value) => {
                        let Some(object) = value.as_object() else {
                            state
                                .err(
                                    id,
                                    RpcError::invalid_params(
                                        "tag_names must be an object of color id -> name",
                                    ),
                                )
                                .await?;
                            return Ok(Flow::Continue);
                        };
                        let mut updates = std::collections::BTreeMap::new();
                        let mut error: Option<String> = None;
                        for (key, value) in object {
                            if !crate::thread_store::is_valid_tag(key) {
                                error = Some(format!("unknown tag id '{key}'"));
                                break;
                            }
                            let Some(name) = value.as_str() else {
                                error = Some(format!("tag name for '{key}' must be a string"));
                                break;
                            };
                            let name = name.trim();
                            if name.is_empty() {
                                error = Some(format!("tag name for '{key}' must not be blank"));
                                break;
                            }
                            if name.chars().count() > TAG_NAME_MAX_LEN {
                                error = Some(format!(
                                    "tag name for '{key}' exceeds {TAG_NAME_MAX_LEN} characters"
                                ));
                                break;
                            }
                            updates.insert(key.clone(), name.to_string());
                        }
                        match error {
                            Some(message) => {
                                state.err(id, RpcError::invalid_params(message)).await?;
                                return Ok(Flow::Continue);
                            }
                            None => Some(updates),
                        }
                    }
                };
            // 推理速度可视化开关：仅接受布尔值，非布尔必须立刻报 -32602，
            // 且不得把同一请求里其它键写一半（与 theme/tag_names 同一口径）。
            let requested_inference_telemetry = if let Some(value) = req
                .params
                .get(crate::settings_store::INFERENCE_TELEMETRY_KEY)
            {
                match value.as_bool() {
                    Some(enabled) => Some(enabled),
                    None => {
                        state
                            .err(
                                id,
                                RpcError::invalid_params(format!(
                                    "{} must be a boolean",
                                    crate::settings_store::INFERENCE_TELEMETRY_KEY
                                )),
                            )
                            .await?;
                        return Ok(Flow::Continue);
                    }
                }
            } else {
                None
            };
            // 实时演播台开关：仅接受布尔值，非布尔必须立刻报 -32602，
            // 且不得把同一请求里其它键写一半（与 inference_telemetry 同一口径）。
            let requested_live_stage = match req.params.get(crate::settings_store::LIVE_STAGE_KEY) {
                None => None,
                Some(v) => match v.as_bool() {
                    Some(enabled) => Some(enabled),
                    None => {
                        state
                            .err(
                                id,
                                RpcError::invalid_params("live_stage_enabled must be a boolean"),
                            )
                            .await?;
                        return Ok(Flow::Continue);
                    }
                },
            };
            // CES Demo 模式开关：仅接受布尔值，非布尔必须立刻报 -32602，
            // 且不得把同一请求里其它键写一半（与 live_stage 同一口径）。
            let requested_ces_demo = match req.params.get(crate::settings_store::CES_DEMO_KEY) {
                None => None,
                Some(v) => match v.as_bool() {
                    Some(enabled) => Some(enabled),
                    None => {
                        state
                            .err(
                                id,
                                RpcError::invalid_params("ces_demo_enabled must be a boolean"),
                            )
                            .await?;
                        return Ok(Flow::Continue);
                    }
                },
            };
            // 全部校验（font_scale / language / theme / tag_names）通过后，才按原顺序
            // 落盘。校验与落盘必须分开：多键请求里任一键非法都返回 -32602，
            // 此时不允许把同一请求里其它键写一半（部分写盘且不发通知）。
            if !font_scales.is_empty() {
                let workdir = state.theme_handle.workdir();
                for (platform, scale) in &font_scales {
                    if let Err(error) =
                        crate::settings_store::save_font_scale(workdir, *platform, Some(*scale))
                    {
                        state.err(id, RpcError::internal(error.to_string())).await?;
                        return Ok(Flow::Continue);
                    }
                }
            }

            // 界面语言（已在上方校验）：与 font_scale 同一约定——全部校验通过后
            // 才落盘，读写同一个 preferences.json。
            if let Some(lang) = requested_language {
                let workdir = state.theme_handle.workdir();
                if let Err(error) = crate::settings_store::save_language(workdir, lang) {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
            }

            if let Some(updates) = &tag_updates {
                let workdir = state.theme_handle.workdir();
                if let Err(error) = crate::settings_store::save_tag_names(workdir, updates) {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
            }

            // `relay_url`（桌面设置页）：与 theme 各写各的键，共处一个
            // 文件，故两条路径都走 settings_store 的读-改-写。
            // `null` / 空 / 空白 → 清除该键。非串非 null（客户端写错
            // 类型）不改动既有配置——静默清除是破坏性的。
            if let Some(value) = req.params.get("relay_url")
                && (value.is_null() || value.is_string())
            {
                let workdir = state.theme_handle.workdir();
                if let Err(error) = crate::settings_store::save_relay_url(workdir, value.as_str()) {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
            }

            // `dynamic_island_enabled`（「特色功能」页的灵动岛开关）：与
            // relay_url 同样只写自己那一半键。非布尔值不改动既有配置——与
            // relay_url 对错类型的处理同一口径（静默改写是破坏性的）。
            // 不与 theme/tag_names 的写入互相阻断：每个键各写各的。
            if let Some(enabled) = req
                .params
                .get(crate::settings_store::DYNAMIC_ISLAND_KEY)
                .and_then(|v| v.as_bool())
            {
                let workdir = state.theme_handle.workdir();
                if let Err(error) =
                    crate::settings_store::save_dynamic_island_enabled(workdir, enabled)
                {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
            }

            // 推理速度可视化开关（已在上方校验）：落盘并同步进程级运行期闸门，
            // 使正在跑的会话立刻跟随，不必重启。
            if let Some(enabled) = requested_inference_telemetry {
                let workdir = state.theme_handle.workdir();
                if let Err(error) =
                    crate::settings_store::save_inference_telemetry_enabled(workdir, enabled)
                {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
                crate::translate::set_inference_telemetry_enabled(enabled);
            }

            // 实时演播台开关（已在上方校验）：落盘并同步进程级运行期闸门，
            // 使正在跑的会话立刻跟随，不必重启。关掉时把已缓存会话的快照仓库
            // 统一还原到 LIVE：面板卸载后用户再也没有「回到 LIVE」按钮，只有
            // 服务端能收口，否则工作区会永久卡在旧快照上（spec §3.3）。
            if let Some(enabled) = requested_live_stage {
                let workdir = state.theme_handle.workdir();
                if let Err(error) = crate::settings_store::save_live_stage_enabled(workdir, enabled)
                {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
                crate::feature_gates::set_live_preview_enabled(enabled);
                if !enabled {
                    restore_cached_previews_to_live(state.threads).await;
                }
            }

            // CES Demo 模式开关（已在上方校验）：落盘并同步进程级运行期闸门，
            // 使正在跑的会话立刻跟随，不必重启。
            if let Some(enabled) = requested_ces_demo {
                let workdir = state.theme_handle.workdir();
                if let Err(error) = crate::settings_store::save_ces_demo_enabled(workdir, enabled) {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
                crate::feature_gates::set_ces_demo_enabled(enabled);
            }

            if let Some(theme) = requested_theme {
                state.theme_handle.set(theme);
            }
            state.ok(id, json!({ "ok": true })).await?;
            // 名字落盘成功后广播权威覆盖映射（全局帧），让其它设备
            // 立即刷新菜单与搜索。放在最后：主题/中继的写入都已生效，
            // 且响应已先入队——读响应的一方必先见到 id，再见到通知。
            if tag_updates.is_some() {
                let names = crate::settings_store::load_tag_names(state.theme_handle.workdir());
                let _ = write_notification(
                    state.hub,
                    &Notification::TagNamesUpdated { tag_names: names },
                )
                .await;
            }
            // 语言落盘成功后广播全局帧，让其它设备立即跟随。同样放在响应之后：
            // 读响应的一方必先见到 id，再见到通知。
            if let Some(lang) = requested_language {
                let _ = write_notification(
                    state.hub,
                    &Notification::LanguageUpdated {
                        language: lang.as_str().to_string(),
                    },
                )
                .await;
            }
        }
        // 域内兜底:本模块只实现上面列出的方法。若 `domain_for` 把别的同前缀
        // 方法也划给本域,交回 `serve()` 原始 dispatch,而不是在这里自行编造响应。
        _ => return Ok(Flow::Unknown),
    }
    // 臂体走完而**没有** `continue` 的路径,在搬移前同样落到本轮 dispatch 的
    // 末尾、回到主循环下一轮 —— 即与 `continue` 等价,故统一在此收束。
    Ok(Flow::Continue)
}

/// 把每个已缓存会话的快照仓库还原到 LIVE（spec §3.3）。
///
/// 遍历内存中的会话表而不是 `state.workspaces`：后者只有目录清单，真正的
/// `ThreadStore`（连同它的 `preview_stores` 缓存）挂在 `ThreadSession.store` 上。
/// 冷会话没有缓存条目——它们从未在**本进程**里录过步，也没有需要还原的回放态。
async fn restore_cached_previews_to_live(
    threads: &std::collections::HashMap<String, crate::session::ThreadSession>,
) {
    let stores: Vec<(String, std::sync::Arc<crate::thread_store::ThreadStore>)> = threads
        .values()
        .map(|session| {
            (
                session.thread_id.clone(),
                std::sync::Arc::clone(&session.store),
            )
        })
        .collect();
    restore_preview_stores_to_live(stores).await;
}

/// [`restore_cached_previews_to_live`] 的实际执行体：逐个 store 还原到 LIVE。
///
/// 每个 store 的失败只 `warn!`，一个坏会话不能挡住其它会话：关开关永远不该因为
/// 某个会话的快照坏了而失败。各 store 之间没有共享锁，故并发跑而不是串行等磁盘。
async fn restore_preview_stores_to_live(
    stores: impl IntoIterator<Item = (String, std::sync::Arc<crate::thread_store::ThreadStore>)>,
) {
    let mut tasks = Vec::new();
    for (thread_id, store) in stores {
        for preview in store.cached_preview_stores() {
            tasks.push((
                thread_id.clone(),
                tokio::task::spawn_blocking(move || preview.ensure_live_head()),
            ));
        }
    }
    for (thread_id, task) in tasks {
        match task.await {
            Ok(Ok(_restored)) => {}
            Ok(Err(err)) => {
                tracing::warn!(%thread_id, %err, "preview ensure_live_head on flag-off failed");
            }
            Err(err) => {
                tracing::warn!(%thread_id, %err, "preview ensure_live_head task failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// 关开关时每个已缓存会话都被还原到 LIVE。
    #[tokio::test(flavor = "multi_thread")]
    async fn restore_preview_stores_to_live_returns_every_cached_store_to_live() {
        // A session that never touched previews: no cached store, a no-op.
        let cold_workdir = tempfile::TempDir::new().unwrap();
        let cold_store = Arc::new(crate::thread_store::ThreadStore::new(cold_workdir.path()));
        assert!(cold_store.cached_preview_stores().is_empty());

        // A replayed session: cached store, manifest parked on a historical step.
        let workdir = tempfile::TempDir::new().unwrap();
        let storage = tempfile::TempDir::new().unwrap();
        let store = Arc::new(
            crate::thread_store::ThreadStore::new(workdir.path())
                .with_preview_gate(crate::feature_gates::constant(true)),
        );
        std::fs::write(workdir.path().join("a.txt"), "v0").unwrap();
        let snapshot = store.preview_store("thread-1", storage.path());
        snapshot
            .capture_baseline_if_needed(std::path::Path::new("a.txt"))
            .unwrap();
        std::fs::write(workdir.path().join("a.txt"), "v1").unwrap();
        snapshot
            .record_step(
                Some("turn-1".into()),
                &[std::path::PathBuf::from("a.txt")],
                "更新 a.txt".into(),
            )
            .unwrap();
        snapshot.checkout(Some(1)).unwrap();
        assert_eq!(snapshot.timeline().unwrap().checkout_step, Some(1));

        restore_preview_stores_to_live([
            ("thread-cold".to_string(), Arc::clone(&cold_store)),
            ("thread-1".to_string(), Arc::clone(&store)),
        ])
        .await;

        assert_eq!(
            snapshot.timeline().unwrap().checkout_step,
            None,
            "flag-off must leave every cached session on LIVE, not a historical step"
        );
    }
}
