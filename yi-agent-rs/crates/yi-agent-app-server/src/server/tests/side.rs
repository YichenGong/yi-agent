//! `side/*` 的传输层集成测试：只有跑过真实 dispatch、桥接、runtime 管理器与
//! 传输层才成立的规则。
//!
//! 单元测试（`src/rpc/side/tests.rs`）钉形状与门禁顺序；这里钉：
//!
//! 1. 正向全链路（open → turnStart → itemUpdated → turnCompleted →
//!    turnInterrupt → close）与「通知只到 owner」。
//! 2. Observe 调不了任何 `side/*`。
//! 3. 父变更（`thread/clear` / `thread/delete`）广播 `side/closed` 并阻断并发
//!    `side/open`；被拒绝的父变更不得误关旁支。
//! 4. owner 断连自动关闭该 owner 的旁支并归还配额。
//! 5. 冷父经 `ThreadStore::load_for_activation` 打开。

use std::sync::Arc;
use std::time::Duration;

use crate::protocol::Scope;
use crate::server::tests::{
    FixedSideResolver, Harness, MergedHarness, SideBridgeFactory, initialize, read_response,
    stub_bridge_factory, test_side_bridge,
};
use yi_agent_runtime::side_conversation::{
    EffectiveSideSource, SideErrorReason, SideItem, SideItemContent, SideManagerEvent,
};

// ---------------------------------------------------------------------------
// 帧小工具
// ---------------------------------------------------------------------------

/// 发一帧，读回同一 id 的响应；期间收到的**通知**放回队列，不丢。
///
/// 不能用通用的 `read_response`：它在找响应时会直接**丢弃**非响应帧，而旁支
/// 的通知（`side/itemUpdated` 等）恰恰穿插在响应之间。丢一帧就等于后面
/// 「通知必须到」的断言永远等不到。
async fn call(
    h: &mut Harness,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        })
        .to_string(),
    )
    .await;
    call_response(h, id).await
}

/// 读响应时把通知留在 `pending` 里，只消费掉目标响应。
async fn call_response(h: &mut Harness, id: u64) -> serde_json::Value {
    h.read_matching_keep(256, |v| v.get("id") == Some(&serde_json::json!(id)))
        .await
}

/// 等某个 `method` 的通知；其间读到的响应帧不丢（放回队列），其它通知丢弃。
async fn wait_notification(h: &mut Harness, method: &str, budget: Duration) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        // A notification can arrive *between* a request and its response, so
        // `call()` stashes unmatched frames in `pending`. Drain that first —
        // otherwise a `side/closed` that landed before its response is invisible
        // here and we spin on the wire until the budget expires.
        if let Some(v) = pop_matching(&mut h.pending, method) {
            return v;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "{method} 没有在预算内到达");
        let Some(v) = h.try_read_value(left.min(Duration::from_secs(2))).await else {
            continue;
        };
        if v.get("method").and_then(|m| m.as_str()) == Some(method) {
            return v;
        }
        // Not the frame we want: a response (or another notification) must not be
        // dropped, so keep it for the next `call_response`/`wait_notification`.
        h.pending.push_back(v);
    }
}

/// Pop the first frame in `queue` whose `method` equals `method`, leaving the rest.
fn pop_matching(
    queue: &mut std::collections::VecDeque<serde_json::Value>,
    method: &str,
) -> Option<serde_json::Value> {
    let mut kept = std::collections::VecDeque::new();
    let mut found = None;
    while let Some(v) = queue.pop_front() {
        if found.is_none() && v.get("method").and_then(|m| m.as_str()) == Some(method) {
            found = Some(v);
        } else {
            kept.push_back(v);
        }
    }
    *queue = kept;
    found
}

/// 静默断言：在 `wait` 内**没有**收到以 `side/` 开头的通知。
async fn assert_no_side_notification(h: &mut Harness, wait: Duration) {
    // Any stashed frame counts too: a notification parked in `pending` is still a
    // notification the connection received.
    for v in h.pending.iter() {
        if let Some(method) = v.get("method").and_then(|m| m.as_str()) {
            assert!(
                !method.starts_with("side/"),
                "第二条连接不该收到 side 通知，但收到了 {method}: {v}"
            );
        }
    }
    let deadline = tokio::time::Instant::now() + wait;
    while let Some(left) = Some(deadline.saturating_duration_since(tokio::time::Instant::now()))
        && !left.is_zero()
    {
        let Some(v) = h.try_read_value(left).await else {
            break;
        };
        if let Some(method) = v.get("method").and_then(|m| m.as_str()) {
            assert!(
                !method.starts_with("side/"),
                "第二条连接不该收到 side 通知，但收到了 {method}: {v}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 假 provider：先回一句话再停，产生 user item + agent item + usage
// ---------------------------------------------------------------------------

struct ScriptedProvider {
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl yi_agent_core::Provider for ScriptedProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::message::{ContentBlock, Role};
        let last_user = req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        self.seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(last_user);
        Ok(Box::pin(futures::stream::iter(vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("旁支答".to_string()),
            yi_agent_core::provider::ProviderEvent::Usage(yi_agent_core::provider::TokenUsage {
                input_tokens: 10,
                output_tokens: 2,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                reasoning_tokens: None,
                input_tokens_exclude_cache: true,
            }),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ])))
    }
}

/// 固定来源：一段父历史 + 上面的 provider。旁支不读盘、不联网。
fn fixed_source(seen: Arc<std::sync::Mutex<Vec<String>>>) -> EffectiveSideSource {
    let mut session = yi_agent_core::Session::new();
    session.push(yi_agent_core::Message::user(
        "父会话的进度：已经改完 side_driver",
    ));
    session.push(yi_agent_core::Message::assistant(vec![
        yi_agent_core::ContentBlock::Text("收到".into()),
    ]));
    EffectiveSideSource {
        session: Arc::new(std::sync::Mutex::new(session)),
        provider: Arc::new(ScriptedProvider { seen }),
        config: yi_agent_core::AgentConfig {
            model: "side-model".to_string(),
            system_prompt: Some("父的提示词".to_string()),
            ..yi_agent_core::AgentConfig::default()
        },
        primary: std::path::PathBuf::from("/tmp/side-test-root"),
        revision: 1,
        generation: 1,
        provider_gate: None,
        effective_config: None,
    }
}

/// 解析器工厂：任何父 id 都返回同一份固定来源，并记录被问到的 id。
fn fixed_factory(
    seen: Arc<std::sync::Mutex<Vec<String>>>,
) -> (SideBridgeFactory, Arc<std::sync::Mutex<Vec<String>>>) {
    let asked: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked_for_resolver = Arc::clone(&asked);
    let factory: SideBridgeFactory = Arc::new(move |hub, live, workdir| {
        let resolver = Arc::new(FixedSideResolver {
            source: {
                let seen = Arc::clone(&seen);
                Arc::new(move || Ok(fixed_source(Arc::clone(&seen))))
            },
            asked: Arc::clone(&asked_for_resolver),
        });
        test_side_bridge(hub, live, resolver, workdir)
    });
    (factory, asked)
}

// ---------------------------------------------------------------------------
// 1. 正向全链路 + 定向通知
// ---------------------------------------------------------------------------

/// 正向全链路，并钉住「通知只到 owner」。
///
/// 它只有把四个 RPC、管理器、桥接的事件映射、定向投递与第二条连接串起来才
/// 成立——任何一个环节断了，这条要么拿不到通知，要么第二条连接会收到不该收的。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_turn_interrupt_close_delivers_only_to_the_owner() {
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (factory, asked) = fixed_factory(Arc::clone(&seen));
    let mut h = Harness::with_scope_and_side(Scope::Admin, Some(factory)).await;
    initialize(&mut h).await;

    // 第二条连接：同样 Admin，但它没开这条旁支，一帧 side 通知都不该收到。
    let mut other =
        Harness::with_scope_and_side(Scope::Admin, Some(stub_bridge_factory(None))).await;
    initialize(&mut other).await;

    let opened = call(
        &mut h,
        2,
        "side/open",
        serde_json::json!({"parentThreadId": "parent-1", "requestId": "req-open"}),
    )
    .await;
    let side_id = opened["result"]["side_id"]
        .as_str()
        .unwrap_or_else(|| panic!("open 必须返回 side: {opened}"))
        .to_string();
    assert_eq!(opened["result"]["status"], serde_json::json!("idle"));
    assert_eq!(opened["result"]["model"], serde_json::json!("side-model"));
    assert_eq!(
        opened["result"]["parent_thread_id"],
        serde_json::json!("parent-1")
    );
    assert_eq!(
        asked.lock().unwrap().as_slice(),
        ["parent-1".to_string()],
        "解析器必须被问过一次"
    );

    // 同一 (owner, requestId) 幂等：拿到同一个 side。
    let again = call(
        &mut h,
        3,
        "side/open",
        serde_json::json!({"parentThreadId": "parent-1", "requestId": "req-open"}),
    )
    .await;
    assert_eq!(again["result"]["side_id"], serde_json::json!(side_id));

    let started = call(
        &mut h,
        4,
        "side/turnStart",
        serde_json::json!({
            "sideId": side_id, "requestId": "req-turn", "text": "现在做到哪一步了?"
        }),
    )
    .await;
    let turn_id = started["result"]["turn_id"]
        .as_str()
        .unwrap_or_else(|| panic!("turnStart 必须返回 turn: {started}"))
        .to_string();

    // 首帧 itemUpdated 必须是这一轮的用户消息（begin_turn 立刻发出）。
    let updated = wait_notification(&mut h, "side/itemUpdated", Duration::from_secs(30)).await;
    assert_eq!(updated["params"]["side_id"], serde_json::json!(side_id));
    assert!(
        updated["params"]["seq"].as_u64().unwrap() >= 1,
        "seq 必须从 1 起: {updated}"
    );
    let first_item: crate::protocol::Item =
        serde_json::from_value(updated["params"]["item"].clone()).expect("item 必须是合法 Item");
    assert!(
        matches!(&first_item, crate::protocol::Item::UserMessage { text, .. } if text == "现在做到哪一步了?"),
        "首问必须先落成一条 user item: {first_item:?}"
    );

    // 收得到 agent 文本那一帧（证明流式增量确实被折进转录并定向发出）。
    let mut frames = 0;
    let (saw_agent, completed) = loop {
        frames += 1;
        assert!(frames < 64, "没有等到 agent 文本帧");
        let frame = wait_notification(&mut h, "side/itemUpdated", Duration::from_secs(30)).await;
        let item: crate::protocol::Item =
            serde_json::from_value(frame["params"]["item"].clone()).unwrap();
        if matches!(&item, crate::protocol::Item::AgentMessage { text, .. } if text.contains("旁支答"))
        {
            break (
                true,
                wait_notification(&mut h, "side/turnCompleted", Duration::from_secs(30)).await,
            );
        }
    };
    assert!(saw_agent, "必须收到 agent 文本的 itemUpdated");
    assert_eq!(completed["params"]["turn_id"], serde_json::json!(turn_id));
    // The pump publishes the runner's *honest* status. A turn whose core task is
    // still unwinding reports `running`; it becomes `idle` only after the join.
    // What the contract fixes is that a completion frame arrived for this turn id.
    assert!(
        matches!(
            completed["params"]["status"].as_str(),
            Some("idle") | Some("running")
        ),
        "turnCompleted status 必须是 idle 或 running: {completed}"
    );
    assert_eq!(
        completed["params"]["usage"]["total"]["input"],
        serde_json::json!(10)
    );
    assert!(
        completed["params"].get("error").is_none() || completed["params"]["error"].is_null(),
        "成功的一轮不该带 error: {completed}"
    );
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["现在做到哪一步了?".to_string()],
        "provider 必须看到这一轮的问题"
    );

    // 中断一个已完成的 turn 是幂等的 no-op。
    let interrupted = call(
        &mut h,
        5,
        "side/turnInterrupt",
        serde_json::json!({"sideId": side_id, "turnId": turn_id}),
    )
    .await;
    assert_eq!(interrupted["result"]["ok"], serde_json::json!(true));
    assert_eq!(
        interrupted["result"]["alreadyIdle"],
        serde_json::json!(true),
        "an interrupted completed turn reports alreadyIdle"
    );

    // 关闭：拿到 closed，并收到唯一一帧 side/closed。
    let closed = call(
        &mut h,
        6,
        "side/close",
        serde_json::json!({"sideId": side_id}),
    )
    .await;
    assert_eq!(closed["result"]["state"], serde_json::json!("closed"));
    let notice = wait_notification(&mut h, "side/closed", Duration::from_secs(30)).await;
    assert_eq!(notice["params"]["side_id"], serde_json::json!(side_id));
    assert_eq!(
        notice["params"]["parent_thread_id"],
        serde_json::json!("parent-1")
    );
    assert_eq!(notice["params"]["reason"], serde_json::json!("user_closed"));

    // 再关一次仍是 closed，且不多发一帧（这里的断言只是状态；重复帧会被下面的
    // 静默检查抓到）。
    let again = call(
        &mut h,
        7,
        "side/close",
        serde_json::json!({"sideId": side_id}),
    )
    .await;
    assert_eq!(again["result"]["state"], serde_json::json!("closed"));

    // 第二条连接全静默。
    assert_no_side_notification(&mut other, Duration::from_secs(2)).await;

    h.shutdown().await;
    other.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2. Observe 不得调用任何 side/*
// ---------------------------------------------------------------------------

/// 四个方法全部要求 `Control`。旧的只读 `list` / `readItems` 已删，所以 Observe
/// 端连「发现」都做不到——那是 spec §5.2 的有意收紧。
#[tokio::test]
async fn observe_scope_can_call_no_side_method() {
    let mut h = Harness::with_scope_and_side(Scope::Observe, Some(stub_bridge_factory(None))).await;
    initialize(&mut h).await;
    for (offset, (method, params)) in [
        (
            "side/open",
            serde_json::json!({"parentThreadId": "p", "requestId": "r"}),
        ),
        (
            "side/turnStart",
            serde_json::json!({"sideId": "s", "requestId": "r", "text": "x"}),
        ),
        ("side/turnInterrupt", serde_json::json!({"sideId": "s"})),
        ("side/close", serde_json::json!({"sideId": "s"})),
    ]
    .into_iter()
    .enumerate()
    {
        let v = call(&mut h, 10 + offset as u64, method, params).await;
        assert_eq!(
            v["error"]["code"],
            serde_json::json!(-32014),
            "{method} 必须对 Observe 返回 insufficient_scope: {v}"
        );
    }
    h.shutdown().await;
}

// ---------------------------------------------------------------------------
// 3. 开关关掉 => method_not_found
// ---------------------------------------------------------------------------

/// 关掉时方法「不存在」：客户端据此隐藏面板，而不是显示一个必然失败的入口。
#[tokio::test]
async fn side_methods_are_method_not_found_when_the_flag_is_off() {
    let mut h =
        Harness::with_scope_side_flag(Scope::Admin, Some(stub_bridge_factory(None)), false).await;
    initialize(&mut h).await;
    for (offset, (method, params)) in [
        (
            "side/open",
            serde_json::json!({"parentThreadId": "p", "requestId": "r"}),
        ),
        (
            "side/turnStart",
            serde_json::json!({"sideId": "s", "requestId": "r", "text": "x"}),
        ),
        ("side/turnInterrupt", serde_json::json!({"sideId": "s"})),
        ("side/close", serde_json::json!({"sideId": "s"})),
    ]
    .into_iter()
    .enumerate()
    {
        let v = call(&mut h, 20 + offset as u64, method, params).await;
        assert_eq!(
            v["error"]["code"],
            serde_json::json!(-32601),
            "{method} 关掉时必须 method_not_found: {v}"
        );
    }
    h.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. 父屏障：clear/delete 关旁支、阻断并发 open；拒绝路径不误伤
// ---------------------------------------------------------------------------

/// 一条父会话 + 它的旁支。父变更时必须先收掉旁支，再动父历史。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clearing_or_deleting_the_parent_closes_the_side_and_blocks_open() {
    for method in ["thread/clear", "thread/delete"] {
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (factory, _asked) = fixed_factory(Arc::clone(&seen));
        let mut h = Harness::with_scope_and_side(Scope::Admin, Some(factory)).await;
        initialize(&mut h).await;

        // 真实父会话：屏障只对已存在的父生效。
        h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
            .await;
        let parent = read_response(&mut h, 2).await["result"]["thread_id"]
            .as_str()
            .expect("thread/start 返回 id")
            .to_string();

        // 在真实父上开一条旁支（解析器是替身，不看磁盘）。
        let opened = call(
            &mut h,
            3,
            "side/open",
            serde_json::json!({"parentThreadId": parent, "requestId": "req-open"}),
        )
        .await;
        let side_id = opened["result"]["side_id"]
            .as_str()
            .unwrap_or_else(|| panic!("open 失败: {opened}"))
            .to_string();

        // 主循环是逐帧串行分发的，单连接内的两个请求永远不会交错，所以
        // 「clear 执行到一半时来了一次 open」无法用两条 RPC 帧复现。
        // 改为在测试任务里直接持父屏障：这正是 `thread/clear` / `thread/delete`
        // 在请求里做的事（同一 `begin_parent_change`），屏障窗口由测试独占，
        // 于是并发 `open` 必被拒。
        let bridge = h.side_bridge().expect("harness 注入过桥接");
        let reason = if method == "thread/clear" {
            yi_agent_runtime::side_conversation::CloseReason::ParentCleared
        } else {
            yi_agent_runtime::side_conversation::CloseReason::ParentDeleted
        };
        let guard = bridge.begin_parent_change(&parent, reason).await;

        // 屏障就位后，对同一父的 open 必须拿到 parent_changing。
        let blocked = call(
            &mut h,
            5,
            "side/open",
            serde_json::json!({"parentThreadId": parent, "requestId": "req-late"}),
        )
        .await;
        assert_eq!(
            blocked["error"]["code"],
            serde_json::json!(-32040),
            "{method} 的屏障窗口里并发 open 必须被挡住: {blocked}"
        );

        // 屏障结束（提交 = 父变更成功），之后同一父可以重新开旁支。
        guard.commit();

        // 旁支被销毁，主人（本连接）收到 side/closed。
        let notice = wait_notification(&mut h, "side/closed", Duration::from_secs(30)).await;
        assert_eq!(notice["params"]["side_id"], serde_json::json!(side_id));
        let expected = if method == "thread/clear" {
            "parent_cleared"
        } else {
            "parent_deleted"
        };
        assert_eq!(
            notice["params"]["reason"],
            serde_json::json!(expected),
            "{method} 的关闭原因"
        );

        let reopened = call(
            &mut h,
            6,
            "side/open",
            serde_json::json!({"parentThreadId": parent, "requestId": "req-again"}),
        )
        .await;
        assert!(
            reopened.get("result").is_some(),
            "父屏障提交后必须能重新开旁支: {reopened}"
        );
        h.shutdown().await;
    }
}

/// `thread/clear` / `thread/delete` 走真实请求路径时，也必须把该父下的旁支
/// 关掉并广播 `side/closed`（原因分别是 `parent_cleared` / `parent_deleted`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parent_lifecycle_requests_broadcast_side_closed() {
    for (method, extra, reason) in [
        ("thread/clear", serde_json::json!({}), "parent_cleared"),
        (
            "thread/delete",
            serde_json::json!({"force": true}),
            "parent_deleted",
        ),
    ] {
        let (factory, _asked) = fixed_factory(Arc::new(std::sync::Mutex::new(Vec::new())));
        let mut h = Harness::with_scope_and_side(Scope::Admin, Some(factory)).await;
        initialize(&mut h).await;

        h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
            .await;
        let parent = read_response(&mut h, 2).await["result"]["thread_id"]
            .as_str()
            .expect("thread/start 返回 id")
            .to_string();

        let opened = call(
            &mut h,
            3,
            "side/open",
            serde_json::json!({"parentThreadId": parent, "requestId": "req-open"}),
        )
        .await;
        let side_id = opened["result"]["side_id"]
            .as_str()
            .unwrap_or_else(|| panic!("open 失败: {opened}"))
            .to_string();

        let mut params = serde_json::json!({"threadId": parent});
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        let done = call(&mut h, 4, method, params).await;
        assert!(done.get("result").is_some(), "{method} 必须成功: {done}");

        let notice = wait_notification(&mut h, "side/closed", Duration::from_secs(30)).await;
        assert_eq!(notice["params"]["side_id"], serde_json::json!(side_id));
        assert_eq!(
            notice["params"]["reason"],
            serde_json::json!(reason),
            "{method} 的关闭原因"
        );
        h.shutdown().await;
    }
}

/// 拒绝路径不得误伤旁支：未知会话的 clear 必须早返回，不得关掉别的父的旁支。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_parent_change_does_not_close_the_side() {
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (factory, _asked) = fixed_factory(Arc::clone(&seen));
    let mut h = Harness::with_scope_and_side(Scope::Admin, Some(factory)).await;
    initialize(&mut h).await;

    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    let parent = read_response(&mut h, 2).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let opened = call(
        &mut h,
        3,
        "side/open",
        serde_json::json!({"parentThreadId": parent, "requestId": "req-open"}),
    )
    .await;
    let side_id = opened["result"]["side_id"].as_str().unwrap().to_string();

    // 未知会话的 clear 必须被拒（unknown thread），且不得触发任何 side/closed。
    let refused = call(
        &mut h,
        4,
        "thread/clear",
        serde_json::json!({"threadId": "no-such-thread"}),
    )
    .await;
    assert_eq!(refused["error"]["code"], serde_json::json!(-32011));
    assert_no_side_notification(&mut h, Duration::from_secs(1)).await;

    // 旁支仍可正常开第二轮：它没有被误关。
    let second = call(
        &mut h,
        5,
        "side/turnStart",
        serde_json::json!({"sideId": side_id, "requestId": "r2", "text": "还在吗?"}),
    )
    .await;
    assert!(
        second.get("result").is_some(),
        "被拒的父变更不得关掉旁支: {second}"
    );
    h.shutdown().await;
}

// ---------------------------------------------------------------------------
// 5. owner 断连 => 自动关闭 + 配额归还
// ---------------------------------------------------------------------------

/// ws 连接是 owner。断开它，宿主要在预算内把那条旁支收干净——配额是宿主级
/// 信号量，「还回来了」比「日志里写了」更硬。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owner_disconnect_closes_its_side_and_returns_quota() {
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (factory, _asked) = fixed_factory(Arc::clone(&seen));
    let mut h = MergedHarness::new_with_side(factory).await;
    let bridge = h.side_bridge();
    let before = bridge.available_sides();
    let hub = Arc::clone(&h.hub);

    // 本机 stdio 连接也要握手，否则下面那条 `side/close` 会先被
    // `not_initialized` 挡住，测不到「非 owner 被拒」。
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = h.read_value().await;

    // 第二条 ws 连接当 owner：本地 stdio 的 `local` 已被占用，而「断连自动关闭」
    // 只对非本地客户端成立（本地 EOF 是整进程退出）。
    let mut ws = h.connect_ws().await;
    crate::test_support::initialize(&mut ws).await;
    let ws_owner = hub
        .clients()
        .into_iter()
        .find(|c| c.as_str().starts_with("ws-"))
        .expect("ws 客户端必须已登记")
        .as_str()
        .to_string();

    ws_send_json(
        &mut ws,
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "side/open",
            "params": {"parentThreadId": "ws-parent", "requestId": "req-open"}
        })
        .to_string(),
    )
    .await;
    let opened = ws_read_response(&mut ws, 2).await;
    let side_id = opened["result"]["side_id"]
        .as_str()
        .unwrap_or_else(|| panic!("ws open 失败: {opened}"))
        .to_string();
    assert_eq!(
        bridge.available_sides(),
        before - 1,
        "开一条旁支必须占一个配额"
    );

    // 这条旁支归 ws 所有：本机 local 去关它必须被拒。
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "side/close",
            "params": {"sideId": side_id}
        })
        .to_string(),
    )
    .await;
    let refused = {
        let mut found = serde_json::json!(null);
        for _ in 0..64 {
            let v = h.read_value().await;
            if v.get("id") == Some(&serde_json::json!(3)) {
                found = v;
                break;
            }
        }
        found
    };
    assert_eq!(
        refused["error"]["code"],
        serde_json::json!(-32038),
        "非 owner 不得关闭旁支: {refused}"
    );

    // 关掉 ws：宿主应在预算内 close_for_owner 并归还配额。
    let _ = futures::SinkExt::close(&mut ws).await;
    drop(ws);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if bridge.available_sides() == before {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "断连后配额没有归还: available={} before={}",
            bridge.available_sides(),
            before
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 证明 ws 真的没了（否则「配额归还」可能是别的原因）。
    assert!(
        !hub.is_connected(&crate::broadcast::ClientId::from_wire(&ws_owner)),
        "断连后 ws 客户端必须已从 hub 摘除"
    );
    h.shutdown().await;
}

// ---------------------------------------------------------------------------
// 6. 冷父：经 ThreadStore::load_for_activation 打开
// ---------------------------------------------------------------------------

/// 冷父必须能开：解析不走活父表，而是 `ThreadStore::load_for_activation`。
///
/// 用真实 `ThreadStore` 造一个落盘的父，再让 `WorkspaceResolver` 在没有活父
/// 发布器的情况下解析它（那就是「冷」的定义），于是只能走读盘分支。断言来源
/// 带着父的历史，且未知 id 报 `unknown_thread`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cold_parent_opens_through_load_for_activation() {
    use crate::side_conversation::{LiveSideParents, SideParentResolver, WorkspaceResolver};
    use crate::thread_store::{ThreadMode, ThreadStore, TurnLine};
    use crate::workspace_index::WorkspaceIndex;

    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().join("proj");
    std::fs::create_dir_all(&workdir).unwrap();
    let store = ThreadStore::new(&workdir);
    let parent = "cold-parent";
    let now = 1i64;
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: parent.into(),
            cwd: workdir.display().to_string(),
            model: "cold-model".into(),
            created_at: now,
            updated_at: now,
            title: None,
            permission_mode: ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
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
            forked_from: None,
            sandbox_baseline: None,
        })
        .unwrap();
    store
        .append_turn(
            parent,
            &TurnLine::Turn {
                items: vec![crate::protocol::Item::UserMessage {
                    id: "u1".into(),
                    text: "父会话早先的进度".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                usage: None,
                usage_total: None,
                messages: vec![
                    yi_agent_core::Message::user("父会话早先的进度"),
                    yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                        "收到".into(),
                    )]),
                ],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    let mut cfg = crate::test_support::test_config();
    cfg.workdir = workdir.clone();
    cfg.model = "cold-model".into();
    cfg.provider = "anthropic".into();
    cfg.api_url = "http://127.0.0.1:1".into();
    cfg.api_key = "test-key".into();

    let workspaces = Arc::new(WorkspaceIndex::new(dir.path().join("workspaces.json")));
    let live = Arc::new(LiveSideParents::new());
    let resolver = WorkspaceResolver::new(Arc::clone(&workspaces), cfg.clone(), live);
    let store_arc = Arc::new(ThreadStore::new(&workdir));

    // 真实 source 路径：直接调解析器，断言历史来自磁盘上的父。
    let source: EffectiveSideSource = resolver.resolve(parent).await.expect("冷父必须能解析");
    let rendered = {
        let guard = source.session.lock().unwrap_or_else(|p| p.into_inner());
        serde_json::to_string(&guard.messages().to_vec()).unwrap()
    };
    assert!(
        rendered.contains("父会话早先的进度"),
        "冷父来源必须带上父的历史: {rendered}"
    );
    assert!(
        store_arc.meta_path(parent).exists(),
        "冷读不得删掉父的 meta"
    );

    // 未知 id 必须是 unknown_thread，而不是「父未启动」。
    match resolver.resolve("never-existed").await {
        Err(error) => assert_eq!(error.reason, SideErrorReason::UnknownThread),
        Ok(_) => panic!("未知父必须报错"),
    }
}

// ---------------------------------------------------------------------------
// ws 小工具（不复用 mod.rs 的私有函数，避免可见性折腾）
// ---------------------------------------------------------------------------

async fn ws_send_json<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>, line: &str)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures::SinkExt as _;
    ws.send(tokio_tungstenite::tungstenite::Message::Text(line.into()))
        .await
        .unwrap();
}

async fn ws_read_response<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    want: u64,
) -> serde_json::Value
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures::StreamExt as _;
    for _ in 0..64 {
        let msg = tokio::time::timeout(Duration::from_secs(30), ws.next())
            .await
            .expect("ws 帧超时")
            .expect("ws 流提前结束")
            .expect("ws 传输错误");
        let v: serde_json::Value =
            serde_json::from_str(msg.to_text().expect("server 发了非文本帧")).unwrap();
        if v.get("id") == Some(&serde_json::json!(want)) {
            return v;
        }
    }
    panic!("没有等到 id={want} 的 ws 响应");
}

// 让未使用的导入在只编译部分测试时不至于报警。
#[allow(dead_code)]
fn _type_check(_: Option<SideItem>, _: Option<SideItemContent>, _: Option<SideManagerEvent>) {}
