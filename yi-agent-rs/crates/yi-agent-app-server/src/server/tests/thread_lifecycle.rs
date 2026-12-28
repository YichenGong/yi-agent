use super::*;

/// Mark this conversation's project as having no usable runtime.
///
/// The bring-up is embedded-only now, so a degraded attach is induced exactly the
/// way a real one degrades: the project runtime cannot be brought up and the
/// attempt is cached as a non-retryable failure for this cwd. The error shows up
/// in the conversation's delegation status, which is what these tests assert on.
fn install_refused_desktop_authority(h: &Harness) {
    install_refused_project_runtime(h, &h.workdir);
}

/// Same, for an explicit project directory (used before any thread exists).
fn install_refused_project_runtime(h: &Harness, workdir: &std::path::Path) {
    h.runtimes.lock().unwrap().insert(
        crate::server::project_key(workdir),
        Err(yi_agent_subagent::attach::AttachFailure::new(
            "fixture",
            "fixture root preparation refused",
        )),
    );
}

/// Clear the induced failure so the next attach can succeed against the fixture
/// daemon that is really there.
fn clear_refused_project_runtime(h: &Harness, workdir: &std::path::Path) {
    h.runtimes
        .lock()
        .unwrap()
        .remove(&crate::server::project_key(workdir));
}

/// Collect frames until the response with `id` arrives.
///
/// Both `thread/start` and `thread/resume` write every notification for this
/// request *before* its response (`thread/started`, then any delegation warning,
/// then the response), so stopping at the response captures the whole exchange
/// without guessing a frame count. The deadline is the harness's own event wait:
/// under a full-suite run the attach can take a while, so a short idle timeout
/// would abort the pump before the first frame was even written.
async fn pump_until_response(h: &mut Harness, id: u64) -> Vec<serde_json::Value> {
    let deadline = std::time::Instant::now() + EVENT_WAIT;
    let mut frames = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "no response for id {id} within the event wait: {frames:?}"
        );
        let frame = tokio::time::timeout(remaining, h.read_value())
            .await
            .unwrap_or_else(|_| {
                panic!("no response for id {id} within the event wait: {frames:?}")
            });
        let answered = frame.get("id") == Some(&serde_json::json!(id));
        frames.push(frame);
        if answered {
            return frames;
        }
    }
}

fn method_of(frame: &serde_json::Value) -> Option<&str> {
    frame.get("method").and_then(|m| m.as_str())
}

fn index_of(frames: &[serde_json::Value], want: &str) -> Option<usize> {
    frames.iter().position(|f| method_of(f) == Some(want))
}

/// A conversation whose attach failed still opens, and says why.
///
/// This is the whole contract of the decoupling: a desktop that promised managed
/// delegation no longer gets a refused request it can only retry into the same
/// closed daemon. The conversation is registered, persisted, and announced
/// normally; the missing capability travels as its own notification, carrying the
/// daemon's real reason so the user can act on it.
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_succeeds_and_emits_delegation_warning_when_managed_attach_fails() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    install_refused_desktop_authority(&h);
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;

    let frames = pump_until_response(&mut h, 2).await;
    let response = frames
        .iter()
        .find(|f| f.get("id") == Some(&serde_json::json!(2)))
        .unwrap_or_else(|| panic!("thread/start must answer: {frames:?}"));
    assert!(
        response.get("error").is_none(),
        "a degraded managed attach must open the conversation, not refuse it: {response}"
    );
    let thread_id = response["result"]["thread_id"]
        .as_str()
        .expect("a successful thread/start must carry the thread id")
        .to_string();

    assert!(
        index_of(&frames, "thread/started").is_some(),
        "the conversation must still be announced: {frames:?}"
    );
    let warning_at = index_of(&frames, "thread/delegationStatus/updated")
        .unwrap_or_else(|| panic!("a degraded attach must announce itself: {frames:?}"));
    assert!(
        index_of(&frames, "thread/started").unwrap() < warning_at,
        "the warning must follow thread/started, or a client shows 'ready' first: {frames:?}"
    );
    let warning = &frames[warning_at]["params"];
    assert_eq!(warning["thread_id"], serde_json::json!(thread_id));
    assert_eq!(
        warning["turn_id"], "",
        "this is a fact about the conversation, not about a turn"
    );
    assert_eq!(warning["ready"], false);
    assert_eq!(warning["failure"]["code"], "unavailable");
    let reason = warning["failure"]["reason"]
        .as_str()
        .expect("the warning must carry a reason");
    assert!(
        reason.contains("fixture root preparation refused"),
        "the reason must be the attach cause itself, not a fixed sentence: {reason}"
    );

    // Registered and persisted: a warning is not a half-open conversation.
    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"thread/list","params":{}}"#)
        .await;
    let listed = read_response(&mut h, 3).await;
    let listed_ids: Vec<&str> = listed["result"]["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|t| {
            ["thread_id", "threadId"]
                .iter()
                .filter_map(|key| t.get(*key).and_then(|v| v.as_str()))
        })
        .collect();
    assert!(
        listed_ids.contains(&thread_id.as_str()),
        "the opened conversation must be in thread/list: {listed}"
    );
    let persisted = crate::thread_store::ThreadStore::new(dir.path())
        .load(&thread_id)
        .expect("load must not fail");
    assert!(
        persisted.is_some(),
        "the opened conversation must be persisted, or it vanishes on restart"
    );
    h.shutdown().await;
}

/// The same contract on `thread/resume`: history still replays, and the warning
/// follows `thread/started`.
#[tokio::test(flavor = "multi_thread")]
async fn thread_resume_succeeds_and_emits_delegation_warning_when_managed_attach_fails() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let tid = read_thread_start_response(&mut h, 2).await;

    // One persisted turn, so the replay has something real to prove.
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"remember me"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if method_of(&v) == Some("turn/completed") {
            break;
        }
    }

    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: h.resident_dir.path().join("unused.sock"),
            workspace_root: h.resident_dir.path().into(),
            session_id: "old-session".into(),
            task_id: "old-root".into(),
            capability: "fixture-message-capability".into(),
        },
    );
    let old_root = ThreadRoot::new(binding, &tid, h.resident_dir.path().into(), vec![]);
    h.thread_roots
        .lock()
        .unwrap()
        .insert(tid.clone(), Arc::clone(&old_root));
    install_refused_desktop_authority(&h);

    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{
            "threadId":tid,"historyFirst":true,"historyToken":"degraded-resume"
        }})
        .to_string(),
    )
    .await;

    let frames = pump_until_response(&mut h, 4).await;
    let response = frames
        .iter()
        .find(|f| f.get("id") == Some(&serde_json::json!(4)))
        .unwrap_or_else(|| panic!("thread/resume must answer: {frames:?}"));
    assert!(
        response.get("error").is_none(),
        "a degraded managed resume must re-open the conversation: {response}"
    );
    assert_eq!(response["result"]["thread_id"], serde_json::json!(tid));

    let history_ready = frames
        .iter()
        .find(|f| method_of(f) == Some("thread/historyReady"))
        .unwrap_or_else(|| panic!("readable history must still be announced: {frames:?}"));
    assert_eq!(
        history_ready["params"]["request_token"], "degraded-resume",
        "the history grant must belong to this request"
    );
    assert!(
        frames.iter().any(
            |f| f.get("method").and_then(|m| m.as_str()) == Some("item/completed")
                || f.get("method").and_then(|m| m.as_str()) == Some("items/completed")
        ),
        "the replayed transcript must still arrive: {frames:?}"
    );

    let started_at = index_of(&frames, "thread/started")
        .unwrap_or_else(|| panic!("thread/started must be delivered: {frames:?}"));
    let warning_at = index_of(&frames, "thread/delegationStatus/updated")
        .unwrap_or_else(|| panic!("a degraded resume must announce itself: {frames:?}"));
    assert!(
        started_at < warning_at,
        "the warning must follow thread/started: {frames:?}"
    );
    let warning = &frames[warning_at]["params"];
    assert_eq!(warning["thread_id"], serde_json::json!(tid));
    assert_eq!(warning["turn_id"], "");
    assert_eq!(warning["ready"], false);
    assert_eq!(warning["failure"]["code"], "unavailable");
    assert!(
        warning["failure"]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("fixture root preparation refused")),
        "the reason must name the attach cause: {warning}"
    );
    h.shutdown().await;
}

// ---------------------------------------------------------------------------
// Per-turn root reattachment (backend D2).
//
// A conversation whose attach failed at `thread/start` opens degraded on
// purpose -- the decoupling promise. But it then has no root for the rest of the
// process, so every turn announces the same generic sentence. These two tests
// pin the two halves of the fix: the next turn retries the attach and recovers
// as soon as the cause is gone, and while it is still gone the reported reason
// is the real cause rather than the sentence that hides it.
// ---------------------------------------------------------------------------

/// Records the tool names each *conversation* request carried.
///
/// Title generation runs concurrently after a turn and mounts no tools; counting
/// it would let `rounds.last()` land on a toolless request and make "this turn
/// had `spawn_agent`" fail for the wrong reason.
struct ReattachToolProbe {
    rounds: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
}

#[async_trait]
impl yi_agent_core::Provider for ReattachToolProbe {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(Box::pin(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("t".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])));
        }
        self.rounds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(req.tools.iter().map(|t| t.name.clone()).collect());
        Ok(Box::pin(futures::stream::iter(vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("ok".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ])))
    }
}

/// Start a degraded conversation and return its id plus the frames that opened it.
async fn start_degraded_thread(h: &mut Harness) -> (String, Vec<serde_json::Value>) {
    initialize(h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let frames = pump_until_response(h, 2).await;
    let response = frames
        .iter()
        .find(|f| f.get("id") == Some(&serde_json::json!(2)))
        .unwrap_or_else(|| panic!("thread/start must answer: {frames:?}"));
    assert!(
        response.get("error").is_none(),
        "a degraded managed attach must open the conversation: {response}"
    );
    let tid = response["result"]["thread_id"]
        .as_str()
        .expect("a successful thread/start carries the thread id")
        .to_string();
    (tid, frames)
}

/// Run one turn and collect the delegation announcement it made for itself.
///
/// Returns `(announcement, frames)`: a turn whose delegation root is missing still
/// runs and completes, so every frame up to `turn/completed` is this turn's.
async fn run_turn_collecting_delegation(
    h: &mut Harness,
    tid: &str,
    id: u64,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"go"}}]}}}}"#
    ))
    .await;
    let deadline = std::time::Instant::now() + EVENT_WAIT;
    let mut frames: Vec<serde_json::Value> = Vec::new();
    let mut announced: Option<serde_json::Value> = None;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "no turn/completed within the event wait: {frames:?}"
        );
        let frame = tokio::time::timeout(remaining, h.read_value())
            .await
            .unwrap_or_else(|_| panic!("no turn/completed within the event wait: {frames:?}"));
        let method = method_of(&frame).map(str::to_string);
        let done = method.as_deref() == Some("turn/completed");
        if method.as_deref() == Some("thread/delegationStatus/updated") {
            // The per-turn announcement names a turn; the conversation-level one
            // (from `thread/start`) has an empty `turn_id`.
            if frame["params"]["turn_id"]
                .as_str()
                .is_some_and(|turn| !turn.is_empty())
            {
                announced = Some(frame["params"].clone());
            }
        }
        frames.push(frame);
        if done {
            break;
        }
    }
    let announced = announced
        .unwrap_or_else(|| panic!("every turn announces its delegation state: {frames:?}"));
    (announced, frames)
}

/// Run one more turn on an already-used conversation, retrying a back-to-back
/// refusal.
///
/// The server refuses `turn/start` with "turn already in progress" until it
/// clears `active_turn_id`, and that can happen after `turn/completed` is
/// broadcast. Any test that starts turns on one conversation in sequence has to
/// retry, which is why `session_delegation_lifecycle_app_server_prepares_every_turn`
/// does the same. Retrying is the honest way to express "the previous turn is
/// over" rather than guessing at the order of two independent events.
async fn run_followup_turn_collecting_delegation(
    h: &mut Harness,
    tid: &str,
    id: u64,
) -> serde_json::Value {
    for attempt in 0..100 {
        h.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"again"}}]}}}}"#
        ))
        .await;
        // Read up to the answer, remembering whether it was a refusal.
        let mut accepted_or_refused: Option<bool> = None;
        let mut announced: Option<serde_json::Value> = None;
        let deadline = std::time::Instant::now() + EVENT_WAIT;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "turn {id} never answered and never completed"
            );
            let frame = tokio::time::timeout(remaining, h.read_value())
                .await
                .unwrap_or_else(|_| panic!("turn {id} never answered and never completed"));
            if frame.get("id") == Some(&serde_json::json!(id)) {
                let accepted = frame.get("error").is_none();
                accepted_or_refused = Some(accepted);
                // A refused turn emits no turn/completed: it never started, so there
                // is nothing to finish. Stop reading as soon as the answer is known.
                if !accepted {
                    break;
                }
            }
            if method_of(&frame) == Some("thread/delegationStatus/updated")
                && frame["params"]["turn_id"]
                    .as_str()
                    .is_some_and(|turn| !turn.is_empty())
            {
                announced = Some(frame["params"].clone());
            }
            if method_of(&frame) == Some("turn/completed") {
                break;
            }
        }
        match accepted_or_refused {
            Some(true) => {
                return announced
                    .unwrap_or_else(|| panic!("an accepted turn announces its delegation state"));
            }
            Some(false) => {
                assert!(attempt < 99, "turn {id} was never accepted");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            None => panic!("turn {id} completed without answering"),
        }
    }
    unreachable!("the loop either returns or asserts")
}

/// A conversation that could not attach at `thread/start` recovers on the next
/// turn, as soon as the cause is gone -- not on the next process launch.
///
/// This is the whole point of retrying per turn: the desktop shell registers its
/// lease while the sidecar attaches, so the first conversation of a fresh launch
/// can lose that race. A driver that only tried once kept `foreground_root = None`
/// for the life of the process, and every turn said "this conversation has no
/// delegation root" no matter how healthy the daemon became.
#[tokio::test(flavor = "multi_thread")]
async fn degraded_thread_reattaches_delegation_root_on_next_turn_when_runtime_recovers() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let rounds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe = Arc::clone(&rounds);
    let mut h = Harness::with_config(
        cfg,
        move |session, cwd, mode, ctx| {
            build_test_agent_with_provider(
                Arc::new(ReattachToolProbe {
                    rounds: Arc::clone(&probe),
                }),
                session,
                cwd,
                mode,
                ctx,
            )
        },
        PERMISSION_TIMEOUT,
    );
    install_refused_desktop_authority(&h);
    let (tid, frames) = start_degraded_thread(&mut h).await;

    // The start is degraded, and says so about the conversation, not a turn.
    let warning_at = index_of(&frames, "thread/delegationStatus/updated")
        .unwrap_or_else(|| panic!("a degraded start must announce itself: {frames:?}"));
    assert_eq!(
        frames[warning_at]["params"]["ready"],
        serde_json::json!(false),
        "the start must open degraded: {frames:?}"
    );
    assert!(
        !h.thread_roots.lock().unwrap().contains_key(&tid),
        "a degraded start must not publish a root it could not attach"
    );

    // The cause is gone before the next turn, in the shape the real healing takes:
    // the shell's authority is no longer the one that refuses. The retry reads the
    // slot *now* rather than a snapshot taken when the driver was spawned -- that
    // is the whole reason the snapshot is not captured up front -- so the next
    // attach runs unmanaged, against the fixture daemon that is really there.
    clear_refused_project_runtime(&h, dir.path());

    let (announced, _) = run_turn_collecting_delegation(&mut h, &tid, 3).await;
    assert_eq!(
        announced["ready"],
        serde_json::json!(true),
        "the turn that heals the conversation must announce a ready delegation: {announced}"
    );
    assert!(
        announced["failure"].is_null(),
        "a reattached turn carries no failure: {announced}"
    );
    assert!(
        h.thread_roots.lock().unwrap().contains_key(&tid),
        "a successful reattach must publish the conversation's root"
    );
    let last_round = rounds
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .last()
        .cloned()
        .expect("the turn must have reached the provider");
    assert!(
        last_round.iter().any(|name| name == "spawn_agent"),
        "the reattached turn's registry must offer spawn_agent, got {last_round:?}"
    );

    // A healed conversation stays healed. Making the cause bad again is what makes
    // this decisive: a driver that re-ran the attach would consume the refusal here
    // and drop back to `ready: false`, while a conversation that already holds a
    // root never asks again.
    install_refused_desktop_authority(&h);
    let healed = run_followup_turn_collecting_delegation(&mut h, &tid, 5).await;
    assert_eq!(
        healed["ready"],
        serde_json::json!(true),
        "a healed conversation must not re-derive a delegation it already has: {healed}"
    );
    assert!(
        healed["failure"].is_null(),
        "a healed conversation carries no failure on later turns: {healed}"
    );
    let healed_round = rounds
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .last()
        .cloned()
        .expect("the follow-up turn must have reached the provider");
    assert!(
        healed_round.iter().any(|name| name == "spawn_agent"),
        "a healed conversation keeps offering spawn_agent, got {healed_round:?}"
    );
    h.shutdown().await;
}

/// A conversation that still cannot attach keeps running, and the reason it
/// reports is the real one -- never the sentence that hides it.
///
/// `"this conversation has no delegation root"` is the fallback for a driver that
/// has no root *and no way to ask for one*. Reporting it for a conversation whose
/// reattach just failed with "the guardian refused" throws away the only fact the
/// user can act on.
#[tokio::test(flavor = "multi_thread")]
async fn degraded_thread_reports_real_reattach_cause_when_runtime_still_unavailable() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    // Left refused for the whole test: the attach cannot succeed on any turn.
    install_refused_desktop_authority(&h);
    let (tid, _) = start_degraded_thread(&mut h).await;

    let (announced, frames) = run_turn_collecting_delegation(&mut h, &tid, 3).await;
    assert!(
        frames
            .iter()
            .any(|f| method_of(f) == Some("turn/completed")),
        "a conversation without delegation must still complete its turn: {frames:?}"
    );
    assert_eq!(
        announced["ready"],
        serde_json::json!(false),
        "an unreattached turn is not ready: {announced}"
    );
    assert_eq!(announced["failure"]["code"], "unavailable");
    let reason = announced["failure"]["reason"]
        .as_str()
        .expect("the announcement must carry a reason");
    assert!(
        !reason.contains("this conversation has no delegation root"),
        "the reason must be the real attach cause, not the generic sentence: {reason}"
    );
    assert!(
        reason.starts_with("subagent runtime unavailable:")
            || reason.starts_with("subagent root could not attach:"),
        "the reason must name the failing attach stage: {reason}"
    );
    assert!(
        reason.contains("fixture root preparation refused"),
        "the reason must carry the underlying cause verbatim: {reason}"
    );
    assert!(
        !h.thread_roots.lock().unwrap().contains_key(&tid),
        "a failed reattach must not publish a root"
    );
    h.shutdown().await;
}

/// 新建会话时，`show_git_diff` 的默认基准必须落在**本会话的起点**上。
///
/// 只有走真实 `thread/start` 才验得出：起点在 `start_thread_core` 里取（那时
/// meta 尚未落盘），若 `attach_delegation` 反过来去读盘拿锚点，读到的永远是
/// `None`——工具默认基准就落到默认分支候选链（`local-default`），与它自己
/// `description()` 的承诺不符，也和 refresh 路径（用真锚点）分叉。断言
/// `baseKind == "session"` 正是钉住「先取起点、再交给工具」这个次序。
#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_anchors_the_default_diff_to_its_starting_commit() {
    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    // 一次提交之后再改文件：会话起点应是那次提交，而不是「仅工作区」。
    std::fs::write(dir.path().join("a.txt"), "x\n").unwrap();
    for args in [vec!["add", "."], vec!["commit", "-q", "-m", "add a"]] {
        assert!(
            std::process::Command::new("git")
                .args(&args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let head = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_git_diff_tool_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"show me"}}]}}}}"#
    ))
    .await;
    // 等这一轮收尾：工具跑完，帧已由 watcher 落表。帧的落表是另一条任务，
    // 故按 id 收敛 + 轮询，不假设「一旦 turn/completed 就一定已落表」。
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let frame = loop {
        if let Some(frame) = h.view_frames.lock().await.get(&tid).cloned() {
            break frame;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the tool must have filed a frame for this session"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        frame.base_kind, "session",
        "a fresh session's default base must be its starting commit, not a candidate branch: {frame:?}"
    );
    assert_eq!(
        frame.base.as_deref(),
        Some(head.as_str()),
        "the base must be the sha captured when the session started: {frame:?}"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_start_emits_thread_started_and_responds() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;

    let mut notif = None;
    let mut resp = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/started") {
            notif = Some(v);
        } else if v.get("id") == Some(&serde_json::json!(2)) {
            resp = Some(v);
        }
        if notif.is_some() && resp.is_some() {
            break;
        }
    }

    let notif = notif.expect("expected a thread/started notification");
    let resp = resp.expect("expected a thread/start response");
    let notif_thread_id = notif["params"]["thread_id"]
        .as_str()
        .expect("notification thread_id must be a string");
    assert!(!notif_thread_id.is_empty(), "thread_id must be non-empty");
    assert_eq!(notif["params"]["model"], "test-model");
    assert_eq!(resp["result"]["thread_id"], notif_thread_id);
    assert_eq!(resp["result"]["model"], "test-model");
    h.shutdown().await;
}

/// `thread_cwd` 的两条解析路径（控制器裁定 2）+ 落空：
/// - 内存里的会话直接给 `Session.cwd`；
/// - 冷 thread 按全局索引定位其 store，再由 `<cwd>/.yi-agent/threads` 上溯两级；
/// - 两处都没有 → `None`。
#[tokio::test(flavor = "multi_thread")]
async fn thread_cwd_prefers_memory_then_the_index() {
    let warm = tempfile::TempDir::new().unwrap();
    let cold = tempfile::TempDir::new().unwrap();
    let cfg = default_config();

    // 内存路径：`threads` 里有该 id，工作区取自 `Session.cwd`。
    let (prompt_tx, _prompt_rx) = mpsc::channel(1);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel(1);
    let (interject_tx, _interject_rx) = mpsc::channel(1);
    let (session_tx, _session_rx) = mpsc::channel(1);
    let mut threads: HashMap<String, ThreadSession> = HashMap::new();
    threads.insert(
        "warm".to_string(),
        ThreadSession {
            thread_id: "warm".to_string(),
            cwd: warm.path().to_string_lossy().to_string(),
            model: "test".to_string(),
            active_turn_id: None,
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            side_source: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            detected_urls: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            prompt_tx,
            interrupt_tx,
            interject_tx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_tx,
            store: Arc::new(crate::thread_store::ThreadStore::new(warm.path())),
            status: Arc::new(StdMutex::new(ThreadStatus::Idle)),
            subagent_tx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).0,
            writer_lock: None,
            live_session: None,
            context_inspector: crate::session::empty_context_inspector(),
        },
    );

    // 冷 thread：store 在磁盘上，但它不在 `threads` 里。
    let cold_store = crate::thread_store::ThreadStore::new(cold.path());
    cold_store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: "cold".to_string(),
            cwd: cold.path().to_string_lossy().to_string(),
            model: "test".to_string(),
            created_at: 0,
            updated_at: 0,
            title: None,
            permission_mode: crate::thread_store::ThreadMode::Normal,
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
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();
    // 全局索引指向该工作区（canonicalize 以对齐真实写入的路径形态）。
    let index_dir = tempfile::TempDir::new().unwrap();
    let workspaces = WorkspaceIndex::new(index_dir.path().join("workspaces.json"));
    workspaces
        .add(&cold.path().canonicalize().unwrap())
        .unwrap();

    assert_eq!(
        thread_cwd(&threads, &workspaces, &cfg, "warm"),
        Some(warm.path().to_path_buf()),
        "an in-memory thread must resolve from its own session cwd"
    );
    assert_eq!(
        thread_cwd(&threads, &workspaces, &cfg, "cold"),
        Some(cold.path().canonicalize().unwrap()),
        "a cold thread must resolve from the store's root, two levels up"
    );
    assert_eq!(
        thread_cwd(&threads, &workspaces, &cfg, "ghost"),
        None,
        "a thread with neither an in-memory session nor an index entry is unknown"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_start_allocates_uuid_id_and_writes_meta() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);

    let tid = start_thread(&mut h).await;
    let uuid_part = tid
        .strip_prefix("thread-")
        .unwrap_or_else(|| panic!("expected thread-<uuid>, got {tid}"));
    assert!(
        uuid_part.parse::<uuid::Uuid>().is_ok(),
        "suffix must be a uuid: {tid}"
    );

    // 通过 store API 读取,锁住落盘内容(不依赖文件布局细节)。
    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("thread/start must persist meta");
    assert_eq!(loaded.meta.thread_id, tid);
    assert_eq!(loaded.meta.model, "test-model");
    assert_eq!(loaded.meta.cwd, dir.path().display().to_string());
    assert!(loaded.meta.title.is_none(), "title starts empty");
    assert!(loaded.items.is_empty(), "no turns yet");

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_start_with_cwd_writes_meta_cwd() {
    // 全局 workdir 与显式 cwd 指向不同目录:用于区分「按 thread 的 cwd 路由」
    // 与旧的「一律写全局 workdir」行为。
    let global = tempfile::TempDir::new().unwrap();
    let target = tempfile::TempDir::new().unwrap();
    let w = global.path().canonicalize().unwrap();
    let c = target.path().canonicalize().unwrap();

    let mut cfg = test_config();
    cfg.workdir = w.clone();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let req = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"thread/start",
        "params":{ "cwd": c.to_string_lossy() }});
    h.send(&req.to_string()).await;

    let mut resp = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(2)) {
            resp = Some(v);
            break;
        }
    }
    let resp = resp.expect("thread/start response");
    assert_eq!(
        resp["result"]["cwd"].as_str().unwrap(),
        c.to_string_lossy().to_string()
    );
    let thread_id = resp["result"]["thread_id"].as_str().unwrap().to_string();

    let store = crate::thread_store::ThreadStore::new(&c);
    let metas = store.list().unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].cwd, c.to_string_lossy().to_string());
    assert!(
        !crate::thread_store::ThreadStore::new(&w).exists(&thread_id),
        "thread must not leak into the global workdir store"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_start_with_bad_cwd_returns_invalid_params() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    let req = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"thread/start",
        "params":{ "cwd": "/nonexistent/definitely/not/here" }});
    h.send(&req.to_string()).await;
    let v = h.read_value().await;
    assert_eq!(v["error"]["code"], -32602);
    h.shutdown().await;
}

/// 索引键必须规范化为 canonical,与 `workspace/remove` 的规范化对齐:否则符号
/// 链接形式的缺省 cwd 会以非 canonical 形式进索引,后续 remove 静默 no-op。
/// 用符号链接制造 `canonical != raw`,确保本测试确实覆盖该回归面。
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_default_cwd_indexes_canonical_path() {
    let real = tempfile::TempDir::new().unwrap();
    let link_parent = tempfile::TempDir::new().unwrap();
    let link = link_parent.path().join("linked");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();

    let raw = link.to_string_lossy().to_string();
    let canonical = link.canonicalize().unwrap();
    assert_ne!(
        raw,
        canonical.to_string_lossy().to_string(),
        "symlink must be non-canonical for this test to be meaningful"
    );

    let mut cfg = test_config();
    cfg.workdir = link.clone();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // 不带 cwd → 走缺省 cfg.workdir(即符号链接路径)。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let _tid = read_thread_start_response(&mut h, 2).await;

    h.send(r#"{"jsonrpc":"2.0","id":3,"method":"workspace/list","params":{}}"#)
        .await;
    let mut listed = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(3)) {
            listed = Some(v);
            break;
        }
    }
    let v = listed.expect("workspace/list must respond");
    let path = v["result"]["workspaces"][0]["path"]
        .as_str()
        .expect("index must contain the default cwd");
    let recanon = Path::new(path)
        .canonicalize()
        .expect("indexed path must be canonicalizable");
    assert_eq!(
        recanon.to_string_lossy(),
        path,
        "index entry must already be canonical: {path}"
    );
    h.shutdown().await;
}

/// Design §11 的头号风险是「cwd 传递正确」:agent 工厂必须拿到该 thread 的 cwd,
/// 而非全局 workdir。用记录型工厂把实参钉死。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_factory_receives_thread_cwd() {
    let target = tempfile::TempDir::new().unwrap();
    let c = target.path().canonicalize().unwrap();

    let seen: Arc<std::sync::Mutex<Vec<std::path::PathBuf>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_factory = Arc::clone(&seen);
    let build = move |session: Option<yi_agent_core::Session>,
                      cwd: &std::path::Path,
                      mode: crate::thread_store::ThreadMode,
                      ctx: &crate::server::SessionAssembleContext| {
        seen_factory.lock().unwrap().push(cwd.to_path_buf());
        build_test_agent(session, cwd, mode, ctx)
    };
    let mut h = Harness::with_factory(build, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let req = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"thread/start",
        "params":{ "cwd": c.to_string_lossy() }});
    h.send(&req.to_string()).await;
    let _tid = read_thread_start_response(&mut h, 2).await;

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![c.clone()],
        "agent factory must receive the thread's canonical cwd"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_resume_replays_history_and_restores_context() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let seen: Arc<std::sync::Mutex<Vec<usize>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_factory = Arc::clone(&seen);
    let build = move |session: Option<yi_agent_core::Session>,
                      _cwd: &std::path::Path,
                      _mode: crate::thread_store::ThreadMode,
                      _ctx: &crate::server::SessionAssembleContext| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(RecordingProvider {
            seen: Arc::clone(&seen_factory),
        });
        let config = yi_agent_core::AgentConfig::default();
        let mut agent = yi_agent_core::Agent::new(
            provider.clone(),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        );
        apply_session(&mut agent, session);
        Ok(BuiltAgent {
            agent,
            provider,
            config,
            decision_tx: None,
            decision_rx: None,
            catalog: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
        })
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // turn 1
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"first"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }

    // resume:期望 thread/started → item/completed(含 user + agent) → 响应
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut replayed: Vec<String> = Vec::new();
    let mut item_ids: Vec<String> = Vec::new();
    let mut resumed = false;
    for _ in 0..12 {
        let v = h.read_value().await;
        for it in replayed_items_of(&v) {
            replayed.push(
                serde_json::to_value(&it).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
            item_ids.push(item_id(&it).unwrap().to_string());
        }
        if v.get("id") == Some(&serde_json::json!(4)) {
            assert_eq!(v["result"]["thread_id"], tid);
            resumed = true;
            break;
        }
    }
    assert!(resumed, "thread/resume must respond");
    assert!(
        replayed.contains(&"userMessage".to_string()),
        "replay must include the user item: {replayed:?}"
    );
    assert!(
        replayed.contains(&"agentMessage".to_string()),
        "replay must include the agent item: {replayed:?}"
    );

    // turn 2:provider 应看到恢复后的完整上下文(user + assistant + 新 user)
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"second"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("item/completed") {
            item_ids.push(v["params"]["item"]["id"].as_str().unwrap().to_string());
        }
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }

    let counts = seen.lock().unwrap().clone();
    assert_eq!(
        counts,
        vec![1, 3],
        "resumed turn must carry prior context (user + assistant + new user): {counts:?}"
    );

    // 回归:resume 后新 turn 的 item id 不得与回放的历史 id 冲突,
    // 否则前端按 id upsert 会覆盖历史。
    let mut unique = item_ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        item_ids.len(),
        "item ids must be unique across replay + resumed turn: {item_ids:?}"
    );

    h.shutdown().await;
}

/// 长 thread 的 resume 必须回放**全部** items：这是「重启后长会话丢尾部」的
/// 回归测试。旧实现逐条 try_send,超过 256 格队列即静默丢帧,本测试必失败。
#[tokio::test(flavor = "multi_thread")]
async fn resume_replays_every_item_for_long_threads() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 直接向 store 落一轮含 600 个 item 的历史(远超 CLIENT_QUEUE=256)。
    let store = crate::thread_store::ThreadStore::new(dir.path());
    let total = 600usize;
    let items: Vec<crate::protocol::Item> = (0..total)
        .map(|i| crate::protocol::Item::AgentMessage {
            id: format!("item-{i}"),
            text: format!("m{i}"),
        })
        .collect();
    store
        .append_turn(
            &tid,
            &crate::thread_store::TurnLine::Turn {
                items: items.clone(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let replayed = collect_replayed_items(&mut h, 4).await;
    let replayed_ids: std::collections::HashSet<&str> =
        replayed.iter().filter_map(|it| item_id(it)).collect();
    let expected_ids: std::collections::HashSet<String> =
        items.iter().filter_map(item_id_owned).collect();
    let mut missing: Vec<&String> = expected_ids
        .iter()
        .filter(|id| !replayed_ids.contains(id.as_str()))
        .collect();
    missing.sort();
    assert!(
        missing.is_empty(),
        "resume must replay every item; {} missing (e.g. {:?})",
        missing.len(),
        missing.iter().take(5).collect::<Vec<_>>()
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_clear_empties_the_context_and_resume_does_not_revive_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 先跑一轮，制造可被清空的上下文；必须等本轮真正收尾（日志已 append 且
    // turn/completed 已到）再发 clear——落盘发生在 turn/completed 之后,
    // 早发会被主循环以 -32012（turn 进行中）拒绝。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hello"}}]}}}}"#
    ))
    .await;
    // 迁移后落盘在 SQLite 里：等库中出现 item，而不是等 `.jsonl` 非空。
    let observing_store = crate::thread_store::ThreadStore::new(dir.path());
    let mut persisted = false;
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while tokio::time::Instant::now() < deadline {
        if observing_store
            .persisted_item_count_for_test(&tid)
            .is_ok_and(|n| n > 0)
        {
            persisted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(persisted, "turn must be persisted before we clear");
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }

    // clear（可能撞上收尾窗口，重试即可）。
    let v = clear_thread_retrying(&mut h, &tid).await;
    assert!(
        v.get("error").is_none(),
        "clear must eventually succeed: {v}"
    );

    // 关键回归：resume 不得把旧消息回放回来。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut replayed = Vec::new();
    for _ in 0..8 {
        let v = h.read_value().await;
        for it in replayed_items_of(&v) {
            if let crate::protocol::Item::UserMessage { text, .. }
            | crate::protocol::Item::AgentMessage { text, .. } = it
            {
                replayed.push(text);
            }
        }
        if v.get("id") == Some(&serde_json::json!(5)) {
            assert!(v.get("error").is_none(), "resume must still work: {v}");
            break;
        }
    }
    assert!(
        !replayed.iter().any(|t| t == "hello"),
        "cleared context must not come back on resume: {replayed:?}"
    );

    h.shutdown().await;
}

/// `/clear` 是**唯一**的世代递增点：它让服务端 item 集合从"有"变"无"，
/// 客户端手上的内容就此结构性不一致。断言直接读 meta 文件，故本用例不依赖
/// `thread/listAll` 是否已携带 `content_epoch`。
#[tokio::test(flavor = "multi_thread")]
async fn clearing_a_thread_bumps_its_content_epoch() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    let store = crate::thread_store::ThreadStore::new(dir.path());

    assert_eq!(
        store.load(&tid).unwrap().unwrap().meta.content_epoch,
        0,
        "a fresh thread must start at epoch 0"
    );

    let cleared = clear_thread_retrying(&mut h, &tid).await;
    assert!(
        cleared.get("error").is_none(),
        "clear must succeed: {cleared}"
    );

    assert_eq!(
        store.load(&tid).unwrap().unwrap().meta.content_epoch,
        1,
        "clear must bump the content epoch"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_clear_rejects_an_unknown_thread() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/clear","params":{"threadId":"nope"}}"#)
        .await;
    let v = h.read_value().await;
    assert_eq!(v["error"]["code"], -32011, "expected unknown thread: {v}");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_compact_reports_compacted_when_history_shrinks() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, compactable_factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    let v = compact_thread(&mut h, &tid).await;
    assert_eq!(
        v["result"]["status"], "compacted",
        "expected compaction: {v}"
    );
    let before_messages = v["result"]["beforeMessages"]
        .as_u64()
        .expect("beforeMessages must be a u64");
    let after_messages = v["result"]["afterMessages"]
        .as_u64()
        .expect("afterMessages must be a u64");
    let before_tokens = v["result"]["beforeTokens"]
        .as_u64()
        .expect("beforeTokens must be a u64");
    let after_tokens = v["result"]["afterTokens"]
        .as_u64()
        .expect("afterTokens must be a u64");
    assert!(
        after_messages < before_messages,
        "compaction must shrink message count: {v}"
    );
    assert!(before_tokens > 0, "beforeTokens must be positive: {v}");
    assert!(after_tokens > 0, "afterTokens must be positive: {v}");
    h.shutdown().await;
}

/// `compact` **不得**抹掉 `last_item_id`。
///
/// 机制：`compact` 走的 `persist_and_finish_turn` 传空 prompt + 空 items，
/// 且它刻意**不**递增 epoch、也**不**删除日志里既有的 item 行（读取时按行
/// 拼接）。若空 items 的落盘把游标写成 `None`，`thread/listAll` 就会把一个
/// 「仍有 items」的会话报成「从未有过 item」——客户端据此会认为本地锚点毫无
/// 意义，`listAll` 的「是否落后」信号被永久削弱。故空落盘必须**不**覆盖游标。
#[tokio::test(flavor = "multi_thread")]
async fn compact_does_not_erase_last_item_id() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, compactable_factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 先跑一轮真实 turn，让日志里真的落进 item（游标由此被写上）。
    // 这个辅助会等到会话真的回到 Idle：`turn/completed` 只是广播，占位要等主循环
    // 收 `Finished` 才还回来，不等就发 compact 会在收尾窗口里被 -32012 拒掉。
    run_a_turn_and_wait_for_persist(&mut h, dir.path(), &tid, "hello").await;

    let before = list_all(&mut h).await;
    let anchor = last_item_id_of(&before, &tid);
    assert!(
        anchor.is_some(),
        "a persisted turn must record last_item_id before compact: {before}"
    );
    let epoch = content_epoch_of(&before, &tid);

    let v = compact_thread(&mut h, &tid).await;
    assert_eq!(
        v["result"]["status"], "compacted",
        "compaction must actually happen, else this test proves nothing: {v}"
    );

    let after = list_all(&mut h).await;
    assert_eq!(
        last_item_id_of(&after, &tid),
        anchor,
        "compact must NOT erase last_item_id: the items are still there \
         (compact appends an empty line and never deletes the log): {after}"
    );
    assert_eq!(
        content_epoch_of(&after, &tid),
        epoch,
        "compact is deliberately not an epoch bump: {after}"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_compact_reports_not_reduced_for_a_short_history() {
    let mut h = Harness::new(); // build_test_agent 的 session 为空
    let tid = start_thread(&mut h).await;
    let v = compact_thread(&mut h, &tid).await;
    assert_eq!(v["result"]["status"], "not_reduced", "expected no-op: {v}");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_compact_reports_failure_without_breaking_the_connection() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let build = |session: Option<yi_agent_core::Session>,
                 _cwd: &std::path::Path,
                 _mode: crate::thread_store::ThreadMode,
                 _ctx: &crate::server::SessionAssembleContext| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(ErroringProvider);
        let config = yi_agent_core::AgentConfig::default();
        let mut session = session.unwrap_or_default();
        session.replace_messages(vec![
            yi_agent_core::Message::user("first"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                "reply".into(),
            )]),
            yi_agent_core::Message::user("second"),
        ]);
        Ok(BuiltAgent {
            agent: yi_agent_core::Agent::new(
                provider.clone(),
                Arc::new(yi_agent_core::ToolRegistry::new()),
                config.clone(),
            )
            .with_session(session),
            provider,
            config,
            decision_tx: None,
            decision_rx: None,
            catalog: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
        })
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    let v = compact_thread(&mut h, &tid).await;
    assert_eq!(v["result"]["status"], "failed", "expected failure: {v}");
    assert!(
        v["result"]["error"].is_string(),
        "must carry the reason: {v}"
    );
    h.shutdown().await;
}

/// Task 9:resume 必须读取该 thread 持久化的 `permission_mode` 并透传给 agent
/// 工厂,使 yolo 线程重开后仍以 yolo 重建。工厂内部 `mode → cfg.yolo → 共享
/// YoloSwitch` 的映射由 `bootstrap.rs::interactive_yolo_config_starts_switch_on`
/// 钉死;此处只钉死「app-server 侧 resume 读了持久化模式并透传」这一契约
/// (server 内存中的 switch 不可从外部观测,故用记录型工厂观察传参)。
/// A conversation recorded as read-only must stay read-only, even when the
/// process default has since been widened.
///
/// This is the whole point of the baseline record: startup settings configure
/// *new* conversations, so changing them must not retroactively re-open a
/// conversation the user started in a narrow sandbox.
#[tokio::test(flavor = "multi_thread")]
async fn resume_keeps_a_recorded_baseline_instead_of_todays_default() {
    use crate::thread_store::ThreadStore;

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // Today's default is the widest; only the recorded baseline may decide.
    cfg.sandbox = yi_agent_tools::SandboxMode::DangerFullAccess;
    cfg.sandbox_promotable = true;

    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;

    // Rewrite the persisted baseline as if it had been created read-only.
    let store = ThreadStore::new(dir.path());
    store
        .set_sandbox_baseline(
            &tid,
            crate::session_sandbox::SandboxBaseline::new("read-only", false).unwrap(),
        )
        .unwrap()
        .then_some(())
        .expect("the meta must exist after thread/start");

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut resumed = false;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            assert_eq!(v["result"]["thread_id"], tid);
            resumed = true;
            break;
        }
    }
    assert!(resumed, "thread/resume must respond");

    let after = store
        .read_meta_for_activation(&tid)
        .unwrap()
        .expect("meta still exists");
    let baseline = after.sandbox_baseline.expect("the baseline must survive");
    assert_eq!(
        baseline.mode,
        yi_agent_tools::SandboxMode::ReadOnly,
        "resume must not replace the record with today's default"
    );
    assert!(!baseline.promotable, "read-only is never promotable");
    h.shutdown().await;
}

/// A pre-baseline conversation with real history has no record of what its
/// tools ran under, so resume must not assume today's (possibly wider) default.
/// It falls back to read-only and writes that decision down, so the question is
/// asked once rather than on every open.
#[tokio::test(flavor = "multi_thread")]
async fn resuming_legacy_history_without_a_baseline_falls_back_to_read_only() {
    use crate::thread_store::ThreadStore;

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.sandbox = yi_agent_tools::SandboxMode::DangerFullAccess;
    cfg.sandbox_promotable = true;

    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;

    // One real turn, then strip the baseline: this is exactly the shape of a
    // meta written before the field existed.
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"first"}}]}}}}"#
    ))
    .await;
    loop {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }

    // 必须等这一轮把收尾做完再动盘：`turn/completed` 只是广播，落盘与 meta 写回
    // （`persist_and_finish_turn` 里的 `touch`）都排在它之后。抢在收尾窗口里删
    // 字段，紧接着的那次 `touch` 会用内存缓存把 `sandbox_baseline` 原样写回，
    // 于是 resume 读到的是**旧基线**而不是"从未有过基线"——测试就测错了对象。
    wait_until_turn_released(&mut h, &tid).await;

    let store = ThreadStore::new(dir.path());
    let meta_path = store.meta_path(&tid);
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    raw.as_object_mut().unwrap().remove("sandbox_baseline");
    std::fs::write(&meta_path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    assert_eq!(
        store
            .read_meta_for_activation(&tid)
            .unwrap()
            .unwrap()
            .sandbox_baseline,
        None,
        "the setup must really remove the field"
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut resumed = false;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            resumed = true;
            break;
        }
    }
    assert!(resumed, "thread/resume must respond");

    let baseline = store
        .read_meta_for_activation(&tid)
        .unwrap()
        .unwrap()
        .sandbox_baseline
        .expect("the conservative floor must be persisted");
    assert_eq!(baseline.mode, yi_agent_tools::SandboxMode::ReadOnly);
    assert!(!baseline.promotable);
    h.shutdown().await;
}

/// A corrupt baseline is not "old history": it is a claim the server cannot
/// honor, and opening it to run tools would mean guessing the sandbox.
#[tokio::test(flavor = "multi_thread")]
async fn resume_refuses_a_corrupt_baseline() {
    use crate::thread_store::ThreadStore;

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();

    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;

    let store = ThreadStore::new(dir.path());
    let meta_path = store.meta_path(&tid);
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    raw["sandbox_baseline"] = serde_json::json!({"mode": "god-mode", "promotable": true});
    std::fs::write(&meta_path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut answered = None;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            answered = Some(v);
            break;
        }
    }
    let v = answered.expect("thread/resume must answer even when it refuses");
    assert!(
        v.get("error").is_some(),
        "a corrupt baseline must be refused, not guessed: {v}"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_passes_persisted_mode_to_factory() {
    use crate::thread_store::{ThreadMode, ThreadStore};

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();

    let seen: Arc<std::sync::Mutex<Vec<ThreadMode>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen);
    let build = move |session: Option<yi_agent_core::Session>,
                      cwd: &std::path::Path,
                      mode: ThreadMode,
                      ctx: &crate::server::SessionAssembleContext| {
        seen_c.lock().unwrap().push(mode);
        build_test_agent(session, cwd, mode, ctx)
    };
    let mut h = Harness::with_config(cfg, build, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // thread/start 必须走 Normal。
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[ThreadMode::Normal],
        "thread/start must build with Normal"
    );

    // 绕过 RPC,直接把该线程持久化的 permission_mode 改成 Yolo。
    let store = ThreadStore::new(dir.path());
    assert!(
        store.set_permission_mode(&tid, ThreadMode::Yolo).unwrap(),
        "thread meta must exist after thread/start"
    );

    // resume 应读取持久化的 Yolo 并透传给工厂。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut resumed = false;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            assert_eq!(v["result"]["thread_id"], tid);
            resumed = true;
            break;
        }
    }
    assert!(resumed, "thread/resume must respond");

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen.last(),
        Some(&ThreadMode::Yolo),
        "resume must pass the persisted mode to the factory: {seen:?}"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_resume_unknown_returns_unknown_thread() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/resume","params":{"threadId":"nope"}}"#)
        .await;
    let v = h.read_value().await;
    assert_eq!(v["id"], 2);
    assert_eq!(v["error"]["code"], -32011);
    h.shutdown().await;
}

/// Design §8:resume 的目标目录已不存在时必须明确报错,不得静默回退 `$HOME`。
/// 对内存中的 thread,其权威 cwd 已知(见 `ThreadSession`),故这是可达且必须
/// 报错的路径。冷 thread 的元数据本就存在 workspace 目录内,目录删除后不可读,
/// 那种情况仍走 `-32011`,不在此覆盖。
#[tokio::test(flavor = "multi_thread")]
async fn thread_resume_missing_cwd_errors() {
    let dir = tempfile::TempDir::new().unwrap();
    let cwd = dir.path().canonicalize().unwrap();

    let mut cfg = test_config();
    cfg.workdir = cwd.clone();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let req = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"thread/start",
        "params":{ "cwd": cwd.to_string_lossy() }});
    h.send(&req.to_string()).await;
    let tid = read_thread_start_response(&mut h, 2).await;

    // 目录从磁盘消失:thread 仍在内存,但 cwd 已不可用。
    std::fs::remove_dir_all(&cwd).unwrap();

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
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
    let v = resp.expect("thread/resume must respond");
    assert_eq!(
        v["error"]["code"], -32602,
        "resume into a vanished cwd must be invalid_params, not a silent fallback: {v}"
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_ops_target_thread_cwd_not_global_workdir() {
    // 两个不同目录:thread 建在 `d`,全局 workdir 在 `w`。用于锁住
    // rename/delete 走 thread 自身 cwd,而不是全局 workdir / 索引回退。
    let w = tempfile::TempDir::new().unwrap();
    let d = tempfile::TempDir::new().unwrap();
    let w_dir = w.path().canonicalize().unwrap();
    let d_dir = d.path().canonicalize().unwrap();

    let mut cfg = test_config();
    cfg.workdir = w_dir.clone();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let start = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "thread/start",
        "params": { "cwd": d_dir.to_string_lossy() },
    });
    h.send(&start.to_string()).await;
    let mut tid = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(2)) {
            assert!(v.get("error").is_none(), "thread/start must succeed: {v}");
            tid = Some(v["result"]["thread_id"].as_str().unwrap().to_string());
            break;
        }
    }
    let tid = tid.expect("no thread/start response");

    // 把 `d` 从全局索引移除。此后只有「内存中该 thread 的权威 store」还能
    // 指向 `d`;若 rename/delete 退化成 store_for(索引 → cfg.workdir),
    // 就会落到全局 workdir `w` 上,从而暴露路由回归。
    let remove = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "workspace/remove",
        "params": { "path": d_dir.to_string_lossy() },
    });
    h.send(&remove.to_string()).await;
    // 成功后会跟一条 `thread/listChanged` 广播，故按 id 等响应帧。
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["id"], 3);
    assert!(
        v.get("error").is_none(),
        "workspace/remove must succeed: {v}"
    );

    // rename 必须落在 `d`,而不是全局 workdir `w`。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/rename","params":{{"threadId":"{tid}","title":"scoped"}}}}"#
    ))
    .await;
    // 成功后会跟一条 `thread/titleChanged` 广播，故按 id 等响应帧。
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["id"], 4);
    assert!(v.get("error").is_none(), "rename must succeed: {v}");

    let in_d = crate::thread_store::ThreadStore::new(&d_dir)
        .load(&tid)
        .expect("load in d must not fail")
        .expect("thread must live in d");
    assert_eq!(in_d.meta.title.as_deref(), Some("scoped"));
    assert!(
        !crate::thread_store::ThreadStore::new(&w_dir).exists(&tid),
        "nothing must leak into the global workdir"
    );

    // delete 同样必须作用在 `d`。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"thread/delete","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    // 成功后会跟一条 `thread/listChanged` 广播，故按 id 等响应帧。
    let v = read_response(&mut h, 5).await;
    assert_eq!(v["id"], 5);
    assert!(v.get("error").is_none(), "delete must succeed: {v}");
    assert!(
        !crate::thread_store::ThreadStore::new(&d_dir).exists(&tid),
        "thread must be actually deleted in d"
    );
    h.shutdown().await;
}

/// upsert 新建条目后自动探测，不阻塞 upsert 的响应。
#[tokio::test(flavor = "multi_thread")]
async fn an_upsert_with_a_new_connection_starts_a_probe() {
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

    let n = read_notification(&mut h, "model/capabilitiesChanged").await;
    assert_eq!(n["params"]["name"], "A");
    assert!(
        n["params"]["reasoning_capabilities"]["chat"]["supported"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "upsert must trigger a probe and broadcast its result: {n}"
    );
    h.shutdown().await;
}

/// 评审修正(important):显式清除覆盖后,解析链第 2 级 —— **条目默认** ——
/// 必须生效,而不是落到「未设置」。
///
/// 同一份 meta(无覆盖 + 条目默认 `low`)在两条路径上必须落到同一结果:
/// 活线程的清理由 driver 把 `gen_params.reasoning_effort` 置 `None`、provider
/// 再自补其烤入的条目档;冷线程 resume 走工厂重建,工厂**不得**把
/// `resolve_effective` 刚带出的条目默认覆盖掉。故 resume 报出的生效值必须是
/// 条目默认 `low`,而非 `null`(修此前「重启后两手感」的内部不一致)。
#[tokio::test(flavor = "multi_thread")]
async fn clearing_the_override_falls_back_to_the_entry_default() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.provider = "openai".to_string();
    cfg.api_url = "https://a.example".to_string();
    cfg.api_key = "key-a".to_string();
    cfg.model = "model-a".to_string();
    // 注入清单:全局默认即条目 A,且 A 带默认档 "low"(三个字段同源,免动 HOME)。
    let mut catalog = model_catalog_entries(Some("A"));
    catalog.models[0].reasoning_effort = Some("low".into());
    let factory = production_factory(cfg.clone(), test_theme(), fixed_watcher(Arc::new(catalog)));
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // (c) 无覆盖 + 条目默认 low → start 必须上报实际运行的 "low"
    // (此前硬编码 null,与本会话真正跑的值不符)。
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let mut start = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(2)) {
            start = Some(v);
            break;
        }
    }
    let start = start.expect("thread/start must respond");
    let tid = start["result"]["thread_id"].as_str().unwrap().to_string();
    assert_eq!(
        start["result"]["reasoning_effort"], "low",
        "start must report the effort the built agent runs: {start}"
    );

    // (a) 设覆盖 high → 落盘。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/setReasoningEffort","params":{{"threadId":"{tid}","effort":"high"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 3).await;
    assert_eq!(v["result"]["ok"], true, "got {v}");

    // (b) 清除覆盖(effort: null)。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/setReasoningEffort","params":{{"threadId":"{tid}","effort":null}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 4).await;
    assert_eq!(v["result"]["ok"], true, "got {v}");
    assert!(
        v["result"]["effort"].is_null(),
        "the response must echo the cleared override: {v}"
    );
    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(&tid)
        .expect("load must not fail")
        .expect("thread persists");
    assert_eq!(
        loaded.meta.reasoning_effort, None,
        "a clear must drop the persisted override"
    );

    // (b) 冷 resume:工厂按 meta(无覆盖)重建 ⇒ 条目默认 low 必须生效。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut resumed = None;
    for _ in 0..24 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(5)) {
            resumed = Some(v);
            break;
        }
    }
    let resumed = resumed.expect("thread/resume must respond");
    assert_eq!(
        resumed["result"]["reasoning_effort"], "low",
        "resume with a cleared override must fall back to the entry default: {resumed}"
    );
    h.shutdown().await;
}

/// 回归任务 7 评审 Finding 1:上报/落盘的 `model` 必须等于工厂**实际建出**的
/// agent 的 `agent.config().model`,而不是另按清单再解析一次的结果。二者在
/// 「工厂持有启动时快照、另解析却重读磁盘」时会分歧(运行期 `model/upsert`
/// 新增条目即触发)。这里用注入了清单的 `production_factory` 把工厂一侧钉死,
/// 断言 `thread/start` / `thread/resume` 上报的模型正是该工厂解析出的条目模型。
#[tokio::test(flavor = "multi_thread")]
async fn thread_start_and_resume_report_the_built_agents_model() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.provider = "openai".to_string();
    cfg.api_key = "k".to_string();
    // 注入清单且**无全局默认**:只有显式的 modelRef 才命中条目。生产工厂按
    // "B" 解析 ⇒ agent 实际跑 "model-b"。若实现改用「另读一次磁盘清单」来上报,
    // 在该清单里 B 不存在,就会报出别的模型,断言即失败。
    let factory = production_factory(
        cfg.clone(),
        test_theme(),
        fixed_watcher(test_catalog_without_default()),
    );
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{"modelRef":"B"}}"#)
        .await;
    let mut started = None;
    let mut resp = None;
    for _ in 0..4 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/started") {
            started = Some(v);
        } else if v.get("id") == Some(&serde_json::json!(2)) {
            resp = Some(v);
        }
        if started.is_some() && resp.is_some() {
            break;
        }
    }
    let resp = resp.expect("thread/start must respond");
    let tid = resp["result"]["thread_id"].as_str().unwrap().to_string();
    assert_eq!(
        resp["result"]["model"], "model-b",
        "start must report the model the agent actually runs: {resp}"
    );
    assert_eq!(
        resp["result"]["model_ref"], "B",
        "start must echo the selected catalog entry's display name: {resp}"
    );
    let started = started.expect("thread/started must be delivered");
    assert_eq!(started["params"]["model"], "model-b");
    assert_eq!(
        started["params"]["model_ref"], "B",
        "the thread/started notification must carry the selected ref: {started}"
    );

    // resume 与 start 同口径:仍按 meta.model_ref=B 由工厂解析。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let mut resumed = None;
    for _ in 0..24 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(3)) {
            resumed = Some(v);
            break;
        }
    }
    let resumed = resumed.expect("thread/resume must respond");
    assert_eq!(
        resumed["result"]["model"], "model-b",
        "resume must report the same model the agent runs: {resumed}"
    );
    assert_eq!(
        resumed["result"]["model_ref"], "B",
        "resume must report the loaded meta's model_ref: {resumed}"
    );
    h.shutdown().await;
}

#[test]
fn chunk_items_for_replay_preserves_order_and_splits_by_count() {
    use crate::protocol::Item;
    let items: Vec<Item> = (0..(REPLAY_CHUNK_MAX_ITEMS * 2 + 5))
        .map(|i| Item::AgentMessage {
            id: format!("i-{i}"),
            text: "x".to_string(),
        })
        .collect();
    let chunks = chunk_items_for_replay(items);
    assert_eq!(chunks.len(), 3, "200*2+5 must split into 3 chunks");
    assert_eq!(chunks[0].len(), REPLAY_CHUNK_MAX_ITEMS);
    assert_eq!(chunks[1].len(), REPLAY_CHUNK_MAX_ITEMS);
    assert_eq!(chunks[2].len(), 5);
    // 顺序保持：展平后 id 与原始一致。
    let flat: Vec<String> = chunks
        .iter()
        .flatten()
        .map(|it| match it {
            Item::AgentMessage { id, .. } => id.clone(),
            _ => unreachable!(),
        })
        .collect();
    for (i, id) in flat.iter().enumerate() {
        assert_eq!(id, &format!("i-{i}"));
    }
}

#[test]
fn chunk_items_for_replay_splits_by_bytes() {
    use crate::protocol::Item;
    // 每条 ~64KiB 文本;预算 256KiB → 每块约 4 条。
    let big = "y".repeat(64 * 1024);
    let items: Vec<Item> = (0..10)
        .map(|i| Item::AgentMessage {
            id: format!("b-{i}"),
            text: big.clone(),
        })
        .collect();
    let chunks = chunk_items_for_replay(items);
    assert!(chunks.len() >= 3, "byte budget must force multiple chunks");
    for c in &chunks {
        let bytes: usize = c
            .iter()
            .map(|it| serde_json::to_vec(it).unwrap().len())
            .sum();
        // 允许「最后一条超预算」的余量,但每块仍须远小于 1MiB 硬上限。
        assert!(bytes < 900 * 1024, "chunk must stay under the frame limit");
    }
}

/// `thread/readItems` 返回已落盘的 items；`afterItemId` 只返回其后的部分。
#[tokio::test(flavor = "multi_thread")]
async fn read_items_returns_persisted_items_and_slices_after_id() {
    // 要断言 `usage` 非空，provider 必须真的报一次用量（见 `UsageProvider`）。
    let mut h = Harness::with_factory(build_usage_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    // 跑完一轮，产生至少一条已落盘的 item（user + agent 消息）。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
    ))
    .await;
    // 读到 turn/completed 为止，确认落盘完成。
    for _ in 0..16 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break;
        }
    }

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/readItems","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 4).await;
    let items = v["result"]["items"].as_array().expect("items array");
    assert!(!items.is_empty(), "readItems 必须返回已落盘的 items: {v}");
    // 同一份 `load` 已经读出了最后一轮用量：不回传等于把已付出的读盘丢掉，
    // 而「运行中的会话只走只读补齐、绝不 resume」那条路径上，这是唯一的数据来源。
    let usage = v["result"]["usage"]
        .as_object()
        .unwrap_or_else(|| panic!("readItems 必须回传持久化用量: {v}"));
    assert!(
        usage["input_tokens"].as_u64().unwrap_or(0) > 0,
        "回传的用量应来自真实跑过的一轮: {v}"
    );
    assert!(
        usage["model"].as_str().is_some_and(|m| !m.is_empty()),
        "用量必须带模型名: {v}"
    );
    let first_id = items[0]["id"].as_str().unwrap().to_string();

    // afterItemId = 第一条 → 不包含第一条。
    let req = serde_json::json!({
        "jsonrpc":"2.0","id":5,"method":"thread/readItems",
        "params":{"threadId": tid, "afterItemId": first_id}
    });
    h.send(&req.to_string()).await;
    let v = read_response(&mut h, 5).await;
    let after = v["result"]["items"].as_array().unwrap();
    assert!(
        after
            .iter()
            .all(|i| i["id"].as_str() != Some(first_id.as_str())),
        "afterItemId 之后不该再含该 id: {v}"
    );

    // 未知 thread → unknown_thread(-32011)。
    h.send(r#"{"jsonrpc":"2.0","id":6,"method":"thread/readItems","params":{"threadId":"nope"}}"#)
        .await;
    let v = read_response(&mut h, 6).await;
    assert_eq!(v["error"]["code"], -32011, "未知 thread 必须报错: {v}");
    h.shutdown().await;
}

/// Rebuilding a thread agent must reuse the *same* session `Arc`.
///
/// The delegation tools read the caller's live transcript through a
/// `CallerContext` bound to that `Arc` (see [`wrap_for_delegation`]). If a
/// rebuild swapped in a fresh `Arc` (as `with_session` does), the bound
/// handle would point at the discarded session and `fork: true` would
/// silently upload nothing. This drives every rebuild path.
#[test]
fn rebuilding_a_thread_agent_keeps_one_session_handle() {
    // 1. Delegation path: `wrap_for_delegation` swaps the tool registry and
    //    binds the caller in one step.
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
    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-handle",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        crate::git_diff_tool::GitDiffHandle::new(),
        &crate::server::SessionAssembleContext::default(),
        "proj-test".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        None,
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::lead_gate::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
    )
    .expect("tooling");
    // Taken *before* the rebuild: a clone shares the caller slot the tools
    // hold, so it observes whatever `wrap_for_delegation` binds.
    let caller = tooling.caller.clone();

    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let config = yi_agent_core::AgentConfig::default();
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(
        &mut agent,
        Some(yi_agent_core::Session::from_messages(vec![
            yi_agent_core::Message::user("first"),
        ])),
    );
    let handle_a = agent.session_handle();
    handle_a
        .lock()
        .unwrap()
        .push(yi_agent_core::Message::assistant(vec![
            yi_agent_core::ContentBlock::Text("reply".into()),
        ]));

    let built = BuiltAgent {
        agent,
        provider: provider.clone(),
        config: config.clone(),
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    };
    let rebuilt = wrap_for_delegation(built, tooling);
    assert!(
        Arc::ptr_eq(&handle_a, &rebuilt.agent.session_handle()),
        "wrap_for_delegation must reuse the thread's session Arc"
    );
    let seen = caller
        .snapshot()
        .expect("wrap_for_delegation must bind the caller to the live session");
    assert_eq!(
        seen,
        handle_a.lock().unwrap().messages().to_vec(),
        "the bound caller must read the rebuilt agent's live transcript"
    );

    // 2. Theme rebuild path (no resume): `rebuild_thread_agent_with_theme`.
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let bootstrapped = yi_agent_runtime::bootstrap::bootstrap_agent(
        &cfg,
        yi_agent_runtime::bootstrap::PermissionMode::Interactive,
    )
    .expect("a default config bootstraps without network");
    let handle_b = bootstrapped.agent.session_handle();
    handle_b
        .lock()
        .unwrap()
        .push(yi_agent_core::Message::user("in-flight"));
    let rebuilt_theme = rebuild_thread_agent_with_theme(
        bootstrapped,
        None,
        test_theme(),
        &SessionAssembleContext::default(),
    );
    assert!(
        Arc::ptr_eq(&handle_b, &rebuilt_theme.agent.session_handle()),
        "rebuild_thread_agent_with_theme must reuse the session Arc"
    );
    assert_eq!(
        rebuilt_theme.agent.session().messages().len(),
        1,
        "the rebuilt agent must still see the in-flight message"
    );

    // 3. Resume path: `apply_session(Some(..))` applies contents in place,
    //    so the loaded history lands on the same Arc.
    let bootstrapped = yi_agent_runtime::bootstrap::bootstrap_agent(
        &cfg,
        yi_agent_runtime::bootstrap::PermissionMode::Interactive,
    )
    .expect("a default config bootstraps without network");
    let handle_c = bootstrapped.agent.session_handle();
    let mut loaded = yi_agent_core::Session::from_messages(vec![
        yi_agent_core::Message::user("loaded-one"),
        yi_agent_core::Message::user("loaded-two"),
    ]);
    // A resumed session carries the previous turn's usage; the rebuild must
    // land it on the live handle, or the first post-resume turn's
    // auto-compact check reads `None` and short-circuits.
    loaded.set_last_input_tokens(Some(1234));
    loaded.set_last_output_tokens(Some(250));
    loaded.set_last_request_estimate(Some(4000));
    let rebuilt_loaded = rebuild_thread_agent_with_theme(
        bootstrapped,
        Some(loaded),
        test_theme(),
        &SessionAssembleContext::default(),
    );
    assert!(
        Arc::ptr_eq(&handle_c, &rebuilt_loaded.agent.session_handle()),
        "apply_session must keep the session Arc, not swap in a new one"
    );
    assert_eq!(
        rebuilt_loaded.agent.session().messages().len(),
        2,
        "apply_session must still apply the resumed history"
    );
    assert_eq!(
        rebuilt_loaded.agent.session().last_input_tokens(),
        Some(1234),
        "apply_session must carry the resumed input-token count onto the live handle"
    );
    // 三项追踪必须一起搬：只搬 prompt 会让恢复后的判据少算上一轮回复。
    assert_eq!(
        rebuilt_loaded.agent.session().compact_judge_tokens(),
        Some(1484),
        "apply_session must carry the full compaction baseline onto the live handle"
    );
    assert_eq!(
        rebuilt_loaded.agent.session().last_request_estimate(),
        Some(4000),
        "the local estimate fallback must survive the rebuild too"
    );
}

/// Compaction replaces the messages in place and keeps the session `Arc`.
///
/// `with_session(compacted)` would drop the old handle, so a `CallerContext`
/// taken before the compact would keep reading the pre-compaction
/// transcript.
#[tokio::test(flavor = "multi_thread")]
async fn compaction_replaces_messages_without_changing_the_handle() {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let config = yi_agent_core::AgentConfig::default();
    let session = yi_agent_core::Session::from_messages(vec![
        yi_agent_core::Message::user("first"),
        yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text("reply".into())]),
        yi_agent_core::Message::user("second"),
    ]);
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(&mut agent, Some(session));

    let handle = agent.session_handle();
    // The host binds this handle once; it must observe the compacted text.
    let caller = yi_agent_subagent::CallerContext::new(handle.clone());

    let snapshot = agent.session();
    let compacted = yi_agent_core::compact_session(&provider, agent.config(), &snapshot)
        .await
        .expect("compaction must run")
        .expect("the three-message history must reduce");
    let expected = compacted.messages().to_vec();
    agent.set_session_messages(compacted.messages().to_vec());

    assert!(
        Arc::ptr_eq(&handle, &agent.session_handle()),
        "compaction must not change the session Arc"
    );
    assert_eq!(
        agent.session().messages(),
        expected.as_slice(),
        "compaction must install the compacted messages"
    );
    assert_eq!(
        caller.snapshot().expect("the caller stays bound"),
        expected,
        "a caller bound before the compact must see the compacted transcript"
    );
}

/// `/clear` 与 `/compact` 都必须把陈旧的 `last_input_tokens` 清零。
///
/// Task 8 把 `with_session(Session::new())` 换成 `set_session_messages(...)`
/// 以保住 session `Arc`,但后者只换消息、不碰 token 计数:上一轮留下的(很大的)
/// `last_input_tokens` 会存活到 `maybe_auto_compact`,让下一轮立刻误触发一次
/// 无谓的自动压缩。本测试驱动**生产函数** `apply_session_command`,断言计数归零、
/// 而 `Arc` 未变。
#[tokio::test]
async fn session_commands_clear_the_stale_input_tokens_without_changing_the_handle() {
    let mut provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut config = yi_agent_core::AgentConfig::default();
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r); // 本测试不看 writer 输出
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    // Clear 会 truncate 日志,故线程 id 必须合法。
    let cases = [
        ("/clear", "thread-tokens-clear"),
        ("/compact", "thread-tokens-compact"),
    ];
    for (label, thread_id) in cases {
        let mut agent = yi_agent_core::Agent::new(
            provider.clone(),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        );
        let handle = agent.session_handle();
        let caller = yi_agent_subagent::CallerContext::new(handle.clone());
        // 可压缩的历史(两个 user 轮次)+ 上一轮留下的大计数,正是 finding 描述的
        // 陈旧状态。
        handle.lock().unwrap().replace_messages(vec![
            yi_agent_core::Message::user("first"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                "reply".into(),
            )]),
            yi_agent_core::Message::user("second"),
        ]);
        handle.lock().unwrap().set_last_input_tokens(Some(150_000));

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
                .expect("truncating a never-written log must succeed");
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
                "{label} must compact the two-user-turn history"
            );
        }

        assert_eq!(
            agent.session().last_input_tokens(),
            None,
            "{label} must clear the stale input-token count"
        );
        assert!(
            Arc::ptr_eq(&handle, &agent.session_handle()),
            "{label} must keep the session Arc"
        );
        assert_eq!(
            caller.snapshot().expect("the caller stays bound"),
            agent.session().messages().to_vec(),
            "{label} must land its outcome on the handle the caller holds"
        );
    }

    assert!(
        turn_rx.try_recv().is_err(),
        "a session command with no turn must not report a turn as finished"
    );
}

/// `lastItemId` 为 None（会话从未有过 item）时不得当成"锚点缺失"而误判全量。
#[test]
fn plan_sync_treats_a_null_anchor_as_present_when_epochs_match() {
    let hints = vec![SyncHint {
        thread_id: "t".into(),
        content_epoch: 0,
        last_item_id: None,
    }];
    let plan = plan_sync(&hints, &|_| Some((0, true)));
    assert_eq!(plan[0].1, SyncAction::None);
}

/// 带 hints 时按 §4.2 裁决：clear 过的会话被判 full（epoch 变了）。
#[tokio::test(flavor = "multi_thread")]
async fn initialize_plans_a_full_resync_for_a_cleared_thread() {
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

    // 客户端手上有 epoch 0 的缓存，但服务端已经是 1。
    let resp = rpc(
        &mut h,
        62,
        "initialize",
        json!({ "resumeHints": [{ "threadId": tid, "contentEpoch": 0 }] }),
    )
    .await;
    let plan = resp["result"]["syncPlan"]
        .as_array()
        .unwrap_or_else(|| panic!("syncPlan must be an array: {resp}"));
    assert_eq!(plan.len(), 1, "one hint must yield one entry: {resp}");
    assert_eq!(plan[0]["threadId"], json!(tid));
    assert_eq!(plan[0]["action"], json!("full"));
    assert_eq!(plan[0]["reason"], json!("epoch_changed"));
    assert_eq!(
        plan[0]["epoch"],
        json!(1),
        "the entry must carry the server epoch"
    );
    h.shutdown().await;
}

/// 会话存在但**从未有过 item**（hint 不带 `lastItemId`）→ none。锚点为 null 时
/// 不得当成"锚点缺失"去查盘或判全量：那会把"还没有内容"误读成"缓存失效"。
#[tokio::test(flavor = "multi_thread")]
async fn initialize_plans_nothing_for_a_thread_that_has_no_anchor() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let resp = rpc(
        &mut h,
        65,
        "initialize",
        json!({ "resumeHints": [{ "threadId": tid, "contentEpoch": 0 }] }),
    )
    .await;
    let plan = resp["result"]["syncPlan"].as_array().unwrap();
    assert_eq!(plan[0]["epoch"], json!(0), "epoch must come from the store");
    assert_eq!(plan[0]["action"], json!("none"));
    assert_eq!(plan[0]["reason"], json!("match"));
    h.shutdown().await;
}

/// 锚点已被抹掉（clear 过内容但 epoch 未变的极端形状）→ full / anchor_missing，
/// 证明 `lastItemId` 确实拿去查了真实 jsonl，而不是被忽略或凭 meta 断言。
#[tokio::test(flavor = "multi_thread")]
async fn initialize_plans_a_full_resync_when_the_anchor_is_gone() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let resp = rpc(
        &mut h,
        66,
        "initialize",
        json!({ "resumeHints": [{
            "threadId": tid, "contentEpoch": 0, "lastItemId": "item-never-existed",
        }]}),
    )
    .await;
    let plan = resp["result"]["syncPlan"].as_array().unwrap();
    assert_eq!(plan[0]["action"], json!("full"));
    assert_eq!(plan[0]["reason"], json!("anchor_missing"));
    h.shutdown().await;
}

/// `parse_resume_hints` 是纯函数：畸形条目静默跳过，上限 20 条按 cachedAt 最新优先。
#[test]
fn parse_resume_hints_is_bounded_and_skips_malformed() {
    let raw = json!([
        { "threadId": "t1", "contentEpoch": 2, "lastItemId": "i1", "cachedAt": 5 },
        { "contentEpoch": 9 },                       // 缺 threadId → 跳过
        { "threadId": "t2", "cachedAt": 50 },        // 缺 epoch → 0
        "not-an-object",                             // 畸形 → 跳过
    ]);
    let hints = parse_resume_hints(Some(&raw));
    assert_eq!(
        hints.len(),
        2,
        "malformed entries must be skipped: {hints:?}"
    );
    assert_eq!(hints[0].thread_id, "t2", "newest cachedAt must come first");
    assert_eq!(hints[0].content_epoch, 0);
    assert_eq!(hints[1].thread_id, "t1");
    assert_eq!(hints[1].last_item_id.as_deref(), Some("i1"));

    // 上限 20：造 25 条，取 cachedAt 最大的 20 条。
    let many: Vec<serde_json::Value> = (0..25)
        .map(|i| json!({ "threadId": format!("t{i}"), "cachedAt": i }))
        .collect();
    let hints = parse_resume_hints(Some(&json!(many)));
    assert_eq!(hints.len(), 20);
    assert_eq!(hints[0].thread_id, "t24", "the newest must be kept");

    assert!(parse_resume_hints(None).is_empty());
    assert!(parse_resume_hints(Some(&json!("nope"))).is_empty());
}

/// `thread/fork` 的最小闭环：返回新 id、落盘能看到、源会话字节不变。
#[tokio::test]
async fn thread_fork_copies_a_settled_thread() {
    let dir = tempfile::TempDir::new().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    write_meta(&cwd, "t-fork-src", "源会话", None, None);

    // workdir 必须与 `write_meta` 的目录一致，否则 `store_lookup` 找不到它。
    let mut cfg = test_config();
    cfg.workdir = cwd.clone();
    let mut h = Harness::with_cfg(cfg).await;
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":7,"method":"thread/fork","params":{"threadId":"t-fork-src"}}"#)
        .await;
    let v = read_response(&mut h, 7).await;
    assert!(v.get("error").is_none(), "fork 应当成功: {v}");
    let new_id = v["result"]["thread_id"].as_str().unwrap().to_string();
    assert_ne!(new_id, "t-fork-src");
    assert_eq!(
        v["result"]["title"].as_str(),
        Some("源会话 (fork)"),
        "回包要带上落盘的标题，前端才能立刻显示"
    );

    let store = crate::thread_store::ThreadStore::new(&cwd);
    let loaded = store.load(&new_id).unwrap().expect("新会话必须落盘");
    assert_eq!(loaded.meta.forked_from.as_deref(), Some("t-fork-src"));
    assert!(
        store.load("t-fork-src").unwrap().is_some(),
        "源会话必须还在"
    );
    h.shutdown().await;
}

/// 未知 id 要说是「不认识」，不能悄悄建一个空会话出来。
#[tokio::test]
async fn thread_fork_rejects_an_unknown_thread() {
    let mut h = Harness::new();
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":8,"method":"thread/fork","params":{"threadId":"t-nope"}}"#)
        .await;
    let v = read_response(&mut h, 8).await;
    assert_eq!(v["error"]["code"], serde_json::json!(-32011), "{v}");
    h.shutdown().await;
}

/// 运行中的会话一律拒绝：复制到半轮会产生一个「开头有提问、结尾是断掉的
/// tool_use」的坏副本。拒绝必须发生在**任何磁盘写入之前**。
#[tokio::test(flavor = "multi_thread")]
async fn thread_fork_refuses_a_running_thread_and_writes_nothing() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_checkpoint_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 起一轮不会立刻结束的 turn。`CheckpointProvider` 第一次调用给 tool_use、
    // 第二次起 `pending()` 永不收尾，故这一轮不会自己结束。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"do work"}}]}}}}"#
    ))
    .await;
    let _ = read_response(&mut h, 10).await;

    // 只数 `.meta.json`：运行中的 turn 会往同目录写 `<tid>.partial.json`
    // （turn 开始写一次、之后每 500ms 去抖刷新），数全部条目会与其竞态而偶发红。
    let count_metas = || {
        std::fs::read_dir(dir.path().join(".yi-agent/threads"))
            .map(|d| {
                d.flatten()
                    .filter(|e| e.file_name().to_string_lossy().ends_with(".meta.json"))
                    .count()
            })
            .unwrap_or(0)
    };
    let before = count_metas();

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"thread/fork","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 11).await;
    assert_eq!(
        v["error"]["code"],
        serde_json::json!(-32012),
        "运行中的会话必须被拒绝: {v}"
    );

    assert_eq!(count_metas(), before, "被拒绝的 fork 不该建出任何新会话");
    h.shutdown().await;
}

/// 源目录被删掉后不该 fork 出一个打不开的会话。
///
/// 会话必须先在内存里（`thread/start` 时给了 cwd），`thread_cwd` 才会返回那条
/// 路径并走到 `!cwd.is_dir()` 分支。若走冷会话路径，`store_lookup` 定位不到
/// 目录就回落到 `cfg.workdir`，最终报的是 `-32011`（未知会话）——那测的就不是
/// 这条分支了。
#[tokio::test]
async fn thread_fork_refuses_when_the_working_directory_is_gone() {
    let dir = tempfile::TempDir::new().unwrap();
    let gone = dir.path().join("vanished");
    std::fs::create_dir_all(&gone).unwrap();
    let gone_str = gone.to_string_lossy().to_string();

    let mut h = Harness::new();
    initialize(&mut h).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 9, "method": "thread/start",
            "params": { "cwd": gone_str }
        })
        .to_string(),
    )
    .await;
    let started = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(9)))
        .await;
    let tid = started["result"]["thread_id"].as_str().unwrap().to_string();

    // 起会话之后目录才消失——这正是「项目目录被删/改名」的真机情形。
    std::fs::remove_dir_all(&gone).unwrap();

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":12,"method":"thread/fork","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 12).await;
    assert_eq!(
        v["error"]["code"],
        serde_json::json!(-32602),
        "目录已消失必须明确报错，而不是落盘一个打不开的会话: {v}"
    );
    // 关键判据：**没有多出任何会话**。若 cwd 检查缺失，`fork_thread` 的
    // `create` 会 `create_dir_all(&self.root)` 把整棵 `<gone>/.yi-agent/threads`
    // 复活并写进一个新会话。
    //
    // 不断言 `!gone.exists()`：`thread/start` 的标题生成是异步的，可能在删除之后
    // 才回写 meta，把目录重新建出来——那是无关写入，不该让这条测试偶发变红。
    // `ThreadStore::new` 接受的是**工作区根**（它自己拼 `.yi-agent/threads`）。
    let store = crate::thread_store::ThreadStore::new(&gone);
    let ids: Vec<String> = store
        .list()
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.thread_id)
        .collect();
    assert!(
        ids.is_empty(),
        "被拒绝的 fork 不该在已删除的目录里留下会话: {ids:?}"
    );
    h.shutdown().await;
}

/// `thread/compact` 必须走带活设置的手动压缩入口，而不是只调 core 的静态封装。
///
/// 用真实 `apply_session_command` 链路：agent 绑定一个"预算极紧"的 source 和一个
/// 计数 gate，压一条很长的历史。若宿主仍调静态入口，(1) source 不会被咨询，
/// (2) gate 上不会出现独立 lease。两条断言分别钉住这两点。
#[tokio::test(flavor = "multi_thread")]
async fn thread_compact_uses_the_live_entry_point() {
    use std::sync::Arc as StdArc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use yi_agent_core::live_settings::{LiveAgentSnapshot, LiveSettingsError};

    struct CountingSource {
        calls: StdArc<AtomicUsize>,
    }
    impl yi_agent_core::AgentSettingsSource for CountingSource {
        fn snapshot(&self) -> Result<LiveAgentSnapshot, LiveSettingsError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(LiveAgentSnapshot {
                revision: "rev-1".into(),
                max_turns: None,
                compact_threshold: Some(1),
                // Tight budget: only the most recent short user message is kept,
                // so a static-default compaction would retain more history.
                compact_user_budget_tokens: 8,
                compact_tool_budget_tokens: 1,
                system_prompt: Some("live prompt".into()),
                max_history_images: None,
                max_image_dimension: yi_agent_core::agent::DEFAULT_MAX_IMAGE_DIMENSION,
            })
        }
    }

    struct CountingGate {
        leases: StdArc<AtomicUsize>,
        acquisitions: StdArc<AtomicUsize>,
    }
    impl yi_agent_core::ProviderTurnGate for CountingGate {
        fn acquire(
            &self,
        ) -> futures::future::BoxFuture<
            'static,
            Result<Box<dyn yi_agent_core::ProviderTurnLease>, String>,
        > {
            self.acquisitions.fetch_add(1, Ordering::SeqCst);
            let leases = StdArc::clone(&self.leases);
            leases.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Ok(Box::new(Lease(leases)) as Box<dyn yi_agent_core::ProviderTurnLease>)
            })
        }
    }
    struct Lease(StdArc<AtomicUsize>);
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    let calls = StdArc::new(AtomicUsize::new(0));
    let leases = StdArc::new(AtomicUsize::new(0));
    let acquisitions = StdArc::new(AtomicUsize::new(0));
    let gate_leases = StdArc::clone(&leases);
    let factory_calls = StdArc::clone(&calls);
    let factory_gate = StdArc::clone(&gate_leases);
    let factory_acquisitions = StdArc::clone(&acquisitions);
    let factory = move |session: Option<yi_agent_core::Session>,
                        _cwd: &std::path::Path,
                        _mode: crate::thread_store::ThreadMode,
                        _ctx: &crate::server::SessionAssembleContext|
          -> anyhow::Result<BuiltAgent> {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
        let config = yi_agent_core::AgentConfig::default();
        let session = session.unwrap_or_else(|| {
            let mut s = yi_agent_core::Session::new();
            // One long user message plus a short recent one: the tight live
            // budget keeps only the short one.
            s.replace_messages(vec![
                yi_agent_core::Message::user("long ".repeat(300)),
                yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                    "ok".into(),
                )]),
                yi_agent_core::Message::user("short"),
                yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                    "ok2".into(),
                )]),
            ]);
            s
        });
        let mut agent = yi_agent_core::Agent::new(
            provider.clone(),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        )
        .with_session(session)
        .with_provider_turn_gate(StdArc::new(CountingGate {
            leases: StdArc::clone(&factory_gate),
            acquisitions: StdArc::clone(&factory_acquisitions),
        }));
        agent.set_live_settings(StdArc::new(CountingSource {
            calls: StdArc::clone(&factory_calls),
        }));
        Ok(BuiltAgent {
            agent,
            provider,
            config,
            decision_tx: None,
            decision_rx: None,
            catalog: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
        })
    };

    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let before = calls.load(Ordering::SeqCst);
    let v = compact_thread(&mut h, &tid).await;
    assert_eq!(
        v["result"]["status"], "compacted",
        "the tight live budget must still compact: {v}"
    );
    assert!(
        calls.load(Ordering::SeqCst) > before,
        "thread/compact must consult the bound live settings source: a start-up \
         rebuild (delegation/theme wiring) must not drop the binding"
    );
    assert_eq!(
        acquisitions.load(Ordering::SeqCst),
        1,
        "a manual compaction must take exactly one independent lease"
    );
    assert_eq!(
        leases.load(Ordering::SeqCst),
        0,
        "the manual compaction lease must be released when it returns"
    );
    h.shutdown().await;
}

/// A factory that optionally parks the caller on a condvar.
///
/// `historyFirst` exists because the agent build (model resolution, tool registry,
/// MCP probing) and the delegation attach can take seconds, while the transcript
/// is already on disk. The gate makes that window observable: while the factory is
/// parked, the client must already hold the history and the ready marker, and must
/// not hold the resume response. A plain `std` condvar (not tokio time) is used on
/// purpose -- the parked thread must stay parked for as long as the assertion
/// needs, not until a timer fires.
struct BuildGate {
    open: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
    armed: std::sync::atomic::AtomicBool,
}

impl BuildGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: std::sync::Mutex::new(false),
            cv: std::sync::Condvar::new(),
            armed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    fn release(&self) {
        *self.open.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.cv.notify_all();
    }

    /// Blocks while armed and unopened. Called from the factory.
    fn wait_if_armed(&self) {
        if !self.armed.load(Ordering::SeqCst) {
            return;
        }
        let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
        while !*open {
            open = self.cv.wait(open).unwrap_or_else(|p| p.into_inner());
        }
    }
}

struct ReleaseBuildGate(Arc<BuildGate>);
impl Drop for ReleaseBuildGate {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// One gated harness plus its history, for the ordering tests.
async fn gated_resume_fixture(
    gate: Arc<BuildGate>,
) -> (Harness, String, Vec<crate::protocol::Item>) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let factory_gate = Arc::clone(&gate);
    let factory = move |session: Option<yi_agent_core::Session>,
                        cwd: &std::path::Path,
                        mode: crate::thread_store::ThreadMode,
                        ctx: &crate::server::SessionAssembleContext| {
        factory_gate.wait_if_armed();
        build_test_agent(session, cwd, mode, ctx)
    };
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    // 600 items spans multiple bounded frames, exercising the same reliable
    // replay path as large histories (the existing long-history test stresses backpressure).
    let items: Vec<crate::protocol::Item> = (0..600)
        .map(|i| crate::protocol::Item::AgentMessage {
            id: format!("early-item-{i}"),
            text: format!("m{i}"),
        })
        .collect();
    let store = crate::thread_store::ThreadStore::new(dir.path());
    store
        .append_turn(
            &tid,
            &crate::thread_store::TurnLine::Turn {
                items: items.clone(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    // Harness owns the directory until shutdown; no leaked fixture on failures.
    h._fallback_workdir = Some(dir);
    gate.arm();
    (h, tid, items)
}

/// `historyFirst` must put the transcript on the wire before the agent is built.
///
/// The user-visible bug: opening an idle history showed "正在同步" for seconds while
/// nothing was on screen. The transcript is on disk and cheap to read; the wait was
/// the agent build plus the managed runtime attach that preceded the replay. The
/// fix replays first, under a request token the caller can match, and keeps the
/// full activation afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_first_replays_the_transcript_before_the_agent_is_built() {
    let gate = BuildGate::new();
    let _release_on_failure = ReleaseBuildGate(Arc::clone(&gate));
    let (mut h, tid, items) = gated_resume_fixture(Arc::clone(&gate)).await;

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","historyFirst":true,"historyToken":"tok-1"}}}}"#
    ))
    .await;

    // Collect whatever arrives while the factory is parked. The ready marker ends
    // the early phase, so we stop at it.
    let mut replayed: Vec<crate::protocol::Item> = Vec::new();
    let mut ready = None;
    let deadline = Duration::from_secs(10);
    for _ in 0..4096 {
        let Some(v) = h.try_read_value(deadline).await else {
            break;
        };
        replayed.extend(replayed_items_of(&v));
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/historyReady") {
            ready = Some(v);
            break;
        }
        // Any response before the marker means the early phase never happened.
        assert!(
            v.get("id") != Some(&serde_json::json!(4)),
            "the resume response must not arrive before the ready marker: {v}"
        );
    }

    let ready = ready.expect("historyFirst must emit thread/historyReady");
    assert_eq!(
        ready["params"]["thread_id"],
        serde_json::json!(tid),
        "the marker must name the thread: {ready}"
    );
    // The token is echoed verbatim: the client uses it to discard a marker that
    // belongs to an older resume of the same thread.
    assert_eq!(
        ready["params"]["request_token"],
        serde_json::json!("tok-1"),
        "the marker must echo the caller's token: {ready}"
    );
    let got: std::collections::HashSet<&str> = replayed.iter().filter_map(item_id).collect();
    let want: std::collections::HashSet<String> = items.iter().filter_map(item_id_owned).collect();
    let missing: Vec<&String> = want
        .iter()
        .filter(|id| !got.contains(id.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "every item must be replayed before the agent exists: {} missing (e.g. {:?})",
        missing.len(),
        missing.iter().take(5).collect::<Vec<_>>()
    );
    // No response yet: the factory is still parked, so activation cannot have
    // finished. This is the assert that fails on the unfixed ordering.
    assert!(
        h.try_read_value(Duration::from_millis(300)).await.is_none(),
        "nothing may follow the marker while the agent is still being built"
    );

    gate.release();

    // Activation then completes normally, reporting what it actually built.
    let response = h
        .read_matching(4096, |v| v.get("id") == Some(&serde_json::json!(4)))
        .await;
    assert!(response.get("error").is_none(), "resume failed: {response}");
    assert_eq!(
        response["result"]["model"],
        serde_json::json!(crate::test_support::TEST_MODEL),
        "the response must report the built agent's model, not the meta's: {response}"
    );
    assert_eq!(response["result"]["thread_id"], serde_json::json!(tid));

    // The late phase must not replay the transcript again: duplicate items would
    // make the client append the whole history twice.
    let after = h.try_read_value(Duration::from_millis(300)).await;
    if let Some(v) = after {
        assert!(
            replayed_items_of(&v).is_empty(),
            "the transcript must not be replayed twice: {v}"
        );
    }
    h.shutdown().await;
}

/// Without `historyFirst` the wire order is exactly what it always was: nothing
/// (no items, no marker) until activation finishes. Old clients keep their
/// contract, including the `thread/started` preamble.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_without_history_first_keeps_the_legacy_order() {
    let gate = BuildGate::new();
    let _release_on_failure = ReleaseBuildGate(Arc::clone(&gate));
    let (mut h, tid, items) = gated_resume_fixture(Arc::clone(&gate)).await;

    // A token alone must not enable the early phase: opt-in is the boolean.
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","historyToken":"tok-1"}}}}"#
    ))
    .await;

    assert!(
        h.try_read_value(Duration::from_millis(500)).await.is_none(),
        "the legacy path must not emit anything before activation finishes"
    );

    gate.release();

    let mut replayed: Vec<crate::protocol::Item> = Vec::new();
    let mut saw_marker = false;
    let mut started_first = false;
    let mut saw_started = false;
    for _ in 0..4096 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/started") && !saw_started {
            saw_started = true;
            started_first = replayed.is_empty();
        }
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/historyReady") {
            saw_marker = true;
        }
        replayed.extend(replayed_items_of(&v));
        if v.get("id") == Some(&serde_json::json!(4)) {
            break;
        }
    }
    assert!(
        saw_started,
        "the legacy path still announces thread/started"
    );
    assert!(
        started_first,
        "thread/started must precede the replay on the legacy path"
    );
    assert!(!saw_marker, "the legacy path must not emit the marker");
    let got: std::collections::HashSet<&str> = replayed.iter().filter_map(item_id).collect();
    let want: std::collections::HashSet<String> = items.iter().filter_map(item_id_owned).collect();
    let missing: Vec<&String> = want
        .iter()
        .filter(|id| !got.contains(id.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "the legacy path must still replay every item: {} missing",
        missing.len()
    );
    h.shutdown().await;
}

/// `historyFirst: true` with no usable token is refused the early phase: without a
/// token the client cannot tell its own marker from a concurrent resume's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_first_without_a_token_stays_on_the_legacy_path() {
    let gate = BuildGate::new();
    let _release_on_failure = ReleaseBuildGate(Arc::clone(&gate));
    let (mut h, tid, _items) = gated_resume_fixture(Arc::clone(&gate)).await;

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","historyFirst":true}}}}"#
    ))
    .await;

    assert!(
        h.try_read_value(Duration::from_millis(500)).await.is_none(),
        "an empty token must not start the early phase"
    );
    gate.release();
    let response = h
        .read_matching(4096, |v| v.get("id") == Some(&serde_json::json!(4)))
        .await;
    assert!(response.get("error").is_none(), "resume failed: {response}");
    h.shutdown().await;
}

/// A resume fixture whose history carries both a recorded usage sample and a
/// crashed, uncommitted partial turn.
///
/// The early replay must deliver *all* of it (chunks, usage, interrupted marker)
/// before the ready marker, exactly once, and must not promote the partial before
/// activation either succeeds or fails.
async fn history_first_fixture_with_usage_and_partial(
    gate: Arc<BuildGate>,
) -> (
    Harness,
    String,
    std::path::PathBuf,
    Vec<crate::protocol::Item>,
    Vec<crate::protocol::Item>,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let mut cfg = test_config();
    cfg.workdir = root.clone();
    let factory_gate = Arc::clone(&gate);
    let factory = move |session: Option<yi_agent_core::Session>,
                        cwd: &std::path::Path,
                        mode: crate::thread_store::ThreadMode,
                        ctx: &crate::server::SessionAssembleContext| {
        factory_gate.wait_if_armed();
        build_test_agent(session, cwd, mode, ctx)
    };
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let log_items: Vec<crate::protocol::Item> = (0..3)
        .map(|i| crate::protocol::Item::AgentMessage {
            id: format!("logged-{i}"),
            text: format!("l{i}"),
        })
        .collect();
    let partial_items: Vec<crate::protocol::Item> = vec![
        crate::protocol::Item::UserMessage {
            id: "recovered-user".into(),
            text: "crash question".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
        },
        crate::protocol::Item::AgentMessage {
            id: "recovered-reply".into(),
            text: "crash answer".into(),
        },
    ];
    let usage = crate::thread_store::TurnUsage {
        model: "m".into(),
        input_tokens: 10,
        output_tokens: 2,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: None,
    };
    let store = crate::thread_store::ThreadStore::new(&root);
    store
        .append_turn(
            &tid,
            &crate::thread_store::TurnLine::Turn {
                items: log_items.clone(),
                usage: Some(usage.clone()),
                usage_total: Some(usage.clone()),
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    store
        .write_partial(
            &tid,
            &crate::thread_store::PartialTurn {
                turn_id: "turn-crashed".into(),
                items: partial_items.clone(),
                messages: Vec::new(),
                usage: Some(usage.clone()),
                usage_total: Some(usage),
                started_at: None,
            },
        )
        .unwrap();

    h._fallback_workdir = Some(dir);
    gate.arm();
    (h, tid, root, log_items, partial_items)
}

fn count_method(frames: &[serde_json::Value], method: &str) -> usize {
    frames
        .iter()
        .filter(|v| v.get("method").and_then(|m| m.as_str()) == Some(method))
        .count()
}

/// The early replay goes only to the client that asked for it, even when that
/// client's feed excludes this thread, and it is complete before the marker.
///
/// This is the invariant the desktop relies on: `thread/historyReady` is what
/// lets the UI stop saying "syncing", so it must never overtake the transcript.
/// A subscription-based broadcast would deliver the marker (directed) but drop
/// the items (filtered), leaving a `ready` with an empty history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_first_replays_the_whole_transcript_to_the_caller_before_ready() {
    let gate = BuildGate::new();
    let _release_on_failure = ReleaseBuildGate(Arc::clone(&gate));
    let (mut h, tid, root, log_items, partial_items) =
        history_first_fixture_with_usage_and_partial(Arc::clone(&gate)).await;

    // Narrow this client's feed to an unrelated thread. Directed delivery must
    // still work; a broadcast would silently drop every content frame.
    h.send(r#"{"jsonrpc":"2.0","id":7,"method":"thread/subscribe","params":{"threadIds":["some-other-thread"]}}"#)
        .await;
    let subscribed = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(7)))
        .await;
    assert!(
        subscribed.get("error").is_none(),
        "subscribe failed: {subscribed}"
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","historyFirst":true,"historyToken":"tok-1"}}}}"#
    ))
    .await;

    let mut early: Vec<serde_json::Value> = Vec::new();
    let mut replayed: Vec<crate::protocol::Item> = Vec::new();
    let mut ready = None;
    for _ in 0..4096 {
        let Some(v) = h.try_read_value(Duration::from_secs(10)).await else {
            break;
        };
        replayed.extend(replayed_items_of(&v));
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/historyReady") {
            ready = Some(v.clone());
            early.push(v);
            break;
        }
        assert!(
            v.get("id") != Some(&serde_json::json!(4)),
            "the resume response must not arrive before the ready marker: {v}"
        );
        early.push(v);
    }

    let ready = ready.expect("historyFirst must emit thread/historyReady");
    assert_eq!(ready["params"]["request_token"], serde_json::json!("tok-1"));

    let got: std::collections::HashSet<String> =
        replayed.iter().filter_map(item_id_owned).collect();
    let want: std::collections::HashSet<String> = log_items
        .iter()
        .chain(partial_items.iter())
        .filter_map(item_id_owned)
        .collect();
    let missing: Vec<&String> = want.iter().filter(|id| !got.contains(*id)).collect();
    assert!(
        missing.is_empty(),
        "the early replay must contain the whole transcript (logged + recovered), {} missing: {:?}",
        missing.len(),
        missing.iter().take(5).collect::<Vec<_>>()
    );
    assert_eq!(
        count_method(&early, "thread/tokenUsage/updated"),
        1,
        "the recorded usage must be replayed once before ready: {early:?}"
    );
    assert_eq!(
        count_method(&early, "turn/completed"),
        1,
        "the crashed partial must be marked interrupted once before ready: {early:?}"
    );

    gate.release();

    let response = h
        .read_matching(4096, |v| v.get("id") == Some(&serde_json::json!(4)))
        .await;
    assert!(response.get("error").is_none(), "resume failed: {response}");
    // The late phase must not replay anything a second time.
    assert!(
        h.try_read_value(Duration::from_millis(300)).await.is_none(),
        "nothing may follow the resume response"
    );
    // Activation succeeded, so the recovered partial is now durable history and
    // the checkpoint is gone.
    assert!(
        !crate::thread_store::ThreadStore::new(&root)
            .partial_path(&tid)
            .exists(),
        "a successful activation must promote the recovered partial"
    );
    h.shutdown().await;
}

/// A failed activation must not lose the recovered turn: the early phase is a
/// read-only preview, so the checkpoint stays on disk for the next resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_activation_keeps_the_recovered_partial_on_disk() {
    let gate = BuildGate::new();
    let _release_on_failure = ReleaseBuildGate(Arc::clone(&gate));
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let mut cfg = test_config();
    cfg.workdir = root.clone();
    let factory_gate = Arc::clone(&gate);
    let factory = move |session: Option<yi_agent_core::Session>,
                        cwd: &std::path::Path,
                        mode: crate::thread_store::ThreadMode,
                        ctx: &crate::server::SessionAssembleContext| {
        if !factory_gate.is_armed() {
            // `thread/start` must succeed: the fixture needs a real thread id.
            return build_test_agent(session, cwd, mode, ctx);
        }
        factory_gate.wait_if_armed();
        let _ = (session, cwd, mode);
        Err(anyhow::anyhow!("activation boom"))
    };
    let mut h = Harness::with_config(cfg, factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let store = crate::thread_store::ThreadStore::new(&root);
    store
        .append_turn(
            &tid,
            &crate::thread_store::TurnLine::Turn {
                items: vec![crate::protocol::Item::AgentMessage {
                    id: "logged-0".into(),
                    text: "l0".into(),
                }],
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    let partial_items = vec![
        crate::protocol::Item::UserMessage {
            id: "recovered-user".into(),
            text: "crash question".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
        },
        crate::protocol::Item::AgentMessage {
            id: "recovered-reply".into(),
            text: "crash answer".into(),
        },
    ];
    store
        .write_partial(
            &tid,
            &crate::thread_store::PartialTurn {
                turn_id: "turn-crashed".into(),
                items: partial_items.clone(),
                messages: Vec::new(),
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();
    let partial_bytes = std::fs::read(store.partial_path(&tid)).unwrap();
    h._fallback_workdir = Some(dir);
    gate.arm();

    // Same feed narrowing as the success case: delivery must not depend on it.
    h.send(r#"{"jsonrpc":"2.0","id":7,"method":"thread/subscribe","params":{"threadIds":["some-other-thread"]}}"#)
        .await;
    let _ = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(7)))
        .await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","historyFirst":true,"historyToken":"tok-1"}}}}"#
    ))
    .await;

    let mut early: Vec<serde_json::Value> = Vec::new();
    let mut replayed: Vec<crate::protocol::Item> = Vec::new();
    let mut ready = false;
    for _ in 0..4096 {
        let Some(v) = h.try_read_value(Duration::from_secs(10)).await else {
            break;
        };
        replayed.extend(replayed_items_of(&v));
        if v.get("method").and_then(|m| m.as_str()) == Some("thread/historyReady") {
            ready = true;
            break;
        }
        early.push(v);
    }
    assert!(ready, "historyFirst must emit thread/historyReady");
    let got: std::collections::HashSet<String> =
        replayed.iter().filter_map(item_id_owned).collect();
    for want in ["logged-0", "recovered-user", "recovered-reply"] {
        assert!(got.contains(want), "early replay missing {want}");
    }

    gate.release();

    let response = h
        .read_matching(4096, |v| v.get("id") == Some(&serde_json::json!(4)))
        .await;
    assert!(
        response.get("error").is_some(),
        "a failing factory must answer with an error: {response}"
    );
    // The early preview must not have promoted (or otherwise consumed) the only
    // durable copy of the crashed turn.
    assert_eq!(
        std::fs::read(store.partial_path(&tid)).ok(),
        Some(partial_bytes),
        "a failed activation must leave the recovered partial byte-identical"
    );
    h.shutdown().await;
}

/// A remote (WS) client that sends `historyFirst` must stay on the legacy path.
///
/// The early path writes `thread/historyReady` as a directed, load-bearing frame.
/// For a shared sidecar a remote disconnect must not be able to turn that into a
/// fatal error for the local session, and remote clients have their own
/// catch-up protocol (`thread/readItems` + sync plan). So the flag is local-only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_remote_client_asking_for_history_first_gets_the_legacy_order() {
    let mut h = MergedHarness::new().await;
    let mut ws = h.connect_ws().await;
    crate::test_support::initialize(&mut ws).await;

    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    for _ in 0..16 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(1)) {
            break;
        }
    }
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let mut tid = None;
    for _ in 0..16 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(2)) {
            tid = v["result"]["thread_id"].as_str().map(str::to_string);
            break;
        }
    }
    let tid = tid.expect("thread/start response");

    // The thread is already in memory; narrowing the ws feed proves that neither
    // a marker nor an early replay is delivered to it.
    ws_send_json(
        &mut ws,
        r#"{"jsonrpc":"2.0","id":3,"method":"thread/subscribe","params":{"threadIds":["some-other-thread"]}}"#,
    )
    .await;
    let _ = ws_read_response(&mut ws, 3).await;

    ws_send_json(
        &mut ws,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","historyFirst":true,"historyToken":"tok-ws"}}}}"#
        ),
    )
    .await;

    // Read until the response; neither a ready marker nor a history chunk may
    // appear on this remote connection.
    let mut methods: Vec<String> = Vec::new();
    let mut items = 0usize;
    for _ in 0..64 {
        let v = ws_recv_json(&mut ws).await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            assert!(v.get("error").is_none(), "remote resume failed: {v}");
            break;
        }
        if let Some(m) = v.get("method").and_then(|m| m.as_str()) {
            methods.push(m.to_string());
        }
        items += replayed_items_of(&v).len();
    }
    assert!(
        !methods.iter().any(|m| m == "thread/historyReady"),
        "the remote client must not receive a historyReady marker: {methods:?}"
    );
    assert_eq!(
        items, 0,
        "the remote client must not receive an early transcript replay: {methods:?}"
    );
    h.shutdown().await;
}

/// Build a **cold** thread on disk: meta + one persisted turn, no live session.
///
/// Used by the `skipHistory` tests: the thread must not be in `state.threads`,
/// yet must carry real history so "did it replay?" is a meaningful question.
fn seed_cold_thread_with_history(dir: &std::path::Path, tid: &str, n: usize) -> Vec<String> {
    let store = crate::thread_store::ThreadStore::new(dir);
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: tid.into(),
            cwd: dir.to_string_lossy().into(),
            model: "m".into(),
            created_at: 0,
            updated_at: 0,
            title: Some("cold".into()),
            permission_mode: crate::thread_store::ThreadMode::Yolo,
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
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            sandbox_baseline: None,
            forked_from: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();
    let items: Vec<crate::protocol::Item> = (0..n)
        .map(|i| crate::protocol::Item::AgentMessage {
            id: format!("cold-item-{i}"),
            text: format!("m{i}"),
        })
        .collect();
    store
        .append_turn(
            tid,
            &crate::thread_store::TurnLine::Turn {
                items: items.clone(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    items.iter().filter_map(item_id_owned).collect()
}

/// `skipHistory: true` on a cold thread must still activate it (build the agent,
/// register it, answer with the config) but must NOT replay the transcript.
///
/// The whole point of the lazy-activation path: a phone opening a long
/// conversation gets its tail from `thread/readItems` and activates the runtime
/// only when it sends; a full replay on activation would be the transfer we are
/// trying to avoid.
#[tokio::test(flavor = "multi_thread")]
async fn resume_with_skip_history_activates_without_replaying_items() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let tid = "cold-skip-history";
    let history_ids = seed_cold_thread_with_history(dir.path(), tid, 5);

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","skipHistory":true}}}}"#
    ))
    .await;

    // Every notification for the request precedes its response, so stopping at
    // the response captures the whole exchange.
    let frames = pump_until_response(&mut h, 4).await;

    let response = frames
        .iter()
        .find(|f| f.get("id") == Some(&serde_json::json!(4)))
        .unwrap_or_else(|| panic!("thread/resume must answer: {frames:?}"));
    assert!(
        response.get("error").is_none(),
        "skipHistory activation must succeed: {response}"
    );
    assert_eq!(response["result"]["thread_id"], serde_json::json!(tid));
    assert_eq!(
        response["result"]["permission_mode"],
        serde_json::json!("yolo"),
        "the persisted permission mode must be reported: {response}"
    );
    assert!(
        response["result"]["model"].is_string(),
        "the effective model must be reported: {response}"
    );

    // The core assertion: no transcript on the wire.
    let replayed: Vec<&serde_json::Value> = frames
        .iter()
        .filter(|f| {
            matches!(
                method_of(f),
                Some("item/completed") | Some("items/completed")
            )
        })
        .collect();
    assert!(
        replayed.is_empty(),
        "skipHistory must not replay items, got {} frame(s): {replayed:?}",
        replayed.len()
    );
    // Sanity: the history really was there to replay.
    assert!(!history_ids.is_empty());
    assert!(
        index_of(&frames, "thread/started").is_some(),
        "activation still announces thread/started: {frames:?}"
    );

    // And the thread is now usable: a hot `skipHistory` resume answers again
    // with the same config and still replays nothing.
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"thread/resume","params":{{"threadId":"{tid}","skipHistory":true}}}}"#
    ))
    .await;
    let again = pump_until_response(&mut h, 5).await;
    let second = again
        .iter()
        .find(|f| f.get("id") == Some(&serde_json::json!(5)))
        .expect("the hot skipHistory resume must answer");
    assert!(second.get("error").is_none(), "{second}");
    assert_eq!(
        second["result"]["permission_mode"],
        serde_json::json!("yolo")
    );

    h.shutdown().await;
}

/// Control: without `skipHistory` the same cold thread still replays its items.
///
/// Pins that the new field is the *only* thing that suppresses the replay —
/// existing clients keep the legacy behaviour byte for byte.
#[tokio::test(flavor = "multi_thread")]
async fn resume_without_skip_history_still_replays_items() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let tid = "cold-full-replay";
    let history_ids = seed_cold_thread_with_history(dir.path(), tid, 5);

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;

    let replayed = collect_replayed_items(&mut h, 4).await;
    let replayed_ids: std::collections::HashSet<&str> =
        replayed.iter().filter_map(item_id).collect();
    for id in &history_ids {
        assert!(
            replayed_ids.contains(id.as_str()),
            "a plain resume must still replay every item; {id} missing"
        );
    }

    h.shutdown().await;
}

/// A hot `skipHistory` resume must never interrupt an in-flight turn.
///
/// The phone sends this on the first message; a user may have started a turn
/// from another client moments earlier. Lazy activation is preparation, not
/// navigation, so `interrupt_and_wait_for_persist` must not run (design §2.2).
#[tokio::test(flavor = "multi_thread")]
async fn skip_history_resume_does_not_interrupt_a_running_turn() {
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
        r#"{{"jsonrpc":"2.0","id":4,"method":"thread/resume","params":{{"threadId":"{tid}","skipHistory":true}}}}"#
    ))
    .await;
    // The slow provider streams item/delta continuously; find the response by id.
    let mut resp = None;
    for _ in 0..64 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(4)) {
            resp = Some(v);
            break;
        }
    }
    let v = resp.expect("a hot skipHistory resume must respond");
    assert!(v.get("error").is_none(), "skipHistory 已热不应出错: {v}");
    assert_eq!(v["result"]["thread_id"], serde_json::json!(tid));

    // If the resume had interrupted the turn, no further deltas would arrive.
    let mut deltas_after = 0usize;
    for _ in 0..40 {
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
        "skipHistory 之后回合必须仍在跑（仍产生 item/delta），实际 {deltas_after} 段"
    );
    h.shutdown().await;
}

/// `thread/readItems({ compactToolCalls })` 与 `thread/readItem` 必须构成一对
/// 可用的「先看摘要、展开再取全文」的接口。
///
/// 这条用例走真实 RPC 而不是只测纯函数，因为要钉住三件只有端到端才暴露的事：
///   1. 不加 `compactToolCalls` 时响应里**没有** `truncated` 键（桌面端兼容）；
///   2. 加了之后正文真的消失、`truncated` 真的出现；
///   3. `thread/readItem` 能把 2 丢掉的那段原样取回。
#[tokio::test(flavor = "multi_thread")]
async fn compact_tool_calls_can_be_rehydrated_with_thread_read_item() {
    let workdir = tempfile::TempDir::new().unwrap();
    let mut cfg = default_config();
    cfg.workdir = workdir.path().to_path_buf();
    let mut h = Harness::with_cfg(cfg).await;
    let tid = start_thread(&mut h).await;

    // 直接经存储层种一条大 toolCall：让 mock provider 产出一条 50 KB 的工具
    // 调用需要一整套 provider 脚本，而这里要验的是**读取侧**的行为。
    let body = "内".repeat(20_000); // 60 KB，远超 2 KiB 阈值
    let store = crate::thread_store::ThreadStore::new(workdir.path());
    use crate::protocol::{Item, ToolStatus};
    store
        .append_turn(
            &tid,
            &crate::thread_store::TurnLine::Turn {
                items: vec![
                    Item::ToolCall {
                        id: "tool-1".into(),
                        call_id: "c1".into(),
                        name: "write".into(),
                        input: serde_json::json!({
                            "path": "notes/报告.md",
                            "content": body,
                        }),
                        status: ToolStatus::Completed,
                        result: Some("ok".into()),
                        images: Vec::new(),
                        truncated: false,
                    },
                    Item::AgentMessage {
                        id: "note-1".into(),
                        text: "写完了".into(),
                    },
                ],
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

    // ---- 1. 不加参数：老客户端/桌面端看到的必须与以前完全一致 -----------
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":20,"method":"thread/readItems","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 20).await;
    let items = v["result"]["items"].as_array().expect("items array");
    let full = items
        .iter()
        .find(|i| i["id"] == "tool-1")
        .unwrap_or_else(|| panic!("tool-1 must be in the page: {v}"));
    assert_eq!(
        full["input"]["content"].as_str().map(str::len),
        Some(body.len()),
        "不传 compactToolCalls 时正文必须原样返回: {v}"
    );
    assert!(
        full.get("truncated").is_none(),
        "未截断的条目绝不能出现 truncated 键: {v}"
    );

    // ---- 2. 手机端参数：正文消失、摘要键保留、标记出现 -------------------
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":21,"method":"thread/readItems","params":{{"threadId":"{tid}","compactToolCalls":true}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 21).await;
    let items = v["result"]["items"].as_array().expect("items array");
    let slim = items
        .iter()
        .find(|i| i["id"] == "tool-1")
        .unwrap_or_else(|| panic!("tool-1 must still be in the page: {v}"));
    assert!(
        slim["input"].get("content").is_none(),
        "压缩后正文必须消失（失败时不要整条打印：正文有 60 KB）: {}",
        &slim["input"].to_string()[..120.min(slim["input"].to_string().len())]
    );
    assert_eq!(slim["input"]["path"], "notes/报告.md", "摘要键必须保留");
    assert_eq!(slim["truncated"], true, "必须标记为截断: {slim}");
    // 非 toolCall 条目不受影响。
    assert!(
        items
            .iter()
            .any(|i| i["id"] == "note-1" && i["text"] == "写完了"),
        "其他 item 必须原样返回: {v}"
    );

    // ---- 3. readItem 取回全文 -------------------------------------------
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":22,"method":"thread/readItem","params":{{"threadId":"{tid}","itemId":"tool-1"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 22).await;
    let item = &v["result"]["item"];
    assert_eq!(
        item["input"]["content"].as_str().map(str::len),
        Some(body.len()),
        "readItem 必须返回未截断的正文: {v}"
    );
    assert!(
        item.get("truncated").is_none(),
        "全文条目的 truncated 键必须省略: {v}"
    );

    // ---- 4. 错误码三分：缺参 / 未知会话 / 会话在但 item 不在 -------------
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":23,"method":"thread/readItem","params":{{"threadId":"{tid}","itemId":"nope"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 23).await;
    assert_eq!(
        v["error"]["code"], -32602,
        "已知会话里查不到的 item 必须是参数错误而不是 unknown_thread: {v}"
    );

    h.send(
        r#"{"jsonrpc":"2.0","id":24,"method":"thread/readItem","params":{"threadId":"never-created","itemId":"x"}}"#,
    )
    .await;
    let v = read_response(&mut h, 24).await;
    assert_eq!(
        v["error"]["code"], -32011,
        "未知会话必须报 unknown_thread: {v}"
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":25,"method":"thread/readItem","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let v = read_response(&mut h, 25).await;
    assert_eq!(v["error"]["code"], -32602, "缺 itemId 必须是参数错误: {v}");

    h.send(r#"{"jsonrpc":"2.0","id":26,"method":"thread/readItem","params":{"itemId":"x"}}"#)
        .await;
    let v = read_response(&mut h, 26).await;
    assert_eq!(
        v["error"]["code"], -32602,
        "缺 threadId 必须是参数错误: {v}"
    );

    h.shutdown().await;
}

/// 全量 `thread/resume` 必须把已落盘的每回合耗时随响应带回。
///
/// 桌面端冷开与「回收后重开」只走 `thread/resume`（不走 `thread/readItems`），
/// 而回收会清空本地 `turnTimings`；响应若不带上它，重开的会话耗时列永远是空的
/// （规格 §1.1 目标 3：刷新/重开历史会话后也要有准确耗时）。
#[tokio::test(flavor = "multi_thread")]
async fn resume_returns_turn_timings_after_a_completed_turn() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 1401, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": "hi" }] },
        })
        .to_string(),
    )
    .await;

    let mut turn_id: Option<String> = None;
    let mut started_at: Option<u64> = None;
    let mut duration_ms: Option<u64> = None;
    for _ in 0..40 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(1401)) {
            turn_id = v["result"]["turn_id"].as_str().map(|s| s.to_string());
        }
        match v.get("method").and_then(|m| m.as_str()) {
            Some("turn/started") => started_at = v["params"]["started_at"].as_u64(),
            Some("turn/completed") => {
                duration_ms = v["params"]["duration_ms"].as_u64();
                break;
            }
            _ => {}
        }
    }
    let turn_id = turn_id.expect("turn/start must return turn_id");
    let started_at = started_at.expect("turn/started must carry started_at");
    let duration_ms = duration_ms.expect("turn/completed must carry duration_ms");

    wait_until_turn_released(&mut h, &tid).await;
    let resumed = rpc(
        &mut h,
        1402,
        "thread/resume",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert!(
        resumed.get("error").is_none(),
        "resume must succeed: {resumed}"
    );
    assert_eq!(resumed["result"]["thread_id"], tid);
    let timings = resumed["result"]["turnTimings"]
        .as_array()
        .unwrap_or_else(|| panic!("resume must carry turnTimings after a turn: {resumed}"));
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
        "resume must report the same persisted duration as the broadcast: {entry}"
    );

    h.shutdown().await;
}

/// 没有 timing 记录（空会话 / 旧历史）时 `thread/resume` 响应不得包含
/// `turnTimings` 键：省略即老响应，逐字节不变。
#[tokio::test(flavor = "multi_thread")]
async fn resume_omits_turn_timings_key_when_there_are_no_records() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // 旧历史：有一轮 item，但落盘行不带 turn_id / started_at / duration_ms。
    let tid = "cold-legacy-no-timings";
    seed_cold_thread_with_history(dir.path(), tid, 3);

    let resumed = rpc(
        &mut h,
        1403,
        "thread/resume",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert!(
        resumed.get("error").is_none(),
        "resume of legacy history must succeed: {resumed}"
    );
    assert!(
        resumed["result"].get("turnTimings").is_none(),
        "turnTimings must be omitted when there is no timing record: {resumed}"
    );

    h.shutdown().await;
}
