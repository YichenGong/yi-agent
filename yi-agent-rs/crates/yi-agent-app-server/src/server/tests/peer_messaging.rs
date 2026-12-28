//! End-to-end integration tests for cross-project peer session messaging.
//!
//! These exercise the real main loop (`PeerInbox` → `peer_rx` branch →
//! `PeerActionCtx::handle_peer_message` → `ServeLauncher::deliver_prompt_to_thread`),
//! and verify the five acceptance scenarios from the `session_messaging` spec:
//! tool registration gates, cross-project discovery, hot-idle and cold delivery,
//! hot-running interjection + invalid-target rejection, and the exchange guard.

use super::*;
use yi_agent_core::Tool;

type PeerSeen = Arc<std::sync::Mutex<Vec<Vec<yi_agent_core::Message>>>>;

/// Provider that records every conversation request's messages so tests can
/// prove cold wake restored prior disk history and included the new peer
/// message. Title requests are short-circuited like other test providers.
struct PeerRecordingProvider {
    seen: PeerSeen,
}

#[async_trait]
impl yi_agent_core::Provider for PeerRecordingProvider {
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
        self.seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.messages.clone());
        Ok(futures::stream::iter(vec![
            E::TextDelta("ok".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed())
    }
}

fn peer_recording_factory(
    seen: PeerSeen,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &std::path::Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    move |session, cwd, mode, ctx| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(PeerRecordingProvider {
            seen: Arc::clone(&seen),
        });
        build_test_agent_with_provider(provider, session, cwd, mode, ctx)
    }
}

/// Build a minimal ordinary-session `ThreadMeta` for planting.
fn peer_meta(
    thread_id: &str,
    cwd: &std::path::Path,
    title: Option<&str>,
    updated_at: i64,
) -> crate::thread_store::ThreadMeta {
    crate::thread_store::ThreadMeta {
        thread_id: thread_id.to_string(),
        cwd: cwd.display().to_string(),
        model: crate::test_support::TEST_MODEL.to_string(),
        created_at: updated_at,
        updated_at,
        title: title.map(str::to_string),
        permission_mode: crate::thread_store::ThreadMode::Normal,
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        avatar: None,
        preserve_thinking: true,
        extra_roots: Vec::new(),
        role: None,
        content_epoch: 0,
        last_item_id: None,
        anchor_sha: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
        sandbox_baseline: None,
    }
}

fn tool_text(result: &yi_agent_core::ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            yi_agent_core::ContentBlock::Text(text) => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Drain any already-queued wire frames so a later "no frames appeared"
/// assertion is about the operation under test, not leftovers.
async fn drain_quiet(h: &mut Harness, quiet: Duration) {
    while h.try_read_value(quiet).await.is_some() {}
}

/// Wait until the server has released the turn (status back to `idle`), using a
/// frame-budget-independent `thread/listAll` RPC so long notification streams
/// do not exhaust a fixed read budget.
async fn peer_wait_until_turn_released(h: &mut Harness, tid: &str) {
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut seq: u64 = 20_000;
    loop {
        seq += 1;
        let list = rpc(h, seq, "thread/listAll", json!({})).await;
        if find_listed(&list, tid)["status"] == json!("idle") {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "thread {tid} never returned to Idle within {EVENT_WAIT:?}: {list}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Register a project directory via the real `workspace/add` RPC.
async fn register_project(h: &mut Harness, id: u64, path: &std::path::Path) {
    let text = path.to_string_lossy().to_string();
    let resp = rpc(h, id, "workspace/add", json!({ "path": text })).await;
    assert!(
        resp.get("error").is_none(),
        "workspace/add must succeed: {resp}"
    );
}

/// Task 4 acceptance 1: the two peer tools are registered only when the live
/// gate is on AND the current session is ordinary (neither lead nor driver
/// worktree session).
#[test]
fn peer_tools_registration_respects_flag_and_session_kind() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    let store = crate::thread_store::ThreadStore::new(&cfg.workdir);
    store
        .create(&peer_meta(
            "thread-plain-peer",
            &cfg.workdir,
            Some("普通会话"),
            1,
        ))
        .expect("plain meta");
    let project_root = repo.path().canonicalize().expect("repo canonicalizes");
    let (lead, _created) = crate::lead::ensure_lead_meta(&store, &project_root).expect("lead meta");
    let lead_id = lead.thread_id;

    let plain_key = store.project_key();
    let card_project_key = repo
        .path()
        .join(".worktrees/kanban/card-1")
        .join(".yi-agent")
        .display()
        .to_string();

    let lead_gate = crate::lead_gate::constant(true);
    let build = |thread_id: &str,
                 project_key: &str,
                 peer_gate: Option<&crate::peer_gate::PeerMessagingGate>| {
        build_runtime_tooling(
            &cfg,
            &root,
            thread_id,
            yi_agent_core::autonomy::YoloSwitch::new(false),
            test_theme(),
            crate::git_diff_tool::GitDiffHandle::new(),
            &crate::server::SessionAssembleContext::default(),
            project_key.to_string(),
            crate::lead::LeadInbox::new(),
            crate::lead::LeadActionInbox::new(),
            &crate::test_support::empty_workspace_index(),
            None,
            Some(&lead_gate),
            Vec::new(),
            crate::peer_messaging::PeerInbox::new(),
            peer_gate,
            None,
        )
        .expect("tooling")
        .registry
        .names()
    };

    let has_peer_tools = |names: &[String]| {
        names.contains(&"list_sessions".to_string())
            && names.contains(&"send_to_session".to_string())
    };

    let peer_off = crate::peer_gate::constant(false);
    let peer_on = crate::peer_gate::constant(true);

    // Flag off: an ordinary session gets neither peer tool (and the registry is
    // not empty — `ask_lead` is still there).
    let plain_off = build("thread-plain-peer", &plain_key, Some(&peer_off));
    assert!(
        !plain_off
            .iter()
            .any(|n| n == "list_sessions" || n == "send_to_session"),
        "flag off must register no peer tools, got {plain_off:?}"
    );
    assert!(
        plain_off.contains(&"ask_lead".to_string()),
        "ordinary session must still see shared tools, got {plain_off:?}"
    );

    // Flag on: ordinary session gets both.
    let plain_on = build("thread-plain-peer", &plain_key, Some(&peer_on));
    assert!(
        has_peer_tools(&plain_on),
        "flag on must register both peer tools for an ordinary session, got {plain_on:?}"
    );

    // Flag on: lead session gets neither.
    let lead_names = build(&lead_id, &plain_key, Some(&peer_on));
    assert!(
        !has_peer_tools(&lead_names),
        "the lead must not get peer tools, got {lead_names:?}"
    );
    assert!(!lead_names.is_empty(), "lead registry should not be empty");

    // Flag on: a kanban worktree session gets neither.
    let card_names = build("thread-card-peer", &card_project_key, Some(&peer_on));
    assert!(
        !has_peer_tools(&card_names),
        "a card worktree session must not get peer tools, got {card_names:?}"
    );
    assert!(!card_names.is_empty(), "card registry should not be empty");
}

/// Task 4 acceptance 2: `list_sessions` discovers ordinary sessions across two
/// projects, excludes self/lead/kanban, honours case-insensitive `project`
/// filtering, and truncates by `limit` after sorting newest-first.
#[tokio::test(flavor = "multi_thread")]
async fn list_sessions_discovers_across_two_projects_and_filters() {
    let dir = tempfile::TempDir::new().unwrap();
    let frontend = dir.path().join("frontend");
    let backend = dir.path().join("backend");
    std::fs::create_dir_all(&frontend).unwrap();
    std::fs::create_dir_all(&backend).unwrap();
    let frontend = frontend.canonicalize().unwrap();
    let backend = backend.canonicalize().unwrap();

    let index = Arc::new(crate::workspace_index::WorkspaceIndex::new(
        dir.path().join("workspaces.json"),
    ));
    index.add(&frontend).expect("add frontend");
    index.add(&backend).expect("add backend");

    let front_store = crate::thread_store::ThreadStore::new(&frontend);
    front_store
        .create(&peer_meta("thread-self-peer", &frontend, Some("自己"), 100))
        .unwrap();
    front_store
        .create(&peer_meta(
            "thread-front-old",
            &frontend,
            Some("前端旧"),
            10,
        ))
        .unwrap();
    front_store
        .create(&peer_meta(
            "thread-front-new",
            &frontend,
            Some("前端新"),
            30,
        ))
        .unwrap();

    let back_store = crate::thread_store::ThreadStore::new(&backend);
    back_store
        .create(&peer_meta("thread-back-peer", &backend, Some("后端"), 20))
        .unwrap();
    // Excluded member 1: a real lead meta.
    let (lead, _) = crate::lead::ensure_lead_meta(&back_store, &backend).expect("lead meta");
    // Excluded member 2: a kanban card session (meta lives in the project store
    // but its cwd is a driver worktree).
    let mut card = peer_meta("thread-card-peer", &backend, Some("卡片"), 80);
    card.cwd = backend
        .join(".worktrees/kanban/card-1")
        .display()
        .to_string();
    back_store.create(&card).unwrap();

    let tool = crate::peer_messaging::ListSessionsTool::new(
        "thread-self-peer".to_string(),
        Arc::clone(&index),
        None,
        crate::peer_gate::constant(true),
    );

    let result = tool.call(json!({})).await;
    assert!(!result.is_error, "list_sessions must succeed: {result:?}");
    let body: serde_json::Value = serde_json::from_str(&tool_text(&result)).unwrap();
    let sessions = body["sessions"].as_array().expect("sessions array");
    let rows: Vec<(String, String, String, String, i64)> = sessions
        .iter()
        .map(|s| {
            (
                s["thread_id"].as_str().expect("thread_id").to_string(),
                s["title"].as_str().expect("title").to_string(),
                s["project"].as_str().expect("project").to_string(),
                s["status"].as_str().expect("status").to_string(),
                s["updated_at"].as_i64().expect("updated_at"),
            )
        })
        .collect();
    assert_eq!(
        rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        vec!["thread-front-new", "thread-back-peer", "thread-front-old"],
        "newest-first across projects, excluding self/lead/{}, got {rows:?}",
        lead.thread_id
    );
    assert_eq!(
        rows,
        vec![
            (
                "thread-front-new".to_string(),
                "前端新".to_string(),
                "frontend".to_string(),
                "cold".to_string(),
                30
            ),
            (
                "thread-back-peer".to_string(),
                "后端".to_string(),
                "backend".to_string(),
                "cold".to_string(),
                20
            ),
            (
                "thread-front-old".to_string(),
                "前端旧".to_string(),
                "frontend".to_string(),
                "cold".to_string(),
                10
            ),
        ]
    );

    // Case-insensitive project filter matches cwd / directory name.
    let filtered = tool.call(json!({ "project": "FRONT" })).await;
    let body: serde_json::Value = serde_json::from_str(&tool_text(&filtered)).unwrap();
    let ids: Vec<&str> = body["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["thread_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["thread-front-new", "thread-front-old"]);

    // limit truncates after sorting.
    let limited = tool.call(json!({ "limit": 1 })).await;
    let body: serde_json::Value = serde_json::from_str(&tool_text(&limited)).unwrap();
    let ids: Vec<&str> = body["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["thread_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["thread-front-new"]);

    // The tool's own gate is live and fails closed when off.
    let off_tool = crate::peer_messaging::ListSessionsTool::new(
        "thread-self-peer".to_string(),
        Arc::clone(&index),
        None,
        crate::peer_gate::constant(false),
    );
    let off_result = off_tool.call(json!({})).await;
    assert!(off_result.is_error);
    assert!(tool_text(&off_result).contains("会话互聊实验功能未开启。"));
}

/// Task 4 acceptance 3: `send_to_session` delivers across projects to a hot-idle
/// target (announcing turn/started + Running + opening userMessage) and to a
/// cold target (waking it with prior disk history intact).
#[tokio::test(flavor = "multi_thread")]
async fn send_to_session_delivers_across_projects_for_hot_idle_and_cold_targets() {
    let dir = tempfile::TempDir::new().unwrap();
    let project_a = dir.path().join("project-alpha");
    let project_b = dir.path().join("project-beta");
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();
    let a_dir = project_a.canonicalize().unwrap();
    let b_dir = project_b.canonicalize().unwrap();

    let seen: PeerSeen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = peer_recording_factory(Arc::clone(&seen));
    let mut cfg = test_config();
    cfg.workdir = a_dir.clone();
    let mut h = Harness::with_config_and_lead(cfg, factory, PERMISSION_TIMEOUT, false).await;
    h.peer_switch.store(true, Ordering::SeqCst);
    initialize(&mut h).await;
    register_project(&mut h, 10, &a_dir).await;
    register_project(&mut h, 11, &b_dir).await;

    let a_str = a_dir.to_string_lossy().to_string();
    let b_str = b_dir.to_string_lossy().to_string();

    // Sender in Project A with a fixed title (so the source prefix is exact).
    let started = rpc(&mut h, 20, "thread/start", json!({ "cwd": a_str })).await;
    let sender = started["result"]["thread_id"]
        .as_str()
        .expect("sender thread id")
        .to_string();
    let renamed = rpc(
        &mut h,
        21,
        "thread/rename",
        json!({ "threadId": sender.clone(), "title": "发送方" }),
    )
    .await;
    assert!(renamed.get("error").is_none(), "rename: {renamed}");

    // Hot-idle target in Project B.
    let started = rpc(&mut h, 22, "thread/start", json!({ "cwd": b_str.clone() })).await;
    let hot = started["result"]["thread_id"]
        .as_str()
        .expect("hot target id")
        .to_string();

    let res = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            hot.clone(),
            "热空闲消息".to_string(),
        )
        .await;
    assert_eq!(res.unwrap(), format!("消息已异步投递至会话 {hot}。"));

    let prefixed_hot = format!("[来自会话 {sender} | 发送方 @ project-alpha] 热空闲消息");
    let turn_started = h
        .read_matching(64, |v| {
            v.get("method").and_then(|m| m.as_str()) == Some("turn/started")
                && v["params"]["thread_id"] == json!(hot)
        })
        .await;
    let hot_turn_id = turn_started["params"]["turn_id"]
        .as_str()
        .expect("hot turn_id")
        .to_string();
    let running = h
        .read_matching(64, |v| {
            v["method"] == "thread/status/updated" && v["params"]["thread_id"] == json!(hot)
        })
        .await;
    assert_eq!(running["params"]["status"], "running");
    let item_started = h
        .read_matching(64, |v| {
            v["method"] == "item/started"
                && v["params"]["thread_id"] == json!(hot)
                && v["params"]["item"]["type"] == "userMessage"
        })
        .await;
    assert_eq!(
        item_started["params"]["item"]["id"].as_str(),
        Some(format!("user-{hot_turn_id}").as_str())
    );
    assert_eq!(
        item_started["params"]["item"]["text"].as_str(),
        Some(prefixed_hot.as_str())
    );
    let item_completed = h
        .read_matching(64, |v| {
            v["method"] == "item/completed"
                && v["params"]["thread_id"] == json!(hot)
                && v["params"]["item"]["type"] == "userMessage"
        })
        .await;
    assert_eq!(
        item_completed["params"]["item"]["id"].as_str(),
        Some(format!("user-{hot_turn_id}").as_str())
    );
    assert_eq!(
        item_completed["params"]["item"]["text"].as_str(),
        Some(prefixed_hot.as_str())
    );

    wait_for_lead_turn_to_settle(&b_dir, &hot, &[prefixed_hot.as_str()]).await;
    peer_wait_until_turn_released(&mut h, &hot).await;

    // Cold target in Project B: planted meta + prior history on disk, never
    // loaded into memory.
    let cold_id = "thread-peer-cold";
    let store_b = crate::thread_store::ThreadStore::new(&b_dir);
    store_b
        .create(&peer_meta(cold_id, &b_dir, Some("冷会话"), 50))
        .unwrap();
    let prior_user = yi_agent_core::Message {
        role: yi_agent_core::Role::User,
        content: vec![yi_agent_core::ContentBlock::Text("旧的历史".into())],
    };
    let prior_assistant = yi_agent_core::Message {
        role: yi_agent_core::Role::Assistant,
        content: vec![yi_agent_core::ContentBlock::Text("旧回复".into())],
    };
    store_b
        .append_turn(
            cold_id,
            &crate::thread_store::TurnLine::Turn {
                items: vec![
                    crate::protocol::Item::UserMessage {
                        id: "user-old".into(),
                        text: "旧的历史".into(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        links: Vec::new(),
                    },
                    crate::protocol::Item::AgentMessage {
                        id: "agent-old".into(),
                        text: "旧回复".into(),
                    },
                ],
                usage: None,
                usage_total: None,
                messages: vec![prior_user, prior_assistant],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    let res = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            cold_id.to_string(),
            "冷启动消息".to_string(),
        )
        .await;
    assert_eq!(res.unwrap(), format!("消息已异步投递至会话 {cold_id}。"));

    let prefixed_cold = format!("[来自会话 {sender} | 发送方 @ project-alpha] 冷启动消息");
    let turn_started = h
        .read_matching(64, |v| {
            v.get("method").and_then(|m| m.as_str()) == Some("turn/started")
                && v["params"]["thread_id"] == json!(cold_id)
        })
        .await;
    let cold_turn_id = turn_started["params"]["turn_id"]
        .as_str()
        .expect("cold turn_id")
        .to_string();
    let running = h
        .read_matching(64, |v| {
            v["method"] == "thread/status/updated" && v["params"]["thread_id"] == json!(cold_id)
        })
        .await;
    assert_eq!(running["params"]["status"], "running");
    let cold_item = h
        .read_matching(64, |v| {
            v["method"] == "item/started"
                && v["params"]["thread_id"] == json!(cold_id)
                && v["params"]["item"]["type"] == "userMessage"
        })
        .await;
    assert_eq!(
        cold_item["params"]["item"]["id"].as_str(),
        Some(format!("user-{cold_turn_id}").as_str())
    );
    assert_eq!(
        cold_item["params"]["item"]["text"].as_str(),
        Some(prefixed_cold.as_str())
    );

    wait_for_lead_turn_to_settle(&b_dir, cold_id, &["旧的历史", prefixed_cold.as_str()]).await;
    peer_wait_until_turn_released(&mut h, cold_id).await;

    // The cold wake must have restored prior history into the provider request
    // along with the new (prefixed) peer message.
    let captured = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let saw_prior_and_new = captured.iter().any(|messages| {
        let joined = messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                yi_agent_core::ContentBlock::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        joined.contains("旧的历史") && joined.contains(&prefixed_cold)
    });
    assert!(
        saw_prior_and_new,
        "cold wake must restore prior history and include the new peer message: {captured:?}"
    );

    h.shutdown().await;
}

/// Task 4 acceptance 4: a hot-running target receives a mid-turn interjection
/// (`turn/interjectionQueued`), and invalid targets (self, missing, lead,
/// kanban worktree) are rejected explicitly without starting any turn.
#[tokio::test(flavor = "multi_thread")]
async fn send_to_session_interjects_hot_running_target_and_rejects_invalid_targets() {
    let dir = tempfile::TempDir::new().unwrap();
    let project_a = dir.path().join("project-alpha");
    let project_b = dir.path().join("project-beta");
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();
    let a_dir = project_a.canonicalize().unwrap();
    let b_dir = project_b.canonicalize().unwrap();

    let provider = Arc::new(GatedToolProvider {
        conversation_calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut cfg = test_config();
    cfg.workdir = a_dir.clone();
    let mut h = Harness::with_config_and_lead(
        cfg,
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        false,
    )
    .await;
    h.peer_switch.store(true, Ordering::SeqCst);
    initialize(&mut h).await;
    register_project(&mut h, 10, &a_dir).await;
    register_project(&mut h, 11, &b_dir).await;

    let a_str = a_dir.to_string_lossy().to_string();
    let b_str = b_dir.to_string_lossy().to_string();

    let started = rpc(&mut h, 20, "thread/start", json!({ "cwd": a_str })).await;
    let sender = started["result"]["thread_id"]
        .as_str()
        .expect("sender thread id")
        .to_string();
    let started = rpc(&mut h, 22, "thread/start", json!({ "cwd": b_str })).await;
    let target = started["result"]["thread_id"]
        .as_str()
        .expect("target thread id")
        .to_string();

    // Start a user turn on the target and wait until its provider call is in
    // flight (active_turn_id = Some, driver blocked in the gated provider).
    let running_resp = rpc(
        &mut h,
        30,
        "turn/start",
        json!({
            "threadId": target.clone(),
            "input": [{ "type": "text", "text": "自己先忙" }]
        }),
    )
    .await;
    assert!(
        running_resp.get("error").is_none(),
        "target turn must start: {running_resp}"
    );
    let running_turn_id = running_resp["result"]["turn_id"]
        .as_str()
        .expect("running turn id")
        .to_string();
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the running turn must reach the provider");

    let res = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            target.clone(),
            "运行中插话".to_string(),
        )
        .await;
    assert_eq!(res.unwrap(), format!("消息已异步投递至会话 {target}。"));

    let queued = read_notification(&mut h, "turn/interjectionQueued").await;
    let prefixed_running = format!("[来自会话 {sender} @ project-alpha] 运行中插话");
    assert_eq!(queued["params"]["thread_id"], json!(target));
    assert_eq!(queued["params"]["turn_id"], json!(running_turn_id));
    assert_eq!(queued["params"]["text"], json!(prefixed_running));
    assert!(
        queued["params"]["interjection_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the queued frame must carry its interjection id: {queued}"
    );

    // Let the target turn finish and return to idle.
    provider.release.notify_one();
    peer_wait_until_turn_released(&mut h, &target).await;
    drain_quiet(&mut h, Duration::from_millis(200)).await;

    // Invalid targets: self, missing, lead, kanban worktree.
    let err = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            sender.clone(),
            "自言自语".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, "不能向当前会话自身发送消息。");

    let missing = "thread-missing-peer";
    let err = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            missing.to_string(),
            "找不到".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, format!("未找到目标会话 {missing}。"));

    let store_b = crate::thread_store::ThreadStore::new(&b_dir);
    let (lead, _) = crate::lead::ensure_lead_meta(&store_b, &b_dir).expect("lead meta");
    let err = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            lead.thread_id.clone(),
            "给组长".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "目标会话是项目组长会话，请勿通过普通会话互聊通道发送。"
    );

    let mut card = peer_meta("thread-card-peer", &b_dir, Some("卡片"), 60);
    card.cwd = b_dir.join(".worktrees/kanban/card-1").display().to_string();
    store_b.create(&card).unwrap();
    let err = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            "thread-card-peer".to_string(),
            "给卡片".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, "目标会话是看板卡片会话，禁止直接发送消息。");

    let err = h
        .peer_inbox
        .send_and_wait(
            sender.clone(),
            a_dir.clone(),
            target.clone(),
            "   ".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, "消息内容不能为空。");

    // None of the rejected sends may start a turn.
    let mut stray = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match h.try_read_value(deadline - now).await {
            Some(v) => stray.push(v),
            None => break,
        }
    }
    assert!(
        stray
            .iter()
            .all(|v| { v.get("method").and_then(|m| m.as_str()) != Some("turn/started") }),
        "rejected peer sends must not start turns: {stray:?}"
    );

    h.shutdown().await;
}

/// Task 4 acceptance 5: alternating A->B and B->A delivers are capped at six
/// continuous automatic exchanges; a user turn resets the pair counter; and
/// flipping the live gate off rejects immediately.
#[tokio::test(flavor = "multi_thread")]
async fn peer_exchange_guard_blocks_after_six_and_resets_on_user_turn() {
    let dir = tempfile::TempDir::new().unwrap();
    let project_a = dir.path().join("project-alpha");
    let project_b = dir.path().join("project-beta");
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();
    let a_dir = project_a.canonicalize().unwrap();
    let b_dir = project_b.canonicalize().unwrap();

    let mut cfg = test_config();
    cfg.workdir = a_dir.clone();
    let mut h = Harness::with_cfg_and_peer_flag(cfg, true).await;
    initialize(&mut h).await;
    register_project(&mut h, 10, &a_dir).await;
    register_project(&mut h, 11, &b_dir).await;

    let a_str = a_dir.to_string_lossy().to_string();
    let b_str = b_dir.to_string_lossy().to_string();

    let started = rpc(&mut h, 20, "thread/start", json!({ "cwd": a_str })).await;
    let a_id = started["result"]["thread_id"]
        .as_str()
        .expect("thread A id")
        .to_string();
    let started = rpc(&mut h, 21, "thread/start", json!({ "cwd": b_str })).await;
    let b_id = started["result"]["thread_id"]
        .as_str()
        .expect("thread B id")
        .to_string();

    // Fixed titles avoid async title-generation races during the loop.
    for (id, title, req_id) in [(&a_id, "会话甲", 22u64), (&b_id, "会话乙", 23u64)] {
        let renamed = rpc(
            &mut h,
            req_id,
            "thread/rename",
            json!({ "threadId": id.clone(), "title": title }),
        )
        .await;
        assert!(renamed.get("error").is_none(), "rename: {renamed}");
    }

    for i in 1..=6 {
        let (from, from_cwd, to, to_cwd, text) = if i % 2 == 1 {
            (
                a_id.clone(),
                a_dir.clone(),
                b_id.clone(),
                b_dir.clone(),
                format!("自动往返第{i}条"),
            )
        } else {
            (
                b_id.clone(),
                b_dir.clone(),
                a_id.clone(),
                a_dir.clone(),
                format!("自动往返第{i}条"),
            )
        };
        let res = h
            .peer_inbox
            .send_and_wait(from, from_cwd, to.clone(), text.clone())
            .await;
        assert_eq!(
            res.unwrap(),
            format!("消息已异步投递至会话 {to}。"),
            "exchange {i} must be accepted"
        );
        wait_for_lead_turn_to_settle(&to_cwd, &to, &[text.as_str()]).await;
        peer_wait_until_turn_released(&mut h, &to).await;
    }

    let err = h
        .peer_inbox
        .send_and_wait(
            a_id.clone(),
            a_dir.clone(),
            b_id.clone(),
            "第七次".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        format!(
            "已达到与会话 {b_id} 的连续自动交互上限（6 次），为防止循环已暂停自动投递，请等待用户介入。"
        )
    );

    // A user turn in A resets the pair counter, allowing delivery again.
    let user = rpc(
        &mut h,
        50,
        "turn/start",
        json!({
            "threadId": a_id.clone(),
            "input": [{ "type": "text", "text": "用户介入" }]
        }),
    )
    .await;
    assert!(user.get("error").is_none(), "user turn must start: {user}");
    wait_for_lead_turn_to_settle(&a_dir, &a_id, &["用户介入"]).await;
    peer_wait_until_turn_released(&mut h, &a_id).await;

    let res = h
        .peer_inbox
        .send_and_wait(
            a_id.clone(),
            a_dir.clone(),
            b_id.clone(),
            "重置后一条".to_string(),
        )
        .await;
    assert_eq!(res.unwrap(), format!("消息已异步投递至会话 {b_id}。"));
    wait_for_lead_turn_to_settle(&b_dir, &b_id, &["重置后一条"]).await;
    peer_wait_until_turn_released(&mut h, &b_id).await;

    // Flipping the live gate off takes effect immediately.
    h.peer_switch.store(false, Ordering::SeqCst);
    let err = h
        .peer_inbox
        .send_and_wait(
            a_id.clone(),
            a_dir.clone(),
            b_id.clone(),
            "关闭后".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, "会话互聊实验功能未开启。");

    h.shutdown().await;
}
