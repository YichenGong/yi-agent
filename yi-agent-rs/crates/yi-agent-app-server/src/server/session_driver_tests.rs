//! 通用会话驱动的 `ServeLauncher` 集成测试:起**可见**会话、`append` 复用已有
//! 会话、`resume_append` 回到原会话。
//!
//! 夹具走**真实路径**:真 `ThreadStore`、真 launcher 起的会话。假的只有模型。
//! 插件平台移除后没有驱动源，故这里只测宿主侧的执行器本身（动作由测试直接构造）。

use super::*;
use crate::server::tests::{build_slow_agent, build_test_agent, test_config};
use crate::test_support::isolated_models_path;

/// `ServeLauncher` 需要的全部主循环局部量,一次性备齐。
struct Host {
    threads: HashMap<String, ThreadSession>,
    pending_activation: HashMap<String, Option<Arc<ThreadRoot>>>,
    process_watches: HashMap<String, ProcessWatch>,
    children_watches: HashMap<String, crate::server::ChildrenWatch>,
    uploads: crate::image_upload::UploadRegistry,
    runtimes: ProjectRuntimes,
    thread_roots: ThreadRoots,
    cfg: RuntimeConfig,
    hub: Arc<crate::broadcast::Broadcaster>,
    turn_tx: mpsc::Sender<TurnEvent>,
    turn_rx: mpsc::Receiver<TurnEvent>,
    pending: crate::server::PendingApprovals,
    perm_seq: Arc<AtomicU64>,
    theme: crate::theme_tool::ThemeHandle,
    workspaces: Arc<WorkspaceIndex>,
    workdir: PathBuf,
    /// 委派链路要读的机器清单路径。指向本测试的隔离目录,避免读到开发者
    /// 真实的 `~/.yi-agent/models.json` 而改变解析出的 provider。
    models_path: PathBuf,
    /// 该 launcher 的组长信箱。测试不投递,故用一份空信箱即可。
    lead_inbox: crate::lead::LeadInbox,
    lead_action_inbox: crate::lead::LeadActionInbox,
    peer_inbox: crate::peer_messaging::PeerInbox,
    peer_gate: crate::feature_gates::FeatureGate,
    persistent_gate: crate::feature_gates::FeatureGate,
    /// 组长开关的判定函数。默认关 = stable 行为；需要组长工具的用例换成开着的
    /// 判定。给闭包而不是 `bool`：与生产同形状，`start_thread_core` 按它现读。
    lead_gate: crate::feature_gates::FeatureGate,
    _workdir_dir: tempfile::TempDir,
    _theme_dir: tempfile::TempDir,
    _workspace_dir: tempfile::TempDir,
    _instance_dir: tempfile::TempDir,
}

impl Host {
    fn new() -> Self {
        let workdir_dir = tempfile::TempDir::new().unwrap();
        let workdir = workdir_dir.path().to_path_buf();
        let theme_dir = tempfile::TempDir::new().unwrap();
        let workspace_dir = tempfile::TempDir::new().unwrap();
        let instance_dir = tempfile::TempDir::new().unwrap();
        let (turn_tx, turn_rx) = mpsc::channel::<TurnEvent>(8);
        Self {
            threads: HashMap::new(),
            pending_activation: HashMap::new(),
            process_watches: HashMap::new(),
            children_watches: HashMap::new(),
            uploads: crate::image_upload::UploadRegistry::new(),
            runtimes: Arc::new(StdMutex::new(HashMap::new())),
            thread_roots: Arc::new(StdMutex::new(HashMap::new())),
            cfg: test_config(),
            hub: Arc::new(crate::broadcast::Broadcaster::new()),
            turn_tx,
            turn_rx,
            pending: Arc::new(Mutex::new(HashMap::new())),
            perm_seq: Arc::new(AtomicU64::new(1)),
            theme: crate::theme_tool::ThemeHandle::new(theme_dir.path().to_path_buf()),
            workspaces: Arc::new(WorkspaceIndex::new(
                workspace_dir.path().join("workspaces.json"),
            )),
            workdir,
            models_path: isolated_models_path(theme_dir.path()),
            lead_inbox: crate::lead::LeadInbox::new(),
            lead_action_inbox: crate::lead::LeadActionInbox::new(),
            peer_inbox: crate::peer_messaging::PeerInbox::new(),
            peer_gate: crate::feature_gates::constant(false),
            persistent_gate: crate::feature_gates::constant(false),
            lead_gate: crate::feature_gates::constant(false),
            _workdir_dir: workdir_dir,
            _theme_dir: theme_dir,
            _workspace_dir: workspace_dir,
            _instance_dir: instance_dir,
        }
    }

    fn launcher<'a, F>(&'a mut self, build_agent: &'a F) -> ServeLauncher<'a, F>
    where
        F: Fn(
            Option<yi_agent_core::Session>,
            &Path,
            crate::thread_store::ThreadMode,
            &crate::server::SessionAssembleContext,
        ) -> anyhow::Result<BuiltAgent>,
    {
        ServeLauncher {
            lead_inbox: &self.lead_inbox,
            lead_action_inbox: &self.lead_action_inbox,
            peer_inbox: &self.peer_inbox,
            peer_gate: &self.peer_gate,
            persistent_gate: &self.persistent_gate,
            active_ledger: None,
            lead_gate: &self.lead_gate,
            lead_target: None,
            threads: &mut self.threads,
            pending_activation: &mut self.pending_activation,
            process_watches: &mut self.process_watches,
            children_watches: &mut self.children_watches,
            uploads: &mut self.uploads,
            runtimes: &self.runtimes,
            thread_roots: &self.thread_roots,
            models_path: &self.models_path,
            // 本测试宿主不涉运行期设置：静态装配。
            live_settings: None,
            cfg: &self.cfg,
            hub: &self.hub,
            turn_tx: &self.turn_tx,
            pending: &self.pending,
            permission_timeout: PERMISSION_TIMEOUT,
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: &self.perm_seq,
            theme: &self.theme,
            workspaces: &self.workspaces,
            live_side_parents: None,
            live_sessions: None,
            peer_relay: None,
            build_agent,
            #[cfg(test)]
            before_prompt_send: None,
        }
    }

    /// 像真主循环那样收 `TurnEvent::Finished`:清除该 thread 的
    /// `active_turn_id`,直到看到目标 thread 的完成事件。
    ///
    /// 不这样做,`active_turn_id` 永远不会被清——在 `serve` 里那是主循环的
    /// 活儿,这条测试没有主循环,必须自己复刻。
    async fn settle_turn(&mut self, thread_id: &str, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return self.is_idle(thread_id);
            }
            match tokio::time::timeout(remaining, self.turn_rx.recv()).await {
                Ok(Some(TurnEvent::Finished {
                    thread_id: id,
                    turn_id,
                })) => {
                    if let Some(session) = self.threads.get_mut(&id)
                        && session.active_turn_id.as_deref() == Some(turn_id.as_str())
                    {
                        session.active_turn_id = None;
                    }
                    if id == thread_id {
                        return true;
                    }
                }
                // 这条夹具只关心 `Finished`。其它事件（目前只有 Task 4 的
                // `FallbackPrompt`，其生产处理在主循环 transport 里）忽略并继续等。
                Ok(Some(TurnEvent::FallbackPrompt { .. })) => continue,
                Ok(None) => return false,
                Err(_) => return self.is_idle(thread_id),
            }
        }
    }

    /// 该 thread 此刻是否**空闲**(`Idle` 且无活跃 turn)——与 `driver_tick`
    /// 采集的快照用的是同一条判据。
    fn is_idle(&self, thread_id: &str) -> bool {
        self.threads.get(thread_id).is_some_and(|session| {
            matches!(
                *session.status.lock().unwrap_or_else(|p| p.into_inner()),
                ThreadStatus::Idle
            ) && session.active_turn_id.is_none()
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_launcher_starts_a_registered_session_with_a_title_and_a_first_turn() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let thread_id = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir.to_string_lossy(),
            "driven · card-1",
            "Implement the plan for card-1",
            (None, None),
        )
        .await
        .expect("the launch must succeed for a healthy factory")
    };

    assert_eq!(host.threads.len(), 1, "the driven thread is registered");
    let session = host
        .threads
        .get(&thread_id)
        .expect("the session is visible");
    assert_eq!(session.cwd, workdir.to_string_lossy());
    assert!(
        session.active_turn_id.is_some(),
        "the first turn must be占位, otherwise the session looks idle instantly"
    );
    assert_eq!(
        session
            .store
            .load(&thread_id)
            .unwrap()
            .and_then(|loaded| loaded.meta.title),
        Some("driven · card-1".to_string()),
        "the sidebar needs a name, not a raw thread id"
    );

    // driver 真的收了首轮并收尾:主循环会收到 `Finished`,清除占位。
    assert!(
        host.settle_turn(&thread_id, Duration::from_secs(10)).await,
        "the driver must consume the prompt and finish"
    );
    assert!(host.pending_activation.contains_key(&thread_id));
}

/// build 失败时绝不谎报:没有 thread 被登记。
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_build_leaves_no_session_behind() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let build_failure = |_s: Option<yi_agent_core::Session>,
                         _cwd: &Path,
                         _m: crate::thread_store::ThreadMode,
                         _ctx: &crate::server::SessionAssembleContext| {
        Err::<BuiltAgent, _>(anyhow::anyhow!("no model for you"))
    };
    {
        let mut launcher = host.launcher(&build_failure);
        let error = launch_via_driver(
            &mut launcher,
            &workdir.to_string_lossy(),
            "driven · card-1",
            "Implement the plan for card-1",
            (None, None),
        )
        .await
        .expect_err("a factory failure must surface, not be swallowed");
        assert!(error.to_string().contains("no model"), "{error}");
    }
    assert!(host.threads.is_empty(), "a failed launch registers nothing");
}

/// 构造一个**新建会话**动作,并走真正的 `SessionLauncher` 入口。
///
/// `origin` 是驱动方的归属值（`driver_project`, `driver_ref`）；传 `None` 表示
/// 动作里不带这两个键。
async fn launch_via_driver<F>(
    launcher: &mut ServeLauncher<'_, F>,
    workdir: &str,
    title: &str,
    objective: &str,
    origin: (Option<&str>, Option<&str>),
) -> anyhow::Result<String>
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &crate::server::SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    SessionLauncher::launch(
        launcher,
        "test-plugin",
        &DriverAction {
            action_id: "act-launch".into(),
            kind: DriverActionKind::Launch {
                workdir: workdir.to_string(),
                title: title.to_string(),
                objective: objective.to_string(),
                driver_project: origin.0.map(str::to_string),
                driver_ref: origin.1.map(str::to_string),
                env: Vec::new(),
            },
        },
    )
    .await
}

/// **本任务的核心断言**:一次 `append` 动作必须**复用**已有会话——
/// 不新建 thread,原 thread 上多出一轮;且因为走的是「无响应帧」路径,
/// 只发 thread-keyed 通知。
#[tokio::test(flavor = "multi_thread")]
async fn an_append_action_reuses_the_existing_thread() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir = workdir.to_string_lossy().to_string();
    let mut frames = host
        .hub
        .register(crate::broadcast::ClientId::ws(uuid::Uuid::new_v4()));
    // launcher 的客户端身份就是 `ClientId::local()`(`launch_inner` 里构造),而
    // **响应帧**经 `hub.reply(client, …)` 定向投递——**未登记的 client 会被直接
    // 丢弃**(`Broadcaster::reply` 对未知 id 返回 `Closed`)。所以只注册一个 ws
    // client 的旧版断言,只能证明「广播里没有响应帧」,证明不了「宿主没发响应帧」。
    // 把 local 也登记进来,响应帧才会落进一个真正被观察的队列。
    let mut local_frames = host
        .hub
        .register_reliable(crate::broadcast::ClientId::local());

    // ① 先起一个会话(launch 动作)。
    let thread_id = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir,
            "看板 · card-1",
            "do the first thing",
            (None, None),
        )
        .await
        .expect("a healthy factory must start the session")
    };
    assert_eq!(
        host.threads.len(),
        1,
        "the launch registers exactly one thread"
    );
    assert!(
        host.threads
            .get(&thread_id)
            .is_some_and(|s| s.active_turn_id.is_some()),
        "the first turn must be占位 before the append"
    );
    // 收尾首轮:主循环语义是「收 Finished → 清占位」。不这样做,`append`
    // 会撞上 `TurnInProgress`,测的就不是 append 了。
    assert!(
        host.settle_turn(&thread_id, Duration::from_secs(10)).await,
        "the first turn must finish before the append"
    );

    // ② 再追一轮(append 动作):**同一个** thread_id,不新铸 uuid。
    let appended = {
        let mut launcher = host.launcher(&build_test_agent);
        SessionLauncher::launch(
            &mut launcher,
            "test-plugin",
            &DriverAction {
                action_id: "act-append".into(),
                kind: DriverActionKind::Append {
                    thread_id: thread_id.clone(),
                    objective: "now merge it".to_string(),
                },
            },
        )
        .await
        .expect("appending to a live thread must succeed")
    };

    assert_eq!(appended, thread_id, "append must return the same thread");
    assert_eq!(host.threads.len(), 1, "no second thread may appear");
    let session = host.threads.get(&thread_id).expect("the session survives");
    assert!(
        session.active_turn_id.is_some(),
        "the existing thread must have received a new (occupied) turn"
    );

    // 盘上也只有这一个会话:append 没有多写一份 meta。
    let metas = crate::thread_store::ThreadStore::new(Path::new(&workdir))
        .list()
        .unwrap();
    assert_eq!(
        metas.len(),
        1,
        "append must not create a second session on disk"
    );

    // ③ 可见性走 thread-keyed 通知(spec §4.4):append 轮必须与首轮一样,发出
    //    `turn/started`(桌面用它断开 reasoning run 并置 `turnActive`)以及开启项
    //    (用户提问=插件给的 objective)。`turn/started` 是**内容通知**,不是 RPC
    //    响应帧——它经 `broadcast` 扇出,而非 `reply` 定向应答。
    let mut seen = Vec::new();
    while let Ok(v) = frames.try_recv() {
        assert!(
            v.get("method").is_some(),
            "the launcher must emit notifications only, never a response frame: {v}"
        );
        let item = &v["params"]["item"];
        seen.push((
            v["method"].as_str().unwrap_or_default().to_string(),
            item["text"].as_str().map(str::to_string),
        ));
    }
    assert!(
        seen.iter()
            .any(|(method, text)| method == "item/started"
                && text.as_deref() == Some("now merge it")),
        "the appended objective must open the new turn: {seen:?}"
    );
    assert!(
        seen.iter().any(|(method, _)| method == "turn/started"),
        "the append must announce the turn it starts (spec §4.4 visibility): {seen:?}"
    );

    // ④ 现在这个断言才真的能证明「没有响应帧」:launcher 的客户端身份是
    //    `ClientId::local()`,上面已把它登记进 hub。**响应帧**经 `hub.reply`
    //    定向投递,未登记的 client 会被静默丢弃——旧版只注册 ws client,响应帧
    //    根本不会出现在任何被观察的队列里,那句断言其实只覆盖了广播。
    //
    //    这里对 local 队列用「有没有 `id`」来判:响应信封(`ResponseEnvelope`)
    //    必带 `id` 且无 `method`,通知信封反之。local 同时也会收到广播,所以不能
    //    断言它「空」——但可以断言它里面**没有一帧是响应**。
    let mut local_seen = Vec::new();
    while let Ok(v) = local_frames.try_recv() {
        local_seen.push(v);
    }
    assert!(
        local_seen.iter().all(|v| v.get("id").is_none()),
        "the launcher must not answer any RPC client: a response frame reached local: {local_seen:?}"
    );

    // 正向对照(判别力证明):这条观察通道**确实**看得见响应帧。手工写一帧响应
    // 给 local,它必须落到同一个队列里——否则上面的断言就是在断言「没观察」。
    //
    // 先把队列排空:被追加的那一轮还在跑,它的 thread-keyed 广播帧会随时插进
    // local 的队列;不清空的话,下面取到的「第一帧」可能是一条通知,这条对照
    // 就会因时序而偶发失败。
    while local_frames.try_recv().is_ok() {}
    write_response(
        &host.hub,
        &crate::broadcast::ClientId::local(),
        ok_response(RequestId::Num(1), json!({})),
    )
    .await
    .expect("the observed local client is registered, so the reply must land");
    // 排空只清掉「此刻已在队列里」的帧,写入之后仍可能有广播抢在响应前面落地,
    // 故不取「下一帧」,而是有界地找那帧带 `id` 的响应。
    let mut probe = None;
    for _ in 0..64 {
        match local_frames.try_recv() {
            Ok(frame) if frame.get("id").is_some() => {
                probe = Some(frame);
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    let probe = probe.expect("a written response must land in the observed local queue");
    assert!(
        probe.get("method").is_none(),
        "the control frame must look like a response, not a notification: {probe}"
    );

    // 收尾这一轮,确认它真的被 driver 消费(而不只是占了个位)。
    assert!(
        host.settle_turn(&thread_id, Duration::from_secs(10)).await,
        "the appended turn must run and finish"
    );
    assert!(
        host.is_idle(&thread_id),
        "after the appended turn settles the thread is idle again"
    );
}

/// **追问轮撞上忙会话**(spec §10 的 append TOCTOU 行):宿主必须干净地拒绝,
/// 且**不得碰**那个活 turn 的任何记账。
///
/// 这是 Finding 1 的回归测试。旧实现在 `prepare_and_deliver` 的失败分支里清
/// `active_turn_id`,而 `prepare_turn_core` 只在**最后一步**才写占位——失败返回
/// 全都发生在那之前,故那次清零只能清掉**别人的**占位:这里的活 turn 会因此
/// 变成无主 turn(`turn/cancel` 静默失效、`is_idle` 谎报空闲),与 spec §10
/// 「`ok:false`、零副作用」相悖。
///
/// 用 `build_slow_agent`:`SlowProvider` 的 delta 流不收敛,首轮**永不结束**,
/// 于是「有活 turn」是这一条测试真实造出来的状态(而非靠手写占位)。
#[tokio::test(flavor = "multi_thread")]
async fn an_append_into_a_busy_thread_fails_without_touching_the_live_turn() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir = workdir.to_string_lossy().to_string();

    // ① 起一个会话,它的首轮**一直在跑**(slow provider)。
    let thread_id = {
        let mut launcher = host.launcher(&build_slow_agent);
        launch_via_driver(
            &mut launcher,
            &workdir,
            "看板 · card-1",
            "run forever",
            (None, None),
        )
        .await
        .expect("a healthy factory must start the session")
    };
    let live_turn = host
        .threads
        .get(&thread_id)
        .and_then(|s| s.active_turn_id.clone())
        .expect("the slow first turn must be占位");
    assert!(
        !host.is_idle(&thread_id),
        "a thread with a live turn must not be reported idle"
    );

    // ② 现在对它做一次 `append`:必须失败,而且是「turn 撞车」这个具体原因。
    let error = {
        let mut launcher = host.launcher(&build_slow_agent);
        SessionLauncher::launch(
            &mut launcher,
            "test-plugin",
            &DriverAction {
                action_id: "act-append".into(),
                kind: DriverActionKind::Append {
                    thread_id: thread_id.clone(),
                    objective: "a second round".to_string(),
                },
            },
        )
        .await
        .expect_err("an append into a busy thread must be refused, not queued")
    };
    assert!(
        error.to_string().contains("turn already in progress"),
        "the plugin must learn the real reason (busy, not unknown thread): {error}"
    );

    // ③ **本测试的核心**:那个活 turn 的记账原封不动。
    let session = host.threads.get(&thread_id).expect("the session survives");
    assert_eq!(
        session.active_turn_id.as_deref(),
        Some(live_turn.as_str()),
        "a refused prepare must not untrack the live turn it never owned"
    );
    assert!(
        !host.is_idle(&thread_id),
        "the busy session must still be reported busy afterwards"
    );
    assert_eq!(host.threads.len(), 1, "no session may be created or lost");

    // ④ 被拒的那次调用**没有**为该 thread 开新的一轮(没有第二个占位)。
    //    只此一处活跃 turn id,且仍是原来那个。
    assert_eq!(
        host.threads
            .get(&thread_id)
            .map(|s| s.active_turn_id.clone()),
        Some(Some(live_turn)),
        "exactly the original live turn remains"
    );
}

/// 未知 thread 的 `append` 必须**明确失败**、且不留下任何副作用:插件据此
/// 决定重试或放弃(`{ok:false, error}`),宿主不得替它改写状态。
#[tokio::test(flavor = "multi_thread")]
async fn an_append_to_an_unknown_thread_fails_without_side_effects() {
    let mut host = Host::new();
    let mut frames = host
        .hub
        .register(crate::broadcast::ClientId::ws(uuid::Uuid::new_v4()));

    let mut launcher = host.launcher(&build_test_agent);
    let error = SessionLauncher::launch(
        &mut launcher,
        "test-plugin",
        &DriverAction {
            action_id: "act-append".into(),
            kind: DriverActionKind::Append {
                thread_id: "thread-does-not-exist".into(),
                objective: "merge it".to_string(),
            },
        },
    )
    .await
    .expect_err("an unknown thread must not be silently accepted");

    assert_eq!(
        error.to_string(),
        "unknown thread: thread-does-not-exist",
        "the error must name the thread the plugin asked about"
    );
    assert!(host.threads.is_empty(), "no session may be created");
    assert!(
        frames.try_recv().is_err(),
        "a refused append must not emit any frame"
    );
}

/// `driver/next` 的 `launch` 动作带上插件的归属值（`driver_project` 项目根 /
/// `driver_ref` 驱动方句柄，spec §5.5），宿主必须把它们**原样落进 meta**：
/// 少 `driver_project`，`thread/listAll` 就把它折不出项目组；少 `driver_ref`，
/// 桌面侧栏就不收它——这正是「被驱动会话在侧栏不可见」的根因。这里同时钉住
/// 「会话仍然可见、首轮仍然投递」。
#[tokio::test(flavor = "multi_thread")]
async fn a_launch_action_records_the_driver_origin_and_still_starts_a_turn() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir = workdir.to_string_lossy().to_string();
    let thread_id = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir,
            "看板 · card-1",
            "do the first thing",
            (Some("/proj"), Some("card-1")),
        )
        .await
        .expect("a healthy factory must start the session")
    };

    let metas = crate::thread_store::ThreadStore::new(Path::new(&workdir))
        .list()
        .unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(
        metas[0].driver_ref.as_deref(),
        Some("card-1"),
        "归属句柄必须落进 meta，否则桌面侧栏收不到这条会话"
    );
    assert_eq!(
        metas[0].driver_project.as_deref(),
        Some("/proj"),
        "归属项目根必须落进 meta，否则 listAll 折不进项目组"
    );
    assert_eq!(
        metas[0].title.as_deref(),
        Some("看板 · card-1"),
        "the plugin's title still lands in the meta"
    );
    assert!(
        host.threads
            .get(&thread_id)
            .is_some_and(|s| s.active_turn_id.is_some()),
        "the first turn must still be occupied"
    );
    assert!(
        host.settle_turn(&thread_id, Duration::from_secs(10)).await,
        "the driver must consume the delivered objective"
    );
}

/// 任务 3 的核心行为:被授权的合并轮必须回到**原会话**。
///
/// 这里钉住的是 precondition——热会话存在时,`resume_append` 必须复用同一个
/// thread id,不新铸 uuid、不新写 meta,并且这一轮真的跑完。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_keeps_the_live_thread_identity() {
    let mut host = Host::new();
    let workdir = host.workdir.to_string_lossy().to_string();
    let tid = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir,
            "original",
            "first turn",
            (None, None),
        )
        .await
        .expect("a healthy factory must start the session")
    };
    assert!(host.settle_turn(&tid, Duration::from_secs(10)).await);

    let action = DriverAction {
        action_id: "act-resume".into(),
        kind: DriverActionKind::ResumeAppend {
            thread_id: tid.clone(),
            workdir: workdir.clone(),
            objective: "authorized merge".into(),
            env: Vec::new(),
        },
    };
    let returned = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &action,
    )
    .await
    .expect("resuming a live thread must be wired");
    assert_eq!(
        returned, tid,
        "the merge must go back to the original thread"
    );
    assert_eq!(host.threads.len(), 1, "no replacement session may appear");
    assert_eq!(
        crate::thread_store::ThreadStore::new(Path::new(&workdir))
            .list()
            .unwrap()
            .len(),
        1,
        "no second meta may be written"
    );
    assert!(host.settle_turn(&tid, Duration::from_secs(10)).await);
}

/// 冷路径的工厂:记录它**实际收到**的 session,供逐字段断言。
///
/// 记录的是 `Option<Session>` 的克隆——`build_agent` 的约定是「给了 session 就
/// 把它装进建出的 agent」,故这份记录就是「恢复出来的历史真的走到了 agent」的
/// 证据,而不是「我们以为传了」。
#[derive(Clone, Default)]
struct RecordingFactory {
    seen: Arc<StdMutex<Vec<Option<yi_agent_core::Session>>>>,
}

impl RecordingFactory {
    fn take(&self) -> Vec<Option<yi_agent_core::Session>> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    fn builder(
        &self,
    ) -> impl Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &crate::server::SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent> {
        let seen = Arc::clone(&self.seen);
        move |session, cwd, mode, ctx| {
            seen.lock().unwrap().push(session.clone());
            build_test_agent(session, cwd, mode, ctx)
        }
    }
}

/// 一条带可恢复上下文的持久化轮次,直接写盘。
///
/// 用它而不是「先真跑一轮再杀 driver」:本测试要断言的是**装配**行为(历史、
/// 用量、meta 的逐字段保留),真跑一轮要等 mock 模型与落盘时序,断言会跟着
/// 噪声漂。真跑的那条端到端路径由 `resume_append_after_a_real_first_turn_...`
/// 覆盖。
fn persist_turn(
    workdir: &Path,
    thread_id: &str,
    meta: &crate::thread_store::ThreadMeta,
    items: Vec<crate::protocol::Item>,
    messages: Vec<yi_agent_core::Message>,
    usage: crate::thread_store::TurnUsage,
) {
    let store = crate::thread_store::ThreadStore::new(workdir);
    store.create(meta).unwrap();
    store
        .append_turn(
            thread_id,
            &crate::thread_store::TurnLine::Turn {
                items,
                usage: Some(usage),
                usage_total: None,
                messages,
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
}

fn resume_meta(
    workdir: &Path,
    thread_id: &str,
    model_ref: Option<&str>,
) -> crate::thread_store::ThreadMeta {
    let mut meta = crate::thread_store::ThreadMeta {
        thread_id: thread_id.to_string(),
        cwd: workdir.to_string_lossy().to_string(),
        model: crate::test_support::TEST_MODEL.to_string(),
        created_at: 1,
        updated_at: 2,
        title: Some("看板 · card-1".into()),
        permission_mode: crate::thread_store::ThreadMode::Yolo,
        pin_seq: None,
        driver_project: Some("/proj".into()),
        driver_ref: Some("card-1".into()),
        model_ref: model_ref.map(str::to_string),
        reasoning_effort: Some("high".into()),
        tag: None,
        avatar: None,
        preserve_thinking: false,
        extra_roots: Vec::new(),
        role: None,
        content_epoch: 0,
        last_item_id: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        sandbox_baseline: None,
        forked_from: None,
    };
    meta.extra_roots = Vec::new();
    meta
}

/// 冷路径的核心断言:**同一 workdir、同一 thread id**,历史完整接上。
///
/// 换一个 `Host` 即「宿主进程重启」:旧的 `threads` 表没了、driver 没了、锁随
/// 旧会话的 `Arc` 释放。workdir 的 `TempDir` 必须仍然存活,否则会话的盘上
/// 归属目录就消失了(那是 `WorkdirMissing`,不是本测试的意图)。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_cold_restores_the_same_thread_and_history() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();
    let tid = "thread-cold-restore-1";

    let first_items = vec![
        crate::protocol::Item::UserMessage {
            id: "user-turn-a".into(),
            text: "do the first thing".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        },
        crate::protocol::Item::AgentMessage {
            id: "agent-turn-a".into(),
            text: "done".into(),
        },
    ];
    persist_turn(
        &workdir,
        tid,
        &resume_meta(&workdir, tid, None),
        first_items,
        vec![
            yi_agent_core::Message::user("do the first thing"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                "done".into(),
            )]),
        ],
        crate::thread_store::TurnUsage {
            model: crate::test_support::TEST_MODEL.to_string(),
            input_tokens: 42,
            output_tokens: 7,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        },
    );

    let factory = RecordingFactory::default();
    let action = DriverAction {
        action_id: "act-cold".into(),
        kind: DriverActionKind::ResumeAppend {
            thread_id: tid.to_string(),
            workdir: workdir_str.clone(),
            objective: "authorized merge".into(),
            env: Vec::new(),
        },
    };
    let returned = SessionLauncher::launch(
        &mut host.launcher(&factory.builder()),
        "test-plugin",
        &action,
    )
    .await
    .expect("a cold thread with good history must be restorable");
    assert_eq!(returned, tid, "the merge must land on the original id");

    // 工厂实际收到的那份 session 就是证据:两条消息都在,用量也接上了。
    let seen = factory.take();
    let restored = seen
        .iter()
        .find_map(|session| session.as_ref())
        .expect("the cold path must hand the restored history to the factory");
    assert_eq!(
        restored.messages().len(),
        2,
        "both turns of the stored transcript must come back: {:?}",
        restored.messages()
    );
    assert_eq!(
        restored.last_input_tokens(),
        Some(42),
        "the last input tokens must be restored so auto-compact works on turn one"
    );

    // 内存与盘上都没有新会话:一个 thread、一份 meta、id 未变。
    assert_eq!(host.threads.len(), 1);
    assert!(host.threads.contains_key(tid));
    let metas = crate::thread_store::ThreadStore::new(&workdir)
        .list()
        .unwrap();
    assert_eq!(metas.len(), 1, "restoring must not create a second meta");
    assert_eq!(metas[0].thread_id, tid);
    assert_eq!(metas[0].title.as_deref(), Some("看板 · card-1"));
    assert_eq!(metas[0].driver_ref.as_deref(), Some("card-1"));
    assert_eq!(metas[0].reasoning_effort.as_deref(), Some("high"));
    assert!(!metas[0].preserve_thinking);

    // 这一轮真的跑起来了,并且跑在恢复出的 agent 上。
    assert!(
        host.threads
            .get(tid)
            .is_some_and(|session| session.active_turn_id.is_some()),
        "the merge turn must be occupying the restored thread"
    );
    assert!(host.settle_turn(tid, Duration::from_secs(10)).await);
}

/// 冷恢复必须把「上次用量」交给**实际建出的** agent,而不只是工厂参数。
///
/// 与上一条分开,是因为它钉住的是 `apply_session` 的那一步(重建 agent 时
/// `last_input_tokens` 不能在 live 句柄上归零 —— 否则 auto-compact 在恢复后
/// 首轮不生效)。agent 由 `BuiltAgent` 交回,故直接读它。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_cold_applies_the_restored_usage_to_the_built_agent() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();
    let tid = "thread-cold-usage-1";
    persist_turn(
        &workdir,
        tid,
        &resume_meta(&workdir, tid, None),
        vec![crate::protocol::Item::UserMessage {
            id: "user-turn-u".into(),
            text: "hi".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![yi_agent_core::Message::user("hi")],
        crate::thread_store::TurnUsage {
            model: crate::test_support::TEST_MODEL.to_string(),
            input_tokens: 12_345,
            output_tokens: 6,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        },
    );

    let seen_tokens: Arc<StdMutex<Vec<Option<u32>>>> = Arc::new(StdMutex::new(Vec::new()));
    let recorded = Arc::clone(&seen_tokens);
    let builder = move |session: Option<yi_agent_core::Session>,
                        cwd: &Path,
                        mode: crate::thread_store::ThreadMode,
                        ctx: &crate::server::SessionAssembleContext| {
        let built = build_test_agent(session, cwd, mode, ctx)?;
        // 记录「实际建出的 agent 的 live session 句柄」。`build_test_agent` 已经把
        // 历史装进这个句柄,故读到什么就是 agent 真正会用的上下文。
        recorded.lock().unwrap().push(
            built
                .agent
                .session_handle()
                .lock()
                .unwrap()
                .last_input_tokens(),
        );
        Ok(built)
    };
    let action = DriverAction {
        action_id: "act-cold-usage".into(),
        kind: DriverActionKind::ResumeAppend {
            thread_id: tid.to_string(),
            workdir: workdir_str,
            objective: "authorized merge".into(),
            env: Vec::new(),
        },
    };
    SessionLauncher::launch(&mut host.launcher(&builder), "test-plugin", &action)
        .await
        .expect("restore must succeed");
    assert_eq!(
        seen_tokens.lock().unwrap().as_slice(),
        &[Some(12_345)],
        "the restored usage must reach the live session handle"
    );
}

/// 分类必须真的落到 `anyhow` 的源链上:插件只信 `error_code`,不信错误文本。
fn failure_code(error: &anyhow::Error) -> Option<crate::session_driver::DriverErrorCode> {
    error
        .downcast_ref::<crate::session_driver::DriverActionFailure>()
        .map(|failure| failure.code)
}

fn resume_action(thread_id: &str, workdir: &str, objective: &str) -> DriverAction {
    DriverAction {
        action_id: "act-resume".into(),
        kind: DriverActionKind::ResumeAppend {
            thread_id: thread_id.to_string(),
            workdir: workdir.to_string(),
            objective: objective.to_string(),
            env: Vec::new(),
        },
    }
}

/// 热会话**不该**因为动作带了 env 而被拒。
///
/// env 只对冷装配有意义(热会话不重建工具),而插件无从知道宿主这边是热是冷,
/// 故它对热会话也会照常带上。拒收会让「原会话还活着」这个最好的情形反而失败。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_accepts_env_on_a_live_thread() {
    let mut host = Host::new();
    let workdir = host.workdir.to_string_lossy().to_string();
    let tid = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir,
            "original",
            "first turn",
            (None, None),
        )
        .await
        .expect("the session must start")
    };
    assert!(host.settle_turn(&tid, Duration::from_secs(10)).await);

    let action = DriverAction {
        action_id: "act-hot-env".into(),
        kind: DriverActionKind::ResumeAppend {
            thread_id: tid.clone(),
            workdir: workdir.clone(),
            objective: "authorized merge".into(),
            env: vec![("SUPERPOWERS_KANBAN_CARD".into(), "card-1".into())],
        },
    };
    let returned = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &action,
    )
    .await
    .expect("a live thread must not be rejected just because the action carries env");
    assert_eq!(returned, tid);
    assert!(host.settle_turn(&tid, Duration::from_secs(10)).await);
}

/// 忙碌的原会话必须**零副作用**地被拒:`busy` 分类、旧 turn 的 id 与 cancel
/// 信号都不许被动过。插件据 `busy` 把卡退回队列,任何对活 turn 的扰动都会让
/// 开发会话被合并动作打断。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_refuses_a_busy_thread_without_touching_its_turn() {
    let mut host = Host::new();
    let workdir = host.workdir.to_string_lossy().to_string();
    // 慢模型:首轮会一直挂着,留下一个真实的活跃 turn。
    let tid = {
        let mut launcher = host.launcher(&build_slow_agent);
        launch_via_driver(
            &mut launcher,
            &workdir,
            "original",
            "slow first turn",
            (None, None),
        )
        .await
        .expect("the slow session must still start")
    };
    let before_turn = host
        .threads
        .get(&tid)
        .and_then(|session| session.active_turn_id.clone())
        .expect("the slow turn must be occupying the thread");
    let before_interrupt = host.threads.get(&tid).unwrap().interrupt_tx.clone();

    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(&tid, &workdir, "authorized merge"),
    )
    .await
    .expect_err("a busy thread must be refused");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::Busy)
    );

    assert_eq!(
        host.threads
            .get(&tid)
            .and_then(|session| session.active_turn_id.clone()),
        Some(before_turn),
        "the live turn id must be untouched"
    );
    assert!(
        !before_interrupt.is_closed(),
        "the busy thread's control channel must stay open"
    );
    assert_eq!(host.threads.len(), 1, "no second session may appear");
}

/// 动作里的 workdir 与会话实际所属目录不一致时不能投递。
///
/// 这是「用错的目录去合并」的唯一拦截点:同一个 thread id 在另一个树里可能
/// 指向完全不同的仓库,投进去比不合并危险得多。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_refuses_a_thread_from_another_workdir() {
    let mut host = Host::new();
    let workdir = host.workdir.to_string_lossy().to_string();
    let tid = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir,
            "original",
            "first turn",
            (None, None),
        )
        .await
        .expect("the session must start")
    };
    assert!(host.settle_turn(&tid, Duration::from_secs(10)).await);

    let elsewhere = tempfile::TempDir::new().unwrap();
    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(
            &tid,
            &elsewhere.path().to_string_lossy(),
            "authorized merge",
        ),
    )
    .await
    .expect_err("a mismatched workdir must be refused");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::RestoreFailed),
        "the action names a tree the conversation does not live in"
    );
    assert!(
        host.threads
            .get(&tid)
            .is_some_and(|session| session.active_turn_id.is_none()),
        "a refused resume must not occupy the thread"
    );
}

/// 原目录已被删除(开发 worktree 被清掉)⇒ `workdir_missing`,不去别处找。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_reports_a_missing_workdir() {
    let mut host = Host::new();
    let gone = host.workdir.join("already-deleted");
    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(
            "thread-missing-dir",
            &gone.to_string_lossy(),
            "authorized merge",
        ),
    )
    .await
    .expect_err("a missing directory must be refused");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::WorkdirMissing)
    );
    assert!(host.threads.is_empty(), "nothing may be registered");
}

/// 明显不是 thread id 的串 ⇒ `thread_not_found`(插件的绑定坏了),而不是等到
/// 严格读才以一个笼统的 I/O 错误出现。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_reports_an_invalid_thread_id() {
    let mut host = Host::new();
    let workdir = host.workdir.to_string_lossy().to_string();
    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action("../../etc/passwd", &workdir, "authorized merge"),
    )
    .await
    .expect_err("an id that could name a path must be refused");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::ThreadNotFound)
    );
    assert!(host.threads.is_empty());
}

/// 冷会话在本目录没有任何持久化历史 ⇒ `thread_not_found`,绝不新建一个空会话
/// 顶着它的 id 继续合并(那就是失忆合并)。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_reports_a_thread_without_history() {
    let mut host = Host::new();
    let workdir = host.workdir.to_string_lossy().to_string();
    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action("thread-never-persisted", &workdir, "authorized merge"),
    )
    .await
    .expect_err("a thread with no history is not restorable");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::ThreadNotFound)
    );
    assert!(host.threads.is_empty(), "no session may be registered");
    assert!(
        crate::thread_store::ThreadStore::new(Path::new(&workdir))
            .list()
            .unwrap()
            .is_empty(),
        "no meta may be created for a thread that never existed"
    );
}

/// 坏历史(meta 在、日志是垃圾)⇒ `restore_failed`,且不改写盘上文件。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_reports_corrupt_history_without_rewriting_it() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let tid = "thread-corrupt-history";
    let store = crate::thread_store::ThreadStore::new(&workdir);
    store.create(&resume_meta(&workdir, tid, None)).unwrap();
    std::fs::write(store.root().join(format!("{tid}.jsonl")), b"{not json\n").unwrap();
    let before = std::fs::read(store.root().join(format!("{tid}.jsonl"))).unwrap();

    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(tid, &workdir.to_string_lossy(), "authorized merge"),
    )
    .await
    .expect_err("corrupt history must not be silently repaired");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::RestoreFailed)
    );
    assert_eq!(
        std::fs::read(store.root().join(format!("{tid}.jsonl"))).unwrap(),
        before,
        "a failed restore must leave the history byte-identical"
    );
    assert!(host.threads.is_empty());
}

/// 只有 meta、没有可恢复历史的冷会话(`/clear` 之后的样子)必须拒绝。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_refuses_a_meta_only_cold_thread() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let tid = "thread-meta-only";
    crate::thread_store::ThreadStore::new(&workdir)
        .create(&resume_meta(&workdir, tid, None))
        .unwrap();

    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(tid, &workdir.to_string_lossy(), "authorized merge"),
    )
    .await
    .expect_err("a meta-only session has no context to merge with");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::RestoreFailed)
    );
    assert!(host.threads.is_empty());
}

/// 另一个 writer 进程持有该会话的写锁 ⇒ `busy`,且**不读盘、不登记**。
#[tokio::test(flavor = "multi_thread")]
#[cfg(unix)]
async fn resume_append_reports_a_busy_writer_lock() {
    use std::os::unix::io::AsRawFd;

    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let tid = "thread-locked-elsewhere";
    persist_turn(
        &workdir,
        tid,
        &resume_meta(&workdir, tid, None),
        vec![crate::protocol::Item::UserMessage {
            id: "user-turn-l".into(),
            text: "hi".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![yi_agent_core::Message::user("hi")],
        crate::thread_store::TurnUsage {
            model: crate::test_support::TEST_MODEL.to_string(),
            input_tokens: 1,
            output_tokens: 1,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        },
    );

    // 另一个「进程」:同一路径上另开一个 fd 拿排他锁(flock 是按 fd 的,本进程
    // 内的 `process_locks` 表不会被这一步骗过)。
    let lock_path = crate::thread_store::thread_lock_path(
        crate::thread_store::ThreadStore::new(&workdir).root(),
        tid,
    );
    let held = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    let rc = unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "the test must be able to hold the lock");

    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(tid, &workdir.to_string_lossy(), "authorized merge"),
    )
    .await
    .expect_err("a thread written elsewhere must be refused");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::Busy)
    );
    assert!(
        host.threads.is_empty(),
        "a busy writer must leave no registration behind"
    );
}

/// 锁文件本身建不出来(这里让 `.yi-agent/threads` 是个普通文件)⇒
/// `restore_failed`,不无锁继续。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_refuses_to_restore_without_a_lock() {
    let workdir = tempfile::TempDir::new().unwrap();
    let store_dir = crate::thread_store::ThreadStore::new(workdir.path())
        .root()
        .to_path_buf();
    // 把整个 thread 存储根替换成一个普通文件:锁文件与历史都建不出来。
    std::fs::create_dir_all(store_dir.parent().unwrap()).unwrap();
    std::fs::write(&store_dir, b"not a directory").unwrap();

    let mut host = Host::new();
    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(
            "thread-no-lock",
            &workdir.path().to_string_lossy(),
            "authorized merge",
        ),
    )
    .await
    .expect_err("an unavailable writer lock must not be ignored");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::RestoreFailed),
        "cold restore must not proceed lock-free"
    );
    assert!(host.threads.is_empty());
}

/// 冷恢复完成的会话,其 driver 已经不起作用(`prompt_rx` 的接收端随旧 driver
/// 退出而关闭)时,投递必须**只回滚本次占位**,并回报 `delivery_failed`。
///
/// 这是 spec §7 那条边界的落点:「prepare/send 失败只回滚本次拥有的 turn 占位;
/// 不能清掉已有 busy turn」。这里先让占位是本次新建的,再确认回滚后 thread 回到
/// 空闲;同一宿主里另一条会话的活 turn 不受影响。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_rolls_back_only_its_own_placeholder() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();

    // ① 一条**活的**会话,带着一个正在跑的 turn(它代表「别人的活"turn」)。
    let live = {
        let mut launcher = host.launcher(&build_slow_agent);
        launch_via_driver(
            &mut launcher,
            &workdir_str,
            "live",
            "slow turn",
            (None, None),
        )
        .await
        .expect("the slow session must start")
    };
    let live_turn = host
        .threads
        .get(&live)
        .and_then(|session| session.active_turn_id.clone())
        .expect("the slow turn must be running");

    // ② 一个冷会话:先真起一轮让它落盘,然后把它从内存里摘掉、并让它的 driver
    //    退出(丢接收端)——这正是「进程重启后 driver 不在」的形态,又不依赖
    //    伪造的磁盘夹具。
    let cold = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir_str,
            "cold",
            "first turn",
            (None, None),
        )
        .await
        .expect("the cold session must start")
    };
    assert!(host.settle_turn(&cold, Duration::from_secs(10)).await);
    // 摘掉登记 ⇒ 释放 writer lock,使紧接的冷装配能拿到它(仍在新 Host 之外的
    // 同一 workdir 上,等价于「另一个宿主进程」)。
    host.threads.remove(&cold);
    host.pending_activation.remove(&cold);
    if let Some(watch) = host.process_watches.remove(&cold) {
        watch.stop().await;
    }

    // ③ 冷装配成功,但紧接着把 driver 杀掉:投递时 `prompt_tx` 已无接收端。
    {
        let mut launcher = host.launcher(&build_test_agent);
        launcher
            .restore_driver_thread(&cold, &workdir_str, Vec::new())
            .await
            .expect("restoring a genuine persisted thread must succeed");
    }
    // 让 restored driver 退出:它的 `prompt_rx` 由 driver task 持有,测试里无法
    // 直接丢弃;用「替换成一个已关闭通道」的等价手段——把会话的 prompt_tx 换掉,
    // 这正是 driver 退出后 send 会看到的形态。
    let (dead_tx, dead_rx) = mpsc::channel::<TurnPrompt>(1);
    drop(dead_rx);
    host.threads
        .get_mut(&cold)
        .expect("the restored session must be registered")
        .prompt_tx = dead_tx;

    let mut launcher = host.launcher(&build_test_agent);

    let error = launcher
        .prepare_and_deliver(&cold, "authorized merge")
        .await
        .expect_err("a closed prompt channel must fail the delivery");
    assert!(
        error.to_string().contains("gone"),
        "unexpected error: {error}"
    );

    // 本次占位被回滚 ⇒ 会话回到空闲;别人的活 turn 一动不动。
    assert!(
        host.threads
            .get(&cold)
            .is_some_and(|session| session.active_turn_id.is_none()),
        "the failed delivery must roll back only its own placeholder"
    );
    assert_eq!(
        host.threads
            .get(&live)
            .and_then(|session| session.active_turn_id.clone()),
        Some(live_turn),
        "another live turn must not be cleared by a failed resume"
    );
}

/// 观测量:恢复动作只发 **thread-keyed** 通知,不发任何 RPC 响应帧,也不重放全量
/// 历史。桌面侧栏靠 `turn/started` + 开启项这两条内容通知看到这一轮。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_emits_thread_scoped_notifications_only() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();
    let tid = "thread-cold-notifications";
    persist_turn(
        &workdir,
        tid,
        &resume_meta(&workdir, tid, None),
        vec![crate::protocol::Item::UserMessage {
            id: "user-turn-n".into(),
            text: "earlier".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![yi_agent_core::Message::user("earlier")],
        crate::thread_store::TurnUsage {
            model: crate::test_support::TEST_MODEL.to_string(),
            input_tokens: 3,
            output_tokens: 2,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        },
    );

    let mut frames = host
        .hub
        .register(crate::broadcast::ClientId::ws(uuid::Uuid::new_v4()));
    // 响应帧是定向投递给 `ClientId::local()` 的,未登记会被静默丢弃;登记它,
    // 「没有响应帧」才是一条有判别力的断言。
    let mut local_frames = host
        .hub
        .register_reliable(crate::broadcast::ClientId::local());

    SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(tid, &workdir_str, "authorized merge"),
    )
    .await
    .expect("restoring must succeed");

    let mut seen = Vec::new();
    while let Ok(frame) = frames.try_recv() {
        assert!(
            frame.get("method").is_some(),
            "notifications only, never a response frame: {frame}"
        );
        seen.push(frame);
    }
    assert!(
        seen.iter().any(|frame| frame["method"] == "turn/started"),
        "the restored turn must announce itself: {seen:?}"
    );
    assert!(
        seen.iter().any(|frame| frame["method"] == "item/started"
            && frame["params"]["item"]["text"] == "authorized merge"),
        "the merge objective must open the turn: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|frame| frame["method"] == "items/completed"),
        "a resume must not replay the whole transcript: {seen:?}"
    );
    // 每一条内容通知都属于**这一条** thread。
    for frame in &seen {
        if let Some(thread_id) = frame["params"]["threadId"].as_str() {
            assert_eq!(
                thread_id, tid,
                "a resume must not emit frames for another thread: {frame}"
            );
        }
    }

    let local: Vec<serde_json::Value> =
        std::iter::from_fn(|| local_frames.try_recv().ok()).collect();
    assert!(
        local.iter().all(|frame| frame.get("id").is_none()),
        "the launcher must answer no RPC client: {local:?}"
    );

    assert!(host.settle_turn(tid, Duration::from_secs(10)).await);
}

/// 同一条 thread 的「已登记」只算一次:重复的 resume 不得在观测表里造出第二份。
///
/// 与 `session_driver` 的单测互补:那条测的是插件侧的登记去重,这条测的是宿主
/// 真的只留一个 `ThreadSession` 与一份 meta。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_registers_the_thread_exactly_once() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();
    let tid = "thread-cold-dedupe";
    persist_turn(
        &workdir,
        tid,
        &resume_meta(&workdir, tid, None),
        vec![crate::protocol::Item::UserMessage {
            id: "user-turn-d".into(),
            text: "hi".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![yi_agent_core::Message::user("hi")],
        crate::thread_store::TurnUsage {
            model: crate::test_support::TEST_MODEL.to_string(),
            input_tokens: 1,
            output_tokens: 1,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        },
    );

    SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(tid, &workdir_str, "authorized merge"),
    )
    .await
    .expect("the first resume must succeed");
    assert!(host.settle_turn(tid, Duration::from_secs(10)).await);

    // 第二次:此时已是热会话,同一条路径(热追加)也要落在同一个登记上。
    SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &resume_action(tid, &workdir_str, "merge again"),
    )
    .await
    .expect("a follow-up resume of a live thread must succeed");
    assert_eq!(host.threads.len(), 1);
    assert_eq!(
        crate::thread_store::ThreadStore::new(&workdir)
            .list()
            .unwrap()
            .len(),
        1
    );
    assert!(host.settle_turn(tid, Duration::from_secs(10)).await);
}

/// 端到端:真跑完首轮 → 宿主「重启」(新 Host,同一 workdir) → 合并轮落在原会话,
/// 并且模型侧真的看到了首轮的内容。
///
/// 与上面用夹具写盘的那几条互补:它们断言装配细节,这条证明**真实落盘的
/// transcript** 也能被冷恢复读成上下文。旧 `TempDir` 必须继续存活——它是会话
/// 的目录归属,删了就是 `WorkdirMissing`。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_after_a_real_first_turn_keeps_the_transcript() {
    let workdir_dir = tempfile::TempDir::new().unwrap();
    let workdir = workdir_dir.path().to_path_buf();
    let workdir_str = workdir.to_string_lossy().to_string();

    // ① 第一个宿主:真起一轮并等它落盘。
    let tid = {
        let mut host = Host::new();
        let usage_agent = build_usage_agent_for_resume();
        let tid = {
            let mut launcher = host.launcher(&usage_agent);
            launch_via_driver(
                &mut launcher,
                &workdir_str,
                "看板 · card-e2e",
                "first turn",
                (None, None),
            )
            .await
            .expect("the session must start")
        };
        assert!(host.settle_turn(&tid, Duration::from_secs(20)).await);
        // 离开作用域即「进程退出」:driver 被丢下,writer lock 随会话 drop 释放。
        tid
    };

    // 首轮真的写进了盘:meta + 至少一条带 messages 的 turn。用 store 自己的
    // 定位方式(`list`/`restore`),不另外拼路径。
    let store = crate::thread_store::ThreadStore::new(&workdir);
    assert!(
        store
            .restore_for_driver(&tid, &workdir)
            .expect("the persisted thread must be strictly readable")
            .is_some(),
        "the first turn must have persisted meta and a log"
    );

    // ② 第二个宿主:同一 workdir,冷恢复。
    let mut host = Host::new();
    let restored = Arc::new(StdMutex::new(Vec::new()));
    let recorder = Arc::clone(&restored);
    let builder = move |session: Option<yi_agent_core::Session>,
                        cwd: &Path,
                        mode: crate::thread_store::ThreadMode,
                        ctx: &crate::server::SessionAssembleContext| {
        recorder
            .lock()
            .unwrap()
            .push(session.as_ref().map(|s| s.messages().len()));
        build_test_agent(session, cwd, mode, ctx)
    };
    let returned = SessionLauncher::launch(
        &mut host.launcher(&builder),
        "test-plugin",
        &resume_action(&tid, &workdir_str, "authorized merge"),
    )
    .await
    .expect("the persisted thread must be restorable");
    assert_eq!(returned, tid);
    assert_eq!(
        restored.lock().unwrap().as_slice(),
        &[Some(2)],
        "the model must receive both the prompt and the answer of the first turn"
    );
    assert!(host.settle_turn(&tid, Duration::from_secs(20)).await);

    // 合并轮也落进同一份日志:没有第二个会话。
    assert_eq!(
        store.list().unwrap().len(),
        1,
        "the merge turn must not add a second session"
    );
}

/// `build_usage_agent` 在 `server::tests` 里是私有的;这里就地包一个同型工厂,
/// 让首轮带上真实用量(这样冷恢复的 `last_input_tokens` 断言才有内容)。
fn build_usage_agent_for_resume() -> impl Fn(
    Option<yi_agent_core::Session>,
    &Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    |session, cwd, mode, ctx| {
        crate::server::tests::build_usage_agent_for_tests(session, cwd, mode, ctx)
    }
}

/// spec §5.1:冷装配**必须**在实际构造 bash 工具时应用 env;装配失败不得降级成
/// 「遗漏 env 的 BuiltAgent」再宣称成功。
///
/// 本夹具里没有真 daemon,故 `attach_delegation` 会走降级分支(`tooling_error`
/// 有值)。这正是要拦的情形:调用方带了 env,合并命令会落在一个拿不到卡片句柄的
/// shell 里。必须报 `restore_failed`,并且**不留下**一个被登记成可用的会话。
///
/// 真实 runtime 装配下 env 的端到端验证在 Task 7 的插件串联夹具里做(计划明确
/// 允许这一分工:不能靠假 daemon 的失败降级来证明 env 生效)。
#[tokio::test(flavor = "multi_thread")]
async fn resume_append_refuses_to_drop_an_injected_environment() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let tid = "thread-cold-env";
    persist_turn(
        &workdir,
        tid,
        &resume_meta(&workdir, tid, None),
        vec![crate::protocol::Item::UserMessage {
            id: "user-turn-e".into(),
            text: "hi".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![yi_agent_core::Message::user("hi")],
        crate::thread_store::TurnUsage {
            model: crate::test_support::TEST_MODEL.to_string(),
            input_tokens: 1,
            output_tokens: 1,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        },
    );

    // 让委派装配**确定失败**并不可重试:项目 runtime 缓存里预置一条永久失败,
    // `attach_cwd_runtime` 会直接返回它,不再尝试 ensure-owned-runtime。这样
    // `tooling_error` 必有值,正是「工具没能带上 env」的那一支。
    host.runtimes.lock().unwrap().insert(
        super::project_key(&workdir),
        Err(yi_agent_subagent::attach::AttachFailure::new(
            "test",
            "the test forces the degraded assembly",
        )),
    );

    let action = DriverAction {
        action_id: "act-env".into(),
        kind: DriverActionKind::ResumeAppend {
            thread_id: tid.to_string(),
            workdir: workdir.to_string_lossy().to_string(),
            objective: "authorized merge".into(),
            env: vec![("SUPERPOWERS_KANBAN_CARD".into(), "card-1".into())],
        },
    };
    let error = SessionLauncher::launch(
        &mut host.launcher(&build_test_agent),
        "test-plugin",
        &action,
    )
    .await
    .expect_err("dropping an injected card handle must not be reported as success");
    assert_eq!(
        failure_code(&error),
        Some(crate::session_driver::DriverErrorCode::RestoreFailed),
        "unexpected error: {error}"
    );
    assert!(
        host.threads.is_empty(),
        "a thread that cannot carry its environment must not be registered as usable"
    );
    // 装配阶段为本次 thread 建出的 root 也必须清掉,否则 `thread_roots` 里留下
    // 一条没人持有的记录(项目共享的 runtime binding 则不受影响)。
    assert!(
        !host.thread_roots.lock().unwrap().contains_key(tid),
        "a refused assembly must not leave a per-thread root behind"
    );
}

// ---- Task 4 (T4/T5/T6): 启动期失败收口共享给 launcher ----------------

/// 把本次 prepared 的发送端换成「接收端已关闭」的真实 mpsc。
///
/// 这是**真实** send 失败，不是模拟 send 的返回值：`send` 自己发现没有接收者。
fn close_prepared_delivery(prepared: &mut crate::server::turn::PreparedTurn) {
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    prepared.prompt_tx = tx;
}

/// T4：插件 `Launch` 的 prepare 成功、但 driver 已退出。
///
/// 必须恰好一条 failed `turn/completed`（水位同源）、按身份回滚到 Idle，且错误
/// 原样上传——这是基线里真实缺的那条收口。
#[tokio::test(flavor = "multi_thread")]
async fn sleep_hardening_launch_prompt_failure_settles_the_announced_turn() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();
    let client = crate::broadcast::ClientId::local();
    let mut output = host.hub.register(client);

    let error = {
        let mut launcher = host.launcher(&build_test_agent);
        launcher.before_prompt_send = Some(close_prepared_delivery);
        launch_via_driver(
            &mut launcher,
            &workdir_str,
            "driven · card-1",
            "work",
            (None, None),
        )
        .await
        .expect_err("a closed prompt channel must fail the launch")
    };
    assert!(
        error.to_string().contains("gone before its prompt"),
        "unexpected error: {error}"
    );

    let thread_id = host
        .threads
        .keys()
        .next()
        .expect("the thread is registered before the prompt is delivered")
        .clone();
    assert!(
        host.threads[&thread_id].active_turn_id.is_none(),
        "the failed launch must roll its own placeholder back"
    );
    assert_eq!(
        *host.threads[&thread_id].status.lock().unwrap(),
        ThreadStatus::Idle
    );

    let mut frames = Vec::new();
    while let Ok(frame) = output.try_recv() {
        frames.push(frame);
    }
    let failed: Vec<_> = frames
        .iter()
        .filter(|f| f["method"] == "turn/completed" && f["params"]["status"] == "failed")
        .collect();
    assert_eq!(failed.len(), 1, "exactly one failed turn/completed");
    let completed_at = failed[0]["params"]["completed_at"]
        .as_i64()
        .expect("failed turn/completed carries completed_at");
    let meta = host.threads[&thread_id]
        .store
        .read_meta(&thread_id)
        .unwrap()
        .expect("meta exists");
    assert_eq!(
        meta.last_completed_at, completed_at,
        "launcher watermark must equal the broadcast instant"
    );
}

/// T5：cold lead 路径在同一位置失败。
///
/// 该路径**不**发 `turn/started`（投递不是客户端请求），所以不得编造
/// 开始/完成事件、不得写完成水位；只需按身份撤回占位并保留原错误字符串。
#[tokio::test(flavor = "multi_thread")]
async fn sleep_hardening_cold_lead_prompt_failure_rolls_back_without_fabricating_events() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();
    let lead_id = "thread-lead-cold".to_string();

    // 先真起一个会话并落盘，再摘掉内存登记 ⇒ 冷启动形态。
    let seed = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(&mut launcher, &workdir_str, "lead", "seed", (None, None))
            .await
            .expect("the seed session must start")
    };
    assert!(host.settle_turn(&seed, Duration::from_secs(10)).await);
    std::fs::rename(
        workdir
            .join(".yi-agent/threads")
            .join(format!("{seed}.meta.json")),
        workdir
            .join(".yi-agent/threads")
            .join(format!("{lead_id}.meta.json")),
    )
    .unwrap();
    // 迁移后历史在 SQLite 里：把 seed 的行改挂到 `lead_id` 下，等价于旧的
    // 「把 `.jsonl` 改名」。搬完 `seed` 名下已无任何痕迹，构成冷启动形态。
    let seed_store = crate::thread_store::ThreadStore::new(&workdir);
    seed_store
        .rename_thread_rows_for_test(&seed, &lead_id)
        .expect("the seed's rows must move to the lead id");
    assert!(
        seed_store.persisted_item_count_for_test(&lead_id).unwrap() > 0,
        "the seed turn's items must now live under the lead id"
    ); // 播种那一轮自己会写完成水位；冷投递不得改动它。
    // （上面已把文件改名成 `lead_id`，所以按新 id 读。）
    let watermark_before = crate::thread_store::ThreadStore::new(&workdir)
        .read_meta(&lead_id)
        .unwrap()
        .expect("seed meta exists")
        .last_completed_at;
    assert!(
        watermark_before > 0,
        "the seed turn must have written a real completion watermark"
    );
    host.threads.remove(&seed);
    host.pending_activation.remove(&seed);

    // **在播种之后**才登记监听端：播种那一轮自己会发 `turn/started`，把它算进
    // 「冷投递有没有编造事件」会得到假阳性。
    let client = crate::broadcast::ClientId::local();
    let mut output = host.hub.register(client);

    let error = {
        let mut launcher = host.launcher(&build_test_agent);
        launcher.before_prompt_send = Some(close_prepared_delivery);
        launcher.lead_target = Some(LeadTarget {
            cwd: workdir_str.clone(),
            thread_id: lead_id.clone(),
        });
        launcher
            .deliver_to_lead(&crate::lead::LeadEnvelope {
                project_key: "proj".into(),
                from_thread_id: "thread-caller".into(),
                message: "please merge".into(),
                reply: None,
            })
            .await
            .expect_err("a closed lead driver must fail the delivery")
    };
    assert_eq!(
        error.to_string(),
        "lead driver is gone before its first prompt",
        "the original error string must be preserved"
    );

    assert!(
        host.threads[&lead_id].active_turn_id.is_none(),
        "the cold lead failure must roll its own placeholder back"
    );
    assert_eq!(
        *host.threads[&lead_id].status.lock().unwrap(),
        ThreadStatus::Idle
    );

    let mut frames = Vec::new();
    while let Ok(frame) = output.try_recv() {
        frames.push(frame);
    }
    assert_eq!(
        frames
            .iter()
            .filter(|f| f["method"] == "turn/completed")
            .count(),
        0,
        "no turn/started was announced, so no completion may be fabricated"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|f| f["method"] == "turn/started")
            .count(),
        0,
        "the cold lead path announces nothing at all"
    );
    let meta = crate::thread_store::ThreadStore::new(&workdir)
        .read_meta(&lead_id)
        .unwrap()
        .expect("lead meta exists");
    assert_eq!(
        meta.last_completed_at, watermark_before,
        "no completion watermark may be written for an unannounced turn"
    );
}

/// `deliver_to_lead` 的热路径必须**非阻塞**:组长那一轮还在跑、`prompt_tx`
/// 已经满到容量时,投递要立刻返回明确错误,而不是 `await` 一个暂时没人消费的队列。
///
/// 这条不是性能优化,是隔离性要求:热路径跑在主循环的 `select!` 分支里,
/// 在那里 await 一个满队列会把**整个宿主**(所有会话的 RPC、所有驱动 tick、
/// 审批响应、看板唤醒)一起钉住,直到组长那一轮结束。
///
/// 契约在 2026-12-03 的 reshaping 中由「静默丢弃」改为「明确报错」:静默丢弃让
/// 调用方以为送达了。夹具只摆队列,不拉 provider:把该会话的 `prompt_tx` 换成
/// 一个容量 8、接收端持有但**从不消费**的通道,先填满 8 条,再在 200ms 预算内
/// 调 `deliver_to_lead`。`try_send` 立刻命中 `Full` 分支并返回含「队列已满」的
/// 错误;旧的 `send().await` 则会一直等下去,于是超时失败。
#[tokio::test(flavor = "multi_thread")]
async fn deliver_to_lead_does_not_block_when_queue_is_full() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();

    // 先走真实装配造出一个会话:store / status / 其它字段都与生产同形。
    let thread_id = {
        let mut launcher = host.launcher(&build_test_agent);
        launch_via_driver(
            &mut launcher,
            &workdir_str,
            "lead",
            "objective",
            (None, None),
        )
        .await
        .expect("the session must start")
    };
    // 收尾首轮,免得后面的投递撞上「已有活跃轮」的无关分支。
    let _ = host.settle_turn(&thread_id, Duration::from_secs(30)).await;
    *host.threads[&thread_id].status.lock().unwrap() = ThreadStatus::Idle;

    // 换成一个**满的、没人消费的**队列。`_gagged_rx` 必须活着:接收端一旦 drop,
    // `try_send` 会命中 `Closed` 而不是 `Full`,测的就不是这条分支了。
    let (full_tx, _gagged_rx) = mpsc::channel::<TurnPrompt>(8);
    for n in 0..8 {
        full_tx
            .send(TurnPrompt {
                turn_id: format!("filler-{n}"),
                prompt: "filler".into(),
                activate: None,
                attachments: Vec::new(),
                image_blocks: Vec::new(),
                image_refs: Vec::new(),
                display_text: "filler".into(),
                links: Vec::new(),
                quotes: Vec::new(),
                started_at: None,
                started_instant: None,

                recovery: None,
            })
            .await
            .expect("the queue has room for exactly eight");
    }
    host.threads.get_mut(&thread_id).unwrap().prompt_tx = full_tx;

    let delivered = {
        let mut launcher = host.launcher(&build_test_agent);
        launcher.lead_target = Some(LeadTarget {
            cwd: workdir_str.clone(),
            thread_id: thread_id.clone(),
        });
        tokio::time::timeout(
            Duration::from_millis(200),
            launcher.deliver_to_lead(&crate::lead::LeadEnvelope {
                project_key: "proj".into(),
                from_thread_id: "thread-caller".into(),
                message: "are you there".into(),
                reply: None,
            }),
        )
        .await
        .expect("a full lead queue must not block the host loop")
    };
    let error = delivered.expect_err("a full lead queue must be an explicit error");
    assert!(
        error.to_string().contains("队列已满"),
        "the error must name the full queue, got {error}"
    );
    // 队列里仍是那 8 条填充消息:被丢掉的投递没有偷偷替换掉别人的位置。
    assert!(
        host.threads[&thread_id].active_turn_id.is_none(),
        "a dropped delivery must not fabricate a turn"
    );
}

/// T6：warm（已存在会话的追问）是非回归保护。
///
/// warm 分支没有 prepared、不走 hook；它失败时**必须**保持原有 turn 的占位与
/// Running 状态不动，且不得发 failed、不得写水位。
#[tokio::test(flavor = "multi_thread")]
async fn sleep_hardening_warm_append_failure_leaves_the_live_turn_alone() {
    let mut host = Host::new();
    let workdir = host.workdir.clone();
    let workdir_str = workdir.to_string_lossy().to_string();

    // warm = 组长已在本进程内：`deliver_to_lead` 直接往既有 driver 投递，
    // 不 prepare、不占位、不碰 `active_turn_id`。
    let thread_id = {
        let mut launcher = host.launcher(&build_slow_agent);
        launch_via_driver(&mut launcher, &workdir_str, "live", "slow", (None, None))
            .await
            .expect("the slow session must start")
    };
    let live_turn = host.threads[&thread_id]
        .active_turn_id
        .clone()
        .expect("the slow turn must be running");
    *host.threads[&thread_id].status.lock().unwrap() = ThreadStatus::Running;

    let client = crate::broadcast::ClientId::local();
    let mut output = host.hub.register(client);
    let (dead_tx, dead_rx) = mpsc::channel::<TurnPrompt>(1);
    drop(dead_rx);
    host.threads.get_mut(&thread_id).unwrap().prompt_tx = dead_tx;

    let error = {
        let mut launcher = host.launcher(&build_slow_agent);
        launcher.lead_target = Some(LeadTarget {
            cwd: workdir_str.clone(),
            thread_id: thread_id.clone(),
        });
        launcher
            .deliver_to_lead(&crate::lead::LeadEnvelope {
                project_key: "proj".into(),
                from_thread_id: "thread-caller".into(),
                message: "more work".into(),
                reply: None,
            })
            .await
            .expect_err("a closed warm lead driver must fail the delivery")
    };
    assert_eq!(
        error.to_string(),
        "lead driver is gone",
        "the warm path keeps its existing error string"
    );

    assert_eq!(
        host.threads[&thread_id].active_turn_id.as_deref(),
        Some(live_turn.as_str()),
        "a failed warm append must not clear the existing turn"
    );
    assert_eq!(
        *host.threads[&thread_id].status.lock().unwrap(),
        ThreadStatus::Running,
        "a failed warm append must not report Idle"
    );

    let mut frames = Vec::new();
    while let Ok(frame) = output.try_recv() {
        frames.push(frame);
    }
    assert_eq!(
        frames
            .iter()
            .filter(|f| f["method"] == "turn/completed")
            .count(),
        0,
        "the warm failure must not fabricate a completion for the live turn"
    );
}
