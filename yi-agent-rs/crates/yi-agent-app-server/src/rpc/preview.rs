//! `preview/*` 域的 RPC 处理函数（实时预览台，实验开关 `live_preview`）。
//!
//! 三个请求：读时间轴、检出（倒带 / 回到 LIVE）、标记跳过。全部按 thread 定位
//! 快照仓库；开关关闭时：
//!
//! - `preview/timeline` 返回空时间轴，**不建任何目录**（实验关闭即零磁盘副作用）。
//! - `preview/setStepSkipped` 与 `preview/checkout { step: <number> }` 返回
//!   `invalid_params`——写操作在开关关闭时结构性不可用。
//! - `preview/checkout { step: null }` 是唯一例外：它代表「还原到最新（LIVE）」，
//!   即便开关刚被关掉也**必须真正执行**——否则工作区会永久卡在旧快照上，而面板
//!   已卸载、再无「回到 LIVE」按钮（spec §3.2 / §6「实验开关关闭」）。
//!
//! 开关判定取自 `ThreadStore.preview_enabled()`（每请求现读的闭包），与工具录制
//! 钩子、`turn/start` 自动回正共用同一个判定，不会出现「RPC 认关、driver 认开」。
//!
//! 三个方法的**决策逻辑**都抽成不依赖 `AppState` 的自由函数（[`timeline`]、
//! [`checkout`]、[`set_step_skipped`]），故「开关关闭 → 空时间轴且不建目录」「开关
//! 关闭 → 只有 `checkout(None)` 放行」这类核心不变量能直接单测，不必拉起整个
//! 主循环。

use serde_json::json;

use crate::protocol::{
    PreviewCheckoutResult, PreviewTimelineResult, RequestEnvelope, RequestId, RpcError,
};
use crate::rpc::{AppState, Flow};
use crate::server::store_lookup;

/// 处理本域的一个 RPC 请求。
///
/// 返回 [`Flow::Continue`] 表示「本域已应答」；[`Flow::Unknown`] 表示方法不在本域内，
/// 交回 `serve()` 的原始 dispatch（走既有的 `method_not_found`）。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    // 三个方法都属于本域；非本域方法原样交回。
    if !matches!(
        req.method.as_str(),
        "preview/timeline" | "preview/checkout" | "preview/setStepSkipped"
    ) {
        return Ok(Flow::Unknown);
    }

    let Some(thread_id) = req
        .params
        .get("thread_id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    else {
        state
            .err(id, RpcError::invalid_params("missing thread_id"))
            .await?;
        return Ok(Flow::Continue);
    };

    let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
    let storage_root = crate::server::instance_home_dir();
    // 运行中的 turn 正在写工作区，倒带会与它互相覆盖（spec §3.2）——只认内存里
    // 的权威会话表；冷会话没有在跑的轮，自然放行。
    let turn_running = state
        .threads
        .get(&thread_id)
        .is_some_and(|session| session.active_turn_id.is_some());

    // 三个方法的决策体都要读 manifest 或还原文件，是同步磁盘 I/O：整段移进
    // 阻塞线程池，别让一次 checkout 卡住 async worker（spec §3.7）。开关判定
    // (`preview_enabled`) 自己也要读一次 `flags.json`，故一并放进去。自由函数
    // 保持同步且不依赖 `AppState`，仍可直接单测。
    let method = req.method.clone();
    let params = req.params.clone();
    let joined = tokio::task::spawn_blocking(move || {
        let store = store.as_ref();
        let thread_id = thread_id.as_str();
        let storage_root = storage_root.as_path();
        let enabled = store.preview_enabled();
        match method.as_str() {
            "preview/timeline" => timeline(store, thread_id, storage_root, enabled),
            "preview/checkout" => checkout(
                store,
                thread_id,
                storage_root,
                enabled,
                turn_running,
                &params,
            ),
            "preview/setStepSkipped" => {
                set_step_skipped(store, thread_id, storage_root, enabled, &params)
            }
            _ => unreachable!("method filtered above"),
        }
    })
    .await;
    let outcome = match joined {
        Ok(outcome) => outcome,
        Err(err) => Err(RpcError::internal(format!(
            "preview disk task failed: {err}"
        ))),
    };

    state.respond(id, outcome).await?;

    Ok(Flow::Continue)
}

/// `preview/timeline`：开关开启时读仓库；关闭时返回空时间轴且**绝不触碰仓库**
/// （连目录都不建）。
pub(crate) fn timeline(
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    storage_root: &std::path::Path,
    enabled: bool,
) -> Result<serde_json::Value, RpcError> {
    let result = if enabled {
        let timeline = store
            .preview_store(thread_id, storage_root)
            .timeline()
            .map_err(|err| RpcError::internal(err.to_string()))?;
        PreviewTimelineResult {
            steps: timeline.steps.into_iter().map(Into::into).collect(),
            checkout_step: timeline.checkout_step,
        }
    } else {
        PreviewTimelineResult {
            steps: Vec::new(),
            checkout_step: None,
        }
    };
    serde_json::to_value(&result).map_err(|err| RpcError::internal(err.to_string()))
}

/// `preview/checkout`：解析 `step` 并执行。开关关闭时只放行 `step == None`
/// （回到 LIVE），倒带（写操作）被拒绝。
///
/// `turn_running` 为真时同样只放行 LIVE：倒带要覆盖工作区文件，而运行中的一轮
/// 正在写同一批文件，两者互相踩踏（spec §3.2）。
pub(crate) fn checkout(
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    storage_root: &std::path::Path,
    enabled: bool,
    turn_running: bool,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    let step = parse_optional_step(params.get("step")).map_err(RpcError::invalid_params)?;
    if turn_running && step.is_some() {
        return Err(RpcError::invalid_params(
            "cannot rewind preview while a turn is running",
        ));
    }
    // 开关关闭只放行「回到 LIVE」；倒带是写操作，拒绝。
    if !enabled && step.is_some() {
        return Err(RpcError::invalid_params(
            "preview is disabled; cannot checkout a step",
        ));
    }
    let store_handle = store.preview_store(thread_id, storage_root);
    let restored_files = store_handle
        .checkout(step)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    // 以仓库落盘后的检出点为准（部分还原失败也如实反映意图）。
    let checkout_step = store_handle
        .timeline()
        .map(|t| t.checkout_step)
        .unwrap_or(step);
    let result = PreviewCheckoutResult {
        checkout_step,
        restored_files,
    };
    serde_json::to_value(&result).map_err(|err| RpcError::internal(err.to_string()))
}

/// `preview/setStepSkipped`：开关关闭时拒绝（展示偏好也是对该 thread 仓库的写）。
pub(crate) fn set_step_skipped(
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    storage_root: &std::path::Path,
    enabled: bool,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    if !enabled {
        return Err(RpcError::invalid_params(
            "preview is disabled; cannot change step state",
        ));
    }
    let Some(step) = params.get("step").and_then(|v| v.as_u64()) else {
        return Err(RpcError::invalid_params("missing or invalid step"));
    };
    let Some(skipped) = params.get("skipped").and_then(|v| v.as_bool()) else {
        return Err(RpcError::invalid_params("missing or invalid skipped"));
    };
    let step = u32::try_from(step).map_err(|_| RpcError::invalid_params("step out of range"))?;
    store
        .preview_store(thread_id, storage_root)
        .set_step_skipped(step, skipped)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    Ok(json!({ "ok": true }))
}

/// 解析 `preview/checkout` 的 `step`：缺省 / `null` → `None`（LIVE），数字 → `Some`。
///
/// 数字必须是 `u32` 范围内；其余类型一律拒绝，不静默当 LIVE。
fn parse_optional_step(value: Option<&serde_json::Value>) -> Result<Option<u32>, String> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(number)) => {
            let raw = number
                .as_u64()
                .ok_or("step must be a non-negative integer")?;
            let step = u32::try_from(raw).map_err(|_| "step out of range".to_string())?;
            Ok(Some(step))
        }
        Some(_) => Err("step must be a number or null".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn store_with_gate(
        workdir: &std::path::Path,
        enabled: bool,
    ) -> crate::thread_store::ThreadStore {
        crate::thread_store::ThreadStore::new(workdir)
            .with_preview_gate(crate::feature_gates::constant(enabled))
    }

    #[test]
    fn missing_or_null_step_means_live() {
        assert_eq!(parse_optional_step(None), Ok(None));
        let null = serde_json::Value::Null;
        assert_eq!(parse_optional_step(Some(&null)), Ok(None));
    }

    #[test]
    fn integer_step_is_parsed() {
        let v = serde_json::json!(3);
        assert_eq!(parse_optional_step(Some(&v)), Ok(Some(3)));
    }

    #[test]
    fn non_integer_step_is_rejected() {
        let s = serde_json::json!("3");
        assert!(parse_optional_step(Some(&s)).is_err());
        let neg = serde_json::json!(-1);
        assert!(parse_optional_step(Some(&neg)).is_err());
    }

    /// Flag 关：timeline 返回空，且磁盘上**没有**建任何快照目录。
    #[test]
    fn timeline_flag_off_is_empty_and_creates_no_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let workdir = tmp.path().join("ws");
        let storage = tmp.path().join("home");
        std::fs::create_dir_all(&workdir).unwrap();
        let store = store_with_gate(&workdir, false);

        let value = timeline(&store, "thread-1", &storage, store.preview_enabled()).unwrap();
        assert_eq!(value["steps"], serde_json::json!([]));
        assert_eq!(value["checkout_step"], serde_json::Value::Null);
        assert!(
            !storage.join("preview-snapshots").join("thread-1").exists(),
            "flag off must not create a snapshot directory"
        );
    }

    /// Flag 关：倒带（step 为数字）被拒；回到 LIVE（null）放行且无副作用。
    #[test]
    fn checkout_flag_off_rejects_rewind_but_allows_live() {
        let tmp = tempfile::tempdir().unwrap();
        let workdir = tmp.path().join("ws");
        let storage = tmp.path().join("home");
        std::fs::create_dir_all(&workdir).unwrap();
        let store = store_with_gate(&workdir, false);

        let rewind = checkout(
            &store,
            "thread-1",
            &storage,
            store.preview_enabled(),
            false,
            &serde_json::json!({ "step": 2 }),
        );
        assert!(
            rewind.is_err(),
            "rewinding a step must be rejected when off"
        );

        let live = checkout(
            &store,
            "thread-1",
            &storage,
            store.preview_enabled(),
            false,
            &serde_json::json!({ "step": null }),
        )
        .expect("returning to LIVE must be allowed even when off");
        assert_eq!(live["checkout_step"], serde_json::Value::Null);
    }

    /// 运行中的 turn 禁止倒带（spec §3.2）：回放会覆盖正在被写入的工作区。
    ///
    /// 「回到 LIVE」不受限：它只把工作区还原到最新态，正是运行中该有的形态。
    #[test]
    fn checkout_rejects_rewind_while_turn_is_running_but_allows_live() {
        let tmp = tempfile::tempdir().unwrap();
        let workdir = tmp.path().join("ws");
        let storage = tmp.path().join("home");
        std::fs::create_dir_all(&workdir).unwrap();
        let store = store_with_gate(&workdir, true);

        let rewind = checkout(
            &store,
            "thread-1",
            &storage,
            store.preview_enabled(),
            /*turn_running=*/ true,
            &serde_json::json!({ "step": 1 }),
        )
        .expect_err("rewinding must be rejected while a turn is running");
        assert_eq!(
            rewind.code,
            crate::protocol::RpcError::invalid_params("x").code,
            "rewind-during-turn must be invalid_params: {rewind:?}"
        );
        assert!(
            rewind
                .message
                .contains("cannot rewind preview while a turn is running"),
            "unexpected message: {}",
            rewind.message
        );

        let live = checkout(
            &store,
            "thread-1",
            &storage,
            store.preview_enabled(),
            /*turn_running=*/ true,
            &serde_json::json!({ "step": null }),
        )
        .expect("returning to LIVE must stay allowed while a turn is running");
        assert_eq!(live["checkout_step"], serde_json::Value::Null);
    }

    /// Flag 开：录制两步后倒带到第 1 步还原文件；再回到 LIVE 复原。
    #[test]
    fn checkout_flag_on_restores_files_and_live() {
        let tmp = tempfile::tempdir().unwrap();
        let workdir = tmp.path().join("ws");
        let storage = tmp.path().join("home");
        std::fs::create_dir_all(&workdir).unwrap();
        let store = store_with_gate(&workdir, true);
        let share = store.preview_store("thread-1", &storage);

        let file = workdir.join("src/a.ts");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "v0").unwrap();
        share
            .capture_baseline_if_needed(std::path::Path::new("src/a.ts"))
            .unwrap();
        std::fs::write(&file, "v1").unwrap();
        share
            .record_step(
                Some("turn-1".into()),
                &[std::path::PathBuf::from("src/a.ts")],
                "edit".into(),
            )
            .unwrap();
        std::fs::write(&file, "v2").unwrap();
        share
            .record_step(
                Some("turn-1".into()),
                &[std::path::PathBuf::from("src/a.ts")],
                "edit".into(),
            )
            .unwrap();

        let rewound = checkout(
            &store,
            "thread-1",
            &storage,
            store.preview_enabled(),
            false,
            &serde_json::json!({ "step": 1 }),
        )
        .unwrap();
        assert_eq!(rewound["checkout_step"], serde_json::json!(1));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v1");

        let live = checkout(
            &store,
            "thread-1",
            &storage,
            store.preview_enabled(),
            false,
            &serde_json::json!({ "step": null }),
        )
        .unwrap();
        assert_eq!(live["checkout_step"], serde_json::Value::Null);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");
    }

    /// `preview_store` 对同一 thread 返回**同一个** `Arc`：RPC 与 driver 共享一把锁。
    #[test]
    fn preview_store_is_shared_per_thread() {
        let tmp = tempfile::tempdir().unwrap();
        let workdir = tmp.path().join("ws");
        let storage = tmp.path().join("home");
        std::fs::create_dir_all(&workdir).unwrap();
        let store = store_with_gate(&workdir, true);
        let a = store.preview_store("t", &storage);
        let b = store.preview_store("t", &storage);
        assert!(Arc::ptr_eq(&a, &b));
    }
}
