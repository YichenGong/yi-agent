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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::server::{
    BuiltAgent, ProcessWatch, ProjectRuntimes, ServeLauncher, ThreadRoots, TurnEvent,
};

/// 确保本宿主持有 `project` 的 `session-driver.lock`，没有就去拿。
///
/// 返回 `false` 表示本拍这个项目**不该驱动**:锁正在另一个宿主手里(桌面端,
/// 或另一个 `kanban-host`)。调用方必须跳过该项目,而不是只跳过某一个插件——
/// 「同一项目至多一个宿主问 `driver/next`」是这条锁的全部意义。
///
/// `runtime_dir` 由调用方显式给出,而不是在这里自己解析:生产侧必须用**带环境**的
/// [`yi_agent_store::scope::runtime_directory`] 以便和其它隔离进程落在同一目录,
/// 而测试侧必须能钉死到 `tempdir`,不受开发机上 `YI_AGENT_RUNTIME_DIR` 的影响。
/// 把解析留在调用方,两种需求才能同时满足且互不干扰。
///
/// 已持有的锁缓存在 `driver_locks` 里跨拍复用:每拍重新 open+flock 不但浪费,
/// 还会在两次 tick 之间留出一个锁**无人持有**的窗口,恰好让另一个宿主插进来。
///
/// 拿不到锁时**不 insert**:失败即 `false`,调用方(以及测试)才能靠
/// `contains_key` 看到「这个项目现在不归我」。插入一个假句柄会掩盖真相。
pub(crate) fn ensure_project_driver_lock(
    project: &Path,
    runtime_dir: &Path,
    driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
) -> bool {
    if driver_locks.contains_key(project) {
        return true;
    }
    let lock_path = yi_agent_store::flock::session_driver_lock_path(runtime_dir);
    match yi_agent_store::flock::try_acquire_exclusive(&lock_path) {
        Ok(Some(lock)) => {
            driver_locks.insert(project.to_path_buf(), lock);
            true
        }
        // 被别的宿主持有:正常状态,不是错误,本拍跳过即可。
        Ok(None) => false,
        Err(error) => {
            // 磁盘/权限问题不是「别人在驱动」,必须留一行日志,否则它会表现成
            // 「这个项目永远不被驱动」而没有任何线索。
            tracing::warn!(
                project = %project.display(),
                error = %error,
                "cannot acquire session-driver.lock; skipping driver tick for project"
            );
            false
        }
    }
}

/// 只保留仍在活跃列表里的项目的锁；其余条目被丢弃，`FileLock` 的 Drop 随即
/// 释放内核锁，别的宿主的下一拍就能接手。
pub(crate) fn retain_project_driver_locks(
    driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
    active_projects: &[PathBuf],
) {
    driver_locks.retain(|project, _| active_projects.iter().any(|active| active == project));
}

/// 防重入守卫：只有当上一拍的探测已经结束（`in_flight == false`）才允许开始新
/// 一拍。返回 `true` = 本拍拿到了开始资格；`false` = 上一拍仍在途，本拍应跳过。
///
/// 用 `compare_exchange` 而不是 `load + store`：虽然主循环是单 task 串行调用，
/// 但语义上「检查并置位」必须是一个原子动作，单测也会并发调用它。
pub(crate) fn try_begin_driver_tick(in_flight: &AtomicBool) -> bool {
    in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// 一拍探测结束（结果已回到主循环并执行完动作，或投递失败）：放开守卫，允许
/// 下一拍 3s tick 开始探测。
pub(crate) fn finish_driver_tick(in_flight: &AtomicBool) {
    in_flight.store(false, Ordering::Release);
}

/// 一次探测所需的**只读 owned 数据**：可整体搬进 `spawn_blocking` 线程，不含
/// 任何对主循环局部量（尤其 `&mut threads`）的借用。
///
/// `driver_locks` 也随输入搬入、随输出搬回：拿锁（flock）需要先知道项目列表，
/// 而项目列表（`resident::list`）本身是阻塞读盘，必须与探测一起放到阻塞线程。
/// 调用方在主循环的其它分支不碰这个表（只有 tick 分支使用），在途期间它是空的，
/// 结果回来时由 [`DriverPollOutcome::driver_locks`] 原样放回。
///
/// `host_activity` 同款搬入搬回：整机活动表的一行归**宿主进程**所有（而不是
/// 每个项目一份），所以它由宿主主循环持有，只在探测期间借给阻塞线程去刷新
/// `sessions_running`，结果回来时由 [`DriverPollOutcome::host_activity`] 放回。
pub(crate) struct DriverPollInput {
    /// `Some` = 只驱动这些项目（单项目无头宿主）；`None` = 扫描常驻登记表。
    projects: Option<Vec<PathBuf>>,
    resident_dir: PathBuf,
    driver_locks: HashMap<PathBuf, yi_agent_store::flock::FileLock>,
    host_activity: Option<yi_agent_store::activity::LocalActivity>,
    /// 每个 (项目, 插件) 这一拍上送的状态快照（`threads` / `results`）。
    state_snapshots: HashMap<(PathBuf, String), DriverStateSnapshot>,
    loaded_threads: Vec<crate::session_driver::LoadedThreadFacts>,
    sessions_running: u32,
}

/// 宿主进程级活动登记的 owner 序号：同一测试二进制并行跑多个宿主实例时，
/// 光靠 PID 会撞名（`LocalActivity::publish` 会以 flock Contended 拒绝），
/// 故加一个进程内单调递增序号。
static HOST_ACTIVITY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_host_activity_owner() -> String {
    let seq = HOST_ACTIVITY_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("host-{}-{seq}", std::process::id())
}

/// 按宿主粒度刷新整机活动表：一个宿主进程一行 `sessions_running`。
///
/// - `has_projects == false`：本宿主不再驱动任何项目，直接释放登记（drop
///   `LocalActivity` 即释放 `flock`），不再占活动表条目；
/// - 否则惰性创建登记并写入本宿主的会话数；失败只记日志，绝不中断轮询。
fn sync_host_activity(
    resident_dir: &Path,
    has_projects: bool,
    sessions_running: u32,
    host_activity: &mut Option<yi_agent_store::activity::LocalActivity>,
) {
    if !has_projects {
        *host_activity = None;
        return;
    }
    let activity = host_activity.get_or_insert_with(|| {
        let domain = yi_agent_store::activity::QuotaDomain::from_instance_home(resident_dir);
        yi_agent_store::activity::LocalActivity::new(domain, next_host_activity_owner())
    });
    if let Err(error) = activity.publish(sessions_running) {
        tracing::warn!(error = %error, "failed to publish host session activity");
    }
}

/// [`DriverState`] 的可搬走快照。`DriverState` 自己不可 `Clone`（它跨拍累积、
/// 只由主循环独占），但探测只需要这两个字段的只读副本。
#[derive(Clone, Default)]
struct DriverStateSnapshot {
    threads: Vec<crate::session_driver::DriverThread>,
    results: Vec<crate::session_driver::ActionResult>,
}

/// 一个 (项目, 插件) 这一拍的探测结果：查询应答（或失败原因，日志已在探测线程
/// 里按原格式打过）。主循环拿到后交给 [`apply_driver_poll_results`] 执行动作。
pub(crate) struct DriverPollResult {
    pub project: PathBuf,
    pub plugin: String,
    pub answer: Result<serde_json::Value, String>,
}

/// 一次探测的完整产出：结果列表 + 原样带回的驱动锁表 + 探测时刻的热表快照。
///
/// 快照随结果一起带回，供 [`apply_driver_poll_results`] 交给 `driver_step` 构造
/// 参数：`driver_step` 的 `params` 是喂给 `query` 闭包的，而闭包返回的是探测
/// 线程里用**同一份**快照换来的应答；把两份不同时刻的快照拼在一起只会误导读代码
/// 的人（见报告「探测期快照」一节）。
pub(crate) struct DriverPollOutcome {
    pub driver_locks: HashMap<PathBuf, yi_agent_store::flock::FileLock>,
    pub host_activity: Option<yi_agent_store::activity::LocalActivity>,
    pub results: Vec<DriverPollResult>,
    pub loaded_threads: Vec<crate::session_driver::LoadedThreadFacts>,
    pub sessions_running: u32,
}

/// 在主循环上采集探测所需的 owned 快照（纯内存，不读盘），并把驱动锁表拿走。
///
/// 热表快照与 `driven.alive` 刷新都在这里**一次性**完成：同一拍里所有插件看到
/// 同一份会话事实，不会因为采两次而给出互相矛盾的答案（与改造前每插件各采一次
/// 相比，拍内多个插件之间不再看见彼此刚拉起的会话——这是异步探测的必要取舍，
/// 见报告）。
pub(crate) fn prepare_driver_poll(
    projects: Option<&[PathBuf]>,
    resident_dir: &Path,
    driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
    host_activity: &mut Option<yi_agent_store::activity::LocalActivity>,
    drivers: &mut HashMap<(PathBuf, String), DriverState>,
    threads: &HashMap<String, ThreadSession>,
) -> DriverPollInput {
    // 刷新「宿主为该插件起过的会话是否还活着」。必须在快照之前做，否则探测线程
    // 上送的 `alive` 会是上一拍的值。
    for state in drivers.values_mut() {
        for driven in &mut state.threads {
            driven.alive = threads.contains_key(&driven.thread_id);
        }
    }
    let state_snapshots = drivers
        .iter()
        .map(|(key, state)| {
            (
                key.clone(),
                DriverStateSnapshot {
                    threads: state.threads.clone(),
                    results: state.results.clone(),
                },
            )
        })
        .collect();
    DriverPollInput {
        projects: projects.map(<[PathBuf]>::to_vec),
        resident_dir: resident_dir.to_path_buf(),
        driver_locks: std::mem::take(driver_locks),
        host_activity: host_activity.take(),
        state_snapshots,
        loaded_threads: crate::session_driver::loaded_threads_snapshot(threads),
        sessions_running: crate::session_driver::running_sessions(threads),
    }
}

/// 只读探测阶段：`resident::list`、`driver_plugins`、socket 解析与
/// `query_client::query` 全部在 `tokio::task::spawn_blocking` 里执行，不占主循环
/// 也不占 tokio worker。
///
/// 失败（包括阻塞线程 panic）返回空结果并把锁表丢弃——panic 时闭包里的锁已随
/// 栈展开释放，下一拍重新拿即可。
pub(crate) async fn poll_driver_projects(input: DriverPollInput) -> DriverPollOutcome {
    let joined = tokio::task::spawn_blocking(move || {
        let DriverPollInput {
            projects,
            resident_dir,
            mut driver_locks,
            mut host_activity,
            state_snapshots,
            loaded_threads,
            sessions_running,
        } = input;
        let results = poll_driver_projects_blocking(
            projects.as_deref(),
            &resident_dir,
            &mut driver_locks,
            &state_snapshots,
            &loaded_threads,
            sessions_running,
            &mut host_activity,
        );
        DriverPollOutcome {
            driver_locks,
            host_activity,
            results,
            loaded_threads,
            sessions_running,
        }
    })
    .await;
    match joined {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!("[app-server] driver tick: probe task failed: {error}");
            DriverPollOutcome {
                driver_locks: HashMap::new(),
                host_activity: None,
                results: Vec::new(),
                loaded_threads: Vec::new(),
                sessions_running: 0,
            }
        }
    }
}

fn poll_driver_projects_blocking(
    projects_override: Option<&[PathBuf]>,
    resident_dir: &Path,
    driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
    state_snapshots: &HashMap<(PathBuf, String), DriverStateSnapshot>,
    loaded_threads: &[crate::session_driver::LoadedThreadFacts],
    sessions_running: u32,
    host_activity: &mut Option<yi_agent_store::activity::LocalActivity>,
) -> Vec<DriverPollResult> {
    let resident_projects;
    let projects: &[PathBuf] = match projects_override {
        Some(given) => given,
        None => {
            resident_projects = yi_agent_store::resident::list(resident_dir);
            &resident_projects
        }
    };
    // 整机活动表按宿主粒度发布：先于任何项目轮询刷新本宿主那一行，这样即使
    // 这一拍一个项目都问不通，其它宿主/看板也能看到本宿主还活着及其会话数。
    sync_host_activity(
        resident_dir,
        !projects.is_empty(),
        sessions_running,
        host_activity,
    );
    retain_project_driver_locks(driver_locks, projects);
    let idle_snapshot: HashMap<String, bool> = loaded_threads
        .iter()
        .map(|fact| (fact.thread_id.clone(), fact.idle))
        .collect();
    let mut results = Vec::new();
    for project in projects {
        let runtime_dir = yi_agent_store::scope::runtime_directory(project);
        if !ensure_project_driver_lock(project, &runtime_dir, driver_locks) {
            continue;
        }
        // 「没人可问」必须与「问了、失败了」在日志里分得开：项目已在常驻登记表里,
        // 却拿不出任何声明 `session_driver` 的插件（清单目录缺失，或里面每份清单都
        // 损坏被 `load_manifests` 丢掉）。若只在这里静默 `continue`,一个健康的 daemon
        // 就会永远不被问起而无一行日志——那正是「注册过了却什么都没发生」的现场。
        let plugins = crate::session_driver::driver_plugins(project);
        if plugins.is_empty() {
            eprintln!(
                "[app-server] driver tick: {} is registered as resident but has no \
                 session_driver plugin, so nothing was asked",
                project.display()
            );
        }
        for plugin in plugins {
            let snapshot = state_snapshots
                .get(&(project.clone(), plugin.clone()))
                .cloned()
                .unwrap_or_default();
            let idle = |thread_id: &str| idle_snapshot.get(thread_id).copied().unwrap_or(false);
            let params = driver_next_params(
                &snapshot.threads,
                &snapshot.results,
                &idle,
                sessions_running,
                loaded_threads,
            );
            // 三种失败在这里各说各的，绝不含糊成「无事可做」：
            //   1. 清单没有可用 socket（路径解析失败/超长）→ 说出为什么；
            //   2. 连不上/超时 → 带 socket 路径与原错误；
            //   3. 连上了但回 `plugin.error` 或形状不对 → 原样转达。
            //
            // 失败返回 `Err`，主循环上的 `driver_step` 会把它压成本拍不推进、
            // `results` 保留重发——这正是要的：查询失败不能让宿主误以为
            // "插件说没事"。
            let answer = match query_socket_for_plugin(project, &plugin) {
                None => {
                    let message = format!(
                        "{plugin} declares session_driver but no usable query socket, \
                         so it cannot be asked"
                    );
                    eprintln!(
                        "[app-server] driver tick: cannot ask {} for {}: {}",
                        plugin,
                        project.display(),
                        message
                    );
                    Err(message)
                }
                Some(socket) => match yi_agent_supervisors::query_client::query(
                    &socket,
                    "driver/next",
                    &params,
                    yi_agent_supervisors::query_client::DEFAULT_TIMEOUT,
                ) {
                    Ok(answer) => Ok(answer),
                    Err(error) => {
                        let message = error.to_string();
                        eprintln!(
                            "[app-server] driver tick: cannot ask {} for {}: {}",
                            plugin,
                            project.display(),
                            message
                        );
                        Err(message)
                    }
                },
            };
            results.push(DriverPollResult {
                project: project.clone(),
                plugin,
                answer,
            });
        }
    }
    results
}

/// 解析某插件声明的查询 socket（清单缺失 / 无 socket / 路径超长时返回 `None`）。
fn query_socket_for_plugin(project: &Path, plugin: &str) -> Option<PathBuf> {
    yi_agent_supervisors::manifest::load_manifests(
        &yi_agent_supervisors::supervisor::Layout::for_workdir(project).manifests_dir(),
    )
    .into_iter()
    .find(|manifest| manifest.name == plugin)
    .and_then(|manifest| {
        let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(project);
        let state_dir = layout.state_dir(&manifest.name);
        manifest
            .query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
            .and_then(|resolved| resolved.ok())
    })
}

/// 构造 `driver/next` 请求体。字段与 [`crate::session_driver::driver_step`] 构造
/// 的逐字一致（探测线程发出去的就是它）。
fn driver_next_params(
    threads: &[crate::session_driver::DriverThread],
    results: &[crate::session_driver::ActionResult],
    idle: &(dyn Fn(&str) -> bool + Sync),
    sessions_running: u32,
    loaded_threads: &[crate::session_driver::LoadedThreadFacts],
) -> serde_json::Value {
    let results_payload = serde_json::Value::Array(
        results
            .iter()
            .map(|result| {
                serde_json::json!({
                    "action_id": result.action_id,
                    "ok": result.ok,
                    "thread_id": result.thread_id,
                    "error": result.error,
                    "error_code": result.error_code,
                })
            })
            .collect(),
    );
    serde_json::json!({
        "threads": crate::session_driver::threads_payload(threads, idle),
        "loaded_threads": crate::session_driver::loaded_threads_payload(loaded_threads),
        "results": results_payload,
        "sessions": { "running": sessions_running },
        "capabilities": { "actions": crate::session_driver::SUPPORTED_ACTIONS },
    })
}

/// 通用会话驱动的一轮:对每个「需要常驻 daemon」的项目、每个声明了
/// `session_driver` 的插件,拉一拍(`driver_step`)。
///
/// 探测阶段（[`poll_driver_projects`]）在 `spawn_blocking` 里完成；本函数是
/// 同步（inline）版本，供需要「一拍跑完再继续」的调用方使用。`serve()` 主循环
/// 不走这里，而是把探测拆到后台任务、用 mpsc 回传结果后再调
/// [`apply_driver_poll_results`]（见 `transport/mod.rs`）。
///
/// 发现来源全是**通用**事实:项目来自 `yi_agent_store::resident::list`(哪些项目
/// 需要常驻 daemon),插件来自 `driver_plugins`(清单里 `session_driver: true`)。
/// 宿主不认识看板、卡片或合并——它只转发 `driver/next` 并执行插件给出的通用动作。
///
/// 两处失败**只记日志**,绝不中断本拍、也不影响 RPC:项目在常驻登记表里却没有任何
/// 驱动插件(宿主这一拍**根本没问**),以及某个插件这一拍问不通(问了但没打通)。
/// 二者必须分得开,否则「我没人可问」在日志里与「我问了、它失败了」一模一样。
/// 与主循环其它失败点同款:一个插件不可用不得影响其它插件。
// 保留 inline 版供 `server.rs` 的 `pub(crate) use driver::driver_tick` 链路不断；
// 生产主循环（`serve()`）改走「后台探测 + mpsc 回传」（见 `transport/mod.rs`），
// 故本项当前无调用方。
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub(crate) async fn driver_tick<F>(
    resident_dir: &Path,
    driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
    drivers: &mut HashMap<(PathBuf, String), DriverState>,
    threads: &mut HashMap<String, ThreadSession>,
    pending_activation: &mut HashMap<String, Option<Arc<ThreadRoot>>>,
    process_watches: &mut HashMap<String, ProcessWatch>,
    children_watches: &mut HashMap<String, crate::server::ChildrenWatch>,
    uploads: &mut crate::image_upload::UploadRegistry,
    runtimes: &ProjectRuntimes,
    thread_roots: &ThreadRoots,
    models_path: &Path,
    cfg: &RuntimeConfig,
    hub: &Arc<crate::broadcast::Broadcaster>,
    turn_tx: &mpsc::Sender<TurnEvent>,
    pending: &crate::server::PendingApprovals,
    permission_timeout: Duration,
    approval_policy: crate::server::ApprovalDisconnectPolicy,
    perm_seq: &Arc<AtomicU64>,
    theme: &crate::theme_tool::ThemeHandle,
    workspaces: &Arc<WorkspaceIndex>,
    build_agent: &F,
    // 进程级运行期设置绑定:被驱动会话所在项目的内嵌 daemon 也跟随保存。
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    lead_inbox: &crate::lead::LeadInbox,
    // 组长动作信箱:转交给被驱动会话的装配,使其(若恰为组长)也拿到编排工具。
    lead_action_inbox: &crate::lead::LeadActionInbox,
    // 组长开关的判定函数：被驱动的会话与手工会话必须是同一个判定，否则「关掉
    // 开关」只对用户手工开的会话生效，而看板/驱动会话仍会注册组长工具。
    lead_gate: &crate::feature_gates::FeatureGate,
    // 本进程正在驱动的父会话表（旁问来源）。驱动器起的会话同样是父会话，
    // 必须能被 `/side` 看到；`None` = 宿主无旁问能力。
    live_side_parents: Option<&Arc<crate::side_conversation::LiveSideParents>>,
    live_sessions: Option<&Arc<crate::live_sessions::LiveSessions>>,
    // 桌面端中继：转发给被驱动会话的装配（互聊工具发反向请求用，spec §4.2）。
    peer_relay: Option<&Arc<crate::peer_messaging::PeerRelayClient>>,
    // 普通会话互聊的信箱与开关：转交给被驱动会话的装配（与 `lead_gate` 同口径，
    // 每请求现读；单项目宿主传恒关判定）。
    peer_inbox: &crate::peer_messaging::PeerInbox,
    peer_gate: &crate::feature_gates::FeatureGate,
    // 主会话持久模式总开关：交给被驱动会话的装配（每请求现读）。
    persistent_gate: &crate::feature_gates::FeatureGate,
    // 实时运行态账本：转发给被驱动会话的 launcher。
    active_ledger: Option<&Arc<crate::active_session_ledger::ActiveSessionLedger>>,
) where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &crate::server::SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    let mut host_activity = None;
    let input = prepare_driver_poll(
        None,
        resident_dir,
        driver_locks,
        &mut host_activity,
        drivers,
        threads,
    );
    let outcome = poll_driver_projects(input).await;
    *driver_locks = outcome.driver_locks;
    // 本函数无调用方（见上方注释）；活动登记随局部 `host_activity` 在返回时 Drop。
    let _ = outcome.host_activity;
    apply_driver_poll_results(
        outcome.results,
        &outcome.loaded_threads,
        outcome.sessions_running,
        drivers,
        threads,
        pending_activation,
        process_watches,
        children_watches,
        uploads,
        runtimes,
        thread_roots,
        models_path,
        cfg,
        hub,
        turn_tx,
        pending,
        permission_timeout,
        approval_policy,
        perm_seq,
        theme,
        workspaces,
        build_agent,
        live_settings,
        lead_inbox,
        lead_action_inbox,
        lead_gate,
        live_side_parents,
        live_sessions,
        peer_relay,
        peer_inbox,
        peer_gate,
        persistent_gate,
        active_ledger,
    )
    .await;
}

/// [`driver_tick`] 的本体:对**给定**的项目列表各拉一拍。
///
/// 抽出来是为了让单项目无头宿主(见 `single_project.rs`)也能复用同一条驱动路径,
/// 而不必伪造一份 `resident-daemons.json` 再让 `driver_tick` 去扫描全机。
///
/// 每个项目在干活前必须先拿到它的 `session-driver.lock`(见
/// [`ensure_project_driver_lock`]):同一项目在同一时刻至多一个宿主调用
/// `driver/next`,否则两个宿主会抢同一张卡、起两个会话。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn driver_tick_for_projects<F>(
    projects: &[PathBuf],
    instance_home: &Path,
    driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
    host_activity: &mut Option<yi_agent_store::activity::LocalActivity>,
    drivers: &mut HashMap<(PathBuf, String), DriverState>,
    threads: &mut HashMap<String, ThreadSession>,
    pending_activation: &mut HashMap<String, Option<Arc<ThreadRoot>>>,
    process_watches: &mut HashMap<String, ProcessWatch>,
    children_watches: &mut HashMap<String, crate::server::ChildrenWatch>,
    uploads: &mut crate::image_upload::UploadRegistry,
    runtimes: &ProjectRuntimes,
    thread_roots: &ThreadRoots,
    models_path: &Path,
    cfg: &RuntimeConfig,
    hub: &Arc<crate::broadcast::Broadcaster>,
    turn_tx: &mpsc::Sender<TurnEvent>,
    pending: &crate::server::PendingApprovals,
    permission_timeout: Duration,
    approval_policy: crate::server::ApprovalDisconnectPolicy,
    perm_seq: &Arc<AtomicU64>,
    theme: &crate::theme_tool::ThemeHandle,
    workspaces: &Arc<WorkspaceIndex>,
    build_agent: &F,
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    lead_inbox: &crate::lead::LeadInbox,
    lead_action_inbox: &crate::lead::LeadActionInbox,
    lead_gate: &crate::feature_gates::FeatureGate,
    live_side_parents: Option<&Arc<crate::side_conversation::LiveSideParents>>,
    live_sessions: Option<&Arc<crate::live_sessions::LiveSessions>>,
    // 桌面端中继：转发给被驱动会话的装配（互聊工具发反向请求用，spec §4.2）。
    peer_relay: Option<&Arc<crate::peer_messaging::PeerRelayClient>>,
    // 普通会话互聊的信箱与开关：转交给被驱动会话的装配（与 `lead_gate` 同口径，
    // 每请求现读；单项目宿主传恒关判定）。
    peer_inbox: &crate::peer_messaging::PeerInbox,
    peer_gate: &crate::feature_gates::FeatureGate,
    // 主会话持久模式总开关：交给被驱动会话的装配（每请求现读）。
    persistent_gate: &crate::feature_gates::FeatureGate,
    // 实时运行态账本：转发给被驱动会话的 launcher。
    active_ledger: Option<&Arc<crate::active_session_ledger::ActiveSessionLedger>>,
) where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &crate::server::SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    // `projects` 已给出时 `instance_home` 只用于定位整机活动表（宿主一行）。
    let input = prepare_driver_poll(
        Some(projects),
        instance_home,
        driver_locks,
        host_activity,
        drivers,
        threads,
    );
    let outcome = poll_driver_projects(input).await;
    *driver_locks = outcome.driver_locks;
    *host_activity = outcome.host_activity;
    apply_driver_poll_results(
        outcome.results,
        &outcome.loaded_threads,
        outcome.sessions_running,
        drivers,
        threads,
        pending_activation,
        process_watches,
        children_watches,
        uploads,
        runtimes,
        thread_roots,
        models_path,
        cfg,
        hub,
        turn_tx,
        pending,
        permission_timeout,
        approval_policy,
        perm_seq,
        theme,
        workspaces,
        build_agent,
        live_settings,
        lead_inbox,
        lead_action_inbox,
        lead_gate,
        live_side_parents,
        live_sessions,
        peer_relay,
        peer_inbox,
        peer_gate,
        persistent_gate,
        active_ledger,
    )
    .await;
}

/// 主循环侧：把 [`poll_driver_projects`] 拿回的查询应答交给 `driver_step`，
/// 在那里执行 `ServeLauncher` 动作并落盘状态。
///
/// 行为与改造前内联版本逐字等价：`driver_step` 只负责「用查询结果决定动作并执行」
/// 与「results 清空时机」的原有语义（`query` 闭包直接返回预计算好的应答；查询
/// 失败则 `driver_step` 早退、`results` 保留重发）。查询失败的日志已在探测线程
/// 里按原格式打过，这里不再重复。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_driver_poll_results<F>(
    results: Vec<DriverPollResult>,
    loaded_threads: &[crate::session_driver::LoadedThreadFacts],
    sessions_running: u32,
    drivers: &mut HashMap<(PathBuf, String), DriverState>,
    threads: &mut HashMap<String, ThreadSession>,
    pending_activation: &mut HashMap<String, Option<Arc<ThreadRoot>>>,
    process_watches: &mut HashMap<String, ProcessWatch>,
    children_watches: &mut HashMap<String, crate::server::ChildrenWatch>,
    uploads: &mut crate::image_upload::UploadRegistry,
    runtimes: &ProjectRuntimes,
    thread_roots: &ThreadRoots,
    models_path: &Path,
    cfg: &RuntimeConfig,
    hub: &Arc<crate::broadcast::Broadcaster>,
    turn_tx: &mpsc::Sender<TurnEvent>,
    pending: &crate::server::PendingApprovals,
    permission_timeout: Duration,
    approval_policy: crate::server::ApprovalDisconnectPolicy,
    perm_seq: &Arc<AtomicU64>,
    theme: &crate::theme_tool::ThemeHandle,
    workspaces: &Arc<WorkspaceIndex>,
    build_agent: &F,
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    lead_inbox: &crate::lead::LeadInbox,
    lead_action_inbox: &crate::lead::LeadActionInbox,
    lead_gate: &crate::feature_gates::FeatureGate,
    live_side_parents: Option<&Arc<crate::side_conversation::LiveSideParents>>,
    live_sessions: Option<&Arc<crate::live_sessions::LiveSessions>>,
    // 桌面端中继：转发给被驱动会话的装配（互聊工具发反向请求用，spec §4.2）。
    peer_relay: Option<&Arc<crate::peer_messaging::PeerRelayClient>>,
    peer_inbox: &crate::peer_messaging::PeerInbox,
    peer_gate: &crate::feature_gates::FeatureGate,
    persistent_gate: &crate::feature_gates::FeatureGate,
    // 实时运行态账本：转发给被驱动会话的 launcher。
    active_ledger: Option<&Arc<crate::active_session_ledger::ActiveSessionLedger>>,
) where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &crate::server::SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    for DriverPollResult {
        project,
        plugin,
        answer,
    } in results
    {
        // 探测线程已用同一份 `loaded_threads` 快照问过插件；这里把同一份快照
        // 交回 `driver_step` 构造 `params`，保证「上送的内容」与「拿回的应答」
        // 出自同一时刻（旧内联版每插件各采一次，异步化后一拍共享一份，见报告）。
        let idle_snapshot: HashMap<String, bool> = loaded_threads
            .iter()
            .map(|fact| (fact.thread_id.clone(), fact.idle))
            .collect();
        let idle = move |thread_id: &str| idle_snapshot.get(thread_id).copied().unwrap_or(false);
        // 该 (项目, 插件) 的驱动记账跨 tick 存活:`results` 要在下一拍回报,
        // `threads` 要让插件看见自己起过的会话。
        let state = drivers
            .entry((project.clone(), plugin.clone()))
            .or_default();
        // 活着与否只能由宿主回答:`threads` 表的成员即活会话。每拍刷新一次,
        // 插件据此持有/释放并发名额、判 stale。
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
            models_path,
            live_settings,
            lead_gate,
            cfg,
            hub,
            turn_tx,
            pending,
            permission_timeout,
            approval_policy,
            perm_seq,
            theme,
            workspaces,
            live_side_parents,
            live_sessions,
            peer_relay,
            build_agent,
            lead_inbox,
            lead_action_inbox,
            peer_inbox,
            peer_gate,
            persistent_gate,
            active_ledger,
            // 驱动器从不对组长投递:`LeadTarget` 的解析会**落盘**一个组长
            // meta(见 `resolve_lead_target`),而驱动器每 3s 就要为每个
            // (项目, 插件) 构造一次 launcher——在这里解析会让每次 tick 都
            // 替所有项目写一遍 meta,并把「谁拉起组长」变成驱动器。`None`
            // 是诚实取值:该 launcher 只负责起被驱动的会话。
            lead_target: None,
            #[cfg(test)]
            before_prompt_send: None,
        };
        let log_project = project.clone();
        let log_plugin = plugin.clone();
        let last_answer: StdMutex<Option<serde_json::Value>> = StdMutex::new(None);
        // 查询已在探测线程里完成：这里把预计算好的应答原样交给 `driver_step`。
        // 成功的应答同时记进 `last_answer`，供下方「应答形状解析不了」的日志判别。
        let query = |_params: &serde_json::Value| match &answer {
            Ok(value) => {
                *last_answer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(value.clone());
                Ok(value.clone())
            }
            Err(message) => Err(message.clone()),
        };
        let outcome = crate::session_driver::driver_step(
            &query,
            &mut state.threads,
            &mut state.results,
            &mut launcher,
            &plugin,
            &idle,
            sessions_running,
            loaded_threads,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_lock_skips_project_held_by_another_host_and_takes_over_after_release() {
        let project = tempfile::tempdir().unwrap();
        // 钉死到临时目录:生产侧解析器读 `YI_AGENT_RUNTIME_DIR`,若测试也走它,
        // 在隔离环境里这条用例可能锁到开发机上真实 daemon 的锁文件。锁的**选择**
        // 由调用方负责,这条测试只验证锁的**行为**。
        let runtime_dir = project.path().join("runtime");
        let lock_path = yi_agent_store::flock::session_driver_lock_path(&runtime_dir);

        let external = yi_agent_store::flock::try_acquire_exclusive(&lock_path)
            .unwrap()
            .expect("external host holds lock");

        let mut locks = HashMap::new();
        assert!(
            !ensure_project_driver_lock(project.path(), &runtime_dir, &mut locks),
            "must skip while external host holds session-driver.lock"
        );
        assert!(!locks.contains_key(project.path()));

        drop(external);
        assert!(
            ensure_project_driver_lock(project.path(), &runtime_dir, &mut locks),
            "must take over immediately after external host releases lock"
        );
        assert!(locks.contains_key(project.path()));

        retain_project_driver_locks(&mut locks, &[]);
        assert!(
            yi_agent_store::flock::try_acquire_exclusive(&lock_path)
                .unwrap()
                .is_some(),
            "retaining empty project list must release cached lock"
        );
    }

    /// 等整机活动表收敛到 `expected` 总数（有界 5s）。
    ///
    /// `flock` 释放与探测之间没有同步保证（见 `yi_agent_store::activity` 的单测
    /// 注释），故断言有界收敛而非一拍即等。
    fn wait_until_total(domain: &yi_agent_store::activity::QuotaDomain, expected: u32) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let total = yi_agent_store::activity::observe_machine(domain)
                .unwrap()
                .total();
            if total == expected {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "machine activity never converged to {expected} sessions; last saw {total}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn host_publishes_single_activity_row_regardless_of_project_count() {
        let resident_dir = tempfile::tempdir().unwrap();
        let proj_a = tempfile::tempdir_in(resident_dir.path()).unwrap();
        let proj_b = tempfile::tempdir_in(resident_dir.path()).unwrap();
        for project in [proj_a.path(), proj_b.path()] {
            yi_agent_store::resident::require(resident_dir.path(), project, "test").unwrap();
        }

        let domain = yi_agent_store::activity::QuotaDomain::from_instance_home(resident_dir.path());
        let mut driver_locks = HashMap::new();
        let state_snapshots = HashMap::new();
        let loaded_threads: Vec<crate::session_driver::LoadedThreadFacts> = Vec::new();
        let mut host_activity = None;

        let _ = poll_driver_projects_blocking(
            None,
            resident_dir.path(),
            &mut driver_locks,
            &state_snapshots,
            &loaded_threads,
            3,
            &mut host_activity,
        );
        let observed = yi_agent_store::activity::observe_machine(&domain).unwrap();
        assert_eq!(
            observed.total(),
            3,
            "host must publish its own session count: {observed:?}"
        );
        assert_eq!(
            observed.per_owner.len(),
            1,
            "one host driving two projects must publish exactly one activity row: {observed:?}"
        );
        assert!(
            host_activity.is_some(),
            "host must retain its activity claim across ticks"
        );

        let _ = poll_driver_projects_blocking(
            None,
            resident_dir.path(),
            &mut driver_locks,
            &state_snapshots,
            &loaded_threads,
            4,
            &mut host_activity,
        );
        let observed = yi_agent_store::activity::observe_machine(&domain).unwrap();
        assert_eq!(
            observed.total(),
            4,
            "re-publish must update the same host row: {observed:?}"
        );
        assert_eq!(
            observed.per_owner.len(),
            1,
            "re-publish must not create a second row: {observed:?}"
        );

        drop(host_activity);
        wait_until_total(&domain, 0);
    }

    #[test]
    fn host_releases_activity_when_no_resident_projects_remain() {
        let resident_dir = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir_in(resident_dir.path()).unwrap();
        yi_agent_store::resident::require(resident_dir.path(), proj.path(), "test").unwrap();

        let domain = yi_agent_store::activity::QuotaDomain::from_instance_home(resident_dir.path());
        let mut driver_locks = HashMap::new();
        let state_snapshots = HashMap::new();
        let loaded_threads: Vec<crate::session_driver::LoadedThreadFacts> = Vec::new();
        let mut host_activity = None;

        let _ = poll_driver_projects_blocking(
            None,
            resident_dir.path(),
            &mut driver_locks,
            &state_snapshots,
            &loaded_threads,
            2,
            &mut host_activity,
        );
        assert_eq!(
            yi_agent_store::activity::observe_machine(&domain)
                .unwrap()
                .total(),
            2
        );
        assert!(host_activity.is_some());

        let no_projects: &[PathBuf] = &[];
        let _ = poll_driver_projects_blocking(
            Some(no_projects),
            resident_dir.path(),
            &mut driver_locks,
            &state_snapshots,
            &loaded_threads,
            2,
            &mut host_activity,
        );
        assert!(
            host_activity.is_none(),
            "no projects left must drop the host activity claim"
        );
        wait_until_total(&domain, 0);
    }

    #[test]
    fn driver_tick_guard_skips_an_overlapping_tick_until_the_in_flight_probe_finishes() {
        let in_flight = AtomicBool::new(false);
        assert!(
            try_begin_driver_tick(&in_flight),
            "a fresh guard must admit the first tick"
        );
        assert!(
            !try_begin_driver_tick(&in_flight),
            "an overlapping tick while the previous probe is in flight must be skipped"
        );
        finish_driver_tick(&in_flight);
        assert!(
            try_begin_driver_tick(&in_flight),
            "once the in-flight probe finishes the next tick must be admitted"
        );
        finish_driver_tick(&in_flight);
    }
}
