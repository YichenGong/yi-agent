//! `kanban/*` 域的 RPC 处理函数。
//!
//! 主档 `Observe`：看板是本地文件推导出来的事实，不含凭据。省掉「哪些项目有权
//! 看看板」这个问题——与 `mcp/list`、`skill/list` 同档。与它们同构：臂体在域内
//! 应答后回主循环下一轮，`_` 交回 `serve()`。
//!
//! 例外是 `kanban/add`、`kanban/remove` 与 `kanban/settingsWrite`：它们写/删
//! 监督清单、“已添加”记录或全局并发设置，与 `model/upsert` 同档要求 `Control`。
//! 看板是默认功能，两种构建下都开放。

use std::path::{Path, PathBuf};

use crate::protocol::{KanbanBoardResult, KanbanInstalledResult, RequestEnvelope, RequestId};
use crate::rpc::{AppState, Flow};

pub(crate) mod ops;

/// 读看板的超时。短是刻意的：调用方是桌面面板的一次刷新，等太久不如先显示
/// 「不可用」——那是一个正常状态，不是失败。
const BOARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// 处理本域的一个 RPC 请求。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        // 哪些项目装了看板。纯只读盘，不碰进程、不碰清单。
        "kanban/installed" => {
            let installed = crate::kanban_install::installed_among(&projects_param(&req.params));
            state
                .ok(
                    id,
                    serde_json::to_value(KanbanInstalledResult { installed })
                        .unwrap_or(serde_json::Value::Null),
                )
                .await?;
        }
        // 给单个项目装配看板。写操作，需要 Control。
        //
        // 看板是默认功能：dev 与 release 构建都开放。看板二进制就是当前
        // `yi-agent`（`resolve_kanban_binary`），不存在「release 包里没有它」。
        "kanban/add" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let Some(project) = req.params.get("project").and_then(|v| v.as_str()) else {
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params("`project` is required"),
                    )
                    .await?;
                return Ok(Flow::Continue);
            };
            // 只认已登记项目：一个拼错的路径不该在那里凭空长出一个 .yi-agent。
            if !state.workspaces.list().iter().any(|known| known == project) {
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params(format!("未知项目：{project}")),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            let Some(bin) = ops::resolve_kanban_binary() else {
                state
                    .err(
                        id,
                        crate::protocol::RpcError::internal("找不到看板二进制，无法装配看板"),
                    )
                    .await?;
                return Ok(Flow::Continue);
            };
            match install_project(Path::new(project), &bin) {
                Ok(()) => {
                    // 先登记常驻，再拉起 daemon：宿主驱动循环以 `resident-daemons.json`
                    // 为唯一轮询源，漏登记的项目卡片永远卡在 queued。登记失败不得
                    // 静默回 ok:true，否则用户看到的成功与事实相反。
                    let key = resident_key(Path::new(project));
                    if let Err(error) = yi_agent_store::resident::require(
                        state.resident_dir,
                        &key,
                        crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER,
                    ) {
                        tracing::warn!(
                            project,
                            error = %error,
                            "failed to register resident project after kanban/add"
                        );
                        state
                            .err(
                                id,
                                crate::protocol::RpcError::internal(format!(
                                    "看板已装配但常驻登记失败：{error}"
                                )),
                            )
                            .await?;
                        return Ok(Flow::Continue);
                    }
                    // 重新装配看板后清除旧的唤醒冷却，避免用户刚修好还要等退避窗口。
                    state.kanban_wakes.reset(Path::new(project));
                    // 装配成功后再拉 daemon：只有清单真的落地了，才值得为它起进程。
                    // 放 `spawn_blocking`：同步等待 daemon 就绪，不能阻塞主 RPC 循环。
                    let project_owned = PathBuf::from(project);
                    let wakes = state.kanban_wakes.clone();
                    tokio::task::spawn_blocking(move || match wakes.wake(&project_owned) {
                        Ok(started) => {
                            wakes.finish_ok(&project_owned);
                            tracing::info!(
                                project = %project_owned.display(),
                                started,
                                "kanban daemon woken"
                            );
                        }
                        Err(error) => {
                            wakes.finish_err(&project_owned, error.clone());
                            tracing::warn!(
                                project = %project_owned.display(),
                                %error,
                                "kanban manifest written but the project daemon did not start; \
                                 the board will come up the next time this project is opened"
                            );
                        }
                    });
                    state.ok(id, serde_json::json!({ "ok": true })).await?
                }
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::internal(error))
                        .await?
                }
            }
        }
        // 移除单个项目的看板。写操作，需要 Control；与 add 一样在 dev 与 release
        // 构建下都开放。
        //
        // 有卡在跑就拒绝：中断正在干活的会话是用户不想要的结果，宁可让他先处理完。
        // 卡片数据、`board.json`、`inbox/` 一律不动，只删记录与清单。
        "kanban/remove" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let Some(project) = req.params.get("project").and_then(|v| v.as_str()) else {
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params("`project` is required"),
                    )
                    .await?;
                return Ok(Flow::Continue);
            };
            let board = match plan_removal(Path::new(project), BOARD_TIMEOUT) {
                RemovalPlan::Remove { board } => board,
                RemovalPlan::RefuseNotAdded => {
                    state
                        .err(
                            id,
                            crate::protocol::RpcError::invalid_params(format!(
                                "该项目没有添加过看板：{project}"
                            )),
                        )
                        .await?;
                    return Ok(Flow::Continue);
                }
                RemovalPlan::RefuseBusy(detail) => {
                    state
                        .err(id, crate::protocol::RpcError::internal(detail))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            match uninstall_project(Path::new(project), board.as_ref()) {
                Ok(()) => {
                    // 对称释放常驻登记：规范键 +（若不同）原始路径，覆盖历史上经
                    // 非规范路径或 symlink 写入的旧登记。失败只 warn：清单与
                    // `added.json` 已删，不翻转既成的移除结果。
                    let raw = Path::new(project);
                    let key = resident_key(raw);
                    for target in std::iter::once(key.as_path()).chain((key != raw).then_some(raw))
                    {
                        if let Err(error) = yi_agent_store::resident::release(
                            state.resident_dir,
                            target,
                            crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER,
                        ) {
                            tracing::warn!(
                                project = %target.display(),
                                error = %error,
                                "failed to release resident project after kanban/remove"
                            );
                        }
                    }
                    state.ok(id, serde_json::json!({ "ok": true })).await?
                }
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::internal(error))
                        .await?
                }
            }
        }
        // 合并 / 取消合并 / 插队优先合并 / 恢复失联卡：把用户的动作原样转发给项目看板。
        //
        // 写操作（看板会改卡的状态、动合并闸门、排入恢复动作），所以要求 `Control`。
        //
        // 宿主**不判断**能不能合并或恢复：卡的状态、锁、队列顺序都在看板侧，宿主
        // 只做「找到那个项目的 socket、转发、把应答交回去」。在这里复制一份业务
        // 判断，就等于两份规则迟早不一致。
        "kanban/mergeRequest"
        | "kanban/mergeCancel"
        | "kanban/mergePrioritize"
        | "kanban/resumeStale" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let (project, card_id) = match parse_card_command_params(&req.params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::invalid_params(error))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            // 只认已登记项目：拼错的路径不该让宿主去别处找清单、连 socket。
            if !state
                .workspaces
                .list()
                .iter()
                .any(|known| known == &project)
            {
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params(format!("未知项目：{project}")),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            // RPC 名是宿主的对外契约，看板方法名是内部的；两层名字在这里对齐。
            let kanban_method = match req.method.as_str() {
                "kanban/mergeRequest" => "merge_request",
                "kanban/mergePrioritize" => "merge_prioritize",
                "kanban/resumeStale" => "resume_stale",
                _ => "merge_cancel",
            };
            let forwarded = serde_json::json!({ "card_id": card_id });
            let switch_on = (state.kanban_gate)();
            // socket 一问是同步阻塞的，不能放在主 RPC 循环上。
            let outcome = tokio::task::spawn_blocking(move || {
                ops::query_project_command(
                    Path::new(&project),
                    switch_on,
                    kanban_method,
                    &forwarded,
                    BOARD_TIMEOUT,
                )
            })
            .await
            // 四个方法（`mergeRequest` / `mergeCancel` / `mergePrioritize` / `resumeStale`）共用这一臂，
            // 文案不能只提「合并」——取消合并或恢复失联卡失败时那句话是错的。
            .unwrap_or_else(|error| Err(format!("看板操作任务失败：{error}")));
            state
                .respond(id, outcome.map_err(crate::protocol::RpcError::internal))
                .await?;
        }
        // 取消一张卡（spec §4）：把 `cancel_card` 转发给项目看板，成功后若返回
        // 关联的执行会话 `thread_id`，再尽力中断那个会话的活跃 turn。
        //
        // 写操作（看板会改卡状态、停掉执行中的会话），要求 `Control`。能不能取消
        // （卡是否在跑、是否在合并等）由看板判断，宿主只做搬运与「卡已取消 → 顺手
        // 停掉还在跑的会话」这两件事；中断侧是尽力而为，任何失败都不回滚已落盘的
        // `cancelled`，更不会把这次调用变成错误。
        "kanban/cancelCard" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let (project, card_id) = match parse_card_command_params(&req.params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::invalid_params(error))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            if !state
                .workspaces
                .list()
                .iter()
                .any(|known| known == &project)
            {
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params(format!("未知项目：{project}")),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            let forwarded = serde_json::json!({ "card_id": card_id });
            let switch_on = (state.kanban_gate)();
            let outcome = tokio::task::spawn_blocking(move || {
                ops::query_project_command(
                    Path::new(&project),
                    switch_on,
                    "cancel_card",
                    &forwarded,
                    BOARD_TIMEOUT,
                )
            })
            .await
            .unwrap_or_else(|error| Err(format!("看板操作任务失败：{error}")));

            match outcome {
                Ok(value) => {
                    if value.get("status").and_then(serde_json::Value::as_str) == Some("cancelled")
                    {
                        let thread_id = value
                            .get("thread_id")
                            .and_then(serde_json::Value::as_str)
                            .map(str::trim)
                            .filter(|tid| !tid.is_empty());
                        let session_interrupted = match thread_id {
                            Some(tid) => {
                                best_effort_interrupt_thread(state.runtimes, state.threads, tid)
                                    .await
                            }
                            None => false,
                        };
                        state
                            .ok(
                                id,
                                serde_json::json!({
                                    "status": "cancelled",
                                    "sessionInterrupted": session_interrupted,
                                }),
                            )
                            .await?;
                    } else {
                        // `denied` 等看板结论原样透传（含 `reason`）。
                        state.ok(id, value).await?;
                    }
                }
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::internal(error))
                        .await?;
                }
            }
        }
        // 在线恢复一条不确定的合并（spec §3.3 B）。与 `mergeRequest` 同一套
        // Control 权限、已登记项目校验与转发模式；真正的四条拒绝理由（必须是
        // uncertain、卡号/动作号对上、主仓库 git 干净、Running 卡必须给结论）
        // 都在看板侧，这里只转发。
        "kanban/mergeRecover" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let parsed = match parse_merge_recover_params(&req.params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::invalid_params(error))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            if !state
                .workspaces
                .list()
                .iter()
                .any(|known| known == &parsed.project)
            {
                let project = &parsed.project;
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params(format!("未知项目：{project}")),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            // 看板方法的入参是 snake_case；`target_state` 缺失时**整条不写**，
            // 让看板区分「没给结论」与「给了空值」——前者在卡仍 Running 时要拒绝。
            let mut forwarded = serde_json::json!({
                "card_id": parsed.card_id,
                "action_id": parsed.action_id,
            });
            if let Some(target_state) = parsed.target_state {
                forwarded["target_state"] = serde_json::Value::String(target_state);
            }
            let project = parsed.project;
            let switch_on = (state.kanban_gate)();
            let outcome = tokio::task::spawn_blocking(move || {
                ops::query_project_command(
                    Path::new(&project),
                    switch_on,
                    "merge_recover",
                    &forwarded,
                    BOARD_TIMEOUT,
                )
            })
            .await
            .unwrap_or_else(|error| Err(format!("看板操作任务失败：{error}")));
            state
                .respond(id, outcome.map_err(crate::protocol::RpcError::internal))
                .await?;
        }
        // 设置一张卡的前置依赖（spec §3.4）。与 `mergeRequest` 同一套模式：
        // Control 权限 → 参数形状 → 已登记项目 → 整表转发给项目看板的 `card.deps`。
        //
        // **整表替换**而不是增删：并发增删会让两张卡各自看到的依赖表分叉，
        // 而「最后写入者赢」的整表语义在看板的文件锁里是原子的。环、自依赖、
        // 卡片是否还 `queued` 全由看板判断，宿主只做搬运。
        "kanban/setDeps" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let parsed = match parse_set_deps_params(&req.params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::invalid_params(error))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            // 只认已登记项目：拼错的路径不该让宿主去别处找清单、连 socket。
            if !state
                .workspaces
                .list()
                .iter()
                .any(|known| known == &parsed.project)
            {
                let project = &parsed.project;
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params(format!("未知项目：{project}")),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            let project = parsed.project;
            // 看板 `card.deps` 的规范键是 `id`，不是 RPC 侧的 `card_id`。
            let forwarded = serde_json::json!({
                "id": parsed.card_id,
                "depends_on": parsed.depends_on,
            });
            let switch_on = (state.kanban_gate)();
            // socket 一问是同步阻塞的，不能放在主 RPC 循环上。
            let outcome = tokio::task::spawn_blocking(move || {
                ops::query_project_command(
                    Path::new(&project),
                    switch_on,
                    "card.deps",
                    &forwarded,
                    BOARD_TIMEOUT,
                )
            })
            .await
            .unwrap_or_else(|error| Err(format!("看板操作任务失败：{error}")));
            state
                .respond(id, outcome.map_err(crate::protocol::RpcError::internal))
                .await?;
        }
        // 看板：一次取全部卡片，列映射交给前端。
        //
        // 应答永远是 `ok` 信封，`state` 字段区分 `ok` / `unavailable`：
        // 「没有板可看」不是错误，当错误会让会话页在正常启停中闪红。
        //
        // `project` 是**必给的默认值**：看板是项目级特性，数据都在
        // `<项目>/.yi-agent/` 下；宿主进程自己的 workdir 不是任何项目的目录
        // （桌面 sidecar 跑在用户主目录），按它找永远找不到清单。
        "kanban/board" => {
            let project = requested_project(state, &req.params);
            let retry = req
                .params
                .get("retry")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let switch_on = (state.kanban_gate)();
            let workdir = state.theme_handle.workdir().to_path_buf();
            let project_for_probe = project.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                ops::board_outcome_for(
                    &workdir,
                    project_for_probe.as_deref(),
                    switch_on,
                    BOARD_TIMEOUT,
                )
            })
            .await
            .unwrap_or_else(|error| ops::BoardOutcome::Unavailable {
                reason: ops::UnavailableReason::Error,
                detail: format!("kanban board probe task failed: {error}"),
            });

            let result = match outcome {
                ops::BoardOutcome::Ok(board) => {
                    if let Some(proj) = project.as_deref() {
                        state.kanban_wakes.reset(proj);
                    }
                    KanbanBoardResult::Ok { board }
                }
                ops::BoardOutcome::Unavailable { reason, detail } => {
                    if let Some(proj) = project.as_deref()
                        && should_auto_wake(
                            *state.client == crate::broadcast::ClientId::local(),
                            state.client_scope,
                            state
                                .workspaces
                                .list()
                                .iter()
                                .any(|known| Path::new(known) == proj),
                            proj.is_dir(),
                            crate::kanban_install::is_added(proj),
                            switch_on,
                            reason,
                        )
                    {
                        match state.kanban_wakes.try_claim(proj, retry) {
                            crate::kanban_wake::ClaimOutcome::Claimed => {
                                let project_owned = proj.to_path_buf();
                                let wakes = state.kanban_wakes.clone();
                                tokio::task::spawn_blocking(move || {
                                    match wakes.wake(&project_owned) {
                                        Ok(started) => {
                                            wakes.finish_ok(&project_owned);
                                            tracing::info!(
                                                project = %project_owned.display(),
                                                started,
                                                "kanban daemon auto-woken on board read"
                                            );
                                        }
                                        Err(error) => {
                                            wakes.finish_err(&project_owned, error.clone());
                                            tracing::warn!(
                                                project = %project_owned.display(),
                                                %error,
                                                "kanban daemon auto-wake failed"
                                            );
                                        }
                                    }
                                });
                                ops::unavailable_result(ops::UnavailableReason::Starting, detail)
                            }
                            crate::kanban_wake::ClaimOutcome::AlreadyInFlight => {
                                ops::unavailable_result(ops::UnavailableReason::Starting, detail)
                            }
                            crate::kanban_wake::ClaimOutcome::CoolingDown { last_error } => {
                                let combined = match last_error {
                                    Some(err) if !err.is_empty() => {
                                        format!("{detail} (last wake failed: {err})")
                                    }
                                    _ => detail,
                                };
                                ops::unavailable_result(
                                    ops::UnavailableReason::NotRunning,
                                    combined,
                                )
                            }
                        }
                    } else {
                        ops::unavailable_result(reason, detail)
                    }
                }
            };
            state
                .ok(
                    id,
                    serde_json::to_value(result).unwrap_or(serde_json::Value::Null),
                )
                .await?;
        }
        // 全机并发设置：读是纯文件事实，与 `kanban/installed` 同档（Observe）。
        // 直接读 `~/.yi-agent` 下的全局日历，不经项目 daemon——没装看板或
        // daemon 没起时也要能看到当前设置。
        "kanban/settingsRead" => {
            let home = current_home_dir();
            let running = crate::session_driver::running_sessions(state.threads);
            let payload = read_global_settings_in(home.as_deref(), chrono::Local::now(), running);
            state.ok(id, payload).await?;
        }
        // 写操作，与 `kanban/add` 同档要求 Control。
        "kanban/settingsWrite" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let home = current_home_dir();
            let running = crate::session_driver::running_sessions(state.threads);
            let result = write_global_settings_in(
                home.as_deref(),
                &req.params,
                chrono::Local::now(),
                running,
            );
            state.respond(id, result).await?;
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

/// 面向 UI 的并发设置载荷：全局日历字段 + 当前生效额度 + 正在跑的会话数。
fn settings_payload(
    calendar: &yi_agent_kanban_core::calendar::ConcurrencyCalendar,
    now: chrono::DateTime<chrono::Local>,
    running_sessions: u32,
) -> serde_json::Value {
    let base = calendar.settings_json();
    let windows = base
        .get("windows")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    let default_max_tasks = base
        .get("default_max_tasks")
        .cloned()
        .unwrap_or_else(|| serde_json::json!(calendar.default_max_tasks));
    serde_json::json!({
        "default_max_tasks": default_max_tasks,
        "windows": windows,
        "auto_merge": calendar.auto_merge,
        "effective_limit": calendar.limit_at(now),
        "running_sessions": running_sessions,
    })
}

fn current_home_dir() -> Option<PathBuf> {
    yi_agent_paths::os_home()
}

fn read_global_settings_in(
    home: Option<&Path>,
    now: chrono::DateTime<chrono::Local>,
    running_sessions: u32,
) -> serde_json::Value {
    let calendar = match home {
        Some(home) => yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_global_in(home),
        None => yi_agent_kanban_core::calendar::ConcurrencyCalendar::default(),
    };
    settings_payload(&calendar, now, running_sessions)
}

fn write_global_settings_in(
    home: Option<&Path>,
    params: &serde_json::Value,
    now: chrono::DateTime<chrono::Local>,
    running_sessions: u32,
) -> Result<serde_json::Value, crate::protocol::RpcError> {
    let Some(home) = home else {
        return Err(crate::protocol::RpcError::internal(
            "HOME 未设置，无法保存全局看板设置",
        ));
    };
    let existing = yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_global_in(home);
    let updated = existing
        .from_global_patch_json(params)
        .map_err(|error| crate::protocol::RpcError::invalid_params(error.to_string()))?;
    updated.save_global_in(home).map_err(|error| {
        crate::protocol::RpcError::internal(format!("保存全局看板设置失败：{error}"))
    })?;
    Ok(settings_payload(&updated, now, running_sessions))
}

/// 给**单个项目**装配看板：写监督清单，再记下「已添加」。
///
/// 顺序是刻意的：先写清单、后写记录。反过来的话，清单写失败会留下一条
/// 「已添加但没有清单」的记录，用户看到「装好了」却起不来进程。现在反过来失败
/// 时最多留一份没人读的清单（无记录 = 未添加，界面不显示），无害且可重试。
///
/// **不**校验项目是否在 `workspaces.list()` 里——校验放在 RPC 臂，便于本函数
/// 在测试里直接对临时目录调用。
pub fn install_project(project: &Path, kanban_bin: &Path) -> Result<(), String> {
    if !kanban_bin.is_file() {
        return Err(format!(
            "看板二进制不存在：{}。请重新安装 yi-agent。",
            kanban_bin.display()
        ));
    }
    ops::ensure_supervisor_manifest(project, kanban_bin)?;
    crate::kanban_install::mark_added(project, kanban_switch_on())
}

/// 常驻登记用的项目键：规范路径（与 TUI 侧 `kanban_client` 同口径）。
///
/// 登记表里的 key 与 TUI 写进去的必须一致，否则同一项目会变成两行。
pub(crate) fn resident_key(project: &Path) -> PathBuf {
    project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf())
}

/// 启动期自愈：给「已有 `added.json` 却漏登 `resident-daemons.json`」的历史项目补登记。
///
/// 只对 `is_added(project)` 为真的项目动手；先读一遍当前登记表，已有
/// `superpowers-kanban` 归属的项目跳过（不无谓写盘）。单项目失败只记 warn，
/// 不阻断启动。返回本次补登记的项目数。
pub(crate) fn reconcile_added_resident_registrations(
    projects: &[PathBuf],
    resident_dir: &Path,
) -> usize {
    let existing = yi_agent_store::resident::entries(resident_dir);
    let mut repaired = 0;
    for project in projects {
        if !crate::kanban_install::is_added(project) {
            continue;
        }
        let key = resident_key(project);
        let already_registered = existing.iter().any(|entry| {
            (entry.project == key || entry.project == *project)
                && entry
                    .required_by
                    .iter()
                    .any(|req| req == crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER)
        });
        if already_registered {
            continue;
        }
        match yi_agent_store::resident::require(
            resident_dir,
            &key,
            crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER,
        ) {
            Ok(()) => repaired += 1,
            Err(error) => tracing::warn!(
                project = %project.display(),
                error = %error,
                "failed to backfill resident registration for added kanban project"
            ),
        }
    }
    repaired
}

/// 项目 daemon 拉起入口：同时服务 `kanban/add` 与 `kanban/board` 按需自愈。
///
/// 只有嵌入模式：本进程自己拥有 daemon，按 `DAEMON_WAKE_BUDGET` 等它就绪。
pub(crate) fn wake_project_daemon(project: &Path) -> Result<bool, String> {
    wake_project_daemon_within(project, DAEMON_WAKE_BUDGET)
}

/// `kanban/board` 按需自愈的门禁纯函数，便于单测逐条钉死。
///
/// `local_client` 挡的是**远端**设备：pairing 出来的手机默认拿到 `Control`
/// 级，单靠 `client_scope` 拦不住它，于是「手机上刷一眼看板」就能在用户
/// 的机器上拉起一个 daemon。只有本机客户端（stdio / 本机窗口）才允许
/// 按需自愈。
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_auto_wake(
    local_client: bool,
    client_scope: crate::protocol::Scope,
    workspace_known: bool,
    project_exists: bool,
    kanban_added: bool,
    switch_on: bool,
    reason: ops::UnavailableReason,
) -> bool {
    local_client
        && client_scope >= crate::protocol::Scope::Control
        && workspace_known
        && project_exists
        && kanban_added
        && switch_on
        && reason == ops::UnavailableReason::NotRunning
}

/// [`wake_project_daemon_within`]：内嵌模式的预算可注入版本。
///
/// 测试用它传一个**已过期**的预算：`ensure_running` 会在 spawn 之前就返回
/// （「预算已花完」），因此测试不会真的起一个孤儿进程。
pub(crate) fn wake_project_daemon_within(
    project: &Path,
    budget: std::time::Duration,
) -> Result<bool, String> {
    yi_agent_supervisors::daemon::ensure_running_until(
        project,
        &yi_agent_store::deadline::Deadline::after(budget),
    )
}

/// 添加看板后等 daemon 就绪的预算。取 10s：`ensure_running` 自身的就绪等待通常
/// 在 1s 内，但冷启动一个 daemon（首次解析清单、建库）会更久。这里不为它牺牲
/// 交互延迟：超时也只是「这次没等到」，不影响已经落盘的装配结果。
const DAEMON_WAKE_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// 全局开关当前是否打开。只写进 `added.json` 供排查，不参与决策。
///
/// 看板已是默认功能（见 [`crate::feature_gates`]），生产入口恒为开，因此这里
/// 直接返回 `true`，不再走闭包分配。RPC 臂与 `kanban/board` 仍保留注入闭包，
/// 测试可注入 `false` 验证显式关闭的防御分支。
fn kanban_switch_on() -> bool {
    true
}

/// 板面里**真正在跑**的卡的展示名：优先 `title`，缺省退回 `id`。
///
/// 判据刻意只取 `Running`：`Queued` 的卡没占并发槽位，移除后它们随数据留着、
/// 重新添加时继续排队，不会丢任何工作。只有 `Running` 意味着有会话正在这个项目
/// 里干活，中断它就是真的打断产出。
///
/// # 为什么排除 `stale`
///
/// `list` 除了 `state` 还透出 `stale`，语义是「卡写着 running，而当前宿主**明确
/// 没有**加载它的执行会话」（见 `yi-agent-kanban-runner` 的 `observation::stale`）。
/// 最典型的来源是宿主重启：卡停在 `running` 而不降级（这是有意行为，有测试钉住），
/// 但那个会话已经不在本机，没有任何东西在推进它，也没有任何自动回收路径。
///
/// 把这种卡算作「在跑」会让移除被**永久**拒绝，而错误信息说「请先让它们结束」——
/// 用户根本没有办法让它结束。这与用户要的「只拒绝真正在跑的卡」正好相反，所以
/// 这里必须排除。`stale` 缺失或为 `false`（含 `unknown` 观测）仍按在跑处理：
/// 宁可多问一句，也不误判「没在跑」而去停一个正在干活的进程。
pub(crate) fn running_card_titles(board: &serde_json::Value) -> Vec<String> {
    board
        .get("cards")
        .and_then(|value| value.as_array())
        .map(|cards| {
            cards
                .iter()
                .filter(|card| card.get("state").and_then(|v| v.as_str()) == Some("running"))
                .filter(|card| !card.get("stale").and_then(|v| v.as_bool()).unwrap_or(false))
                .map(|card| {
                    card.get("title")
                        .and_then(|v| v.as_str())
                        .filter(|title| !title.trim().is_empty())
                        .map(str::to_string)
                        .or_else(|| card.get("id").and_then(|v| v.as_str()).map(str::to_string))
                        .unwrap_or_else(|| "(未命名卡)".to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `kanban/remove` 的判定结果。把「该不该删」从「怎么回包」里拆出来，
/// 好让这段决定能被直接测到，而不必搭一套 RPC 会话装置。
#[derive(Debug)]
pub enum RemovalPlan {
    /// 可以移除。`board` 为 `None` 表示确认没有卡在跑（进程根本不在）。
    Remove { board: Option<serde_json::Value> },
    /// 这个项目从来没添加过看板（含路径拼错）。什么都不做。
    RefuseNotAdded,
    /// 探测没答上来，无法确认有没有卡在跑。**不删**，带上细节。
    RefuseBusy(String),
}

/// 判断一个项目能不能移除看板。
///
/// 只有「确实添加过」的项目才往下走，否则直接拒绝——这条挡的既是规格里
/// 「先校验已添加」，也是拼错的路径：对不存在的项目做一次探测毫无意义，
/// 报错说清楚比沉默删除有用。
///
/// 探测结果三态的处理是这里最要紧的地方：
/// - **答了**：把板面交给 [`uninstall_project`]，由它按「有没有真正在跑的卡」决定；
/// - **明确没在跑**（没有清单 / 连不上 socket）：看板进程是卡片唯一的推进者，
///   它不在就一定没有卡在跑，可以放心移除；
/// - **问了没答上**（超时、对端提前关闭、应答不可读）：进程多半正忙着。这里若
///   像只读面板那样一律当成「没有卡在跑」，就会停掉一个正在干活的看板，正好
///   打断用户要保住的产出。超时又恰恰更容易发生在看板忙的时候，所以必须拒绝。
pub fn plan_removal(project: &Path, timeout: std::time::Duration) -> RemovalPlan {
    if !crate::kanban_install::is_added(project) {
        return RemovalPlan::RefuseNotAdded;
    }
    match ops::probe_board(project, timeout) {
        ops::BoardProbe::Answered(board) => RemovalPlan::Remove { board: Some(board) },
        ops::BoardProbe::NotRunning => RemovalPlan::Remove { board: None },
        ops::BoardProbe::Busy(detail) => RemovalPlan::RefuseBusy(format!(
            "看板正忙，暂时无法确认有没有卡在运行，请稍后再试（{detail}）"
        )),
    }
}

/// 移除一个项目的看板。`board` 为 `None` 表示查不到板面（进程没在跑）。
///
/// 有 `Running` 卡时**拒绝**并返回点名它们的错误，不落任何盘；否则删清单、
/// 删记录，**不碰** `board.json` 与卡片。
pub fn uninstall_project(project: &Path, board: Option<&serde_json::Value>) -> Result<(), String> {
    if let Some(board) = board {
        let running = running_card_titles(board);
        if !running.is_empty() {
            return Err(format!(
                "还有 {} 张卡在运行：{}。请先让它们结束再移除看板。",
                running.len(),
                running.join("、")
            ));
        }
    }
    ops::remove_supervisor_manifest(project)?;
    crate::kanban_install::unmark_added(project)
}

/// 从请求里取项目根。缺省/空串/非字符串都当作「没说」，回退到宿主目录。
/// 不校验是否存在：不存在的目录会让清单查找失败并如实报 unavailable，这与
/// 「项目已删除」是同一件事，不需要额外一条错误通道。也不 `canonicalize`：
/// 用户登记的项目路径就是清单所在那一份，换成真实路径反而会指向 symlink 目标。
fn requested_project(state: &AppState<'_>, params: &serde_json::Value) -> Option<PathBuf> {
    let raw = params.get("project").and_then(|value| value.as_str())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path == state.theme_handle.workdir() {
        return None;
    }
    Some(path)
}

/// 解析 `kanban/mergeRequest` / `kanban/mergeCancel` / `kanban/mergePrioritize` /
/// `kanban/resumeStale` 的入参：`project` 与 `cardId`。
///
/// 两者都必须是非空白字符串。**先 trim 再判空**：桌面端从 DOM/URL 拼出来的路径
/// 偶尔带首尾空格，而 `"  "` 这种值若当合法路径用，会变成一个既不存在也不报错的
/// 项目。错误文案只点名缺的那一个字段，前端能直接显示给用户。
/// `kanban/mergeRecover` 的入参：`project` / `cardId` / `actionId` 必填，
/// `targetState` 可选且只允许 `done` | `needs_you`。
///
/// 这一层只做**形状**校验：某个 attempt 到底能不能恢复、卡片该落到什么状态，
/// 全在看板侧判断。宿主复制一份业务规则，两份迟早不一致。
fn parse_merge_recover_params(params: &serde_json::Value) -> Result<MergeRecoverParams, String> {
    let required = |key: &str| -> Result<String, String> {
        params
            .get(key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("`{key}` is required"))
    };
    let target_state = match params.get("targetState") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(value)) => match value.trim() {
            "done" => Some("done".to_string()),
            "needs_you" => Some("needs_you".to_string()),
            other => {
                return Err(format!(
                    "`targetState` must be `done` or `needs_you`, got {other:?}"
                ));
            }
        },
        Some(_) => return Err("`targetState` must be a string".to_string()),
    };
    Ok(MergeRecoverParams {
        project: required("project")?,
        card_id: required("cardId")?,
        action_id: required("actionId")?,
        target_state,
    })
}

/// 卡片被取消后，尽力中止关联执行会话的子 agent 与活跃 turn。
///
/// 任何失败（会话未加载、已空闲、通道已关闭）都不应回滚已落盘的 `cancelled` 状态，
/// 仅记录日志并返回 `false`（表示没有需要/成功打断的活跃执行）。
async fn best_effort_interrupt_thread(
    runtimes: &crate::server::ProjectRuntimes,
    threads: &std::collections::HashMap<String, crate::session::ThreadSession>,
    thread_id: &str,
) -> bool {
    let mut interrupted = false;
    match crate::server::cancel_thread_children(runtimes, threads, thread_id, true).await {
        Ok(crate::server::ThreadCancelOutcome::Cancelled(count)) if count > 0 => {
            interrupted = true;
        }
        Ok(_) => {}
        Err(cause) => {
            tracing::warn!(
                thread_id = %thread_id,
                error = %cause,
                "kanban/cancelCard: failed to cancel subagents; continuing"
            );
        }
    }
    if let Some(session) = threads.get(thread_id)
        && let Some(turn_id) = session.active_turn_id.clone()
    {
        match session.interrupt_tx.try_send(turn_id) {
            Ok(()) => {
                interrupted = true;
            }
            Err(error) => {
                tracing::warn!(
                    thread_id = %thread_id,
                    error = %error,
                    "kanban/cancelCard: interrupt_tx send failed; falling back to cancel token"
                );
                session.request_cancel_active_turn();
                interrupted = true;
            }
        }
    }
    interrupted
}

/// `kanban/mergeRecover` 解析后的入参。字段名用 snake_case，与看板的
/// `merge_recover` 方法一致；转发时不需要再改名。
#[derive(Debug)]
struct MergeRecoverParams {
    project: String,
    card_id: String,
    action_id: String,
    target_state: Option<String>,
}

fn parse_card_command_params(params: &serde_json::Value) -> Result<(String, String), String> {
    let required = |key: &str| -> Result<String, String> {
        params
            .get(key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("`{key}` is required"))
    };
    Ok((required("project")?, required("cardId")?))
}

/// `kanban/setDeps` 解析后的入参。
///
/// 键名是 `card_id`（RPC 侧与设计稿一致），转发给看板时才改名为 `id`——那是
/// 看板 `card.deps` 自己的规范键。两个名字的翻译只发生在一处，不让两边各猜。
#[derive(Debug)]
struct SetDepsParams {
    project: String,
    card_id: String,
    depends_on: Vec<String>,
}

/// 解析 `kanban/setDeps` 的入参：`project` / `card_id` 必填，`depends_on` 必须
/// 是「非空字符串」组成的数组。
///
/// 空数组是**合法**的：它就是「清空整张依赖表」。只有字段缺失或形状不对才是
/// 参数错误。依赖图本身（自依赖、成环、卡片是否还 `queued`）不在这里判断——
/// 宿主复制一份业务规则，两份迟早不一致。
fn parse_set_deps_params(params: &serde_json::Value) -> Result<SetDepsParams, String> {
    let required = |key: &str| -> Result<String, String> {
        params
            .get(key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("`{key}` is required"))
    };
    let project = required("project")?;
    let card_id = required("card_id")?;
    let entries = params
        .get("depends_on")
        .and_then(|value| value.as_array())
        .ok_or_else(|| "`depends_on` must be an array of card ids".to_string())?;
    let mut depends_on = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = entry
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| "`depends_on` must only contain non-empty card ids".to_string())?;
        depends_on.push(id.to_string());
    }
    Ok(SetDepsParams {
        project,
        card_id,
        depends_on,
    })
}

/// 从请求里取 `projects` 列表。非数组、非字符串元素一律丢弃。
///
/// 为什么让前端传项目列表：侧栏可能只展示了一部分（分组折叠、附属根），宿主
/// 不知道该画哪些行。传上来最简单，也避免宿主与侧栏各维护一份列表。
///
/// 空列表就是空列表，不退化成「全部项目」：那会让用户从没添加过看板的项目也
/// 冒出入口，正是这次要消灭的行为。
fn projects_param(params: &serde_json::Value) -> Vec<PathBuf> {
    params
        .get("projects")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 没有清单时回答 unavailable，且确实是 `ok` 信封——不是错误帧。
    #[test]
    fn an_unregistered_board_answers_unavailable_not_an_error() {
        let workdir = tempfile::tempdir().unwrap();
        let payload = ops::board_payload(workdir.path(), std::time::Duration::from_millis(100));
        assert_eq!(payload["state"], "unavailable");
    }

    /// 空白 `project` 视作「没说」，不能让调用方拿到一个空路径。
    #[test]
    fn a_blank_project_is_ignored() {
        let params = json!({ "project": "   " });
        assert_eq!(
            params
                .get("project")
                .and_then(|v| v.as_str())
                .map(str::trim),
            Some("")
        );
    }

    /// `kanban/mergeRequest` / `kanban/mergeCancel` 的入参解析。
    ///
    /// 缺字段、非字符串、纯空白都必须拒绝，且错误只点名出问题的那一个；合法值
    /// 要**去掉首尾空白**再往下传——合并指令最终会被拼进一个路径，带空格的路径
    /// 会在清单查找时变成「项目没有看板」，用户完全看不出是被空格害的。
    #[test]
    fn parse_card_command_params_requires_project_and_card_id() {
        // 缺失。
        assert_eq!(
            parse_card_command_params(&json!({})).unwrap_err(),
            "`project` is required"
        );
        assert_eq!(
            parse_card_command_params(&json!({ "project": "/p" })).unwrap_err(),
            "`cardId` is required"
        );

        // 空白与错类型同样拒绝。
        assert!(parse_card_command_params(&json!({ "project": "   ", "cardId": "c1" })).is_err());
        assert!(parse_card_command_params(&json!({ "project": "/p", "cardId": " \t " })).is_err());
        assert!(parse_card_command_params(&json!({ "project": 1, "cardId": "c1" })).is_err());
        assert!(parse_card_command_params(&json!({ "project": "/p", "cardId": null })).is_err());

        // 合法值：去掉首尾空白。
        assert_eq!(
            parse_card_command_params(&json!({ "project": " /p/x ", "cardId": " c1 " })).unwrap(),
            ("/p/x".to_string(), "c1".to_string())
        );
    }

    /// `kanban/mergeRecover` 的入参解析：三个必填项、一个可选的受限枚举。
    ///
    /// 这条钉的是**形状**判据：谁负责恢复判定（看板）不该被这里重复一遍，但
    /// 「缺字段」「targetState 拼错」必须在这里就挡掉，不能变成一次注定失败的
    /// socket 往返。
    #[test]
    fn parse_merge_recover_params_requires_three_fields_and_a_known_target() {
        // 三个必填项逐个缺失。
        for (missing, expected) in [
            ("project", "`project` is required"),
            ("cardId", "`cardId` is required"),
            ("actionId", "`actionId` is required"),
        ] {
            let mut params = json!({ "project": "/p", "cardId": "c1", "actionId": "a1" });
            params.as_object_mut().unwrap().remove(missing);
            assert_eq!(
                parse_merge_recover_params(&params).unwrap_err(),
                expected,
                "missing {missing}"
            );
        }
        // 空白与错类型同样拒绝。
        assert!(
            parse_merge_recover_params(
                &json!({ "project": " ", "cardId": "c1", "actionId": "a1" })
            )
            .is_err()
        );
        assert!(
            parse_merge_recover_params(&json!({ "project": 1, "cardId": "c1", "actionId": "a1" }))
                .is_err()
        );

        // 合法值去掉首尾空白；targetState 两种拼写都接受。
        let parsed = parse_merge_recover_params(&json!({
            "project": " /p/x ", "cardId": " c1 ", "actionId": " a1 ", "targetState": "needs_you",
        }))
        .unwrap();
        assert_eq!(parsed.project, "/p/x");
        assert_eq!(parsed.card_id, "c1");
        assert_eq!(parsed.action_id, "a1");
        assert_eq!(parsed.target_state.as_deref(), Some("needs_you"));

        // 缺失与 null 都表示「没给结论」，不能变成空串。
        for params in [
            json!({ "project": "/p", "cardId": "c1", "actionId": "a1" }),
            json!({ "project": "/p", "cardId": "c1", "actionId": "a1", "targetState": null }),
        ] {
            assert_eq!(
                parse_merge_recover_params(&params).unwrap().target_state,
                None
            );
        }

        // 其它取值一律拒绝，且错误里点名两个合法值。
        let error = parse_merge_recover_params(&json!({
            "project": "/p", "cardId": "c1", "actionId": "a1", "targetState": "running",
        }))
        .unwrap_err();
        assert!(
            error.contains("done") && error.contains("needs_you"),
            "{error}"
        );
        assert!(
            parse_merge_recover_params(&json!({
                "project": "/p", "cardId": "c1", "actionId": "a1", "targetState": 7,
            }))
            .is_err()
        );
    }

    /// `kanban/setDeps` 的入参解析：`project` / `card_id` 必填，
    /// `depends_on` 必须是「非空字符串」组成的数组（空数组合法 = 清空依赖）。
    ///
    /// 这一层只做形状校验：环、自依赖、卡片状态是否还允许改，统统由看板侧判断。
    /// 但**形状错**必须在这里挡掉，否则会变成一次注定失败的 socket 往返。
    #[test]
    fn parse_set_deps_params_requires_project_card_id_and_a_string_array() {
        // 缺失两个必填项。
        assert_eq!(
            parse_set_deps_params(&json!({})).unwrap_err(),
            "`project` is required"
        );
        assert_eq!(
            parse_set_deps_params(&json!({ "project": "/p" })).unwrap_err(),
            "`card_id` is required"
        );
        // 空白与错类型同样拒绝。
        assert!(
            parse_set_deps_params(&json!({ "project": "  ", "card_id": "c1", "depends_on": [] }))
                .is_err()
        );
        assert!(
            parse_set_deps_params(&json!({ "project": "/p", "card_id": 7, "depends_on": [] }))
                .is_err()
        );

        // `depends_on` 缺失、非数组、数组里有非字符串或空串，全部拒绝。
        for params in [
            json!({ "project": "/p", "card_id": "c1" }),
            json!({ "project": "/p", "card_id": "c1", "depends_on": "a" }),
            json!({ "project": "/p", "card_id": "c1", "depends_on": ["a", 1] }),
            json!({ "project": "/p", "card_id": "c1", "depends_on": ["a", "  "] }),
            json!({ "project": "/p", "card_id": "c1", "depends_on": [null] }),
        ] {
            let error = parse_set_deps_params(&params)
                .expect_err(&format!("must reject malformed depends_on: {params}"));
            assert!(
                error.contains("depends_on"),
                "the error must name the offending field: {error}"
            );
        }

        // 合法值：去掉首尾空白；空数组是合法的「清空」。
        let parsed = parse_set_deps_params(&json!({
            "project": " /p/x ", "card_id": " c1 ", "depends_on": [" a ", "b"],
        }))
        .unwrap();
        assert_eq!(parsed.project, "/p/x");
        assert_eq!(parsed.card_id, "c1");
        assert_eq!(parsed.depends_on, vec!["a".to_string(), "b".to_string()]);
        assert!(
            parse_set_deps_params(&json!({ "project": "/p", "card_id": "c1", "depends_on": [] }))
                .unwrap()
                .depends_on
                .is_empty()
        );
    }

    /// `kanban/installed` 的入参解析：只接受字符串，其它类型与缺失一律忽略。
    ///
    /// 这条钉的是**本任务新写的解析**。底层 `installed_among` 的过滤语义由
    /// `kanban_install` 自己的测试覆盖，不在这里重复。
    #[test]
    fn installed_params_skip_non_strings_and_missing_lists() {
        assert!(projects_param(&json!({})).is_empty());
        assert!(projects_param(&json!({ "projects": "not-a-list" })).is_empty());
        assert!(projects_param(&json!({ "projects": [1, null, true] })).is_empty());
        assert_eq!(
            projects_param(&json!({ "projects": ["/a", 2, "/b"] })),
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    /// 空列表不能退化成「所有项目」——那会让侧栏画出全部项目的看板入口。
    #[test]
    fn an_empty_project_list_reports_nothing_installed() {
        assert!(
            crate::kanban_install::installed_among(&projects_param(&json!({ "projects": [] })))
                .is_empty()
        );
    }

    /// 添加后必须**尝试**为该项目的 daemon 申请启动，否则看板进程永远没人拉起。
    ///
    /// 这条守的是「接线还在」：真正的进程拉起由 supervisor 的集成测试覆盖，
    /// 这里只断言我们确实把请求交给了 `ensure_running`，且它的失败是可返回的
    /// 错误、没有静默伪装成功。传一个**已过期**的预算让它不 spawn 任何进程。
    /// 有人把 `wake_project_daemon_within` 改成空实现时，`is_err` 会变红。
    #[test]
    fn waking_a_daemon_surfaces_a_failure_instead_of_claiming_success() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();

        let outcome =
            crate::rpc::kanban::wake_project_daemon_within(&project, std::time::Duration::ZERO);

        assert!(
            outcome.is_err(),
            "an exhausted budget must be reported, not turned into a fake success: {outcome:?}"
        );
        assert!(
            outcome.unwrap_err().contains("budget"),
            "the error should say the budget was spent, proving `ensure_running` was reached"
        );
    }

    /// 添加只影响指定项目：另一个项目连目录都不该被创建。
    #[test]
    fn adding_a_project_touches_only_that_project() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        // `install_project` 会校验二进制存在，所以这里造一个真实文件当替身。
        let bin = dir.path().join("fake-kanban");
        std::fs::write(
            &bin,
            "#!/bin/sh
",
        )
        .unwrap();

        let outcome = crate::rpc::kanban::install_project(&a, &bin);
        assert!(outcome.is_ok(), "{outcome:?}");

        assert!(crate::kanban_install::is_added(&a));
        let manifest_path = yi_agent_supervisors::supervisor::Layout::for_workdir(&a)
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(manifest_path.exists());
        // 生产 `kanban/add` 路径写出的清单必须是 `yi-agent ... kanban run`。
        // 只钉 `manifest_json` 不够：这条覆盖 `install_project` → `ensure_supervisor_manifest`
        // → `manifest_json` 的整条链，正是 Task 2 复核时发现会漂移的那一段。
        let deployed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            deployed["args"][0], "kanban",
            "kanban/add must deploy `yi-agent kanban run ...`, got {}",
            deployed["args"]
        );
        assert_eq!(deployed["args"][1], "run");
        // 核心不变量。
        assert!(!crate::kanban_install::is_added(&b));
        assert!(!b.join(".yi-agent").exists());
    }

    /// 二进制不存在时不留半装状态：`added.json` 不能写。
    #[test]
    fn a_failed_install_leaves_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("x");
        std::fs::create_dir_all(&project).unwrap();

        let outcome = crate::rpc::kanban::install_project(
            &project,
            std::path::Path::new("/nonexistent/kanban"),
        );

        assert!(outcome.is_err());
        assert!(!crate::kanban_install::is_added(&project));
    }

    /// 板面里有 running 卡时，取出它们的标题（`title` 缺省时退回 `id`）。
    #[test]
    fn running_cards_are_reported_by_title() {
        let board = serde_json::json!({
            "cards": [
                { "id": "c1", "title": "写文档", "state": "running" },
                { "id": "c2", "title": "排队中", "state": "queued" },
                { "id": "c3", "state": "running" },
            ]
        });
        assert_eq!(
            running_card_titles(&board),
            vec!["写文档".to_string(), "c3".to_string()]
        );
    }

    /// `stale` 的 running 卡不算在跑：它写着一张 running，但当前宿主明确没有
    /// 加载它的会话（典型来源是宿主重启后卡不降级）。把它算在跑会让移除被永久
    /// 拒绝，而用户无法让一张根本没在跑的卡「结束」。
    #[test]
    fn stale_running_cards_are_not_counted_as_running() {
        let board = serde_json::json!({
            "cards": [
                { "id": "c1", "title": "宿主重启前的卡", "state": "running", "stale": true },
                { "id": "c2", "title": "真的在跑", "state": "running", "stale": false },
                { "id": "c3", "title": "没给 stale", "state": "running" },
            ]
        });
        assert_eq!(
            running_card_titles(&board),
            vec!["真的在跑".to_string(), "没给 stale".to_string()],
        );
    }

    /// 只剩 stale 的 running 卡时，移除应当**成功**——没有东西在跑，数据也不动。
    #[test]
    fn removing_succeeds_when_the_only_running_card_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-kanban");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        crate::rpc::kanban::install_project(dir.path(), &bin).unwrap();
        let board_path = crate::kanban_install::added_path(dir.path())
            .parent()
            .unwrap()
            .join("board.json");
        let original = "{\"cards\":[{\"id\":\"c1\",\"state\":\"running\"}]}".as_bytes();
        std::fs::write(&board_path, original).unwrap();
        let board = serde_json::json!({
            "cards": [{
                "id": "c1",
                "title": "宿主重启前的卡",
                "state": "running",
                "stale": true,
            }]
        });

        uninstall_project(dir.path(), Some(&board)).unwrap();

        assert!(!crate::kanban_install::is_added(dir.path()));
        assert_eq!(std::fs::read(&board_path).unwrap(), original);
    }

    /// 有卡在跑 → 拒绝移除，且清单与记录都还在。
    #[test]
    fn removing_with_a_running_card_is_refused_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-kanban");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        crate::rpc::kanban::install_project(dir.path(), &bin).unwrap();
        let board = serde_json::json!({
            "cards": [{ "id": "c1", "title": "正在跑", "state": "running" }]
        });

        let error = uninstall_project(dir.path(), Some(&board)).unwrap_err();

        assert!(error.contains("正在跑"), "错误里必须点名卡：{error}");
        assert!(crate::kanban_install::is_added(dir.path()));
        assert!(
            yi_agent_supervisors::supervisor::Layout::for_workdir(dir.path())
                .manifests_dir()
                .join("superpowers-kanban.json")
                .exists()
        );
    }

    /// 没有 running 卡 → 成功移除，且看板数据逐字节不变。
    #[test]
    fn removing_without_running_cards_keeps_the_board_data() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-kanban");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        crate::rpc::kanban::install_project(dir.path(), &bin).unwrap();
        let board_path = crate::kanban_install::added_path(dir.path())
            .parent()
            .unwrap()
            .join("board.json");
        let original = "{\"cards\":[{\"id\":\"c1\",\"title\":\"已完成\",\"state\":\"done\"}],\"next_order\":1}"
            .as_bytes();
        std::fs::write(&board_path, original).unwrap();
        let board = serde_json::json!({
            "cards": [{ "id": "c1", "title": "已完成", "state": "done" }]
        });

        uninstall_project(dir.path(), Some(&board)).unwrap();

        assert!(!crate::kanban_install::is_added(dir.path()));
        assert_eq!(std::fs::read(&board_path).unwrap(), original);
    }

    /// 从没添加过看板的项目一律拒绝：既挡住拼错的路径，也满足规格的「先校验已添加」。
    #[test]
    fn removing_a_project_that_never_added_a_board_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_removal(dir.path(), std::time::Duration::from_millis(100));
        assert!(
            matches!(plan, RemovalPlan::RefuseNotAdded),
            "未添加的项目必须拒绝，got {plan:?}"
        );
    }

    /// 清单在、socket 连得上却不应答（超时）= 进程正忙。必须**拒绝**：
    /// 当成「没有卡在跑」会停掉一个正在干活的看板。
    #[test]
    #[cfg(unix)]
    fn removing_is_refused_when_the_board_does_not_answer() {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let bin = project.join("fake-kanban");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        install_project(project, &bin).unwrap();

        // 把清单里的 socket 指到一个「只 accept、不应答」的真实 socket 上。
        // 这份清单是**手动重写**的（不是 `install_project` 的产物），但它描述的
        // 是当前格式，所以 `args` 从 `kanban run` 开始，与生产写出的形状一致。
        let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(project);
        let socket = layout.state_dir("superpowers-kanban").join("q.sock");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let manifest_path = layout.manifests_dir().join("superpowers-kanban.json");
        let manifest = serde_json::json!({
            "name": "superpowers-kanban",
            "command": bin.to_string_lossy(),
            "args": ["kanban", "run"],
            "switch_key": "superpowers_kanban",
            "stop_when_disabled": true,
            "query_socket": socket.to_string_lossy(),
        });
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let held = std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });

        let plan = plan_removal(project, std::time::Duration::from_millis(150));

        // 拒绝，且什么都没删。
        match plan {
            RemovalPlan::RefuseBusy(detail) => {
                assert!(detail.contains("看板正忙"), "错误该说明是忙：{detail}");
            }
            other => panic!("超时必须拒绝，got {other:?}"),
        }
        assert!(crate::kanban_install::is_added(project), "拒绝时不能删记录");
        assert!(manifest_path.exists(), "拒绝时不能删清单");
        let _ = held.join();
    }

    /// 清单不存在（进程没起）时允许移除——它不可能有卡在跑。
    #[test]
    fn removing_is_allowed_when_the_manifest_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let bin = project.join("fake-kanban");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        install_project(project, &bin).unwrap();
        // 故意删掉清单：模拟「记录还在、进程与清单都已不在」。
        std::fs::remove_file(
            yi_agent_supervisors::supervisor::Layout::for_workdir(project)
                .manifests_dir()
                .join("superpowers-kanban.json"),
        )
        .unwrap();

        let plan = plan_removal(project, std::time::Duration::from_millis(100));
        match plan {
            RemovalPlan::Remove { board } => assert!(board.is_none(), "没有清单就没有板面"),
            other => panic!("没有清单时必须允许移除，got {other:?}"),
        }
    }

    /// 看板进程没起来（查询不到板面）时要能移除——它不可能有卡在跑。
    #[test]
    fn removing_works_when_the_board_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-kanban");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        crate::rpc::kanban::install_project(dir.path(), &bin).unwrap();

        uninstall_project(dir.path(), None).unwrap();

        assert!(!crate::kanban_install::is_added(dir.path()));
    }

    /// 按需自愈的门禁：任一条件不满足都返回 false，全部满足才返回 true。
    #[test]
    fn auto_wake_gate_checks_all_six_conditions() {
        use crate::protocol::Scope;
        use crate::rpc::kanban::ops::UnavailableReason;

        // 全部满足 -> true
        assert!(should_auto_wake(
            true,
            Scope::Control,
            true,
            true,
            true,
            true,
            UnavailableReason::NotRunning
        ));
        assert!(should_auto_wake(
            true,
            Scope::Admin,
            true,
            true,
            true,
            true,
            UnavailableReason::NotRunning
        ));

        // 远端客户端 -> false：pairing 出来的设备默认就是 Control 级，
        // 所以单靠下面的 scope 判定挡不住它，必须显式拒绝。
        assert!(!should_auto_wake(
            false,
            Scope::Control,
            true,
            true,
            true,
            true,
            UnavailableReason::NotRunning
        ));
        assert!(!should_auto_wake(
            false,
            Scope::Admin,
            true,
            true,
            true,
            true,
            UnavailableReason::NotRunning
        ));

        // 低权限 Observe -> false
        assert!(!should_auto_wake(
            true,
            Scope::Observe,
            true,
            true,
            true,
            true,
            UnavailableReason::NotRunning
        ));
        // 未登记项目 -> false
        assert!(!should_auto_wake(
            true,
            Scope::Control,
            false,
            true,
            true,
            true,
            UnavailableReason::NotRunning
        ));
        // 项目目录不存在 -> false
        assert!(!should_auto_wake(
            true,
            Scope::Control,
            true,
            false,
            true,
            true,
            UnavailableReason::NotRunning
        ));
        // 未添加看板 -> false
        assert!(!should_auto_wake(
            true,
            Scope::Control,
            true,
            true,
            false,
            true,
            UnavailableReason::NotRunning
        ));
        // 开关关闭 -> false
        assert!(!should_auto_wake(
            true,
            Scope::Control,
            true,
            true,
            true,
            false,
            UnavailableReason::NotRunning
        ));
        // 非 NotRunning 状态（Busy / Disabled / NotAdded / Error / Starting）-> false
        for reason in [
            UnavailableReason::Busy,
            UnavailableReason::Disabled,
            UnavailableReason::NotAdded,
            UnavailableReason::Error,
            UnavailableReason::Starting,
        ] {
            assert!(
                !should_auto_wake(true, Scope::Control, true, true, true, true, reason),
                "reason {reason:?} must not trigger auto-wake"
            );
        }
    }

    #[test]
    fn settings_read_defaults_when_missing_and_reports_running_sessions() {
        use chrono::TimeZone;
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Local
            .with_ymd_and_hms(2026, 10, 1, 8, 0, 0)
            .single()
            .unwrap();
        let value = read_global_settings_in(Some(dir.path()), now, 2);
        assert_eq!(value["default_max_tasks"], 3);
        assert_eq!(value["windows"].as_array().unwrap().len(), 0);
        assert_eq!(value["effective_limit"], 3);
        assert_eq!(value["running_sessions"], 2);
        assert_eq!(value["auto_merge"], false);
    }

    #[test]
    fn settings_write_updates_auto_merge_preserves_when_omitted_and_rejects_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Local::now();

        // Enable auto_merge
        let written = write_global_settings_in(
            Some(dir.path()),
            &serde_json::json!({
                "default_max_tasks": 3,
                "windows": [],
                "auto_merge": true
            }),
            now,
            0,
        )
        .unwrap();
        assert_eq!(written["auto_merge"], true);

        let reloaded = read_global_settings_in(Some(dir.path()), now, 0);
        assert_eq!(reloaded["auto_merge"], true);

        // Omitting auto_merge preserves true
        let preserved = write_global_settings_in(
            Some(dir.path()),
            &serde_json::json!({
                "default_max_tasks": 4,
                "windows": []
            }),
            now,
            0,
        )
        .unwrap();
        assert_eq!(preserved["auto_merge"], true);

        // Invalid type is rejected with invalid_params (-32602) and does not overwrite
        let err = write_global_settings_in(
            Some(dir.path()),
            &serde_json::json!({
                "default_max_tasks": 9,
                "windows": [],
                "auto_merge": "true"
            }),
            now,
            0,
        )
        .unwrap_err();
        assert_eq!(err.code, -32602);
        let after_invalid = read_global_settings_in(Some(dir.path()), now, 0);
        assert_eq!(after_invalid["default_max_tasks"], 4);
        assert_eq!(after_invalid["auto_merge"], true);

        // Valid write can toggle auto_merge back off
        let disabled = write_global_settings_in(
            Some(dir.path()),
            &serde_json::json!({
                "default_max_tasks": 4,
                "windows": [],
                "auto_merge": false
            }),
            now,
            0,
        )
        .unwrap();
        assert_eq!(disabled["auto_merge"], false);
        assert_eq!(
            read_global_settings_in(Some(dir.path()), now, 0)["auto_merge"],
            false
        );
    }

    #[test]
    fn write_global_settings_in_supports_partial_patch_and_updates_effective_limit() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Local::now();

        // 先写入完整设置
        let initial = write_global_settings_in(
            Some(dir.path()),
            &serde_json::json!({
                "default_max_tasks": 3,
                "windows": [],
                "auto_merge": false
            }),
            now,
            0,
        )
        .unwrap();
        assert_eq!(initial["default_max_tasks"], 3);
        assert_eq!(initial["auto_merge"], false);
        assert_eq!(initial["effective_limit"], 3);

        // 仅 patch auto_merge，其余字段保留
        let only_auto_merge = write_global_settings_in(
            Some(dir.path()),
            &serde_json::json!({ "auto_merge": true }),
            now,
            0,
        )
        .unwrap();
        assert_eq!(only_auto_merge["auto_merge"], true);
        assert_eq!(only_auto_merge["default_max_tasks"], 3);
        assert_eq!(only_auto_merge["effective_limit"], 3);

        // 仅 patch default_max_tasks，auto_merge 保留
        let only_default_max_tasks = write_global_settings_in(
            Some(dir.path()),
            &serde_json::json!({ "default_max_tasks": 0 }),
            now,
            0,
        )
        .unwrap();
        assert_eq!(only_default_max_tasks["default_max_tasks"], 0);
        assert_eq!(only_default_max_tasks["auto_merge"], true);
        assert_eq!(only_default_max_tasks["effective_limit"], 0);

        // 落盘结果与返回一致
        let reloaded = read_global_settings_in(Some(dir.path()), now, 0);
        assert_eq!(reloaded["default_max_tasks"], 0);
        assert_eq!(reloaded["auto_merge"], true);
        assert_eq!(reloaded["effective_limit"], 0);
    }

    #[test]
    fn settings_write_preserves_runtime_fields_and_allows_zero() {
        use chrono::TimeZone;
        let dir = tempfile::tempdir().unwrap();
        let initial = yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 3,
            interval_secs: 45,
            archive_grace_hours: 72,
            instance_wait_secs: 20,
            auto_merge: false,
            windows: Vec::new(),
        };
        initial.save_global_in(dir.path()).unwrap();

        let params = serde_json::json!({
            "default_max_tasks": 0,
            "windows": [
                { "days": "Mon-Fri", "start": "00:00", "end": "09:00", "all_day": false, "max_tasks": 5 }
            ]
        });
        // 2026-10-01 是周四 08:00，命中窗口 → effective_limit = 5
        let thursday_morning = chrono::Local
            .with_ymd_and_hms(2026, 10, 1, 8, 0, 0)
            .single()
            .unwrap();
        let written = write_global_settings_in(Some(dir.path()), &params, thursday_morning, 3)
            .expect("valid patch must succeed");
        assert_eq!(written["default_max_tasks"], 0);
        assert_eq!(written["effective_limit"], 5);
        assert_eq!(written["running_sessions"], 3);
        // 开始时间必须原样是 `00:00`：桌面端只接受 `00:00..=23:59` 作为开始时间，
        // 若这里回 `24:00`，前端读回时会把这条默认时段丢掉、下次保存再从盘上抹掉。
        assert_eq!(written["windows"][0]["start"], "00:00");
        assert_eq!(written["windows"][0]["end"], "09:00");
        assert_eq!(written["windows"][0]["all_day"], false);
        assert_eq!(written["windows"][0]["max_tasks"], 5);

        // 2026-10-01 周四 10:00，未命中窗口 → 回退默认 0
        let thursday_midday = chrono::Local
            .with_ymd_and_hms(2026, 10, 1, 10, 0, 0)
            .single()
            .unwrap();
        let reloaded_midday = read_global_settings_in(Some(dir.path()), thursday_midday, 1);
        assert_eq!(reloaded_midday["effective_limit"], 0);

        // 校验非并发字段未被覆盖
        let on_disk =
            yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_global_in(dir.path());
        assert_eq!(on_disk.interval_secs, 45);
        assert_eq!(on_disk.archive_grace_hours, 72);
        assert_eq!(on_disk.instance_wait_secs, 20);
    }

    #[test]
    fn settings_helpers_handle_a_missing_home_without_touching_disk() {
        use chrono::TimeZone;
        let now = chrono::Local
            .with_ymd_and_hms(2026, 10, 1, 8, 0, 0)
            .single()
            .unwrap();
        // 没有 HOME 时读侧退回默认日历，不 panic、不写盘。
        let value = read_global_settings_in(None, now, 1);
        assert_eq!(value["default_max_tasks"], 3);
        assert_eq!(value["windows"].as_array().unwrap().len(), 0);
        assert_eq!(value["running_sessions"], 1);

        // 写侧没有落点，必须报内部错误而不是假装成功。
        let params = serde_json::json!({ "default_max_tasks": 0, "windows": [] });
        let err = write_global_settings_in(None, &params, now, 0).unwrap_err();
        assert_eq!(err.code, -32603);
    }

    #[test]
    fn settings_write_rejects_invalid_payload_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Local::now();
        let bad = serde_json::json!({
            "default_max_tasks": 2,
            "windows": [
                { "days": "Mon", "start": "18:00", "end": "09:00", "all_day": false, "max_tasks": 2 }
            ]
        });
        let err = write_global_settings_in(Some(dir.path()), &bad, now, 0).unwrap_err();
        assert_eq!(err.code, -32602);
        let path = yi_agent_kanban_core::layout::global_settings_path_in(dir.path()).unwrap();
        assert!(!path.exists(), "invalid write must not touch disk");
    }

    /// 仅供 `best_effort_interrupt_thread` 用的最小 `ThreadSession`：其余字段
    /// 只为把 struct 填满（与 `server/evict_idle_tests.rs` 的 `test_session` 同款）。
    fn test_session_with_interrupt(
        thread_id: &str,
        turn: Option<&str>,
        interrupt_tx: tokio::sync::mpsc::Sender<String>,
    ) -> crate::session::ThreadSession {
        let (prompt_tx, _prompt_rx) = tokio::sync::mpsc::channel(1);
        let (interject_tx, _interject_rx) = tokio::sync::mpsc::channel(1);
        let (session_tx, _session_rx) = tokio::sync::mpsc::channel(1);
        crate::session::ThreadSession {
            thread_id: thread_id.to_string(),
            cwd: std::env::temp_dir().display().to_string(),
            model: "test".to_string(),
            active_turn_id: turn.map(str::to_string),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            side_source: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            detected_urls: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
            prompt_tx,
            interrupt_tx,
            interject_tx,
            in_flight_interjections: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_tx,
            store: std::sync::Arc::new(
                crate::thread_store::ThreadStore::new(&std::env::temp_dir()),
            ),
            status: std::sync::Arc::new(std::sync::Mutex::new(crate::protocol::ThreadStatus::Idle)),
            subagent_tx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).0,
            writer_lock: None,
            live_session: None,
            context_inspector: crate::session::empty_context_inspector(),
        }
    }

    /// 尽力中止的三个象限：未加载 → `false` 且不报错；活跃 → 把 `active_turn_id`
    /// 送进 `interrupt_tx` 并回 `true`；空闲 → `false` 且不投递。
    ///
    /// 这里的关键语义是「尽力」：未加载的线程在项目 runtime 表里找不到绑定，
    /// `cancel_thread_children` 必然报错——这条用例钉住该错误只被日志吞掉，
    /// 绝不向上冒泡（否则会回滚已经落盘的 `cancelled` 状态）。
    #[tokio::test]
    async fn best_effort_interrupt_thread_sends_active_turn_id_and_handles_missing_thread() {
        let mut threads: std::collections::HashMap<String, crate::session::ThreadSession> =
            std::collections::HashMap::new();
        let runtimes: crate::server::ProjectRuntimes =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

        // 1) 未加载的线程：返回 false，不报错。
        assert!(!best_effort_interrupt_thread(&runtimes, &threads, "missing-thread").await);

        // 2) 已加载且有活跃 turn：发送 turn_id 并返回 true。
        let (interrupt_tx, mut interrupt_rx) = tokio::sync::mpsc::channel::<String>(4);
        threads.insert(
            "thr-active".to_string(),
            test_session_with_interrupt("thr-active", Some("turn-42"), interrupt_tx),
        );
        assert!(best_effort_interrupt_thread(&runtimes, &threads, "thr-active").await);
        assert_eq!(interrupt_rx.try_recv().ok().as_deref(), Some("turn-42"));

        // 3) 已加载但空闲（active_turn_id == None）：返回 false，不投递。
        let (idle_tx, mut idle_rx) = tokio::sync::mpsc::channel::<String>(4);
        threads.insert(
            "thr-idle".to_string(),
            test_session_with_interrupt("thr-idle", None, idle_tx),
        );
        assert!(!best_effort_interrupt_thread(&runtimes, &threads, "thr-idle").await);
        assert!(idle_rx.try_recv().is_err());
    }
}

#[cfg(test)]
mod resident_tests {
    use super::*;

    /// 启动期自愈：只补「已添加看板却漏登记」的项目，已有登记不重复写，普通项目不碰。
    #[test]
    fn reconcile_added_resident_registrations_heals_missing_added_projects_only() {
        let resident_dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let added_proj = root.path().join("added");
        let plain_proj = root.path().join("plain");
        std::fs::create_dir_all(&added_proj).unwrap();
        std::fs::create_dir_all(&plain_proj).unwrap();
        crate::kanban_install::mark_added(&added_proj, true).unwrap();

        let repaired = reconcile_added_resident_registrations(
            &[added_proj.clone(), plain_proj.clone()],
            resident_dir.path(),
        );
        assert_eq!(repaired, 1, "only the added project must be backfilled");
        let listed = yi_agent_store::resident::list(resident_dir.path());
        assert!(
            listed.contains(&resident_key(&added_proj)),
            "added project must be registered: {listed:?}"
        );
        assert!(
            !listed.contains(&plain_proj) && !listed.contains(&resident_key(&plain_proj)),
            "plain project must not be registered: {listed:?}"
        );

        let repaired_again =
            reconcile_added_resident_registrations(&[added_proj, plain_proj], resident_dir.path());
        assert_eq!(repaired_again, 0, "second pass must be a no-op");
    }
}
