//! `model/*` 域的 RPC 处理函数。
//!
//! 从 `server.rs` 的 `serve()` dispatch 逐字搬出(Task 3 batch 1)。臂体保持
//! 原样,只有三处改名:主循环局部量改走 [`AppState`] 字段(`hub` -> `state.hub`
//! 等),臂内的 `method.as_str()` 改成 `req.method.as_str()`(本模块的形参不再
//! 叫 `method`),以及 `continue` 换成 `return Ok(Flow::Continue)`——后者的语义由
//! `serve()` 翻回 `continue`,与搬移前逐字一致。

use crate::live_sessions::LiveSessionIndex;
use crate::protocol::{RequestEnvelope, RequestId, RpcError, Scope};
use crate::rpc::{AppState, Flow};

pub(crate) mod ops;

pub(crate) use ops::ProbeRegistry;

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
    // ChatGPT 订阅的实验开关：本域里 `openai_chatgpt` 的写入（`model/upsert`）与
    // `model/test` 的订阅分支受它门控。
    // 每请求现读（与其余闸门同理由：用户拨开关后不该要求重启 sidecar）。
    let chatgpt = ops::ChatgptAccess {
        gate_enabled: crate::feature_gates::is_enabled(Some(state.chatgpt_subscription_oauth_gate)),
    };
    match req.method.as_str() {
        // 机器级模型清单（`~/.yi-agent/models.json`），不带 project：
        // 与 `ui/settings/*` 同类。`model/list` 只需 `Observe`（回掩码，
        // 永不含明文 key）；写操作与既有写路径同档，需 `Control`。
        "model/list" => {
            let result = ops::handle_model_request_at(
                state.models_path,
                req.method.as_str(),
                &req.params,
                state.cfg,
                chatgpt,
            );
            state.respond(id, result).await?;
        }
        "model/upsert"
        | "model/delete"
        | "model/setDefault"
        | "model/setSubagent"
        | "model/setSubagentRole"
        | "model/importEnv" => {
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            // upsert 可能让旧能力失效（连接字段变了 → 清空），需要在**写之前**
            // 拿一份旧清单做对比。其它方法不碰能力，不必付这次读盘。
            let is_upsert = req.method == "model/upsert";
            let before =
                is_upsert.then(|| yi_agent_runtime::models::load_catalog_from(state.models_path));
            match ops::handle_model_request_at(
                state.models_path,
                req.method.as_str(),
                &req.params,
                state.cfg,
                chatgpt,
            ) {
                Ok(value) => {
                    state.ok(id, value).await?;
                    if let Some(before) = before {
                        // `before` 只有 upsert 才会读；其余方法走不到这里。
                        let name = req
                            .params
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let original_name = req
                            .params
                            .get("original_name")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty());
                        refresh_live_sessions_after_upsert(state, name, original_name, &before);
                        maybe_probe_after_upsert(state, &req.params, &before);
                    }
                }
                Err(error) => state.err(id, error).await?,
            }
        }
        // 能力探测：后台跑（一轮最长 30s），先回 `started` 再广播结果。
        // 与 `model/test` 同档（触及密钥，需 `Control`），因 async 而单独开分支。
        "model/probe" => {
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            // 只允许探测主清单 `models.json` 中的用户条目：叠加层 `magpie.models.json`
            // 是只读的，探测结果无法写回，放行只会白跑网络请求并让前端一直处于探测中。
            let primary = yi_agent_runtime::models::try_load_catalog_from(state.models_path)
                .unwrap_or_default();
            let Some(entry) = primary.models.iter().find(|m| m.name == name) else {
                let err = if yi_agent_runtime::models::has_overlay_model(state.models_path, &name) {
                    RpcError::invalid_model(format!(
                        "model '{name}' is managed externally in magpie.models.json and cannot be probed here"
                    ))
                } else {
                    RpcError::model_not_found(&name)
                };
                state.err(id, err).await?;
                return Ok(Flow::Continue);
            };
            // 已在探测中：直接回 false，不打第二轮请求。
            if !state.probes.try_begin(&name) {
                state
                    .ok(id, serde_json::json!({ "started": false }))
                    .await?;
                return Ok(Flow::Continue);
            }
            spawn_probe(
                state.hub,
                state.probes,
                state.models_path,
                name,
                entry.clone(),
                live_index(state),
            );
            state.ok(id, serde_json::json!({ "started": true })).await?;
        }
        // 探测只发一次最小请求、**不落盘**：与 `onboarding/test` 同档
        // （触及密钥，需 Control），且因探测是 async 而单独开分支。
        "model/test" => {
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            // `openai_chatgpt` 走 OAuth 令牌，没有 API Key 可验：凭证是否可用由
            // 管理器判定（拉一次 `/models`）。绝不能落进下面那条 API Key 探测
            // 路径——`test_connection` 只认 openai / anthropic，会把订阅条目当成
            // anthropic 发一次注定失败的请求。判定必须在 `resolve_test_settings`
            // **之前**：那条函数对无 key 的目标是拒绝的。
            if ops::test_targets_chatgpt(state.models_path, &req.params) {
                // 与 `model/upsert` 同门：开关关闭（含 release 构建）时不许碰令牌
                // 管理器——这里会读 `chatgpt-oauth.json`、甚至触发一次续期并打
                // `GET /models`。门必须在 `list_models()` 之前。
                if !chatgpt.gate_enabled {
                    state.err(id, ops::chatgpt_disabled_error()).await?;
                    return Ok(Flow::Continue);
                }
                let outcome = state.chatgpt_token_manager.list_models().await;
                state.ok(id, ops::chatgpt_test_value(&outcome)).await?;
                return Ok(Flow::Continue);
            }
            let settings = match ops::resolve_test_settings(state.models_path, &req.params) {
                Ok(s) => s,
                Err(error) => {
                    state.err(id, error).await?;
                    return Ok(Flow::Continue);
                }
            };
            let outcome = yi_agent_runtime::onboarding::test_connection(&settings).await;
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

/// 探测后写回并广播。**不阻塞**调用方：一轮探测最长约 60s（effort 与图片
/// 张数各自记账，各 30s 预算），放在 RPC 的 await 链上会把整个连接（以及同一
/// task 上的其它请求）堵死。
///
/// `ProbeRegistry` 用 clone 而非引用移进 task：`AppState` 里的 `&ProbeRegistry`
/// 活不过这个函数，而 `tokio::spawn` 要求 `'static`。内部是 `Arc<Mutex<..>>`，
/// clone 仍指向同一张表。
pub(crate) fn spawn_probe(
    hub: &std::sync::Arc<crate::broadcast::Broadcaster>,
    probes: &ProbeRegistry,
    path: &std::path::Path,
    name: String,
    entry: yi_agent_runtime::models::ModelEntry,
    live_sessions: Option<std::sync::Arc<dyn crate::live_sessions::LiveSessionIndex>>,
) {
    let hub = std::sync::Arc::clone(hub);
    let probes = probes.clone();
    let path = path.to_path_buf();
    let fingerprint = ops::entry_fingerprint(&entry);
    tokio::spawn(async move {
        let outcome = yi_agent_runtime::reasoning_probe::probe_entry(
            entry.provider,
            &entry.api_url,
            &entry.api_key,
            &entry.model,
            entry.api_style.as_deref(),
        )
        .await;
        let applied = ops::apply_probe_result(&path, &name, &fingerprint, outcome);
        probes.finish(&name);
        if !applied {
            // 条目删了、或探测期间连接字段被改：旧结果作废，不广播。
            return;
        }
        // 只读一次清单：`caps` 与 `limits` 必须来自**同一个**快照，否则两次
        // `load_catalog_from` 之间若有一次写回，广播出去的会是半新半旧的组合。
        let entry = yi_agent_runtime::models::load_catalog_from(&path)
            .models
            .into_iter()
            .find(|m| m.name == name);
        let caps = entry
            .as_ref()
            .and_then(|m| m.reasoning_capabilities.clone());
        let limits = entry.and_then(|m| m.limits);
        // `limits` 与 `name` 下一行都会被移进通知，投递段还要用它们。
        let probed = name.clone();
        let probed_max_images = limits.as_ref().and_then(|limits| limits.max_images);
        let _ = crate::server::write_notification(
            &hub,
            &crate::protocol::Notification::ModelCapabilitiesChanged {
                name,
                reasoning_capabilities: caps,
                limits,
            },
        )
        .await;

        deliver_image_limit(&path, &probed, probed_max_images, live_sessions.as_deref());
    });
}

/// 让正在跑这条模型的会话在下一个轮次边界用上新上限——「探测完就热生效」，
/// 不必等用户重启或重新选模型。
///
/// 只在上限确实得出时才投递：`None` 表示这次探测没有结论（通道不支持、超时、
/// 上游没给出可解析的报错），此时保持不设限，不要拿 0 或猜测值去裁用户的
/// 历史图片。
///
/// 从 `spawn_probe` 抽出来只为可测：探测本身要打真实网络，而这段决策逻辑
/// ——「谁该收到」——不该只能靠端到端探测来验证。
fn deliver_image_limit(
    path: &std::path::Path,
    probed: &str,
    max_images: Option<u32>,
    index: Option<&dyn crate::live_sessions::LiveSessionIndex>,
) {
    let (Some(max_images), Some(index)) = (max_images, index) else {
        return;
    };
    // 重新读清单：调用方的 `entry` 已被移走，而条目归属必须在**最新**清单上
    // 解析（探测写回刚刚改过这个文件）。两次读之间若又有一次写回，最多这次
    // 用上一份稍旧的清单——代价是漏投一次，下次探测或下次装配会补上。
    let catalog = yi_agent_runtime::models::load_catalog_from(path);
    // 锁不许跨 await：`snapshot` 内部取完就放，此后只剩纯内存操作。
    let sessions = index.snapshot();
    for thread_id in sessions_on_entry(&catalog, &sessions, probed) {
        // 投递失败（会话刚好退出，或它的通道满了）不是错误：那个会话下次
        // 装配自然读到新值。
        let _ = index.deliver(
            &thread_id,
            crate::session::SessionCommand::HotApplyImageLimit { max_images },
        );
    }
}

/// 挑出「当前生效条目就是 `probed` 这条」的会话 id。
///
/// 判定走 [`yi_agent_runtime::models::effective_entry_with_injection`] 这条
/// **唯一规则**（会话覆盖 > 清单默认），而不是自己比 provider / api_url：同一
/// provider 下常有多个条目指向同一个网关，按连接字段比会把同源的其它条目一起
/// 改掉，而它们的探测结果可能根本不同。
///
/// `model_injected` 传 `false`：`--model` 注入的会话不来自清单，没有条目可
/// 归属，自然也不该被某个条目的探测结果波及。
///
/// **已知偏差**：`ThreadMeta` 没有记录「本会话是注入启动的」，所以真有一条
/// 注入会话时（CLI / 嵌入宿主经由 `RuntimeConfig::load`），它的 `model_ref` 为
/// `None`，这里会把它当成「跟随默认条目」，从而收到默认条目的上限。桌面的常规
/// 入口不走注入，故不受影响；要真正区分需要给 meta 加 `model_injected` 字段，
/// 代价大于当前收益，故记在这里而不是靠猜。
///
/// 会话覆盖指向一个已删除的条目时，该函数内部会回落到清单默认条目，因此这种
/// 会话会跟着**默认条目**的探测结果走——这正是它当前真实的生效模型。
fn sessions_on_entry(
    catalog: &yi_agent_runtime::models::ModelCatalog,
    sessions: &[(String, Option<String>)],
    probed: &str,
) -> Vec<String> {
    sessions
        .iter()
        .filter(|(_, model_ref)| {
            yi_agent_runtime::models::effective_entry_with_injection(
                catalog,
                model_ref.as_deref(),
                false,
            )
            .is_some_and(|entry| entry.name == probed)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// 探测投递用的只读句柄。`None` = 该宿主没有活会话登记表（裸装配的测试、
/// 嵌入运行时），此时探测只广播、不投递，与热生效上线前逐字一致。
fn live_index(
    state: &crate::rpc::AppState<'_>,
) -> Option<std::sync::Arc<dyn crate::live_sessions::LiveSessionIndex>> {
    state.live_sessions.map(|sessions| {
        std::sync::Arc::clone(sessions)
            as std::sync::Arc<dyn crate::live_sessions::LiveSessionIndex>
    })
}

/// 让当前生效条目就是 `entry_name` 的活会话在下一个轮次边界重建 provider。
///
/// 配置变更（`model/upsert`）是后台驱动的尽力而为热生效：与探测投递的图片上限
/// 同属一条路径，不阻塞 RPC 响应，也不占用户的 `pending_session_command` 槽位。
///
/// 判定是否需要刷新走 [`upsert_needs_live_refresh`]：只有真正影响运行时的字段
/// 变了（或发生了重命名 / 新条目恰好成为默认）才投递，否则零开销返回。
///
/// 只覆盖**活会话**（`state.live_sessions` 登记表）——冷线程下次装配自然读到
/// 新清单，不做全仓库扫描。
fn refresh_live_sessions_after_upsert(
    state: &mut crate::rpc::AppState<'_>,
    entry_name: &str,
    original_name: Option<&str>,
    before: &yi_agent_runtime::models::ModelCatalog,
) {
    if entry_name.is_empty() {
        return;
    }
    let Some(sessions) = state.live_sessions else {
        return;
    };
    let after = yi_agent_runtime::models::load_catalog_from(state.models_path);
    let Some(after_entry) = after.models.iter().find(|m| m.name == entry_name) else {
        return;
    };
    if !upsert_needs_live_refresh(&after, entry_name, original_name, before, after_entry) {
        return;
    }
    // 命中会话的 `ThreadSession.model` 要同步（与 `thread/setModel` 同源）。
    // 借用 `state.threads` 之前先把 `sessions` 的 `Arc` 克隆出来，否则下面
    // 同时持有 `&mut state.threads` 与 `&state` 会冲突。
    let sessions = std::sync::Arc::clone(sessions);
    let preserve_effort = |thread_id: &str| -> bool {
        crate::server::store_lookup(state.threads, state.workspaces, state.cfg, thread_id)
            .read_meta(thread_id)
            .ok()
            .flatten()
            .is_some_and(|meta| meta.reasoning_effort.is_some())
    };
    let rename = original_name.filter(|old| *old != entry_name);

    // 重命名：先把恰好指着旧名的**活**会话迁到新名（注册表内 `model_ref` +
    // 磁盘 meta 原子写 `model_ref` / `model`），再按新名解析并投递。冷线程
    // 下次装配自然读到新清单——spec 明确不做全仓库扫描。
    if let Some(old_name) = rename {
        for (thread_id, model_ref) in sessions.snapshot() {
            if model_ref.as_deref() != Some(old_name) {
                continue;
            }
            sessions.set_model_ref(&thread_id, Some(entry_name.to_string()));
            let effective =
                yi_agent_runtime::models::resolve_effective(state.cfg, &after, Some(entry_name));
            let store =
                crate::server::store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
            if let Err(error) = store.set_model(&thread_id, Some(entry_name), &effective.model) {
                tracing::warn!(%error, thread_id = %thread_id, "failed to migrate renamed model_ref in thread meta");
            }
        }
    }

    let refreshed = deliver_live_model_refresh(
        state.cfg,
        &after,
        entry_name,
        rename,
        sessions.as_ref(),
        &preserve_effort,
    );
    for (thread_id, model) in refreshed {
        if let Some(session) = state.threads.get_mut(&thread_id) {
            session.model = model;
        }
    }
}

/// 比较条目的「影响运行时」字段是否变化。
///
/// 只比较会改变 provider 构造或 agent 配置的字段：连接三件套、模型串、通道
/// 风格、默认 effort、上下文声明、生成上限与探测上限。**不比较** `name`（改名由调用方
/// 单独判定）与 `reasoning_capabilities`（能力缓存不影响运行时代码路径）。
fn entry_runtime_changed(
    old: &yi_agent_runtime::models::ModelEntry,
    new: &yi_agent_runtime::models::ModelEntry,
) -> bool {
    old.provider != new.provider
        || old.api_url != new.api_url
        || old.api_key != new.api_key
        || old.model != new.model
        || old.api_style != new.api_style
        || old.reasoning_effort != new.reasoning_effort
        || old.context_length != new.context_length
        || old.max_tokens != new.max_tokens
        || old.limits != new.limits
}

/// `model/upsert` 写盘后是否值得给活会话投一次热刷新。
///
/// 触发条件（任一）：重命名了；旧条目存在且影响运行时的字段变了；旧条目不存在
/// （新建）且它恰好在这次 upsert 后成为默认条目（首个条目自动成默认，原本跟随
/// 默认的会话也会受影响）。都不满足时返回 `false`，零开销。
fn upsert_needs_live_refresh(
    after: &yi_agent_runtime::models::ModelCatalog,
    entry_name: &str,
    original_name: Option<&str>,
    before: &yi_agent_runtime::models::ModelCatalog,
    after_entry: &yi_agent_runtime::models::ModelEntry,
) -> bool {
    let old_name = original_name.unwrap_or(entry_name);
    if old_name != entry_name {
        return true;
    }
    match before.models.iter().find(|m| m.name == old_name) {
        Some(old) => entry_runtime_changed(old, after_entry),
        None => {
            after.default_model.as_deref() == Some(entry_name)
                && before.default_model.as_deref() != Some(entry_name)
        }
    }
}

/// 判定命中会话、计算各自的 `effective`、投递 `HotRefreshModel`；返回
/// `(thread_id, effective.model)` 供调用方同步内存里的 `ThreadSession.model`。
///
/// 抽成纯函数（不碰 `AppState`）是为了能在单测里用真实清单 + 真实注册表验证
/// 归属与投递，而不必装配整个主循环。
fn deliver_live_model_refresh(
    cfg: &yi_agent_runtime::config::RuntimeConfig,
    after: &yi_agent_runtime::models::ModelCatalog,
    entry_name: &str,
    rename: Option<&str>,
    index: &dyn crate::live_sessions::LiveSessionIndex,
    preserve_effort: &dyn Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let mut refreshed = Vec::new();
    for (thread_id, model_ref) in index.snapshot() {
        // 重命名：把恰好指着旧名的会话先迁到新名，再按新名解析生效配置。
        let effective_ref = if rename.is_some_and(|old| model_ref.as_deref() == Some(old)) {
            Some(entry_name.to_string())
        } else {
            model_ref.clone()
        };
        let on_entry = if model_ref.as_deref() == Some(entry_name)
            || rename.is_some_and(|old| model_ref.as_deref() == Some(old))
        {
            true
        } else {
            yi_agent_runtime::models::effective_entry_with_injection(
                after,
                model_ref.as_deref(),
                false,
            )
            .is_some_and(|entry| entry.name == entry_name)
        };
        if !on_entry {
            continue;
        }
        let effective =
            yi_agent_runtime::models::resolve_effective(cfg, after, effective_ref.as_deref());
        let model = effective.model.clone();
        let _ = index.deliver(
            &thread_id,
            crate::session::SessionCommand::HotRefreshModel {
                effective: Box::new(effective),
                model_ref: effective_ref,
                preserve_session_effort: preserve_effort(&thread_id),
            },
        );
        refreshed.push((thread_id, model));
    }
    refreshed
}

/// 旧条目在 `before` 清单里的查找键：重命名时旧条目挂在 `original_name` 下，
/// 不是新 `name`（按新名查不到会被误判成「新建条目」而触发无谓的重探测）。
fn probe_old_entry_name(name: &str, original_name: Option<&str>) -> String {
    original_name.unwrap_or(name).to_string()
}

/// upsert 成功后的探测判定。
///
/// 触发条件只有两种：**新建条目**（能力必为空），或**连接字段变了**（旧能力
/// 已被 upsert 清空）。只改密钥、只改 `reasoning_effort` 都不该重测——前者不
/// 影响档位支持，后者是用户偏好而非模型能力。纯改名（连接字段未变、能力仍在）
/// 同样不该重测：旧条目按 `original_name` 查找，指纹一致。
fn probe_needs_run(
    before: &yi_agent_runtime::models::ModelCatalog,
    entry: &yi_agent_runtime::models::ModelEntry,
    name: &str,
    original_name: Option<&str>,
) -> bool {
    let old_name = probe_old_entry_name(name, original_name);
    let fingerprint_changed = match before.models.iter().find(|m| m.name == old_name) {
        Some(old) => ops::entry_fingerprint(old) != ops::entry_fingerprint(entry),
        None => true,
    };
    let no_capabilities = entry.reasoning_capabilities.is_none();
    fingerprint_changed || no_capabilities
}

fn maybe_probe_after_upsert(
    state: &crate::rpc::AppState<'_>,
    params: &serde_json::Value,
    before: &yi_agent_runtime::models::ModelCatalog,
) {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if name.is_empty() {
        return;
    }
    let original_name = params
        .get("original_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty() && *s != name);
    let after = yi_agent_runtime::models::load_catalog_from(state.models_path);
    let Some(entry) = after.models.iter().find(|m| m.name == name) else {
        return;
    };
    if !probe_needs_run(before, entry, name, original_name) {
        return;
    }
    // 已经在探测（比如用户刚点了「重新探测」）：别插队，那一轮结果对本条目的
    // 连接字段仍然有效，upsert 没有改动它们。
    if !state.probes.try_begin(name) {
        return;
    }
    spawn_probe(
        state.hub,
        state.probes,
        state.models_path,
        name.to_string(),
        entry.clone(),
        live_index(state),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};

    fn entry(name: &str) -> ModelEntry {
        ModelEntry {
            name: name.to_string(),
            provider: ModelProvider::Openai,
            api_url: "https://same.example/v1".to_string(),
            model: name.to_lowercase(),
            api_key: "k".to_string(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        }
    }

    fn catalog(names: &[&str], default: &str) -> ModelCatalog {
        ModelCatalog {
            models: names.iter().map(|name| entry(name)).collect(),
            default_model: Some(default.to_string()),
            subagent_model: None,
            ..Default::default()
        }
    }

    fn sessions(pairs: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(id, model_ref)| ((*id).to_string(), model_ref.map(str::to_string)))
            .collect()
    }

    /// 判定只看条目名：三个条目共用同一个 provider 与 URL，仍只命中被探测的那个。
    ///
    /// 这条是「不能按 provider/URL 判定」的回归防线——按连接字段比会把同源
    /// 的另外两条一起改掉。
    #[test]
    fn only_sessions_on_the_probed_entry_are_selected() {
        let catalog = catalog(&["Neon", "Sol", "Luna"], "Luna");
        let sessions = sessions(&[
            ("t-neon", Some("Neon")),
            ("t-sol", Some("Sol")),
            ("t-default", None),
        ]);

        let chosen = sessions_on_entry(&catalog, &sessions, "Neon");

        assert_eq!(chosen, vec!["t-neon".to_string()]);
    }

    /// 跟随全局默认的会话（`model_ref == None`），在默认条目被探测时也要命中。
    #[test]
    fn sessions_following_the_default_are_selected_when_the_default_is_probed() {
        let catalog = catalog(&["Luna"], "Luna");
        let sessions = sessions(&[("t-default", None)]);

        let chosen = sessions_on_entry(&catalog, &sessions, "Luna");

        assert_eq!(chosen, vec!["t-default".to_string()]);
    }

    /// 探测别的条目时，跟随默认的会话不该被牵连。
    #[test]
    fn following_the_default_does_not_match_an_unrelated_entry() {
        let catalog = catalog(&["Neon", "Luna"], "Luna");
        let sessions = sessions(&[("t-default", None), ("t-neon", Some("Neon"))]);

        let chosen = sessions_on_entry(&catalog, &sessions, "Neon");

        assert_eq!(chosen, vec!["t-neon".to_string()]);
    }

    /// 会话覆盖指向一个已删除的条目时，实际生效的是默认条目——此时它应当命中
    /// 默认条目的探测，而不是被跳过。
    #[test]
    fn a_session_whose_override_vanished_falls_back_to_the_default() {
        let catalog = catalog(&["Luna"], "Luna");
        let sessions = sessions(&[("t-stale", Some("Deleted"))]);

        let chosen = sessions_on_entry(&catalog, &sessions, "Luna");

        assert_eq!(chosen, vec!["t-stale".to_string()]);
    }

    /// 端到端：探测得出上限后，只把命令投给当前生效条目就是它的会话。
    ///
    /// 走真实的磁盘清单 + 真实的注册表 + 真实的 `deliver_image_limit`，只把
    /// 「探测」这一步换成直接给定结果——探测本身要打真实网络，但「谁该收到」
    /// 这个决策不该只能靠端到端跑一次真实探测来验。
    #[tokio::test]
    async fn the_probe_result_is_delivered_only_to_sessions_on_that_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        yi_agent_runtime::models::save_catalog_to(&path, &catalog(&["Neon", "Sol"], "Sol"))
            .unwrap();

        let sessions = std::sync::Arc::new(crate::live_sessions::LiveSessions::new());
        let mut receivers = Vec::new();
        let mut guards = Vec::new();
        for (thread, model_ref) in [("t-neon", Some("Neon")), ("t-sol", Some("Sol"))] {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            guards.push(crate::live_sessions::LiveSessionRegistration::install(
                std::sync::Arc::clone(&sessions),
                thread,
                model_ref.map(str::to_string),
                tx,
            ));
            receivers.push((thread, rx));
        }

        deliver_image_limit(&path, "Neon", Some(10), Some(sessions.as_ref()));

        for (thread, rx) in &mut receivers {
            let got = rx.try_recv();
            if *thread == "t-neon" {
                match got.expect("the Neon session must be told") {
                    crate::session::SessionCommand::HotApplyImageLimit { max_images } => {
                        assert_eq!(max_images, 10)
                    }
                    _ => panic!("expected HotApplyImageLimit"),
                }
            } else {
                assert!(
                    got.is_err(),
                    "a session on another entry must not be touched"
                );
            }
        }
    }

    /// 探测没有结论时不投递任何人：`None` 是「不知道」，不是「0 张」。
    #[tokio::test]
    async fn an_inconclusive_probe_delivers_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        yi_agent_runtime::models::save_catalog_to(&path, &catalog(&["Neon"], "Neon")).unwrap();

        let sessions = std::sync::Arc::new(crate::live_sessions::LiveSessions::new());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let _guard = crate::live_sessions::LiveSessionRegistration::install(
            std::sync::Arc::clone(&sessions),
            "t-neon",
            Some("Neon".to_string()),
            tx,
        );

        deliver_image_limit(&path, "Neon", None, Some(sessions.as_ref()));

        assert!(
            rx.try_recv().is_err(),
            "an unknown limit must leave the session unconstrained, not trim it to zero"
        );
    }

    /// 清单为空（或被删光）时不选中任何人。
    #[test]
    fn an_empty_catalog_selects_nobody() {
        let catalog = ModelCatalog::default();
        let sessions = sessions(&[("t", None), ("t2", Some("Neon"))]);

        assert!(sessions_on_entry(&catalog, &sessions, "Neon").is_empty());
    }

    /// 从「探测写回清单」一路走到「下一轮请求体真的变窄」。
    ///
    /// 这是本功能唯一一条**真端到端**用例，链路上每一环都是生产设施：真实
    /// 主循环（`run_thread_driver`）、真实清单文件（`save_catalog_to` /
    /// `load_catalog_from`）、真实活会话注册表（`LiveSessionRegistration`）、
    /// 真实投递函数（`deliver_image_limit`）、真实请求裁剪（`Agent`）。
    ///
    /// 只把「探测」这一步换成直接给定结果——探测要打真实网络，但用户看到的
    /// 那条链路（写回 → 归属 → 投递 → 轮次边界 → 请求体）一环都不能省。
    ///
    /// `recorded_image_counts` 记录的是 **provider 实际收到的图片块数**，不是
    /// agent 的配置字段：配置对了而请求体没跟着变，用户照样会被上游 400 拒掉。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_probe_result_reaches_the_next_request_body() {
        use crate::server::tests::model_settings::{
            plain_prompt, recorded_image_counts, spawn_driver_with_images,
        };

        const IMAGES: usize = 11;
        const PROBED: u32 = 10;
        const ENTRY: &str = "Neon";

        // 一份真实清单：条目名就是会话选中的那个。
        let dir = tempfile::TempDir::new().unwrap();
        let models_path = dir.path().join("models.json");
        yi_agent_runtime::models::save_catalog_to(
            &models_path,
            &ModelCatalog {
                models: vec![entry(ENTRY)],
                default_model: Some(ENTRY.to_string()),
                subagent_model: None,
                ..Default::default()
            },
        )
        .unwrap();

        // 真实主循环，基线不限：第一轮必须把 11 张原样发出去。
        let (handle, session_tx, prompt_tx, mut turn_rx, counts) =
            spawn_driver_with_images(IMAGES, None);

        // 把这条 driver 的 thread 登记进真实的活会话表，**登记它的真实投递端**：
        // 这样 `deliver_image_limit` 投出的命令真的落进主循环的 `session_rx`，
        // 而不是被一个另开的 channel 接走。`model_ref` 是条目名，归属判定只看它，
        // 不看 provider 或 URL。
        let sessions = std::sync::Arc::new(crate::live_sessions::LiveSessions::new());
        let _guard = crate::live_sessions::LiveSessionRegistration::install(
            std::sync::Arc::clone(&sessions),
            "thread-hot-image-limit",
            Some(ENTRY.to_string()),
            session_tx.clone(),
        );

        // 第一轮：无上限，11 张原样发出（证明基线真的不限）。
        prompt_tx.send(plain_prompt("turn-1")).await.unwrap();
        let event = tokio::time::timeout(crate::test_support::EVENT_WAIT, turn_rx.recv())
            .await
            .expect("the first turn must finish")
            .expect("the turn channel must stay open");
        assert!(
            matches!(event, crate::server::TurnEvent::Finished { .. }),
            "the first turn must finish normally"
        );
        assert_eq!(
            recorded_image_counts(&counts).first().copied(),
            Some(IMAGES),
            "with no cap the request must carry every image"
        );

        // 探测写回：清单里该条目得到上限 10（写的是真实文件）。
        let mut probed_catalog = yi_agent_runtime::models::load_catalog_from(&models_path);
        probed_catalog.models[0].limits = Some(yi_agent_runtime::models::ModelLimits {
            max_images: Some(PROBED),
            probed_at: 1,
            error: None,
        });
        yi_agent_runtime::models::save_catalog_to(&models_path, &probed_catalog).unwrap();

        // 真实投递：它自己重读清单、按条目名挑出该会话、把命令投进这条 driver
        // 的真实投递端。这一行就是生产里探测结束后走的那一步。
        deliver_image_limit(&models_path, ENTRY, Some(PROBED), Some(sessions.as_ref()));
        // 给 driver 一个空闲窗口去消费这条命令（它此刻没有 turn 在跑）。
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        // 第二轮：必须按探测出的上限裁剪。
        prompt_tx.send(plain_prompt("turn-2")).await.unwrap();
        let event = tokio::time::timeout(crate::test_support::EVENT_WAIT, turn_rx.recv())
            .await
            .expect("the second turn must finish")
            .expect("the turn channel must stay open");
        assert!(
            matches!(event, crate::server::TurnEvent::Finished { .. }),
            "the second turn must finish normally"
        );

        let counts = recorded_image_counts(&counts);
        assert!(
            counts.len() >= 2,
            "expected two provider calls, saw {counts:?}"
        );
        assert_eq!(
            counts[1], PROBED as usize,
            "the probe result must reach the request body: {counts:?}"
        );

        handle.abort();
    }

    /// 端到端（判定 + 投递）：条目 `"A"` 的 `api_url` 改掉后，只把
    /// `HotRefreshModel` 投给当前生效条目是 `"A"` 的活会话，且 `effective`
    /// 带新 URL；条目 `"B"` 上的会话不受影响。
    ///
    /// 与 `the_probe_result_is_delivered_only_to_sessions_on_that_entry` 同款：
    /// 真实活会话注册表 + 真实的判定/投递函数（清单在内存里构造，函数本身不碰磁盘）。
    #[tokio::test]
    async fn upsert_url_change_delivers_hot_refresh_to_matching_live_sessions() {
        let mut before = catalog(&["A", "B"], "B");
        before.models[0].api_url = "https://old.example/v1".to_string();
        let mut after = before.clone();
        after.models[0].api_url = "https://new.example/v1".to_string();

        let sessions = std::sync::Arc::new(crate::live_sessions::LiveSessions::new());
        let (tx_a, mut rx_a) = tokio::sync::mpsc::channel(8);
        let _guard_a = crate::live_sessions::LiveSessionRegistration::install(
            std::sync::Arc::clone(&sessions),
            "t-a",
            Some("A".to_string()),
            tx_a,
        );
        let (tx_b, mut rx_b) = tokio::sync::mpsc::channel(8);
        let _guard_b = crate::live_sessions::LiveSessionRegistration::install(
            std::sync::Arc::clone(&sessions),
            "t-b",
            Some("B".to_string()),
            tx_b,
        );

        let after_entry = after.models.iter().find(|m| m.name == "A").unwrap();
        assert!(
            upsert_needs_live_refresh(&after, "A", None, &before, after_entry),
            "an api_url change must trigger a live refresh"
        );

        let cfg = crate::test_support::test_config();
        let refreshed =
            deliver_live_model_refresh(&cfg, &after, "A", None, sessions.as_ref(), &|_| false);
        assert_eq!(
            refreshed,
            vec![("t-a".to_string(), "a".to_string())],
            "only the session on entry A is refreshed"
        );

        match rx_a.try_recv().expect("the A session must be told") {
            crate::session::SessionCommand::HotRefreshModel {
                effective,
                model_ref,
                preserve_session_effort,
            } => {
                assert_eq!(effective.api_url, "https://new.example/v1");
                assert_eq!(model_ref.as_deref(), Some("A"));
                assert!(!preserve_session_effort);
            }
            _ => panic!("expected HotRefreshModel"),
        }
        assert!(
            rx_b.try_recv().is_err(),
            "a session on another entry must not be touched"
        );
    }

    /// 重命名（`original_name = "A"`, `name = "A2"`）也要触发热刷新，且指向旧名
    /// 的会话被迁到新名：`model_ref` 变成 `"A2"`、`preserve_session_effort` 沿用
    /// meta 判定。为 Task 3 的 `ops::upsert` 重命名语义备好派发侧证据。
    #[tokio::test]
    async fn rename_migrates_session_on_old_name_and_delivers_hot_refresh() {
        let before = catalog(&["A", "B"], "B");
        let after = catalog(&["A2", "B"], "B");

        let after_entry = after.models.iter().find(|m| m.name == "A2").unwrap();
        assert!(upsert_needs_live_refresh(
            &after,
            "A2",
            Some("A"),
            &before,
            after_entry
        ));

        let sessions = std::sync::Arc::new(crate::live_sessions::LiveSessions::new());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let _guard = crate::live_sessions::LiveSessionRegistration::install(
            std::sync::Arc::clone(&sessions),
            "t-a",
            Some("A".to_string()),
            tx,
        );
        let cfg = crate::test_support::test_config();
        let refreshed =
            deliver_live_model_refresh(&cfg, &after, "A2", Some("A"), sessions.as_ref(), &|_| true);
        assert_eq!(refreshed, vec![("t-a".to_string(), "a2".to_string())]);
        match rx
            .try_recv()
            .expect("the renamed session must be refreshed")
        {
            crate::session::SessionCommand::HotRefreshModel {
                effective,
                model_ref,
                preserve_session_effort,
            } => {
                assert_eq!(effective.model, "a2");
                assert_eq!(model_ref.as_deref(), Some("A2"));
                assert!(preserve_session_effort);
            }
            _ => panic!("expected HotRefreshModel"),
        }
    }

    /// 纯重命名（连接字段未变、能力缓存仍在）时，upsert 后的探测判定不得误触发
    /// 重探测：`before` 的旧条目必须按 `original_name` 查找，而不是按新 `name`
    /// 去找（按新名找不到会被误判成「新建条目」）。
    #[test]
    fn pure_rename_does_not_require_a_probe() {
        let mut before = catalog(&["A", "B"], "A");
        before.models[0].reasoning_capabilities =
            Some(yi_agent_runtime::models::ReasoningCapabilities {
                anthropic: Some(yi_agent_runtime::models::ChannelCapability {
                    supported: vec!["low".into(), "high".into()],
                    probed_at: 42,
                    error: None,
                }),
                ..Default::default()
            });
        let mut after = before.clone();
        after.models[0].name = "A-renamed".to_string();
        let after_entry = after.models.iter().find(|m| m.name == "A-renamed").unwrap();

        assert_eq!(
            probe_old_entry_name("A-renamed", Some("A")),
            "A",
            "the old entry must be looked up by original_name"
        );
        assert!(
            !probe_needs_run(&before, after_entry, "A-renamed", Some("A")),
            "a pure rename must not trigger a re-probe"
        );
        // 连接字段变了（即使同时也改了名）仍必须探测。
        let mut changed = after.clone();
        changed.models[0].api_url = "https://other.example/v1".to_string();
        let changed_entry = changed
            .models
            .iter()
            .find(|m| m.name == "A-renamed")
            .unwrap();
        assert!(
            probe_needs_run(&before, changed_entry, "A-renamed", Some("A")),
            "a rename that also changes connection fields must still probe"
        );
        // 没有 original_name（从未命名）时按 name 查找，保持原语义。
        assert_eq!(probe_old_entry_name("A", None), "A");
    }
}
