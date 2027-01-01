//! 单项目无头驱动循环:一个项目、一个宿主、一条驱动路径。
//!
//! 桌面端不在线时,`yi-agent kanban-host`(见 CLI crate)用本模块跑起与桌面端
//! **同一套引擎**:同样的 `driver_tick_for_projects`、同样的 `TurnEvent` 泵。
//! 本模块只多做一件事——每 1 秒探一次生命周期,决定继续驱动还是退出。
//!
//! 三条退出路径(见 [`SingleProjectExitReason`]):
//! 1. 看板被卸载(`added.json` 消失)→ 立刻退出;
//! 2. 桌面端上线 → 先排空活跃 turn 再让位(排空期间停止接新卡);
//! 3. 最后一个持有 `tui-kanban.lease` 的 TUI 退出 → 立刻退出。
//!
//! 判断本身被抽成纯函数 [`evaluate_lifecycle`],不碰 I/O,故三条路径都能秒级
//! 单测覆盖。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use tokio::sync::{Mutex, mpsc};
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;

use crate::server::{
    ChildrenWatch, DRIVER_TICK, PERMISSION_TIMEOUT, ProcessWatch, ProjectRuntimes, ServeLauncher,
    ThreadRoots, TurnEvent,
};
use yi_agent_subagent::thread_root::ThreadRoot;

/// 生命周期探测周期。1s 的粒度足够让「桌面端刚上线」在用户感知前就被让位,
/// 又不至于把「每拍三次 flock + 一次 stat」变成可测量的开销。
const LIFECYCLE_TICK: Duration = Duration::from_secs(1);

/// 退出前等待在途 turn 收尾的上限。
///
/// 一轮对话可能跑几分钟(工具调用、长生成),但无头宿主在最后一个 TUI 关掉之后
/// 没有任何人能观察它:等得越久,「用户以为已经停了、其实还有进程在跑」的窗口
/// 就越大。10s 足够收完一次刚被 interrupt 的 provider 流(实测通常 <1s),
/// 又不至于把一次卡死的调用变成永久挂起。
const DRAIN_BUDGET: Duration = Duration::from_secs(10);

/// 本宿主为什么退出驱动循环。
///
/// 调用方(CLI 的 `kanban-host`)据此决定后续动作,因此每一种都必须是**可分辨的
/// 事实**,不能合并成「退出了」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleProjectExitReason {
    /// 用户通过 `/kanban stop` 或桌面端卸载了看板（`added.json` 已不存在）。
    Uninstalled,
    /// 桌面端已上线，且本宿主已排空所有活跃 turn，让位给桌面端接管。
    YieldedToDesktop,
    /// 所有持有 `tui-kanban.lease` 的 TUI 窗口均已退出。
    AllTuisExited,
}

/// 驱动循环每拍观察到的生命周期事实。纯数据,不含任何句柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LifecycleProbe {
    pub kanban_added: bool,
    pub desktop_online: bool,
    pub any_tui_alive: bool,
    pub running_sessions: usize,
    pub already_draining: bool,
}

/// [`evaluate_lifecycle`] 的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LifecycleDecision {
    /// 正常继续驱动。
    Continue,
    /// 桌面端已上线但仍有活跃 turn：停止接新卡，登记 resident，等活跃 turn 归零。
    DrainForDesktop { first_transition: bool },
    /// 立即退出驱动循环。
    Exit(SingleProjectExitReason),
}

/// 单项目无头宿主的启动参数。
///
/// 全部字段都由调用方(CLI)决定,本模块不自己推断路径:`project` 与
/// `instance_home` 一错就会去驱动别人的项目、或把 resident 登记写到别人的实例里。
#[derive(Debug, Clone)]
pub struct SingleProjectDriverConfig {
    /// 要驱动的项目根目录。
    pub project: PathBuf,
    /// 实例根(`~/.yi-agent` 或 `YI_AGENT_HOME`),`app-server.lock` 与 resident 表都在这里。
    pub instance_home: PathBuf,
    /// 项目级运行目录,`tui-kanban.lease` / `session-driver.lock` 在这里。
    pub runtime_dir: PathBuf,
    /// 与桌面端同源的运行期配置。
    pub cfg: RuntimeConfig,
    /// 模型目录文件(`models.json`)路径。
    pub models_path: PathBuf,
}

pub(crate) fn evaluate_lifecycle(probe: LifecycleProbe) -> LifecycleDecision {
    // 顺序即优先级,不可调换:
    // 1. 看板都没了,其它信号都没有意义(桌面在线也不该继续驱动一个不存在的看板);
    // 2. 桌面在线优先于「TUI 全退出」——桌面接管比因为 TUI 退出而停摆更符合用户预期;
    // 3. 最后才是「没人要这个看板了」。
    if !probe.kanban_added {
        return LifecycleDecision::Exit(SingleProjectExitReason::Uninstalled);
    }
    if probe.desktop_online {
        // 还有活跃 turn 就让它们跑完;此刻起不再接新卡(调用方据 `draining` 跳过 tick)。
        // `first_transition` 只在首次迁移时为真,让登记动作恰好发生一次。
        if probe.running_sessions == 0 {
            return LifecycleDecision::Exit(SingleProjectExitReason::YieldedToDesktop);
        }
        return LifecycleDecision::DrainForDesktop {
            first_transition: !probe.already_draining,
        };
    }
    if !probe.any_tui_alive {
        return LifecycleDecision::Exit(SingleProjectExitReason::AllTuisExited);
    }
    LifecycleDecision::Continue
}

/// 跑起单项目无头驱动循环,直到三条退出路径之一发生。
///
/// 状态构造与 `serve()` 同源但**刻意最小**:只保留本循环真正读写的那些。没有
/// 客户端连接,故没有 `hub` 订阅者、没有 `side_tasks`、没有电源/主题泵——那些
/// 是桌面宿主的职责。空的 `Broadcaster` 仍必须建:驱动路径会往里播事件,给它
/// 一个真实(但无人订阅)的中心,行为才与桌面端一致。
pub async fn serve_single_project_driver(
    config: SingleProjectDriverConfig,
    live_settings: Option<RuntimeSettingsBinding>,
) -> SingleProjectExitReason {
    let project = config.project.clone();
    let cfg = config.cfg.clone();

    // ---- 与 `serve()` 同源的局部状态 ----
    let mut drivers: HashMap<(PathBuf, String), crate::session_driver::DriverState> =
        HashMap::new();
    let mut driver_locks: HashMap<PathBuf, yi_agent_store::flock::FileLock> = HashMap::new();
    // 整机活动表的一行归宿主进程所有（不是每个项目一份），跨拍复用同一个 owner。
    // 让位/退出时必须立刻放弃它（`drop(host_activity.take())` 释放 flock），
    // 见下方生命周期分支。
    let mut host_activity: Option<yi_agent_store::activity::LocalActivity> = None;
    let mut threads: HashMap<String, crate::session::ThreadSession> = HashMap::new();
    let mut pending_activation: HashMap<String, Option<Arc<ThreadRoot>>> = HashMap::new();
    let mut process_watches: HashMap<String, ProcessWatch> = HashMap::new();
    let mut children_watches: HashMap<String, ChildrenWatch> = HashMap::new();
    let mut uploads = crate::image_upload::UploadRegistry::new();

    let runtimes: ProjectRuntimes = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let thread_roots: ThreadRoots = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let hub: Arc<crate::broadcast::Broadcaster> = Arc::new(crate::broadcast::Broadcaster::new());

    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(64);
    let pending: crate::server::PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
    let perm_seq = Arc::new(AtomicU64::new(1));
    let permission_timeout = PERMISSION_TIMEOUT;
    // 单项目无头宿主（`serve_single_project`）只服务本进程内的 stdio / 内置调用，
    // 没有「客户端断连后重连」的概念，沿用既有语义。
    let approval_policy = crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout;

    let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
    crate::translate::set_inference_telemetry_enabled(
        crate::settings_store::load_inference_telemetry_enabled(&cfg.workdir),
    );
    crate::feature_gates::set_live_preview_enabled(crate::settings_store::load_live_stage_enabled(
        &cfg.workdir,
    ));
    crate::feature_gates::set_ces_demo_enabled(crate::settings_store::load_ces_demo_enabled(
        &cfg.workdir,
    ));
    let workspaces = Arc::new(crate::workspace_index::WorkspaceIndex::new(
        crate::workspace_index::default_path(),
    ));
    let lead_inbox = crate::lead::LeadInbox::new();
    let lead_action_inbox = crate::lead::LeadActionInbox::new();
    let lead_gate = crate::feature_gates::flag_gate(crate::feature_gates::LEAD_AGENT_FLAG);
    // 普通会话跨项目互聊：本宿主没有主循环 `peer_rx` 消费端（见 `serve_single_project_driver`
    // 只镜像了 turn 事件泵），故工具一律不注册——恒关判定是诚实取值，而不是
    // 开着一个没人收的信箱。
    let peer_inbox = crate::peer_messaging::PeerInbox::new();
    let peer_gate = crate::feature_gates::constant(false);
    // 单项目宿主没有长驻主循环，但根会话仍需要挂关闭态 controller：
    // persistent_mode 开关正常门控（关时不可开启）。
    let persistent_gate =
        crate::feature_gates::flag_gate(crate::feature_gates::PERSISTENT_MODE_FLAG);
    // 实时运行态账本：单项目宿主（看板无头驱动）起/续的卡片会话同样记录。
    // 不在此做启动自动续跑（那是 `serve()` 的职责）。
    let active_ledger = Arc::new(crate::active_session_ledger::ActiveSessionLedger::new(
        &config.instance_home,
    ));

    // 两个 `Arc` 必须绑到本地再借用:循环里要以 `Some(&arc)` 的形式反复传下去,
    // 若用 `Some(&Arc::new(..))` 临时值,它在语句结束就 drop 了。
    let live_side_parents = Arc::new(crate::side_conversation::LiveSideParents::new());
    let live_sessions = Arc::new(crate::live_sessions::LiveSessions::new());

    // 工厂按项目目录构建、被同目录多个会话共享,故与 `serve()` 一样建一次就复用。
    let catalog = yi_agent_runtime::models::CatalogWatcher::new(config.models_path.clone());
    let build_agent = crate::server::production_factory_with_binding(
        cfg.clone(),
        theme.clone(),
        catalog,
        live_settings.clone(),
    );

    // 驱动拍:3s。首个 tick 推到 3s 之后(与 `serve()` 一致),避免启动瞬间就做
    // 一轮阻塞式插件 I/O。生命周期拍:1s,首拍同样推到 1s 之后——不是「探一次
    // 无所谓」:宿主是由 TUI 在拿到 `tui-kanban.lease` 之后才拉起的,两者若在
    // 同一瞬间竞争,宿主可能先看到「没有 TUI」,立刻以 `AllTuisExited` 退出,
    // 用户看到的就是 `/kanban start` 毫无反应。推迟一拍给租约留出落地时间。
    let mut driver_ticker =
        tokio::time::interval_at(tokio::time::Instant::now() + DRIVER_TICK, DRIVER_TICK);
    let mut lifecycle_ticker =
        tokio::time::interval_at(tokio::time::Instant::now() + LIFECYCLE_TICK, LIFECYCLE_TICK);

    // 桌面端接管时进入排空:从此不再调 `driver_tick_for_projects`(不接新卡),
    // 只等活跃 turn 归零。
    let mut draining = false;
    // 「已登记 resident」与「已排空让位」都需要把项目写进 resident 表恰好一次。
    let mut resident_registered = false;

    // 由循环体内的唯一 `break` 赋值:退出原因必须在排空之后才知道(见循环后的
    // 收尾),故不能像原来那样在分支里直接 `return`。
    let exit_reason: SingleProjectExitReason;

    loop {
        tokio::select! {
            _ = lifecycle_ticker.tick() => {
                // 看板是否还在:权威事实只有 `added.json` 在不在。
                let kanban_added = crate::kanban_install::is_added(&project);
                // 桌面端在线 = 有别的进程正持有 `app-server.lock` 的排他锁。
                let desktop_online = yi_agent_store::flock::is_exclusive_held(
                    &yi_agent_store::flock::app_server_lock_path(&config.instance_home),
                )
                .unwrap_or(false);
                // 是否有 TUI 还持有租约。**必须立刻 drop 探到的句柄**:TUI 持的是
                // `LOCK_SH`,本函数用 `LOCK_EX` 探测;拿到句柄说明没有 TUI,但若把它
                // 留在绑定里,本循环自己就持着 `LOCK_EX`,后续真实的 TUI 将永远拿不
                // 到租约。故这里只取值、不存句柄——`map` 里 `opt.is_none()` 之后
                // `Option<FileLock>` 即被丢弃。
                let any_tui_alive = yi_agent_store::flock::try_acquire_exclusive(
                    &yi_agent_store::flock::tui_kanban_lease_path(&config.runtime_dir),
                )
                .map(|opt| opt.is_none())
                .unwrap_or(true);
                let running = crate::session_driver::running_sessions(&threads) as usize;

                let probe = LifecycleProbe {
                    kanban_added,
                    desktop_online,
                    any_tui_alive,
                    running_sessions: running,
                    already_draining: draining,
                };

                match evaluate_lifecycle(probe) {
                    LifecycleDecision::Continue => {
                        // 桌面端在排空途中又下线了(启动失败、崩溃、用户退出):必须
                        // 解除排空,否则本宿主永远不会再调 `driver_tick_for_projects`,
                        // 看板从此静默停摆——而 TUI 还在,用户完全无从察觉。
                        // 排空是对「桌面端现在接管」的临时让步,不是一次性开关。
                        draining = false;
                    }
                    LifecycleDecision::DrainForDesktop { first_transition } => {
                        draining = true;
                        // 桌面端接管在即：立刻放弃本宿主的整机活动登记（drop 即释放
                        // flock），避免交接期桌面端与本宿主同时各计一份。
                        drop(host_activity.take());
                        if first_transition
                            && !resident_registered
                            && let Err(error) = yi_agent_store::resident::require(
                                &config.instance_home,
                                &project,
                                "superpowers-kanban",
                            )
                        {
                            tracing::warn!(
                                project = %project.display(),
                                error = %error,
                                "failed to register resident project while draining for desktop"
                            );
                        }
                        // 无论登记成功与否都记下「试过了」:失败时重试没有意义
                        // (路径/权限问题不会自愈),而一直重试会每拍刷一条日志。
                        if first_transition {
                            resident_registered = true;
                        }
                    }
                    LifecycleDecision::Exit(reason) => {
                        // 让位给桌面端时,must 保证 resident 表里有这个项目——桌面端
                        // 接管后仍要靠它认出「这个项目要常驻驱动」。
                        if reason == SingleProjectExitReason::YieldedToDesktop
                            && !resident_registered
                            && let Err(error) = yi_agent_store::resident::require(
                                &config.instance_home,
                                &project,
                                "superpowers-kanban",
                            )
                        {
                            tracing::warn!(
                                project = %project.display(),
                                error = %error,
                                "failed to register resident project before yielding to desktop"
                            );
                        }
                        // 先交锁再取消会话:锁一放,桌面端下一拍就能接手;会话取消是
                        // 本进程内的收尾,不该拖住交接。
                        driver_locks.clear();
                        // 同上:退出时立刻释放活动登记。
                        drop(host_activity.take());
                        // 取消所有仍在跑的活跃 turn。`turn/interrupt` 的语义就是
                        // 「按 turn id 投递中断信号」,这里复用同一条通道;没有活跃
                        // turn 的会话无事可做。用 `try_send` 避免在满队列上阻塞退出。
                        for session in threads.values() {
                            if let Some(turn_id) = session.active_turn_id.clone() {
                                let _ = session.interrupt_tx.try_send(turn_id);
                            }
                        }
                        exit_reason = reason;
                        break;
                    }
                }
            }
            _ = driver_ticker.tick() => {
                if !draining {
                    crate::server::driver::tick::driver_tick_for_projects(
                        std::slice::from_ref(&project),
                        &config.instance_home,
                        &mut driver_locks,
                        &mut host_activity,
                        &mut drivers,
                        &mut threads,
                        &mut pending_activation,
                        &mut process_watches,
                        &mut children_watches,
                        &mut uploads,
                        &runtimes,
                        &thread_roots,
                        &config.models_path,
                        &cfg,
                        &hub,
                        &turn_tx,
                        &pending,
                        permission_timeout,
                        approval_policy,
                        &perm_seq,
                        &theme,
                        &workspaces,
                        &build_agent,
                        live_settings.as_ref(),
                        &lead_inbox,
                        &lead_action_inbox,
                        &lead_gate,
                        Some(&live_side_parents),
                        Some(&live_sessions),
                        // 无头单项目宿主不接 `initialize` 握手：没有桌面端中继，
                        // 互聊工具本来也不注册（`peer_gate` 恒关）。
                        None,
                        &peer_inbox,
                        &peer_gate,
                        &persistent_gate,
                        Some(&active_ledger),
                    )
                    .await;
                }
            }
            // `TurnEvent` 泵：与桌面主循环同一套分发。这里只镜像两个已有事件种类
            // 的**派发**，不重新实现 `complete_session_turn_async` /
            // `deliver_prompt_to_thread`——它们各自携带完整的收尾与投递逻辑，复制
            // 一份必然漂移。
            ev = turn_rx.recv() => {
                match ev {
                    Some(TurnEvent::Finished { thread_id, turn_id }) => {
                        crate::server::transport::complete_session_turn_async(
                            &mut threads,
                            &hub,
                            &thread_id,
                            &turn_id,
                        )
                        .await;
                    }
                    Some(TurnEvent::FallbackPrompt { thread_id, text }) => {
                        // 会话可能已被拆掉:拿不到 cwd 就如实记日志,不猜一个目录去起轮。
                        let Some(cwd) = threads
                            .get(&thread_id)
                            .map(|s| PathBuf::from(&s.cwd))
                        else {
                            tracing::warn!(
                                thread_id = %thread_id,
                                "fallback prompt dropped: thread is no longer loaded"
                            );
                            continue;
                        };
                        let mut launcher = ServeLauncher {
                            threads: &mut threads,
                            pending_activation: &mut pending_activation,
                            process_watches: &mut process_watches,
                            children_watches: &mut children_watches,
                            uploads: &mut uploads,
                            runtimes: &runtimes,
                            thread_roots: &thread_roots,
                            models_path: &config.models_path,
                            live_settings: live_settings.as_ref(),
                            lead_gate: &lead_gate,
                            cfg: &cfg,
                            hub: &hub,
                            turn_tx: &turn_tx,
                            pending: &pending,
                            permission_timeout,
                            approval_policy,
                            perm_seq: &perm_seq,
                            theme: &theme,
                            workspaces: &workspaces,
                            live_side_parents: Some(&live_side_parents),
                            live_sessions: Some(&live_sessions),
                            // 同上：无头宿主没有桌面端中继。
                            peer_relay: None,
                            build_agent: &build_agent,
                            lead_inbox: &lead_inbox,
                            lead_action_inbox: &lead_action_inbox,
                            peer_inbox: &peer_inbox,
                            peer_gate: &peer_gate,
                            persistent_gate: &persistent_gate,
                            active_ledger: Some(&active_ledger),
                            // 这是「补开一轮」而非组长唤醒:目标由事件给定。
                            lead_target: None,
                            #[cfg(test)]
                            before_prompt_send: None,
                        };
                        if let Err(error) = launcher
                            .deliver_prompt_to_thread(&build_agent, &cwd, &thread_id, false, text)
                            .await
                        {
                            tracing::warn!(
                                thread_id = %thread_id,
                                error = %error,
                                "fallback prompt delivery failed"
                            );
                        }
                    }
                    None => {}
                }
            }
        }
    }

    // ---- 收尾:把在途 turn 落到盘上再走 ----
    //
    // spec §3.3 场景 2(line 124)与 §3.4(line 142)都要求「通知活跃会话取消并落盘」
    // 之后再停 daemon / 退出。`evaluate_lifecycle` 只看「现在还有几个 running」,
    // 它给出退出裁决的那一刻,最后一次 `driver_tick` 起的 turn 可能还没收完;
    // 直接返回会让 `persist_and_finish_turn` 永远等不到 `TurnEvent::Finished`,
    // 用户看到的是「卡在运行中」的会话和一份缺最后一轮的 `.jsonl`。
    //
    // 所以这里继续泵 `TurnEvent`,直到归零或超时。超时不是「再等等」:一个卡死的
    // provider 调用不该把 TUI 全关之后的无头进程永久挂住——宁可丢最后半轮,
    // 也不能留一个没人能看见的宿主进程。
    let drained = tokio::time::timeout(DRAIN_BUDGET, async {
        while crate::session_driver::running_sessions(&threads) > 0 {
            match turn_rx.recv().await {
                Some(TurnEvent::Finished { thread_id, turn_id }) => {
                    crate::server::transport::complete_session_turn_async(
                        &mut threads,
                        &hub,
                        &thread_id,
                        &turn_id,
                    )
                    .await;
                }
                // 补开一轮的请求在被放弃的收尾阶段不再有意义:回一个提示就够,
                // 起新 turn 只会让本阶段的归零判据重新变正。
                Some(TurnEvent::FallbackPrompt { thread_id, .. }) => {
                    tracing::info!(
                        thread_id = %thread_id,
                        "fallback prompt dropped: driver is shutting down"
                    );
                }
                None => break,
            }
        }
    })
    .await;

    if drained.is_err() {
        tracing::warn!(
            project = %project.display(),
            budget_secs = DRAIN_BUDGET.as_secs(),
            "gave up draining active turns before exit"
        );
    }

    exit_reason
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exits_immediately_when_uninstalled() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: false,
            desktop_online: false,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: false,
        });
        assert_eq!(
            decision,
            LifecycleDecision::Exit(SingleProjectExitReason::Uninstalled)
        );
    }

    #[test]
    fn yields_immediately_to_desktop_when_idle() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: false,
        });
        assert_eq!(
            decision,
            LifecycleDecision::Exit(SingleProjectExitReason::YieldedToDesktop)
        );
    }

    #[test]
    fn drains_for_desktop_while_sessions_running_then_yields_when_zero() {
        let first = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 1,
            already_draining: false,
        });
        assert_eq!(
            first,
            LifecycleDecision::DrainForDesktop {
                first_transition: true
            }
        );

        let second = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 1,
            already_draining: true,
        });
        assert_eq!(
            second,
            LifecycleDecision::DrainForDesktop {
                first_transition: false
            }
        );

        let finished = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: true,
        });
        assert_eq!(
            finished,
            LifecycleDecision::Exit(SingleProjectExitReason::YieldedToDesktop)
        );
    }

    #[test]
    fn exits_when_all_tuis_gone_and_desktop_offline() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: false,
            any_tui_alive: false,
            running_sessions: 1,
            already_draining: false,
        });
        assert_eq!(
            decision,
            LifecycleDecision::Exit(SingleProjectExitReason::AllTuisExited)
        );
    }

    #[test]
    fn continues_while_at_least_one_tui_alive_and_desktop_offline() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: false,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: false,
        });
        assert_eq!(decision, LifecycleDecision::Continue);
    }
}
