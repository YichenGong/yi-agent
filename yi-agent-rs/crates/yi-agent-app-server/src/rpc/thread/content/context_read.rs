//! `thread/context/read`：`/context` 的只读快照。
//!
//! 两条路径，与 spec §4.2 / §4.3 一一对应：
//!
//! - **活跃会话**（在 `state.threads` 里）：直接读会话共享的 `ContextInspector`。
//!   若有 `live_settings`，先把热更新的 `compact_ratio` / `compact_threshold` 刷进
//!   元数据（用户刚在设置里改过比例，不必等下一轮装配）。`used_source` 通常是
//!   `measured`（上一轮实测），刚 `/clear` 或 `/compact` 后是 `estimated`。
//! - **冷态会话**（里面有历史、但不在内存）：按 `ThreadStore` 落盘历史 + 生效模型
//!   现算。**不**拉起工具 / MCP 实例，故 `builtin_tools` / `mcp_tools` 记 0；会话
//!   没有 `last_input_tokens`，故 `used_source` 恒为 `estimated`。
//!
//! 与 `diff_read.rs` 的守卫不同，这里**不能**用 `require_known_thread`——它只查
//! 内存表，会拒掉冷态会话。存在性改由两条路径各自证明：活跃路径天然存在，冷态
//! 路径以 `ThreadStore::load` 返回 `Some` 为准；两处都说不存在才报 unknown-thread。

use crate::protocol::{RequestEnvelope, RequestId, RpcError, ThreadContextStatus};
use crate::rpc::{AppState, Flow};
use crate::server::{err_response, ok_response, require_thread_id, store_lookup, write_response};
use std::sync::Arc;
use yi_agent_core::context_status::{ContextMetadata, compute_context_status};
use yi_agent_core::token_estimate::estimate_text_tokens;
use yi_agent_runtime::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH;

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    let Some(thread_id) =
        require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
    else {
        return Ok(Flow::Continue);
    };

    // 活跃路径：句柄 clone 出借用的 `state` 之后，短持锁读快照，绝不跨 await 持锁。
    if let Some(inspector) = state
        .threads
        .get(&thread_id)
        .map(|session| Arc::clone(&session.context_inspector))
    {
        // 热更新刷新：只动 `compact_ratio` / `compact_threshold`。
        //
        // 不在热路径上重渲染 system prompt——那是目录扫描 + skills 解析，`/context`
        // 应当是零阻塞的。`system_prompt_tokens` 保留装配时的值，直到下一次真正
        // 重建 agent 才更新（改 system prompt 需要重启会话，届时会重算）。
        if let Some(binding) = state.live_settings {
            let snapshot = binding.live.refresh();
            let effective = binding.sources.resolve(&snapshot.settings);
            let ratio = effective
                .values
                .get("compact.ratio")
                .and_then(|v| v.as_u64());
            if let Some(ratio) = ratio.map(|v| v.min(u64::from(u32::MAX)) as u32) {
                inspector.update_metadata(|metadata| {
                    // 只有生效比例为正才视为启用；0 表示「自动压缩关闭」，阈值清空。
                    let threshold = (u64::from(metadata.context_window) * u64::from(ratio) / 100)
                        .min(u64::from(u32::MAX)) as u32;
                    metadata.compact_ratio = Some(ratio);
                    metadata.compact_threshold = (ratio > 0 && threshold > 0).then_some(threshold);
                });
            }
        }
        let status = inspector.snapshot();
        let body = serde_json::to_value(ThreadContextStatus::from_core(status, false))
            .unwrap_or(serde_json::Value::Null);
        write_response(state.hub, state.client, ok_response(id, body)).await?;
        return Ok(Flow::Continue);
    }

    // 冷态路径：落盘历史 + 生效模型现算。
    let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
    let load_store = Arc::clone(&store);
    let load_tid = thread_id.clone();
    let loaded = match tokio::task::spawn_blocking(move || load_store.load(&load_tid)).await {
        Ok(Ok(Some(loaded))) => loaded,
        Ok(Ok(None)) => {
            // 内存没有、盘上也没有：这才是真正的 unknown thread。
            write_response(
                state.hub,
                state.client,
                err_response(id, RpcError::unknown_thread(&thread_id)),
            )
            .await?;
            return Ok(Flow::Continue);
        }
        Ok(Err(error)) => {
            write_response(
                state.hub,
                state.client,
                err_response(id, RpcError::internal(error.to_string())),
            )
            .await?;
            return Ok(Flow::Continue);
        }
        Err(join_error) => {
            write_response(
                state.hub,
                state.client,
                err_response(id, RpcError::internal(join_error.to_string())),
            )
            .await?;
            return Ok(Flow::Continue);
        }
    };

    // 与 `thread_config_view` 同一条模型解析路径：会话覆盖 > 整包注入 > 清单默认。
    let catalog = yi_agent_runtime::models::load_catalog_from(state.models_path);
    let effective = yi_agent_runtime::models::resolve_effective(
        state.cfg,
        &catalog,
        loaded.meta.model_ref.as_deref(),
    );

    let context_window = effective
        .model_context_length
        .filter(|&v| v > 0)
        .unwrap_or(FALLBACK_MODEL_CONTEXT_LENGTH);
    // system prompt 现算：冷态没有活的 skills catalog，`build_system_prompt` 只做一次
    // 轻量解析（读 `effective.system_prompt`），足够给出量级正确的估算。
    let system_prompt_tokens = estimate_text_tokens(
        &yi_agent_runtime::bootstrap::build_system_prompt(&effective),
    );
    let metadata = ContextMetadata {
        model: effective.model.clone(),
        context_window,
        context_window_is_default: effective.model_context_length.filter(|&v| v > 0).is_none(),
        compact_threshold: Some(effective.compact_threshold).filter(|&v| v > 0),
        compact_ratio: Some(effective.compact_ratio),
        request_max_images: effective.model_max_images,
        preserve_thinking: loaded.meta.preserve_thinking,
        system_prompt_tokens: u32::try_from(system_prompt_tokens).unwrap_or(u32::MAX),
        // 冷态不拉起工具 / MCP：不猜它们占多少，诚实记 0。
        builtin_tools: Default::default(),
        mcp_tools: Default::default(),
    };

    // `from_messages` 不带 `last_input_tokens` ⇒ `used_source = Estimated`。
    let session = yi_agent_core::Session::from_messages(loaded.messages);
    let status = compute_context_status(&session, &metadata);
    let body = serde_json::to_value(ThreadContextStatus::from_core(status, true))
        .unwrap_or(serde_json::Value::Null);
    write_response(state.hub, state.client, ok_response(id, body)).await?;
    Ok(Flow::Continue)
}
