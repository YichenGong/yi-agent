//! 会话命令：把客户端命令套用到当前会话配置上。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 6）。

use std::sync::Arc;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::protocol::{Notification, ThreadStatus};
use crate::server::{TurnEvent, persist_and_finish_turn, write_notification};
use crate::session::{CompactOutcome, CompactStats, SessionCommand};
use tokio::sync::mpsc;
use yi_agent_core::context_status::{ContextInspector, ContextMetadata, summarize_tools};
use yi_agent_core::token_estimate::estimate_text_tokens;

/// 从生效 `RuntimeConfig` 与一个已装配的 `Agent` 构造会话的上下文元数据快照。
///
/// 与 `/context` 的「装配即算一次」对齐：切模型 / 重载 MCP / 改策略之后由
/// `apply_session_command` 就地把变更写回 `ContextInspector`，无需重新装配。
///
/// 口径：
/// - `context_window`：模型声明窗口（`cfg.model_context_length`，`> 0` 才认）与
///   用户全局软上限（`cfg.max_context_length`）合并，取
///   `combine_context_length`；两边都未设置时回落到 200_000 兜底，并把
///   `context_window_is_default` 置真。
/// - `model_context_length` 只记模型声明窗口，供 `/context` 热路径与实时软上限
///   重新合并。
/// - `compact_threshold` 归一化 `Some(0)` → `None`（自动压缩关闭）。
/// - `system_prompt_tokens` 用当前 `AgentConfig.system_prompt` 估算；真正的 system
///   prompt 由 runtime 在发请求时组装，这里取的是装配时写进 config 的那一份。
pub(crate) fn build_context_metadata(
    cfg: &yi_agent_runtime::config::RuntimeConfig,
    agent: &yi_agent_core::Agent,
) -> ContextMetadata {
    let model_window = cfg.model_context_length.filter(|&v| v > 0);
    let user_max = cfg.max_context_length.filter(|&v| v > 0);
    let window = yi_agent_runtime::config::combine_context_length(user_max, model_window);
    let (builtin_tools, mcp_tools) = summarize_tools(&agent.tools().schemas());
    let agent_cfg = agent.config();
    ContextMetadata {
        model: agent_cfg.model.clone(),
        context_window: window,
        context_window_is_default: user_max.is_none() && model_window.is_none(),
        model_context_length: model_window,
        compact_threshold: agent_cfg.compact_threshold.filter(|&v| v > 0),
        compact_ratio: Some(cfg.compact_ratio),
        // 报**合并后**的生效上限（`min(用户配置, 模型上限)`），与 core 在
        // 安全执行点实际裁图的口径一致：只报模型值，用户设了更小的上限时会
        // 显示一个根本不会发生的张数。
        request_max_images: agent_cfg
            .effective_request_max_images()
            .and_then(|v| u32::try_from(v).ok()),
        preserve_thinking: agent_cfg.preserve_thinking,
        system_prompt_tokens: agent_cfg
            .system_prompt
            .as_deref()
            .map(estimate_text_tokens)
            .unwrap_or(0) as u32,
        builtin_tools,
        mcp_tools,
    }
}

/// 切模型后重算「窗口 / 阈值 / 比例 / 图片上限」这组跟随模型的元数据。
///
/// 图片上限取 `agent_cfg` 的**合并值**，不取 `cfg.model_max_images`：后者只是
/// 模型探测值，用户通过 `vision.max_history_images` 设的上限更小时，卡片必须报
/// 那个更小的值。`agent_cfg` 是重建后 agent 的配置，`request_max_images` 已被
/// 换成新条目的模型上限、`user_max_history_images` 已由
/// [`live_user_max_history_images`] 从实时快照刷新（不是装配期的旧值）——合并
/// 就在 [`yi_agent_core::AgentConfig::effective_request_max_images`] 里发生。
fn sync_model_metadata(
    inspector: &ContextInspector,
    cfg: &yi_agent_runtime::config::RuntimeConfig,
    agent_cfg: &yi_agent_core::AgentConfig,
) {
    let model_window = cfg.model_context_length.filter(|&v| v > 0);
    // 启动配置里的软上限只用于装配这一刻；之后用户在设置里改 `compact.max_context_length`
    // 时，`/context` 热路径会按 live 绑定重新合并（见 `context_read.rs`）。
    let user_max = cfg.max_context_length.filter(|&v| v > 0);
    let window = yi_agent_runtime::config::combine_context_length(user_max, model_window);
    let threshold = yi_agent_runtime::config::compact_threshold_for(window, cfg.compact_ratio);
    inspector.update_metadata(|m| {
        m.model = cfg.model.clone();
        m.context_window = window;
        m.context_window_is_default = user_max.is_none() && model_window.is_none();
        m.model_context_length = model_window;
        m.compact_threshold = (cfg.compact_ratio > 0 && threshold > 0).then_some(threshold);
        m.compact_ratio = Some(cfg.compact_ratio);
        m.request_max_images = agent_cfg
            .effective_request_max_images()
            .and_then(|v| u32::try_from(v).ok());
    });
}

/// 恢复会话:`Some` 时用载入的历史覆盖 agent 的 session,`None` 时保持新建的空 session。
///
/// 用 `set_session_messages` 就地替换内容而不是 `with_session` 换成新 `Arc`:会话
/// 句柄可能已被委派工具的 `CallerContext` 绑定(见 [`wrap_for_delegation`]),
/// 换 `Arc` 会让那枚句柄指向被丢弃的旧会话,`fork` 便再也看不到这位调用者的记录。
pub(crate) fn apply_session(
    agent: &mut yi_agent_core::Agent,
    session: Option<yi_agent_core::Session>,
) {
    if let Some(s) = session {
        agent.set_session_messages(s.messages().to_vec());
        // `set_session_messages` 只搬消息；用量基线必须一起搬，否则 resume 载入的
        // 判据在 live 句柄上归零，`maybe_auto_compact` 首轮直接短路（读到 `None`）。
        // 三项追踪（prompt 总量 / output / 本地估算）同源搬运，句柄仍是同一个 Arc。
        agent.session_handle().lock().unwrap().adopt_token_state(&s);
    }
}
/// 读**当前**的用户历史图片上限（`vision.max_history_images`）。
///
/// `agent.config().user_max_history_images` 是**启动时**的值：用户随后在设置里
/// 清空或放宽，它不会跟着变。装配点（`SetModel` / `HotApplyImageLimit`）要刷新
/// `/context` 卡片，必须读热快照，否则「放宽」永远到不了卡片——热态读路径只
/// 收紧、不放大，正是靠这两个装配点负责放大方向。
///
/// 返回 `None` = 没有绑定或快照读取失败，调用方应保留原值（不能把「读不到」
/// 当成「用户取消上限」，那会把一个真实生效的上限抹掉）。
fn live_user_max_history_images(agent: &yi_agent_core::Agent) -> Option<Option<u32>> {
    agent
        .live_settings_source()
        .and_then(|source| source.snapshot().ok())
        .map(|snapshot| snapshot.max_history_images)
}

/// Carry the live-settings bindings from `source` onto a freshly rebuilt agent.
///
/// Every rebuild below (`SetModel`, `SetReasoningEffort`, `ReloadMcp`,
/// `SetPreserveThinking`) replaces the `Agent` value. The session `Arc`, the
/// tool registry and the permission path are already preserved one by one; the
/// live-settings source and the provider admission gate must be too. Dropping
/// them would silently freeze the thread's runtime settings at the values it
/// was started with, and a manual `/compact` would stop taking its own lease.
fn carry_live_bindings(
    mut rebuilt: yi_agent_core::Agent,
    source: &yi_agent_core::Agent,
) -> yi_agent_core::Agent {
    if let Some(live) = source.live_settings_source() {
        rebuilt.set_live_settings(live);
    }
    if let Some(gate) = source.provider_turn_gate() {
        rebuilt = rebuilt.with_provider_turn_gate(gate);
    }
    rebuilt
}

/// 按新的生效配置重建 `Agent` 与 `provider`（不更新调用方句柄）。
///
/// `SetModel` 与将来的模型热刷新共用：先构造新 `provider`，失败即返回
/// `Err`，调用方的 `agent` / `provider` / `config` 原样保留（「绝不半重建」）。
/// 新 `AgentConfig` 只覆盖跟随模型的字段（`model` / `compact_threshold` /
/// `request_max_images`；`user_max_history_images` 从热快照刷新），其余字段
/// 沿用 `agent.config()`，避免切模型顺带重置别的设置。
///
/// `preserve_session_effort` 为真时保留会话当前的 `gen_params.reasoning_effort`
/// （由 `thread/setReasoningEffort` 写进 `agent.config()`）；为假时改用
/// `effective.reasoning_effort`。
///
/// 三样必须原样保留：session `Arc`（否则委派 caller 读不到本会话）、工具
/// 注册表、审批路径（checker + decision_rx），并携带 live 绑定。
fn rebuild_agent_for_model(
    agent: &yi_agent_core::Agent,
    effective: &yi_agent_runtime::config::RuntimeConfig,
    preserve_session_effort: bool,
) -> Result<(Arc<dyn yi_agent_core::Provider>, yi_agent_core::Agent), String> {
    // provider 构造放在最前：失败就在这里短路，`agent` 尚未被消费，原样返回。
    // 这是「绝不半重建」的关键——绝不在换了 config/句柄之后才发现造不出 provider。
    let new_provider = yi_agent_runtime::bootstrap::build_provider(effective)
        .map_err(|error| error.to_string())?;
    // 新 cfg 覆盖跟随模型的字段（model / compact_threshold / request_max_images；
    // provider/api_url/api_key 已烤进新 provider；其余 budget/system_prompt 等沿用
    // 原 config，避免切模型顺带重置别的设置）。
    let mut next_config = agent.config().clone();
    next_config.model = effective.model.clone();
    // 用户上限只来自热快照：`agent.config()` 里的那份可能是启动值，
    // 用户随后清空/放宽过。不刷新就会让 `/context` 卡在旧值上（热态
    // 读路径刻意只收紧，放大方向由本装配点负责）。
    if let Some(live) = live_user_max_history_images(agent) {
        next_config.user_max_history_images = live.map(|n| n as usize);
    }
    // 自动压缩阈值跟模型窗口走：切模型后必须同步到 `AgentConfig`，否则 `/context`
    // 报新阈值、实际压缩却仍按旧模型阈值触发。窗口口径与装配一致：
    // `combine_context_length(软上限, 模型窗口)`，未声明时 200k 兜底。
    next_config.compact_threshold = {
        let window = yi_agent_runtime::config::combine_context_length(
            effective.max_context_length,
            effective.model_context_length,
        );
        let threshold =
            yi_agent_runtime::config::compact_threshold_for(window, effective.compact_ratio);
        (effective.compact_ratio > 0 && threshold > 0).then_some(threshold)
    };
    // 图片张数上限是**模型属性**，必须跟着换：不同条目的上限可以不同，
    // 沿用旧值会让新模型按旧模型的额度裁图（切到更宽松的条目后仍在丢图，
    // 切到更严的条目则被上游 400 拒）。探测写回的热生效改的也是同一个
    // 字段，两者必须同源——否则谁后写谁生效，行为取决于时序。
    next_config.request_max_images = effective.model_max_images.map(|n| n as usize);
    if !preserve_session_effort {
        next_config.gen_params.reasoning_effort = effective.reasoning_effort.clone();
    }
    // 三样必须原样保留：session `Arc`（否则委派 caller 读不到本会话）、
    // 工具注册表、审批路径（checker + decision_rx）。与
    // [`rebuild_thread_agent_with_theme`] 的语义一致。
    let session_handle = agent.session_handle();
    let tools = agent.tools();
    let permission = agent.permission_checker();
    let decision = agent.decision_rx();
    let mut rebuilt = yi_agent_core::Agent::new(new_provider.clone(), tools, next_config)
        .with_session_arc(session_handle);
    if let (Some(checker), Some(rx)) = (permission, decision) {
        rebuilt = rebuilt.with_permission(checker, rx);
    }
    rebuilt = carry_live_bindings(rebuilt, agent);
    Ok((new_provider, rebuilt))
}

/// 在**没有 turn 在跑**的时刻执行一条会话命令，返回（可能被重建过的）agent。
///
/// 清空与压缩都**就地**替换会话内容(`set_session_messages`),不换 `Arc`:同一
/// 会话句柄可能已被委派工具的 `CallerContext` 绑定,换句柄会让 `fork` 读到被丢弃
/// 的旧记录。
///
/// `provider` / `config` 是 driver 持有的「权威句柄」：`SetModel` 成功后会把新
/// provider 与紧随其后的 `AgentConfig` 写回，后续不换 provider 的重建臂
/// （`SetReasoningEffort` / `ReloadMcp` / `SetPreserveThinking` /
/// `HotApplyImageLimit`）也把 `agent.config()` 写回 `config`，确保这些句柄与
/// 当前 `Agent` 同步，不会在后续再重建时回退旧值。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_session_command(
    mut agent: yi_agent_core::Agent,
    command: SessionCommand,
    provider: &mut Arc<dyn yi_agent_core::Provider>,
    config: &mut yi_agent_core::AgentConfig,
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    hub: &crate::broadcast::Broadcaster,
    turn_tx: &mpsc::Sender<TurnEvent>,
    status: &Arc<std::sync::Mutex<ThreadStatus>>,
    mcp: Option<&Arc<yi_agent_mcp::McpManager>>,
    mcp_workdir: &std::path::Path,
    pending: &mut super::persist::PendingPersistence,
    // `/context` 的共享快照句柄。`None` 只出现在不关心上下文状态的单测调用点；
    // driver 恒传 `Some`，命令成功后同步元数据。
    inspector: Option<&Arc<ContextInspector>>,
) -> (yi_agent_core::Agent, Result<(), String>) {
    let mut persisted = Ok(());
    match command {
        SessionCommand::PauseWriter { reply } => {
            let _ = reply.send(Err("writer has not reached the idle boundary".into()));
        }
        SessionCommand::Clear { reply } => {
            agent.set_session_messages(Vec::new());
            // 手动清空丢掉了历史里已注入的持久模式指令块：通知控制器复位，
            // 下一轮推理才会重新注入完整的 `<persistent_mode>` 块（spec §3.2.4）。
            if let Some(controller) = agent.config().persistent_mode.as_ref() {
                controller.on_compaction();
            }
            // `set_session_messages` 只换消息，不碰三项用量追踪；若不在此清零，
            // 清空后仍留着一个陈旧的（可能很大的）计数，`maybe_auto_compact` 会在
            // 下一轮立刻误触发一次压缩。旧实现换的是全新 `Session`（计数为 `None`），
            // 这里补回那个语义——与 CLI 的 `/clear` 路径一致。
            agent
                .session_handle()
                .lock()
                .unwrap()
                .clear_token_tracking();
            let truncate = store.truncate(thread_id);
            if let Err(e) = &truncate {
                eprintln!("[app-server] failed to truncate thread log {thread_id}: {e}");
            }
            // 世代递增：/clear 让可见内容集合从"有"变"无"，客户端手上的内容就此
            // 结构性不一致，必须靠 epoch 变化才能被判为过期（spec §3）。这是**唯一**
            // 的递增点——`compact` 不在此列，它不丢 item（spec §1.2）。
            // 失败只记 stderr：清空本身已成功，世代滞后最坏让客户端做一次多余的
            // 全量 resume（幂等），绝不因此让 clear 报错。
            if truncate.is_ok() {
                if let Err(e) = store.bump_content_epoch(thread_id) {
                    eprintln!("[app-server] failed to bump content epoch ({thread_id}): {e}");
                }
                // clear 是唯一真正清空可见内容的路径：世代已递增，游标也必须清掉，
                // 否则 listAll 会继续报一个已被删除的 item id。
                // 与上面的 bump 同款：失败只记 stderr，绝不让 clear 报错。
                if let Err(e) = store.set_last_item_id(thread_id, None) {
                    eprintln!("[app-server] failed to clear last_item_id for {thread_id}: {e}");
                }
            }
            // 不是 turn 收尾：turn_id 传 None（不发 Finished），也不 touch meta。
            persisted = persist_and_finish_turn(
                thread_id,
                None,
                // 不是回合结束（turn_id 为 None），完成时刻不写盘；传 0 明示。
                0,
                // 同理：会话命令不属于任何回合，不带计时。
                None,
                None,
                None,
                &[],
                &[],
                &[],
                &agent,
                Vec::new(),
                None,
                // 会话命令不产生 provider 调用：本轮累加值为空。
                None,
                store,
                hub,
                turn_tx,
                status,
                pending,
            )
            .await;
            // `truncate` 返回 io::Result<bool>，而 reply 通道是 Result<(), String>。
            persisted = truncate
                .map(|_| ())
                .map_err(|e| e.to_string())
                .and(persisted);
            let _ = reply.send(persisted.clone());
        }
        SessionCommand::Compact { reply } => {
            let session = agent.session();
            // 压缩前后的量化对比要在**压缩前**取样：`set_session_messages` 之后
            // 旧历史就没了，晚一步取到的就是压缩后的数字。
            let before_messages = session.messages().len();
            let before_tokens = yi_agent_core::estimate_messages_tokens(session.messages());
            // A manual compaction is its own provider operation: it takes an
            // independent lease from the same gate the run uses and reads the
            // compaction fields of the latest settings (never the normal system
            // prompt, never the previous turn's consumed budget). Both bindings
            // are read from the agent so a host that injects them later needs no
            // change here; unbound agents keep the static behaviour.
            let live_source = agent.live_settings_source();
            let gate = agent.provider_turn_gate();
            let outcome = match yi_agent_core::compact::compact_session_with_live_settings(
                &*provider,
                &*config,
                &session,
                live_source.as_deref(),
                gate.as_deref(),
            )
            .await
            {
                Ok(Some(compacted)) => {
                    let after_messages = compacted.messages().len();
                    let after_tokens =
                        yi_agent_core::estimate_messages_tokens(compacted.messages());
                    // Replace the contents in place so the session `Arc` — and
                    // any `CallerContext` bound to it — stays valid.
                    agent.set_session_messages(compacted.messages().to_vec());
                    // 手动压缩同样丢掉了已注入的持久模式指令块：复位控制器，
                    // 下一轮推理重新注入完整的 `<persistent_mode>` 块（spec §3.2.4）。
                    if let Some(controller) = agent.config().persistent_mode.as_ref() {
                        controller.on_compaction();
                    }
                    // The replaced session used to be brand new, so its token
                    // tracking meant "no measurement yet". Keep that: a stale
                    // pre-compaction count would re-trigger auto-compaction on
                    // the very next turn.
                    agent
                        .session_handle()
                        .lock()
                        .unwrap()
                        .clear_token_tracking();
                    CompactOutcome::Compacted(CompactStats {
                        before_messages,
                        after_messages,
                        before_tokens,
                        after_tokens,
                    })
                }
                Ok(None) => CompactOutcome::NotReduced,
                Err(e) => CompactOutcome::Failed(e.to_string()),
            };
            persisted = persist_and_finish_turn(
                thread_id,
                None,
                // 不是回合结束（turn_id 为 None），完成时刻不写盘；传 0 明示。
                0,
                // 同理：会话命令不属于任何回合，不带计时。
                None,
                None,
                None,
                &[],
                &[],
                &[],
                &agent,
                Vec::new(),
                None,
                // 会话命令不产生 provider 调用：本轮累加值为空。
                None,
                store,
                hub,
                turn_tx,
                status,
                pending,
            )
            .await;
            let _ = reply.send(match &persisted {
                Ok(()) => outcome,
                Err(e) => CompactOutcome::Failed(e.clone()),
            });
        }
        SessionCommand::SetModel {
            effective,
            model_ref,
            reply,
        } => {
            // provider 构造放在最前：失败就在这里短路，`agent` 尚未被消费，原样返回。
            // 这是「绝不半重建」的关键——绝不在换了 config/句柄之后才发现造不出 provider。
            // `preserve_session_effort = true`：effort 覆盖（`thread/setReasoningEffort`）
            // 存在 `agent.config().gen_params` 里，切模型不该顺带把它重置回条目默认。
            let (new_provider, rebuilt) = match rebuild_agent_for_model(&agent, &effective, true) {
                Ok(built) => built,
                Err(error) => {
                    tracing::warn!(%error, ?model_ref, "session model switch failed; keeping the old agent");
                    let _ = reply.send(Err(error));
                    return (agent, persisted);
                }
            };
            tracing::info!(model = %effective.model, ?model_ref, "session model switched");
            // `/context`：切模型后窗口 / 阈值 / 比例 / 图片上限这组跟随模型的元数据
            // 必须同步，否则 `/context` 仍按旧模型的分母报余量。`effective` 是本次
            // 切到的条目，与 `next_config`/`rebuilt` 一致。
            if let Some(inspector) = inspector {
                // 用**重建后**的配置算合并值：`request_max_images` 已是新条目的
                // 模型上限，`user_max_history_images` 在这次 `SetModel` 开头就已
                // 从实时快照刷新过（见 `live_user_max_history_images`）。只沿用
                // `agent.config().clone()` 会把装配期的旧上限带过来，导致用户
                // 清空设置后 `/context` 永远报旧值。
                sync_model_metadata(inspector, &effective, rebuilt.config());
            }
            // Design §5.3 step 4:重建成功后广播本会话的生效模型,让所有订阅该
            // thread 的客户端(桌面 + 手机)立刻刷新,无需轮询。
            //
            // 在此直接广播、而非让 driver 经事件流走 Translator:`SetModel` 只在
            // **没有 turn 在跑**时经本函数执行,此刻不存在 `agent.run()` 的事件流
            // 来承载 `AgentEvent::ModelChanged`(translator 仅在本轮 stream 上被
            // 驱动)。直接广播与「重建完成」同一时刻发生;Translator 侧那条臂保留,
            // 供将来事件流真的承载该事件时复用。
            let _ = write_notification(
                hub,
                &Notification::ModelChanged {
                    thread_id: thread_id.to_string(),
                    model: effective.model.clone(),
                },
            )
            .await;
            *provider = new_provider;
            agent = rebuilt;
            *config = agent.config().clone();
            let _ = reply.send(persisted.clone());
        }
        SessionCommand::SetReasoningEffort { effort, reply } => {
            // effort 不烤进 provider（URL/key 未变），故复用当前 `provider`，
            // 只换 `AgentConfig.gen_params.reasoning_effort` 后重建 agent。
            // 三样必须原样保留：session `Arc`、工具注册表、审批路径
            // （checker + decision_rx）。与 `SetModel` 的重建语义一致。
            let mut next_config = agent.config().clone();
            next_config.gen_params.reasoning_effort = effort.clone();
            let session_handle = agent.session_handle();
            let tools = agent.tools();
            let permission = agent.permission_checker();
            let decision = agent.decision_rx();
            let mut rebuilt = yi_agent_core::Agent::new(Arc::clone(provider), tools, next_config)
                .with_session_arc(session_handle);
            if let (Some(checker), Some(rx)) = (permission, decision) {
                rebuilt = rebuilt.with_permission(checker, rx);
            }
            rebuilt = carry_live_bindings(rebuilt, &agent);
            tracing::info!(?effort, "session reasoning effort switched");
            let _ = reply.send(Ok(()));
            agent = rebuilt;
            *config = agent.config().clone();
        }
        SessionCommand::ReloadMcp { reply } => match mcp {
            // 没有 manager 就没什么可重载的。这不该发生(mcp_reload 工具在
            // 无配置时也会带一个空 manager),但如实回错好过假装成功。
            None => {
                let _ = reply.send(Err("本会话没有可用的 MCP 管理器".into()));
            }
            Some(mcp) => {
                let report = mcp.reload(mcp_workdir, yi_agent_mcp::now_unix()).await;
                let failures: Vec<String> = report
                    .servers
                    .iter()
                    .filter_map(|s| s.error.as_ref().map(|e| format!("{}: {e}", s.name)))
                    .collect();

                // 用刷新后的工具集重建 agent:三样照旧保留(session `Arc`、
                // 审批路径),与 `SetModel` / `SetReasoningEffort` 的重建语义一致。
                let mut refreshed = (*agent.tools()).clone();
                mcp.refresh_registry(&mut refreshed);
                let next_config = agent.config().clone();
                let session_handle = agent.session_handle();
                let permission = agent.permission_checker();
                let decision = agent.decision_rx();
                let mut rebuilt = yi_agent_core::Agent::new(
                    Arc::clone(provider),
                    std::sync::Arc::new(refreshed),
                    next_config,
                )
                .with_session_arc(session_handle);
                if let (Some(checker), Some(rx)) = (permission, decision) {
                    rebuilt = rebuilt.with_permission(checker, rx);
                }
                rebuilt = carry_live_bindings(rebuilt, &agent);
                tracing::info!(
                    servers = report.servers.len(),
                    failed = failures.len(),
                    "session MCP config reloaded"
                );
                // `/context`：工具集换了，内置 / MCP 工具桶必须按新 registry 重算，
                // 否则 /context 仍按旧工具定义报工具占用。
                if let Some(inspector) = inspector {
                    let (builtin_tools, mcp_tools) = summarize_tools(&rebuilt.tools().schemas());
                    inspector.update_metadata(|m| {
                        m.builtin_tools = builtin_tools;
                        m.mcp_tools = mcp_tools;
                    });
                }
                agent = rebuilt;
                *config = agent.config().clone();
                let _ = reply.send(if failures.is_empty() {
                    Ok(())
                } else {
                    Err(format!("部分 server 探测失败: {}", failures.join("；")))
                });
            }
        },
        SessionCommand::SetPreserveThinking { preserve, reply } => {
            // provider 不变（开关不烤进 URL/key），故复用当前 `provider`，只把
            // `AgentConfig.preserve_thinking` 换掉后重建 agent。
            //
            // **先**把 strip 落到共享 session 本体：`preserve_thinking` 只影响请求
            // 副本（见 core 的 `run_loop`），若不在此就地剥离，落盘/展示的权威
            // transcript 仍带着凭证，重开会话后它们会「复活」——与「关闭保留」的
            // 开关语义直接矛盾（spec §4.1）。`set_session_messages` 与
            // `session_handle()` 摸的是同一个 `Arc<Mutex<Session>>`，故先写后取。
            if !preserve {
                let stripped = yi_agent_core::strip_thinking(agent.session().messages());
                agent.set_session_messages(stripped);
            }
            let mut next_config = agent.config().clone();
            next_config.preserve_thinking = preserve;
            // 三样必须原样保留：session `Arc`（否则委派 caller 读不到本会话）、
            // 工具注册表、审批路径（checker + decision_rx）。与
            // `SetReasoningEffort` 的重建语义一致。
            let session_handle = agent.session_handle();
            let tools = agent.tools();
            let permission = agent.permission_checker();
            let decision = agent.decision_rx();
            let mut rebuilt = yi_agent_core::Agent::new(Arc::clone(provider), tools, next_config)
                .with_session_arc(session_handle);
            if let (Some(checker), Some(rx)) = (permission, decision) {
                rebuilt = rebuilt.with_permission(checker, rx);
            }
            rebuilt = carry_live_bindings(rebuilt, &agent);
            tracing::info!(preserve, "session preserve-thinking switched");
            agent = rebuilt;
            *config = agent.config().clone();
            // `/context`：保留思考开关是策略摘要的一项，立即同步。
            if let Some(inspector) = inspector {
                inspector.update_metadata(|m| m.preserve_thinking = preserve);
            }
            // 立即把（可能已剥离的）会话状态落盘：否则「关闭后、下一轮开始前」
            // 重开会话，日志最后一行仍是切换前那条带凭证的记录，凭证就此「复活」
            // ——与「关闭保留」的语义矛盾（spec §7.4：关闭时落盘结果同样被剥离）。
            // 必须在 `agent = rebuilt` **之后**调用：`persist_and_finish_turn` 会读
            // `agent.config().preserve_thinking` 决定落盘副本是否剥离，读到旧值就
            // 会在关闭时仍把凭证写盘。与 `Clear` / `Compact` 同款：`turn_id` 传
            // `None`（不发 Finished），也不 touch meta（meta 已由 RPC 层落盘）。
            persisted = persist_and_finish_turn(
                thread_id,
                None,
                // 不是回合结束（turn_id 为 None），完成时刻不写盘；传 0 明示。
                0,
                // 同理：会话命令不属于任何回合，不带计时。
                None,
                None,
                None,
                &[],
                &[],
                &[],
                &agent,
                Vec::new(),
                None,
                // 会话命令不产生 provider 调用：本轮累加值为空。
                None,
                store,
                hub,
                turn_tx,
                status,
                pending,
            )
            .await;
            let _ = reply.send(persisted.clone());
        }
        SessionCommand::HotApplyImageLimit { max_images } => {
            // 探测出的张数上限到了。上限不烤进 provider（URL/key/model 都未变），
            // 故复用当前 provider，只换 `request_max_images` 后重建 agent
            // ——与 `SetReasoningEffort` 的重建语义逐条一致。
            //
            // 三样必须原样保留：session `Arc`（否则委派 caller 读不到本会话）、
            // 工具注册表、审批路径（checker + decision_rx）。
            //
            // **没有 reply**：这条命令由后台探测任务投递，没有调用方在等回执，
            // 因此这里不 send、也不返回 Err——失败无从报告，也不该报告。
            let mut next_config = agent.config().clone();
            next_config.request_max_images = Some(max_images as usize);
            // 同上：装配点负责把「用户放宽/清空上限」带进 `/context`。
            if let Some(live) = live_user_max_history_images(&agent) {
                next_config.user_max_history_images = live.map(|n| n as usize);
            }
            // 探测值只是**模型上限**，不能写进用户抽屉：赋值之后立刻算一次合并值，
            // 后面写 inspector 用它。若把 `Some(max_images)` 直接当生效值，
            // 用户设的更小上限会被这张卡片谎报成更大的数。
            let effective_max_images = next_config.effective_request_max_images();
            let session_handle = agent.session_handle();
            let tools = agent.tools();
            let permission = agent.permission_checker();
            let decision = agent.decision_rx();
            let mut rebuilt = yi_agent_core::Agent::new(Arc::clone(provider), tools, next_config)
                .with_session_arc(session_handle);
            if let (Some(checker), Some(rx)) = (permission, decision) {
                rebuilt = rebuilt.with_permission(checker, rx);
            }
            rebuilt = carry_live_bindings(rebuilt, &agent);
            tracing::info!(max_images, "session image limit applied from probe");
            // `/context`：图片上限是策略摘要的一项，热生效后立即同步。
            if let Some(inspector) = inspector {
                let reported = effective_max_images.and_then(|v| u32::try_from(v).ok());
                inspector.update_metadata(|m| m.request_max_images = reported);
            }
            agent = rebuilt;
            *config = agent.config().clone();
        }
        SessionCommand::HotRefreshModel {
            effective,
            model_ref,
            preserve_session_effort,
        } => {
            // 条目在设置里被改过（URL / key / 模型等）：用新条目重建 provider 与
            // agent。构造失败（例如用户临时清空了 key）就保留旧 agent / 旧
            // provider——这是后台热生效，绝不能让一个坏配置把活会话打崩或半重建。
            //
            // **没有 reply**：和 `HotApplyImageLimit` 同类，失败无从报告，也不该报告。
            //
            // 必须在 `agent = rebuilt` 之前算：一旦赋值就丢了旧 agent 的模型。
            // 只有模型真的变了才广播 `thread/modelChanged`（例如只改 `api_url`
            // 不该让客户端重新拉一次模型名）；与 `SetModel` 一样直接广播，
            // 让所有订阅该 thread 的客户端立刻刷新。
            let model_changed = agent.config().model != effective.model;
            match rebuild_agent_for_model(&agent, &effective, preserve_session_effort) {
                Ok((new_provider, rebuilt)) => {
                    tracing::info!(model = %effective.model, ?model_ref, "live session model refreshed");
                    // `/context`：窗口 / 阈值 / 比例 / 图片上限这组跟随模型的元数据
                    // 必须同步，否则仍按旧条目报余量。
                    if let Some(inspector) = inspector {
                        sync_model_metadata(inspector, &effective, rebuilt.config());
                    }
                    if model_changed {
                        let _ = write_notification(
                            hub,
                            &Notification::ModelChanged {
                                thread_id: thread_id.to_string(),
                                model: effective.model.clone(),
                            },
                        )
                        .await;
                    }
                    *provider = new_provider;
                    agent = rebuilt;
                    *config = agent.config().clone();
                }
                Err(error) => {
                    tracing::warn!(%error, ?model_ref, "live session model refresh failed; keeping previous agent");
                }
            }
        }
    }
    (agent, persisted)
}
