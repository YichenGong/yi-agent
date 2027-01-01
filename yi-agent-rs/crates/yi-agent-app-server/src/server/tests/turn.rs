use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn an_in_flight_turn_leaves_a_checkpoint() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_checkpoint_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"do work"}}]}}}}"#
    ))
    .await;

    // 等到**助手 item** 的 item/completed 出现 —— 说明这一块文本已 finalize、
    // checkpoint 已被标脏。注意不能只等第一个 item/completed：turn 开启时发
    // 的用户 item 也是 item/completed，只等"第一个"会在助手文本 finalize 之前
    // 就 break，断言便退化成只校验 turn-start 那次写入（那时 flush 分支从未跑过）。
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("item/completed")
            && v["params"]["item"]["type"] == serde_json::json!("agentMessage")
        {
            break;
        }
    }

    let partial = dir
        .path()
        .join(".yi-agent/threads")
        .join(format!("{tid}.partial.json"));
    // checkpoint 是去抖写的，轮询等待。这里只接受"已 finalize 的助手 item 也
    // 在盘上"的版本：turn-start 那次写入只有用户 item（items 长度 1），
    // 助手 item 只能由 500ms tick 的 flush 分支落盘。
    let mut saved: Option<serde_json::Value> = None;
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        if let Ok(t) = std::fs::read_to_string(&partial) {
            let v: serde_json::Value = serde_json::from_str(&t).unwrap();
            if v["items"].as_array().map(|a| a.len() >= 2).unwrap_or(false) {
                saved = Some(v);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let saved = saved.expect(
        "checkpoint must carry the finalized assistant item; only the debounced flush can write it",
    );
    let items = saved["items"].as_array().unwrap();
    // turn-start 那次写入只有用户 item（长度 1）；助手 item 只能由 flush 落盘。
    assert!(
        items.len() >= 2,
        "checkpoint must carry the finalized assistant item (turn-start write has only the user item): {items:?}"
    );
    assert_eq!(
        items[0]["type"],
        serde_json::json!("userMessage"),
        "checkpoint must carry the opening user item: {items:?}"
    );
    assert_eq!(
        items[0]["text"],
        serde_json::json!("do work"),
        "checkpoint must carry the prompt: {items:?}"
    );
    let assistant = items
        .iter()
        .find(|i| i["type"] == serde_json::json!("agentMessage"))
        .unwrap_or_else(|| {
            panic!("checkpoint must carry the finalized assistant item; only the debounced flush can write it: {items:?}")
        });
    assert_eq!(
        assistant["text"],
        serde_json::json!("a"),
        "checkpoint must carry the finalized assistant text: {items:?}"
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_completed_turn_removes_its_checkpoint() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hello"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }
    let partial = dir
        .path()
        .join(".yi-agent/threads")
        .join(format!("{tid}.partial.json"));
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        if !partial.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !partial.exists(),
        "a finished turn must not leave a checkpoint"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_start_emits_full_notification_sequence() {
    let mut h = Harness::new();
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    let mut methods: Vec<String> = Vec::new();
    let mut resp_turn_id: Option<String> = None;
    let mut completed: Option<serde_json::Value> = None;
    let mut running_status: Option<String> = None;
    // 本轮开启项(用户提问)的 item/started 形状。
    let mut opener: Option<serde_json::Value> = None;
    for _ in 0..14 {
        let v = h.read_value().await;
        if let Some(m) = v.get("method").and_then(|m| m.as_str()) {
            methods.push(m.to_string());
            if m == "thread/status/updated" {
                running_status = v["params"]["status"].as_str().map(|s| s.to_string());
            }
            if m == "item/started" && opener.is_none() {
                opener = Some(v["params"]["item"].clone());
            }
            if m == "turn/completed" {
                completed = Some(v);
                break;
            }
        } else if v.get("id") == Some(&serde_json::json!(3)) {
            resp_turn_id = v["result"]["turn_id"].as_str().map(|s| s.to_string());
        }
    }

    assert_eq!(
        methods,
        vec![
            "turn/started",
            // 本轮开启项:用户提问(用户气泡)必须排在 agent 任何 item 之前,
            // 否则实时观看与事后回放的顺序不一致(点开时开场白跑到最底部)。
            "item/started",
            "item/completed",
            // turn/start 在 turn/started 之后立刻推 Running 状态,先于 turn 正文。
            "thread/status/updated",
            // 委派就绪与否在本轮正文之前宣告:客户端必须在模型开始产出前知道
            // `spawn_agent` 这一轮能不能用,而不是等工具调用失败才发现。
            "thread/delegationStatus/updated",
            "item/started",
            "item/delta",
            // `Done` 会先 finalize 打开的 agentMessage,故 turn/completed
            // 之前必有一条 item/completed(见 Translator::finish_turn)。
            "item/completed",
            "turn/completed"
        ],
        "unexpected notification sequence"
    );
    let opener = opener.expect("the turn must open with an item");
    assert_eq!(
        opener["type"], "userMessage",
        "the first item of a turn must be the user's own message: {opener}"
    );
    assert_eq!(opener["text"], "hi");
    assert_eq!(
        opener["id"],
        format!("user-{}", resp_turn_id.as_deref().unwrap_or_default()),
        "the opener id must match the wire id, so the persisted turn and a \
         live client agree on identity: {opener}"
    );
    assert_eq!(
        running_status.as_deref(),
        Some("running"),
        "the status frame preceding the turn body must report `running`"
    );
    let resp_turn_id = resp_turn_id.expect("turn/start response must carry turn_id");
    assert!(!resp_turn_id.is_empty(), "turn_id must be non-empty");
    let completed = completed.expect("expected a turn/completed notification");
    assert_eq!(completed["params"]["status"], "completed");
    assert_eq!(completed["params"]["turn_id"], resp_turn_id);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_start_unknown_thread_returns_unknown_thread() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{"threadId":"nope","input":[{"type":"text","text":"hi"}]}}"#,
    )
    .await;
    let v = h.read_value().await;
    assert_eq!(v["id"], 3);
    assert_eq!(v["error"]["code"], -32011, "expected unknown thread: {v}");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_start_missing_thread_id_returns_invalid_params() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{"input":[{"type":"text","text":"hi"}]}}"#,
    )
    .await;
    let v = h.read_value().await;
    assert_eq!(v["id"], 3);
    assert_eq!(v["error"]["code"], -32602, "expected invalid params: {v}");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_start_empty_input_returns_invalid_params() {
    let mut h = Harness::new();
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[]}}}}"#
    ))
    .await;
    let v = h.read_value().await;
    assert_eq!(v["id"], 3);
    assert_eq!(v["error"]["code"], -32602, "expected invalid params: {v}");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_interject_while_running_keeps_the_same_turn() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    let started_turn = loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(11)) {
            break v["result"]["turn_id"].as_str().unwrap().to_string();
        }
    };

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":12,"method":"turn/interject","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"also do X"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(12)) {
            assert_eq!(
                v["result"]["turn_id"].as_str().unwrap(),
                started_turn,
                "an interjection must not open a new turn: {v}"
            );
            assert!(
                v["result"]["interjection_id"].as_str().is_some(),
                "expected an interjection_id: {v}"
            );
            break;
        }
    }
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_interject_without_an_active_turn_is_rejected() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":13,"method":"turn/interject","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"too early"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(13)) {
            assert_eq!(v["error"]["code"], -32013, "expected not running: {v}");
            break;
        }
    }
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_start_while_turn_in_progress_returns_turn_in_progress() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    // 读到 id==3 的响应(跳过 turn/started 通知与 item/* 帧)。
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(3)) {
            assert!(v["result"]["turn_id"].is_string(), "expected turn_id: {v}");
            break;
        }
    }

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"again"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            assert_eq!(v["error"]["code"], -32012, "expected turn in progress: {v}");
            break;
        }
    }
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_interrupt_cancels_active_turn() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    // 等 turn/started,确认 turn 已活跃。
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/started") {
            break;
        }
    }

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"turn/interrupt","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..40 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            completed = Some(v);
            break;
        }
    }
    let completed = completed.expect("expected a turn/completed notification");
    assert_eq!(completed["params"]["status"], "interrupted");
    h.shutdown().await;
}

/// 复现报告：运行中把模式从 normal 切到 yolo 后，Stop（turn/interrupt）必须
/// 仍然能取消这一轮。
#[tokio::test(flavor = "multi_thread")]
async fn turn_interrupt_still_cancels_after_switching_to_yolo_mid_turn() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    // 起一个永不结束的 turn。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    let _ = read_until_method(&mut h, "turn/started").await;

    // 运行中切到 yolo。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;

    // 等到 setPermissionMode 的响应（或先到的 turn/completed：那就是 bug 本身）。
    let mut saw_completed_early = false;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            saw_completed_early = true;
            break;
        }
        if v.get("id") == Some(&serde_json::json!(4)) {
            break;
        }
    }
    assert!(
        !saw_completed_early,
        "switching to yolo must not end the running turn on its own"
    );

    // 现在点 Stop。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"turn/interrupt","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..40 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            completed = Some(v);
            break;
        }
    }
    let completed = completed.expect("turn/interrupt must still end the turn after a mode switch");
    assert_eq!(completed["params"]["status"], "interrupted");
    h.shutdown().await;
}

/// 同一报告的第二个分支：切到 yolo 时正好有一个**待审批**的工具调用挂起，
/// 随后 Stop 必须仍能取消（审批等待期间的中断路径）。
#[tokio::test(flavor = "multi_thread")]
async fn turn_interrupt_cancels_after_yolo_while_approval_is_pending() {
    let mut h = Harness::with_factory(build_permission_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    // 等审批请求（此时 turn 卡在等待决定）。
    let _approval_id = read_until_approval(&mut h).await;

    // 审批挂起期间切到 yolo。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            break;
        }
    }

    // 现在点 Stop。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"turn/interrupt","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..40 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            completed = Some(v);
            break;
        }
    }
    let completed =
        completed.expect("turn/interrupt must cancel even while an approval is pending");
    assert_eq!(completed["params"]["status"], "interrupted");
    h.shutdown().await;
}

/// 报告的第三个分支：切到 yolo（沙箱放开）后，模型已经发起一个**长时间运行的
/// bash 命令**。此时 Stop 必须能真正杀掉那个命令并结束 turn，而不是卡住。
#[tokio::test(flavor = "multi_thread")]
async fn turn_interrupt_kills_a_running_tool_after_yolo() {
    let mut h = Harness::with_factory(build_long_tool_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"run sleep"}}]}}}}"#
    ))
    .await;

    // 等工具真正开始执行（toolCall item 已开始）。
    let _ = read_until_method(&mut h, "item/started").await;

    // 工具执行中切到 yolo。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            break;
        }
    }

    // 点 Stop：必须真的结束这一轮。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"turn/interrupt","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..60 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            completed = Some(v);
            break;
        }
    }
    let completed = completed.expect("turn/interrupt must kill the running tool and end the turn");
    assert_eq!(completed["params"]["status"], "interrupted");
    h.shutdown().await;
}

/// 报告的第四个分支：`call_stream` 本身还在等待（请求已发出、响应头未回），
/// 期间切到 yolo 再 Stop。Stop 必须也生效——这是「THINK 阶段在 call_stream
/// 之内」被中断的窗口。
#[tokio::test(flavor = "multi_thread")]
async fn turn_interrupt_works_while_provider_call_is_blocking() {
    let mut h = Harness::with_factory(build_slow_call_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    let _ = read_until_method(&mut h, "turn/started").await;

    // 精确等到 provider 已经进入 call_stream（请求在途、响应头未回）再打断，
    // 否则 Stop 会落在它之前的 Check 1，测不出这个窗口。
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        if SLOW_CALL_ENTERED.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        SLOW_CALL_ENTERED.load(Ordering::SeqCst),
        "provider must have entered call_stream before we interrupt"
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            break;
        }
    }

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"turn/interrupt","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let started = std::time::Instant::now();
    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..60 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            completed = Some(v);
            break;
        }
    }
    let completed =
        completed.expect("turn/interrupt must end the turn even while call_stream blocks");
    assert_eq!(completed["params"]["status"], "interrupted");
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "the still-blocking call_stream must not delay the cancel: took {:?}",
        started.elapsed()
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn driver_ignores_interrupt_tagged_with_other_turn() {
    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));

    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let built = build_delayed_agent(
        None,
        std::path::Path::new("/tmp"),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-1".into(),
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
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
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
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent: built.agent,
            provider: built.provider,
            config: built.config,
        },
    }));

    // 上一轮残留的中断(属于 turn-0)必须被忽略。
    interrupt_tx.try_send("turn-0".into()).unwrap();
    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "hi".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "hi".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    let mut client_r = BufReader::new(client_r);
    let mut status = None;
    for _ in 0..10 {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for a notification")
            .unwrap();
        if n == 0 {
            break;
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        if v["method"] == "turn/completed" {
            status = Some(v["params"]["status"].as_str().unwrap().to_string());
            break;
        }
    }
    assert_eq!(
        status.as_deref(),
        Some("completed"),
        "a stale interrupt must not cancel the new turn"
    );

    drop(prompt_tx);
    drop(interrupt_tx);
    let ev = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, TurnEvent::Finished { .. }));
    let _ = tokio::time::timeout(EVENT_WAIT, handle).await;
}

/// 切 `preserve_thinking = false` 必须**真的**把历史轮的思考凭证从共享 session
/// 本体里剥掉:不只是换请求副本,而是把落盘/展示的权威 transcript 一并剥离。
/// 否则重开会话后凭证会「复活」——与「关闭保留」直接矛盾(spec §4.1)。
///
/// 这条测试刻意驱动真实的 `apply_session_command`(不是 mock 出来的中间态):
/// 凭证先**确实存在**,调用后**确实消失**,以此证伪「没接到 session」的假设。
#[tokio::test]
async fn set_preserve_thinking_false_strips_the_shared_session() {
    use yi_agent_core::{ContentBlock, Message, ThinkingToken};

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
    // 会话里放一条**带思考凭证**的 assistant 消息——这是待剥离的对象。
    agent
        .session_handle()
        .lock()
        .unwrap()
        .replace_messages(vec![
            Message::user("q"),
            Message::assistant(vec![
                ContentBlock::Thinking {
                    text: "reasoning".into(),
                    token: ThinkingToken::Signature("SIG-XYZ".into()),
                },
                ContentBlock::Text("a".into()),
            ]),
        ]);
    let original_handle = agent.session_handle();
    let _keep_decision_tx = decision_tx;

    // 前置:凭证此刻**确实在**(否则后面的断言可能因 fixture 错而假绿)。
    let before = agent.session().messages().to_vec();
    assert!(
        before
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|b| matches!(b, ContentBlock::Thinking { .. })),
        "fixture must start with a Thinking block in the session"
    );

    let (reply, answer) = oneshot::channel();
    agent = apply_session_command(
        agent,
        SessionCommand::SetPreserveThinking {
            preserve: false,
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "thread-set-preserve-1",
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
        .expect("the set-preserve reply channel must be fulfilled")
        .expect("toggling the flag must succeed");

    assert!(
        !agent.config().preserve_thinking,
        "the rebuilt agent must carry the new flag"
    );
    assert!(
        Arc::ptr_eq(&original_handle, &agent.session_handle()),
        "the rebuild must reuse the session Arc, not swap in a new one"
    );
    let after = agent.session().messages().to_vec();
    assert!(
        !after
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|b| matches!(b, ContentBlock::Thinking { .. })),
        "turning the flag off must strip Thinking blocks from the shared session: {after:?}"
    );
    // 剥离只该去凭证:正文消息与数量必须原样。
    assert_eq!(
        after.len(),
        before.len(),
        "stripping must not drop messages"
    );
    assert!(
        after
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|b| matches!(b, ContentBlock::Text(t) if t == "a")),
        "stripping must leave the neighbouring text block intact"
    );
    let kept_tools = agent.tools();
    assert!(
        Arc::ptr_eq(&kept_tools, &tools),
        "the rebuild must keep the very same tool registry"
    );
    assert!(
        Arc::ptr_eq(
            &agent.permission_checker().expect("checker re-attached"),
            &checker
        ),
        "the rebuild must keep the approval checker"
    );
    assert!(
        Arc::ptr_eq(
            &agent.decision_rx().expect("decision channel re-attached"),
            &rx_arc
        ),
        "the rebuild must keep the decision channel"
    );
    assert!(
        turn_rx.try_recv().is_err(),
        "a session command with no turn must not report a turn as finished"
    );
}

/// 反向:切 `preserve_thinking = true` 不该动 session 的既有内容(凭证原样留下)。
#[tokio::test]
async fn set_preserve_thinking_true_leaves_the_shared_session_untouched() {
    use yi_agent_core::{ContentBlock, Message, ThinkingToken};

    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut config = yi_agent_core::AgentConfig {
        preserve_thinking: false,
        ..yi_agent_core::AgentConfig::default()
    };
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
        .replace_messages(vec![Message::assistant(vec![ContentBlock::Thinking {
            text: "r".into(),
            token: ThinkingToken::Signature("SIG-KEEP".into()),
        }])]);
    let before = agent.session().messages().to_vec();

    let (reply, answer) = oneshot::channel();
    agent = apply_session_command(
        agent,
        SessionCommand::SetPreserveThinking {
            preserve: true,
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "thread-set-preserve-2",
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
    answer.await.unwrap().unwrap();

    assert!(agent.config().preserve_thinking);
    assert_eq!(
        agent.session().messages().to_vec(),
        before,
        "enabling preserve must not touch the session transcript"
    );
}

/// F1(评审修正 important):关闭 `preserve_thinking` 后**重开**会话,工厂必须
/// 从 `meta.preserve_thinking` 重建,而不是回落到默认 `true`。否则磁盘与所有
/// 客户端都说「已关闭」,重开的会话却仍在回传跨轮凭证——磁盘对运行态说谎,
/// 也违反 spec §7.4「会话重开后(往返)一致」。
///
/// 用 `production_factory` 驱动重开路径(它经 `rebuild_thread_agent_with_theme`,
/// 正是注入点所在);响应里回显的 `preserve_thinking` 与重建后的 agent 同源。
#[tokio::test(flavor = "multi_thread")]
async fn resume_honors_a_persisted_preserve_thinking_off() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let factory = production_factory(cfg.clone(), test_theme(), fixed_watcher(test_catalog()));
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 活着时关掉开关。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/setPreserveThinking","params":{{"threadId":"{tid}","preserve":false}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["result"]["ok"], true, "got {v}");
    // 确认确实落了盘(重开读的就是这份 meta)。
    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("thread persists");
    assert!(!loaded.meta.preserve_thinking, "the flag must be persisted");

    // 重开:必须仍为 false(修 F1 前这里会回落 true)。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut resumed = None;
    for _ in 0..24 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            resumed = Some(v);
            break;
        }
    }
    let resumed = resumed.expect("thread/resume must respond");
    assert_eq!(
        resumed["result"]["preserve_thinking"], false,
        "resume must honor the persisted switch, not fall back to the default: {resumed}"
    );
    h.shutdown().await;
}

/// F2(评审修正):切换开关必须**立即**落盘剥离后的会话状态。否则「关闭后、
/// 下一轮开始前」重开会话,日志最后一行仍是切换前那条带凭证的记录,凭证复活
/// (spec §7.4「关闭时落盘结果同样被剥离」)。
///
/// 直接驱动生产函数 `apply_session_command`(与 clear/compact 测试同款),并从
/// 真实 store 读回落盘副本断言其不含 `Thinking`。
#[tokio::test]
async fn toggling_preserve_off_persists_a_stripped_transcript() {
    use yi_agent_core::{ContentBlock, Message, ThinkingToken};

    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut config = yi_agent_core::AgentConfig::default();
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tid = "thread-persist-toggle";
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: tid.into(),
            cwd: "/tmp".into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: Default::default(),
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();

    let agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    agent
        .session_handle()
        .lock()
        .unwrap()
        .replace_messages(vec![
            Message::user("q"),
            Message::assistant(vec![
                ContentBlock::Thinking {
                    text: "r".into(),
                    token: ThinkingToken::Signature("SIG-PERSIST".into()),
                },
                ContentBlock::Text("a".into()),
            ]),
        ]);

    let (reply, answer) = oneshot::channel();
    let agent = apply_session_command(
        agent,
        SessionCommand::SetPreserveThinking {
            preserve: false,
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        tid,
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
    answer.await.unwrap().unwrap();
    drop(agent);

    // 落盘副本里不得再有凭证(修 F2 前:切换不 append,盘上仍是旧行→此处失败)。
    let loaded = store
        .load(tid)
        .expect("load must not fail")
        .expect("the toggle must have appended");
    assert!(
        !loaded
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|b| matches!(b, ContentBlock::Thinking { .. })),
        "the persisted transcript must be stripped once retention is off: {:?}",
        loaded.messages
    );
    // 正文必须原样留下(剥离只去凭证)。
    assert!(
        loaded
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|b| matches!(b, ContentBlock::Text(t) if t == "a")),
        "stripping must leave the neighbouring text block intact"
    );
}

/// F3(评审修正):关闭保留后**新一轮**的落盘也必須无凭证。`run_loop` 只剥请求
/// 副本,session 本体在关闭后仍可能持有当轮凭证;`persist_and_finish_turn` 必须
/// 剥落盘副本,否则每轮日志都追加带凭证的行,重开即复活。
///
/// 直接驱动生产函数 `persist_and_finish_turn`,用一个 `preserve_thinking=false`
/// 且 session 含凭证的 agent:落盘副本应无凭证,而 session 本体不变(它仍是
/// 展示/请求的权威)。
#[tokio::test]
async fn a_turn_while_off_persists_without_credentials() {
    use yi_agent_core::{ContentBlock, Message, ThinkingToken};

    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let config = yi_agent_core::AgentConfig {
        preserve_thinking: false,
        ..yi_agent_core::AgentConfig::default()
    };
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tid = "thread-persist-turn";
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: tid.into(),
            cwd: "/tmp".into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: Default::default(),
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            preserve_thinking: false,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();

    let agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    agent
        .session_handle()
        .lock()
        .unwrap()
        .replace_messages(vec![Message::assistant(vec![
            ContentBlock::Thinking {
                text: "r".into(),
                token: ThinkingToken::Signature("SIG-TURN".into()),
            },
            ContentBlock::Text("a".into()),
        ])]);

    persist_and_finish_turn(
        tid,
        None,
        0,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        &[],
        &agent,
        Vec::new(),
        None,
        None,
        &store,
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        &mut Default::default(),
        None,
    )
    .await
    .unwrap();

    let loaded = store
        .load(tid)
        .expect("load must not fail")
        .expect("the turn must have been persisted");
    assert!(
        !loaded
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|b| matches!(b, ContentBlock::Thinking { .. })),
        "a turn persisted while retention is off must carry no credentials: {:?}",
        loaded.messages
    );
    // session 本体不动:它仍是展示/请求的权威。
    assert!(
        agent
            .session()
            .messages()
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|b| matches!(b, ContentBlock::Thinking { .. })),
        "the persist-time strip must not mutate the live session"
    );
}

/// 零回归:默认 `true` 时,落盘副本必须与会话内容**逐字相同**(一条凭证都不少)。
#[tokio::test]
async fn a_turn_with_default_retention_persists_the_session_verbatim() {
    use yi_agent_core::{ContentBlock, Message, ThinkingToken};

    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let config = yi_agent_core::AgentConfig::default();
    assert!(config.preserve_thinking, "the default must be retention on");
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tid = "thread-persist-default";
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: tid.into(),
            cwd: "/tmp".into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: Default::default(),
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();

    let agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    agent
        .session_handle()
        .lock()
        .unwrap()
        .replace_messages(vec![Message::assistant(vec![
            ContentBlock::Thinking {
                text: "r".into(),
                token: ThinkingToken::Signature("SIG-VERBATIM".into()),
            },
            ContentBlock::Text("a".into()),
        ])]);

    persist_and_finish_turn(
        tid,
        None,
        0,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        &[],
        &agent,
        Vec::new(),
        None,
        None,
        &store,
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        &mut Default::default(),
        None,
    )
    .await
    .unwrap();

    let loaded = store
        .load(tid)
        .expect("load must not fail")
        .expect("the turn must have been persisted");
    assert_eq!(
        loaded.messages,
        agent.session().messages().to_vec(),
        "default retention must persist the session transcript verbatim"
    );
}

/// 测试用 meta：`title` 已定为 `Some`，避免 driver 首轮再发起标题模型请求。
fn persist_test_meta(tid: &str, preserve_thinking: bool) -> crate::thread_store::ThreadMeta {
    crate::thread_store::ThreadMeta {
        thread_id: tid.into(),
        cwd: "/tmp".into(),
        model: "m".into(),
        created_at: 1,
        updated_at: 1,
        title: Some("t".into()),
        permission_mode: Default::default(),
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        avatar: None,
        preserve_thinking,
        content_epoch: 0,
        last_item_id: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
        sandbox_baseline: None,
        extra_roots: Vec::new(),
        role: None,
    }
}

/// 落盘副本必须在写 store 之前修复悬垂 `tool_use`：否则日志末尾会留下
/// 「有 tool_use 而无 tool_result」的 assistant 消息，重开会话后下一轮请求
/// 会被所有 provider 拒绝。
#[tokio::test]
async fn persist_and_finish_turn_repairs_unpaired_tool_use_before_writing_store() {
    use yi_agent_core::{ContentBlock, INTERRUPTED_TOOL_RESULT_TEXT, Message, Role};

    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let config = yi_agent_core::AgentConfig::default();
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tid = "thread-persist-repair";
    store.create(&persist_test_meta(tid, true)).unwrap();

    let agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    agent
        .session_handle()
        .lock()
        .unwrap()
        .replace_messages(vec![
            Message::user("q"),
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: "noop".into(),
                input: serde_json::json!({}),
            }]),
        ]);

    persist_and_finish_turn(
        tid,
        None,
        0,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        &[],
        &agent,
        Vec::new(),
        None,
        None,
        &store,
        &hub,
        &turn_tx,
        &ThreadSession::new_status(),
        &mut Default::default(),
        None,
    )
    .await
    .unwrap();

    let loaded = store
        .load(tid)
        .expect("load must not fail")
        .expect("the turn must have been persisted");
    let messages = loaded.messages;
    let assistant = messages
        .iter()
        .position(|m| m.role == Role::Assistant)
        .unwrap_or_else(|| panic!("the assistant message must persist: {messages:?}"));
    assert!(
        messages[assistant]
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse { id, .. } if id == "t1")),
        "the original assistant tool_use must be preserved: {:?}",
        messages[assistant]
    );
    let next = messages.get(assistant + 1).unwrap_or_else(|| {
        panic!("a synthetic tool result must follow the assistant: {messages:?}")
    });
    assert_eq!(
        next.role,
        Role::Tool,
        "the synthetic result must be a Role::Tool message: {messages:?}"
    );
    assert!(
        next.content.iter().any(|b| matches!(
            b,
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error: true,
            } if tool_use_id == "t1"
                && content.iter().any(
                    |c| matches!(c, ContentBlock::Text(t) if t == INTERRUPTED_TOOL_RESULT_TEXT)
                )
        )),
        "the synthetic result must be a ToolResult(t1, is_error: true) with the interrupted text: {next:?}"
    );
    assert_eq!(
        yi_agent_core::repair_unpaired_tool_uses(messages).1,
        0,
        "the persisted transcript must contain no dangling tool_use"
    );
}

/// 发起 provider 时 panic 的 provider：模拟 agent loop 任务异常终止，事件流
/// 在没有 `Done` / `Error` / `Cancelled` 的情况下直接关闭。
struct PanicProvider;

#[async_trait]
impl yi_agent_core::Provider for PanicProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        panic!("simulated agent loop crash");
    }
}

/// 流提前关闭且未发终结事件时，driver 必须补发一条 Failed 的 `TurnCompleted`
/// （带错误与完成时刻），并正常落盘无悬垂 `tool_use` 的消息。
#[tokio::test(flavor = "multi_thread")]
async fn turn_driver_emits_failed_completion_when_event_stream_drops_without_terminal_event() {
    use yi_agent_core::{ContentBlock, Message, Role};

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));
    let tid = "thread-abrupt-close";
    store.create(&persist_test_meta(tid, true)).unwrap();

    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(PanicProvider);
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let agent = yi_agent_core::Agent::new(
        Arc::clone(&provider),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    agent
        .session_handle()
        .lock()
        .unwrap()
        .replace_messages(vec![
            Message::user("q"),
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "dangling1".into(),
                name: "noop".into(),
                input: serde_json::json!({}),
            }]),
        ]);

    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: tid.into(),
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
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store: Arc::clone(&store),
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: std::env::temp_dir(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent,
            provider,
            config,
        },
    }));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "hi".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "hi".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    let mut client_r = BufReader::new(client_r);
    let completed = loop {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for a notification")
            .unwrap();
        assert!(n > 0, "unexpected EOF while waiting for turn/completed");
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        if v["method"] == "turn/completed" {
            break v;
        }
    };
    assert_eq!(completed["params"]["turn_id"], "turn-1");
    assert_eq!(
        completed["params"]["status"], "failed",
        "an abrupt stream close must be reported as failed: {completed}"
    );
    let error = completed["params"]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("a failed completion must carry an error: {completed}"));
    assert!(
        error.contains("agent loop ended unexpectedly without a terminal event"),
        "the error must explain the abrupt close: {error}"
    );
    let completed_at = completed["params"]["completed_at"]
        .as_i64()
        .unwrap_or_else(|| panic!("turn/completed must carry completed_at: {completed}"));
    assert!(
        completed_at > 0,
        "the terminal time must be recorded: {completed}"
    );

    let ev = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("timed out waiting for TurnEvent::Finished")
        .unwrap();
    assert!(
        matches!(ev, TurnEvent::Finished { .. }),
        "the driver must still finish the turn"
    );

    let loaded = store
        .load(tid)
        .expect("load must not fail")
        .expect("the abruptly closed turn must be persisted");
    assert_eq!(
        yi_agent_core::repair_unpaired_tool_uses(loaded.messages.clone()).1,
        0,
        "persisted messages must contain no dangling tool_use: {:?}",
        loaded.messages
    );
    assert!(
        loaded.messages.iter().any(|m| m.role == Role::Assistant),
        "the session transcript must persist: {:?}",
        loaded.messages
    );

    let meta = store
        .read_meta(tid)
        .expect("meta must be readable")
        .expect("meta must exist");
    assert_eq!(
        meta.last_completed_at, completed_at,
        "the persisted terminal time must match the broadcast one"
    );

    drop(prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, handle).await;
}

/// 一个 thread 的 driver 复用同一个 `Translator`,因此 item id 跨 turn 单调
/// 递增,不会出现两轮都用 `item-1` 的碰撞(回归 Fix #4)。
#[tokio::test(flavor = "multi_thread")]
async fn driver_uses_unique_item_ids_across_turns() {
    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));

    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let built = build_test_agent(
        None,
        std::path::Path::new("/tmp"),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-1".into(),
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
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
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
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent: built.agent,
            provider: built.provider,
            config: built.config,
        },
    }));

    let mut client_r = BufReader::new(client_r);
    // 每轮取第一个 `item/started` 的 item id(agentMessage 的起始项)。
    let mut item_ids: Vec<String> = Vec::new();
    for turn in ["turn-1", "turn-2"] {
        prompt_tx
            .send(TurnPrompt {
                turn_id: turn.into(),
                prompt: "hi".into(),
                activate: None,
                attachments: Vec::new(),
                image_blocks: Vec::new(),
                image_refs: Vec::new(),
                display_text: "hi".into(),
                links: Vec::new(),
                quotes: Vec::new(),
                started_at: None,
                started_instant: None,

                recovery: None,
            })
            .await
            .unwrap();
        loop {
            let mut buf = String::new();
            let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
                .await
                .expect("timed out waiting for a notification")
                .unwrap();
            assert!(n > 0, "unexpected EOF while waiting for turn/completed");
            let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
            let method = v["method"].as_str().unwrap_or("");
            if method == "item/started"
                && let Some(id) = v["params"]["item"]["id"].as_str()
            {
                item_ids.push(id.to_string());
            }
            if method == "turn/completed" {
                break;
            }
        }
        let ev = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ev, TurnEvent::Finished { .. }));
    }

    assert!(
        item_ids.len() >= 2,
        "expected items from both turns: {item_ids:?}"
    );
    let mut unique = item_ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        item_ids.len(),
        "item ids must be unique across turns: {item_ids:?}"
    );

    drop(prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, handle).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_request_round_trip_allows_tool() {
    let mut h = Harness::with_factory(build_permission_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    let mut saw_request = false;
    let mut saw_tool_started = false;
    let mut perm_id: Option<String> = None;
    for _ in 0..20 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/toolCall/requestApproval") => {
                assert_eq!(v["id"], "perm-1", "reverse request id: {v}");
                assert_eq!(v["params"]["tool_name"], "bash", "reverse params: {v}");
                perm_id = v["id"].as_str().map(|s| s.to_string());
                saw_request = true;
                break;
            }
            Some("item/started") if v["params"]["item"]["type"] == "toolCall" => {
                saw_tool_started = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_request,
        "expected an item/toolCall/requestApproval request"
    );
    let perm_id = perm_id.expect("reverse request must carry a string id");

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":"{perm_id}","result":{{"decision":"allow_once"}}}}"#
    ))
    .await;

    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..20 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/started") if v["params"]["item"]["type"] == "toolCall" => {
                saw_tool_started = true;
            }
            Some("turn/completed") => {
                completed = Some(v);
                break;
            }
            _ => {}
        }
    }
    let completed = completed.expect("expected a turn/completed notification");
    assert_eq!(completed["params"]["status"], "completed");
    assert!(
        saw_tool_started,
        "an allowed tool must emit an item/started toolCall item"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_timeout_defaults_to_deny() {
    let mut h = Harness::with_factory(build_permission_agent, Duration::from_millis(150));
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    let mut saw_request = false;
    // A streaming tool call opens a WIP card (`generating_tokens: Some(..)`)
    // while the model is still emitting its arguments — i.e. before the
    // approval dialog. Execution only starts once the full `ToolCall` arrives,
    // which carries `generating_tokens: None`; a denied tool must never reach it.
    let mut saw_execution_start = false;
    let mut closed_denied_as_failed = false;
    for _ in 0..20 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/toolCall/requestApproval") => {
                assert_eq!(v["id"], "perm-1", "reverse request id: {v}");
                saw_request = true;
                break;
            }
            Some("item/started") if v["params"]["item"]["type"] == "toolCall" => {
                let item = &v["params"]["item"];
                if item.get("generating_tokens").is_none() {
                    saw_execution_start = true;
                }
            }
            _ => {}
        }
    }
    assert!(
        saw_request,
        "expected an item/toolCall/requestApproval request"
    );

    // 不回复:driver 应在超时后按 Deny 处理,turn 仍能正常完成。
    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..40 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/started") if v["params"]["item"]["type"] == "toolCall" => {
                let item = &v["params"]["item"];
                if item.get("generating_tokens").is_none() {
                    saw_execution_start = true;
                }
            }
            Some("item/completed")
                if v["params"]["item"]["type"] == "toolCall"
                    && v["params"]["item"]["status"] == "failed" =>
            {
                assert!(
                    v["params"]["item"].get("generating_tokens").is_none(),
                    "completed tool items must not carry generating_tokens: {v}"
                );
                closed_denied_as_failed = true;
            }
            Some("turn/completed") => {
                completed = Some(v);
                break;
            }
            _ => {}
        }
    }
    let completed = completed.expect("expected a turn/completed notification");
    assert_eq!(
        completed["params"]["status"], "completed",
        "the agent must not hang after a permission timeout"
    );
    assert!(
        !saw_execution_start,
        "a denied tool must never reach execution start (generating_tokens: None)"
    );
    assert!(
        closed_denied_as_failed,
        "the streaming WIP card of a denied tool must close as failed"
    );
    h.shutdown().await;
}

/// 两个并发 thread 的审批 id 必须不同:否则一个 thread 的 Allow 会被
/// 应用到另一个 thread 的工具上(跨 thread 授权错配)。
#[tokio::test(flavor = "multi_thread")]
async fn permission_request_ids_are_unique_across_threads() {
    let mut h = Harness::with_factory(build_permission_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // thread A。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let tid_a = read_thread_start_response(&mut h, 2).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid_a}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    let id_a = read_until_approval(&mut h).await;

    // thread B(其 PermissionChecker 的 request_id 也从 1 开始)。
    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"thread/start","params":{}}"#)
        .await;
    let tid_b = read_thread_start_response(&mut h, 4).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"turn/start","params":{{"threadId":"{tid_b}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    let id_b = read_until_approval(&mut h).await;

    assert_ne!(id_a, id_b, "approval ids must be unique across threads");
    h.shutdown().await;
}

/// 审批反向请求**必须**走不可丢投递：队列满时等待,而不是丢当前帧。
///
/// 现象回归:侧栏亮黄点(`awaiting_approval`)但弹窗永远不出现,只能等
/// `PERMISSION_TIMEOUT` 按 Deny 自愈。
///
/// 状态帧(`thread/status/updated`)走 `write_notification` →
/// `broadcast_await`,不会丢;而审批帧原先走 `broadcast_for` 的 `try_send`,
/// reliable 客户端队列满时**丢当前帧、保留登记、无日志**。桌面端是
/// `Feed::All` 且从不 `thread/subscribe`,逐字流(bash 每 4 KiB 一帧)能把
/// 256 格队列瞬间灌满,于是「黄点在、弹窗不在」——与 bug-list 314 号
/// `turn/completed` 被丢是同一根因。
///
/// 判据是**投递语义而不是时序巧合**:先灌满队列且**无人读取**,再触发审批;
/// 修复前 `broadcast_for` 会瞬间返回并丢掉这一帧,于是队列里永远找不到
/// `requestApproval`;修复后 driver 停在背压上,等读方腾出空位才入队。
#[tokio::test(flavor = "multi_thread")]
async fn approval_request_survives_a_full_outbound_queue() {
    use crate::broadcast::CLIENT_QUEUE;

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);

    // 不用 `test_hub`:它会把出口泵挂上去,**立刻**抽干队列,灌不满。
    // 这里手工登记一个可靠客户端并且不读,复刻「宿主读得慢」的现场。
    let hub = Arc::new(crate::broadcast::Broadcaster::new());
    let client = crate::broadcast::ClientId::local();
    let mut outbound = hub.register_reliable(client.clone());

    let pending = Arc::new(Mutex::new(HashMap::new()));
    let perm_seq = Arc::new(AtomicU64::new(1));
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let built = build_permission_agent(
        None,
        std::path::Path::new("/tmp"),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-1".into(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: built.decision_tx,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub: Arc::clone(&hub),
            client,
            pending: Arc::clone(&pending),
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::clone(&perm_seq),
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
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent: built.agent,
            provider: built.provider,
            config: built.config,
        },
    }));

    // 灌满队列:模拟逐字流把 256 格填满。此刻**故意不读**。
    for i in 0..CLIENT_QUEUE {
        hub.broadcast(serde_json::json!({ "delta": i }));
    }

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "hi".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "hi".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    // 给 driver 充分的机会走到审批点。修复前它已经在 `broadcast_for` 丢掉这一帧
    // 并进入 `AwaitingApproval`;修复后它停在背压上等。
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        pending.lock().await.contains_key("perm-1"),
        "the driver must have reached the approval point"
    );

    // 排空队列:搜索过程中必须找到 `requestApproval`。
    // 修复前这一帧已被丢弃 → 找不到 → 红。
    let mut found = false;
    for _ in 0..(CLIENT_QUEUE + 32) {
        let v = match tokio::time::timeout(Duration::from_secs(2), outbound.recv()).await {
            Ok(Some(v)) => v,
            _ => break,
        };
        if v.get("method").and_then(|m| m.as_str()) == Some("item/toolCall/requestApproval") {
            assert_eq!(
                v["id"], "perm-1",
                "reverse request must carry the pending id"
            );
            found = true;
            break;
        }
    }
    assert!(
        found,
        "the approval frame must reach the client even when the queue was full: \
         a yellow dot without a dialog strands the turn until the 300s timeout"
    );

    // 收尾:回一个决定,让 driver 退出而不是挂在审批等待上。
    if let Some(entry) = pending.lock().await.remove("perm-1") {
        let _ = entry.tx.send(yi_agent_core::permission::Decision::Deny);
    }
    drop(prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, handle).await;
}

/// 上一轮残留的中断信号不得取消当前 turn 的审批等待(同 `e6068b0` 的
/// bug 类:中断必须按目标 turn id 过滤)。
#[tokio::test(flavor = "multi_thread")]
async fn stale_interrupt_does_not_cancel_turn_during_approval() {
    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);
    let pending = Arc::new(Mutex::new(HashMap::new()));
    let perm_seq = Arc::new(AtomicU64::new(1));

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));

    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let built = build_permission_agent(
        None,
        std::path::Path::new("/tmp"),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-1".into(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: built.decision_tx,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::clone(&pending),
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::clone(&perm_seq),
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
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent: built.agent,
            provider: built.provider,
            config: built.config,
        },
    }));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "hi".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "hi".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    // 读到反向请求 id(此时 driver 已进入内层审批等待)。
    let mut client_r = BufReader::new(client_r);
    let mut approval_id = None;
    for _ in 0..20 {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out")
            .unwrap();
        if n == 0 {
            break;
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        if v["method"] == "item/toolCall/requestApproval" {
            approval_id = Some(v["id"].as_str().unwrap().to_string());
            break;
        }
    }
    let approval_id = approval_id.expect("expected a reverse request");

    // 现在投递一个属于上一轮(turn-0)的残留中断:它必须被忽略。
    interrupt_tx.try_send("turn-0".into()).unwrap();

    // 给 driver 足够时间处理该信号;若残留中断未被过滤,它会在此刻
    // 取走 pending 项并取消本轮。
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 用正确的决定回应;若 pending 项已被残留中断移除,这里为 None → 断言失败。
    let entry = pending
        .lock()
        .await
        .remove(&approval_id)
        .expect("pending approval must survive a stale interrupt");
    entry.tx.send(Decision::AllowOnce).unwrap();

    let ev = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("turn must finish")
        .unwrap();
    assert!(matches!(ev, TurnEvent::Finished { ref turn_id, .. } if turn_id == "turn-1"));

    drop(prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, handle).await;
}

/// Task 11:`thread/list` / `thread/listAll` 的条目必须显式带出
/// `permission_mode`(wire 契约与存储解耦,但字段必须存在且为 lowercase)。
#[tokio::test(flavor = "multi_thread")]
async fn list_exposes_permission_mode() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let tid_normal = read_thread_start_response(&mut h, 2).await;
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"thread/start","params":{}}"#)
        .await;
    let tid_yolo = read_thread_start_response(&mut h, 3).await;

    // 把第二个线程切成 yolo。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/setPermissionMode","params":{{"threadId":"{tid_yolo}","mode":"yolo"}}}}"#
    ))
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert!(
        v.get("error").is_none(),
        "setPermissionMode must succeed: {v}"
    );

    // thread/list:每个条目带 lowercase permission_mode。
    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"thread/list","params":{}}"#)
        .await;
    let mut listed = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(5)) {
            listed = Some(v);
            break;
        }
    }
    let v = listed.expect("thread/list must respond");
    let threads = v["result"]["threads"].as_array().unwrap();
    let mode_of = |tid: &str| -> serde_json::Value {
        threads
            .iter()
            .find(|t| t["thread_id"].as_str() == Some(tid))
            .unwrap_or_else(|| panic!("thread {tid} missing from thread/list: {v}"))["permission_mode"]
            .clone()
    };
    assert_eq!(mode_of(&tid_normal), serde_json::json!("normal"));
    assert_eq!(mode_of(&tid_yolo), serde_json::json!("yolo"));

    // thread/listAll:分组内的条目同样带该字段。
    h.send(r#"{"jsonrpc":"2.0","id":6,"method":"thread/listAll","params":{}}"#)
        .await;
    let mut listed = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(6)) {
            listed = Some(v);
            break;
        }
    }
    let v = listed.expect("thread/listAll must respond");
    let all_threads: Vec<&serde_json::Value> = v["result"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["threads"].as_array().unwrap().iter())
        .collect();
    let mode_of_all = |tid: &str| -> serde_json::Value {
        all_threads
            .iter()
            .find(|t| t["thread_id"].as_str() == Some(tid))
            .unwrap_or_else(|| panic!("thread {tid} missing from thread/listAll: {v}"))["permission_mode"]
            .clone()
    };
    assert_eq!(mode_of_all(&tid_normal), serde_json::json!("normal"));
    assert_eq!(mode_of_all(&tid_yolo), serde_json::json!("yolo"));

    h.shutdown().await;
}

/// **前台请求让后台 turn 在工具边界让位**(spec §6.3;计划 Task 8)。
///
/// 复刻:组长的一轮**后台** turn 正在跑(provider 已进入第 1 次对话调用、还
/// 没回来——即"后台的 LLM 调用在飞"),此刻前台来一条请求。断言四件事:
///
/// 1. 前台请求**当场被接受**(`turn/interject` 立刻返回 `turn_id` +
///    `interjection_id`),不必等后台那次模型调用回来;
/// 2. 投影(`thread/list`)在这期间照常秒回——它读同一份状态,不等后台的 LLM
///    调用(spec §6.3 第三条「前台是投影」);
/// 3. 放行后台的模型调用后,它在**工具边界**(ACT 之后、下一次 THINK 之前)
///    折叠前台文本(`inject_pending`),文本带 `INTERJECTION_PREFIX` 进了同一
///    turn 的下一次请求,且**已完成那一轮的进度不丢**(工具结果仍在上下文里);
/// 4. 这一切都发生在**同一个 turn** 里(收尾的 `turn_id` 与前台请求拿到的
///    `turn_id` 相同),前台文本也**没有**被退回给客户端。
///
/// 这一整条链**只用既有原语**:driver 的 `select!` 在 turn 运行期间就轮询
/// `interject_rx`(`server.rs` 的 driver 内层 select),消息进 core 的 inbox,
/// 由 `inject_pending` 在边界折叠。故本任务零 core 改动。
#[tokio::test(flavor = "multi_thread")]
async fn a_foreground_request_makes_the_background_turn_yield() {
    const BACKGROUND: &str = "后台自己找的活";
    const FOREGROUND: &str = "用户刚说的话";
    /// `INTERJECTION_PREFIX` 里稳定的一段:证明文本是**折叠**进来的,而不是
    /// 被当成一个全新 prompt 重放。
    const PREFIX_MARKER: &str = "Fold it into the current task";

    let dir = tempfile::TempDir::new().unwrap();
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config_and_lead(
        cfg,
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        true,
    )
    .await;
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h, 1).await;
    // 组长 meta 先落盘(真实用户路径:侧栏点过组长会话)。此刻它**还没有**
    // driver,故下面的投递走冷启动路径——`prepare_turn_core` 会占住
    // `active_turn_id`,这正是前台请求能被路由到**这一轮**的凭据。
    let lead = rpc(&mut h, 2, "thread/lead", json!({})).await;
    let lead_id = lead["result"]["thread_id"]
        .as_str()
        .expect("thread/lead must answer with a thread_id")
        .to_string();

    // ---- 后台 turn 起来:真走生产投递路径(lead_inbox → 主循环 → 组长 driver)----
    Harness::deliver_lead_message_ok_for_test(&h, dir.path(), "thread-sender-1", BACKGROUND).await;

    // 等后台这一轮真的跑起来(provider 已进入第 1 次对话调用、尚未返回)。
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the background lead turn must reach its provider call");

    // ---- 前台请求:后台还在跑(模型调用在飞)时就投,必须当场被接受 ----
    let accepted_at = std::time::Instant::now();
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/interject","params":{{"threadId":"{lead_id}","input":[{{"type":"text","text":"{FOREGROUND}"}}]}}}}"#
    ))
    .await;
    let interjected = read_response(&mut h, 3).await;
    assert!(
        interjected.get("error").is_none(),
        "a foreground request must be accepted while the background turn runs: {interjected}"
    );
    let turn_id = interjected["result"]["turn_id"]
        .as_str()
        .expect("an accepted interjection must name its turn")
        .to_string();
    assert!(
        interjected["result"]["interjection_id"].as_str().is_some(),
        "expected an interjection_id: {interjected}"
    );
    assert!(
        accepted_at.elapsed() < Duration::from_secs(5),
        "accepting a foreground request must not wait for the background LLM call: took {:?}",
        accepted_at.elapsed()
    );

    // ---- 投影:「前台是投影」——读同一份状态的 RPC 此刻照常秒回 ----
    let projected_at = std::time::Instant::now();
    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"thread/list","params":{}}"#)
        .await;
    let listed = read_response(&mut h, 4).await;
    assert!(
        listed["result"]["threads"].is_array(),
        "thread/list must answer while the background turn is running: {listed}"
    );
    assert!(
        projected_at.elapsed() < Duration::from_secs(5),
        "the projection must not wait for the background turn: took {:?}",
        projected_at.elapsed()
    );
    // 后台那一轮此刻仍卡在它的模型调用上——上面的「秒回」才有意义。
    assert!(
        provider
            .later_messages
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty(),
        "the background turn must still be blocked in its provider call here"
    );

    // ---- 放行后台的模型调用:它做完工具调用后,在下一次 THINK 前折叠前台文本 ----
    provider.release.notify_one();

    let mut completed: Option<serde_json::Value> = None;
    let mut folded_item: Option<serde_json::Value> = None;
    let mut returned: Vec<serde_json::Value> = Vec::new();
    for _ in 0..200 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/started") | Some("item/completed") => {
                let item = &v["params"]["item"];
                if item["type"] == "userInterjection" {
                    folded_item = Some(item.clone());
                }
            }
            Some("turn/interjectionsReturned") => returned.push(v.clone()),
            Some("turn/completed") => {
                completed = Some(v);
                break;
            }
            _ => {}
        }
    }

    let completed = completed.expect("the background turn must finish after its tool round");
    assert_eq!(
        completed["params"]["status"], "completed",
        "the background turn must run to completion after yielding, not be killed: {completed}"
    );
    assert_eq!(
        completed["params"]["turn_id"].as_str().unwrap(),
        turn_id,
        "the foreground request must be folded into the SAME turn the background was running"
    );
    assert_eq!(
        completed["params"]["thread_id"].as_str().unwrap(),
        lead_id,
        "the yield must happen on the lead thread: {completed}"
    );
    assert!(
        returned.is_empty(),
        "an accepted foreground request must not be handed back to the client: {returned:?}"
    );
    let folded =
        folded_item.expect("the folded foreground request must surface as a userInterjection");
    assert_eq!(
        folded["text"], FOREGROUND,
        "the folded item carries the user's own words, not the prefixed copy: {folded}"
    );

    // ---- 让位不丢进度 + 文本确实折叠进了同一轮的下一次请求 ----
    let later = provider
        .later_messages
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let second = later
        .last()
        .expect("the turn must reach another THINK after its tool round")
        .clone();
    let injected = second
        .iter()
        .find(|m| {
            m.content.iter().any(
                |b| matches!(b, yi_agent_core::ContentBlock::Text(t) if t.contains(FOREGROUND)),
            )
        })
        .unwrap_or_else(|| {
            panic!("the folded foreground text must reach the next request: {second:?}")
        });
    assert!(
        injected.content.iter().any(
            |b| matches!(b, yi_agent_core::ContentBlock::Text(t) if t.contains(PREFIX_MARKER))
        ),
        "the folded text must carry the mid-turn prefix (folded, not replayed as a new prompt): {injected:?}"
    );
    assert!(
        second.iter().any(|m| m
            .content
            .iter()
            .any(|b| matches!(b, yi_agent_core::ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "c1"))),
        "the completed tool round must survive the yield (checkpoint semantics: 让位不丢进度): {second:?}"
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_completion_persists_items_and_messages() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = {
        let mut c = test_config();
        c.workdir = dir.path().to_path_buf();
        c
    };
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hello"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }

    // 落盘是尽力而为且发生在 driver 写完 turn/completed 之后,故轮询等待。
    // 迁移后一「行」就是 SQLite 里的一轮：读库即可，不再读 `.jsonl`。
    let observing_store = crate::thread_store::ThreadStore::new(dir.path());
    let mut persisted: Option<(Vec<serde_json::Value>, Vec<yi_agent_core::Message>)> = None;
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        if let Ok((items, messages)) = observing_store.persisted_full_for_test(&tid)
            && !items.is_empty()
        {
            persisted = Some((items, messages));
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (items, messages) = persisted.expect("turn must be persisted");
    let text = serde_json::to_string(&items).unwrap();
    let messages_text = serde_json::to_string(&messages).unwrap();

    // 落盘的 item 必须含合成的 userMessage item 与 agent 回复。
    assert!(
        text.contains(r#""type":"userMessage""#),
        "missing user item: {text}"
    );
    assert!(text.contains("hello"), "missing prompt text: {text}");
    assert!(
        text.contains(r#""type":"agentMessage""#),
        "missing agent item: {text}"
    );
    assert!(
        messages_text.contains(r#""role":"User""#),
        "missing core message: {messages_text}"
    );

    h.shutdown().await;
}

/// 崩溃残留：主 jsonl 有一轮，另有未收尾的 partial。resume 必须回放两轮的
/// items，并以一条 interrupted 的 turn/completed 收尾。
#[tokio::test(flavor = "multi_thread")]
async fn resume_flags_a_crashed_partial_turn_as_interrupted() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // `Harness::new()` 的 workdir 是 test_config() 的默认路径，与下面 store
    // 用的 tempdir 不一致会让 resume 找不到该 thread，故必须走 with_config。
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    // 直接用 store 造盘面：一轮已落盘 + 一段 partial 残留。
    let store = crate::thread_store::ThreadStore::new(dir.path());
    let tid = "thread-crash";
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: tid.into(),
            cwd: dir.path().to_string_lossy().to_string(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();
    store
        .append_turn(
            tid,
            &crate::thread_store::TurnLine::Turn {
                items: vec![crate::protocol::Item::UserMessage {
                    id: "user-t1".into(),
                    text: "first".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    store
        .write_partial(
            tid,
            &crate::thread_store::PartialTurn {
                turn_id: "turn-t2".into(),
                items: vec![
                    crate::protocol::Item::UserMessage {
                        id: "user-turn-t2".into(),
                        text: "second".into(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        links: Vec::new(),
                        quotes: Vec::new(),
                    },
                    crate::protocol::Item::AgentMessage {
                        id: "item-turn-t2-1".into(),
                        text: "half".into(),
                    },
                ],
                messages: vec![],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    initialize(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let mut saw_half = false;
    let mut interrupted: Option<serde_json::Value> = None;
    for _ in 0..40 {
        let v = h.read_value().await;
        if replayed_items_of(&v).iter().any(
            |it| matches!(it, crate::protocol::Item::AgentMessage { text, .. } if text == "half"),
        ) {
            saw_half = true;
        }
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed")
            && v["params"]["status"] == "interrupted"
        {
            interrupted = Some(v);
            break;
        }
        if v.get("id") == Some(&serde_json::json!(5)) && interrupted.is_some() {
            break;
        }
    }
    assert!(
        saw_half,
        "the crashed turn's finished items must be replayed"
    );
    let completed = interrupted.expect("a crashed partial turn must be flagged interrupted");
    assert_eq!(
        completed["params"]["turn_id"], "crashed",
        "the crash-recovery marker must keep its stable turn_id: {completed}"
    );
    assert_eq!(
        completed["params"]["status"], "interrupted",
        "the crash-recovery marker must be interrupted: {completed}"
    );
    assert!(
        completed["params"].get("completed_at").is_none(),
        "crash-recovery marker must not fabricate completed_at (would trigger false unread): {completed}"
    );
    assert!(
        completed["params"]["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty()),
        "the crashed turn must carry a visible non-empty error: {completed}"
    );
    h.shutdown().await;
}

/// C1 回归：resume 采纳的崩溃轮必须被**升格**（append）进主 jsonl。否则该 partial
/// 是这一轮唯一的持久副本，用户下一条消息的 turn-start checkpoint 会原子覆盖它，
/// 崩溃轮的 items 永久丢失——而 session 上下文仍"记得"它们，造成 item/上下文不一致。
///
/// 走完整链路：崩溃（一轮 jsonl + 一段 partial）→ resume（回放 + interrupted，
/// 且必须已升格）→ 第二个 turn 正常收尾 → store 冷 load：崩溃轮 items 仍在、
/// 只一份、不重复。
#[tokio::test(flavor = "multi_thread")]
async fn resume_promotes_the_crashed_turn_so_a_later_turn_cannot_drop_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let store = crate::thread_store::ThreadStore::new(dir.path());
    let tid = "thread-promote";
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: tid.into(),
            cwd: dir.path().to_string_lossy().to_string(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();
    // 一轮正常收尾过的历史。
    store
        .append_turn(
            tid,
            &crate::thread_store::TurnLine::Turn {
                items: vec![crate::protocol::Item::UserMessage {
                    id: "user-t1".into(),
                    text: "first".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    // 崩溃残留：这一轮只有 partial，jsonl 里没有它的首 item id。
    store
        .write_partial(
            tid,
            &crate::thread_store::PartialTurn {
                turn_id: "turn-t2".into(),
                items: vec![
                    crate::protocol::Item::UserMessage {
                        id: "user-turn-t2".into(),
                        text: "second".into(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        links: Vec::new(),
                        quotes: Vec::new(),
                    },
                    crate::protocol::Item::AgentMessage {
                        id: "item-turn-t2-1".into(),
                        text: "half".into(),
                    },
                ],
                messages: vec![],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    initialize(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    // resume 必须回放崩溃轮的 items 并标注 interrupted，随后响应。
    // 用墙钟死线而不是固定帧数：回放的帧数取决于日志里有多少 items，写死 40 帧
    // 在并行负载下会把一个只是「排在很多回放帧之后」的响应判成没响应。
    let mut saw_half = false;
    let mut interrupted = false;
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    loop {
        let v = h.read_value().await;
        if replayed_items_of(&v).iter().any(
            |it| matches!(it, crate::protocol::Item::AgentMessage { text, .. } if text == "half"),
        ) {
            saw_half = true;
        }
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed")
            && v["params"]["status"] == "interrupted"
        {
            interrupted = true;
        }
        if v.get("id") == Some(&serde_json::json!(5)) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "resume must respond within {EVENT_WAIT:?}"
        );
    }
    assert!(
        saw_half,
        "the crashed turn's finished items must be replayed"
    );
    assert!(
        interrupted,
        "a crashed partial turn must be flagged interrupted"
    );

    // 第二个 turn：正常走完。它的 turn-start checkpoint 会覆盖盘上的 partial
    // 文件——若 resume 没有先升格，这一步就是崩溃轮数据的丢失点。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"third"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            assert_eq!(v["params"]["status"], "completed", "second turn: {v}");
            break;
        }
    }

    // 落盘是尽力而为且发生在 driver 收尾之后（见既有持久化测试），故轮询等待。
    // 迁移后主存储是 SQLite：等崩溃轮的 item 出现在库里。
    let observing_store = crate::thread_store::ThreadStore::new(dir.path());
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        text = observing_store
            .persisted_item_jsons_for_test(tid)
            .map(|items| serde_json::to_string(&items).unwrap())
            .unwrap_or_default();
        if text.contains("item-turn-t2-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        text.contains("item-turn-t2-1") && text.contains("half"),
        "the recovered crashed turn must survive a later turn in the store: {text}"
    );

    // 冷 load：崩溃轮的内容仍在，且只一份。
    let loaded = store.load(tid).unwrap().unwrap();
    let ids: Vec<String> = loaded
        .items
        .iter()
        .map(|i| crate::server::item_id(i).unwrap().to_string())
        .collect();
    assert_eq!(
        &ids[..3],
        &["user-t1", "user-turn-t2", "item-turn-t2-1"],
        "the crashed turn must be first and intact: {ids:?}"
    );
    assert_eq!(
        ids.iter().filter(|i| *i == "item-turn-t2-1").count(),
        1,
        "the crashed turn must not be double-counted: {ids:?}"
    );
    assert!(
        !loaded.pending_turn,
        "promotion must clear the pending flag"
    );
    h.shutdown().await;
}

/// 审批等待期间发起客户端断连的共享测试台：发起方在 hub 上已注销（=`is_connected`
/// 判据为假），另注册一位仍在线的订阅者 `observer_rx` 观察广播。
struct ApprovalDisconnectRig {
    dir: tempfile::TempDir,
    store: Arc<crate::thread_store::ThreadStore>,
    prompt_tx: mpsc::Sender<TurnPrompt>,
    turn_rx: mpsc::Receiver<TurnEvent>,
    observer_rx: mpsc::Receiver<serde_json::Value>,
    handle: tokio::task::JoinHandle<()>,
}

async fn spawn_approval_disconnect_driver(thread_id: &str) -> ApprovalDisconnectRig {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(dir.path()));
    store.create(&persist_test_meta(thread_id, true)).unwrap();
    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let _keep_session_tx = session_tx;
    let (turn_tx, turn_rx) = mpsc::channel::<TurnEvent>(8);

    let hub = Arc::new(crate::broadcast::Broadcaster::new());
    // 发起方：注册后立刻摘除 = 断连。
    let initiator = crate::broadcast::ClientId::ws(uuid::Uuid::new_v4());
    let _init_rx = hub.register(initiator.clone());
    hub.unregister(&initiator);
    // 另一位仍在线的订阅者：必须收到带原因的 interrupted `turn/completed`，
    // 否则前端会永远停在运行态，也拿不到中断原因。
    let observer = crate::broadcast::ClientId::ws(uuid::Uuid::new_v4());
    let observer_rx = hub.register(observer.clone());

    let built = build_permission_agent(
        None,
        std::path::Path::new("/tmp"),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: thread_id.to_string(),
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
            client: initiator,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store: Arc::clone(&store),
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: std::env::temp_dir(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent: built.agent,
            provider: built.provider,
            config: built.config,
        },
    }));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "hi".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "hi".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    ApprovalDisconnectRig {
        dir,
        store,
        prompt_tx,
        turn_rx,
        observer_rx,
        handle,
    }
}

/// 从订阅者流里捞下一条方法名为 `turn/completed` 的帧（之前可能还有
/// `thread/delegationStatus/updated` 等帧）。
async fn wait_for_turn_completed(rx: &mut mpsc::Receiver<serde_json::Value>) -> serde_json::Value {
    tokio::time::timeout(EVENT_WAIT, async {
        loop {
            let Some(frame) = rx.recv().await else {
                panic!("observer channel closed before turn/completed");
            };
            if frame.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
                return frame;
            }
        }
    })
    .await
    .expect("a live subscriber must receive turn/completed on approval disconnect")
}

/// I1 回归：等待审批期间**发起客户端断连**（真实的重连场景，不是崩溃）时，
/// driver 就此收尾并 `return`，必须清掉 checkpoint；否则盘上留一条已结束 turn
/// 的残留，重启后 resume 会把最后这一轮误报为 interrupted。
///
/// 直接以「发起方已在 hub 上注销」接线 `is_connected` 判据；生产里发起方是
/// stdio 的 `local`。
#[tokio::test(flavor = "multi_thread")]
async fn driver_clears_the_checkpoint_when_the_initiator_disconnects_during_approval() {
    let mut rig = spawn_approval_disconnect_driver("thread-disconnect").await;

    // 审批请求命中"发起方已断连"分支 → 收尾并 return。
    let ev = tokio::time::timeout(EVENT_WAIT, rig.turn_rx.recv())
        .await
        .expect("driver must report Finished when the initiator is gone")
        .expect("turn channel must stay open");
    assert!(matches!(ev, TurnEvent::Finished { ref turn_id, .. } if turn_id == "turn-1"));

    // 仍在线的订阅者收到 interrupted 的 `turn/completed`，带非空 error。
    let frame = wait_for_turn_completed(&mut rig.observer_rx).await;
    assert_eq!(
        frame["params"]["status"], "interrupted",
        "an approval disconnect must be reported as interrupted: {frame}"
    );
    assert!(
        frame["params"]["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty()),
        "an approval disconnect must carry a visible non-empty error: {frame}"
    );

    // clear_partial 发生在 Finished 之后；轮询等待（文件可能已被删除）。
    let partial = rig
        .dir
        .path()
        .join(".yi-agent/threads/thread-disconnect.partial.json");
    for _ in 0..100 {
        if !partial.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !partial.exists(),
        "a disconnect during approval must clear the turn checkpoint"
    );

    drop(rig.prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, rig.handle).await;
}

/// Task 3 回归：审批等待期间发起客户端断连不能静默退出——仍在线的订阅者必须收到
/// 一条 `turn/completed { status: interrupted, error: 非空 }`，且完成水位被推进，
/// 让前端 `turnActive` 与未读口径都能闭环。
#[tokio::test(flavor = "multi_thread")]
async fn turn_driver_approval_disconnect_emits_interrupted_turn_completed() {
    let mut rig = spawn_approval_disconnect_driver("thread-approval-disconnect").await;

    let ev = tokio::time::timeout(EVENT_WAIT, rig.turn_rx.recv())
        .await
        .expect("driver must report Finished when the initiator is gone")
        .expect("turn channel must stay open");
    assert!(matches!(ev, TurnEvent::Finished { ref turn_id, .. } if turn_id == "turn-1"));

    let frame = wait_for_turn_completed(&mut rig.observer_rx).await;
    assert_eq!(
        frame["method"], "turn/completed",
        "unexpected frame: {frame}"
    );
    assert_eq!(frame["params"]["thread_id"], "thread-approval-disconnect");
    assert_eq!(frame["params"]["turn_id"], "turn-1");
    assert_eq!(
        frame["params"]["status"], "interrupted",
        "an approval disconnect must be reported as interrupted: {frame}"
    );
    assert_eq!(
        frame["params"]["error"], "Turn interrupted: client disconnected while awaiting approval",
        "the disconnect notice must explain why the turn was interrupted: {frame}"
    );
    let completed_at = frame["params"]["completed_at"]
        .as_i64()
        .unwrap_or_else(|| panic!("completed_at must be present: {frame}"));
    assert!(
        completed_at > 0,
        "completed_at must be a real epoch ms: {frame}"
    );

    // mark_turn_completed 在广播之后、Finished 之前落盘；此刻应已可见。
    let meta = rig
        .store
        .read_meta("thread-approval-disconnect")
        .unwrap()
        .expect("thread meta must exist");
    assert!(
        meta.last_completed_at >= completed_at,
        "the completion watermark must advance to the broadcast completed_at: meta={} frame={}",
        meta.last_completed_at,
        completed_at
    );

    drop(rig.prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, rig.handle).await;
}

/// 不带锚点（桌面 / 老客户端）→ 不做任何校验。这是零回归门禁。
#[tokio::test(flavor = "multi_thread")]
async fn turn_start_without_a_context_anchor_is_not_validated() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    // epoch 被 clear 推到 1，但客户端不带锚点 ⇒ 照常准入（服务端不做推断）。
    let cleared = clear_thread_retrying(&mut h, &tid).await;
    assert!(
        cleared.get("error").is_none(),
        "clear must succeed: {cleared}"
    );

    let resp = rpc(
        &mut h,
        71,
        "turn/start",
        json!({ "threadId": tid, "input": [{ "type": "text", "text": "hi" }] }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "no anchor must mean no validation: {resp}"
    );
    h.shutdown().await;
}

/// 锚点世代已失效（会话在客户端不知情时被 clear）→ 拒绝。
#[tokio::test(flavor = "multi_thread")]
async fn turn_start_with_a_stale_epoch_is_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    let cleared = clear_thread_retrying(&mut h, &tid).await;
    assert!(
        cleared.get("error").is_none(),
        "clear must succeed: {cleared}"
    );

    let resp = rpc(
        &mut h,
        72,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": "hi" }],
            "contextAnchor": { "contentEpoch": 0 },
        }),
    )
    .await;
    assert_eq!(
        resp["error"]["code"],
        json!(-32026),
        "must be stale_context: {resp}"
    );
    assert_eq!(resp["error"]["data"]["code"], json!("stale_context"));
    h.shutdown().await;
}

/// **关键正向用例**：锚点仍在但落后于末条 → 放行。
/// 落后是两端并存的正常形状；拒绝它会破坏父 spec 的核心场景。
#[tokio::test(flavor = "multi_thread")]
async fn turn_start_with_an_anchor_behind_the_tail_is_accepted() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    run_a_turn_and_wait_for_persist(&mut h, dir.path(), &tid, "first").await;

    // 取一个早期的 item 作为"落后"的锚点。
    let read = rpc(&mut h, 73, "thread/readItems", json!({ "threadId": tid })).await;
    let early = read["result"]["items"][0]["id"]
        .as_str()
        .expect("the first turn must have items")
        .to_string();

    // 落盘发生在 turn/completed 之后：收尾窗口内 turn/start 会被 -32012 拒。
    // 锚点校验的正向用例不该被这个无关竞态判红，故重试。
    let mut resp = json!(null);
    for attempt in 0..20 {
        resp = rpc(
            &mut h,
            74,
            "turn/start",
            json!({
                "threadId": tid,
                "input": [{ "type": "text", "text": "second" }],
                "contextAnchor": { "contentEpoch": 0, "lastItemId": early },
            }),
        )
        .await;
        if resp["error"]["code"] != json!(-32012) {
            break;
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        let _ = attempt;
    }
    assert!(
        resp.get("error").is_none(),
        "a behind-but-present anchor must pass: {resp}"
    );
    h.shutdown().await;
}

/// 锚点在世代相同的会话里已不在日志中 → 拒绝。
/// 这是 `anchor_gone` 分支的正向钉：只钉「世代不符」会漏掉同世代的失效锚点。
/// 用全新会话（epoch 0、无 item）直接构造：任何 lastItemId 都不存在，
/// 且不必先跑一轮（避免撞上 turn 收尾窗口的 `-32012`）。
#[tokio::test(flavor = "multi_thread")]
async fn turn_start_with_a_same_epoch_but_absent_anchor_is_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let resp = rpc(
        &mut h,
        75,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": "second" }],
            "contextAnchor": { "contentEpoch": 0, "lastItemId": "item-does-not-exist" },
        }),
    )
    .await;
    assert_eq!(
        resp["error"]["code"],
        json!(-32026),
        "an absent anchor must be stale_context: {resp}"
    );
    assert_eq!(resp["error"]["data"]["code"], json!("stale_context"));
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_start_accepts_an_anchor_that_lives_only_in_an_uncommitted_partial() {
    // 钉住「相对旧实现的刻意放宽」在 `turn/start` 这一层的**可观察后果**。
    //
    // 旧实现里 `contains_item_id` 只扫主 `.jsonl`，所以只存在于未提交
    // `.partial.json` 的锚点会被判「缺失」→ `stale_context`。spec §2.2.1 要求
    // partial 兜底（崩溃恢复后的锚点不该被误判缺失），于是这里改为**放行**。
    // 这不是回归，是故意选的更宽容一侧；本用例让这个行为变化可见。
    //
    // 负向控制已有 `turn_start_with_a_same_epoch_but_absent_anchor_is_rejected`
    // 覆盖（两边都没有的锚点仍拒），故这里只钉正向。
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 手工落一份「崩溃残留」的 checkpoint：其中 item 从未被 append 到主 jsonl。
    let partial = dir
        .path()
        .join(".yi-agent/threads")
        .join(format!("{tid}.partial.json"));
    std::fs::write(
        &partial,
        serde_json::to_vec(&json!({
            "turn_id": "turn-crashed",
            "items": [{
                "type": "agentMessage",
                "id": "partial-only-item",
                "text": "never committed to the main log",
            }],
            "messages": [],
        }))
        .unwrap(),
    )
    .unwrap();

    let resp = rpc(
        &mut h,
        76,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": "next" }],
            "contextAnchor": { "contentEpoch": 0, "lastItemId": "partial-only-item" },
        }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "an anchor present only in an uncommitted partial must be accepted \
         (deliberate widening, spec §2.2.1): {resp}"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_compact_is_rejected_while_a_turn_is_running() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/started") {
            break;
        }
    }
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/compact","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    // slow provider 期间会持续推 item/delta 通知,必须按 id 找到响应本身。
    let mut rejected = None;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            rejected = Some(v);
            break;
        }
    }
    let v = rejected.expect("thread/compact must respond");
    assert_eq!(v["error"]["code"], -32012, "expected turn in progress: {v}");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_clear_is_rejected_while_a_turn_is_running() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    // 等到 turn 真正开始（turn/started）再发 clear。
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/started") {
            break;
        }
    }
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/clear","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    // slow provider 期间会持续推 item/delta 通知,必须按 id 找到响应本身。
    let mut rejected = None;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            rejected = Some(v);
            break;
        }
    }
    let v = rejected.expect("thread/clear must respond");
    assert_eq!(v["error"]["code"], -32012, "expected turn in progress: {v}");
    h.shutdown().await;
}

/// Task 10:`thread/setPermissionMode` 必须实时翻转该线程的 `YoloSwitch`
/// (运行期立即生效)并把 `permission_mode` 落盘(resume 后仍读得到)。
/// server 内存里的 switch 外部不可观测,故用记录型工厂捕获工厂实际交给
/// 该线程的同一个 `YoloSwitch`,以它断言运行期开关被翻转。
#[tokio::test(flavor = "multi_thread")]
async fn set_permission_mode_toggles_and_persists() {
    use crate::thread_store::{ThreadMode, ThreadStore};

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();

    let seen: Arc<std::sync::Mutex<Vec<yi_agent_core::autonomy::YoloSwitch>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen);
    let build = move |session: Option<yi_agent_core::Session>,
                      cwd: &std::path::Path,
                      mode: ThreadMode,
                      ctx: &crate::server::SessionAssembleContext| {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(mode == ThreadMode::Yolo);
        seen_c.lock().unwrap().push(sw.clone());
        let mut built = build_test_agent(session, cwd, mode, ctx)?;
        built.yolo = sw;
        Ok(built)
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let sw = seen.lock().unwrap().last().cloned().unwrap();
    assert!(!sw.get(), "a freshly started thread must not be in yolo");

    // 切到 yolo:响应成功,运行期开关立即为 true,且已落盘。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(3)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert!(
        v.get("error").is_none(),
        "setPermissionMode must succeed: {v}"
    );
    assert_eq!(v["result"], serde_json::json!({}));
    assert!(sw.get(), "the thread's YoloSwitch must turn on immediately");
    let store = ThreadStore::new(dir.path());
    assert_eq!(
        store
            .load(&tid)
            .unwrap()
            .expect("thread meta must exist")
            .meta
            .permission_mode,
        ThreadMode::Yolo,
        "yolo must persist to disk"
    );

    // 切回 normal:开关关掉,落盘也回到 normal。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"normal"}}}}"#
    ))
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert!(
        v.get("error").is_none(),
        "setPermissionMode must succeed: {v}"
    );
    assert!(
        !sw.get(),
        "the thread's YoloSwitch must turn off immediately"
    );
    assert_eq!(
        store
            .load(&tid)
            .unwrap()
            .expect("thread meta must exist")
            .meta
            .permission_mode,
        ThreadMode::Normal,
        "normal must persist to disk"
    );

    h.shutdown().await;
}

/// `thread/start` 新会话的默认权限模式跟随启动配置 `cfg.yolo`：`--yolo`
/// 开启时以 Yolo 起步（响应、运行期开关、磁盘 meta 三处一致），且仍可经
/// `thread/setPermissionMode` 切回 normal。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_defaults_to_yolo_when_config_yolo_is_true_and_can_switch_back_to_normal() {
    use crate::thread_store::{ThreadMode, ThreadStore};

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.yolo = true;

    let seen: Arc<std::sync::Mutex<Vec<yi_agent_core::autonomy::YoloSwitch>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen);
    let build = move |session: Option<yi_agent_core::Session>,
                      cwd: &std::path::Path,
                      mode: ThreadMode,
                      ctx: &crate::server::SessionAssembleContext| {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(mode == ThreadMode::Yolo);
        seen_c.lock().unwrap().push(sw.clone());
        let mut built = build_test_agent(session, cwd, mode, ctx)?;
        built.yolo = sw;
        Ok(built)
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);

    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let resp = read_response(&mut h, 2).await;
    assert!(
        resp.get("error").is_none(),
        "thread/start must succeed: {resp}"
    );
    let tid = resp["result"]["thread_id"]
        .as_str()
        .expect("thread/start must return thread_id")
        .to_string();
    assert_eq!(
        resp["result"]["permission_mode"].as_str(),
        Some("yolo"),
        "thread/start must inherit cfg.yolo as permission_mode: {resp}"
    );

    let sw = seen.lock().unwrap().last().cloned().unwrap();
    assert!(sw.get(), "the new thread's YoloSwitch must start on");

    let store = ThreadStore::new(dir.path());
    assert_eq!(
        store
            .load(&tid)
            .unwrap()
            .expect("thread meta must exist")
            .meta
            .permission_mode,
        ThreadMode::Yolo,
        "cfg.yolo must persist as the new thread's mode"
    );

    // 切回 normal：响应成功、运行期开关关闭、落盘回到 normal。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"normal"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 3).await;
    assert!(
        v.get("error").is_none(),
        "setPermissionMode must succeed: {v}"
    );
    assert!(
        !sw.get(),
        "the thread's YoloSwitch must turn off immediately"
    );
    assert_eq!(
        store
            .load(&tid)
            .unwrap()
            .expect("thread meta must exist")
            .meta
            .permission_mode,
        ThreadMode::Normal,
        "normal must persist to disk"
    );

    h.shutdown().await;
}

/// `thread/resume` 必须按历史会话各自落盘的 `permission_mode` 恢复：即便本次
/// 进程以 `cfg.yolo = true` 启动，历史 Normal 会话也不被强行提权。
#[tokio::test(flavor = "multi_thread")]
async fn thread_resume_preserves_normal_mode_even_when_config_yolo_is_true() {
    use crate::thread_store::{ThreadMode, ThreadStore};

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.yolo = true;

    // 冷会话：盘上只有 meta，permission_mode 为 Normal。
    let tid = "thread-cold-normal";
    let store = ThreadStore::new(dir.path());
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: tid.into(),
            cwd: dir.path().to_string_lossy().to_string(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();

    let seen: Arc<std::sync::Mutex<Vec<yi_agent_core::autonomy::YoloSwitch>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen);
    let build = move |session: Option<yi_agent_core::Session>,
                      cwd: &std::path::Path,
                      mode: ThreadMode,
                      ctx: &crate::server::SessionAssembleContext| {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(mode == ThreadMode::Yolo);
        seen_c.lock().unwrap().push(sw.clone());
        let mut built = build_test_agent(session, cwd, mode, ctx)?;
        built.yolo = sw;
        Ok(built)
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);

    initialize(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let resp = read_response(&mut h, 5).await;
    assert!(
        resp.get("error").is_none(),
        "thread/resume must succeed: {resp}"
    );
    assert_eq!(
        resp["result"]["permission_mode"].as_str(),
        Some("normal"),
        "thread/resume must preserve the persisted mode: {resp}"
    );

    let sw = seen.lock().unwrap().last().cloned().unwrap();
    assert!(
        !sw.get(),
        "a historical normal thread must not be elevated by cfg.yolo"
    );

    h.shutdown().await;
}

/// Task 10:非法 `mode` 报 `-32602`(且优先于 thread 存在性校验);未知
/// `threadId` 报 `-32011`。两者分别用独立请求覆盖。
#[tokio::test(flavor = "multi_thread")]
async fn set_permission_mode_rejects_bad_mode_and_unknown_thread() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 非法 mode:即便 thread 真实存在也必须 `-32602`。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"bogus"}}}}"#
    ))
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(3)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert_eq!(
        v["error"]["code"], -32602,
        "invalid mode must be invalid_params: {v}"
    );

    // 未知 thread + 合法 mode → `-32011`。
    h.send(
        r#"{"jsonrpc":"2.0","id":4,"method":"thread/setPermissionMode","params":{"threadId":"nope","mode":"yolo"}}"#,
    )
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert_eq!(
        v["error"]["code"], -32011,
        "unknown thread must be unknown_thread: {v}"
    );

    // 非法 mode + 未知 thread → 仍是 `-32602`:证明 mode 校验先于 thread
    // 存在性,不会因 threadId 未知而退化成 `-32011`。
    h.send(
        r#"{"jsonrpc":"2.0","id":5,"method":"thread/setPermissionMode","params":{"threadId":"nope","mode":"bogus"}}"#,
    )
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(5)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert_eq!(
        v["error"]["code"], -32602,
        "invalid mode must win over thread existence: {v}"
    );

    // 缺少 threadId → `-32602`(invalid params)。
    h.send(
        r#"{"jsonrpc":"2.0","id":6,"method":"thread/setPermissionMode","params":{"mode":"yolo"}}"#,
    )
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(6)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert_eq!(
        v["error"]["code"], -32602,
        "missing threadId must be invalid_params: {v}"
    );

    // 非字符串 mode(数字)→ `-32602`:`as_str()` 落空,走 `_` 分支。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":5}}}}"#
    ))
    .await;
    let mut resp = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(7)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("setPermissionMode must respond");
    assert_eq!(
        v["error"]["code"], -32602,
        "non-string mode must be invalid_params: {v}"
    );

    h.shutdown().await;
}

/// 正常一轮结束后,状态序列为 running → idle。
#[tokio::test(flavor = "multi_thread")]
async fn turn_emits_running_then_idle_status() {
    let mut h = Harness::new();
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    let running = read_until_method(&mut h, "thread/status/updated").await;
    assert_eq!(running["params"]["thread_id"], tid);
    assert_eq!(running["params"]["status"], "running");

    let idle = loop {
        let v = read_until_method(&mut h, "thread/status/updated").await;
        if v["params"]["status"] == "idle" {
            break v;
        }
    };
    assert_eq!(idle["params"]["thread_id"], tid);
    h.shutdown().await;
}

/// 两个 thread 的 turn 可同时在跑:各自的 listAll 状态同为 running。
#[tokio::test(flavor = "multi_thread")]
async fn two_threads_run_turns_concurrently() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let a = read_thread_start_response(&mut h, 2).await;
    h.send(r#"{"jsonrpc":"2.0","id":4,"method":"thread/start","params":{}}"#)
        .await;
    let b = read_thread_start_response(&mut h, 4).await;

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{a}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"turn/start","params":{{"threadId":"{b}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    // 两个 turn/started 都应到达(无跨 thread 的 -32012)。
    let mut started = std::collections::HashSet::new();
    for _ in 0..20 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/started") {
            started.insert(v["params"]["thread_id"].as_str().unwrap().to_string());
        }
        if started.contains(&a) && started.contains(&b) {
            break;
        }
    }
    assert!(
        started.contains(&a) && started.contains(&b),
        "both turns must start: {started:?}"
    );

    // 此刻 listAll 里两个 thread 都是 running。
    h.send(r#"{"jsonrpc":"2.0","id":6,"method":"thread/listAll","params":{}}"#)
        .await;
    let all = loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(6)) {
            break v;
        }
    };
    let status_of = |id: &str| -> String {
        all["result"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["threads"].as_array().unwrap())
            .find(|t| t["thread_id"] == id)
            .map(|t| t["status"].as_str().unwrap().to_string())
            .expect("thread must be listed")
    };
    assert_eq!(status_of(&a), "running");
    assert_eq!(status_of(&b), "running");

    // 收尾:中断两个 turn 以便优雅退出。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"turn/interrupt","params":{{"threadId":"{a}"}}}}"#
    ))
    .await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":8,"method":"turn/interrupt","params":{{"threadId":"{b}"}}}}"#
    ))
    .await;
    h.shutdown().await;
}

/// 审批超时后状态必须离开 awaiting_approval(前端据此清掉残留审批框)。
#[tokio::test(flavor = "multi_thread")]
async fn approval_timeout_leaves_awaiting_status() {
    let mut h = Harness::with_factory(build_permission_agent, Duration::from_millis(150));
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    // 应先看到 awaiting_approval。
    let mut saw_awaiting = false;
    // 之后必须离开 awaiting_approval(超时 → 回 running → idle)。
    let mut left_awaiting = false;
    for _ in 0..60 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/status/updated") {
            match v["params"]["status"].as_str().unwrap() {
                "awaiting_approval" => saw_awaiting = true,
                _ if saw_awaiting => {
                    left_awaiting = true;
                    break;
                }
                _ => {}
            }
        }
    }
    assert!(saw_awaiting, "must enter awaiting_approval");
    assert!(left_awaiting, "must leave awaiting_approval after timeout");
    h.shutdown().await;
}

/// 手机（Control）必须能切换会话权限模式：设计 §2 的「引导去桌面端授权」
/// 入口在代码里并不存在，admin-only 会让手机端的 YOLO 切换永远是死路。
/// 与 `thread/setModel` 同档（Control）。
#[tokio::test(flavor = "multi_thread")]
async fn a_control_client_may_switch_permission_mode() {
    let mut h = Harness::with_scope(Scope::Control).await;
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 9).await;
    assert!(
        v["result"].is_object(),
        "Control 客户端必须能切换到 yolo: {v}"
    );
    h.shutdown().await;
}

/// 最低档 `Observe` 仍必须被拒：读-only 客户端不得放开沙箱。
#[tokio::test(flavor = "multi_thread")]
async fn an_observe_client_cannot_switch_permission_mode() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 9).await;
    assert_eq!(v["error"]["code"], -32014, "Observe 客户端必须被拒: {v}");
    h.shutdown().await;
}

/// `thread/start` 响应必须直接带权威 `permission_mode`（新线程恒 normal）。
/// 客户端靠它建起 mode chip,不必再回读 listAll(那条路径异步、可失败、可竞态)。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_response_carries_permission_mode() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":20,"method":"thread/start","params":{}}"#)
        .await;
    let mut resp = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(20)) {
            resp = Some(v);
            break;
        }
    }
    let resp = resp.expect("thread/start response");
    assert_eq!(
        resp["result"]["permission_mode"].as_str(),
        Some("normal"),
        "thread/start must carry permission_mode: {resp}"
    );
    h.shutdown().await;
}

/// `thread/resume` 响应必须带该会话**持久化**的模式:手机打开一个电脑上
/// 已置 yolo 的会话,必须一次请求就看到 yolo,而不是「未知 / 等回读」。
#[tokio::test(flavor = "multi_thread")]
async fn thread_resume_response_carries_persisted_permission_mode() {
    let mut h = Harness::new();
    let tid = start_thread(&mut h).await;
    // 切 yolo（走真实 RPC，确保落盘）。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(9)) {
            break;
        }
    }
    // 再 resume 同一 thread。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":30,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut resp = None;
    for _ in 0..24 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(30)) {
            resp = Some(v);
            break;
        }
    }
    let resp = resp.expect("thread/resume response");
    assert_eq!(
        resp["result"]["permission_mode"].as_str(),
        Some("yolo"),
        "thread/resume must carry the persisted mode: {resp}"
    );
    h.shutdown().await;
}

/// 切换模式必须**广播** `thread/permissionModeChanged`:这是跨客户端同步
/// （桌面改 → 手机同步、手机改 → 桌面 chip 同步）的唯一通道。
#[tokio::test(flavor = "multi_thread")]
async fn switching_permission_mode_broadcasts_the_change() {
    let mut h = Harness::new(); // stdio = Admin,但广播与 scope 无关
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"thread/setPermissionMode","params":{{"threadId":"{tid}","mode":"yolo"}}}}"#
    ))
    .await;

    // 响应与通知都在流上,顺序不保证;分别收敛。
    let mut response: Option<serde_json::Value> = None;
    let mut changed: Option<serde_json::Value> = None;
    for _ in 0..6 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(9)) {
            response = Some(v);
        } else if v.get("method").and_then(|m| m.as_str()) == Some("thread/permissionModeChanged") {
            changed = Some(v);
        }
        if response.is_some() && changed.is_some() {
            break;
        }
    }
    assert!(response.is_some(), "setPermissionMode 必须有响应");
    let changed = changed.expect("must broadcast thread/permissionModeChanged");
    assert_eq!(changed["params"]["thread_id"].as_str(), Some(tid.as_str()));
    assert_eq!(changed["params"]["mode"].as_str(), Some("yolo"));
    h.shutdown().await;
}

/// `thread/setPreserveThinking` 必须落盘 meta 的 `preserve_thinking` 并广播
/// `thread/preserveThinkingChanged`(跨客户端同步开关的唯一通道)。形状照
/// `thread_set_reasoning_effort_persists_and_broadcasts`。
#[tokio::test(flavor = "multi_thread")]
async fn thread_set_preserve_thinking_persists_and_broadcasts() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"thread/subscribe","params":{{"threadIds":["{tid}"]}}}}"#
    ))
    .await;
    assert_eq!(
        read_response(&mut h, 9).await["result"]["subscribed"][0].as_str(),
        Some(tid.as_str())
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/setPreserveThinking","params":{{"threadId":"{tid}","preserve":false}}}}"#
    ))
    .await;

    let mut response: Option<serde_json::Value> = None;
    let mut changed: Option<serde_json::Value> = None;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(20)) {
            response = Some(v);
        } else if v.get("method").and_then(|m| m.as_str()) == Some("thread/preserveThinkingChanged")
        {
            changed = Some(v);
        }
        if response.is_some() && changed.is_some() {
            break;
        }
    }
    let response = response.expect("setPreserveThinking must respond");
    assert_eq!(response["result"]["ok"], true, "got {response}");
    assert_eq!(
        response["result"]["preserve"], false,
        "the response must echo the applied flag: {response}"
    );
    let changed = changed.expect("must broadcast thread/preserveThinkingChanged");
    assert_eq!(changed["params"]["thread_id"].as_str(), Some(tid.as_str()));
    assert_eq!(changed["params"]["preserve"], false);

    // 落盘:resume 走的正是这份 meta。
    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("setPreserveThinking must persist meta");
    assert!(
        !loaded.meta.preserve_thinking,
        "the flag must be persisted to disk"
    );
    h.shutdown().await;
}

/// 与 `thread/setReasoningEffort` 同档:`Observe` 客户端必须被拒 `-32014`。
#[tokio::test(flavor = "multi_thread")]
async fn an_observe_client_cannot_set_preserve_thinking() {
    let mut h = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut h).await;
    h.send(
        r#"{"jsonrpc":"2.0","id":20,"method":"thread/setPreserveThinking","params":{"threadId":"t1","preserve":false}}"#,
    )
    .await;
    let v = h.read_value().await;
    assert_eq!(v["error"]["code"], -32014, "got {v}");
    h.shutdown().await;
}

/// 订阅者存在时，合并器把 delta 攒起来。若屏障缺失，`item/completed` 会
/// **越过**自己那条尚未刷出的 delta 先发出——客户端先按 id 整条替换成完整
/// 文本，随后那条迟到的 delta 又被就地追加一遍，于是*尾部*被重复一次。
///
/// 契约：某 item 的 `item/completed` 之后，不得再出现该 item 的 `item/delta`。
#[tokio::test(flavor = "multi_thread")]
async fn a_completed_item_never_trails_its_own_buffered_delta() {
    // 用独立临时目录，**不要**退回 `Harness::new()` 的共享 `/tmp/yi-agent-app-server-test`。
    //
    // `thread/start` 会经 `attach_delegation` → `attach_cwd_runtime` →
    // `ensure_owned_runtime` 同步拉起/复用该 cwd 的 subagent daemon。共享 cwd 意味着
    // 全量并发时上百个测试抢同一个 socket 与同一个 daemon：抢到健康 daemon 的只要
    // 几十毫秒，需要重新拉起或排队握手的高达 12~27s，超过 `EVENT_WAIT`(30s) 就
    // panic 成 `timed out waiting for a message`。隔离 cwd 后本测试恒定 ~150ms，
    // 与并发无关。
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;
    // 制造「存在已订阅客户端」：这会让驱动走合并路径（生产里由手机订阅触发）。
    h.hub()
        .subscribe(&crate::broadcast::ClientId::local(), vec![tid.clone()]);
    assert!(
        h.hub().has_subscribed_clients(),
        "订阅后必须走合并路径，否则本用例测不到屏障"
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;

    // 收集到 turn/completed 为止，记录 agent item 的 completed 位置与其 id。
    let mut completed_agent_id: Option<String> = None;
    let mut saw_turn_completed = false;
    let mut frames: Vec<serde_json::Value> = Vec::new();
    for _ in 0..40 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            saw_turn_completed = true;
            frames.push(v);
            break;
        }
        if v.get("method").and_then(|m| m.as_str()) == Some("item/completed")
            && v["params"]["item"]["type"] == "agentMessage"
        {
            completed_agent_id = v["params"]["item"]["id"].as_str().map(str::to_string);
        }
        frames.push(v);
    }
    assert!(saw_turn_completed, "turn 必须完成: {frames:?}");
    let agent_id = completed_agent_id.expect("agent message 必须有 item/completed");

    // 完成之后，同一条 item 的 delta 绝不能再出现。
    let mut stray: Vec<serde_json::Value> = Vec::new();
    for _ in 0..5 {
        match h.try_read_value(Duration::from_millis(200)).await {
            Some(v) => {
                if v.get("method").and_then(|m| m.as_str()) == Some("item/delta")
                    && v["params"]["item_id"] == serde_json::json!(agent_id)
                {
                    stray.push(v);
                }
            }
            None => break,
        }
    }
    assert!(
        stray.is_empty(),
        "item/completed 之后不得再追加同一 item 的 delta（尾部会被重复）: {stray:?}"
    );
    h.shutdown().await;
}

/// Approval is one-question/one-answer even with many clients: the first
/// answer routes to the driver, a second answer for the same `perm_id` is a
/// no-op success (not an error — the other device may simply have tapped
/// "allow" a beat later).
///
/// The full two-client ws round trip (including the `approvalResolved`
/// broadcast) belongs to Task 5's E2E; here the routing core is pinned.
#[tokio::test(flavor = "multi_thread")]
async fn the_second_approval_answer_is_a_noop_and_the_first_wins() {
    let pending: crate::server::PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = oneshot::channel::<Decision>();
    pending.lock().await.insert(
        "perm-1".to_string(),
        crate::server::PendingApproval {
            tx,
            thread_id: "thread-1".to_string(),
            frame: json!({
                "jsonrpc": "2.0",
                "id": "perm-1",
                "method": "item/toolCall/requestApproval",
                "params": { "threadId": "thread-1", "toolName": "bash" }
            }),
        },
    );

    let resp = ClientResponse {
        jsonrpc: Some("2.0".to_string()),
        id: RequestId::Str("perm-1".to_string()),
        result: Some(json!({ "decision": "allow_once" })),
        error: None,
    };

    let first = route_client_response(resp.clone(), &pending)
        .await
        .expect("the first answer must route to the waiting driver");
    assert_eq!(first.0, "perm-1");
    assert!(matches!(first.1, Decision::AllowOnce));

    // The same client (or a second one) answers again: no-op, not an error.
    let second = route_client_response(resp, &pending).await;
    assert!(
        second.is_none(),
        "a second answer for an already-resolved approval must be a no-op"
    );

    // The driver saw exactly one decision.
    assert!(matches!(rx.try_recv(), Ok(Decision::AllowOnce)));
    assert!(
        rx.try_recv().is_err(),
        "the driver must receive exactly one decision"
    );
}

/// `thread/readItems` 对**正在跑**的会话是只读的：调用它**不得**中断回合。
///
/// 这正是它相对 `thread/resume` 的关键差异（resume 会先 interrupt 在跑的 turn）。
#[tokio::test(flavor = "multi_thread")]
async fn read_items_does_not_interrupt_a_running_turn() {
    let mut h = Harness::with_factory(build_slow_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    // 等回合真正开始。
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/started") {
            break;
        }
    }
    // 只读补齐：slow provider 期间会持续推 item/delta，按 id 找响应本身。
    // 预算用墙钟而非帧数：慢 provider 每 5ms 一段 delta，并行负载下几十帧可能
    // 全是 delta，旧写法的「12 帧」会把一个正在路上的响应判成没响应。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/readItems","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let v = read_response_within_budget(&mut h, 4).await;
    assert!(v.get("error").is_none(), "readItems 不应出错: {v}");
    // SlowProvider 每 5ms 推一段 item/delta、且永不结束。若 readItems 打断了
    // 回合，此后就再不会有任何 delta；反之则必有。故"响应之后还收得到 delta"
    // 是"回合仍在跑"的确定性判据。
    let mut deltas_after = 0usize;
    for _ in 0..20 {
        let n = h.read_value().await;
        match n.get("method").and_then(|m| m.as_str()) {
            Some("item/delta") => {
                deltas_after += 1;
                if deltas_after >= 2 {
                    break;
                }
            }
            Some("turn/completed") => break,
            _ => {}
        }
    }
    assert!(
        deltas_after >= 2,
        "readItems 之后回合必须仍在跑（仍持续产生 item/delta），实际 {deltas_after} 段"
    );
    h.shutdown().await;
}

/// 跨客户端同步的端到端证明:桌面(stdio)改 mode,手机(ws,Control)必须收到
/// `thread/permissionModeChanged`——修复前没有任何 mode 通知,手机停在旧值。
#[tokio::test(flavor = "multi_thread")]
async fn merged_loop_fans_out_permission_mode_change_to_ws_client() {
    let mut h = MergedHarness::new().await;
    let mut ws = h.connect_ws().await;
    crate::test_support::initialize(&mut ws).await;

    // stdio 起一个 thread。
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = h.read_value().await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let mut thread_id = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(2)) {
            thread_id = Some(v["result"]["thread_id"].as_str().unwrap().to_string());
            break;
        }
    }
    let thread_id = thread_id.expect("thread/start response");

    // ws 客户端先收到 thread/started（建立它的视图），再等 mode 通知。
    let _ = ws_await_notification(&mut ws, "thread/started").await;

    // stdio 切 yolo。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/setPermissionMode","params":{{"threadId":"{thread_id}","mode":"yolo"}}}}"#
    ))
    .await;

    let notif = ws_await_notification(&mut ws, "thread/permissionModeChanged").await;
    assert_eq!(
        notif["params"]["thread_id"].as_str(),
        Some(thread_id.as_str())
    );
    assert_eq!(notif["params"]["mode"].as_str(), Some("yolo"));
    h.shutdown().await;
}

/// 回归（Stop 点不动）：对**没有活跃轮**的 thread 发 `turn/interrupt` 时，
/// 响应必须如实告知「已经空闲」，而不是回一个空的 `ok {}`。
///
/// 前端 `turnActive` 只由 `turn/started` / `turn/completed` 翻转，没有任何对账
/// 兜底。一旦 `turn/completed` 在出站队列被灌满时丢掉（见
/// `a_critical_notification_survives_a_full_outbound_queue`），前端会永远显示
/// Stop；此时点 Stop 会发来这条请求，而服务端因为 `active_turn_id` 已经是
/// `None` 而什么都不做——旧实现仍然回 `ok {}`，前端无从知道自己该把状态改回
/// Idle，按钮就此永久卡在 Stop。返回 `alreadyIdle: true` 让客户端能就地纠正。
#[tokio::test(flavor = "multi_thread")]
async fn interrupt_on_an_idle_thread_reports_that_it_was_already_idle() {
    let (mut h, _dir) = isolated_harness().await;
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h, 1).await;
    let tid = start_thread(&mut h).await;

    // 这一轮从未启动过：thread 处于 Idle，没有 active_turn_id。
    let resp = rpc(
        &mut h,
        2,
        "turn/interrupt",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "interrupting an idle thread is not an error: {resp}"
    );
    assert_eq!(
        resp["result"]["alreadyIdle"],
        serde_json::json!(true),
        "the client must learn that nothing was running, so it can drop a stale Stop: {resp}"
    );
    h.shutdown().await;
}

/// 回合结束记 `last_completed_at`，且不动 `updated_at` 的既有语义。
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_turn_records_its_completion_time() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    run_a_turn_and_wait_for_persist(&mut h, dir.path(), &tid, "hello").await;

    let meta_path = dir
        .path()
        .join(".yi-agent/threads")
        .join(format!("{tid}.meta.json"));
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert!(
        meta["last_completed_at"].as_u64().unwrap_or(0) > 0,
        "a finished turn must stamp last_completed_at: {meta}"
    );

    h.shutdown().await;
}

/// `clear` / `compact` 不是回合结束：不得记完成时间。
///
/// 若记了，刚清空上下文的会话会凭空亮起蓝点——另一端看到「有东西没读」，
/// 点进去却什么都没有。
#[tokio::test(flavor = "multi_thread")]
async fn clear_does_not_record_a_completion() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let cleared = clear_thread_retrying(&mut h, &tid).await;
    assert!(
        cleared.get("error").is_none(),
        "clear must succeed: {cleared}"
    );

    let meta_path = dir
        .path()
        .join(".yi-agent/threads")
        .join(format!("{tid}.meta.json"));
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(
        meta["last_completed_at"].as_u64(),
        Some(0),
        "clearing is not a completion: {meta}"
    );

    h.shutdown().await;
}

/// `turn/completed` 必须自带完成时间。
///
/// 广播发生在落盘之前，客户端收到后立刻重拉列表会读到旧的 `last_completed_at`。
/// 通知自带时间戳让客户端按 max 合并，那次竞态自然消失。
#[tokio::test(flavor = "multi_thread")]
async fn turn_completed_carries_its_completion_time() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 930, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hi" }] },
        })
        .to_string(),
    )
    .await;

    let frame = await_notification(&mut h, "turn/completed", EVENT_WAIT)
        .await
        .expect("the turn must report completion");
    assert!(
        frame["params"]["completed_at"].as_u64().unwrap_or(0) > 0,
        "turn/completed must carry completed_at so the client can merge it \
         without racing the persist: {frame}"
    );

    h.shutdown().await;
}

/// 一轮完整 turn：`turn/started` 带 `started_at > 0`、`turn/completed` 带
/// 同一个 `started_at` 与非负 `duration_ms`，落盘后 `thread/readItems` 回传包含
/// 该 `turn_id` 的 `turnTimings`。
#[tokio::test(flavor = "multi_thread")]
async fn turn_emits_started_at_duration_ms_and_read_items_returns_turn_timings() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 1201, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hi" }] },
        })
        .to_string(),
    )
    .await;

    let mut turn_id: Option<String> = None;
    let mut started: Option<serde_json::Value> = None;
    let mut completed: Option<serde_json::Value> = None;
    for _ in 0..40 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(1201)) {
            turn_id = v["result"]["turn_id"].as_str().map(|s| s.to_string());
        }
        match v.get("method").and_then(|m| m.as_str()) {
            Some("turn/started") => started = Some(v),
            Some("turn/completed") => {
                completed = Some(v);
                break;
            }
            _ => {}
        }
    }
    let turn_id = turn_id.expect("turn/start must return turn_id");
    let started = started.expect("turn/started must be emitted");
    let completed = completed.expect("turn/completed must be emitted");

    let started_at = started["params"]["started_at"]
        .as_u64()
        .unwrap_or_else(|| panic!("turn/started must carry started_at: {started}"));
    assert!(
        started_at > 0,
        "started_at must be a positive epoch ms: {started}"
    );
    assert_eq!(
        completed["params"]["started_at"].as_u64(),
        Some(started_at),
        "turn/completed must carry the same started_at: {completed}"
    );
    let duration_ms = completed["params"]["duration_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("turn/completed must carry duration_ms: {completed}"));
    assert!(
        duration_ms < 3_600_000,
        "duration_ms must be a small non-negative duration, got {duration_ms}"
    );

    // 等落盘完成（回合释放回 Idle），再读回 `turnTimings`。
    wait_until_turn_released(&mut h, &tid).await;
    let read = rpc(
        &mut h,
        1202,
        "thread/readItems",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert!(
        read.get("error").is_none(),
        "readItems must succeed: {read}"
    );
    let timings = read["result"]["turnTimings"]
        .as_array()
        .unwrap_or_else(|| panic!("readItems must carry turnTimings after a turn: {read}"));
    let entry = timings
        .iter()
        .find(|t| t["turn_id"] == serde_json::json!(turn_id))
        .unwrap_or_else(|| panic!("turnTimings must contain {turn_id}: {timings:?}"));
    assert_eq!(entry["started_at"].as_u64(), Some(started_at));
    assert!(
        entry["completed_at"].as_u64().unwrap_or(0) > 0,
        "a finished turn's timing must carry completed_at: {entry}"
    );
    assert_eq!(
        entry["duration_ms"].as_u64(),
        Some(duration_ms),
        "the persisted duration_ms must match the broadcast one: {entry}"
    );

    h.shutdown().await;
}

/// 空会话没有 timing 记录：`thread/readItems` 响应不得包含 `turnTimings` 键
/// （老响应逐字节不变）。
#[tokio::test(flavor = "multi_thread")]
async fn read_items_omits_turn_timings_key_when_empty() {
    let mut h = Harness::new();
    let tid = start_thread(&mut h).await;

    let read = rpc(
        &mut h,
        1301,
        "thread/readItems",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert!(
        read.get("error").is_none(),
        "readItems must succeed: {read}"
    );
    assert!(
        read["result"].get("turnTimings").is_none(),
        "turnTimings must be omitted when there is no timing record: {read}"
    );

    h.shutdown().await;
}

/// 广播的完成时刻必须与落盘的是**同一个值**（而不是「广播一个、随后落盘另一个」）。
///
/// 这是一条容易漏掉、且只会在跨端场景暴露的顺序约束：`turn/completed` 在流循环
/// 里就广播出去了，落盘发生在循环**之后**。若两处各取一次 `now_millis()`，落盘的
/// 那个必然更晚。于是另一端收到通知立刻发 `thread/markRead` 时，写下的已读水位
/// 会**低于**稍后才落盘的完成水位 ⇒ 服务端判为「读完之后又跑完了一轮」⇒ 重连
/// 后蓝点复活。用户看到的现象就是「我明明在手机上读过了，电脑上又亮了」。
///
/// 断言取 `<=` 而非 `==`：要紧的是落盘值**不晚于**广播值（已读才能盖住它）。
#[tokio::test(flavor = "multi_thread")]
async fn the_persisted_completion_is_not_later_than_the_broadcast_one() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 933, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hi" }] },
        })
        .to_string(),
    )
    .await;

    let frame = await_notification(&mut h, "turn/completed", EVENT_WAIT)
        .await
        .expect("the turn must report completion");
    let broadcast_at = frame["params"]["completed_at"]
        .as_u64()
        .expect("turn/completed must carry completed_at");

    // 等到落盘真的发生（meta 里的完成水位出现），再比这一刻的两个值。
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut persisted_at = 0u64;
    while tokio::time::Instant::now() < deadline {
        let path = dir
            .path()
            .join(".yi-agent/threads")
            .join(format!("{tid}.meta.json"));
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(meta) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            persisted_at = meta["last_completed_at"].as_u64().unwrap_or(0);
            if persisted_at > 0 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(persisted_at > 0, "the turn's completion must reach disk");

    assert!(
        persisted_at <= broadcast_at,
        "the persisted completion ({persisted_at}) must not be later than the \
         broadcast one ({broadcast_at}): a client that marks the thread read on \
         receiving turn/completed would otherwise write a read watermark that the \
         server then considers older than the completion, and the dot comes back \
         after reconnect"
    );

    h.shutdown().await;
}

/// 落盘失败（append 写不进去）**不得**连带丢掉「这一轮跑完了」这件事。
///
/// 两条失败是独立的：日志写失败只代表内容没存下来，回合本身确确实实结束了，用户
/// 也在流里看到了输出。若把完成时刻的记账绑在 append 成功分支上，这一轮在未读
/// 口径里就凭空消失——另一端重连后看不到任何「有新内容」的提示，直到下一轮跑完。
///
/// 失败注入：把 `threads.db` 换成一个**目录**，`Connection::open` 必然失败。
///
/// 迁移后一轮的落盘是一次 SQLite 事务，不再追加 `.jsonl`，所以故障必须注入到
/// 这条新路径上：原来的「把 `<thread>.jsonl` 换成目录」对 SQLite 没有任何影响，
/// 测试会静默变成「append 成功」而失去意义。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_append_still_records_the_completion() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let db_path = dir.path().join(".yi-agent/threads").join("threads.db");
    std::fs::create_dir_all(&db_path).expect("sabotage: the db path becomes a directory");

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 934, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hi" }] },
        })
        .to_string(),
    )
    .await;
    let frame = await_notification(&mut h, "turn/completed", EVENT_WAIT)
        .await
        .expect("the turn itself must still complete");
    let broadcast_at = frame["params"]["completed_at"].as_u64().unwrap_or(0);
    assert!(broadcast_at > 0);

    let meta_path = dir
        .path()
        .join(".yi-agent/threads")
        .join(format!("{tid}.meta.json"));
    // `turn/completed` 是广播，完成标记的落盘排在它之后（`persist_and_finish_turn`
    // 里刻意放在 append 成功/失败之外）。所以这里不能读完一次就断言：广播到达
    // 的那一刻，meta 里还可能是旧的 `last_completed_at`。等它追上来，不是放宽
    // 断言——断言仍然是「必须等于广播带来的那个时刻」。
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let meta: serde_json::Value = loop {
        let raw = std::fs::read_to_string(&meta_path).unwrap();
        let meta: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if meta["last_completed_at"].as_u64().unwrap_or(0) > 0 {
            break meta;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "a failed append must not swallow the completion stamp: {meta}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        meta["last_completed_at"].as_u64().unwrap_or(0),
        broadcast_at,
        "a failed append must not swallow the completion stamp: {meta}"
    );

    for (id, method) in [(935, "thread/delete"), (936, "thread/resume")] {
        h.send(
            &serde_json::json!({"id":id,"method":method,"params":{"threadId":tid,"force":true}})
                .to_string(),
        )
        .await;
        let response = read_response(&mut h, id).await;
        assert!(
            response.get("error").is_some(),
            "unsaved turn must refuse {method}: {response}"
        );
        assert!(
            db_path.is_dir(),
            "failed barrier must preserve original storage"
        );
    }

    let partial = dir
        .path()
        .join(".yi-agent/threads")
        .join(format!("{tid}.partial.json"));
    let recovered: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&partial).expect("final checkpoint retained"),
    )
    .unwrap();
    assert!(
        recovered["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "agentMessage")
    );
    std::fs::remove_dir(&db_path).unwrap();
    h.send(
        &serde_json::json!({"id":937,"method":"thread/resume","params":{"threadId":tid}})
            .to_string(),
    )
    .await;
    let response = read_response(&mut h, 937).await;
    assert!(
        response.get("error").is_none(),
        "repairing storage must allow a real persistence retry: {response}"
    );
    assert!(
        crate::thread_store::ThreadStore::new(dir.path())
            .persisted_item_jsons_for_test(&tid)
            .unwrap()
            .iter()
            .any(|item| item["type"] == "agentMessage"),
        "the retained record must reach the store once storage is repaired"
    );

    h.shutdown().await;
}

/// Every turn must (re)prepare delegation with the daemon and announce it.
///
/// The bug this pins is the one users hit as
/// "a settled parent task (state: stalled) cannot spawn descendants": delegation
/// used to be decided once per process. A turn now prepares the container's
/// binding, opens a turn, registers the turn's execution and installs the turn's
/// own tool set -- so the second turn proves a *new* turn is admitted after the
/// first one ended, not that one activation happened to succeed.
#[tokio::test(flavor = "multi_thread")]
async fn session_delegation_lifecycle_app_server_prepares_every_turn() {
    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let mut announced_turns: Vec<String> = Vec::new();
    for id in [31, 32] {
        // Starting a turn back to back is refused with "turn already in progress"
        // until the server clears `active_turn_id`, which happens after the
        // completion notification is broadcast. Retrying is the honest way for a
        // test to express "the previous turn is over", instead of guessing at the
        // relative order of two independent events.
        // `active_turn_id` is cleared when the driver's finished event is consumed,
        // which can be after `thread/status/updated: idle` is broadcast. A refusal
        // therefore means "the previous turn is still being retired", and the test
        // retries instead of asserting on that unrelated race.
        let mut attempt = 0;
        loop {
            h.send(&format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hello"}}]}}}}"#
            ))
            .await;
            let mut refused = false;
            loop {
                let value = h.read_value().await;
                if value.get("id") == Some(&serde_json::json!(id)) {
                    if value.get("error").is_some() {
                        refused = true;
                    }
                    break;
                }
                if value["method"] == "turn/started" {
                    break;
                }
            }
            if !refused {
                break;
            }
            attempt += 1;
            assert!(attempt < 100, "turn {id} was never accepted");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // The announcement must arrive before the turn's own items: a client that
        // learns `spawn_agent` is unusable only after a call failed has already
        // given the model a tool it could not use.
        let mut announced: Option<serde_json::Value> = None;
        let mut saw_agent_item = false;
        loop {
            let value = h.read_value().await;
            match value["method"].as_str() {
                Some("thread/delegationStatus/updated") => {
                    assert!(
                        !saw_agent_item,
                        "delegation readiness must precede the turn's own items"
                    );
                    announced = Some(value["params"].clone());
                }
                Some("item/started") if value["params"]["item"]["type"] == "agentMessage" => {
                    saw_agent_item = true;
                }
                Some("turn/completed") => break,
                _ => {}
            }
            // A refusal is the previous turn's cleanup, not this test's subject.
            if value.get("error").is_some() {
                panic!("turn {id} was refused: {value}");
            }
        }
        let announced =
            announced.unwrap_or_else(|| panic!("turn {id} must announce delegation readiness"));
        assert_eq!(
            announced["ready"],
            serde_json::json!(true),
            "turn {id} must be admitted by the daemon, got {announced}"
        );
        assert!(
            announced["failure"].is_null(),
            "a ready turn carries no failure: {announced}"
        );
        announced_turns.push(
            announced["turn_id"]
                .as_str()
                .expect("the announcement names its own turn")
                .to_string(),
        );
    }
    assert!(
        !announced_turns.iter().any(|turn| turn.is_empty()),
        "each announcement must name a turn: {announced_turns:?}"
    );
    assert_ne!(
        announced_turns[0], announced_turns[1],
        "each turn gets its own turn id, so delegation is re-decided rather than reused"
    );
    h.shutdown().await;
}

/// A model that really calls `spawn_agent` once per turn, twice.
///
/// The first turn spawns with a marker only it sends; the second turn inspects
/// the id the first turn produced. Both are scripted as real `ProviderEvent`s so
/// the tools run through the same `Tool` path a model's call does -- nothing is
/// stubbed at the tool boundary.
struct DelegationProvider {
    /// How many tool uses this provider has *emitted*, not how many calls it got:
    /// every tool use costs two calls (emit, then read the result).
    emitted: std::sync::atomic::AtomicUsize,
    /// The child id produced by the first turn's tool result, once known.
    spawned: Arc<std::sync::Mutex<Option<String>>>,
    /// The second turn reports how the child was attributed.
    inspected: Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    /// Marker the first turn sends, so the second turn never repeats it.
    first_marker: String,
}

impl DelegationProvider {
    fn new(first_marker: &str) -> Self {
        Self {
            emitted: std::sync::atomic::AtomicUsize::new(0),
            spawned: Arc::new(std::sync::Mutex::new(None)),
            inspected: Arc::new(std::sync::Mutex::new(None)),
            first_marker: first_marker.to_string(),
        }
    }

    /// Reads the `task_id` out of a `spawn_agent` tool result already in history.
    fn spawned_child(req: &yi_agent_core::provider::ProviderRequest) -> Option<String> {
        req.messages.iter().rev().find_map(|message| {
            message.content.iter().rev().find_map(|block| {
                let yi_agent_core::ContentBlock::ToolResult {
                    content, is_error, ..
                } = block
                else {
                    return None;
                };
                if *is_error {
                    return None;
                }
                content.iter().find_map(|inner| {
                    let yi_agent_core::ContentBlock::Text(text) = inner else {
                        return None;
                    };
                    serde_json::from_str::<serde_json::Value>(text)
                        .ok()
                        .and_then(|value| value["task_id"].as_str().map(str::to_string))
                })
            })
        })
    }

    /// Reads the `inspect_agent` tool result already in history.
    fn inspected_child(
        req: &yi_agent_core::provider::ProviderRequest,
    ) -> Option<serde_json::Value> {
        req.messages.iter().rev().find_map(|message| {
            message.content.iter().rev().find_map(|block| {
                let yi_agent_core::ContentBlock::ToolResult { content, .. } = block else {
                    return None;
                };
                content.iter().find_map(|inner| {
                    let yi_agent_core::ContentBlock::Text(text) = inner else {
                        return None;
                    };
                    let value = serde_json::from_str::<serde_json::Value>(text).ok()?;
                    // Only a tool result that really carries the inspected id is
                    // this provider's inspect answer; the spawn result has one too,
                    // so the "state" field is what separates them.
                    value.get("state").is_some().then_some(value)
                })
            })
        })
    }
}

#[async_trait]
impl yi_agent_core::Provider for DelegationProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::{ProviderEvent as E, StopReason};
        // A title request is not a conversation turn.
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(futures::stream::iter(vec![
                E::TextDelta("t".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        // An inspect answer ends the second turn. Checked first: the spawn result
        // from the *first* turn is still in history, so testing it first would
        // make the second turn end before it ever inspected anything.
        if let Some(detail) = Self::inspected_child(&req) {
            *self.inspected.lock().unwrap_or_else(|p| p.into_inner()) = Some(detail);
            return Ok(futures::stream::iter(vec![
                E::TextDelta("inspected".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        // A spawn result that has not been recorded yet ends the first turn. Once
        // it *is* recorded the same history entry must not end a later turn.
        if self
            .spawned
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none()
            && let Some(child) = Self::spawned_child(&req)
        {
            *self.spawned.lock().unwrap_or_else(|p| p.into_inner()) = Some(child);
            return Ok(futures::stream::iter(vec![
                E::TextDelta("spawned".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        let n = self
            .emitted
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let events = if n == 0 {
            vec![
                E::ToolUseStart {
                    id: "spawn-a".into(),
                    name: "spawn_agent".into(),
                },
                E::ToolUseDelta {
                    id: "spawn-a".into(),
                    partial_json: serde_json::json!({
                        "task": format!("child for {}", self.first_marker),
                        "fork": false
                    })
                    .to_string(),
                },
                E::ToolUseEnd {
                    id: "spawn-a".into(),
                },
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ]
        } else {
            let child = self
                .spawned
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
                .expect("the first turn must have produced a child id");
            vec![
                E::ToolUseStart {
                    id: "inspect-a".into(),
                    name: "inspect_agent".into(),
                },
                E::ToolUseDelta {
                    id: "inspect-a".into(),
                    partial_json: serde_json::json!({ "task_id": child }).to_string(),
                },
                E::ToolUseEnd {
                    id: "inspect-a".into(),
                },
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ]
        };
        Ok(futures::stream::iter(events).boxed())
    }
}

/// Drives one turn to its completion, collecting the delegation announcement.
///
/// Retrying `turn/start` is how a test says "the previous turn is retired": the
/// server clears `active_turn_id` after broadcasting completion, so a refusal here
/// is that unrelated race, not this test's subject.
async fn run_delegation_turn(
    h: &mut Harness,
    tid: &str,
    request_id: u64,
    text: &str,
) -> serde_json::Value {
    let mut attempt = 0;
    loop {
        h.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{request_id},"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"{text}"}}]}}}}"#
        ))
        .await;
        let mut refused = false;
        loop {
            let value = h.read_value().await;
            if value.get("id") == Some(&serde_json::json!(request_id)) {
                if value.get("error").is_some() {
                    refused = true;
                }
                break;
            }
            if value["method"] == "turn/started" {
                break;
            }
        }
        if !refused {
            break;
        }
        attempt += 1;
        assert!(attempt < 100, "turn {request_id} was never accepted");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut announced = serde_json::Value::Null;
    let mut tool_errors: Vec<serde_json::Value> = Vec::new();
    loop {
        let value = h.read_value().await;
        match value["method"].as_str() {
            Some("thread/delegationStatus/updated") => announced = value["params"].clone(),
            Some("item/completed")
                if value["params"]["item"]["type"] == serde_json::json!("toolCall") =>
            {
                let item = &value["params"]["item"];
                if item["status"].as_str() == Some("error") {
                    tool_errors.push(item.clone());
                }
            }
            Some("turn/completed") => break,
            _ => {}
        }
    }
    assert!(
        tool_errors.is_empty(),
        "a prepared turn's delegation tools must not fail: {tool_errors:?}"
    );
    announced
}

/// Two turns of one conversation really delegate, and the second finds the first
/// turn's child still attributed to this conversation.
///
/// This is the acceptance test for the reported bug: a conversation that spawned
/// under turn 1 must be able to spawn and inspect again under turn 2, and the
/// normal end of turn 1 must not cancel the child it created.
// No per-turn gate exists: this drives a real `spawn_agent` over the socket.
#[tokio::test(flavor = "multi_thread")]
async fn session_delegation_lifecycle_app_server_two_turns_keep_background_child() {
    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let marker = format!("marker-{}", std::process::id());
    let provider = Arc::new(DelegationProvider::new(&marker));
    let spawned = Arc::clone(&provider.spawned);
    let inspected = Arc::clone(&provider.inspected);
    let factory_provider: Arc<dyn yi_agent_core::Provider> = provider;
    let mut h = Harness::with_config(
        cfg,
        move |session, cwd, mode, ctx| {
            build_test_agent_with_provider(Arc::clone(&factory_provider), session, cwd, mode, ctx)
        },
        PERMISSION_TIMEOUT,
    );
    let tid = start_thread(&mut h).await;

    let first = run_delegation_turn(&mut h, &tid, 41, &marker).await;
    assert_eq!(
        first["ready"],
        serde_json::json!(true),
        "turn 1 must be admitted by the daemon: {first}"
    );
    assert!(
        spawned.lock().unwrap_or_else(|p| p.into_inner()).is_some(),
        "the first turn's spawn_agent call must have produced a child"
    );

    let second = run_delegation_turn(&mut h, &tid, 42, "now inspect it").await;
    assert_eq!(
        second["ready"],
        serde_json::json!(true),
        "turn 2 must be admitted after turn 1 ended normally: {second}"
    );
    let detail = inspected
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .expect("the second turn must have inspected the first turn's child");
    assert!(
        detail["task_id"].as_str().is_some_and(|id| !id.is_empty()),
        "inspect must name the child: {detail}"
    );
    // A normal turn end closes *this turn*, not the child: the child is a
    // background task the conversation keeps, so it must still be inspectable.
    assert!(
        detail.get("state").is_some(),
        "a kept child must still report a state: {detail}"
    );

    h.shutdown().await;
}

/// 捕获每轮 provider 请求里的工具名,供下面的 MCP 热重载回归测试断言。
struct ToolListProvider {
    seen: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
}

#[async_trait]
impl yi_agent_core::Provider for ToolListProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        // 标题生成会在回合结束后并发打一次 provider;它不挂工具,若也记进
        // `seen`,`rounds.last()` 可能落到它身上而误判「工具表为空」。
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(Box::pin(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("t".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])));
        }
        self.seen
            .lock()
            .unwrap()
            .push(req.tools.iter().map(|t| t.name.clone()).collect());
        Ok(Box::pin(futures::stream::iter(vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("ok".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ])))
    }
}

/// **本轮 `mcp_reload` 用自身 manager 做完 reload 之后,下一轮必须能看到新工具。**
///
/// 这是真实 bug 的端到端现场:工具在轮内调 `McpManager::reload()`,把 `last_seen`
/// 指纹推进到最新;下一轮开跑前 driver 只看 `needs_reload`(磁盘变没变)就会返回
/// false,registry 永不重建,新工具在进程重启前都不出现。
///
/// 这里用真实的 `run_thread_driver` 与真实的 `McpManager`:第 1 轮前把新 server
/// 写进 `mcp.json` 并**预先 reload**(等价于工具在本轮内做过的事),然后断言第 2 轮
/// provider 收到的工具清单里出现了它。
#[tokio::test(flavor = "multi_thread")]
async fn a_server_reloaded_during_a_turn_reaches_the_registry_on_the_next_turn() {
    use std::collections::BTreeMap;

    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();
    let agent_dir = workdir.join(".yi-agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    // fs 从一开始就在配置里(探测命令会立刻失败,但 server 条目存在);
    // gh 是「本轮才加上的」那个。
    std::fs::write(
        agent_dir.join("mcp.json"),
        r#"{"mcpServers":{"fs":{"command":"true"}}}"#,
    )
    .unwrap();

    let manager = yi_agent_mcp::McpManager::load_and_probe(
        yi_agent_mcp::McpConfig::load(&workdir).unwrap().unwrap(),
        &workdir,
    )
    .await
    .unwrap();

    // registry 是装配时那份:此时快照与它一致。
    let mut registry = yi_agent_core::ToolRegistry::new();
    manager.refresh_registry(&mut registry);
    assert!(!manager.needs_registry_refresh(&registry), "starts in sync");

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(ToolListProvider {
        seen: Arc::clone(&seen),
    });
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let agent = yi_agent_core::Agent::new(
        Arc::clone(&provider),
        Arc::new(registry.clone()),
        config.clone(),
    );

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, client) = test_hub(server_w);
    let store = Arc::new(crate::thread_store::ThreadStore::new(dir.path()));
    let mcp = Some(Arc::clone(&manager));
    let mcp_workdir = workdir.clone();
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-mcp".into(),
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
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store: Arc::clone(&store),
            status: ThreadSession::new_status(),
            mcp: mcp.clone(),
            mcp_workdir: mcp_workdir.clone(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent,
            provider: Arc::clone(&provider),
            config: config.clone(),
        },
    }));

    // ---- 本轮:模型调用 mcp_reload → 写盘 + 探测(这里直接做等价动作) ----
    // gh 的清单先放进缓存,让 reload 走 `Fresh` 而不是失败的冷探测。
    let mut cache = yi_agent_mcp::test_support::cache_with(&workdir);
    cache.put(
        "gh",
        &yi_agent_mcp::ServerConfig {
            kind: yi_agent_mcp::ServerKind::Stdio,
            command: Some("true".into()),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            enabled: true,
        },
        vec![yi_agent_mcp::test_support::cached_tool(
            "create_issue",
            false,
        )],
        yi_agent_mcp::now_unix(),
    );
    cache.save(&workdir).unwrap();
    std::fs::write(
        agent_dir.join("mcp.json"),
        r#"{"mcpServers":{"fs":{"command":"true"},"gh":{"command":"true"}}}"#,
    )
    .unwrap();
    manager.reload(&workdir, yi_agent_mcp::now_unix()).await;
    assert!(
        !manager.needs_reload(&workdir, yi_agent_mcp::now_unix()),
        "precondition: the in-turn reload already advanced the on-disk fingerprint"
    );

    let send_turn = |n: u32| {
        let prompt_tx = prompt_tx.clone();
        async move {
            prompt_tx
                .send(TurnPrompt {
                    turn_id: format!("turn-{n}"),
                    prompt: "hi".into(),
                    activate: None,
                    attachments: Vec::new(),
                    image_blocks: Vec::new(),
                    image_refs: Vec::new(),
                    display_text: "hi".into(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                    started_at: None,
                    started_instant: None,

                    recovery: None,
                })
                .await
                .unwrap();
        }
    };
    send_turn(1).await;
    let _ = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("turn 1 must finish")
        .expect("driver must report the turn");
    send_turn(2).await;
    let _ = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("turn 2 must finish")
        .expect("driver must report the turn");

    let rounds = seen.lock().unwrap().clone();
    assert!(
        rounds.len() >= 2,
        "two turns must each reach the model: {rounds:?}"
    );
    assert!(
        rounds
            .last()
            .unwrap()
            .iter()
            .any(|n| n == "mcp__gh__create_issue"),
        "the server added during turn 1 must be visible to the model on turn 2; got {:?}",
        rounds.last()
    );

    drop(prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, handle).await;
}

#[tokio::test]
async fn persistence_barrier_refuses_closed_completion_and_retains_session() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut session = tick_test_session(dir.path(), "t", ThreadStatus::Running);
    session.active_turn_id = Some("active".into());
    let mut threads = HashMap::from([("t".into(), session)]);
    let (tx, mut rx) = mpsc::channel(1);
    drop(tx);
    let result = interrupt_and_wait_for_persist(&mut threads, &mut rx, "t").await;
    assert!(result.is_err());
    assert_eq!(threads["t"].active_turn_id.as_deref(), Some("active"));
}

#[tokio::test]
async fn persistence_barrier_timeout_retains_active_session() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut session = tick_test_session(dir.path(), "t", ThreadStatus::Running);
    session.active_turn_id = Some("active".into());
    let mut threads = HashMap::from([("t".into(), session)]);
    let (_tx, mut rx) = mpsc::channel(1);
    let result = interrupt_and_wait_for_persist(&mut threads, &mut rx, "t").await;
    assert!(result.is_err());
    assert_eq!(threads["t"].active_turn_id.as_deref(), Some("active"));
}

/// 带 `_within` 的版本必须把**超时**与**失败**分开上报。
///
/// 这条区分是 `lead_close_thread` 的整个策略基础:超时它记 warn 继续释放运行态,
/// 失败才把错误上报。若 `_within` 又把两者混成一个 `Err`(例如退回去用
/// `.map_err()` 把超时压成文案),组长关会话就会被一次卡住的落盘拖成硬错误。
///
/// 用极短超时 + 永不完成的屏障制造超时分支;关闭掉的 completion 流制造失败分支。
#[tokio::test]
async fn persist_wait_distinguishes_timeout_from_failure() {
    let dir = tempfile::TempDir::new().unwrap();

    // 超时:有一个在途轮次,但没人会发出完成事件。
    let mut session = tick_test_session(dir.path(), "t", ThreadStatus::Running);
    session.active_turn_id = Some("active".into());
    let mut threads = HashMap::from([("t".into(), session)]);
    let (_tx, mut rx) = mpsc::channel(1);
    let timed_out = interrupt_and_wait_for_persist_within(
        &mut threads,
        &mut rx,
        "t",
        std::time::Duration::from_millis(10),
    )
    .await;
    assert!(
        matches!(timed_out, PersistWait::TimedOut),
        "a barrier that never settles must report TimedOut, not Failed"
    );
    // 超时不碰会话:调用方仍能继续释放运行态。
    assert!(threads.contains_key("t"));

    // 失败:completion 流已关闭,永远等不到 Finished。
    let mut session = tick_test_session(dir.path(), "t2", ThreadStatus::Running);
    session.active_turn_id = Some("active".into());
    let mut threads = HashMap::from([("t2".into(), session)]);
    let (tx, mut rx) = mpsc::channel(1);
    drop(tx);
    let failed = interrupt_and_wait_for_persist_within(
        &mut threads,
        &mut rx,
        "t2",
        std::time::Duration::from_millis(10),
    )
    .await;
    assert!(
        matches!(failed, PersistWait::Failed(_)),
        "a closed completion stream must report Failed"
    );
}

#[tokio::test]
async fn dropping_a_writer_pause_resumes_the_original_session() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut session = tick_test_session(dir.path(), "t", ThreadStatus::Idle);
    let (tx, mut commands) = mpsc::channel(1);
    session.session_tx = tx;
    let driver = tokio::spawn(async move {
        let Some(crate::session::SessionCommand::PauseWriter { reply }) = commands.recv().await
        else {
            panic!("expected pause");
        };
        let (control, resume) = tokio::sync::oneshot::channel();
        reply.send(Ok(control)).unwrap();
        resume.await.unwrap()
    });
    let mut threads = HashMap::from([("t".into(), session)]);
    let (_tx, mut rx) = mpsc::channel(1);
    let pause = interrupt_and_wait_for_persist(&mut threads, &mut rx, "t")
        .await
        .unwrap();
    drop(pause);
    assert!(
        !driver.await.unwrap(),
        "early return must resume, not stop, the old writer"
    );
    assert!(threads.contains_key("t"));
}

/// **客户端收到 `turn/started` 时，`last_input_at` 必须已经在盘上。**
///
/// 这是「发完消息立刻重拉列表就能读到新顺序」的唯一保证：如果落盘点被挪到
/// 响应之后、或挪到 driver 里，客户端收到 `turn/started` 再拉列表就会读到旧值，
/// 侧栏于是要等下一轮才跳。把落盘从 `prepare_turn_core` 移到别处即红。
#[tokio::test(flavor = "multi_thread")]
async fn turn_started_arrives_after_last_input_at_is_persisted() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 800, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hello" }] },
        })
        .to_string(),
    )
    .await;

    // 精确卡在 `turn/started` 到达的那一刻读磁盘——后面发生的任何写入都不算数。
    let started = read_notification(&mut h, "turn/started").await;
    assert_eq!(started["params"]["thread_id"].as_str(), Some(tid.as_str()));

    let meta = read_meta(dir.path(), &tid);
    assert!(
        meta["last_input_at"].as_i64().unwrap_or(0) > 0,
        "last_input_at must already be on disk when turn/started arrives: {meta}"
    );

    h.shutdown().await;
}

/// **回合结束的 `touch` 不得再推动排序键。**
///
/// 这是「钉住回合结束不再重排」的反向判据：排序键只在输入时刻写一次，
/// 否则窗口长时间的会话仍会在跑完时跳回最前，正是要修的旧行为。
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_turn_does_not_bump_last_input_at() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 810, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hello" }] },
        })
        .to_string(),
    )
    .await;
    let _ = read_notification(&mut h, "turn/started").await;
    let at_input = read_meta(dir.path(), &tid)["last_input_at"]
        .as_i64()
        .expect("stamped at turn start");

    // 同一轮继续读到 `turn/completed`，再轮询等落盘彻底完成——不能另起一轮
    // （那会撞 `TurnInProgress`，且新的一轮本该再写一次排序键），也不用固定 sleep。
    h.read_until_turn_completed().await;
    let deadline = std::time::Instant::now() + EVENT_WAIT;
    let after = loop {
        let meta = read_meta(dir.path(), &tid);
        if meta["last_completed_at"].as_i64().unwrap_or(0) > 0 {
            break meta;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the turn must finish persisting last_completed_at within EVENT_WAIT: {meta}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert_eq!(
        after["last_input_at"].as_i64(),
        Some(at_input),
        "finishing a turn must not move the ordering key: {after}"
    );

    h.shutdown().await;
}

/// 中途追加也是「用户输入」，同样要把会话顶到最前。
///
/// `turn/interject` 不开新轮、不发 `turn/started` 也不重推 `running`，前端只靠 `send` 成功分支重拉；
/// 它——只有服务端这个写入点能让它参与排序。删掉本次落盘即红。
/// 落盘成功后还必须广播 `thread/listChanged`，他端与后台槽位才能立刻感知排序变化。
#[tokio::test(flavor = "multi_thread")]
async fn interjecting_records_last_input_at() {
    let dir = tempfile::TempDir::new().unwrap();
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // `gated_lead_factory` 只做一件事：把 provider 包进
    // `build_test_agent_with_provider`。名字带 lead 但逻辑与组长无关，直接复用，
    // 不另写一个同形闭包。
    let mut h = Harness::with_config(
        cfg,
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
    );
    let tid = start_thread(&mut h).await;

    // 起一轮并等它进到 provider 调用（即 `active_turn_id` 已占、turn 在跑）。
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 820, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "first" }] },
        })
        .to_string(),
    )
    .await;
    let _ = read_notification(&mut h, "turn/started").await;
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the turn must reach the provider");

    let before = read_meta(dir.path(), &tid)["last_input_at"]
        .as_i64()
        .expect("stamped by turn/start");
    // 让时间戳确实能前进：毫秒精度下同一次 tick 内两次写入可能相等。
    tokio::time::sleep(Duration::from_millis(5)).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 821, "method": "turn/interject",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "mid" }] },
        })
        .to_string(),
    )
    .await;
    let mut list_changed = false;
    let accepted = loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/listChanged") {
            list_changed = true;
            continue;
        }
        if v.get("id") == Some(&serde_json::json!(821)) {
            break v;
        }
    };
    assert!(
        accepted.get("error").is_none(),
        "the interjection must be accepted: {accepted}"
    );
    assert!(
        list_changed,
        "a successful interjection must broadcast thread/listChanged so every slot re-sorts"
    );

    let after = read_meta(dir.path(), &tid)["last_input_at"]
        .as_i64()
        .expect("still stamped");
    assert!(
        after > before,
        "an interjection is user input and must advance the ordering key: {after} <= {before}"
    );

    provider.release.notify_waiters();
    h.shutdown().await;
}

/// Regression: with `live_preview` on, the driver's preview hook must be a pure
/// observer — it must never swallow `AgentEvent::ToolCall` for `write`/`edit`, nor
/// any successful `AgentEvent::ToolResult`.
///
/// Before the fix, the preview match arms consumed both: `write`/`edit` never
/// emitted `item/started`, and every successful tool result (non-bash included)
/// never reached the translator, so `finish_turn` later swept those cards into
/// `failed` with no result.
///
/// The preview snapshot root is `instance_home_dir()`, which the driver hard-codes,
/// so this test pre-cleans and post-cleans that one thread's snapshot directory to
/// stay repeatable without touching unrelated state.
#[tokio::test(flavor = "multi_thread")]
async fn driver_preserves_tool_events_and_records_preview_when_live_preview_enabled() {
    use yi_agent_core::provider::{ProviderEvent, StopReason};

    /// Step 0 asks for three tools in one batch; step 1 ends the turn.
    ///
    /// Note: `StopReason` has no `ToolUse` variant — the loop continues whenever the
    /// assistant message carries tool uses, so `EndTurn` is the correct stop here.
    struct PreviewToolTestProvider {
        step: AtomicUsize,
    }

    #[async_trait]
    impl yi_agent_core::Provider for PreviewToolTestProvider {
        async fn call_stream(
            &self,
            _req: yi_agent_core::provider::ProviderRequest,
        ) -> Result<
            futures::stream::BoxStream<'static, ProviderEvent>,
            yi_agent_core::provider::ProviderError,
        > {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let events = match n {
                0 => vec![
                    ProviderEvent::ToolUseStart {
                        id: "call-read-1".into(),
                        name: "read".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "call-read-1".into(),
                        partial_json: serde_json::json!({ "path": "notes.txt" }).to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "call-read-1".into(),
                    },
                    ProviderEvent::ToolUseStart {
                        id: "call-write-ok".into(),
                        name: "write".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "call-write-ok".into(),
                        partial_json: serde_json::json!({
                            "path": "hello.txt",
                            "content": "after"
                        })
                        .to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "call-write-ok".into(),
                    },
                    ProviderEvent::ToolUseStart {
                        id: "call-write-err".into(),
                        name: "write".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "call-write-err".into(),
                        partial_json: serde_json::json!({
                            "path": "denied.txt",
                            "content": "nope"
                        })
                        .to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "call-write-err".into(),
                    },
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                _ => vec![
                    ProviderEvent::TextDelta("all done".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
            };
            Ok(futures::stream::iter(events).boxed())
        }
    }

    /// A non-edit tool: the bug swallowed its successful `ToolResult`, leaving the
    /// card open for `finish_turn` to mark `failed`.
    struct FakeReadTool;

    #[async_trait]
    impl yi_agent_core::Tool for FakeReadTool {
        fn name(&self) -> &str {
            "read"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn description(&self) -> &str {
            "fake read"
        }
        async fn call(&self, _args: serde_json::Value) -> yi_agent_core::ToolResult {
            yi_agent_core::ToolResult::text("file contents")
        }
    }

    /// An edit tool that writes into the same workspace the preview recorder reads,
    /// and fails for one path so both the success and failure paths are covered.
    struct FakeWriteTool {
        workspace: std::path::PathBuf,
    }

    #[async_trait]
    impl yi_agent_core::Tool for FakeWriteTool {
        fn name(&self) -> &str {
            "write"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn description(&self) -> &str {
            "fake write"
        }
        async fn call(&self, args: serde_json::Value) -> yi_agent_core::ToolResult {
            let path = args["path"].as_str().unwrap_or_default();
            if path == "denied.txt" {
                return yi_agent_core::ToolResult::error("permission denied");
            }
            let content = args["content"].as_str().unwrap_or_default();
            std::fs::write(self.workspace.join(path), content).unwrap();
            yi_agent_core::ToolResult::text(format!("wrote {path}"))
        }
    }

    let workspace = tempfile::TempDir::new().unwrap();
    std::fs::write(workspace.path().join("hello.txt"), "before").unwrap();

    let thread_id = "thread-preview-non-consuming".to_string();
    // The driver records snapshots under `instance_home_dir()`; clear this thread's
    // slice first so a previous run's manifest cannot influence this one.
    let snapshot_dir = crate::server::instance_home_dir()
        .join("preview-snapshots")
        .join(&thread_id);
    let _ = std::fs::remove_dir_all(&snapshot_dir);

    // One store, rooted at the workspace: the preview recorder resolves paths
    // against `store.workdir()`, which must be the directory the fake tools write.
    let store = Arc::new(
        crate::thread_store::ThreadStore::new(workspace.path())
            .with_preview_gate(crate::feature_gates::constant(true)),
    );
    let now = crate::thread_store::now_millis();
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: thread_id.clone(),
            cwd: workspace.path().to_string_lossy().to_string(),
            model: crate::test_support::TEST_MODEL.to_string(),
            created_at: now,
            updated_at: now,
            // A non-`None` title makes `store.touch()` return `false`, so the driver
            // does not spawn title generation (an extra provider call that would
            // shift the scripted step counter).
            title: Some("preview".to_string()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            role: None,
            tag: None,
            extra_roots: Vec::new(),
        })
        .expect("thread meta must persist");

    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(Arc::new(FakeReadTool));
    registry.register(Arc::new(FakeWriteTool {
        workspace: workspace.path().to_path_buf(),
    }));
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(PreviewToolTestProvider {
        step: AtomicUsize::new(0),
    });
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let agent = yi_agent_core::Agent::new(provider.clone(), Arc::new(registry), config.clone());

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: thread_id.clone(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: None,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store: store.clone(),
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: workspace.path().to_path_buf(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent,
            provider,
            config,
        },
    }));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "run tools".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "run tools".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    let mut client_r = BufReader::new(client_r);
    let mut started_calls: Vec<String> = Vec::new();
    let mut completed_calls: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut preview_snapshots = 0usize;
    let mut turn_status = None;

    for _ in 0..64 {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for notification")
            .unwrap();
        if n == 0 {
            break;
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        match v["method"].as_str() {
            Some("item/started") if v["params"]["item"]["type"] == "toolCall" => {
                // Only execution-start frames (`AgentEvent::ToolCall`, which carries
                // `generating_tokens: None`) count here. Streaming WIP frames
                // (`ToolCallStart` / `ToolCallInputDelta`, `generating_tokens: Some(_)`)
                // fire before `AgentEvent::ToolCall`; accepting them would let this
                // assertion pass even if `live_preview` swallowed `AgentEvent::ToolCall`.
                let item = &v["params"]["item"];
                if item.get("generating_tokens").is_none() {
                    started_calls.push(item["call_id"].as_str().unwrap().to_string());
                }
            }
            Some("item/completed") if v["params"]["item"]["type"] == "toolCall" => {
                let item = &v["params"]["item"];
                completed_calls.insert(
                    item["call_id"].as_str().unwrap().to_string(),
                    (
                        item["status"].as_str().unwrap().to_string(),
                        item["result"].as_str().map(str::to_string),
                    ),
                );
            }
            Some("preview/snapshotAdded") => {
                preview_snapshots += 1;
            }
            Some("turn/completed") => {
                turn_status = v["params"]["status"].as_str().map(str::to_string);
                break;
            }
            _ => {}
        }
    }

    // `turn/completed` is broadcast before persistence; `Finished` is sent only
    // after `append_turn` returns, so draining it makes the page read safe.
    let ev = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("timed out waiting for TurnEvent::Finished")
        .unwrap();
    // `TurnEvent` deliberately has no `Debug` (it carries no payload here, but the
    // enum is `pub(crate)` and unprinted), so assert without formatting it.
    assert!(
        matches!(ev, TurnEvent::Finished { .. }),
        "the first driver event after the turn must be TurnEvent::Finished"
    );
    drop(prompt_tx);
    let _ = handle.await;

    assert_eq!(
        turn_status.as_deref(),
        Some("completed"),
        "the turn itself must complete normally"
    );
    // `started_calls` only collects execution-start frames (`generating_tokens: None`,
    // i.e. `AgentEvent::ToolCall`), so it must be exactly one frame per call in batch
    // order: `live_preview` must never swallow `AgentEvent::ToolCall` for write/edit.
    assert_eq!(
        started_calls,
        vec!["call-read-1", "call-write-ok", "call-write-err"],
        "live_preview must not swallow ToolCall for write/edit, and must preserve batch order"
    );
    assert_eq!(
        completed_calls.len(),
        3,
        "every tool must close exactly once: {completed_calls:?}"
    );

    let read = completed_calls
        .get("call-read-1")
        .expect("the non-edit tool must receive a completed card");
    assert_eq!(read.0, "completed", "read must close as completed");
    assert!(
        read.1
            .as_deref()
            .is_some_and(|r| r.contains("file contents")),
        "live_preview must not swallow a successful non-edit ToolResult: {read:?}"
    );

    let wrote = completed_calls
        .get("call-write-ok")
        .expect("the successful write must receive a completed card");
    assert_eq!(
        wrote.0, "completed",
        "successful write must close as completed"
    );
    assert!(
        wrote
            .1
            .as_deref()
            .is_some_and(|r| r.contains("wrote hello.txt")),
        "live_preview must preserve the successful write ToolResult: {wrote:?}"
    );

    let denied = completed_calls
        .get("call-write-err")
        .expect("the failing write must receive a failed card");
    assert_eq!(denied.0, "failed", "failed write must close as failed");
    assert!(
        denied
            .1
            .as_deref()
            .is_some_and(|r| r.contains("permission denied")),
        "a failed write must still surface its real error result: {denied:?}"
    );

    assert_eq!(
        preview_snapshots, 1,
        "only the successful write should record a preview snapshot"
    );

    // Persistence: exactly the three real calls, with no phantom trailing `failed`
    // entries that `finish_turn` used to append for tools left open.
    let page = store
        .read_items_page(&thread_id, &crate::thread_store::ReadItemsQuery::default())
        .expect("page read must succeed")
        .expect("thread must exist");
    let persisted_tools: Vec<_> = page
        .items
        .iter()
        .filter_map(|item| match item {
            crate::protocol::Item::ToolCall {
                call_id,
                status,
                result,
                ..
            } => Some((call_id.as_str(), status.clone(), result.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        persisted_tools.len(),
        3,
        "the turn must persist exactly the three real tool calls, got {persisted_tools:?}"
    );
    assert!(
        persisted_tools.iter().any(|(id, st, res)| {
            *id == "call-read-1"
                && *st == crate::protocol::ToolStatus::Completed
                && res.as_deref().is_some_and(|r| r.contains("file contents"))
        }),
        "persisted read call must be completed with its result: {persisted_tools:?}"
    );
    assert!(
        persisted_tools.iter().any(|(id, st, res)| {
            *id == "call-write-ok"
                && *st == crate::protocol::ToolStatus::Completed
                && res
                    .as_deref()
                    .is_some_and(|r| r.contains("wrote hello.txt"))
        }),
        "persisted successful write must be completed with its result: {persisted_tools:?}"
    );
    assert!(
        persisted_tools.iter().any(|(id, st, res)| {
            *id == "call-write-err"
                && *st == crate::protocol::ToolStatus::Failed
                && res
                    .as_deref()
                    .is_some_and(|r| r.contains("permission denied"))
        }),
        "persisted failed write must be failed with its error result: {persisted_tools:?}"
    );

    let _ = std::fs::remove_dir_all(&snapshot_dir);
}

/// Regression: a `bash` call that mutates the workspace must be recorded as one
/// preview step covering exactly the user-visible files it touched.
///
/// The two hard cases this pins down:
///
/// * the `ToolResult` arm used to `return` as soon as the id was not in the
///   write/edit map, so a `bash` result never reached any recording branch;
/// * the snapshot has to be diff-based: `node_modules/` noise must not enter the
///   step, a read-only command must record nothing, and a failed command must
///   record nothing while still dropping its pending before-scan.
///
/// The preview snapshot root is `instance_home_dir()`, so this test pre-cleans and
/// post-cleans that one thread's snapshot directory.
#[tokio::test(flavor = "multi_thread")]
async fn driver_records_preview_snapshot_for_bash_file_changes() {
    use yi_agent_core::provider::{ProviderEvent, StopReason};

    /// One `bash` call per step, then a text step that ends the turn.
    ///
    /// The calls must be sequential. `yi_agent_core` races every call in one ACT
    /// batch concurrently, so a shared workspace plus three parallel commands would
    /// interleave their before/after scans and make "which command changed what"
    /// unanswerable — a step's diff would pick up a sibling's writes.
    struct BashPreviewTestProvider {
        step: AtomicUsize,
    }

    #[async_trait]
    impl yi_agent_core::Provider for BashPreviewTestProvider {
        async fn call_stream(
            &self,
            _req: yi_agent_core::provider::ProviderRequest,
        ) -> Result<
            futures::stream::BoxStream<'static, ProviderEvent>,
            yi_agent_core::provider::ProviderError,
        > {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let (id, command) = match n {
                0 => ("call-bash-readonly", "readonly"),
                1 => ("call-bash-mutate", "mutate"),
                2 => ("call-bash-fail", "fail"),
                _ => {
                    return Ok(futures::stream::iter(vec![
                        ProviderEvent::TextDelta("all done".into()),
                        ProviderEvent::Stop {
                            reason: StopReason::EndTurn,
                        },
                    ])
                    .boxed());
                }
            };
            let events = vec![
                ProviderEvent::ToolUseStart {
                    id: id.into(),
                    name: "bash".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: id.into(),
                    partial_json: serde_json::json!({ "command": command }).to_string(),
                },
                ProviderEvent::ToolUseEnd { id: id.into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ];
            Ok(futures::stream::iter(events).boxed())
        }
    }

    /// A fake shell. The three `command` values are the whole script: a read-only
    /// run, a run that mutates two real files plus one ignored path, and a run that
    /// writes a file and then reports failure.
    struct FakeBashTool {
        workspace: std::path::PathBuf,
        /// The same store the driver records into (the store caches by thread id).
        /// `fail` polls it to sequence itself after `mutate`'s step rather than
        /// after a wall-clock guess.
        preview: Arc<crate::preview_snapshot::PreviewSnapshotStore>,
    }

    #[async_trait]
    impl yi_agent_core::Tool for FakeBashTool {
        fn name(&self) -> &str {
            "bash"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn description(&self) -> &str {
            "fake bash"
        }
        async fn call(&self, args: serde_json::Value) -> yi_agent_core::ToolResult {
            match args["command"].as_str().unwrap_or_default() {
                "readonly" => yi_agent_core::ToolResult::text("ok"),
                "mutate" => {
                    // The observer scans the workspace on `ToolCall`, from a
                    // `spawn_blocking` task the driver runs; the tool executes in
                    // parallel on the agent side with no handshake. A real bash
                    // call pays subprocess start-up first, so this fake yields the
                    // same window before touching the disk.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    std::fs::write(self.workspace.join("existing.js"), "v1").unwrap();
                    std::fs::write(self.workspace.join("created.js"), "new").unwrap();
                    std::fs::create_dir_all(self.workspace.join("node_modules")).unwrap();
                    std::fs::write(self.workspace.join("node_modules/ignored.js"), "noise")
                        .unwrap();
                    yi_agent_core::ToolResult::text("mutated")
                }
                "fail" => {
                    // A finished turn does not wait for the driver: the agent pushes
                    // its events and immediately starts the next step, so this write
                    // would otherwise land inside `mutate`'s after-scan. Poll for
                    // `mutate`'s recorded step instead of guessing a delay; the
                    // deadline only bounds a regression, it is never hit when the
                    // wiring works.
                    for _ in 0..200 {
                        let recorded = self
                            .preview
                            .timeline()
                            .is_ok_and(|timeline| !timeline.steps.is_empty());
                        if recorded {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    std::fs::write(self.workspace.join("should_not_record.js"), "nope").unwrap();
                    yi_agent_core::ToolResult::error("exit 1")
                }
                other => panic!("unexpected bash command {other:?}"),
            }
        }
    }

    let workspace = tempfile::TempDir::new().unwrap();
    std::fs::write(workspace.path().join("existing.js"), "v0").unwrap();

    let thread_id = "thread-preview-bash-capture".to_string();
    // The driver records snapshots under `instance_home_dir()`; clear this thread's
    // slice first so a previous run's manifest cannot influence this one.
    let preview_root = crate::server::instance_home_dir();
    let snapshot_dir = preview_root.join("preview-snapshots").join(&thread_id);
    let _ = std::fs::remove_dir_all(&snapshot_dir);

    let store = Arc::new(
        crate::thread_store::ThreadStore::new(workspace.path())
            .with_preview_gate(crate::feature_gates::constant(true)),
    );
    let now = crate::thread_store::now_millis();
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: thread_id.clone(),
            cwd: workspace.path().to_string_lossy().to_string(),
            model: crate::test_support::TEST_MODEL.to_string(),
            created_at: now,
            updated_at: now,
            // A non-`None` title makes `store.touch()` return `false`, so the driver
            // does not spawn title generation (an extra provider call that would
            // shift the scripted step counter).
            title: Some("preview".to_string()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            role: None,
            tag: None,
            extra_roots: Vec::new(),
        })
        .expect("thread meta must persist");

    let mut registry = yi_agent_core::ToolRegistry::new();
    // Cache the store now so the fake shell and the assertions share one instance.
    let preview = store.preview_store(&thread_id, &preview_root);
    registry.register(Arc::new(FakeBashTool {
        workspace: workspace.path().to_path_buf(),
        preview: Arc::clone(&preview),
    }));
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(BashPreviewTestProvider {
        step: AtomicUsize::new(0),
    });
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let agent = yi_agent_core::Agent::new(provider.clone(), Arc::new(registry), config.clone());

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: thread_id.clone(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: None,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store: store.clone(),
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: workspace.path().to_path_buf(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent,
            provider,
            config,
        },
    }));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "run bash".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "run bash".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    let mut client_r = BufReader::new(client_r);
    let mut started_calls: Vec<String> = Vec::new();
    let mut completed_calls: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut preview_snapshot_files: Vec<Vec<String>> = Vec::new();
    let mut turn_status = None;

    for _ in 0..64 {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for notification")
            .unwrap();
        if n == 0 {
            break;
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        match v["method"].as_str() {
            Some("item/started") if v["params"]["item"]["type"] == "toolCall" => {
                // Only execution-start frames (`AgentEvent::ToolCall`, `generating_tokens: None`)
                // count as a bash tool start; streaming WIP frames (`generating_tokens: Some(_)`)
                // fire before `AgentEvent::ToolCall` and must not satisfy this assertion.
                let item = &v["params"]["item"];
                if item.get("generating_tokens").is_none() {
                    started_calls.push(item["call_id"].as_str().unwrap().to_string());
                }
            }
            Some("item/completed") if v["params"]["item"]["type"] == "toolCall" => {
                let item = &v["params"]["item"];
                completed_calls.insert(
                    item["call_id"].as_str().unwrap().to_string(),
                    (
                        item["status"].as_str().unwrap().to_string(),
                        item["result"].as_str().map(str::to_string),
                    ),
                );
            }
            Some("preview/snapshotAdded") => {
                let files = v["params"]["step"]["files"]
                    .as_array()
                    .expect("a snapshot step must carry a files array")
                    .iter()
                    .map(|f| f.as_str().expect("file path must be a string").to_string())
                    .collect();
                preview_snapshot_files.push(files);
            }
            Some("turn/completed") => {
                turn_status = v["params"]["status"].as_str().map(str::to_string);
                break;
            }
            _ => {}
        }
    }

    // `turn/completed` is broadcast before persistence; `Finished` is sent only
    // after `append_turn` returns, so draining it makes the store read safe.
    let ev = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("timed out waiting for TurnEvent::Finished")
        .unwrap();
    assert!(
        matches!(ev, TurnEvent::Finished { .. }),
        "the first driver event after the turn must be TurnEvent::Finished"
    );
    drop(prompt_tx);
    let _ = handle.await;

    assert_eq!(
        turn_status.as_deref(),
        Some("completed"),
        "the turn itself must complete normally"
    );

    // Every `bash` call still surfaces as a normal tool card: observing must never
    // swallow the event that produces it. `started_calls` only collects execution-start
    // frames (`AgentEvent::ToolCall`, `generating_tokens: None`) — not the streaming WIP
    // frames — so it must be exactly one frame per call in batch order.
    assert_eq!(
        started_calls,
        vec!["call-bash-readonly", "call-bash-mutate", "call-bash-fail"],
        "live_preview must not swallow bash ToolCall events, and must preserve batch order"
    );
    assert_eq!(
        completed_calls.len(),
        3,
        "every bash call must close exactly once: {completed_calls:?}"
    );
    for id in ["call-bash-readonly", "call-bash-mutate"] {
        let card = completed_calls.get(id).expect("successful bash must close");
        assert_eq!(
            card.0, "completed",
            "{id} must close as completed: {card:?}"
        );
    }
    let failed = completed_calls
        .get("call-bash-fail")
        .expect("the failing bash must receive a failed card");
    assert_eq!(failed.0, "failed", "a failing bash must close as failed");
    assert!(
        failed.1.as_deref().is_some_and(|r| r.contains("exit 1")),
        "a failing bash must still surface its real error result: {failed:?}"
    );

    // Exactly one step, from `mutate`: read-only changed nothing, `fail` errored.
    assert_eq!(
        preview_snapshot_files,
        vec![vec!["created.js".to_string(), "existing.js".to_string()]],
        "only the successful mutation may record a step, with sorted user files and no \
         node_modules noise"
    );

    // A later LIVE edit, then rewind: the step must restore what `mutate` left.
    std::fs::write(workspace.path().join("existing.js"), "v2").unwrap();
    preview.checkout(Some(1)).expect("checkout must succeed");
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("existing.js")).unwrap(),
        "v1",
        "checkout(1) must restore the post-bash content"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("created.js")).unwrap(),
        "new",
        "checkout(1) must restore the file bash created"
    );

    // Baseline semantics, with the files themselves as evidence.
    assert_eq!(
        std::fs::read_to_string(snapshot_dir.join("baseline/existing.js")).unwrap(),
        "v0",
        "the baseline must be the pre-bash content, recovered from the before-scan hint"
    );
    assert!(
        !snapshot_dir.join("baseline/created.js").exists(),
        "a file created by bash did not exist before it, so its baseline is absent"
    );

    let _ = std::fs::remove_dir_all(&snapshot_dir);
}

/// Regression (spec §3.9): a `write` whose `path` is the **absolute** workspace
/// path must still produce a workspace-relative `summary`.
///
/// Tool inputs commonly carry absolute paths. Recording the raw argument gave
/// `更新 /abs/path/src/a.txt`, which is both unreadable in the timeline and
/// inconsistent with the bash path (`record_bash_step` always relativizes via
/// the after-scan). The recorder normalizes through `display_rel_path`.
#[tokio::test(flavor = "multi_thread")]
async fn preview_write_summary_uses_the_workspace_relative_path() {
    use yi_agent_core::provider::{ProviderEvent, StopReason};

    /// Step 0 writes one file by its absolute path; step 1 ends the turn.
    struct AbsolutePathWriteProvider {
        step: AtomicUsize,
        target: std::path::PathBuf,
    }

    #[async_trait]
    impl yi_agent_core::Provider for AbsolutePathWriteProvider {
        async fn call_stream(
            &self,
            _req: yi_agent_core::provider::ProviderRequest,
        ) -> Result<
            futures::stream::BoxStream<'static, ProviderEvent>,
            yi_agent_core::provider::ProviderError,
        > {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let events = match n {
                0 => vec![
                    ProviderEvent::ToolUseStart {
                        id: "call-write-abs".into(),
                        name: "write".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "call-write-abs".into(),
                        partial_json: serde_json::json!({
                            "path": self.target.to_string_lossy(),
                            "content": "hello"
                        })
                        .to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "call-write-abs".into(),
                    },
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                _ => vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
            };
            Ok(futures::stream::iter(events).boxed())
        }
    }

    /// Writes the file it is told to; accepts both relative and absolute paths.
    struct AbsoluteWriteTool {
        workspace: std::path::PathBuf,
    }

    #[async_trait]
    impl yi_agent_core::Tool for AbsoluteWriteTool {
        fn name(&self) -> &str {
            "write"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn description(&self) -> &str {
            "fake absolute write"
        }
        async fn call(&self, args: serde_json::Value) -> yi_agent_core::ToolResult {
            let path = std::path::PathBuf::from(args["path"].as_str().unwrap_or_default());
            let target = if path.is_absolute() {
                path
            } else {
                self.workspace.join(path)
            };
            std::fs::create_dir_all(target.parent().expect("parent")).unwrap();
            std::fs::write(&target, args["content"].as_str().unwrap_or_default()).unwrap();
            yi_agent_core::ToolResult::text("wrote")
        }
    }

    let workspace = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(workspace.path().join("src")).unwrap();
    let absolute_target = workspace.path().join("src/a.txt");

    let thread_id = "thread-preview-relative-summary".to_string();
    // The driver records snapshots under `instance_home_dir()`; clear this
    // thread's slice so a previous run's manifest cannot influence this one.
    let snapshot_dir = crate::server::instance_home_dir()
        .join("preview-snapshots")
        .join(&thread_id);
    let _ = std::fs::remove_dir_all(&snapshot_dir);

    let store = Arc::new(
        crate::thread_store::ThreadStore::new(workspace.path())
            .with_preview_gate(crate::feature_gates::constant(true)),
    );
    let now = crate::thread_store::now_millis();
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: thread_id.clone(),
            cwd: workspace.path().to_string_lossy().to_string(),
            model: crate::test_support::TEST_MODEL.to_string(),
            created_at: now,
            updated_at: now,
            // A non-`None` title suppresses title generation (an extra provider
            // call that would shift the scripted step counter).
            title: Some("preview".to_string()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            role: None,
            tag: None,
            extra_roots: Vec::new(),
        })
        .expect("thread meta must persist");

    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(Arc::new(AbsoluteWriteTool {
        workspace: workspace.path().to_path_buf(),
    }));
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(AbsolutePathWriteProvider {
        step: AtomicUsize::new(0),
        target: absolute_target.clone(),
    });
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let agent = yi_agent_core::Agent::new(provider.clone(), Arc::new(registry), config.clone());

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: thread_id.clone(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::new(AtomicUsize::new(0)),
            session_rx,
            turn_tx,
            decision_tx: None,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store: store.clone(),
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: workspace.path().to_path_buf(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent,
            provider,
            config,
        },
    }));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "write a file".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "write a file".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    let mut client_r = BufReader::new(client_r);
    let mut summaries: Vec<String> = Vec::new();
    let mut turn_status = None;

    for _ in 0..64 {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for notification")
            .unwrap();
        if n == 0 {
            break;
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        match v["method"].as_str() {
            Some("preview/snapshotAdded") => {
                summaries.push(
                    v["params"]["step"]["summary"]
                        .as_str()
                        .expect("a snapshot step must carry a summary")
                        .to_string(),
                );
            }
            Some("turn/completed") => {
                turn_status = v["params"]["status"].as_str().map(str::to_string);
                break;
            }
            _ => {}
        }
    }

    // `turn/completed` is broadcast before persistence; draining `Finished`
    // makes any later store read safe.
    let ev = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("timed out waiting for TurnEvent::Finished")
        .unwrap();
    assert!(
        matches!(ev, TurnEvent::Finished { .. }),
        "the driver must finish the turn after the scripted write"
    );
    drop(prompt_tx);
    let _ = handle.await;

    assert_eq!(
        turn_status.as_deref(),
        Some("completed"),
        "the turn itself must complete normally"
    );
    assert_eq!(
        summaries,
        vec!["更新 src/a.txt".to_string()],
        "an absolute workspace path must be shown workspace-relative, not raw"
    );

    let _ = std::fs::remove_dir_all(&snapshot_dir);
}

/// `turn/start` 携带行内链接：模型收到的是按位置重写后的 Markdown 链接；
/// 回显与落盘的 `userMessage` item 保留用户原话与 `links` 区间。
#[tokio::test(flavor = "multi_thread")]
async fn turn_start_with_inline_links_rewrites_for_model_and_keeps_links() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();

    let prompts: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let prompts_factory = Arc::clone(&prompts);
    let build = move |session: Option<yi_agent_core::Session>,
                      cwd: &std::path::Path,
                      mode: crate::thread_store::ThreadMode,
                      ctx: &crate::server::SessionAssembleContext| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(CapturingProvider {
            prompts: Arc::clone(&prompts_factory),
        });
        build_test_agent_with_provider(provider, session, cwd, mode, ctx)
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let display = "看 @接口文档";
    let start = display.find("@接口文档").unwrap();
    let end = start + "@接口文档".len();
    let url = "https://example.com/api";
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 31, "method": "turn/start",
            "params": {
                "threadId": tid,
                "input": [{
                    "type": "text",
                    "text": display,
                    "links": [{ "start": start, "end": end, "url": url }],
                }],
            },
        })
        .to_string(),
    )
    .await;

    let mut started_item: Option<serde_json::Value> = None;
    let mut completed_item: Option<serde_json::Value> = None;
    for _ in 0..200 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/started") if v["params"]["item"]["type"] == "userMessage" => {
                started_item = Some(v["params"]["item"].clone());
            }
            Some("item/completed") if v["params"]["item"]["type"] == "userMessage" => {
                completed_item = Some(v["params"]["item"].clone());
            }
            Some("turn/completed") => break,
            _ => {}
        }
    }

    // 送给模型的必须已是 Markdown 链接。
    let seen = prompts.lock().unwrap().clone();
    let sent = seen.last().expect("provider must be called");
    assert!(
        sent.contains("[@接口文档](https://example.com/api)"),
        "model prompt must carry the rewritten markdown link: {sent:?}"
    );

    // 回显 item：text 是原话，links 原样保留。
    for (kind, item) in [("started", &started_item), ("completed", &completed_item)] {
        let item = item
            .as_ref()
            .unwrap_or_else(|| panic!("the userMessage item must be {kind} and completed"));
        assert_eq!(item["text"], display, "{kind}: {item}");
        assert_eq!(item["links"][0]["start"], start, "{kind}: {item}");
        assert_eq!(item["links"][0]["end"], end, "{kind}: {item}");
        assert_eq!(item["links"][0]["url"], url, "{kind}: {item}");
    }

    // 落盘 item 同样保留原话与 links。
    let observing_store = crate::thread_store::ThreadStore::new(dir.path());
    let mut persisted_user: Option<serde_json::Value> = None;
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        if let Ok((items, _messages)) = observing_store.persisted_full_for_test(&tid)
            && let Some(item) = items
                .iter()
                .find(|it| it.get("type").and_then(|t| t.as_str()) == Some("userMessage"))
        {
            persisted_user = Some(item.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let persisted = persisted_user.expect("the userMessage item must be persisted");
    assert_eq!(persisted["text"], display, "{persisted}");
    assert_eq!(persisted["links"][0]["url"], url, "{persisted}");
    assert_eq!(persisted["links"][0]["start"], start, "{persisted}");
    assert_eq!(persisted["links"][0]["end"], end, "{persisted}");

    h.shutdown().await;
}

/// 空白-only 文本 + 附件（放行路径）会把 `display_text` 清成空串：`links` 是相对
/// 原空白文本校验的，此时偏移全部失效，必须一起清空；否则回显/落盘的 `userMessage`
/// 会出现 `text: ""` 却带越界 `links` 的 item（违反 `links` 相对 `display_text` 的约定）。
#[tokio::test(flavor = "multi_thread")]
async fn whitespace_only_text_with_links_and_attachment_drops_links() {
    let workdir = tempfile::TempDir::new().unwrap();
    let mut cfg = default_config();
    cfg.workdir = workdir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;
    let outside = tempfile::TempDir::new().unwrap();
    let src = outside.path().join("报告.pdf");
    std::fs::write(&src, b"%PDF-1.4 fake").unwrap();

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 33, "method": "turn/start",
            "params": {
                "threadId": tid,
                "input": [
                    { "type": "attachment", "path": src.display().to_string() },
                    {
                        "type": "text",
                        "text": "   ",
                        "links": [{ "start": 0, "end": 3, "url": "https://example.com/ws" }],
                    },
                ],
            },
        })
        .to_string(),
    )
    .await;

    let mut opener: Option<serde_json::Value> = None;
    for _ in 0..60 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("item/started") {
            opener = Some(v["params"]["item"].clone());
            break;
        }
    }
    let opener = opener.expect("turn/start with an attachment must announce the opening item");
    assert_eq!(opener["type"], "userMessage", "{opener}");
    assert_eq!(opener["text"], "", "{opener}");
    assert!(
        opener
            .get("links")
            .is_none_or(|l| l.as_array().is_some_and(|a| a.is_empty())),
        "whitespace-only text is emptied, so its links must be dropped: {opener}"
    );

    h.shutdown().await;
}

/// `turn/interject` 携带行内链接：回显的 `userInterjection` 保留原话与 `links`，
/// 而模型侧上下文里是重写后的 Markdown 链接。
#[tokio::test(flavor = "multi_thread")]
async fn turn_interject_with_inline_links_keeps_display_text_and_links() {
    let dir = tempfile::TempDir::new().unwrap();
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(
        cfg,
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
    );
    let tid = start_thread(&mut h).await;

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":41,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"first"}}]}}}}"#
    ))
    .await;
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the turn must reach the provider");

    let display = "也看 @设计稿";
    let start = display.find("@设计稿").unwrap();
    let end = start + "@设计稿".len();
    let url = "https://example.com/design";
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 42, "method": "turn/interject",
            "params": {
                "threadId": tid,
                "input": [{
                    "type": "text",
                    "text": display,
                    "links": [{ "start": start, "end": end, "url": url }],
                }],
            },
        })
        .to_string(),
    )
    .await;
    let accepted = read_response(&mut h, 42).await;
    assert!(
        accepted.get("error").is_none(),
        "the interjection must be accepted: {accepted}"
    );

    provider.release.notify_waiters();

    let mut interjection_item: Option<serde_json::Value> = None;
    for _ in 0..300 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/started") | Some("item/completed") => {
                if v["params"]["item"]["type"] == "userInterjection" {
                    interjection_item = Some(v["params"]["item"].clone());
                }
            }
            Some("turn/completed") => break,
            _ => {}
        }
    }

    let item =
        interjection_item.expect("the folded interjection must surface as a userInterjection");
    assert_eq!(item["text"], display, "{item}");
    assert_eq!(item["links"][0]["start"], start, "{item}");
    assert_eq!(item["links"][0]["end"], end, "{item}");
    assert_eq!(item["links"][0]["url"], url, "{item}");

    // 模型侧上下文：折叠进来的文本应是重写后的 Markdown 链接。
    let later = provider
        .later_messages
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let second = later
        .last()
        .expect("the turn must reach another provider call after its tool round")
        .clone();
    let serialized = serde_json::to_string(&second).unwrap();
    assert!(
        serialized.contains("[@设计稿](https://example.com/design)"),
        "the folded interjection must reach the model as a markdown link: {serialized}"
    );

    // 落盘 item 同样保留原话与 links（`userInterjection` 随 `completed_items`
    // 进入 turn 的持久化记录）。
    let observing_store = crate::thread_store::ThreadStore::new(dir.path());
    let mut persisted_interjection: Option<serde_json::Value> = None;
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        if let Ok(items) = observing_store.persisted_item_jsons_for_test(&tid)
            && let Some(item) = items
                .iter()
                .find(|it| it.get("type").and_then(|t| t.as_str()) == Some("userInterjection"))
        {
            persisted_interjection = Some(item.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let persisted = persisted_interjection
        .expect("the folded userInterjection item must be persisted with the turn");
    assert_eq!(persisted["text"], display, "{persisted}");
    assert_eq!(persisted["links"][0]["start"], start, "{persisted}");
    assert_eq!(persisted["links"][0]["end"], end, "{persisted}");
    assert_eq!(persisted["links"][0]["url"], url, "{persisted}");

    h.shutdown().await;
}

/// 手动 `/clear` 与 `/compact` 都必须通知持久模式控制器「历史已被压缩」
/// （`PersistentModeController::on_compaction`，spec §3.2.2/§3.2.4）。
///
/// 这两条路径直接替换消息（不经由自动压缩），若不复位控制器，它会以为已注入的
/// `<persistent_mode>` 指令块还在历史里，之后永远只发增量更新——指令块早已随
/// 旧历史一起消失。测试先让控制器「已注入」一次，再驱动生产函数
/// `apply_session_command`，断言下一次 `next_injection()` 重新给出 `Full`。
#[tokio::test]
async fn manual_clear_and_compact_reset_persistent_mode_injection_state() {
    use yi_agent_core::{Message, PersistentBudgetConfig, PersistentInjection};

    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r); // 本测试不看 writer 输出
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    for (label, thread_id) in [
        ("/clear", "thread-persistent-clear"),
        ("/compact", "thread-persistent-compact"),
    ] {
        let controller =
            yi_agent_core::PersistentModeController::new(PersistentBudgetConfig::default());
        controller.set_enabled(true);
        let mut config = yi_agent_core::AgentConfig {
            persistent_mode: Some(controller.clone()),
            ..Default::default()
        };

        let mut agent = yi_agent_core::Agent::new(
            provider.clone(),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        );
        // 可压缩的历史（两条 user 消息 + 一条 assistant）让 /compact 走到
        // `Ok(Some(compacted))` 分支。
        agent
            .session_handle()
            .lock()
            .unwrap()
            .replace_messages(vec![
                Message::user("first"),
                Message::assistant(vec![yi_agent_core::ContentBlock::Text("reply".into())]),
                Message::user("second"),
            ]);

        // 模拟「指令块已在历史里」：这是自动压缩路径之外唯一会置位的时机。
        controller.on_turn_start();
        assert!(
            matches!(
                controller.next_injection(),
                Some(PersistentInjection::Full { .. })
            ),
            "{label}: fixture must start with the instruction block already injected"
        );
        // 已注入后再要一次不该再给 Full（否则上面的前置断言没有区分力）。
        assert!(
            !matches!(
                controller.next_injection(),
                Some(PersistentInjection::Full { .. })
            ),
            "{label}: a second request must be incremental, not a fresh Full block"
        );

        let status = ThreadSession::new_status();
        if label == "/clear" {
            let (reply, answer) = oneshot::channel();
            agent = apply_session_command(
                agent,
                SessionCommand::Clear { reply },
                &mut provider,
                &mut config,
                &store,
                thread_id,
                &hub,
                &turn_tx,
                &status,
                None,
                &std::env::temp_dir(),
                &mut Default::default(),
                None,
            )
            .await
            .0;
            answer
                .await
                .expect("the clear reply channel must be fulfilled")
                .expect("/clear on a never-written log must succeed");
        } else {
            let (reply, answer) = oneshot::channel();
            agent = apply_session_command(
                agent,
                SessionCommand::Compact { reply },
                &mut provider,
                &mut config,
                &store,
                thread_id,
                &hub,
                &turn_tx,
                &status,
                None,
                &std::env::temp_dir(),
                &mut Default::default(),
                None,
            )
            .await
            .0;
            assert!(
                matches!(
                    answer
                        .await
                        .expect("the compact reply channel must be fulfilled"),
                    CompactOutcome::Compacted(_)
                ),
                "/compact must compact the two-user-turn history"
            );
        }

        assert!(
            matches!(
                controller.next_injection(),
                Some(PersistentInjection::Full { .. })
            ),
            "{label}: manual compaction must reset the controller so the next inference \
             re-injects the full instruction block"
        );
        // `agent.config().persistent_mode` 与 `controller` 是同一份共享状态（clone 只
        // 复制 Arc），所以上面观察到的复位正是生产代码通过 agent 配置触发的那一次。
        assert!(
            agent
                .config()
                .persistent_mode
                .as_ref()
                .is_some_and(|c| c.is_enabled()),
            "{label}: the agent must still carry the same enabled controller"
        );
    }

    assert!(
        turn_rx.try_recv().is_err(),
        "a session command with no turn must not report a turn as finished"
    );
}

/// 直接驱动 `rpc::turn::handle` 的 `turn/interrupt` 臂(不经主循环),返回该请求
/// 写回的响应帧。
async fn turn_interrupt_rpc_result(
    dir: &std::path::Path,
    session: ThreadSession,
) -> serde_json::Value {
    use crate::protocol::{RequestEnvelope, RequestId, Scope};
    use std::sync::Arc;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicU64;
    use tokio::sync::Mutex;

    let hub = Arc::new(crate::broadcast::Broadcaster::new());
    let client = crate::broadcast::ClientId::local();
    let mut outbox = hub.register_reliable(client.clone());

    let models_path = dir.join("models.json");
    let settings_path = dir.join("settings.json");
    let websearch_path = dir.join("websearch.json");
    let theme = crate::theme_tool::ThemeHandle::new(dir.to_path_buf());
    let mut cfg = test_config();
    cfg.workdir = dir.to_path_buf();
    let projects = dir.join("runtime");
    std::fs::create_dir_all(&projects).unwrap();

    let mut threads = HashMap::new();
    threads.insert("thread-a".to_string(), session);

    let mut uploads = crate::image_upload::UploadRegistry::new();
    let mut pending_activation = HashMap::new();
    let runtimes = Arc::new(StdMutex::new(HashMap::new()));
    let thread_roots = Arc::new(StdMutex::new(HashMap::new()));
    let mut trace_watches: HashMap<String, TraceWatch> = HashMap::new();
    let mut children_watches: HashMap<String, ChildrenWatch> = HashMap::new();
    let mut process_watches: HashMap<String, ProcessWatch> = HashMap::new();
    let pending: crate::server::PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
    let perm_seq = Arc::new(AtomicU64::new(0));
    let (turn_tx, mut turn_rx) = mpsc::channel(1);
    let mut side_tasks = tokio::task::JoinSet::new();
    let side_live = Arc::new(crate::side_conversation::LiveSideParents::new());
    let side_bridge = crate::server::tests::test_side_bridge(
        &hub,
        &side_live,
        Arc::new(crate::server::tests::StubSideResolver { gate: None }),
        dir,
    );
    let probes = crate::rpc::model::ProbeRegistry::default();
    let workspaces = Arc::new(WorkspaceIndex::new(dir.join("workspaces.json")));
    let pairing = Arc::new(PairingState::new(crate::device_store::DeviceStore::new(
        dir.join("devices.json"),
    )));
    let lead_inbox = crate::lead::LeadInbox::new();
    let lead_action_inbox = crate::lead::LeadActionInbox::new();
    let build_agent = build_test_agent;
    let side_gate: crate::feature_gates::FeatureGate = Arc::new(|| true);
    let lead_gate: crate::feature_gates::FeatureGate = crate::feature_gates::constant(false);
    let kanban_gate: crate::feature_gates::FeatureGate = Arc::new(|| false);
    // 本用例只走 `turn/interrupt`：ChatGPT 订阅恒关，管理器指向隔离目录。
    let chatgpt_subscription_oauth_gate: crate::feature_gates::FeatureGate =
        crate::feature_gates::constant(false);
    let chatgpt_token_manager = yi_agent_runtime::chatgpt_oauth::shared_token_manager(dir);
    let kanban_wakes = crate::kanban_wake::KanbanWakeRegistry::new();
    let mut lead_exchange_guard = crate::server::driver::lead::LeadExchangeGuard::default();
    let mut peer_exchange_guard = crate::peer_messaging::PeerExchangeGuard::default();
    let peer_inbox = crate::peer_messaging::PeerInbox::new();
    let peer_gate: crate::feature_gates::FeatureGate = crate::feature_gates::constant(false);
    // 本用例只走 `turn/interrupt`：中继没人读，自建一份与生产同形的实例即可。
    let peer_relay = std::sync::Arc::new(crate::peer_messaging::PeerRelayClient::new(
        std::sync::Arc::clone(&hub),
    ));
    let persistent_gate: crate::feature_gates::FeatureGate = crate::feature_gates::constant(false);
    let active_ledger = std::sync::Arc::new(
        crate::active_session_ledger::ActiveSessionLedger::new(std::path::Path::new("")),
    );
    let onboarding_preferences_path = dir.join("preferences.json");
    let req = RequestEnvelope {
        jsonrpc: Some("2.0".to_string()),
        id: RequestId::Num(7),
        method: "turn/interrupt".to_string(),
        params: json!({ "threadId": "thread-a" }),
    };

    let flow = {
        let mut state = crate::rpc::AppState {
            hub: &hub,
            client: &client,
            client_scope: Scope::Admin,
            running_subagents: 0,
            live_side_parents: None,
            live_sessions: None,
            cfg: &cfg,
            theme_handle: &theme,
            models_path: &models_path,
            websearch_path: &websearch_path,
            settings_path: &settings_path,
            probes: &probes,
            kanban_wakes: &kanban_wakes,
            onboarding_preferences_path: &onboarding_preferences_path,
            resident_dir: dir,
            uploads: &mut uploads,
            threads: &mut threads,
            workspaces: &workspaces,
            pairing: &pairing,
            pending_activation: &mut pending_activation,
            runtimes: &runtimes,
            thread_roots: &thread_roots,
            process_watches: &mut process_watches,
            trace_watches: &mut trace_watches,
            children_watches: &mut children_watches,
            pending: &pending,
            perm_seq: &perm_seq,
            permission_timeout: PERMISSION_TIMEOUT,
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            turn_rx: &mut turn_rx,
            turn_tx: &turn_tx,
            build_agent: &build_agent,
            skills_home: dir,
            lead_inbox: &lead_inbox,
            lead_action_inbox: &lead_action_inbox,
            lead_gate: &lead_gate,
            lead_exchange_guard: &mut lead_exchange_guard,
            peer_exchange_guard: &mut peer_exchange_guard,
            peer_inbox: &peer_inbox,
            peer_gate: &peer_gate,
            peer_relay: &peer_relay,
            persistent_gate: &persistent_gate,
            active_ledger: &active_ledger,
            side_gate: &side_gate,
            kanban_gate: &kanban_gate,
            chatgpt_subscription_oauth_gate: &chatgpt_subscription_oauth_gate,
            chatgpt_token_manager: &chatgpt_token_manager,
            side_bridge: &side_bridge,
            side_tasks: &mut side_tasks,
            live_settings: None,
        };
        crate::rpc::turn::handle(&mut state, &req, req.id.clone())
            .await
            .expect("turn/interrupt must answer")
    };
    assert!(
        matches!(flow, crate::rpc::Flow::Continue),
        "the turn/interrupt arm consumes the request"
    );
    outbox.recv().await.expect("a response frame")
}

/// `turn/interrupt` 必须如实反映 `interrupt_tx.try_send` 的结果:
/// - driver 已退出(通道 Closed)⇒ 视为已空闲,回 `alreadyIdle: true`,不能谎称已投递;
/// - 队列已满(8 条未消费)⇒ 回 JSON-RPC `-32603`,而不是 `alreadyIdle: false`。
#[tokio::test(flavor = "multi_thread")]
async fn turn_interrupt_reports_already_idle_when_driver_channel_closed_and_error_when_full() {
    let dir = tempfile::TempDir::new().unwrap();

    // (1) Closed: `tick_test_session` 建完就把 interrupt 接收端丢了。
    let mut closed = tick_test_session(dir.path(), "thread-a", ThreadStatus::Running);
    closed.active_turn_id = Some("turn-1".to_string());
    let reply = turn_interrupt_rpc_result(dir.path(), closed).await;
    assert_eq!(reply["id"], json!(7));
    assert!(
        reply.get("error").is_none() || reply["error"].is_null(),
        "a closed driver channel must not be reported as an error: {reply}"
    );
    assert_eq!(
        reply["result"],
        json!({ "alreadyIdle": true }),
        "a dead driver means the turn is already gone: {reply}"
    );

    // (2) Full: 容量 8 的通道里已有 8 条未消费的中断信号。
    let mut full = tick_test_session(dir.path(), "thread-a", ThreadStatus::Running);
    full.active_turn_id = Some("turn-1".to_string());
    let (interrupt_tx, _keep_alive_rx) = mpsc::channel::<String>(8);
    for _ in 0..8 {
        interrupt_tx.try_send("stale".to_string()).unwrap();
    }
    full.interrupt_tx = interrupt_tx;
    let reply = turn_interrupt_rpc_result(dir.path(), full).await;
    assert_eq!(reply["id"], json!(7));
    assert!(
        reply.get("result").is_none() || reply["result"].is_null(),
        "a full queue must not claim the interrupt was delivered: {reply}"
    );
    assert_eq!(
        reply["error"]["code"],
        json!(-32603),
        "queue-full must be a JSON-RPC internal error: {reply}"
    );
    assert_eq!(
        reply["error"]["message"],
        json!("interrupt queue full; retry shortly"),
        "the message tells the client to retry: {reply}"
    );
}

/// 慢 MCP 探测期间用户点 Stop:driver 必须立刻放弃 reload、回
/// `turn/completed(interrupted)`,落盘并发出 `TurnEvent::Finished`,而不是等探测
/// (这里 `sleep 30`)结束。
#[tokio::test(flavor = "multi_thread")]
async fn turn_interrupt_cancels_during_slow_mcp_reload_before_stream_starts() {
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();
    let agent_dir = workdir.join(".yi-agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    // 先以空配置建 manager(不探测任何 server),随后把慢 server 写进盘,
    // 让本轮开跑前的 `needs_reload` 返回 true 并进入 `mcp.reload`。
    std::fs::write(agent_dir.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    let manager = yi_agent_mcp::McpManager::load_and_probe(
        yi_agent_mcp::McpConfig::load(&workdir).unwrap().unwrap(),
        &workdir,
    )
    .await
    .unwrap();
    std::fs::write(
        agent_dir.join("mcp.json"),
        r#"{"mcpServers":{"slow":{"command":"sleep","args":["30"]}}}"#,
    )
    .unwrap();
    assert!(
        manager.needs_reload(&workdir, yi_agent_mcp::now_unix()),
        "precondition: the new slow server must force a reload this turn"
    );
    assert!(
        !manager.needs_registry_refresh(&yi_agent_core::ToolRegistry::new()),
        "precondition: the empty manager has no tools to register"
    );

    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let agent = yi_agent_core::Agent::new(
        Arc::clone(&provider),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);
    let store = Arc::new(crate::thread_store::ThreadStore::new(dir.path()));
    let tid = "thread-slow-mcp";
    store.create(&persist_test_meta(tid, true)).unwrap();
    let status = Arc::new(std::sync::Mutex::new(ThreadStatus::Running));
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: tid.into(),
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
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store: Arc::clone(&store),
            status: Arc::clone(&status),
            mcp: Some(Arc::clone(&manager)),
            mcp_workdir: workdir.clone(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent,
            provider: Arc::clone(&provider),
            config: config.clone(),
        },
    }));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "hi".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "hi".into(),
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: None,
            started_instant: None,

            recovery: None,
        })
        .await
        .unwrap();

    // 等 driver 走到本轮开跑前:委派状态通知紧贴在 `mcp.reload` 判定之前发出。
    let mut client_r = BufReader::new(client_r);
    loop {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for pre-reload notifications")
            .unwrap();
        assert!(n > 0, "unexpected EOF before the reload block");
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        if v["method"] == "thread/delegationStatus/updated" {
            break;
        }
    }

    // 此刻 driver 已进入(或即将进入)慢探测;发一次匹配当前 turn 的中断。
    interrupt_tx.try_send("turn-1".to_string()).unwrap();

    let started = tokio::time::Instant::now();
    let completed = loop {
        let mut buf = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), client_r.read_line(&mut buf))
            .await
            .unwrap_or_else(|_| {
                panic!("interrupt during a slow mcp.reload must not wait for the 30s probe")
            })
            .unwrap();
        assert!(n > 0, "unexpected EOF while waiting for turn/completed");
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        if v["method"] == "turn/completed" {
            break v;
        }
    };
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the cancelled turn must finish promptly, took {:?}",
        started.elapsed()
    );
    assert_eq!(completed["params"]["turn_id"], "turn-1");
    assert_eq!(
        completed["params"]["status"], "interrupted",
        "Stop during mcp.reload completes the turn as interrupted: {completed}"
    );

    let ev = tokio::time::timeout(Duration::from_secs(5), turn_rx.recv())
        .await
        .expect("timed out waiting for TurnEvent::Finished")
        .unwrap();
    assert!(
        matches!(ev, TurnEvent::Finished { ref turn_id, .. } if turn_id == "turn-1"),
        "the driver must finish the turn so the main loop clears active_turn_id"
    );
    assert_eq!(
        *status.lock().unwrap(),
        ThreadStatus::Idle,
        "the turn must be settled back to Idle"
    );
    let loaded = store
        .load(tid)
        .expect("load must not fail")
        .expect("the cancelled turn must be persisted");
    assert!(
        loaded.items.iter().any(
            |it| matches!(it, crate::protocol::Item::UserMessage { text, .. } if text == "hi")
        ),
        "the user prompt must still be persisted: {:?}",
        loaded.items
    );

    drop(prompt_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, handle).await;
}

/// `turn/start` 携带引用块（空主文本）：允许开启轮次；开启项与落盘 item 携带结构化
/// `quotes`，而送给模型的 prompt 含拼装后的引用块与批注；从 SQLite 回放（`thread/readItems`）
/// 后 quotes 完整保留。
#[tokio::test(flavor = "multi_thread")]
async fn turn_start_with_quotes_formats_prompt_and_persists_quotes() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();

    let prompts: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let prompts_factory = Arc::clone(&prompts);
    let build = move |session: Option<yi_agent_core::Session>,
                      cwd: &std::path::Path,
                      mode: crate::thread_store::ThreadMode,
                      ctx: &crate::server::SessionAssembleContext| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(CapturingProvider {
            prompts: Arc::clone(&prompts_factory),
        });
        build_test_agent_with_provider(provider, session, cwd, mode, ctx)
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &json!({
            "jsonrpc": "2.0", "id": 91, "method": "turn/start",
            "params": {
                "threadId": tid,
                "input": [{
                    "type": "quote",
                    "id": "q1",
                    "itemId": "agent-1",
                    "text": "alpha",
                    "comment": "check this",
                }],
            },
        })
        .to_string(),
    )
    .await;

    // 逐帧读：响应与 item 通知交错到达，不能像 `rpc()` 那样丢掉非响应帧。
    let mut resp: Option<serde_json::Value> = None;
    let mut started_item: Option<serde_json::Value> = None;
    let mut completed_item: Option<serde_json::Value> = None;
    for _ in 0..200 {
        let v = h.read_value().await;
        if v.get("id") == Some(&json!(91)) {
            resp = Some(v);
            continue;
        }
        match v.get("method").and_then(|m| m.as_str()) {
            Some("item/started") if v["params"]["item"]["type"] == "userMessage" => {
                started_item = Some(v["params"]["item"].clone());
            }
            Some("item/completed") if v["params"]["item"]["type"] == "userMessage" => {
                completed_item = Some(v["params"]["item"].clone());
            }
            Some("turn/completed") => break,
            _ => {}
        }
    }
    let resp = resp.expect("turn/start must answer with a response frame");
    assert!(
        resp.get("error").is_none(),
        "a quote-only turn must be accepted: {resp}"
    );
    assert!(
        resp["result"]["turn_id"].as_str().is_some(),
        "turn/start must return a turn id: {resp}"
    );
    wait_until_turn_released(&mut h, &tid).await;

    for (kind, item) in [("started", &started_item), ("completed", &completed_item)] {
        let item = item
            .as_ref()
            .unwrap_or_else(|| panic!("the userMessage item must be {kind} and completed"));
        assert_eq!(item["text"], "", "{kind}: {item}");
        assert_eq!(item["quotes"][0]["id"], "q1", "{kind}: {item}");
        assert_eq!(item["quotes"][0]["itemId"], "agent-1", "{kind}: {item}");
        assert_eq!(item["quotes"][0]["text"], "alpha", "{kind}: {item}");
        assert_eq!(item["quotes"][0]["comment"], "check this", "{kind}: {item}");
    }

    let seen = prompts.lock().unwrap().clone();
    let sent = seen
        .last()
        .expect("the provider must have been called at least once");
    assert!(
        sent.contains("Referenced excerpts from the conversation:"),
        "prompt must carry the quote block header: {sent:?}"
    );
    assert!(
        sent.contains("> alpha"),
        "prompt must carry the quoted excerpt: {sent:?}"
    );
    assert!(
        sent.contains("User comment: check this"),
        "prompt must carry the quote comment: {sent:?}"
    );

    // 从 SQLite 回放（thread/readItems）后 quotes 完整保留。
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 92, "method": "thread/readItems",
            "params": { "threadId": tid },
        })
        .to_string(),
    )
    .await;
    let read = read_response(&mut h, 92).await;
    let items = read["result"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("readItems must return items: {read}"));
    let persisted = items
        .iter()
        .find(|it| it["type"] == "userMessage")
        .unwrap_or_else(|| panic!("readItems must return the user message: {read}"));
    assert_eq!(persisted["text"], "", "{persisted}");
    assert_eq!(persisted["quotes"][0]["id"], "q1", "{persisted}");
    assert_eq!(persisted["quotes"][0]["itemId"], "agent-1", "{persisted}");
    assert_eq!(persisted["quotes"][0]["text"], "alpha", "{persisted}");
    assert_eq!(
        persisted["quotes"][0]["comment"], "check this",
        "{persisted}"
    );

    h.shutdown().await;
}

// ---- 常驻传输：0 客户端挂起审批与重连重放（spec §4） --------------------------

/// 直接起 `serve()` 并交给它 `ApprovalDisconnectPolicy::PersistUntilResolved`。
///
/// 为什么不走 `Harness`：`Harness` 起的是 `serve_scoped`（stdio 路径），那条
/// 路径的审批策略写死为「断连即中止」，恰好是本组用例要区分的行为。将来的
/// `serve_unix` 走的也是这个入口，只是换掉 transport 接线。
struct PersistApprovalFixture {
    hub: Arc<crate::broadcast::Broadcaster>,
    inbound: mpsc::Sender<(crate::broadcast::ClientId, anyhow::Result<String>)>,
    scopes: ClientScopes,
    handle: tokio::task::JoinHandle<anyhow::Result<()>>,
    /// 三个隔离目录必须活到用例结束：会话落盘、工作区索引/设备表、常驻登记
    /// 都写在它们下面，提前 drop 会把目录删掉。
    _dirs: (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir),
}

impl PersistApprovalFixture {
    async fn spawn() -> Self {
        let workdir = tempfile::TempDir::new().unwrap();
        let index_dir = tempfile::TempDir::new().unwrap();
        let resident_dir = tempfile::TempDir::new().unwrap();
        let mut cfg = test_config();
        cfg.workdir = workdir.path().to_path_buf();
        let workspaces = Arc::new(WorkspaceIndex::new(
            index_dir.path().join("workspaces.json"),
        ));
        let pairing = Arc::new(PairingState::new(crate::device_store::DeviceStore::new(
            index_dir.path().join("devices.json"),
        )));
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let (inbound_tx, inbound_rx) =
            mpsc::channel::<(crate::broadcast::ClientId, anyhow::Result<String>)>(64);
        let scopes: ClientScopes = Arc::new(Mutex::new(HashMap::new()));
        let initialized: ClientInitialized = Arc::new(Mutex::new(HashMap::new()));
        let attachments = crate::server::RuntimeAttachments {
            runtimes: Arc::new(StdMutex::new(HashMap::new())),
            thread_roots: Arc::new(StdMutex::new(HashMap::new())),
            models_path: isolated_models_path(index_dir.path()),
            websearch_path: index_dir.path().join("websearch.json"),
            settings_path: index_dir.path().join("settings.json"),
            live_settings: None,
            lead_gate: crate::feature_gates::constant(false),
            side_gate: crate::feature_gates::constant(false),
            kanban_gate: crate::feature_gates::constant(false),
            // 本用例不跑 ChatGPT 订阅：开关恒关，管理器只指向隔离目录。
            chatgpt_subscription_oauth_gate: crate::feature_gates::constant(false),
            chatgpt_token_manager: yi_agent_runtime::chatgpt_oauth::shared_token_manager(
                index_dir.path(),
            ),
            onboarding_preferences_path: index_dir.path().join("preferences.json"),
            resident_dir: resident_dir.path().to_path_buf(),
            skills_home: index_dir.path().to_path_buf(),
            live_side_parents: None,
            side_bridge: None,
            theme: crate::theme_tool::ThemeHandle::new(cfg.workdir.clone()),
            lead_inbox: crate::lead::LeadInbox::new(),
            lead_action_inbox: crate::lead::LeadActionInbox::new(),
            kanban_wake_override: Some(Arc::new(|_| {
                Err("persist fixture: daemon wake disabled".to_string())
            })),
            peer_inbox: crate::peer_messaging::PeerInbox::new(),
            peer_gate: crate::feature_gates::constant(false),
            peer_relay: None,
            persistent_gate: crate::feature_gates::constant(false),
            auto_resume_gate: crate::auto_resume_gate::constant(false),
        };
        let handle = tokio::spawn(crate::server::serve(
            inbound_rx,
            Arc::clone(&hub),
            cfg,
            PERMISSION_TIMEOUT,
            ApprovalDisconnectPolicy::PersistUntilResolved,
            workspaces,
            pairing,
            attachments,
            build_permission_agent,
            Arc::clone(&scopes),
            initialized,
            // 常驻进程没有 stdio 读端：0 客户端时主循环不该因 EOF 退出。
            None,
            None,
        ));
        Self {
            hub,
            inbound: inbound_tx,
            scopes,
            handle,
            _dirs: (workdir, index_dir, resident_dir),
        }
    }

    /// 注册一个 UDS 客户端（`unix-<uuid>`、`Scope::Admin`、默认 `Feed::All`），
    /// 返回它的身份与专属出站队列。
    async fn connect(
        &self,
    ) -> (
        crate::broadcast::ClientId,
        mpsc::Receiver<serde_json::Value>,
    ) {
        let id = crate::broadcast::ClientId::unix(uuid::Uuid::new_v4());
        let rx = self.hub.register(id.clone());
        self.scopes
            .lock()
            .await
            .insert(id.clone(), crate::protocol::Scope::Admin);
        (id, rx)
    }

    async fn send(&self, client: &crate::broadcast::ClientId, frame: serde_json::Value) {
        self.inbound
            .send((client.clone(), Ok(frame.to_string())))
            .await
            .expect("the serve loop must still be reading the inbound channel");
    }

    /// 起一个会触发 bash 审批的会话与回合，返回 `thread_id`。
    async fn start_approval_thread(
        &self,
        client: &crate::broadcast::ClientId,
        rx: &mut mpsc::Receiver<serde_json::Value>,
    ) -> String {
        self.send(
            client,
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        )
        .await;
        let init = await_response(rx, 1).await;
        assert!(
            init.get("error").is_none(),
            "initialize must succeed: {init}"
        );

        self.send(
            client,
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}),
        )
        .await;
        let started = await_response(rx, 2).await;
        let thread_id = started["result"]["thread_id"]
            .as_str()
            .unwrap_or_else(|| panic!("thread/start must report a thread id: {started}"))
            .to_string();

        self.send(
            client,
            serde_json::json!({
                "jsonrpc":"2.0","id":3,"method":"turn/start",
                "params":{"threadId": thread_id, "input":[{"type":"text","text":"hi"}]},
            }),
        )
        .await;
        let turn = await_response(rx, 3).await;
        assert!(
            turn.get("error").is_none(),
            "turn/start must be accepted: {turn}"
        );
        thread_id
    }
}

/// 等到 `rx` 上出现 `want` 命中的帧：返回它，以及途中跳过的帧（供「某帧从未
/// 出现」的断言使用）。超时与队列关闭都直接 panic，并带上已见帧。
async fn await_frame(
    rx: &mut mpsc::Receiver<serde_json::Value>,
    what: &str,
    mut want: impl FnMut(&serde_json::Value) -> bool,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut skipped = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(left, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}; saw {skipped:?}"))
            .unwrap_or_else(|| panic!("outbound queue closed while waiting for {what}"));
        if want(&frame) {
            return (frame, skipped);
        }
        skipped.push(frame);
    }
}

/// 等 `id` 相符的 JSON-RPC 响应（跳过通知与反向请求）。
async fn await_response(rx: &mut mpsc::Receiver<serde_json::Value>, id: u64) -> serde_json::Value {
    let (frame, _) = await_frame(rx, &format!("response id={id}"), |v| {
        v.get("method").is_none() && v.get("id") == Some(&serde_json::json!(id))
    })
    .await;
    frame
}

/// 在 `window` 内收集 `rx` 上到达的全部帧（负断言的观察窗口）。
async fn collect_frames_within(
    rx: &mut mpsc::Receiver<serde_json::Value>,
    window: Duration,
) -> Vec<serde_json::Value> {
    let until = tokio::time::Instant::now() + window;
    let mut frames = Vec::new();
    while let Ok(Some(frame)) = tokio::time::timeout_at(until, rx.recv()).await {
        frames.push(frame);
    }
    frames
}

fn is_request_approval(frame: &serde_json::Value) -> bool {
    frame.get("method").and_then(|m| m.as_str()) == Some("item/toolCall/requestApproval")
}

/// 轮询 `thread/list` 直到目标会话的状态变成 `awaiting_approval`。
///
/// 0 客户端时没有人能收到 `thread/status/updated` 广播，故只能由后来接上的
/// 客户端读列表来确认「回合还悬在那里」。
async fn await_awaiting_approval(
    fx: &PersistApprovalFixture,
    client: &crate::broadcast::ClientId,
    rx: &mut mpsc::Receiver<serde_json::Value>,
    thread_id: &str,
) -> String {
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut seq = 100u64;
    let mut last_status = serde_json::Value::Null;
    while tokio::time::Instant::now() < deadline {
        seq += 1;
        fx.send(
            client,
            serde_json::json!({"jsonrpc":"2.0","id": seq, "method":"thread/list","params":{}}),
        )
        .await;
        let list = await_response(rx, seq).await;
        let status = list["result"]["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["thread_id"] == serde_json::json!(thread_id))
            .map(|row| row["status"].clone());
        if status == Some(serde_json::json!("awaiting_approval")) {
            return "awaiting_approval".to_string();
        }
        last_status = status.unwrap_or(serde_json::Value::Null);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("thread {thread_id} never parked in AwaitingApproval; last status: {last_status}");
}

#[tokio::test(flavor = "multi_thread")]
async fn persist_policy_keeps_awaiting_approval_with_zero_clients_and_replays_on_initialize() {
    let fx = PersistApprovalFixture::spawn().await;

    // --- 客户端 A：握手 → 建会话 → 起一个需要 bash 审批的回合 ---
    let (a, mut a_rx) = fx.connect().await;
    let thread_id = fx.start_approval_thread(&a, &mut a_rx).await;

    // 审批触发前断开 A（UDS 上就是这条连接 EOF）：常驻进程此刻 0 客户端。
    fx.hub.unregister(&a);
    assert_eq!(
        fx.hub.client_count(),
        0,
        "the daemon must have no client left after A disconnects"
    );
    drop(a_rx);

    // --- 探针：空订阅客户端只用来读线程状态，不参与审批 ---
    let (probe, mut probe_rx) = fx.connect().await;
    fx.hub.subscribe(&probe, Vec::new());
    fx.send(
        &probe,
        serde_json::json!({"jsonrpc":"2.0","id":10,"method":"initialize","params":{}}),
    )
    .await;
    let probe_init = await_response(&mut probe_rx, 10).await;
    assert!(
        probe_init.get("error").is_none(),
        "initialize must succeed: {probe_init}"
    );
    let status = await_awaiting_approval(&fx, &probe, &mut probe_rx, &thread_id).await;
    assert_eq!(
        status, "awaiting_approval",
        "the in-flight turn must park in AwaitingApproval while nobody is connected"
    );

    // 空订阅的探针不得收到任何审批请求：0 客户端时那次广播没有收件人，而
    // `initialize` 的重放只对 `Feed::All` 生效。
    let probe_frames = collect_frames_within(&mut probe_rx, Duration::from_millis(300)).await;
    let leaked: Vec<_> = probe_frames
        .iter()
        .filter(|frame| is_request_approval(frame))
        .collect();
    assert!(
        leaked.is_empty(),
        "a Feed::Only client must not receive the pending approval: {leaked:?}"
    );
    fx.hub.unregister(&probe);
    assert_eq!(fx.hub.client_count(), 0);

    // --- 客户端 B 重连：`initialize` 后必须收到被重放的审批请求 ---
    let (b, mut b_rx) = fx.connect().await;
    fx.send(
        &b,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .await;
    let init_b = await_response(&mut b_rx, 1).await;
    assert!(
        init_b.get("error").is_none(),
        "initialize must succeed: {init_b}"
    );
    let (approval, before) = await_frame(&mut b_rx, "the replayed approval request", |v| {
        is_request_approval(v)
    })
    .await;
    assert!(
        !before
            .iter()
            .any(|f| f.get("method").and_then(|m| m.as_str()) == Some("turn/completed")),
        "the turn must not have been interrupted while nobody was connected: {before:?}"
    );
    let perm_id = approval["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a reverse request must carry a string id: {approval}"))
        .to_string();
    assert!(
        perm_id.starts_with("perm-"),
        "approval ids carry the process-wide sequence: {approval}"
    );
    assert_eq!(
        approval["params"]["thread_id"],
        serde_json::json!(thread_id),
        "the replayed frame must address its own thread: {approval}"
    );
    assert_eq!(
        approval["params"]["tool_name"],
        serde_json::json!("bash"),
        "the replayed frame must carry the original tool name: {approval}"
    );

    // 作答（allow）→ 广播 `approvalResolved`，且回合正常走完。
    fx.send(
        &b,
        serde_json::json!({
            "jsonrpc":"2.0","id": perm_id, "result":{"decision":"allow_once"},
        }),
    )
    .await;
    let (resolved, _) = await_frame(&mut b_rx, "item/toolCall/approvalResolved", |v| {
        v.get("method").and_then(|m| m.as_str()) == Some("item/toolCall/approvalResolved")
    })
    .await;
    assert_eq!(
        resolved["params"]["perm_id"],
        serde_json::json!(perm_id),
        "the resolution must name the answered approval: {resolved}"
    );
    assert_eq!(
        resolved["params"]["decision"],
        serde_json::json!("allow_once")
    );

    let (completed, _) = await_frame(&mut b_rx, "turn/completed", |v| {
        v.get("method").and_then(|m| m.as_str()) == Some("turn/completed")
    })
    .await;
    assert_eq!(
        completed["params"]["status"],
        serde_json::json!("completed"),
        "the resumed turn must finish normally: {completed}"
    );
    assert_eq!(
        completed["params"]["thread_id"],
        serde_json::json!(thread_id),
        "{completed}"
    );

    fx.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn persist_policy_replays_matching_approval_on_thread_subscribe() {
    let fx = PersistApprovalFixture::spawn().await;

    // A 起回合后在审批触发前断开：未决审批挂在一个 0 客户端的常驻进程里。
    let (a, mut a_rx) = fx.connect().await;
    let thread_id = fx.start_approval_thread(&a, &mut a_rx).await;
    fx.hub.unregister(&a);
    drop(a_rx);
    assert_eq!(fx.hub.client_count(), 0);

    // B 注册为 `Feed::Only(empty)`：仍能发 RPC 读状态，但内容层一帧都不收。
    let (b, mut b_rx) = fx.connect().await;
    fx.hub.subscribe(&b, Vec::new());
    fx.send(
        &b,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .await;
    let init_b = await_response(&mut b_rx, 1).await;
    assert!(
        init_b.get("error").is_none(),
        "initialize must succeed: {init_b}"
    );
    let status = await_awaiting_approval(&fx, &b, &mut b_rx, &thread_id).await;
    assert_eq!(status, "awaiting_approval");

    // 先订阅**别的**会话：未决审批属于 `thread_id`，不该被重放。
    fx.send(
        &b,
        serde_json::json!({
            "jsonrpc":"2.0","id":20,"method":"thread/subscribe",
            "params":{"threadIds":["some-other-thread"]},
        }),
    )
    .await;
    let other = await_response(&mut b_rx, 20).await;
    assert!(
        other.get("error").is_none(),
        "subscribe must answer: {other}"
    );
    let stray = collect_frames_within(&mut b_rx, Duration::from_millis(300)).await;
    assert!(
        !stray.iter().any(is_request_approval),
        "a subscription that does not cover the pending approval's thread must not replay it: {stray:?}"
    );

    // 订阅目标会话：未决审批必须被重放给这条连接。
    fx.send(
        &b,
        serde_json::json!({
            "jsonrpc":"2.0","id":21,"method":"thread/subscribe",
            "params":{"threadIds":[thread_id]},
        }),
    )
    .await;
    let subscribed = await_response(&mut b_rx, 21).await;
    assert!(
        subscribed.get("error").is_none(),
        "subscribe must answer: {subscribed}"
    );
    let (approval, _) = await_frame(&mut b_rx, "the replayed approval request", |v| {
        is_request_approval(v)
    })
    .await;
    assert_eq!(
        approval["params"]["thread_id"],
        serde_json::json!(thread_id),
        "only the subscribed thread's approval may be replayed: {approval}"
    );
    assert_eq!(
        approval["params"]["tool_name"],
        serde_json::json!("bash"),
        "{approval}"
    );
    let perm_id = approval["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a reverse request must carry a string id: {approval}"))
        .to_string();

    // 作答后同样收到 `approvalResolved` 且回合正常走完：重放的确实是那个未决请求。
    fx.send(
        &b,
        serde_json::json!({
            "jsonrpc":"2.0","id": perm_id, "result":{"decision":"allow_once"},
        }),
    )
    .await;
    let (resolved, _) = await_frame(&mut b_rx, "item/toolCall/approvalResolved", |v| {
        v.get("method").and_then(|m| m.as_str()) == Some("item/toolCall/approvalResolved")
    })
    .await;
    assert_eq!(resolved["params"]["perm_id"], serde_json::json!(perm_id));
    let (completed, _) = await_frame(&mut b_rx, "turn/completed", |v| {
        v.get("method").and_then(|m| m.as_str()) == Some("turn/completed")
    })
    .await;
    assert_eq!(
        completed["params"]["status"],
        serde_json::json!("completed"),
        "the resumed turn must finish normally: {completed}"
    );

    fx.handle.abort();
}
