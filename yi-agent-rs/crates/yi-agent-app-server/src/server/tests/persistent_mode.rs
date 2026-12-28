//! End-to-end integration tests for the app-server side of persistent mode:
//! the process flag gate, `thread/setPersistentMode`, `sleep` notifications and
//! interjection wake-up, and the non-inheritance boundary.
//!
//! They drive the real main loop through the stdio harness (same shape as
//! `peer_messaging.rs`): a mock provider scripts a `sleep` tool call and the
//! test observes the wire notifications.

use super::*;

/// Provider that calls the `sleep` tool on its first conversation request, then
/// finishes with plain text after the tool result comes back. Title requests
/// are short-circuited like the other test providers.
struct SleepCallingProvider {
    calls: AtomicUsize,
    /// Tool names advertised on the first conversation request (lets a test
    /// assert whether `sleep` is exposed).
    first_tools: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl yi_agent_core::Provider for SleepCallingProvider {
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
        // Long sleep so an interjection reliably wakes it before the timer fires;
        // if the wake-up fails the test would hang for a minute and time out.
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            self.first_tools
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .extend(req.tools.iter().map(|t| t.name.clone()));
            return Ok(futures::stream::iter(vec![
                E::ToolUseStart {
                    id: "s1".into(),
                    name: yi_agent_core::SLEEP_TOOL_NAME.into(),
                },
                E::ToolUseDelta {
                    id: "s1".into(),
                    partial_json: r#"{"seconds":60,"reason":"waiting for build"}"#.into(),
                },
                E::ToolUseEnd { id: "s1".into() },
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        Ok(futures::stream::iter(vec![
            E::TextDelta("woke up and finished".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed())
    }
}

fn sleep_provider_factory(
    provider: Arc<SleepCallingProvider>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &std::path::Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    let provider: Arc<dyn yi_agent_core::Provider> = provider;
    move |session, cwd, mode, ctx| {
        build_test_agent_with_provider(Arc::clone(&provider), session, cwd, mode, ctx)
    }
}

/// Send a JSON-RPC request and await its response while **keeping** every
/// notification that arrived in between on the harness's pending queue.
///
/// The plain `rpc` helper uses `read_matching`, which drops id-less frames
/// seen while hunting for the response — fine for tests that read only
/// notifications, wrong here because `thread/setPersistentMode` broadcasts
/// `thread/persistentModeChanged` *before* writing its response.
async fn rpc_keep_pending(
    h: &mut Harness,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    h.send(
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string(),
    )
    .await;
    h.read_matching_keep(64, |v| v.get("id") == Some(&json!(id)))
        .await
}

/// Read the next wire frame with a wall-clock budget, so a hung sleep timer
/// fails fast instead of exhausting the harness's 30s per-frame timeout on
/// something already proven stuck.
async fn next_frame(h: &mut Harness, budget: Duration) -> serde_json::Value {
    tokio::time::timeout(budget, h.read_value())
        .await
        .unwrap_or_else(|_| panic!("no wire frame within {budget:?}"))
}

/// `thread/setPersistentMode` is hidden (method not found) while the process
/// flag gate is off, and its absence is reported before any scope/param checks.
#[tokio::test(flavor = "multi_thread")]
async fn persistent_mode_rpc_returns_method_not_found_when_gate_disabled() {
    let mut h = Harness::new();
    initialize(&mut h).await;
    let started = rpc(&mut h, 2, "thread/start", json!({})).await;
    let tid = started["result"]["thread_id"]
        .as_str()
        .expect("thread id")
        .to_string();

    let resp = rpc(
        &mut h,
        3,
        "thread/setPersistentMode",
        json!({ "threadId": tid, "enabled": true }),
    )
    .await;
    assert_eq!(
        resp["error"]["code"], -32601,
        "a disabled persistent_mode gate must look like a missing method: {resp}"
    );
    h.shutdown().await;
}

/// With the gate off, even a low-scope client (`Observe`) gets `-32601`, not a
/// scope error: the capability check must run before the `Scope::Control` check
/// (spec §3.1.3). With the gate on the same Observe client is refused with
/// `-32014` (insufficient scope), proving the two checks swapped order cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn persistent_mode_rpc_gate_check_precedes_scope() {
    let mut off = (Harness::with_scope(Scope::Observe)).await;
    initialize(&mut off).await;
    let resp = rpc(
        &mut off,
        2,
        "thread/setPersistentMode",
        json!({ "threadId": "any", "enabled": true }),
    )
    .await;
    assert_eq!(
        resp["error"]["code"], -32601,
        "gate off must win over the scope check (Observe client): {resp}"
    );
    off.shutdown().await;

    let mut on_observe = (Harness::with_scope(Scope::Observe)).await;
    on_observe
        .persistent_switch
        .store(true, std::sync::atomic::Ordering::SeqCst);
    initialize(&mut on_observe).await;
    let resp = rpc(
        &mut on_observe,
        2,
        "thread/setPersistentMode",
        json!({ "threadId": "any", "enabled": true }),
    )
    .await;
    assert_eq!(
        resp["error"]["code"], -32014,
        "gate on must fall through to the Control scope check: {resp}"
    );
    on_observe.shutdown().await;
}

/// The `initialize` capability reflects the live gate (off by default, on when
/// the harness's persistent switch is flipped).
#[tokio::test(flavor = "multi_thread")]
async fn initialize_capabilities_report_persistent_mode() {
    let mut off = Harness::new();
    off.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let resp = off
        .read_matching(64, |v| v.get("id") == Some(&json!(1)))
        .await;
    assert_eq!(
        resp["result"]["capabilities"]["persistent_mode"],
        json!(false),
        "persistent_mode capability must be false when the gate is off: {resp}"
    );
    off.shutdown().await;

    let mut on = Harness::with_persistent_flag(true).await;
    on.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let resp = on
        .read_matching(64, |v| v.get("id") == Some(&json!(1)))
        .await;
    assert_eq!(
        resp["result"]["capabilities"]["persistent_mode"],
        json!(true),
        "persistent_mode capability must reflect the live gate: {resp}"
    );
    on.shutdown().await;
}

/// Enable persistent mode via RPC, run a turn whose provider calls `sleep`,
/// observe `turn/sleepStarted`, interject to wake it, observe
/// `turn/sleepEnded { wokenByUser: true }`, and let the turn finish cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn persistent_mode_end_to_end_sleep_and_interjection_wakeup() {
    let provider = Arc::new(SleepCallingProvider {
        calls: AtomicUsize::new(0),
        first_tools: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut h = Harness::with_config_and_lead(
        test_config(),
        sleep_provider_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        false,
    )
    .await;
    // The harness's persistent switch is off by default; flip the live gate on.
    h.persistent_switch.store(true, Ordering::SeqCst);
    initialize(&mut h).await;

    let started = rpc(&mut h, 2, "thread/start", json!({})).await;
    let tid = started["result"]["thread_id"]
        .as_str()
        .expect("thread id")
        .to_string();

    let set = rpc_keep_pending(
        &mut h,
        3,
        "thread/setPersistentMode",
        json!({ "threadId": tid, "enabled": true }),
    )
    .await;
    assert_eq!(
        set["result"],
        json!({ "enabled": true }),
        "setPersistentMode must echo the requested state: {set}"
    );
    let changed = read_notification(&mut h, "thread/persistentModeChanged").await;
    assert_eq!(changed["params"]["threadId"], json!(tid));
    assert_eq!(changed["params"]["enabled"], json!(true));

    // Start the turn; the provider will call `sleep` and block in the tool.
    h.send(
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "turn/start",
            "params": {
                "threadId": tid,
                "input": [{ "type": "text", "text": "wait for the build" }]
            }
        })
        .to_string(),
    )
    .await;

    // Wait for the sleep to actually start before interjecting, otherwise the
    // interjection could land before the tool subscribes to the wake channel.
    let sleep_started = loop {
        let v = next_frame(&mut h, EVENT_WAIT).await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/sleepStarted") {
            break v;
        }
    };
    assert_eq!(sleep_started["params"]["threadId"], json!(tid));
    assert_eq!(sleep_started["params"]["seconds"], json!(60));
    assert_eq!(
        sleep_started["params"]["reason"],
        json!("waiting for build"),
        "the optional reason must round-trip: {sleep_started}"
    );

    // Interject: the driver must bump the sleep wake channel.
    let interject = rpc(
        &mut h,
        5,
        "turn/interject",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": "never mind, stop waiting" }]
        }),
    )
    .await;
    assert!(
        interject.get("error").is_none(),
        "interjection must be accepted: {interject}"
    );

    // The sleep must end promptly as user-woken, well before the 60s timer.
    let sleep_ended = loop {
        let v = next_frame(&mut h, Duration::from_secs(10)).await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/sleepEnded") {
            break v;
        }
    };
    assert_eq!(sleep_ended["params"]["threadId"], json!(tid));
    assert_eq!(
        sleep_ended["params"]["wokenByUser"],
        json!(true),
        "an interjection must wake the sleep as user-woken: {sleep_ended}"
    );

    // The next provider call reports the wake-up and finishes the turn.
    let completed = loop {
        let v = next_frame(&mut h, EVENT_WAIT).await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            break v;
        }
    };
    assert_eq!(completed["params"]["thread_id"], json!(tid));
    assert_eq!(completed["params"]["status"], json!("completed"));

    // The `sleep` tool must have been advertised to the provider while enabled.
    let tools = provider
        .first_tools
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert!(
        tools.iter().any(|n| n == yi_agent_core::SLEEP_TOOL_NAME),
        "persistent mode enabled must expose the sleep tool, got {tools:?}"
    );

    h.shutdown().await;
}

/// Provider that records the tool names advertised on each conversation call
/// and finishes immediately with plain text. Title requests are short-circuited
/// and never counted.
struct ToolsRecordingProvider {
    seen_tools: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
}

#[async_trait]
impl yi_agent_core::Provider for ToolsRecordingProvider {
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
        self.seen_tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.tools.iter().map(|t| t.name.clone()).collect());
        Ok(futures::stream::iter(vec![
            E::TextDelta("ok".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed())
    }
}

fn tools_recording_factory(
    provider: Arc<ToolsRecordingProvider>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &std::path::Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    let provider: Arc<dyn yi_agent_core::Provider> = provider;
    move |session, cwd, mode, ctx| {
        build_test_agent_with_provider(Arc::clone(&provider), session, cwd, mode, ctx)
    }
}

/// Run one turn on `thread_id` and wait until it is really over: the
/// `turn/completed` notification has arrived **and** the main loop has released
/// the turn placeholder.
///
/// The broadcast is not the release (`tests/mod.rs` `wait_until_turn_released`):
/// `active_turn_id` is only cleared after the driver's `persist_and_finish_turn`
/// and the main loop's `TurnEvent::Finished` handling, so an RPC that requires
/// an idle thread (like `thread/fork`) would race the completion window.
async fn run_turn_and_wait(h: &mut Harness, id: u64, thread_id: &str, text: &str) {
    let resp = rpc_keep_pending(
        h,
        id,
        "turn/start",
        json!({ "threadId": thread_id, "input": [{ "type": "text", "text": text }] }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "turn/start must succeed: {resp}"
    );
    loop {
        let v = next_frame(h, EVENT_WAIT).await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed")
            && v["params"]["thread_id"] == json!(thread_id)
        {
            break;
        }
    }
    wait_until_turn_released(h, thread_id).await;
}

/// A newly started thread and a fork both begin with persistent mode disabled,
/// even when the source thread had it enabled.
///
/// Proof is behavioural, not just the RPC echo: the mock provider records the
/// tool names it is offered, and `sleep` is advertised only when persistent
/// mode is enabled on that session's controller.
#[tokio::test(flavor = "multi_thread")]
async fn persistent_mode_not_inherited_by_new_thread_or_fork() {
    let provider = Arc::new(ToolsRecordingProvider {
        seen_tools: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut h = Harness::with_config_and_lead(
        test_config(),
        tools_recording_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        false,
    )
    .await;
    h.persistent_switch.store(true, Ordering::SeqCst);
    initialize(&mut h).await;

    // 1. Source thread: enable persistent mode and run a turn. The provider
    //    must be offered `sleep`.
    let source = rpc(&mut h, 2, "thread/start", json!({})).await;
    let source_id = source["result"]["thread_id"]
        .as_str()
        .expect("source thread id")
        .to_string();
    let set = rpc_keep_pending(
        &mut h,
        3,
        "thread/setPersistentMode",
        json!({ "threadId": source_id, "enabled": true }),
    )
    .await;
    assert_eq!(set["result"], json!({ "enabled": true }));
    let changed = read_notification(&mut h, "thread/persistentModeChanged").await;
    assert_eq!(changed["params"]["threadId"], json!(source_id));
    assert_eq!(changed["params"]["enabled"], json!(true));

    run_turn_and_wait(&mut h, 4, &source_id, "work on the source").await;

    // 2. A brand-new thread starts disabled.
    let fresh = rpc(&mut h, 5, "thread/start", json!({})).await;
    let fresh_id = fresh["result"]["thread_id"]
        .as_str()
        .expect("fresh thread id")
        .to_string();
    run_turn_and_wait(&mut h, 6, &fresh_id, "work on the fresh thread").await;

    // 3. A fork of the enabled source also starts disabled. The fork is cold on
    //    disk; resume it in this process so a turn can run on it.
    let fork = rpc(&mut h, 7, "thread/fork", json!({ "threadId": source_id })).await;
    let fork_id = fork["result"]["thread_id"]
        .as_str()
        .expect("fork thread id")
        .to_string();
    assert_ne!(fork_id, source_id);
    let resumed =
        rpc_keep_pending(&mut h, 8, "thread/resume", json!({ "threadId": fork_id })).await;
    assert!(
        resumed.get("error").is_none(),
        "fork must resume: {resumed}"
    );
    run_turn_and_wait(&mut h, 9, &fork_id, "work on the fork").await;

    let seen = provider
        .seen_tools
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert_eq!(
        seen.len(),
        3,
        "one conversation call per turn (source, fresh, fork): {seen:?}"
    );
    let has_sleep = |tools: &[String]| tools.iter().any(|n| n == yi_agent_core::SLEEP_TOOL_NAME);
    assert!(
        has_sleep(&seen[0]),
        "the enabled source must be offered the sleep tool: {seen:?}"
    );
    assert!(
        !has_sleep(&seen[1]),
        "a brand-new thread must start with persistent mode disabled: {seen:?}"
    );
    assert!(
        !has_sleep(&seen[2]),
        "a fork must not inherit persistent mode from its source: {seen:?}"
    );

    h.shutdown().await;
}
