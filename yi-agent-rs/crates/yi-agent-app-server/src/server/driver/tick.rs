//! driver tick：每轮推进一次 driver，处理 action 与空闲回收。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 7）。

use crate::session::ThreadSession;
use crate::session_driver::DriverState;
use crate::workspace_index::WorkspaceIndex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, oneshot};
use yi_agent_core::permission::Decision;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::server::{
    BuiltAgent, ProcessWatch, ProjectRuntimes, ServeLauncher, ThreadRoots, TurnEvent,
};

/// 通用会话驱动的一轮:对每个「需要常驻 daemon」的项目、每个声明了
/// `session_driver` 的插件,拉一拍(`driver_step`)。
///
/// **内联在主循环里**(3s interval tick),不与任何 RPC 分支并发——`threads`
/// 等仍是主循环的局部量,`&mut` 借用按顺序发生(见设计约束:不让驱动另起任务
/// 并发访问 `threads`)。
///
/// 发现来源全是**通用**事实:项目来自 `yi_agent_store::resident::list`(哪些项目
/// 需要常驻 daemon),插件来自 `driver_plugins`(清单里 `session_driver: true`)。
/// 宿主不认识看板、卡片或合并——它只转发 `driver/next` 并执行插件给出的通用动作。
///
/// 会话空闲快照(`idle`)在**循环内**按 tick 采集:一轮 tick 里若刚起了一个会话,
/// 下一拍插件才看得到它的状态;且闭包持有的是 owned `HashMap`,不与 launcher
/// 需要的 `&mut threads` 冲突。
///
/// 两处失败**只记日志**,绝不中断本拍、也不影响 RPC:项目在常驻登记表里却没有任何
/// 驱动插件(宿主这一拍**根本没问**),以及某个插件这一拍问不通(问了但没打通)。
/// 二者必须分得开,否则「我没人可问」在日志里与「我问了、它失败了」一模一样。
/// 与主循环其它失败点同款:一个插件不可用不得影响其它插件。
/// Whether `driver_tick` may poll plugins and start sessions on this tick.
///
/// The legacy `retirement` / `freeze` markers are a managed-mode concept ("this
/// instance finished moving to the guardian, so nobody else may start unattended
/// work"). Under Phase 1's embedded-only cutover, an embedded process owns its
/// own runtime and never migrated anywhere — a machine upgrading from Managed
/// mode still has `~/.yi-agent/` on disk with that marker in it, and honouring
/// it here would permanently disable kanban / `session_driver` supervision even
/// after `once_unattended_within` resumed starting daemons.
///
/// * `Embedded`: ignores legacy retirement / freeze markers; still yields while
///   an active migration holds [`RetirementGate`].
/// * `Managed`: keeps checking [`yi_agent_supervisors::watch::may_start_unattended`]
///   and [`RetirementGate::is_held`], matching the pre-cutover contract.
pub(crate) fn may_run_driver_tick(
    policy: yi_agent_subagent::attach::BringUpPolicy,
    instance_home: &Path,
) -> bool {
    if policy != yi_agent_subagent::attach::BringUpPolicy::Embedded
        && !yi_agent_supervisors::watch::may_start_unattended(instance_home)
    {
        return false;
    }
    // 迁移可能正要停掉这个实例的进程。此时再向插件要"下一步"并起会话，等于在
    // 关机的机器上开新工地。`ensure` 那条路径用同一把闸排空在途 tick，这里保持
    // 同一个答案：闸被持有就这一拍什么都不做，下一拍重新读标记。
    !yi_agent_supervisors::lifecycle::migration_operation::RetirementGate::is_held(instance_home)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn driver_tick<F>(
    resident_dir: &Path,
    drivers: &mut HashMap<(PathBuf, String), DriverState>,
    threads: &mut HashMap<String, ThreadSession>,
    pending_activation: &mut HashMap<String, Option<Arc<ThreadRoot>>>,
    process_watches: &mut HashMap<String, ProcessWatch>,
    children_watches: &mut HashMap<String, crate::server::ChildrenWatch>,
    uploads: &mut crate::image_upload::UploadRegistry,
    runtimes: &ProjectRuntimes,
    thread_roots: &ThreadRoots,
    managed: &crate::server::ManagedSlot,
    models_path: &Path,
    // The bring-up choice the entry point resolved once. Driven sessions must
    // attach with the same policy as hand-started ones.
    bringup: &Arc<yi_agent_subagent::binding::BringUpChoice>,
    cfg: &RuntimeConfig,
    hub: &Arc<crate::broadcast::Broadcaster>,
    turn_tx: &mpsc::Sender<TurnEvent>,
    pending: &Arc<Mutex<HashMap<String, oneshot::Sender<Decision>>>>,
    permission_timeout: Duration,
    perm_seq: &Arc<AtomicU64>,
    theme: &crate::theme_tool::ThemeHandle,
    git_diff: &crate::git_diff_tool::GitDiffHandle,
    workspaces: &WorkspaceIndex,
    build_agent: &F,
    // 进程级运行期设置绑定:被驱动会话所在项目的内嵌 daemon 也跟随保存。
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    lead_inbox: &crate::lead::LeadInbox,
    lead_replies: &crate::lead::LeadReplies,
    lead_control: &crate::lead_control::LeadControlInbox,
    lead_control_replies: &crate::lead_control::LeadControlReplies,
    // 组长开关：被驱动的会话与手工会话必须是同一个判定，否则「关掉开关」
    // 只对用户手工开的会话生效，而看板/驱动会话仍会注册组长工具。
    lead_agent_enabled: bool,
    // 实例根：驱动闸门要读它的授权表。**显式传入**而不是在函数里读环境变量：
    // 读进程环境会让测试撞上开发者真实的 `~/.yi-agent`，而且同一个进程里
    // 多实例（桌面壳 + sidecar）会读到同一个值。
    instance_home: &Path,
    // 本进程正在驱动的父会话表（旁问来源）。驱动器起的会话同样是父会话，
    // 必须能被 `/side` 看到；`None` = 宿主无旁问能力。
    live_side_parents: Option<&Arc<crate::side_conversation::LiveSideParents>>,
    live_sessions: Option<&Arc<crate::live_sessions::LiveSessions>>,
) where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
    ) -> anyhow::Result<BuiltAgent>,
{
    if !may_run_driver_tick(bringup.policy, instance_home) {
        return;
    }
    for project in yi_agent_store::resident::list(resident_dir) {
        // 「没人可问」必须与「问了、失败了」在日志里分得开:项目已在常驻登记表里,
        // 却拿不出任何声明 `session_driver` 的插件(清单目录缺失,或里面每份清单都
        // 损坏被 `load_manifests` 丢掉)。若只在这里静默 `continue`,一个健康的 daemon
        // 就会永远不被问起而无一行日志——那正是「注册过了却什么都没发生」的现场。
        let plugins = crate::session_driver::driver_plugins(&project);
        if plugins.is_empty() {
            eprintln!(
                "[app-server] driver tick: {} is registered as resident but has no \
                 session_driver plugin, so nothing was asked",
                project.display()
            );
        }
        for plugin in plugins {
            // 先采**一次**热表快照（owned），两处用途共用它：`loaded_threads`
            // 原样上送，旧 `threads[].idle` 由同一份读数导出。这样同一个 ID 在
            // 一拍里的两个字段不可能给出互相矛盾的答案（一个说闲、一个说忙），
            // 也不会因为采两次而让「这一拍」有两个时刻。
            //
            // 采样必须在构造 launcher **之前**：launcher 持有 `&mut threads`，
            // 之后再借 `threads` 就是借用冲突（这正是原来那份 owned `HashMap`
            // 存在的原因）。
            let snapshot = crate::session_driver::loaded_threads_snapshot(threads);
            let idle_snapshot: HashMap<String, bool> = snapshot
                .iter()
                .map(|fact| (fact.thread_id.clone(), fact.idle))
                .collect();
            let idle =
                move |thread_id: &str| idle_snapshot.get(thread_id).copied().unwrap_or(false);
            // 全机运行会话数:必须在构造 launcher **之前**算——launcher 持有
            // `&mut threads`,之后再借 `threads` 就是借用冲突。口径与上面的 idle
            // 快照同源(同一份 `ThreadSession`),所有归属的会话都在内:手动开的、
            // 别的插件起的、看板起的。插件靠它算「全机余量」,限的是总流量。
            let sessions_running = crate::session_driver::running_sessions(threads);
            // 该 (项目, 插件) 的驱动记账跨 tick 存活:`results` 要在下一拍回报,
            // `threads` 要让插件看见自己起过的会话。
            let state = drivers
                .entry((project.clone(), plugin.clone()))
                .or_default();
            // 活着与否只能由宿主回答:`threads` 表的成员即活会话(会话结束就从表里
            // 摘掉)。每拍刷新一次,插件据此持有/释放并发名额、判 stale——它**不能**
            // 从 idle 推断(空闲的会话还活着),更不能从卡片状态推断。
            for driven in &mut state.threads {
                driven.alive = threads.contains_key(&driven.thread_id);
            }
            let mut launcher = ServeLauncher {
                threads,
                pending_activation,
                process_watches,
                children_watches,
                uploads,
                runtimes,
                thread_roots,
                managed,
                models_path,
                bringup,
                live_settings,
                lead_agent_enabled,
                cfg,
                hub,
                turn_tx,
                pending,
                permission_timeout,
                perm_seq,
                theme,
                git_diff,
                workspaces,
                live_side_parents,
                live_sessions,
                build_agent,
                lead_inbox,
                // 驱动器从不对组长投递,故回信登记表原样借入即可(签名要求)。
                lead_replies,
                // 写通道与结果登记表同理:驱动器不执行写指令,只为满足 launcher 签名。
                lead_control,
                lead_control_replies,
                // 驱动器从不对组长投递:`LeadTarget` 的解析会**落盘**一个组长
                // meta(见 `resolve_lead_target`),而驱动器每 3s 就要为每个
                // (项目, 插件) 构造一次 launcher——在这里解析会让每次 tick 都
                // 替所有项目写一遍 meta,并把「谁拉起组长」变成驱动器。`None`
                // 是诚实取值:该 launcher 只负责起被驱动的会话。
                lead_target: None,
                // 驱动闸门：插件平台移除后没有授权表可读，故不设闸。
                // `DriverGate` trait 本身保留，等内建驱动接入时再决定权限模型。
                driver_gate: None,
                #[cfg(test)]
                before_prompt_send: None,
            };
            // 查询闭包是**驱动的对外询问**这一步：连上该清单声明的查询 socket，
            // 发一条 `driver/next`，把 `plugin.result` 的 value 交回 `driver_step`。
            //
            // 三种失败在这里各说各的，绝不含糊成「无事可做」：
            //   1. 清单没有可用 socket（路径解析失败/超长）→ 说出为什么；
            //   2. 连不上/超时 → 带 socket 路径与原错误；
            //   3. 连上了但回 `plugin.error` 或形状不对 → 原样转达。
            //
            // 失败返回 `Err`，`driver_step` 会把它压成本拍不推进、`results` 保留
            // 重发——这正是要的：查询失败不能让宿主误以为"插件说没事"。
            let scope = project.clone();
            let log_project = project.clone();
            let log_plugin = plugin.clone();
            let last_answer: StdMutex<Option<serde_json::Value>> = StdMutex::new(None);
            let socket_for_this_plugin = yi_agent_supervisors::manifest::load_manifests(
                &yi_agent_supervisors::supervisor::Layout::for_workdir(&project).manifests_dir(),
            )
            .into_iter()
            .find(|manifest| manifest.name == plugin)
            .and_then(|manifest| {
                let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(&project);
                let state_dir = layout.state_dir(&manifest.name);
                manifest
                    .query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
                    .and_then(|resolved| resolved.ok())
            });
            let query = |params: &serde_json::Value| {
                let Some(socket) = socket_for_this_plugin.as_deref() else {
                    let message = format!(
                        "{log_plugin} declares session_driver but no usable query socket, \
                         so it cannot be asked"
                    );
                    eprintln!(
                        "[app-server] driver tick: cannot ask {} for {}: {}",
                        log_plugin,
                        log_project.display(),
                        message
                    );
                    return Err(message);
                };
                match yi_agent_supervisors::query_client::query(
                    socket,
                    "driver/next",
                    params,
                    yi_agent_supervisors::query_client::DEFAULT_TIMEOUT,
                ) {
                    Ok(answer) => {
                        *last_answer
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some(answer.clone());
                        Ok(answer)
                    }
                    Err(error) => {
                        let message = error.to_string();
                        eprintln!(
                            "[app-server] driver tick: cannot ask {} for {}: {}",
                            log_plugin,
                            log_project.display(),
                            message
                        );
                        let _ = &scope;
                        Err(message)
                    }
                }
            };
            let outcome = crate::session_driver::driver_step(
                &query,
                &mut state.threads,
                &mut state.results,
                &mut launcher,
                &plugin,
                &idle,
                sessions_running,
                &snapshot,
            )
            .await;
            // 本拍的结果**不在此处收割**:插件靠 `results` 才知道动作成没成、
            // 起了哪个 thread(spec §4.3),而 `driver_step` 只把它交回调用方。
            // 存进跨 tick 的记账里,下一拍才回报——早一拍回报等于插件还没被告知
            // 结果就先被问下一步。
            if let Some(result) = outcome {
                state.results.push(result);
            } else if state.results.is_empty() {
                // 第三种无声失败:查询**成功了**,但宿主解析不出动作(字段漂移、
                // 插件比宿主新、应答根本不是约定形状)。它在 `driver_step` 里与
                // 「插件说无事可做」同型(都回 `None`),不在这里分辨的话,断链就
                // 每 3s 无声重复一次。前两种失败(没人可问 / 问不通)已各有日志,
                // 这里补第三处。
                //
                // 两个前提使它不误报:本拍 `results` 为空——非空就说明至少交出了
                // 一个动作,或上一拍的动作还在等回报;且只认契约形状
                // `{"action": null}` 为「正常空闲」(见 driver-protocol.json 的
                // `answers.nothing`),那是唯一能合法回 `None` 的稀有情形。
                // 剩下仍回 `None` 的,只能是对不上契约的应答。
                let answer = last_answer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(answer) = answer
                    && !crate::session_driver::is_explicit_no_action(&answer)
                {
                    let keys = match answer.as_object() {
                        Some(map) => map.keys().cloned().collect::<Vec<_>>().join(", "),
                        None => "<not a JSON object>".to_string(),
                    };
                    eprintln!(
                        "[app-server] driver tick: {log_plugin} for {} answered driver/next \
                             with a shape the host cannot parse (top-level keys: {keys}), so this \
                             tick did nothing",
                        log_project.display()
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::may_run_driver_tick;
    use yi_agent_subagent::attach::BringUpPolicy;

    /// An embedded app-server must keep running `driver_tick` (kanban / plugin
    /// session drivers) even when `~/.yi-agent/` still carries a legacy
    /// retirement marker left behind by Managed mode.
    #[test]
    fn embedded_driver_tick_ignores_a_legacy_retirement_marker() {
        let instance = tempfile::tempdir().unwrap();
        yi_agent_supervisors::lifecycle::retirement::retire(
            instance.path(),
            "managed runtime took over",
        )
        .unwrap();

        assert!(
            may_run_driver_tick(BringUpPolicy::Embedded, instance.path()),
            "an embedded driver tick must not be permanently disabled by a legacy retirement marker"
        );
        assert!(
            !may_run_driver_tick(BringUpPolicy::Managed, instance.path()),
            "the managed policy still respects the retirement marker"
        );
    }

    /// Same upgrade path with a legacy freeze marker instead of a retired one.
    #[test]
    fn embedded_driver_tick_ignores_a_legacy_freeze_marker() {
        let instance = tempfile::tempdir().unwrap();
        yi_agent_supervisors::lifecycle::retirement::freeze(
            instance.path(),
            "a migration is running",
        )
        .unwrap();

        assert!(
            may_run_driver_tick(BringUpPolicy::Embedded, instance.path()),
            "an embedded driver tick must not be permanently disabled by a legacy freeze marker"
        );
        assert!(
            !may_run_driver_tick(BringUpPolicy::Managed, instance.path()),
            "the managed policy still respects the freeze marker"
        );
    }

    /// An active `RetirementGate` is a live concurrency guard, not a leftover
    /// marker: even embedded mode yields while a migration holds the gate.
    #[test]
    fn driver_tick_yields_while_the_retirement_gate_is_held() {
        let instance = tempfile::tempdir().unwrap();
        let budget =
            yi_agent_lifecycle::deadline::Deadline::after(std::time::Duration::from_secs(5));
        let _gate = yi_agent_supervisors::lifecycle::migration_operation::RetirementGate::acquire(
            instance.path(),
            budget,
        )
        .unwrap();

        assert!(
            !may_run_driver_tick(BringUpPolicy::Embedded, instance.path()),
            "embedded driver tick must yield while an active migration holds the gate"
        );
        assert!(
            !may_run_driver_tick(BringUpPolicy::Managed, instance.path()),
            "managed driver tick must yield while an active migration holds the gate"
        );
    }
}
