use super::*;

/// 清单为空且无显式注入时，新建会话必须给出可识别的"未配置模型"错误，
/// 而不是拿一个猜测的名字去发请求。
///
/// **必须显式把 `cfg.model` 置空**：`test_config()` 的 model 是
/// `TEST_MODEL`（`test_support.rs:10,57`，非空），默认 Harness 永远不会
/// 触发拦截——那样这个测试会"通过"却什么都没验证。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_reports_a_missing_model_configuration() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.model = String::new();
    let mut h = Harness::with_cfg(cfg).await;
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    // `thread/started` 是同一轮里的广播帧,可能与响应交错;按 id 取。
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["code"], -32027, "got {v}");
    assert_eq!(
        v["error"]["data"]["code"], "model_not_configured",
        "got {v}"
    );
}

/// 整包注入（--model + --api-key）时即使清单为空也必须能开会话：
/// 这条路径不经过清单条目，拦截只能看 `cfg.model` 是否为空。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_accepts_an_explicit_injection_without_a_catalog() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // Harness 本来就注入隔离的 models_path（空清单）；这里只补注入标记。
    cfg.model = "claude-injected".to_string();
    cfg.api_key = "sk-injected".to_string();
    cfg.model_injected = true;
    let mut h = Harness::with_cfg(cfg).await;
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert!(v.get("error").is_none(), "got {v}");
}

#[tokio::test(flavor = "multi_thread")]
async fn config_read_returns_redacted_view() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"config/read","params":{}}"#)
        .await;
    let v = h.read_value().await;
    assert_eq!(v["id"], 2);
    assert_eq!(v["result"]["api_key"], "");
    assert_eq!(v["result"]["model"], "test-model");
    h.shutdown().await;
}

/// `/config` 是「当前会话的配置」，不是 sidecar 进程启动时的快照。
///
/// 桌面端一个 sidecar 服务多个会话：每个会话有自己的 cwd、模型覆盖与权限档。
/// 用进程快照（workdir = sidecar 启动目录、model = 清单默认、yolo = 启动 flag）
/// 回答 `/config`，会在卡片里摊出用户没选过的 provider / 模型 / 工作目录。
#[tokio::test(flavor = "multi_thread")]
async fn config_read_with_thread_id_reports_that_session_config() {
    let dir = tempfile::TempDir::new().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":2,"method":"thread/start",
            "params":{"cwd": cwd.to_string_lossy()}})
        .to_string(),
    )
    .await;
    let started = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(2)))
        .await;
    let thread_id = started["result"]["thread_id"]
        .as_str()
        .expect("thread/start must return a thread id")
        .to_string();

    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":3,"method":"config/read",
            "params":{"threadId": thread_id}})
        .to_string(),
    )
    .await;
    let v = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(3)))
        .await;
    assert_eq!(
        v["result"]["workdir"],
        serde_json::json!(cwd.to_string_lossy()),
        "workdir must be the session's cwd, not the sidecar's startup cwd: {v}"
    );
    assert_eq!(
        v["result"]["model"],
        serde_json::json!(crate::test_support::TEST_MODEL),
        "model must be the session's effective model: {v}"
    );
    assert_eq!(
        v["result"]["yolo"],
        serde_json::json!(false),
        "yolo must be the session's permission mode: {v}"
    );
    h.shutdown().await;
}

/// 换了会话模型后，卡片必须跟着换 —— 这是用户最初看到的错误：
/// 会话跑 HORIZON-DeepSeek，卡片却报进程默认的 claude-sonnet-4。
#[tokio::test(flavor = "multi_thread")]
async fn config_read_follows_the_session_model_override() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"model/upsert","params":{"name":"Session Only","provider":"openai","api_url":"https://llm.example/v1","model":"deepseek-x","api_key":"sk-secret-1234"}}"#,
    )
    .await;
    let v = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(2)))
        .await;
    assert_eq!(v["result"]["ok"], true, "upsert must land: {v}");

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"thread/start","params":{}}"#)
        .await;
    let started = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(3)))
        .await;
    let thread_id = started["result"]["thread_id"]
        .as_str()
        .expect("thread/start must return a thread id")
        .to_string();

    // 运行期切到该条目：这是用户真正会做的动作（模型选择器）。
    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":4,"method":"thread/setModel",
            "params":{"threadId": thread_id, "name":"Session Only"}})
        .to_string(),
    )
    .await;
    let switched = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(4)))
        .await;
    assert_eq!(
        switched["result"]["model"], "deepseek-x",
        "the session must actually run the override: {switched}"
    );

    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":5,"method":"config/read",
            "params":{"threadId": thread_id}})
        .to_string(),
    )
    .await;
    let v = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(5)))
        .await;
    assert_eq!(
        v["result"]["model"], "deepseek-x",
        "card must show the session model: {v}"
    );
    assert_eq!(
        v["result"]["provider"], "openai",
        "card must show the session provider: {v}"
    );
    assert_eq!(
        v["result"]["api_url"], "https://llm.example/v1",
        "card must show the session endpoint: {v}"
    );
    h.shutdown().await;
}

/// 切模型 = 在两轮之间**重建** agent:provider 与 config 换新,而 session `Arc`
/// (以及绑定其上的委派 caller)、工具注册表、审批路径三样必须原样保留。
///
/// 直接驱动**生产函数** `apply_session_command`(与 clear/compact 的测试同款),
/// 才能拿到重建后的 agent 逐一断言这四项保留语义。
#[tokio::test]
async fn set_model_command_rebuilds_with_the_new_model() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r); // 本测试不看 writer 输出
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    // 带工具注册表与审批路径的 agent,模拟真实 thread:重建时都不该被丢。
    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(Arc::new(FakeBash));
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(registry);
    let checker = Arc::new(yi_agent_core::permission::PermissionChecker::new(
        yi_agent_core::permission::PermissionsConfig::default(),
        yi_agent_core::autonomy::YoloSwitch::new(false),
        std::path::PathBuf::from("/tmp/yi-agent-app-server-test"),
        Arc::new(|_cmd: &str| None),
    ));
    // 起点带一个来自**旧条目**的上限：切模型必须重推它，否则新模型会按旧模型
    // 的额度裁图（切到更宽的条目后仍在丢图）。
    let mut config = yi_agent_core::AgentConfig {
        request_max_images: Some(3),
        ..yi_agent_core::AgentConfig::default()
    };
    let (decision_tx, decision_rx) = mpsc::channel::<(u64, Decision)>(16);
    let rx_arc = Arc::new(Mutex::new(decision_rx));
    let mut agent = yi_agent_core::Agent::new(provider.clone(), tools.clone(), config.clone())
        .with_permission(checker.clone(), rx_arc.clone());
    agent
        .session_handle()
        .lock()
        .unwrap()
        .replace_messages(vec![
            yi_agent_core::Message::user("first"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                "reply".into(),
            )]),
        ]);
    let original_handle = agent.session_handle();
    // 宿主把委派 caller 绑到这个 session `Arc`;换成新 Arc 会让 fork 读到被丢弃的记录。
    let caller = yi_agent_subagent::CallerContext::new(original_handle.clone());
    let _keep_decision_tx = decision_tx;

    // 新条目解析出的 cfg:仍是有效的 anthropic 配置,只是 model 与上限换了。
    let mut effective = crate::test_support::test_config();
    effective.model = "switched-model".into();
    effective.model_max_images = Some(10);

    let (reply, answer) = oneshot::channel();
    agent = apply_session_command(
        agent,
        SessionCommand::SetModel {
            effective: Box::new(effective.clone()),
            model_ref: Some("B".into()),
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "thread-set-model-1",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        None,
    )
    .await
    .0;
    answer
        .await
        .expect("the set-model reply channel must be fulfilled")
        .expect("rebuilding against a valid cfg must succeed");

    assert_eq!(
        agent.config().model,
        "switched-model",
        "the rebuilt agent must run the newly selected model"
    );
    assert!(
        Arc::ptr_eq(&original_handle, &agent.session_handle()),
        "the rebuild must reuse the session Arc, not swap in a new one"
    );
    assert_eq!(
        agent.session().messages().len(),
        2,
        "the rebuild must preserve the session history"
    );
    assert_eq!(
        caller.snapshot().expect("the caller stays bound"),
        agent.session().messages().to_vec(),
        "the bound caller must still read the rebuilt agent's live transcript"
    );
    let kept_tools = agent.tools();
    assert!(
        Arc::ptr_eq(&kept_tools, &tools),
        "the rebuild must keep the very same tool registry"
    );
    assert!(
        kept_tools.names().iter().any(|name| name == "bash"),
        "the preserved registry must still hold its tools"
    );
    let kept_checker = agent
        .permission_checker()
        .expect("the rebuild must re-attach the permission checker");
    assert!(
        Arc::ptr_eq(&kept_checker, &checker),
        "the rebuild must keep the approval checker"
    );
    let kept_rx = agent
        .decision_rx()
        .expect("the rebuild must re-attach the decision channel");
    assert!(
        Arc::ptr_eq(&kept_rx, &rx_arc),
        "the rebuild must keep the decision channel"
    );

    assert_eq!(
        agent.config().request_max_images,
        Some(10),
        "the rebuild must re-derive the image cap from the new entry, not keep the old one"
    );

    assert!(
        turn_rx.try_recv().is_err(),
        "a session command with no turn must not report a turn as finished"
    );
}

/// 切 effort = 在两轮之间**重建** agent：只换 `gen_params.reasoning_effort`，
/// provider 原样复用（effort 不烤进 URL/key）。session `Arc`、工具注册表、
/// 审批路径三样必须原样保留（与 SetModel 同款重建语义）。
#[tokio::test]
async fn set_reasoning_effort_command_rebuilds_without_a_new_provider() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut config = yi_agent_core::AgentConfig::default();
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r); // 本测试不看 writer 输出
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(Arc::new(FakeBash));
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(registry);
    let checker = Arc::new(yi_agent_core::permission::PermissionChecker::new(
        yi_agent_core::permission::PermissionsConfig::default(),
        yi_agent_core::autonomy::YoloSwitch::new(false),
        std::path::PathBuf::from("/tmp/yi-agent-app-server-test"),
        Arc::new(|_cmd: &str| None),
    ));
    let (decision_tx, decision_rx) = mpsc::channel::<(u64, Decision)>(16);
    let rx_arc = Arc::new(Mutex::new(decision_rx));
    let mut agent = yi_agent_core::Agent::new(provider.clone(), tools.clone(), config.clone())
        .with_permission(checker.clone(), rx_arc.clone());
    let original_handle = agent.session_handle();
    let _keep_decision_tx = decision_tx;
    assert_eq!(
        agent.config().gen_params.reasoning_effort,
        None,
        "the fixture starts with no effort"
    );

    let (reply, answer) = oneshot::channel();
    agent = apply_session_command(
        agent,
        SessionCommand::SetReasoningEffort {
            effort: Some("high".into()),
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "thread-set-effort-1",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        None,
    )
    .await
    .0;
    answer
        .await
        .expect("the set-effort reply channel must be fulfilled")
        .expect("rebuilding with a valid effort must succeed");

    assert_eq!(
        agent.config().gen_params.reasoning_effort.as_deref(),
        Some("high"),
        "the rebuilt agent must run the newly selected effort"
    );
    assert!(
        Arc::ptr_eq(&original_handle, &agent.session_handle()),
        "the rebuild must reuse the session Arc, not swap in a new one"
    );
    let kept_tools = agent.tools();
    assert!(
        Arc::ptr_eq(&kept_tools, &tools),
        "the rebuild must keep the very same tool registry"
    );
    let kept_checker = agent
        .permission_checker()
        .expect("the rebuild must re-attach the permission checker");
    assert!(
        Arc::ptr_eq(&kept_checker, &checker),
        "the rebuild must keep the approval checker"
    );
    let kept_rx = agent
        .decision_rx()
        .expect("the rebuild must re-attach the decision channel");
    assert!(
        Arc::ptr_eq(&kept_rx, &rx_arc),
        "the rebuild must keep the decision channel"
    );
    assert!(
        turn_rx.try_recv().is_err(),
        "a session command with no turn must not report a turn as finished"
    );
}

/// 探测出的图片张数上限到了 = 在两轮之间**重建** agent：只换
/// `request_max_images`，provider 原样复用（上限不烤进 URL/key/model）。
///
/// 这条命令刻意没有回执——它由后台探测任务投递，没有调用方在等结果。所以这里
/// 只能断言「返回 `Ok`」，不能像 effort 那条去 await 一个 reply channel。
#[tokio::test]
async fn a_hot_image_limit_command_rebuilds_with_only_the_cap_changed() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    // 起点取 `None`（未探测）：若实现漏了赋值，断言会停在 `None` 上而失败，
    // 不会因为 fixture 自带一个值而蒙对。
    let mut config = yi_agent_core::AgentConfig {
        request_max_images: None,
        ..yi_agent_core::AgentConfig::default()
    };
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r); // 本测试不看 writer 输出
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(Arc::new(FakeBash));
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(registry);
    let checker = Arc::new(yi_agent_core::permission::PermissionChecker::new(
        yi_agent_core::permission::PermissionsConfig::default(),
        yi_agent_core::autonomy::YoloSwitch::new(false),
        std::path::PathBuf::from("/tmp/yi-agent-app-server-test"),
        Arc::new(|_cmd: &str| None),
    ));
    let (decision_tx, decision_rx) = mpsc::channel::<(u64, Decision)>(16);
    let rx_arc = Arc::new(Mutex::new(decision_rx));
    let agent = yi_agent_core::Agent::new(provider.clone(), tools.clone(), config.clone())
        .with_permission(checker.clone(), rx_arc.clone());
    let original_handle = agent.session_handle();
    let _keep_decision_tx = decision_tx;
    assert_eq!(
        agent.config().request_max_images,
        None,
        "the fixture starts with no probed cap"
    );
    // 记下与上限无关的字段，事后要断言它们没被顺手改掉。
    let model_before = agent.config().model.clone();
    let soft_before = agent.config().request_body_soft_limit;
    let hard_before = agent.config().request_body_hard_limit;

    let (agent, result) = apply_session_command(
        agent,
        SessionCommand::HotApplyImageLimit { max_images: 10 },
        &mut provider,
        &mut config,
        &store,
        "thread-hot-image-limit-1",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        None,
    )
    .await;

    assert!(
        result.is_ok(),
        "a hot image limit must not report an error: {result:?}"
    );
    assert_eq!(
        agent.config().request_max_images,
        Some(10),
        "the rebuilt agent must run under the probed cap"
    );
    // 上限是唯一该变的字段：重建顺手改掉别的设置会静默重置用户配置。
    assert_eq!(
        agent.config().model,
        model_before,
        "the rebuild must not touch the model"
    );
    assert_eq!(
        agent.config().request_body_soft_limit,
        soft_before,
        "the rebuild must not touch the byte budget"
    );
    assert_eq!(
        agent.config().request_body_hard_limit,
        hard_before,
        "the rebuild must not touch the byte budget"
    );
    // 三样必须原样保留，与 SetReasoningEffort 的重建语义一致。
    assert!(
        Arc::ptr_eq(&original_handle, &agent.session_handle()),
        "the rebuild must reuse the session Arc, not swap in a new one"
    );
    assert!(
        Arc::ptr_eq(&agent.tools(), &tools),
        "the rebuild must keep the very same tool registry"
    );
    assert!(
        Arc::ptr_eq(
            &agent
                .permission_checker()
                .expect("the rebuild must re-attach the permission checker"),
            &checker
        ),
        "the rebuild must keep the approval checker"
    );
    assert!(
        agent.decision_rx().is_some(),
        "the rebuild must keep the decision channel"
    );
    assert!(
        turn_rx.try_recv().is_err(),
        "a hot apply must not report a turn as finished"
    );
}

/// provider 构造失败时(如未授权的 provider 名):回执 `Err`,且**原 agent 原样保留**,
/// 绝不留下半重建状态(沿用既有重建的原子性)。
#[tokio::test]
async fn set_model_command_keeps_the_agent_when_the_provider_fails() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut config = yi_agent_core::AgentConfig::default();
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    agent
        .session_handle()
        .lock()
        .unwrap()
        .push(yi_agent_core::Message::user("keep-me"));
    let original_handle = agent.session_handle();

    let mut broken = crate::test_support::test_config();
    broken.provider = "not-a-provider".into();
    broken.model = "switched-model".into();

    let (reply, answer) = oneshot::channel();
    agent = apply_session_command(
        agent,
        SessionCommand::SetModel {
            effective: Box::new(broken),
            model_ref: Some("B".into()),
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "thread-set-model-fail",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        None,
    )
    .await
    .0;
    let error = answer
        .await
        .expect("the set-model reply channel must be fulfilled")
        .expect_err("an unknown provider must fail the rebuild");
    assert!(
        error.contains("not-a-provider"),
        "the error must name the offending provider: {error}"
    );
    assert_eq!(
        agent.config().model,
        config.model,
        "a failed switch must leave the old model in place"
    );
    assert!(
        Arc::ptr_eq(&original_handle, &agent.session_handle()),
        "a failed switch must leave the session Arc untouched"
    );
    assert_eq!(
        agent.session().messages().len(),
        1,
        "a failed switch must not disturb the session history"
    );
}

/// 空闲 driver(没有 turn 在跑)也必须在有限时间内响应 `SetModel`,且不把它弄停、
/// 不为无 turn 的命令发 Finished——与既有 clear/compact 空闲命令路径同款。
#[tokio::test(flavor = "multi_thread")]
async fn idle_driver_serves_a_set_model_command_without_a_new_turn() {
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, client) = test_hub(server_w);

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(8);
    let (session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    // prompt_tx 保住不 drop:driver 应停在 idle,而不是因 prompt_rx 关闭退出。
    let _keep_prompt_tx = prompt_tx;

    let built = build_test_agent(
        None,
        std::path::Path::new("/tmp"),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();

    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-idle-setmodel".into(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: None,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(5),
            perm_seq: Arc::new(AtomicU64::new(0)),
            catalog: None,
            store,
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: std::env::temp_dir(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
        },
        runtime: DriverRuntime {
            agent: built.agent,
            provider: built.provider,
            config: built.config,
        },
    }));

    let mut effective = crate::test_support::test_config();
    effective.model = "switched-model".into();
    let (reply, answer) = oneshot::channel();
    session_tx
        .send(SessionCommand::SetModel {
            effective: Box::new(effective),
            model_ref: Some("B".into()),
            reply,
        })
        .await
        .unwrap();

    let result = tokio::time::timeout(EVENT_WAIT, answer)
        .await
        .expect("an idle driver must service SetModel without a new turn")
        .expect("the reply channel must be fulfilled");
    assert_eq!(result, Ok(()), "a valid cfg must rebuild successfully");

    // driver 仍在运行(命令不该把它弄停)。
    assert!(!handle.is_finished());
    handle.abort();
    assert!(
        turn_rx.try_recv().is_err(),
        "a command with no turn must not report a turn as finished"
    );
}

/// `mcp/set` 改用户的持久配置,必须 Control;只读客户端只能看不能改。
#[tokio::test(flavor = "multi_thread")]
async fn an_observe_client_may_not_write_mcp_config() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":9,"method":"mcp/set","params":{"scope":"master","enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 9).await;
    assert_eq!(v["error"]["code"], -32014, "Observe 客户端必须被拒: {v}");
    h.shutdown().await;
}

/// 反例:Control 客户端(手机)能改——门禁只挡最低档,不是挡所有人。
#[tokio::test(flavor = "multi_thread")]
async fn a_control_client_may_write_mcp_config() {
    let mut h = Harness::with_scope(Scope::Control).await;
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":9,"method":"mcp/set","params":{"scope":"master","enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 9).await;
    // 该 harness 的 workdir 下没有 mcp.json,故这里是业务错误而非权限错误:
    // 关键是它**没有**被判 -32014。
    assert_ne!(
        v["error"]["code"], -32014,
        "Control 客户端不该被判权限不足: {v}"
    );
    h.shutdown().await;
}

/// `model/list` 走宿主 dispatch 时也不回传明文 key:证明接线用的是注入的
/// 隔离清单路径,而非开发者真实的 `~/.yi-agent/models.json`。
#[tokio::test(flavor = "multi_thread")]
async fn model_list_over_dispatch_masks_the_key() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":9,"method":"model/upsert","params":{"name":"A","provider":"anthropic","api_url":"https://a","model":"m","api_key":"sk-secret-1234"}}"#,
    )
    .await;
    let v = read_response(&mut h, 9).await;
    assert_eq!(v["result"]["ok"], true, "upsert must land: {v}");

    h.send(r#"{"jsonrpc":"2.0","id":10,"method":"model/list","params":{}}"#)
        .await;
    let v = read_response(&mut h, 10).await;
    let text = v.to_string();
    assert!(
        !text.contains("sk-secret-1234"),
        "the raw key must never cross the wire: {text}"
    );
    assert_eq!(v["result"]["models"][0]["has_key"], true);
    assert_eq!(v["result"]["models"][0]["api_key_masked"], "••••1234");

    // An unknown default is the structured `model_not_found`, over the wire too.
    h.send(r#"{"jsonrpc":"2.0","id":11,"method":"model/setDefault","params":{"name":"nope"}}"#)
        .await;
    let v = read_response(&mut h, 11).await;
    assert_eq!(v["error"]["code"], -32025);
    assert_eq!(v["error"]["data"]["code"], "model_not_found");
    h.shutdown().await;
}

/// `model/probe` 的后台探测：先回 `started`，完成后把权威能力写进清单并广播。
///
/// 上游用 wiremock 模拟「所有档位都接受」。断言两条主线：
/// 1. 响应立即返回（不阻塞 30s 的探测）；
/// 2. `model/capabilitiesChanged` 带上的正是落盘后的能力。
#[tokio::test(flavor = "multi_thread")]
async fn model_probe_records_capabilities_and_broadcasts_them() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/chat/completions"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
        .mount(&server)
        .await;

    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"model/upsert","params":{{"name":"A","provider":"openai","api_url":"{}","model":"m","api_key":"k","api_style":"chat"}}}}"#,
        server.uri()
    ))
    .await;
    assert_eq!(read_response(&mut h, 9).await["result"]["ok"], true);

    // upsert 已经自动起了一轮探测；先收下它的结果，再测显式触发的那一轮
    // （否则显式请求会被去重表判成重复，测不到 `started:true` 这条路径）。
    let first = read_notification(&mut h, "model/capabilitiesChanged").await;
    assert_eq!(first["params"]["name"], "A");

    h.send(r#"{"jsonrpc":"2.0","id":10,"method":"model/probe","params":{"name":"A"}}"#)
        .await;
    let v = read_response(&mut h, 10).await;
    assert_eq!(v["result"]["started"], true, "probe must start: {v}");

    let n = read_notification(&mut h, "model/capabilitiesChanged").await;
    assert_eq!(n["params"]["name"], "A");
    assert_eq!(
        n["params"]["reasoning_capabilities"]["chat"]["supported"],
        serde_json::json!(["none", "minimal", "low", "medium", "high", "xhigh", "max"]),
        "the broadcast must carry the persisted result: {n}"
    );

    // 落盘一致：`model/list` 读到的就是广播出去的那份。
    h.send(r#"{"jsonrpc":"2.0","id":11,"method":"model/list","params":{}}"#)
        .await;
    let v = read_response(&mut h, 11).await;
    assert_eq!(
        v["result"]["models"][0]["reasoning_capabilities"]["chat"]["supported"],
        serde_json::json!(["none", "minimal", "low", "medium", "high", "xhigh", "max"]),
        "persisted capabilities must match the broadcast: {v}"
    );
    h.shutdown().await;
}

/// 同名条目的探测不得并发跑两轮：第二次请求直接回 `started:false`。
#[tokio::test(flavor = "multi_thread")]
async fn model_probe_is_deduplicated_while_one_is_running() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(150))
                .set_body_string("data: [DONE]\n\n"),
        )
        .mount(&server)
        .await;

    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"model/upsert","params":{{"name":"A","provider":"openai","api_url":"{}","model":"m","api_key":"k","api_style":"chat"}}}}"#,
        server.uri()
    ))
    .await;
    assert_eq!(read_response(&mut h, 9).await["result"]["ok"], true);

    // upsert 自动起的那一轮先跑完，去重表才会空出来。
    read_notification(&mut h, "model/capabilitiesChanged").await;

    h.send(r#"{"jsonrpc":"2.0","id":10,"method":"model/probe","params":{"name":"A"}}"#)
        .await;
    h.send(r#"{"jsonrpc":"2.0","id":11,"method":"model/probe","params":{"name":"A"}}"#)
        .await;
    let first = read_response(&mut h, 10).await;
    let second = read_response(&mut h, 11).await;
    assert_eq!(first["result"]["started"], true, "{first}");
    assert_eq!(
        second["result"]["started"], false,
        "a second concurrent probe must be rejected: {second}"
    );

    // 让这一轮跑完，避免 harness 结束时留下悬挂任务。
    read_notification(&mut h, "model/capabilitiesChanged").await;
    h.shutdown().await;
}

/// 探测未知条目回结构化 `model_not_found`，不是内部错误。
#[tokio::test(flavor = "multi_thread")]
async fn model_probe_on_an_unknown_entry_is_a_structured_error() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":9,"method":"model/probe","params":{"name":"nope"}}"#)
        .await;
    let v = read_response(&mut h, 9).await;
    assert_eq!(v["error"]["data"]["code"], "model_not_found", "{v}");
    h.shutdown().await;
}

/// 探测只读叠加层 `magpie.models.json` 条目立即回 `invalid_model`，不发起后台探测。
#[tokio::test(flavor = "multi_thread")]
async fn model_probe_on_a_magpie_overlay_entry_is_rejected_immediately() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    let overlay = h._models_dir.path().join("magpie.models.json");
    std::fs::write(
        &overlay,
        r#"{"models":[{"name":"magpie/deepseek/pro","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"deepseek/pro","api_key":"k-magpie"}]}"#,
    )
    .unwrap();
    h.send(r#"{"jsonrpc":"2.0","id":10,"method":"model/probe","params":{"name":"magpie/deepseek/pro"}}"#)
        .await;
    let v = read_response(&mut h, 10).await;
    assert_eq!(v["error"]["data"]["code"], "invalid_model", "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("magpie.models.json"),
        "{v}"
    );
    h.shutdown().await;
}

/// 只改密钥不触发重测：能力与连接字段都未变，重测是纯浪费。
#[tokio::test(flavor = "multi_thread")]
async fn an_upsert_that_only_changes_the_key_does_not_reprobe() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/chat/completions"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
        .mount(&server)
        .await;

    let mut h = Harness::new();
    initialize(&mut h).await;
    let upsert = |id: u64, key: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"model/upsert","params":{{"name":"A","provider":"openai","api_url":"{}","model":"m","api_key":"{key}","api_style":"chat"}}}}"#,
            server.uri()
        )
    };
    h.send(&upsert(9, "k1")).await;
    assert_eq!(read_response(&mut h, 9).await["result"]["ok"], true);
    read_notification(&mut h, "model/capabilitiesChanged").await;

    h.send(&upsert(10, "k2")).await;
    assert_eq!(read_response(&mut h, 10).await["result"]["ok"], true);
    // 短窗口负等待：不该有第二轮探测广播。
    assert!(
        h.try_read_value(Duration::from_millis(600))
            .await
            .map(|v| v.get("method").and_then(|m| m.as_str()) != Some("model/capabilitiesChanged"))
            .unwrap_or(true),
        "changing only the key must not re-probe"
    );
    h.shutdown().await;
}

/// An `Observe`-only client may read the (masked) catalog but must be refused
/// every write. Production stdio is `Admin`; a paired phone defaults to
/// `Control`, which is *allowed* to write, so this uses the lowest tier.
#[tokio::test(flavor = "multi_thread")]
async fn an_observe_client_may_list_but_not_write_models() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":9,"method":"model/list","params":{}}"#)
        .await;
    let v = read_response(&mut h, 9).await;
    assert!(
        v["result"]["models"].is_array(),
        "Observe may read the masked catalog: {v}"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":10,"method":"model/upsert","params":{"name":"A","provider":"anthropic","api_url":"https://a","model":"m","api_key":"k"}}"#,
    )
    .await;
    let v = read_response(&mut h, 10).await;
    assert_eq!(
        v["error"]["code"], -32014,
        "writes require Control, Observe must be refused: {v}"
    );
    h.shutdown().await;
}

/// `websearch/get` 只读盘且只回掩码,`Observe` 即可;`set` / `test` 触及密钥,
/// 必须 `Control` —— 与 `model/*` 同一档位划分。
#[tokio::test(flavor = "multi_thread")]
async fn an_observe_client_may_read_websearch_but_not_write_it() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":20,"method":"websearch/get","params":{}}"#)
        .await;
    let v = read_response(&mut h, 20).await;
    assert!(
        v["result"]["engines"]["bocha"].is_object(),
        "Observe may read the masked config: {v}"
    );

    h.send(r#"{"jsonrpc":"2.0","id":21,"method":"websearch/set","params":{"enabled":false}}"#)
        .await;
    let v = read_response(&mut h, 21).await;
    assert_eq!(
        v["error"]["code"], -32014,
        "writes require Control, Observe must be refused: {v}"
    );

    h.send(r#"{"jsonrpc":"2.0","id":22,"method":"websearch/test","params":{}}"#)
        .await;
    let v = read_response(&mut h, 22).await;
    assert_eq!(
        v["error"]["code"], -32014,
        "connection tests touch the key, so they require Control: {v}"
    );
    h.shutdown().await;
}

/// `onboarding/status` 只读,`Observe` 即可:空白机器上「需要引导」且未 dismiss。
#[tokio::test(flavor = "multi_thread")]
async fn onboarding_status_is_readable_and_reports_needed() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"onboarding/status","params":{}}"#)
        .await;
    let v = h.read_value().await;
    assert_eq!(v["id"], 2);
    assert_eq!(v["result"]["needed"], true, "got {v}");
    assert_eq!(v["result"]["dismissed"], false, "got {v}");
}

/// `onboarding/apply` 在连接测试失败时必须零写入并给出稳定错误码。
#[tokio::test(flavor = "multi_thread")]
async fn onboarding_apply_refuses_when_the_probe_fails() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    // 端口 1 上没有监听者:连接被立即拒绝,不会等满 15s 超时。
    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"onboarding/apply","params":{"provider":"anthropic","model":"m","api_url":"http://127.0.0.1:1","api_key":"k"}}"#,
    )
    .await;
    let v = h.read_value().await;
    assert_eq!(v["error"]["data"]["code"], "model_test_failed", "got {v}");
    assert_eq!(v["error"]["code"], -32602, "got {v}");

    // 清单没有被写进去,状态仍是 needed。
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"onboarding/status","params":{}}"#)
        .await;
    let v = h.read_value().await;
    assert_eq!(v["result"]["needed"], true, "got {v}");
}

/// `onboarding/apply` 只落清单(不再写 `.env`);探测通过后 `status` 立刻翻成 ready。
#[tokio::test(flavor = "multi_thread")]
async fn onboarding_apply_lands_the_catalog_after_a_passing_probe() {
    let server = anthropic_sse_server().await;
    let mut h = Harness::new();
    initialize(&mut h).await;
    let req = serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"onboarding/apply",
        "params":{"provider":"anthropic","model":"m","api_url":server.uri(),"api_key":"sk-x"}
    });
    h.send(&req.to_string()).await;
    let v = h.read_value().await;
    assert_eq!(v["result"]["ok"], true, "got {v}");
    assert!(v["result"].get("name").is_some(), "got {v}");
    assert!(v["result"].get("env_written").is_none(), "got {v}");
    assert!(v["result"].get("imported").is_none(), "got {v}");

    // 状态随即翻成 ready。
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"onboarding/status","params":{}}"#)
        .await;
    let v = h.read_value().await;
    assert_eq!(v["result"]["needed"], false, "got {v}");
}

/// `onboarding/test` 用注入的临时 provider 真发一次最小请求。桩必须回
/// **SSE** 流(`text/event-stream`)——provider 消费的是流,不是一次性 JSON。
#[tokio::test(flavor = "multi_thread")]
async fn onboarding_test_probes_the_endpoint() {
    let server = anthropic_sse_server().await;

    let mut h = Harness::new();
    initialize(&mut h).await;
    let req = serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"onboarding/test",
        "params":{"provider":"anthropic","model":"m",
                  "api_url": server.uri(), "api_key":"sk-x"}
    });
    h.send(&req.to_string()).await;
    let v = h.read_value().await;
    assert_eq!(v["result"]["ok"], true, "got {v}");
}

/// `onboarding/apply` 是写操作:最低权 `Observe` 必须被拒(-32014)。
#[tokio::test(flavor = "multi_thread")]
async fn an_observe_client_cannot_apply_onboarding() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"onboarding/apply","params":{"provider":"openai","model":"m","api_url":"","api_key":"k"}}"#,
    )
    .await;
    let v = h.read_value().await;
    assert_eq!(v["error"]["code"], -32014, "got {v}");
}

/// `thread/setModel` 必须落盘 `model_ref` 与解析出的生效串,并在响应里回生效串;
/// 之后 `thread/resume` 从盘上读回的 meta 与之一致。
#[tokio::test(flavor = "multi_thread")]
async fn thread_set_model_persists_and_reports_the_effective_model() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    initialize(&mut h).await;
    assert_eq!(
        upsert_model(&mut h, 10, "A", "anthropic", "model-a").await["result"]["ok"],
        true
    );
    assert_eq!(
        upsert_model(&mut h, 11, "B", "openai", "model-b").await["result"]["ok"],
        true
    );
    h.send(r#"{"jsonrpc":"2.0","id":12,"method":"model/setDefault","params":{"name":"A"}}"#)
        .await;
    assert_eq!(read_response(&mut h, 12).await["result"]["ok"], true);

    let tid = start_thread(&mut h).await;

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setModel","params":{{"threadId":"{tid}","name":"B"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 20).await;
    assert_eq!(v["result"]["ok"], true, "setModel must succeed: {v}");
    assert_eq!(
        v["result"]["model"], "model-b",
        "the response must report the resolved effective model string: {v}"
    );

    // resume 从盘上回放:meta 必须已带 ref 与生效串。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":21,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let _ = read_response(&mut h, 21).await;

    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("setModel must persist meta");
    assert_eq!(loaded.meta.model_ref.as_deref(), Some("B"));
    assert_eq!(loaded.meta.model, "model-b");
    h.shutdown().await;
}

/// `thread/setModel` 的 `name: null` 清除覆盖:meta 的 `model_ref` 归 `None`,
/// 生效串回落到清单全局默认(A)。
#[tokio::test(flavor = "multi_thread")]
async fn thread_set_model_to_null_clears_the_override() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    initialize(&mut h).await;
    upsert_model(&mut h, 10, "A", "anthropic", "model-a").await;
    upsert_model(&mut h, 11, "B", "openai", "model-b").await;
    h.send(r#"{"jsonrpc":"2.0","id":12,"method":"model/setDefault","params":{"name":"A"}}"#)
        .await;
    read_response(&mut h, 12).await;

    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setModel","params":{{"threadId":"{tid}","name":"B"}}}}"#
    ))
    .await;
    assert_eq!(
        read_response(&mut h, 20).await["result"]["model"],
        "model-b"
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":21,"method":"thread/setModel","params":{{"threadId":"{tid}","name":null}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 21).await;
    assert_eq!(v["result"]["ok"], true, "clearing must succeed: {v}");
    assert_eq!(v["result"]["model"], "model-a");

    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .unwrap()
        .expect("thread persists");
    assert_eq!(loaded.meta.model_ref, None, "the override must be cleared");
    assert_eq!(loaded.meta.model, "model-a");
    h.shutdown().await;
}

/// 未知的显示名必须回 `model_not_found`,且**零副作用**:meta 不变、会话不中断
/// (随后一次合法的 setModel 仍能成功)。
#[tokio::test(flavor = "multi_thread")]
async fn thread_set_model_to_unknown_name_is_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    initialize(&mut h).await;
    upsert_model(&mut h, 10, "A", "anthropic", "model-a").await;
    h.send(r#"{"jsonrpc":"2.0","id":11,"method":"model/setDefault","params":{"name":"A"}}"#)
        .await;
    read_response(&mut h, 11).await;

    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setModel","params":{{"threadId":"{tid}","name":"nope"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 20).await;
    assert_eq!(
        v["error"]["code"], -32025,
        "unknown name → model_not_found: {v}"
    );
    assert_eq!(v["error"]["data"]["code"], "model_not_found");

    // 零副作用:meta 原样(仍无覆盖、生效串仍是 cfg 兜底)。
    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .unwrap()
        .expect("thread persists");
    assert_eq!(loaded.meta.model_ref, None);
    assert_eq!(loaded.meta.model, "test-model");

    // 会话未被拒绝的请求打断:随后一次合法 setModel 仍成功。
    upsert_model(&mut h, 21, "B", "openai", "model-b").await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":22,"method":"thread/setModel","params":{{"threadId":"{tid}","name":"B"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 22).await;
    assert_eq!(
        v["result"]["model"], "model-b",
        "the session must stay usable: {v}"
    );
    h.shutdown().await;
}

/// `thread/setReasoningEffort` 必须落盘 meta 的 `reasoning_effort` 并广播
/// `thread/reasoningEffortChanged`(跨客户端同步 effort 控件的唯一通道)。
/// 形状照 `thread_set_model_persists_and_reports_the_effective_model`。
#[tokio::test(flavor = "multi_thread")]
async fn thread_set_reasoning_effort_persists_and_broadcasts() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;
    // 只订阅这一个 thread:内容层/列表层的过滤都不能把它挡掉
    // (effort 变更必须像 modelChanged 一样恒推)。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"thread/subscribe","params":{{"threadIds":["{tid}"]}}}}"#
    ))
    .await;
    assert_eq!(
        read_response(&mut h, 9).await["result"]["subscribed"][0].as_str(),
        Some(tid.as_str())
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setReasoningEffort","params":{{"threadId":"{tid}","effort":"high"}}}}"#
    ))
    .await;

    // 响应与广播都在流上,顺序不保证;分别收敛。
    let mut response: Option<serde_json::Value> = None;
    let mut changed: Option<serde_json::Value> = None;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(20)) {
            response = Some(v);
        } else if v.get("method").and_then(|m| m.as_str()) == Some("thread/reasoningEffortChanged")
        {
            changed = Some(v);
        }
        if response.is_some() && changed.is_some() {
            break;
        }
    }
    let response = response.expect("setReasoningEffort must respond");
    assert_eq!(response["result"]["ok"], true, "got {response}");
    assert_eq!(
        response["result"]["effort"], "high",
        "the response must echo the applied effort: {response}"
    );
    let changed = changed.expect("must broadcast thread/reasoningEffortChanged");
    assert_eq!(changed["params"]["thread_id"].as_str(), Some(tid.as_str()));
    assert_eq!(changed["params"]["effort"].as_str(), Some("high"));

    // 落盘:resume 走的正是这份 meta。
    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("setReasoningEffort must persist meta");
    assert_eq!(loaded.meta.reasoning_effort.as_deref(), Some("high"));
    h.shutdown().await;
}

/// 能力可信时不支持的档位必须被拒，且零副作用（不落盘、不广播）。
#[tokio::test(flavor = "multi_thread")]
async fn set_reasoning_effort_rejects_a_tier_the_model_does_not_support() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;
    seed_capabilities(
        &h._models_dir.path().join("models.json"),
        "L",
        &["low", "medium"],
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setReasoningEffort","params":{{"threadId":"{tid}","effort":"high"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 20).await;
    assert_eq!(v["error"]["code"], -32602, "got {v}");
    let message = v["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("low, medium"),
        "the error must name what IS supported: {message}"
    );

    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("thread persists");
    assert_eq!(
        loaded.meta.reasoning_effort, None,
        "a rejected tier must not be persisted"
    );
    h.shutdown().await;
}

/// 能力可信且档位在列表内：正常落盘。
#[tokio::test(flavor = "multi_thread")]
async fn set_reasoning_effort_accepts_a_supported_tier() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;
    seed_capabilities(
        &h._models_dir.path().join("models.json"),
        "L",
        &["low", "medium"],
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setReasoningEffort","params":{{"threadId":"{tid}","effort":"medium"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 20).await;
    assert_eq!(v["result"]["ok"], true, "got {v}");

    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("thread persists");
    assert_eq!(loaded.meta.reasoning_effort.as_deref(), Some("medium"));
    h.shutdown().await;
}

/// 能力未知（没有探测记录）时保持宽松：七档仍然都能设。
#[tokio::test(flavor = "multi_thread")]
async fn set_reasoning_effort_stays_permissive_when_capabilities_are_unknown() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setReasoningEffort","params":{{"threadId":"{tid}","effort":"max"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 20).await;
    assert_eq!(v["result"]["ok"], true, "got {v}");
    h.shutdown().await;
}

/// 与 `thread/setModel` 同档:切 effort 会改推理行为(计费/能力面),
/// `Observe` 客户端必须被拒 `-32014`。
#[tokio::test(flavor = "multi_thread")]
async fn an_observe_client_cannot_set_reasoning_effort() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":20,"method":"thread/setReasoningEffort","params":{"threadId":"t1","effort":"high"}}"#,
    )
    .await;
    let v = h.read_value().await;
    assert_eq!(v["error"]["code"], -32014, "got {v}");
    h.shutdown().await;
}

/// 档位必须在七档白名单内:非法值 `-32602`,且**零副作用**(不落盘、不广播)。
#[tokio::test(flavor = "multi_thread")]
async fn invalid_effort_value_is_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setReasoningEffort","params":{{"threadId":"{tid}","effort":"bogus"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 20).await;
    assert_eq!(v["error"]["code"], -32602, "got {v}");

    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("thread persists");
    assert_eq!(
        loaded.meta.reasoning_effort, None,
        "rejection must not write"
    );
    h.shutdown().await;
}

/// Design §11: `thread/list` 必须暴露会话选中的清单条目显示名(`model_ref`),
/// 供客户端回显;无覆盖的会话该字段为 `null`(跟随全局默认)。
#[tokio::test(flavor = "multi_thread")]
async fn thread_list_exposes_model_ref_override_and_null() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let factory = production_factory(cfg.clone(), test_theme(), fixed_watcher(test_catalog()));
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // 一个带覆盖(B)、一个无覆盖(null＝跟随清单全局默认 A)。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{"modelRef":"B"}}"#)
        .await;
    let tid_override = read_thread_start_response(&mut h, 2).await;
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"thread/start","params":{}}"#)
        .await;
    let tid_default = read_thread_start_response(&mut h, 3).await;

    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"thread/list","params":{}}"#)
        .await;
    let mut listed = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            listed = Some(v);
            break;
        }
    }
    let v = listed.expect("thread/list must respond");
    let threads = v["result"]["threads"].as_array().unwrap();
    let find = |id: &str| {
        threads
            .iter()
            .find(|t| t["thread_id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("thread {id} must be listed: {v}"))
    };
    assert_eq!(
        find(&tid_override)["model_ref"],
        "B",
        "an overridden session must expose its selected display name: {v}"
    );
    assert!(
        find(&tid_default)["model_ref"].is_null(),
        "a session without an override must expose null: {v}"
    );
    h.shutdown().await;
}

/// `settings/read` 经真实 dispatch 路径可达：每个字段都带 `value` 与 `default`，
/// 未设置的字段 `value` 为 null（而不是默认值）。
#[tokio::test(flavor = "multi_thread")]
async fn settings_read_over_rpc_reports_unset_fields_as_null() {
    let mut h = Harness::new();
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;

    let fields = v["result"]["fields"].as_array().expect("fields array");
    assert!(!fields.is_empty(), "the field list must not be empty");

    let max_turns = fields
        .iter()
        .find(|f| f["key"] == "agent.max_turns")
        .expect("agent.max_turns must be listed");
    assert_eq!(max_turns["default"], "5000");
    assert!(
        max_turns["value"].is_null(),
        "a fresh instance has nothing set: {max_turns}"
    );

    let ratio = fields
        .iter()
        .find(|f| f["key"] == "compact.ratio")
        .expect("compact.ratio must be listed");
    assert_eq!(ratio["default"], "80");

    let sandbox = fields
        .iter()
        .find(|f| f["key"] == "startup.sandbox")
        .expect("startup.sandbox must be listed");
    assert_eq!(sandbox["type"], "select");
    assert!(
        sandbox["options"]
            .as_array()
            .is_some_and(|options| options.contains(&serde_json::json!("workspace-write"))),
        "the select must carry its options: {sandbox}"
    );

    assert!(
        v["result"]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("settings.json")),
        "the response must report where the file lives: {v}"
    );
}

/// `settings/write` 落盘后可被 `settings/read` 读回，且未设置的字段仍为 null。
#[tokio::test(flavor = "multi_thread")]
async fn settings_write_then_read_round_trips() {
    let mut h = Harness::new();
    initialize(&mut h).await;

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"settings/write","params":{"patch":{"agent.max_turns":500,"startup.sandbox":"read-only"}}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["ok"], true, "{v}");

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    let fields = v["result"]["fields"].as_array().expect("fields array");
    let max_turns = fields
        .iter()
        .find(|f| f["key"] == "agent.max_turns")
        .unwrap();
    assert_eq!(max_turns["value"], 500);
    let sandbox = fields
        .iter()
        .find(|f| f["key"] == "startup.sandbox")
        .unwrap();
    assert_eq!(sandbox["value"], "read-only");
    let ratio = fields.iter().find(|f| f["key"] == "compact.ratio").unwrap();
    assert!(
        ratio["value"].is_null(),
        "writing one field must not materialise the others: {ratio}"
    );
}

/// 非法值必须报 `invalid_setting` 并带字段名，供 UI 内联提示；且零写入。
#[tokio::test(flavor = "multi_thread")]
async fn settings_write_rejects_an_invalid_value() {
    let mut h = Harness::new();
    initialize(&mut h).await;

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"settings/write","params":{"patch":{"agent.max_turns":0}}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["data"]["code"], "invalid_setting", "got: {v}");
    assert_eq!(v["error"]["data"]["key"], "agent.max_turns", "got: {v}");

    // 零写入：读回来仍是未设置。
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    let fields = v["result"]["fields"].as_array().expect("fields array");
    let max_turns = fields
        .iter()
        .find(|f| f["key"] == "agent.max_turns")
        .unwrap();
    assert!(
        max_turns["value"].is_null(),
        "a rejected write must not land"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_and_write_round_trip() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["theme"], "auto", "default before any write");
    // 「后台值守（开机自启）」已整体移除：读响应不得再暴露它的旧键名，
    // 否则前端会以为这个功能还在。
    assert!(
        v["result"]
            .get("resident_daemon_watchman_enabled")
            .is_none(),
        "the removed watchman key must not be reported: {v}"
    );
    assert!(
        v["result"].get("board_watchman_enabled").is_none(),
        "the legacy watchman key must not be reported: {v}"
    );

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"theme":"light"}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["result"]["ok"], true);

    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["theme"], "light");

    // 「跟随系统」也是可写入的合法值：显式选它必须与深浅色同样走通。
    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"ui/settings/write","params":{"theme":"auto"}}"#)
        .await;
    let v = read_response(&mut h, 5).await;
    assert_eq!(v["result"]["ok"], true);

    h.send(r#"{"jsonrpc":"2.0","id":6,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 6).await;
    assert_eq!(v["result"]["theme"], "auto", "auto must round-trip: {v}");

    // 落盘可被另一个进程读回；最后一次写的是 auto，磁盘就该是 auto。
    assert_eq!(
        crate::settings_store::load(dir.path()),
        crate::settings_store::Theme::Auto
    );
    h.shutdown().await;
}

/// 旧桌面/旧前端仍可能发「后台值守」的两个键名（新名与看板时代旧名）。
/// 功能已移除，宿主必须**静默忽略**它们：返回 `{"ok": true}` 且不报错、
/// 不落盘、不影响同一次写里的其它已知键。报错会让老客户端弹一个修不好的错误。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_ignores_legacy_watchman_keys() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"resident_daemon_watchman_enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"]["ok"], true,
        "new legacy key must be ignored: {v}"
    );
    assert!(
        v.get("error").is_none(),
        "no error for the removed key: {v}"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"board_watchman_enabled":true}}"#,
    )
    .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(
        v["result"]["ok"], true,
        "board-era key must be ignored: {v}"
    );
    assert!(
        v.get("error").is_none(),
        "no error for the removed key: {v}"
    );

    // 与已知键同批写入：已知键照常生效，旧键不干扰。
    h.send(
        r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"theme":"dark","board_watchman_enabled":true}}"#,
    )
    .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["ok"], true);
    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 5).await;
    assert_eq!(
        v["result"]["theme"], "dark",
        "known key must still land: {v}"
    );
    h.shutdown().await;
}

/// 字号：两个平台各一个键，读回时互不干扰。
///
/// 这条用例穿过真实的 `ui/settings/read|write`（而不是直接调
/// `settings_store`）：接线错误——比如写路径只认了桌面键、读路径漏回手机键
/// ——只在 RPC 层能暴露出来，而它恰恰是「在手机上改字号顺手改掉桌面观感」
/// 这个 bug 的成因。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_font_scale_is_scoped_per_platform() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // 未设置时两个键都是 null：客户端据此回落到自己平台的默认档
    // （桌面 standard / 手机 small），而不是拿到一个恰好看着合理的值。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert!(v["result"]["font_scale_desktop"].is_null(), "got {v}");
    assert!(v["result"]["font_scale_ios"].is_null(), "got {v}");

    h.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"font_scale_ios":"large"}}"#,
    )
    .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["result"]["ok"], true, "got {v}");

    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["font_scale_ios"], "large", "got {v}");
    assert!(
        v["result"]["font_scale_desktop"].is_null(),
        "writing the phone key must not touch the desktop one: {v}"
    );
}

/// 非法字号必须被拒绝，且不落盘——与 theme 同一口径：先校验再写，别把坏值
/// 静默折成一个档位，否则「我的设置没生效」在日志里无从诊断。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_an_unknown_font_scale() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"font_scale_desktop":"tiny"}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["code"], -32602, "got {v}");

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert!(
        v["result"]["font_scale_desktop"].is_null(),
        "a rejected value must not be persisted: {v}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_reports_the_stored_relay_url() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    crate::settings_store::save_relay_url(
        dir.path(),
        Some("wss://relay.example.com/connect?session=x"),
    )
    .unwrap();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"]["relay_url"], "wss://relay.example.com/connect?session=x",
        "{v}"
    );
    h.shutdown().await;
}

/// 灵动岛开关：缺省返回 `false`（它是「特色功能」，不是默认行为）。
///
/// 这条用例穿过真实的 `ui/settings/read`：键名与 `settings_store` 常量之间
/// 的接线错误（比如回成了 `dynamic_island`）只在 RPC 层能暴露出来。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_reports_dynamic_island_off_by_default() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"][crate::settings_store::DYNAMIC_ISLAND_KEY],
        false,
        "the island must default to off: {v}"
    );
    assert!(
        v["result"]
            .get(crate::settings_store::DYNAMIC_ISLAND_KEY)
            .is_some(),
        "key must be present even when unset: {v}"
    );
    h.shutdown().await;
}

/// 写 `dynamic_island_enabled` 后读回 `true`，且落盘可被桌面壳（另一个进程）
/// 从 `preferences.json` 读回；随后写回 `false` 同样生效。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_then_read_round_trips_dynamic_island() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"dynamic_island_enabled":true}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["ok"], true, "{v}");

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(
        v["result"][crate::settings_store::DYNAMIC_ISLAND_KEY],
        true,
        "{v}"
    );
    assert!(
        crate::settings_store::load_dynamic_island_enabled(dir.path()),
        "the switch must be on disk for the desktop shell to read at startup"
    );

    // 同一请求里的其它键不被这场写入抹掉（反向：theme 也不抹掉灵动岛）。
    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"theme":"light"}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(
        crate::settings_store::load_dynamic_island_enabled(dir.path()),
        "a theme write must not clobber the island switch"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":5,"method":"ui/settings/write","params":{"dynamic_island_enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 5).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(
        !crate::settings_store::load_dynamic_island_enabled(dir.path()),
        "turning it off must land on disk"
    );
    assert_eq!(
        crate::settings_store::load(dir.path()),
        crate::settings_store::Theme::Light,
        "the island write must not clobber the theme"
    );
    h.shutdown().await;
}

/// 推理速度可视化开关：缺省返回 `false`（它是「特色功能」，不是默认行为）。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_reports_inference_telemetry_off_by_default() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"][crate::settings_store::INFERENCE_TELEMETRY_KEY],
        false,
        "telemetry must default to off: {v}"
    );
    assert!(
        v["result"]
            .get(crate::settings_store::INFERENCE_TELEMETRY_KEY)
            .is_some(),
        "key must be present even when unset: {v}"
    );
    h.shutdown().await;
}

/// 写 `inference_telemetry_enabled` 后读回 `true`，运行期闸门同步打开，
/// 落盘可供下一次启动载入；写回 `false` 同样生效。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_updates_inference_telemetry_gate_and_reads_back() {
    let _guard = crate::translate::INFERENCE_TELEMETRY_GATE_TEST_LOCK
        .lock()
        .await;
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    crate::translate::set_inference_telemetry_enabled(false);

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"inference_telemetry_enabled":true}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(
        crate::translate::is_inference_telemetry_enabled(),
        "the runtime gate must flip with the write"
    );
    assert!(
        crate::settings_store::load_inference_telemetry_enabled(dir.path()),
        "the switch must be on disk for the next startup"
    );

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(
        v["result"][crate::settings_store::INFERENCE_TELEMETRY_KEY],
        true,
        "{v}"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"inference_telemetry_enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(!crate::translate::is_inference_telemetry_enabled());
    assert!(!crate::settings_store::load_inference_telemetry_enabled(
        dir.path()
    ));
    h.shutdown().await;
}

/// 非布尔值返回 `-32602`（`invalid_params`），且不改动磁盘与运行期闸门。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_non_bool_inference_telemetry() {
    let _guard = crate::translate::INFERENCE_TELEMETRY_GATE_TEST_LOCK
        .lock()
        .await;
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    crate::translate::set_inference_telemetry_enabled(false);

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"inference_telemetry_enabled":"yes"}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["code"], -32602, "got {v}");
    assert!(
        !crate::settings_store::load_inference_telemetry_enabled(dir.path()),
        "a rejected write must not touch disk"
    );
    assert!(
        !crate::translate::is_inference_telemetry_enabled(),
        "a rejected write must not flip the gate"
    );
    h.shutdown().await;
}

/// 实时演播台开关：缺省返回 `false`（它是「特色功能」，不是默认行为）。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_reports_live_stage_off_by_default() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"][crate::settings_store::LIVE_STAGE_KEY],
        false,
        "live stage must default to off: {v}"
    );
    assert!(
        v["result"]
            .get(crate::settings_store::LIVE_STAGE_KEY)
            .is_some(),
        "key must be present even when unset: {v}"
    );
    h.shutdown().await;
}

/// 写 `live_stage_enabled` 后读回 `true`，运行期闸门同步打开，落盘可供下一次
/// 启动载入；写回 `false` 同样生效。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_updates_live_stage_gate_and_reads_back() {
    let _guard = crate::preview_gate::LIVE_PREVIEW_GATE_TEST_LOCK
        .lock()
        .await;
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    crate::preview_gate::set_live_preview_enabled(false);

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"live_stage_enabled":true}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(
        crate::preview_gate::is_process_live_preview_enabled(),
        "the runtime gate must flip with the write"
    );
    assert!(
        crate::settings_store::load_live_stage_enabled(dir.path()),
        "the switch must be on disk for the next startup"
    );

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(
        v["result"][crate::settings_store::LIVE_STAGE_KEY],
        true,
        "{v}"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"live_stage_enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(!crate::preview_gate::is_process_live_preview_enabled());
    assert!(!crate::settings_store::load_live_stage_enabled(dir.path()));
    crate::preview_gate::set_live_preview_enabled(false);
    h.shutdown().await;
}

/// 非布尔值返回 `-32602`（`invalid_params`），且不改动磁盘与运行期闸门。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_non_bool_live_stage() {
    let _guard = crate::preview_gate::LIVE_PREVIEW_GATE_TEST_LOCK
        .lock()
        .await;
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    crate::preview_gate::set_live_preview_enabled(false);

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"live_stage_enabled":"yes"}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["code"], -32602, "got {v}");
    assert!(
        !crate::settings_store::load_live_stage_enabled(dir.path()),
        "a rejected write must not touch disk"
    );
    assert!(
        !crate::preview_gate::is_process_live_preview_enabled(),
        "a rejected write must not flip the gate"
    );
    crate::preview_gate::set_live_preview_enabled(false);
    h.shutdown().await;
}

/// CES Demo 模式开关：缺省返回 `false`（「特色功能」不是默认行为）。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_defaults_ces_demo_to_false() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"][crate::settings_store::CES_DEMO_KEY],
        false,
        "ces demo mode must default to off: {v}"
    );
    assert!(
        v["result"]
            .get(crate::settings_store::CES_DEMO_KEY)
            .is_some(),
        "key must be present even when unset: {v}"
    );
    h.shutdown().await;
}

/// 写 `ces_demo_enabled` 后读回 `true`，运行期闸门同步打开，落盘可供下一次启动
/// 载入；写回 `false` 同样生效。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_ces_demo_round_trips_and_toggles_gate() {
    let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK.lock().await;
    let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(false);
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"ces_demo_enabled":true}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(
        crate::ces_demo_gate::is_process_ces_demo_enabled(),
        "the runtime gate must flip with the write"
    );
    assert!(
        crate::settings_store::load_ces_demo_enabled(dir.path()),
        "the switch must be on disk for the next startup"
    );

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(
        v["result"][crate::settings_store::CES_DEMO_KEY],
        true,
        "{v}"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"ces_demo_enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert!(
        !crate::ces_demo_gate::is_process_ces_demo_enabled(),
        "writing false must close the gate again"
    );
    assert!(
        !crate::settings_store::load_ces_demo_enabled(dir.path()),
        "writing false must persist false"
    );

    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 5).await;
    assert_eq!(
        v["result"][crate::settings_store::CES_DEMO_KEY],
        false,
        "{v}"
    );
    h.shutdown().await;
}

/// 非布尔值返回 `-32602`（`invalid_params`），且不得把同一请求里的其它键
/// 写一半（`theme` 仍保持原值），也不得翻转运行期闸门。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_non_bool_ces_demo_without_partial_write() {
    let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK.lock().await;
    let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(false);
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    assert_eq!(
        crate::settings_store::load(dir.path()),
        crate::settings_store::Theme::Auto,
        "sanity: theme starts at its default so a partial write is observable"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"ces_demo_enabled":"true","theme":"light"}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["code"], -32602, "got {v}");
    assert!(
        !crate::ces_demo_gate::is_process_ces_demo_enabled(),
        "a rejected write must not flip the gate"
    );
    assert!(
        !crate::settings_store::load_ces_demo_enabled(dir.path()),
        "a rejected write must not touch disk"
    );
    assert_eq!(
        crate::settings_store::load(dir.path()),
        crate::settings_store::Theme::Auto,
        "a rejected write must not partially apply sibling keys (theme)"
    );
    h.shutdown().await;
}

/// 关掉 `live_stage_enabled` 时，已缓存（回放态）的预览快照仓库被还原到 LIVE。
///
/// 走真实 RPC：`thread/start` 建会话 → `preview/checkout { step: 1 }` 进入回放 →
/// `ui/settings/write { live_stage_enabled: false }` 收口。开关在写之前先打开，
/// 这样回放步骤本身才被允许（开关关闭时倒带结构性不可用）。
#[tokio::test(flavor = "multi_thread")]
async fn disabling_live_stage_restores_cached_preview_to_live() {
    let _guard = crate::preview_gate::LIVE_PREVIEW_GATE_TEST_LOCK
        .lock()
        .await;
    let dir = tempfile::TempDir::new().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    crate::preview_gate::set_live_preview_enabled(true);

    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":2,"method":"thread/start",
            "params":{"cwd": workspace.to_string_lossy()}})
        .to_string(),
    )
    .await;
    let started = read_response(&mut h, 2).await;
    let thread_id = started["result"]["thread_id"]
        .as_str()
        .expect("thread/start must return a thread id")
        .to_string();

    // The snapshot store is the one the session's ThreadStore hands out, rooted at
    // the well-known preview storage dir. Seed a baseline + one recorded step so
    // there is a historical step to park on.
    let storage_root = crate::server::instance_home_dir();
    let session_store = crate::thread_store::ThreadStore::new(&workspace);
    let snapshot = session_store.preview_store(&thread_id, &storage_root);
    std::fs::write(workspace.join("a.txt"), "v0").unwrap();
    snapshot
        .capture_baseline_if_needed(std::path::Path::new("a.txt"))
        .unwrap();
    std::fs::write(workspace.join("a.txt"), "v1").unwrap();
    snapshot
        .record_step(
            Some("turn-1".into()),
            &[std::path::PathBuf::from("a.txt")],
            "更新 a.txt".into(),
        )
        .unwrap();
    // The LIVE content ("v2") differs from step 1 ("v1"), so the file assertion
    // below can only pass if the store was actually restored to LIVE.
    std::fs::write(workspace.join("a.txt"), "v2").unwrap();

    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":3,"method":"preview/checkout",
            "params":{"thread_id": thread_id, "step": 1}})
        .to_string(),
    )
    .await;
    let checked_out = read_response(&mut h, 3).await;
    assert!(
        checked_out.get("error").is_none(),
        "checkout must succeed while live stage is on: {checked_out}"
    );
    assert_eq!(snapshot.timeline().unwrap().checkout_step, Some(1));
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "v1",
        "checkout must park the workspace on the historical step"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"live_stage_enabled":false}}"#,
    )
    .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert_eq!(
        snapshot.timeline().unwrap().checkout_step,
        None,
        "turning live stage off must leave the cached session on LIVE, not a historical step"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "v2",
        "the workspace file must be restored to its LIVE content"
    );
    crate::preview_gate::set_live_preview_enabled(false);
    let _ = std::fs::remove_dir_all(storage_root.join("preview-snapshots").join(&thread_id));
    h.shutdown().await;
}

/// 未配置时 `relay_url` 是显式的 `null`（不是缺键）：桌面设置页据此回填空串，
/// 缺键与 `null` 在 JSON 里对前端是两码事。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_reports_null_when_no_relay_url_is_stored() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["relay_url"], json!(null), "{v}");
    assert!(
        v["result"].get("relay_url").is_some(),
        "key must be present: {v}"
    );
    h.shutdown().await;
}

/// 写 `relay_url` 后读回一致，且落盘可被另一个进程（如侧车）读回。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_then_read_round_trips_the_relay_url() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(
        r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"relay_url":"wss://relay.example.com/connect?session=x"}}"#,
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["ok"], true, "{v}");

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(
        v["result"]["relay_url"], "wss://relay.example.com/connect?session=x",
        "{v}"
    );
    assert_eq!(
        crate::settings_store::load_relay_url(dir.path()).as_deref(),
        Some("wss://relay.example.com/connect?session=x")
    );
    h.shutdown().await;
}

/// `null` / 空串 → 清除；清除后 read 报 `null`。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_clears_the_relay_url() {
    for clear in [json!(null), json!(""), json!("   ")] {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = test_config();
        cfg.workdir = dir.path().to_path_buf();
        crate::settings_store::save_relay_url(
            dir.path(),
            Some("wss://relay.example.com/connect?session=x"),
        )
        .unwrap();
        let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
        initialize(&mut h).await;

        h.send(
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "ui/settings/write",
                "params": { "relay_url": clear },
            })
            .to_string(),
        )
        .await;
        let v = read_response(&mut h, 2).await;
        assert_eq!(v["result"]["ok"], true, "clear={clear}: {v}");

        h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
            .await;
        let v = read_response(&mut h, 3).await;
        assert_eq!(v["result"]["relay_url"], json!(null), "clear={clear}: {v}");
        assert_eq!(
            crate::settings_store::load_relay_url(dir.path()),
            None,
            "clear={clear}"
        );
        h.shutdown().await;
    }
}

/// 写错类型（非串非 null）不改动既有配置：静默清除是破坏性的。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_ignores_a_mistyped_relay_url() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    crate::settings_store::save_relay_url(dir.path(), Some("wss://r/connect?session=x")).unwrap();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"relay_url":5}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["result"]["ok"], true, "{v}");
    assert_eq!(
        crate::settings_store::load_relay_url(dir.path()).as_deref(),
        Some("wss://r/connect?session=x"),
        "a mistyped field must not wipe the stored url"
    );
    h.shutdown().await;
}

/// 只有 `relay_url` 的写不能影响 theme：两者共处一个文件。
#[tokio::test(flavor = "multi_thread")]
async fn writing_the_relay_url_keeps_the_theme() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"theme":"light"}}"#)
        .await;
    let _ = read_response(&mut h, 2).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"relay_url":"wss://r/connect?session=x"}}"#,
    )
    .await;
    let _ = read_response(&mut h, 3).await;

    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["theme"], "light", "{v}");
    assert_eq!(v["result"]["relay_url"], "wss://r/connect?session=x", "{v}");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_an_unknown_theme() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"theme":"sepia"}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert!(
        v.get("error").is_some(),
        "unsupported theme must be rejected"
    );
    // 报错要指名合法取值（含新增的 auto），否则客户端只能猜。
    let message = v["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("'auto', 'dark' or 'light'"),
        "rejection must name every accepted value: {message}"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_notifies_subscribers() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"theme":"light"}}"#)
        .await;
    // 响应(主循环写)与通知(watcher 任务写)共用一路流,到达顺序不定;
    // 逐帧收敛,两者都必须见到。
    let mut responded = false;
    let mut notified = None;
    for _ in 0..16 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(2)) {
            assert_eq!(v["result"]["ok"], true);
            responded = true;
        } else if v.get("method").and_then(|m| m.as_str()) == Some("ui/settings/updated") {
            notified = Some(v);
        }
        if responded && notified.is_some() {
            break;
        }
    }
    assert!(responded, "ui/settings/write must respond");
    let n = notified.expect("theme change must push ui/settings/updated");
    assert_eq!(n["params"]["theme"], "light");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_returns_tag_names_overrides() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    // 先写 1 个覆盖，再读回：应恰有这 1 个键（默认名不由后端补齐）。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"tag_names":{"red":"紧急"}}}"#).await;
    let _ = read_response(&mut h, 2).await;

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    let names = v["result"]["tag_names"]
        .as_object()
        .expect("tag_names 必须是对象");
    assert_eq!(names.len(), 1, "只回用户覆盖项: {v}");
    assert_eq!(names["red"], "紧急");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_invalid_tag_name_key_and_empty_value() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    // 非法颜色 id。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"tag_names":{"gray":"灰"}}}"#).await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");

    // 空白名字。
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"tag_names":{"red":"   "}}}"#).await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");

    // 超长名字（>24）。
    let long = "长".repeat(25);
    let req = serde_json::json!({"jsonrpc":"2.0","id":4,"method":"ui/settings/write",
        "params":{"tag_names":{"red": long}}});
    h.send(&req.to_string()).await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");
    h.shutdown().await;
}

/// 上限 `TAG_NAME_MAX_LEN` 按**字符**而非**字节**计。
///
/// 这是一个可判别的钉子:每个 CJK 字符占 3 字节,故 9 个字符(27 字节)与
/// 恰好 24 个字符(72 字节)都必须被接受——若实现退化成 `name.len()` 字节
/// 计数,这两条会双双被误拒而失败。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_tag_name_length_counts_characters_not_bytes() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    // 9 个 CJK 字符 = 27 字节:字节计数会误拒的最小反例。
    let nine = "字".repeat(9);
    assert_eq!(nine.chars().count(), 9);
    assert_eq!(nine.len(), 27);
    let req = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"ui/settings/write",
        "params":{"tag_names":{"green": nine}}});
    h.send(&req.to_string()).await;
    let v = read_response(&mut h, 2).await;
    assert!(
        v.get("error").is_none(),
        "9 个 CJK 字符(27 字节)必须被接受: {v}"
    );

    // 恰好 24 个 CJK 字符 = 72 字节:边界上必须接受,字节计数会误拒。
    let max = "字".repeat(TAG_NAME_MAX_LEN);
    assert_eq!(max.chars().count(), TAG_NAME_MAX_LEN);
    assert_eq!(max.len(), 72);
    let req = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"ui/settings/write",
        "params":{"tag_names":{"blue": max}}});
    h.send(&req.to_string()).await;
    let v = read_response(&mut h, 3).await;
    assert!(
        v.get("error").is_none(),
        "恰好 {TAG_NAME_MAX_LEN} 个 CJK 字符(72 字节)必须被接受: {v}"
    );

    // 回读确认确实落盘(而非只是"没报错")。
    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    let names = v["result"]["tag_names"]
        .as_object()
        .expect("tag_names 必须是对象");
    assert_eq!(names["green"], nine.as_str(), "{v}");
    assert_eq!(names["blue"], max.as_str(), "{v}");

    // 边界另一侧:25 个字符必须被拒。
    let too_long = "字".repeat(TAG_NAME_MAX_LEN + 1);
    assert_eq!(too_long.chars().count(), 25);
    let req = serde_json::json!({"jsonrpc":"2.0","id":5,"method":"ui/settings/write",
        "params":{"tag_names":{"red": too_long}}});
    h.send(&req.to_string()).await;
    let v = read_response(&mut h, 5).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_broadcasts_tag_names_updated() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"tag_names":{"blue":"参考"}}}"#).await;
    let v = read_response(&mut h, 2).await;
    assert!(v.get("error").is_none(), "{v}");

    let ev = read_until_method(&mut h, "ui/tagNames/updated").await;
    assert_eq!(ev["params"]["tag_names"]["blue"], "参考");
    h.shutdown().await;
}

/// 校验先于落盘：非法标签名不得把同一次请求里有效的 `relay_url` 写了一半。
/// 同时定住另外两条语义：**缺** `tag_names` 键是「不动」，`{}` 是空合并
/// （按键合并保留既有覆盖），广播出去的是落盘后读回的**权威**映射。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_tag_name_validation_precedes_the_disk_write() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"tag_names":{"red":"紧急"}}}"#).await;
    let _ = read_response(&mut h, 2).await;

    // 非法名字与有效 relay_url 同请求：整体失败，磁盘一字未动。
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"relay_url":"wss://r/connect?session=x","tag_names":{"gray":"灰"}}}"#).await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");
    assert_eq!(
        crate::settings_store::load_relay_url(dir.path()),
        None,
        "被拒的标签名不得把 relay_url 写了一半"
    );

    // `{}`：合法空合并，既有覆盖原样保留；广播回读的权威映射。
    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"tag_names":{}}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert!(v.get("error").is_none(), "{v}");
    let ev = read_until_method(&mut h, "ui/tagNames/updated").await;
    assert_eq!(
        ev["params"]["tag_names"],
        serde_json::json!({ "red": "紧急" }),
        "广播必须是落盘后读回的合并映射: {ev}"
    );

    // 缺 `tag_names`（只写 theme）：名字不动。
    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"ui/settings/write","params":{"theme":"light"}}"#)
        .await;
    let _ = read_response(&mut h, 5).await;

    h.send(r#"{"jsonrpc":"2.0","id":6,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 6).await;
    assert_eq!(v["result"]["tag_names"]["red"], "紧急", "{v}");
    assert_eq!(
        v["result"]["tag_names"].as_object().unwrap().len(),
        1,
        "缺键不清除、空对象不清除: {v}"
    );
    h.shutdown().await;
}

/// 运行期改 `models.json` 后,**新建** thread 必须用上新条目——这是
/// app-server 侧「工厂不再持启动快照」的直接断言。
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_started_after_a_catalog_change_uses_the_new_entry() {
    let dir = tempfile::TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    std::fs::write(
        &models_path,
        r#"{"models":[
            {"name":"A","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-a","api_key":"k"},
            {"name":"B","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-b","api_key":"k"}
        ],"default_model":"A"}"#,
    )
    .unwrap();

    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.provider = "openai".to_string();
    cfg.api_key = "k".to_string();

    let watcher = yi_agent_runtime::models::CatalogWatcher::new(models_path.clone());
    let factory = production_factory(cfg.clone(), test_theme(), Arc::clone(&watcher));
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // 第一个 thread:走默认条目 A。`Harness` 无 `read_until_id`,用既有
    // 「循环 read_value 直到 id 匹配」的写法(见 server.rs 的 thread/start 测试)。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let first = loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(2)) {
            break v;
        }
    };
    assert_eq!(
        first["result"]["model"].as_str(),
        Some("model-a"),
        "the first thread must run the entry present at startup"
    );

    // 运行期换默认条目(改 mtime + size),**不重启 app-server**。
    std::fs::write(
        &models_path,
        r#"{"models":[
            {"name":"A","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-a","api_key":"k"},
            {"name":"B","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-b","api_key":"k"}
        ],"default_model":"B"}"#,
    )
    .unwrap();

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"thread/start","params":{}}"#)
        .await;
    let second = loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(3)) {
            break v;
        }
    };
    assert_eq!(
        second["result"]["model"].as_str(),
        Some("model-b"),
        "a thread started after the change must use the new default entry"
    );
    h.shutdown().await;
}

/// 工厂必须按会话的 `model_ref` 从清单条目解析 provider/api_url/api_key/model,
/// 而不是照抄全局 `cfg`(此处 cfg.model 为占位的 `test-model`)。
#[test]
fn a_session_model_ref_selects_the_catalog_entry() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = test_config();
    assert_ne!(cfg.model, "model-b", "precondition: cfg differs from entry");
    let factory = production_factory(cfg, test_theme(), fixed_watcher(test_catalog()));

    let ctx =
        crate::server::SessionAssembleContext::default().with_model_ref(Some("B".to_string()));
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .expect("an injected catalog must bootstrap without network");

    assert_eq!(built.agent.config().model, "model-b");
}

/// 覆盖名不在清单里时退回清单的全局默认(Task 2 已定优先级),而非 cfg。
#[test]
fn an_unknown_model_ref_falls_back_to_the_catalog_default() {
    let dir = tempfile::TempDir::new().unwrap();
    let factory = production_factory(test_config(), test_theme(), fixed_watcher(test_catalog()));

    let ctx =
        crate::server::SessionAssembleContext::default().with_model_ref(Some("nope".to_string()));
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .expect("bootstrap");

    assert_eq!(built.agent.config().model, "model-a");
}

/// 既无会话覆盖、清单又无全局默认时才回退 `cfg`(空清单即今天的旧行为)。
#[test]
fn no_override_and_no_default_falls_back_to_the_global_cfg() {
    let dir = tempfile::TempDir::new().unwrap();
    let factory = production_factory(
        test_config(),
        test_theme(),
        fixed_watcher(test_catalog_without_default()),
    );

    let ctx = crate::server::SessionAssembleContext::default().with_model_ref(None);
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .expect("bootstrap");

    assert_eq!(built.agent.config().model, "test-model");
}

/// `thread/resume` 重建 agent 时必须只认该 thread 的 `model_ref`;
/// 读到别的会话(无覆盖)时退回默认,不得沿用上一次的覆盖。
#[test]
fn the_session_model_ref_does_not_leak_across_calls() {
    let dir = tempfile::TempDir::new().unwrap();
    let factory = production_factory(test_config(), test_theme(), fixed_watcher(test_catalog()));

    let ctx =
        crate::server::SessionAssembleContext::default().with_model_ref(Some("B".to_string()));
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .unwrap();
    assert_eq!(built.agent.config().model, "model-b");

    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    assert_eq!(
        built.agent.config().model,
        "model-a",
        "the override must not leak past the explicit context"
    );
}

/// 关联根现在经显式装配上下文逐调用传入：语境不带就不带，谁也不共享。
/// factory 必须看到调用方给的 `ctx.extra_roots`，而默认上下文永远是空集。
#[test]
fn session_extra_roots_are_carried_by_the_explicit_context() {
    assert!(
        crate::server::SessionAssembleContext::default()
            .extra_roots
            .is_empty()
    );
    let roots = vec![
        std::path::PathBuf::from("/tmp/slot-a"),
        std::path::PathBuf::from("/tmp/slot-b"),
    ];
    let ctx = crate::server::SessionAssembleContext::default().with_extra_roots(roots.clone());
    assert_eq!(ctx.extra_roots, roots);
    assert!(
        crate::server::SessionAssembleContext::default()
            .extra_roots
            .is_empty()
    );
}

/// 解析链 §4.2 的工厂一侧：会话 effort 覆盖优先于条目默认。
#[test]
fn a_session_effort_override_beats_the_entry_default() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut catalog = model_catalog_entries(Some("A"));
    catalog.models[0].reasoning_effort = Some("low".into());
    let factory = production_factory(
        test_config(),
        test_theme(),
        fixed_watcher(Arc::new(catalog)),
    );

    // 会话覆盖 high → 胜过条目默认 low。
    let ctx = crate::server::SessionAssembleContext::default()
        .with_reasoning_effort(Some("high".to_string()));
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .expect("bootstrap");
    assert_eq!(
        built.agent.config().gen_params.reasoning_effort.as_deref(),
        Some("high"),
        "the session override must win over the entry default"
    );

    // 未设覆盖 → 跟随条目默认 low。
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    assert_eq!(
        built.agent.config().gen_params.reasoning_effort.as_deref(),
        Some("low"),
        "without an override the entry default must apply"
    );

    // 清除覆盖后的 resume 走的是**同一入参**：`thread/resume` 把 meta 的
    // `None` 直接交给槽位，故「清除」与「从未设过」在工厂侧不可区分——这正是
    // 要求的收敛：二者都必须保留条目默认 low（第 2 级），而不是「不发该字段」。
    // 活线程的清除路径同样落到条目默认（driver 把 gen_params 置空后 provider
    // 自补其烤入的同一条目档），两条路径手感一致。
    let cleared_ctx = crate::server::SessionAssembleContext::default().with_reasoning_effort(None);
    let cleared = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &cleared_ctx,
    )
    .unwrap();
    assert_eq!(
        cleared
            .agent
            .config()
            .gen_params
            .reasoning_effort
            .as_deref(),
        Some("low"),
        "a cleared override must fall back to the entry default, not to unset"
    );
}

/// 条目无默认 + 未设覆盖 ⇒ 不发该字段(零回归)。
#[test]
fn no_effort_anywhere_stays_unset() {
    let dir = tempfile::TempDir::new().unwrap();
    let factory = production_factory(test_config(), test_theme(), fixed_watcher(test_catalog()));
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    assert_eq!(built.agent.config().gen_params.reasoning_effort, None);
}

/// 覆盖不得跨调用泄漏（与 `model_ref` 同一契约）。
#[test]
fn the_session_effort_override_does_not_leak_across_calls() {
    let dir = tempfile::TempDir::new().unwrap();
    let factory = production_factory(test_config(), test_theme(), fixed_watcher(test_catalog()));
    let ctx = crate::server::SessionAssembleContext::default()
        .with_reasoning_effort(Some("max".to_string()));
    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .unwrap();
    assert_eq!(
        built.agent.config().gen_params.reasoning_effort.as_deref(),
        Some("max")
    );

    let built = factory(
        None,
        dir.path(),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    assert_eq!(
        built.agent.config().gen_params.reasoning_effort,
        None,
        "the override must not leak past the explicit context"
    );
}

/// 启动期迁移的接线契约：服务端入口调用的函数确实把存量 `.env` 模型键搬进清单。
///
/// 入口点（`run` / `serve_stdio_with_relay`）自身的调用由生产 `HOME` 注入的路径
/// 决定，测试不便直接驱动；这里锁定「入口调用的那个函数」的行为，与计划 Task 6
/// Step 1 的意图一致。
#[test]
fn startup_migrates_legacy_model_keys_into_the_catalog() {
    let dir = tempfile::TempDir::new().unwrap();
    let env_path = dir.path().join(".env");
    std::fs::write(
        &env_path,
        "YI_AGENT_PROVIDER=openai\nYI_AGENT_MODEL=gpt-4o\nMODEL_API_KEY=sk-old\n",
    )
    .unwrap();
    let models_path = dir.path().join("models.json");

    yi_agent_runtime::migrate::migrate_model_keys(&env_path, &models_path);

    let catalog = yi_agent_runtime::models::load_catalog_from(&models_path);
    assert_eq!(catalog.models.len(), 1);
    assert!(
        !std::fs::read_to_string(&env_path)
            .unwrap()
            .contains("\nMODEL_API_KEY=sk-old")
    );
}

/// 带 `n` 张图的用户消息。图片块无 `path`（不进去重路径，只受张数上限约束）。
pub(crate) fn user_message_with_images(n: usize) -> yi_agent_core::Message {
    let mut message = yi_agent_core::Message::user("看看这些图");
    for index in 0..n {
        message.content.push(yi_agent_core::ContentBlock::Image {
            source: yi_agent_core::ImageSource::Base64 {
                media_type: "image/png".into(),
                data: format!("payload-{index}"),
            },
            detail: yi_agent_core::ImageDetail::High,
            path: None,
        });
    }
    message
}

/// 起一个真实 driver：会话里 `images` 张图，`request_max_images` 显式设为 `initial_cap`。
///
/// 基线必须**显式**给定。`AgentConfig::default()` 的张数缺省是 `Some(3)`，若沿用
/// 它，测试就分不清「命令生效了」和「默认值本来就是这么大」——实测过一次：把
/// 命令里的赋值改坏后，断言仍然看到 3，直到把基线设成 `None` 才暴露。
/// 驱动夹具的把手：任务句柄、两条命令通道、turn 事件流、以及 provider 记录的
/// 每轮实际发出的图片数。
pub(crate) type SpawnedImageDriver = (
    tokio::task::JoinHandle<()>,
    mpsc::Sender<crate::session::SessionCommand>,
    mpsc::Sender<crate::session::TurnPrompt>,
    mpsc::Receiver<TurnEvent>,
    Arc<std::sync::Mutex<Vec<usize>>>,
);

pub(crate) fn spawn_driver_with_images(
    images: usize,
    initial_cap: Option<usize>,
) -> SpawnedImageDriver {
    let (turn_tx, turn_rx) = mpsc::channel::<TurnEvent>(16);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r); // 本测试不看 writer 输出
    let (hub, client) = test_hub(server_w);

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));
    std::mem::forget(store_dir); // 必须活到 driver 结束

    let (prompt_tx, prompt_rx) = mpsc::channel::<crate::session::TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(8);
    let (session_tx, session_rx) = mpsc::channel::<crate::session::SessionCommand>(8);

    let counts: Arc<std::sync::Mutex<Vec<usize>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    // 自己装配 agent 而不是复用 `build_test_agent_with_provider`：后者的配置由
    // `AgentConfig::default()` 决定，而本测试**必须**从指定的基线出发。改了
    // `built.config` 也没用——agent 持有的是自己那份 clone。
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(ImageCountingProvider {
        counts: Arc::clone(&counts),
    });
    let agent_config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        request_max_images: initial_cap,
        ..yi_agent_core::AgentConfig::default()
    };
    assert_eq!(
        agent_config.request_max_images, initial_cap,
        "the harness must start from the cap this test asked for"
    );
    let mut session = yi_agent_core::Session::new();
    session.replace_messages(vec![user_message_with_images(images)]);
    let agent = yi_agent_core::Agent::new(
        Arc::clone(&provider),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        agent_config.clone(),
    )
    .with_session(session);
    assert_eq!(
        agent.config().request_max_images,
        initial_cap,
        "the built agent must carry the requested baseline cap, not a default"
    );

    let handle: tokio::task::JoinHandle<()> = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-hot-image-limit".into(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: None,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(5),
            perm_seq: Arc::new(AtomicU64::new(0)),
            catalog: None,
            store,
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: std::env::temp_dir(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
        },
        runtime: DriverRuntime {
            agent,
            provider,
            config: agent_config,
        },
    }));

    (handle, session_tx, prompt_tx, turn_rx, counts)
}

/// 一轮的 prompt；图片在会话里，故这里不带块。
pub(crate) fn plain_prompt(turn_id: &str) -> crate::session::TurnPrompt {
    crate::session::TurnPrompt {
        turn_id: turn_id.into(),
        prompt: "继续".into(),
        activate: None,
        attachments: Vec::new(),
        image_blocks: Vec::new(),
        image_refs: Vec::new(),
        display_text: "继续".into(),
        links: Vec::new(),
        started_at: None,
        started_instant: None,
        recovery: None,
    }
}

pub(crate) fn recorded_image_counts(counts: &Arc<std::sync::Mutex<Vec<usize>>>) -> Vec<usize> {
    counts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 探测出的图片上限经真实 driver 生效，且**确实是它**在起作用。
///
/// 断言链：基线不限 → 第一轮 9 张（证明基线真的是不限，不是别处的默认值）
/// → 投命令 → 第二轮 5 张。少了第一轮那个断言，命令失效时只要默认值恰好 ≤ 5
/// 测试就会假绿（实测过）。
#[tokio::test(flavor = "multi_thread")]
async fn a_hot_image_limit_applies_to_the_next_turn() {
    const UPPER: usize = 5;
    const IMAGES: usize = 9;
    let (handle, session_tx, prompt_tx, mut turn_rx, counts) =
        spawn_driver_with_images(IMAGES, None);

    // 第一轮：基线不限，9 张应原样发出。
    prompt_tx.send(plain_prompt("turn-1")).await.unwrap();
    let event = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("the first turn must finish")
        .expect("the turn channel must stay open");
    assert!(
        matches!(event, TurnEvent::Finished { .. }),
        "the first turn must finish normally"
    );
    assert_eq!(
        recorded_image_counts(&counts).first().copied(),
        Some(IMAGES),
        "with no cap the request must carry every image"
    );

    // 投递热生效命令。无回执，故以「下一轮结果」为观测点。
    session_tx
        .send(crate::session::SessionCommand::HotApplyImageLimit {
            max_images: UPPER as u32,
        })
        .await
        .unwrap();
    // 给 driver 一个空闲窗口去消费这条命令。
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 第二轮：必须按新上限裁剪。
    prompt_tx.send(plain_prompt("turn-2")).await.unwrap();
    let event = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("the second turn must finish")
        .expect("the turn channel must stay open");
    assert!(
        matches!(event, TurnEvent::Finished { .. }),
        "the second turn must finish normally"
    );

    let counts = recorded_image_counts(&counts);
    assert!(
        counts.len() >= 2,
        "expected two provider calls, saw {counts:?}"
    );
    assert_eq!(
        counts[1], UPPER,
        "the second request must be capped at the probed limit {UPPER}, saw {counts:?}"
    );

    handle.abort();
}

/// 记录图片块数，并让**第一次对话调用**停在调用中途，直到测试放行。
///
/// 这是覆盖「忙时路径」的唯一办法：命令只有在 turn 真的还在跑的时候才会进
/// `pending_session_command`。用一个秒回的 provider，等测试观察到第一次调用时
/// 那一轮早已结束，命令走的是空闲路径——实测过，把忙时分支改成 panic 也抓不到。
struct GatedImageCountingProvider {
    counts: Arc<std::sync::Mutex<Vec<usize>>>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    first_call_taken: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl yi_agent_core::Provider for GatedImageCountingProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::{ProviderEvent as E, StopReason};
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(futures::stream::iter(vec![
                E::TextDelta("t".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        let images = req
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter(|block| matches!(block, yi_agent_core::ContentBlock::Image { .. }))
            .count();
        self.counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(images);

        if !self
            .first_call_taken
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            // 本轮就卡在这里，直到测试确认命令已投递再放行。
            self.entered.notify_one();
            self.release.notified().await;
        }

        Ok(futures::stream::iter(vec![
            E::TextDelta("ok".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed())
    }
}

/// **忙时**投递的热生效命令：不打断本轮，且本轮落盘后被应用，下一轮按新上限。
///
/// 与 `a_hot_image_limit_does_not_disturb_a_running_turn` 的区别是这条真的让
/// 第一轮卡在 provider 里，因此命令必然落到 `turn_driver.rs` 的
/// `pending_session_command` 分支。断言链：第一轮 9 张 → 忙时投 5 → 第二轮 5 张。
/// 若忙时分支被改成 panic、或暂存后被丢弃，`counts` 都会是 `[9, 9]`。
#[tokio::test(flavor = "multi_thread")]
async fn a_hot_image_limit_sent_mid_turn_lands_after_the_turn_ends() {
    const UPPER: usize = 5;
    const IMAGES: usize = 9;

    let counts: Arc<std::sync::Mutex<Vec<usize>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider = Arc::new(GatedImageCountingProvider {
        counts: Arc::clone(&counts),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        first_call_taken: std::sync::atomic::AtomicBool::new(false),
    });

    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(16);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, client) = test_hub(server_w);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));
    std::mem::forget(store_dir);

    let (prompt_tx, prompt_rx) = mpsc::channel::<crate::session::TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(8);
    let (session_tx, session_rx) = mpsc::channel::<crate::session::SessionCommand>(8);

    let agent_config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        // 基线不限：第一轮必须发出全部 9 张，否则分不清命令有没有用。
        request_max_images: None,
        ..yi_agent_core::AgentConfig::default()
    };
    let mut session = yi_agent_core::Session::new();
    session.replace_messages(vec![user_message_with_images(IMAGES)]);
    let agent = yi_agent_core::Agent::new(
        Arc::clone(&provider) as Arc<dyn yi_agent_core::Provider>,
        Arc::new(yi_agent_core::ToolRegistry::new()),
        agent_config.clone(),
    )
    .with_session(session);

    let handle: tokio::task::JoinHandle<()> = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-hot-image-limit-busy".into(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: None,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(5),
            perm_seq: Arc::new(AtomicU64::new(0)),
            catalog: None,
            store,
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: std::env::temp_dir(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
        },
        runtime: DriverRuntime {
            agent,
            provider: Arc::clone(&provider) as Arc<dyn yi_agent_core::Provider>,
            config: agent_config,
        },
    }));

    // 第一轮起来并卡在 provider 里。
    prompt_tx.send(plain_prompt("turn-busy")).await.unwrap();
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the first turn must reach its provider call");

    // 此刻 turn 真的在跑：命令必然落到忙时分支。
    session_tx
        .send(crate::session::SessionCommand::HotApplyImageLimit {
            max_images: UPPER as u32,
        })
        .await
        .unwrap();
    // 探测占用的是自己的槽，不许挤掉用户的命令：紧接着发的 SetPreserveThinking
    // 必须拿到成功回执，而不是「另有一个会话命令待执行」。
    let (preserve_tx, preserve_rx) = tokio::sync::oneshot::channel();
    session_tx
        .send(crate::session::SessionCommand::SetPreserveThinking {
            preserve: true,
            reply: preserve_tx,
        })
        .await
        .unwrap();
    // 给 driver 的内层 select 一个机会把两条都收下。
    tokio::time::sleep(Duration::from_millis(200)).await;

    provider.release.notify_one();

    let event = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("the in-flight turn must finish after release")
        .expect("the turn channel must stay open");
    assert!(
        matches!(event, TurnEvent::Finished { .. }),
        "the in-flight turn must finish normally"
    );

    // 用户命令必须被**执行**而不是被后台探测顶掉。
    let preserve = tokio::time::timeout(EVENT_WAIT, preserve_rx)
        .await
        .expect("a user command queued behind a probe result must still be answered")
        .expect("the reply channel must be fulfilled");
    assert_eq!(
        preserve,
        Ok(()),
        "a background probe must never make a user command fail"
    );

    // 第二轮：暂存的命令已在本轮落盘后应用。
    prompt_tx.send(plain_prompt("turn-after")).await.unwrap();
    let next = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("the follow-up turn must finish")
        .expect("the turn channel must stay open");
    assert!(
        matches!(next, TurnEvent::Finished { .. }),
        "the follow-up turn must finish normally"
    );

    let counts = recorded_image_counts(&counts);
    assert_eq!(
        counts,
        vec![IMAGES, UPPER],
        "the mid-turn command must be stored and applied at the turn boundary: {counts:?}"
    );

    handle.abort();
}

// ---- `/context` 元数据同步：四个命令各写一次 inspector -------------------

/// 造一个带审批路径与工具注册表的 agent + 一个空的 `ContextInspector`。
///
/// inspector 初值故意与「切模型后应有的值」不同（窗口 / 阈值 / 比例都是占位），
/// 这样同步漏写就会在断言处暴露，而不是恰好等于默认值蒙混过关。
fn inspector_fixture(
    provider: &Arc<dyn yi_agent_core::Provider>,
    tools: Arc<yi_agent_core::ToolRegistry>,
    config: yi_agent_core::AgentConfig,
) -> (
    yi_agent_core::Agent,
    Arc<yi_agent_core::ContextInspector>,
    Arc<yi_agent_core::permission::PermissionChecker>,
) {
    let checker = Arc::new(yi_agent_core::permission::PermissionChecker::new(
        yi_agent_core::permission::PermissionsConfig::default(),
        yi_agent_core::autonomy::YoloSwitch::new(false),
        std::path::PathBuf::from("/tmp/yi-agent-app-server-test"),
        Arc::new(|_cmd: &str| None),
    ));
    let (_decision_tx, decision_rx) = mpsc::channel::<(u64, Decision)>(16);
    let rx_arc = Arc::new(Mutex::new(decision_rx));
    let agent = yi_agent_core::Agent::new(provider.clone(), tools.clone(), config)
        .with_permission(checker.clone(), rx_arc);
    // 占位初值：模型名与窗口都与「切过去之后」不同。
    let placeholder = yi_agent_core::context_status::ContextMetadata {
        model: "placeholder".into(),
        context_window: 1,
        context_window_is_default: true,
        compact_threshold: None,
        compact_ratio: None,
        request_max_images: None,
        preserve_thinking: true,
        ..yi_agent_core::context_status::ContextMetadata::default()
    };
    let inspector = Arc::new(yi_agent_core::ContextInspector::new(
        agent.session_handle(),
        placeholder,
    ));
    (agent, inspector, checker)
}

/// `SetModel` 成功后，`model` / `context_window` / `context_window_is_default` /
/// `compact_threshold` / `compact_ratio` / `request_max_images` 六个跟随模型的字段
/// 必须一起刷新。
#[tokio::test]
async fn set_model_syncs_context_inspector_metadata() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(yi_agent_core::ToolRegistry::new());

    let (agent, inspector, _checker) =
        inspector_fixture(&provider, tools, yi_agent_core::AgentConfig::default());

    // 切到的条目：显式窗口 + 图片上限，compact_ratio 取 cfg 值。
    let mut effective = crate::test_support::test_config();
    effective.model = "switched-model".into();
    effective.model_context_length = Some(100_000);
    effective.compact_ratio = 80;
    effective.model_max_images = Some(7);

    let (reply, answer) = oneshot::channel();
    let mut cmd_config = yi_agent_core::AgentConfig::default();
    let (_agent, _result) = apply_session_command(
        agent,
        SessionCommand::SetModel {
            effective: Box::new(effective),
            model_ref: Some("B".into()),
            reply,
        },
        &mut provider,
        &mut cmd_config,
        &store,
        "thread-ctx-set-model",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        Some(&inspector),
    )
    .await;
    answer.await.unwrap().unwrap();

    let snapshot = inspector.snapshot();
    assert_eq!(
        snapshot.model, "switched-model",
        "model must follow the switch"
    );
    assert_eq!(snapshot.context_window, 100_000);
    assert!(!snapshot.context_window_is_default);
    assert_eq!(snapshot.compact_ratio, Some(80));
    assert_eq!(
        snapshot.compact_threshold,
        Some(80_000),
        "threshold must be window * ratio / 100"
    );
    assert_eq!(snapshot.request_max_images, Some(7));
}

/// `HotApplyImageLimit` 成功后只改 `request_max_images`，其余字段原样。
#[tokio::test]
async fn hot_apply_image_limit_syncs_context_inspector() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(yi_agent_core::ToolRegistry::new());
    let (agent, inspector, _checker) =
        inspector_fixture(&provider, tools, yi_agent_core::AgentConfig::default());

    let mut cmd_config = yi_agent_core::AgentConfig::default();
    let (_agent, result) = apply_session_command(
        agent,
        SessionCommand::HotApplyImageLimit { max_images: 9 },
        &mut provider,
        &mut cmd_config,
        &store,
        "thread-ctx-hot-image",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        Some(&inspector),
    )
    .await;
    assert!(result.is_ok(), "the hot apply must succeed: {result:?}");

    let snapshot = inspector.snapshot();
    assert_eq!(snapshot.request_max_images, Some(9));
    // 占位值原样：同步不该顺手改别的字段。
    assert_eq!(snapshot.model, "placeholder");
    assert_eq!(snapshot.context_window, 1);
}

/// `SetPreserveThinking` 成功后同步 `preserve_thinking`。
#[tokio::test]
async fn set_preserve_thinking_syncs_context_inspector() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(yi_agent_core::ToolRegistry::new());
    let mut config = yi_agent_core::AgentConfig {
        preserve_thinking: true,
        ..yi_agent_core::AgentConfig::default()
    };
    let (agent, inspector, _checker) = inspector_fixture(&provider, tools, config.clone());
    assert!(inspector.snapshot().preserve_thinking, "starts on");

    let (reply, answer) = oneshot::channel();
    let (_agent, _result) = apply_session_command(
        agent,
        SessionCommand::SetPreserveThinking {
            preserve: false,
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "thread-ctx-preserve",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        Some(&inspector),
    )
    .await;
    answer.await.unwrap().unwrap();

    assert!(
        !inspector.snapshot().preserve_thinking,
        "the inspector must observe the switch"
    );
}

/// `ReloadMcp` 成功后按重建后的工具集重算内置 / MCP 工具桶。
///
/// 起点 registry 有一个内置工具、inspector 工具桶为 0；一个空 MCP manager 的
/// reload 不新增工具，但同步逻辑仍应把内置工具的占用写进元数据（0 -> 非 0）。
#[tokio::test]
async fn reload_mcp_syncs_tool_buckets() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(Arc::new(FakeBash));
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(registry);
    let (agent, inspector, _checker) =
        inspector_fixture(&provider, tools, yi_agent_core::AgentConfig::default());
    assert_eq!(inspector.snapshot().breakdown.builtin_tools.count, 0);

    let mcp = yi_agent_mcp::McpManager::empty();
    let (reply, answer) = oneshot::channel();
    let mut cmd_config = yi_agent_core::AgentConfig::default();
    let (_agent, _result) = apply_session_command(
        agent,
        SessionCommand::ReloadMcp { reply },
        &mut provider,
        &mut cmd_config,
        &store,
        "thread-ctx-reload-mcp",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        Some(&mcp),
        &std::env::temp_dir(),
        &mut Default::default(),
        Some(&inspector),
    )
    .await;
    // 空 manager reload 不应报错；回执成功即可。
    let _ = answer.await;

    let breakdown = inspector.snapshot().breakdown;
    assert!(
        breakdown.builtin_tools.count >= 1,
        "the builtin bash tool must be counted after reload: {breakdown:?}"
    );
    assert!(
        breakdown.builtin_tools.tokens > 0,
        "the builtin tool's schema must contribute tokens: {breakdown:?}"
    );
}

/// `ui/settings/read|write` 必须透传 `lead_max_auto_exchanges`：首次读回默认 6，
/// 写 15 后回 `ok: true` 且再读为 15。这条穿过真实的 RPC 层——键名与
/// `settings_store` 常量之间接错线只在 RPC 层暴露。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_read_and_write_lead_max_auto_exchanges() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"][crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY],
        crate::settings_store::DEFAULT_LEAD_MAX_AUTO_EXCHANGES,
        "the default limit must be reported: {v}"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"lead_max_auto_exchanges":15}}"#,
    )
    .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["result"]["ok"], true, "got {v}");

    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(
        v["result"][crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY],
        15,
        "the written limit must round-trip: {v}"
    );
    assert_eq!(
        crate::settings_store::load_lead_max_auto_exchanges(dir.path()),
        15
    );
}

/// 越界或类型错误的值一律 `-32602`，且磁盘值保持原状——与字号/主题同一口径：
/// 先校验再落盘，非法值不该把磁盘写坏。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_out_of_range_lead_max_auto_exchanges() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 7).unwrap();

    for (id, raw) in [(2u64, "0"), (3, "51"), (4, "\"10\""), (5, "-3")] {
        h.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"ui/settings/write","params":{{"lead_max_auto_exchanges":{raw}}}}}"#
        ))
        .await;
        let v = read_response(&mut h, id).await;
        assert_eq!(
            v["error"]["code"], -32602,
            "raw {raw} must be rejected: {v}"
        );
        assert_eq!(
            crate::settings_store::load_lead_max_auto_exchanges(dir.path()),
            7,
            "a rejected value must leave the disk untouched (raw {raw})"
        );
    }
}

/// `model/setSubagentRole` 改的是机器级持久配置，与 `model/setDefault` /
/// `model/setSubagent` 同档：`Observe` 必须被拒，`Control` 放行。
///
/// 门禁在参数解析之前，所以 `Observe` 那条连合法载荷都不用给——拒绝的理由必须
/// 是权限而不是「参数不对」。`Control` 那条则必须真的走到业务层（本例里 `role`
/// 非法，得到的是参数错误而非 -32014），证明门禁只挡最低档。
#[tokio::test(flavor = "multi_thread")]
async fn subagent_role_rpc_requires_control_scope() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":30,"method":"model/setSubagentRole","params":{"role":"explore","name":"A"}}"#,
    )
    .await;
    let v = read_response(&mut h, 30).await;
    assert_eq!(
        v["error"]["code"], -32014,
        "an Observe client must not write a role binding: {v}"
    );
    assert!(
        v.get("result").is_none(),
        "a refused write must not carry a result: {v}"
    );
    h.shutdown().await;

    let mut h = Harness::with_scope(Scope::Control).await;
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":31,"method":"model/setSubagentRole","params":{"role":"not-a-role","name":"A"}}"#,
    )
    .await;
    let v = read_response(&mut h, 31).await;
    assert_eq!(
        v["error"]["code"], -32602,
        "Control must reach the business layer, where the bad role is a parameter error: {v}"
    );
    h.shutdown().await;
}

/// 界面语言：`ui/settings/read` 缺省回 `auto`，write 落盘后可读回。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_language_round_trips() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["result"]["language"], "auto",
        "default before any write: {v}"
    );

    // 大小写敏感地落盘：写 `ZH-CN` 也必须读回规范的 `zh-CN`。
    h.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"language":"ZH-CN"}}"#,
    )
    .await;
    let v = read_response(&mut h, 3).await;
    assert!(v.get("error").is_none(), "{v}");

    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["language"], "zh-CN", "{v}");
    assert_eq!(
        crate::settings_store::load_language(dir.path()),
        crate::settings_store::Language::ZhCn,
        "the choice must be on disk for the next boot"
    );

    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"ui/settings/write","params":{"language":"en"}}"#)
        .await;
    let v = read_response(&mut h, 5).await;
    assert!(v.get("error").is_none(), "{v}");
    h.send(r#"{"jsonrpc":"2.0","id":6,"method":"ui/settings/read","params":{}}"#)
        .await;
    let v = read_response(&mut h, 6).await;
    assert_eq!(v["result"]["language"], "en", "{v}");
    h.shutdown().await;
}

/// 非法语言必须被拒绝（先校验后落盘），且同请求里有效的 `theme` 不得被写一半。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_rejects_an_unknown_language() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"theme":"light","language":"fr"}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");

    // 非字符串同样非法：非法值不该落盘，也不该把同请求的 theme 写一半。
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"ui/settings/write","params":{"language":5}}"#)
        .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");

    assert_eq!(
        crate::settings_store::load_language(dir.path()),
        crate::settings_store::Language::Auto,
        "a rejected value must not be persisted"
    );
    assert_eq!(
        crate::settings_store::load(dir.path()),
        crate::settings_store::Theme::Auto,
        "a rejected language must not write half of the request"
    );

    // 反向：language 合法但 theme 非法时，language 同样**不能**先落盘。
    // 校验必须先于任何持久化，否则多键请求会留下「只写了一半」的磁盘状态。
    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"ui/settings/write","params":{"language":"en","theme":"bogus"}}"#)
        .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");
    assert_eq!(
        crate::settings_store::load_language(dir.path()),
        crate::settings_store::Language::Auto,
        "language must not be persisted when a sibling key in the same request is invalid"
    );

    // 同口径：合法的 font_scale 也不得在 tag_names 非法时先落盘。
    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"ui/settings/write","params":{"font_scale_desktop":"large","tag_names":{"bad":"x"}}}"#)
        .await;
    let v = read_response(&mut h, 5).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32602), "{v}");
    assert_eq!(
        crate::settings_store::load_font_scale(
            dir.path(),
            crate::settings_store::FontScalePlatform::Desktop
        ),
        None,
        "font_scale must not be persisted when tag_names in the same request is invalid"
    );
    h.shutdown().await;
}

/// 语言落盘后必须广播全局帧 `ui/language/updated`，让其它设备立即跟随。
#[tokio::test(flavor = "multi_thread")]
async fn ui_settings_write_broadcasts_language_updated() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = pin_test_config(dir.path());
    let mut h = Harness::with_config(cfg, build_test_agent, Duration::from_secs(5));
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"ui/settings/write","params":{"language":"en"}}"#)
        .await;
    let v = read_response(&mut h, 2).await;
    assert!(v.get("error").is_none(), "{v}");

    let ev = read_until_method(&mut h, "ui/language/updated").await;
    assert_eq!(ev["params"]["language"], "en", "{ev}");
    h.shutdown().await;
}

// ---- `min(用户上限, 模型上限)`：切模型与热应用都必须守住用户上限 ----------

/// `SetModel` 只换**模型**上限，用户配置的上限必须原样保留，inspector 报取小值。
///
/// 破坏方式：把用户上限也写进 `request_max_images`。那样切到一个更宽松的模型
/// 会顺手抹掉用户「最多 2 张」的偏好；切到更严的模型又会把用户值覆盖成模型值，
/// 于是「用户设置」在第一次切模型后就永久丢失。
#[tokio::test]
async fn set_model_keeps_the_user_image_cap_and_reports_the_minimum() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(yi_agent_core::ToolRegistry::new());

    // 起点：用户上限 2，模型上限 3。
    let mut config = yi_agent_core::AgentConfig {
        request_max_images: Some(3),
        user_max_history_images: Some(2),
        ..yi_agent_core::AgentConfig::default()
    };
    let (agent, inspector, _checker) = inspector_fixture(&provider, tools, config.clone());

    // 切到一个更宽松的条目：模型上限 9，仍然只该裁到用户设定的 2。
    let mut effective = crate::test_support::test_config();
    effective.model = "switched-model".into();
    effective.model_max_images = Some(9);

    let (reply, answer) = oneshot::channel();
    let (agent, _result) = apply_session_command(
        agent,
        SessionCommand::SetModel {
            effective: Box::new(effective),
            model_ref: Some("B".into()),
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "thread-vision-set-model",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        Some(&inspector),
    )
    .await;
    answer.await.unwrap().unwrap();

    assert_eq!(
        agent.config().request_max_images,
        Some(9),
        "the model cap must follow the switched entry"
    );
    assert_eq!(
        agent.config().user_max_history_images,
        Some(2),
        "switching models must never overwrite the user cap"
    );
    assert_eq!(
        inspector.snapshot().request_max_images,
        Some(2),
        "the card must report min(user 2, model 9)"
    );
}

/// `HotApplyImageLimit` 只改模型上限，用户上限不变，卡片报取小值。
///
/// 探测出的上限若是 9 而用户设了 2，真正生效的仍是 2：卡片报 9 会让用户以为
/// 「我设的 2 没生效」，进而反复重试。
#[tokio::test]
async fn hot_apply_image_limit_keeps_the_user_cap_and_reports_the_minimum() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(yi_agent_core::ToolRegistry::new());

    let mut config = yi_agent_core::AgentConfig {
        request_max_images: None,
        user_max_history_images: Some(2),
        ..yi_agent_core::AgentConfig::default()
    };
    let (agent, inspector, _checker) = inspector_fixture(&provider, tools, config.clone());

    let (agent, result) = apply_session_command(
        agent,
        SessionCommand::HotApplyImageLimit { max_images: 9 },
        &mut provider,
        &mut config,
        &store,
        "thread-vision-hot-apply",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        Some(&inspector),
    )
    .await;
    assert!(result.is_ok(), "the hot apply must succeed: {result:?}");

    assert_eq!(
        agent.config().request_max_images,
        Some(9),
        "the probe result is the model cap"
    );
    assert_eq!(
        agent.config().user_max_history_images,
        Some(2),
        "the probe must not overwrite the user cap"
    );
    assert_eq!(
        inspector.snapshot().request_max_images,
        Some(2),
        "the card must report min(user 2, model 9)"
    );
}

/// 用户上限更宽松时，模型上限才是真正的约束：卡片报模型值。
#[tokio::test]
async fn hot_apply_image_limit_reports_the_model_cap_when_it_is_smaller() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools: Arc<yi_agent_core::ToolRegistry> = Arc::new(yi_agent_core::ToolRegistry::new());

    let mut config = yi_agent_core::AgentConfig {
        request_max_images: None,
        user_max_history_images: Some(50),
        ..yi_agent_core::AgentConfig::default()
    };
    let (agent, inspector, _checker) = inspector_fixture(&provider, tools, config.clone());

    let (_agent, result) = apply_session_command(
        agent,
        SessionCommand::HotApplyImageLimit { max_images: 4 },
        &mut provider,
        &mut config,
        &store,
        "thread-vision-hot-apply-min",
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        None,
        &std::env::temp_dir(),
        &mut Default::default(),
        Some(&inspector),
    )
    .await;
    assert!(result.is_ok(), "the hot apply must succeed: {result:?}");
    assert_eq!(
        inspector.snapshot().request_max_images,
        Some(4),
        "the model limit is the binding one here"
    );
}

// ---------------------------------------------------------------------------
// `thread/start` permissionMode / reasoningEffort (new-thread draft workspace)
// ---------------------------------------------------------------------------

/// 造一份带模型能力的单条目清单：`supported` 为生效通道（Anthropic → anthropic）
/// 的探测结论。`thread/start` 的校验读 serve-loop 的 `models_path`（隔离目录），
/// 工厂 watcher 用同一份固定快照，故两处读者看到的条目一致。
fn capability_catalog(
    name: &str,
    model: &str,
    supported: &[&str],
) -> yi_agent_runtime::models::ModelCatalog {
    use yi_agent_runtime::models::{
        ChannelCapability, ModelCatalog, ModelEntry, ModelProvider, ReasoningCapabilities,
    };
    ModelCatalog {
        models: vec![ModelEntry {
            name: name.to_string(),
            provider: ModelProvider::Anthropic,
            api_url: "https://cap.example".into(),
            model: model.into(),
            api_key: "k".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: Some(ReasoningCapabilities {
                anthropic: Some(ChannelCapability {
                    supported: supported.iter().map(|s| s.to_string()).collect(),
                    probed_at: 1,
                    error: None,
                }),
                ..Default::default()
            }),
            context_length: None,
            limits: None,
        }],
        default_model: Some(name.to_string()),
        ..Default::default()
    }
}

/// 带真实 `production_factory` 的 harness：只有这个工厂会读取
/// `ctx.reasoning_effort`，故 effort 覆盖真的进入 agent 配置。
async fn harness_with_catalog(
    catalog: &yi_agent_runtime::models::ModelCatalog,
) -> (Harness, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.provider = "openai".to_string();
    cfg.api_key = "k".to_string();
    let factory = production_factory(
        cfg.clone(),
        test_theme(),
        fixed_watcher(Arc::new(catalog.clone())),
    );
    let h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    yi_agent_runtime::models::save_catalog_to(&h._models_dir.path().join("models.json"), catalog)
        .unwrap();
    (h, dir)
}

/// `thread/start` 必须接受 `permissionMode` / `reasoningEffort`，把它们用于建出
/// 的 agent、写进 `ThreadMeta`，并在响应与随后的 `thread/resume` 中回显。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_applies_permission_mode_and_reasoning_effort() {
    let catalog = model_catalog_entries(Some("A"));
    let (mut h, dir) = harness_with_catalog(&catalog).await;
    initialize(&mut h).await;

    let res = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({
            "permissionMode": "yolo",
            "reasoningEffort": "high",
        }),
    )
    .await;
    assert!(res.get("error").is_none(), "got {res}");
    assert_eq!(res["result"]["permission_mode"], "yolo", "got {res}");
    assert_eq!(res["result"]["reasoning_effort"], "high", "got {res}");

    let tid = res["result"]["thread_id"].as_str().unwrap().to_string();
    let meta = crate::thread_store::ThreadStore::new(dir.path())
        .read_meta(&tid)
        .expect("read_meta must not fail")
        .expect("thread meta must persist");
    assert_eq!(
        meta.permission_mode,
        crate::thread_store::ThreadMode::Yolo,
        "permission mode must be persisted"
    );
    assert_eq!(
        meta.reasoning_effort.as_deref(),
        Some("high"),
        "reasoning effort override must be persisted"
    );

    let resumed = rpc(
        &mut h,
        3,
        "thread/resume",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert!(resumed.get("error").is_none(), "got {resumed}");
    assert_eq!(
        resumed["result"]["permission_mode"], "yolo",
        "got {resumed}"
    );
    assert_eq!(
        resumed["result"]["reasoning_effort"], "high",
        "got {resumed}"
    );
    h.shutdown().await;
}

/// 非法 `permissionMode`（含非字符串）必须被拒 `-32602`，且错误消息点明合法值。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_rejects_invalid_permission_mode() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    let res = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({ "permissionMode": "admin" }),
    )
    .await;
    assert_eq!(res["error"]["code"], -32602, "got {res}");
    assert_eq!(
        res["error"]["message"], "mode must be \"normal\" or \"yolo\"",
        "got {res}"
    );
    h.shutdown().await;
}

/// 模型能力明确不支持所传档位时必须优雅回退为 `None`（模型默认），
/// 不失败 `thread/start`。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_falls_back_when_reasoning_effort_unsupported() {
    let catalog = capability_catalog("L", "model-l", &["low", "medium"]);
    let (mut h, dir) = harness_with_catalog(&catalog).await;
    initialize(&mut h).await;

    // A supported tier is applied and persisted — proves the override path is live.
    let supported = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({ "reasoningEffort": "low" }),
    )
    .await;
    assert!(supported.get("error").is_none(), "got {supported}");
    assert_eq!(
        supported["result"]["reasoning_effort"], "low",
        "a supported effort must be applied: {supported}"
    );
    let supported_tid = supported["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let supported_meta = crate::thread_store::ThreadStore::new(dir.path())
        .read_meta(&supported_tid)
        .expect("read_meta must not fail")
        .expect("thread meta must persist");
    assert_eq!(
        supported_meta.reasoning_effort.as_deref(),
        Some("low"),
        "a supported override must be persisted"
    );

    // A model-unsupported tier degrades to None instead of failing thread/start.
    let unsupported = rpc(
        &mut h,
        3,
        "thread/start",
        serde_json::json!({ "reasoningEffort": "xhigh" }),
    )
    .await;
    assert!(unsupported.get("error").is_none(), "got {unsupported}");
    assert_ne!(
        unsupported["result"]["reasoning_effort"], "xhigh",
        "got {unsupported}"
    );
    assert!(
        unsupported["result"]["reasoning_effort"].is_null(),
        "unsupported effort must fall back to None: {unsupported}"
    );
    let unsupported_tid = unsupported["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let unsupported_meta = crate::thread_store::ThreadStore::new(dir.path())
        .read_meta(&unsupported_tid)
        .expect("read_meta must not fail")
        .expect("thread meta must persist");
    assert_eq!(
        unsupported_meta.reasoning_effort, None,
        "a dropped override must not be persisted"
    );

    // A string outside the 7-tier whitelist also falls back gracefully.
    let bogus = rpc(
        &mut h,
        4,
        "thread/start",
        serde_json::json!({ "reasoningEffort": "bogus" }),
    )
    .await;
    assert!(bogus.get("error").is_none(), "got {bogus}");
    assert!(
        bogus["result"]["reasoning_effort"].is_null(),
        "an unknown tier must fall back to None: {bogus}"
    );

    // A non-string (non-null) value is a params error.
    let non_string = rpc(
        &mut h,
        5,
        "thread/start",
        serde_json::json!({ "reasoningEffort": 7 }),
    )
    .await;
    assert_eq!(
        non_string["error"]["code"], -32602,
        "non-string effort must be rejected: {non_string}"
    );
    h.shutdown().await;
}

/// 显式 `permissionMode: "normal"` 必须能覆盖启动配置 `cfg.yolo = true`；
/// 只有缺省/`null` 才跟随 `cfg.yolo`。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_explicit_normal_overrides_config_yolo() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.yolo = true;
    let mut h = Harness::with_cfg(cfg).await;
    initialize(&mut h).await;

    let res = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({ "permissionMode": "normal" }),
    )
    .await;
    assert!(res.get("error").is_none(), "got {res}");
    assert_eq!(res["result"]["permission_mode"], "normal", "got {res}");
    let tid = res["result"]["thread_id"].as_str().unwrap().to_string();
    let meta = crate::thread_store::ThreadStore::new(dir.path())
        .read_meta(&tid)
        .expect("read_meta must not fail")
        .expect("thread meta must persist");
    assert_eq!(
        meta.permission_mode,
        crate::thread_store::ThreadMode::Normal,
        "explicit normal must override cfg.yolo"
    );

    // 缺省（不传 permissionMode）仍跟随 cfg.yolo。
    let res2 = rpc(&mut h, 3, "thread/start", serde_json::json!({})).await;
    assert!(res2.get("error").is_none(), "got {res2}");
    assert_eq!(
        res2["result"]["permission_mode"], "yolo",
        "omitting permissionMode must inherit cfg.yolo: {res2}"
    );
    h.shutdown().await;
}

/// `SetModel` 成功后会更新 driver 持有的 `provider` / `config` 句柄：后续
/// 不换 provider 的重建臂（如 `HotApplyImageLimit`）必须从新句柄重建，绝不
/// 回退到切模型前的旧 provider / 旧配置。
#[tokio::test]
async fn set_model_updates_driver_provider_for_subsequent_rebuilds() {
    let initial_provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut provider = Arc::clone(&initial_provider);
    let mut config = yi_agent_core::AgentConfig::default();
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools = Arc::new(yi_agent_core::ToolRegistry::new());
    let agent = yi_agent_core::Agent::new(Arc::clone(&provider), tools, config.clone());
    let status = ThreadSession::new_status();
    let mut pending = crate::server::turn::persist::PendingPersistence::default();

    let mut effective = crate::test_support::test_config();
    effective.model = "updated-model".into();
    effective.api_url = "https://updated.example/v1".into();

    let (reply, answer) = oneshot::channel();
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::SetModel {
            effective: Box::new(effective),
            model_ref: Some("M".into()),
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "t-provider-sync",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok());
    assert!(answer.await.unwrap().is_ok());
    assert!(
        !Arc::ptr_eq(&provider, &initial_provider),
        "SetModel must update the driver's provider handle"
    );
    assert_eq!(config.model, "updated-model");

    let provider_after_set = Arc::clone(&provider);
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::HotApplyImageLimit { max_images: 8 },
        &mut provider,
        &mut config,
        &store,
        "t-provider-sync",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok());
    assert!(Arc::ptr_eq(&provider, &provider_after_set));
    assert_eq!(agent.config().model, "updated-model");
    assert_eq!(agent.config().request_max_images, Some(8));
    assert_eq!(config.request_max_images, Some(8));
}

/// `model/upsert` 保存后发来的 `SessionCommand::HotRefreshModel` 必须在
/// 下一个轮次边界重建 `Agent` 与 `provider`，并正确处理会话级 effort 覆盖：
/// - `preserve_session_effort = true`（会话有显式 effort 覆盖）时保留当前
///   `gen_params.reasoning_effort`，不被条目默认值冲掉；
/// - `preserve_session_effort = false`（会话跟随条目默认）时采用 `effective`
///   里的新档位；
/// - `build_provider` 失败（如未知 provider）时不崩溃、原样保留旧 agent 与旧
///   provider，绝不半重建。
#[tokio::test]
async fn hot_refresh_model_updates_provider_and_respects_effort_override() {
    let initial_provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut provider = Arc::clone(&initial_provider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, _client) = test_hub(server_w);
    let mut frames = BufReader::new(client_r);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools = Arc::new(yi_agent_core::ToolRegistry::new());

    // 起点：会话当前带一个用户显式设置的 effort 覆盖（"high"）。
    let mut config = yi_agent_core::AgentConfig {
        model: "old-model".into(),
        ..yi_agent_core::AgentConfig::default()
    };
    config.gen_params.reasoning_effort = Some("high".into());
    let agent = yi_agent_core::Agent::new(Arc::clone(&provider), tools, config.clone());
    let status = ThreadSession::new_status();
    let mut pending = crate::server::turn::persist::PendingPersistence::default();

    // effective 指向新条目：model 与 effort 默认值都变了。
    let mut effective = crate::test_support::test_config();
    effective.model = "new-model".into();
    effective.api_url = "https://new.example/v1".into();
    effective.reasoning_effort = Some("low".into());

    // (1) preserve_session_effort = true：保留会话的 "high"。
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::HotRefreshModel {
            effective: Box::new(effective.clone()),
            model_ref: Some("M".into()),
            preserve_session_effort: true,
        },
        &mut provider,
        &mut config,
        &store,
        "t-hot-refresh",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok(), "hot refresh must not report an error: {res:?}");
    assert!(
        !Arc::ptr_eq(&provider, &initial_provider),
        "HotRefreshModel must rebuild the provider from effective"
    );
    assert_eq!(agent.config().model, "new-model");
    assert_eq!(
        agent.config().gen_params.reasoning_effort.as_deref(),
        Some("high"),
        "a session-level effort override must survive a hot model refresh"
    );
    assert_eq!(config.model, "new-model");
    // 模型确实变了：必须广播 `thread/modelChanged`，否则客户端的模型名会停在旧值。
    let changed = read_notification_frame(&mut frames).await;
    assert_eq!(changed["method"], "thread/modelChanged", "got {changed}");
    assert_eq!(changed["params"]["thread_id"], "t-hot-refresh");
    assert_eq!(changed["params"]["model"], "new-model");

    // (2) preserve_session_effort = false：沿用上一步的 agent（effort 仍是
    // "high"），派发后应被 effective 的 "low" 覆盖——证明热刷新确实改写了
    // 已存在的会话级 effort，而不是只对 effort 为空的 agent 生效。
    assert_eq!(
        agent.config().gen_params.reasoning_effort.as_deref(),
        Some("high"),
        "precondition: the agent still carries the previous effort"
    );
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::HotRefreshModel {
            effective: Box::new(effective.clone()),
            model_ref: Some("M".into()),
            preserve_session_effort: false,
        },
        &mut provider,
        &mut config,
        &store,
        "t-hot-refresh",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok());
    assert_eq!(
        agent.config().gen_params.reasoning_effort.as_deref(),
        Some("low"),
        "without a session override the entry default must overwrite the previous effort"
    );
    // 模型未变（仍 "new-model"）：不得重复广播。
    assert!(
        no_notification_within(&mut frames).await,
        "no thread/modelChanged when the model did not change"
    );

    // (2b) 只改 api_url、模型不变：不广播 `thread/modelChanged`。
    let mut same_model = effective.clone();
    same_model.api_url = "https://other.example/v1".into();
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::HotRefreshModel {
            effective: Box::new(same_model),
            model_ref: Some("M".into()),
            preserve_session_effort: true,
        },
        &mut provider,
        &mut config,
        &store,
        "t-hot-refresh",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok());
    assert_eq!(agent.config().model, "new-model");
    assert!(
        no_notification_within(&mut frames).await,
        "an api_url-only change must not emit thread/modelChanged"
    );

    // (3) build_provider 失败：保留旧 provider 与旧 agent，不崩溃也不半重建。
    let provider_before = Arc::clone(&provider);
    let mut invalid = effective.clone();
    invalid.provider = "unknown".into();
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::HotRefreshModel {
            effective: Box::new(invalid),
            model_ref: Some("M".into()),
            preserve_session_effort: false,
        },
        &mut provider,
        &mut config,
        &store,
        "t-hot-refresh",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok(), "a failed hot refresh is not an error: {res:?}");
    assert!(
        Arc::ptr_eq(&provider, &provider_before),
        "a failed hot refresh must keep the previous provider handle"
    );
    assert_eq!(
        agent.config().model,
        "new-model",
        "a failed hot refresh must keep the previous agent intact"
    );
}

/// 读一条出站帧（`test_hub` 的 stdout 泵写出的 JSON-RPC 帧）。
async fn read_notification_frame(
    frames: &mut tokio::io::BufReader<tokio::io::DuplexStream>,
) -> serde_json::Value {
    let mut buf = String::new();
    let n = tokio::time::timeout(EVENT_WAIT, frames.read_line(&mut buf))
        .await
        .expect("timed out waiting for a notification frame")
        .expect("reading a notification frame failed");
    assert!(
        n > 0,
        "unexpected EOF while waiting for a notification frame"
    );
    serde_json::from_str(buf.trim()).expect("notification frame must be JSON")
}

/// `within` 内没有任何出站帧即返回 true（`thread/modelChanged` 不得发出时用）。
async fn no_notification_within(
    frames: &mut tokio::io::BufReader<tokio::io::DuplexStream>,
) -> bool {
    let mut buf = String::new();
    match tokio::time::timeout(
        std::time::Duration::from_millis(200),
        frames.read_line(&mut buf),
    )
    .await
    {
        Err(_) => true,
        Ok(Ok(0)) => true,
        Ok(Ok(_)) => {
            panic!("unexpected outbound frame: {buf}");
        }
        Ok(Err(error)) => panic!("reading the outbound stream failed: {error}"),
    }
}
