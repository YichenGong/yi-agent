//! `thread/context/read`：`/context` 的只读快照。
//!
//! 两条路径，与 spec §4.2 / §4.3 一一对应：
//!
//! - **活跃会话**（在 `state.threads` 里）：直接读会话共享的 `ContextInspector`。
//!   若有 `live_settings`，先按热更新的 `compact.ratio` 与
//!   `compact.max_context_length` 重新合并窗口 / 阈值并刷进元数据（用户刚在
//!   设置里改过，不必等下一轮装配）。`system_prompt_tokens`
//!   不在此刷新——见下面对「已知偏离」的说明。`used_source` 通常是 `measured`
//!   （上一轮实测），刚 `/clear` 或 `/compact` 后是 `estimated`。
//! - **冷态会话**（里面有历史、但不在内存）：按 `ThreadStore` 落盘历史 + 生效模型
//!   现算。**不**拉起工具 / MCP 实例，故 `builtin_tools` / `mcp_tools` 记 0；会话
//!   没有 `last_input_tokens`，故 `used_source` 恒为 `estimated`。
//!
//! 与 `diff_read.rs` 的守卫不同，这里**不能**用 `require_known_thread`——它只查
//! 内存表，会拒掉冷态会话。存在性改由两条路径各自证明：活跃路径天然存在，冷态
//! 路径以 `ThreadStore::load` 返回 `Some` 为准；两处都说不存在才报 unknown-thread。

use crate::protocol::{RequestEnvelope, RequestId, RpcError, ThreadContextStatus};
use crate::rpc::{AppState, Flow};
use crate::server::{require_thread_id, store_lookup};
use std::sync::Arc;
use yi_agent_core::context_status::{ContextMetadata, compute_context_status};
use yi_agent_core::token_estimate::estimate_text_tokens;
use yi_agent_runtime::config::{combine_context_length, compact_threshold_for};

/// 读取 live 绑定里 `/context` 关心的压缩字段：`compact.max_context_length` 与
/// `compact.ratio`。
///
/// `None` = 进程没有绑定（静态配置行为）。有绑定时一定返回 `Some`：未设置的
/// 软上限是 `None`（跟随模型声明窗口），比例由 `resolve` 填默认值。热、冷两条
/// 路径共用这一个入口，避免两边各自解析导致口径分叉。
fn live_compact_fields(state: &AppState<'_>) -> Option<(Option<u32>, Option<u32>)> {
    let binding = state.live_settings?;
    let snapshot = binding.live.refresh();
    let effective = binding.sources.resolve(&snapshot.settings);
    let ratio = effective
        .values
        .get("compact.ratio")
        .and_then(|v| v.as_u64())
        .map(|v| v.min(u64::from(u32::MAX)) as u32);
    let max_context_length = effective
        .values
        .get("compact.max_context_length")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());
    Some((max_context_length, ratio))
}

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
        // 热更新刷新：把实时的 `compact.ratio` 与 `compact.max_context_length`
        // 合并进窗口 / 阈值。
        //
        // 口径与 runtime 唯一真源一致：`window = combine_context_length(live_max,
        // model_context_length)`，`context_window_is_default` 只在两者都未设置时
        // 为真，`compact_threshold = compact_threshold_for(window, ratio)`。每次都
        // 从 `metadata.model_context_length`（装配/切模型写入的模型声明窗口）重新
        // 出发，因此收紧、放宽、清空（`null`）都会立即双向精确反映，不会把某次
        // 收紧烙进元数据。
        //
        // `system_prompt_tokens` **不**在这里刷新，这是一处已知的偏离（spec §4.2
        // 说的是把「最新 system_prompt_tokens」也刷进来）。原因：live 快照里只有
        // 用户段的原始设置，拼出完整 prompt 需要 skills catalog，那是目录扫描 +
        // 内置技能安装——放进来 `/context` 就不再零阻塞了。
        //
        // 于是这里的口径是：`system_prompt_tokens` 保留**最近一次真正装配 prompt**
        // 时的估算。那个值在 `build_context_metadata`（装配）里写入，之后随
        // `SetModel` 等重建也不会变；只有会话重启才重算。冷态路径则会现算一份，
        // 因此同一个会话在冷/热两态下这个数可能不同——冷态更「新」，热态更「稳」。
        // 两者都只用于展示量级，不影响压缩判定（判定用阈值与实测 token）。
        if let Some((live_max_context, live_ratio)) = live_compact_fields(state) {
            inspector.update_metadata(|metadata| {
                let model_window = metadata.model_context_length.filter(|&v| v > 0);
                let user_max = live_max_context.filter(|&v| v > 0);
                let window = combine_context_length(user_max, model_window);
                metadata.context_window = window;
                metadata.context_window_is_default = user_max.is_none() && model_window.is_none();
                if let Some(ratio) = live_ratio {
                    // 只有生效比例为正才视为启用；0 表示「自动压缩关闭」，阈值清空。
                    metadata.compact_ratio = Some(ratio);
                }
                if let Some(ratio) = metadata.compact_ratio {
                    let threshold = compact_threshold_for(window, ratio);
                    metadata.compact_threshold = (ratio > 0 && threshold > 0).then_some(threshold);
                }
            });
        }
        let mut status = inspector.snapshot();
        // 用户刚把图片上限收得更紧：卡片必须立刻反映，不必等下一轮装配。
        //
        // 这里**只收紧、不放宽**，因为热态分支拿不到本会话的模型上限：元数据里
        // 的 `request_max_images` 已经是 `min(装配时的用户值, 模型上限)`，从它
        // 反解不出模型那一项。于是：
        // - 用户收紧（或从「不限」改成有限）→ `min(现值, 新用户值)` 恰是正确
        //   的合并值；
        // - 用户放宽 → 现值保持不变，等下一个装配点（`SetModel` /
        //   `HotApplyImageLimit` / 重建）刷新。这与改动前的行为一致（原先保存
        //   设置后热态卡片完全不刷新），因此是严格改善而非回归。
        // 冷态分支没有这个限制：它能现算模型上限，两个方向都精确。
        //
        // 关键：**改的是本次返回的快照，不是 `inspector` 的元数据**。就地写回
        // `update_metadata` 会把一次临时的收紧永久烙进元数据——用户随后放宽或
        // 清空上限时，卡片仍停在收紧值，直到下一次装配/切模型/热应用。改快照
        // 则「读一次、算一次」：下次请求从元数据重新出发，既不超报、也不会
        // 把放宽卡住。
        let effective_user_cap = state
            .live_settings
            .map(|b| b.max_history_images())
            .unwrap_or_else(|| crate::ces_demo_gate::effective_max_history_images(None));
        if let Some(user_cap) = effective_user_cap {
            status.request_max_images = match status.request_max_images {
                Some(current) => Some(current.min(user_cap)),
                None => Some(user_cap),
            };
        }
        let body = serde_json::to_value(ThreadContextStatus::from_core(status, false))
            .unwrap_or(serde_json::Value::Null);
        state.ok(id, body).await?;
        return Ok(Flow::Continue);
    }

    // 冷态路径：落盘历史 + 生效模型现算。
    //
    // 这一步**整段**在 `spawn_blocking` 里做。它远比 `store.load` 重：
    // `build_system_prompt` 会走 `build_skills_service`（`install_system_skills`
    // 装内置技能、再对各 root 做目录扫描与 skills 解析），`load_catalog_from` 还要
    // 读 `models.json`。这些留在 async 线程上会占住 Tokio worker，`/context` 就不
    // 再是零阻塞了——下面的活跃路径已经为此不做 prompt 重渲染。
    let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
    let cfg = state.cfg.clone();
    let models_path = state.models_path.to_path_buf();
    let cold_tid = thread_id.clone();
    // 用户上限在 `spawn_blocking` **之前**读一次：绑定是 `&AppState` 的借用，
    // 不能跨进 `'static` 闭包。
    //
    // 口径是「有绑定就以绑定为准」：`map(..).unwrap_or(..)` 而不是
    // `.and_then(..).or(..)`。后者会把「绑定存在、但用户已把该键清空」
    // （`Some(None)`）压成 `None`，再回退到启动时的 `cfg.max_history_images`，
    // 于是「恢复默认」后卡片仍显示旧的启动值，直到重启进程。
    let live_user_cap = state
        .live_settings
        .map(|binding| binding.max_history_images())
        .unwrap_or_else(|| {
            crate::ces_demo_gate::effective_max_history_images(cfg.max_history_images)
        });
    // 软上限与压缩比例同一口径：有绑定就以绑定为准（`None` 也是有效值——用户
    // 清空了软上限），没有绑定才回落到启动配置。必须在 `spawn_blocking` 之前
    // 读：绑定借自 `&AppState`，进不了 `'static` 闭包。
    let live_compact = live_compact_fields(state);
    let live_max_context = live_compact
        .map(|(max_context_length, _)| max_context_length)
        .unwrap_or(cfg.max_context_length);
    let live_compact_ratio = live_compact.and_then(|(_, ratio)| ratio);
    let outcome = tokio::task::spawn_blocking(
        move || -> std::io::Result<Option<yi_agent_core::ContextStatus>> {
            let Some(loaded) = store.load(&cold_tid)? else {
                return Ok(None);
            };
            // 与 `thread_config_view` 同一条模型解析路径：会话覆盖 > 整包注入 > 清单默认。
            let catalog = yi_agent_runtime::models::load_catalog_from(&models_path);
            let effective = yi_agent_runtime::models::resolve_effective(
                &cfg,
                &catalog,
                loaded.meta.model_ref.as_deref(),
            );

            let model_window = effective.model_context_length.filter(|&v| v > 0);
            let user_max = live_max_context.filter(|&v| v > 0);
            let context_window = combine_context_length(user_max, model_window);
            let compact_ratio = live_compact_ratio.unwrap_or(effective.compact_ratio);
            let threshold = compact_threshold_for(context_window, compact_ratio);
            // system prompt 现算：冷态改用持久化 meta 里的 cwd，这样项目级 skills 与
            // AGENTS.md 按会话自己的目录解析，而不是服务进程的 cwd。
            let mut prompt_cfg = effective.clone();
            prompt_cfg.workdir = std::path::PathBuf::from(&loaded.meta.cwd);
            let system_prompt_tokens = estimate_text_tokens(
                &yi_agent_runtime::bootstrap::build_system_prompt(&prompt_cfg),
            );
            let metadata = ContextMetadata {
                model: effective.model.clone(),
                context_window,
                context_window_is_default: user_max.is_none() && model_window.is_none(),
                model_context_length: model_window,
                compact_threshold: (compact_ratio > 0 && threshold > 0).then_some(threshold),
                compact_ratio: Some(compact_ratio),
                // 报**合并后**的生效上限，而不是单看模型探测值：用户设了更小的
                // 上限时，卡片若报模型值，用户会以为「我设的数没生效」并反复重试。
                request_max_images: yi_agent_runtime::config::combine_max_images(
                    live_user_cap,
                    effective.model_max_images,
                ),
                preserve_thinking: loaded.meta.preserve_thinking,
                system_prompt_tokens: u32::try_from(system_prompt_tokens).unwrap_or(u32::MAX),
                // 冷态不拉起工具 / MCP：不猜它们占多少，诚实记 0。
                builtin_tools: Default::default(),
                mcp_tools: Default::default(),
            };

            // `from_messages` 不带 `last_input_tokens` ⇒ `used_source = Estimated`。
            let session = yi_agent_core::Session::from_messages(loaded.messages);
            Ok(Some(compute_context_status(&session, &metadata)))
        },
    )
    .await;

    let status = match outcome {
        Ok(Ok(Some(status))) => status,
        // 内存没有、盘上也没有：这才是真正的 unknown thread。
        Ok(Ok(None)) => {
            state.err(id, RpcError::unknown_thread(&thread_id)).await?;
            return Ok(Flow::Continue);
        }
        Ok(Err(error)) => {
            state.err(id, RpcError::internal(error.to_string())).await?;
            return Ok(Flow::Continue);
        }
        // 阻塞任务 panic 了。把调用栈留在服务端日志，只给客户端一句固定文案：
        // 客户端要的是「这次读失败」，不是进程内部细节。
        Err(join_error) => {
            tracing::warn!(thread_id = %thread_id, error = %join_error, "context read cold path panicked");
            state
                .err(id, RpcError::internal("context read failed".to_string()))
                .await?;
            return Ok(Flow::Continue);
        }
    };

    let body = serde_json::to_value(ThreadContextStatus::from_core(status, true))
        .unwrap_or(serde_json::Value::Null);
    state.ok(id, body).await?;
    Ok(Flow::Continue)
}
