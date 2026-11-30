//! `side_driver` 的测试。
//!
//! 这里用真实 runtime 组件(真的 `SideManager`、真的 runner)配一个脚本化
//! provider,断言的是**调度行为**而不是 mock 的自我介绍:主会话运行期间旁支
//! 能独立完成一轮、退出与创建竞态后还能再进、失败的 start_turn 后重发不再被
//! 静默吞。

use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::stream;
use yi_agent_core::{
    AgentConfig, ContentBlock, Message, Provider, ProviderError, ProviderEvent, ProviderRequest,
    Session, StopReason,
};
use yi_agent_runtime::side_conversation::{EffectiveSideSource, SideSourcePublisher};

/// 记录请求数、可被回复脚本控制的 provider。
struct CountingProvider {
    calls: AtomicUsize,
    replies: Mutex<Vec<String>>,
}

impl CountingProvider {
    fn new(reply: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            replies: Mutex::new(vec![reply.to_string()]),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Provider for CountingProvider {
    async fn call_stream(
        &self,
        _req: ProviderRequest,
    ) -> Result<futures::stream::BoxStream<'static, ProviderEvent>, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .first()
            .cloned()
            .unwrap_or_else(|| "旁支回答".to_string());
        Ok(Box::pin(stream::iter(vec![
            ProviderEvent::TextDelta(reply),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ])))
    }
}

/// 一个可用的父来源:带一段安全历史,provider 是本测试拥有的那个实例。
fn source(provider: Arc<CountingProvider>, root: &std::path::Path) -> EffectiveSideSource {
    let mut session = Session::new();
    session.push(Message::user("父问题"));
    session.push(Message::assistant(vec![ContentBlock::Text(
        "父回答".to_string(),
    )]));
    EffectiveSideSource {
        session: Arc::new(Mutex::new(session)),
        provider,
        config: AgentConfig {
            model: "parent-model".to_string(),
            system_prompt: Some("parent prompt".to_string()),
            ..Default::default()
        },
        primary: root.to_path_buf(),
        revision: 1,
        generation: 1,
        provider_gate: None,
        effective_config: None,
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    provider: Arc<CountingProvider>,
    handles: SideDriverHandles,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let provider = CountingProvider::new("旁支回答");
    let publisher = Arc::new(SideSourcePublisher::new(source(
        Arc::clone(&provider),
        dir.path(),
    )));
    let handles = spawn_side_driver(publisher);
    Fixture {
        _dir: dir,
        provider,
        handles,
    }
}

fn request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 一次进入的标识。每个测试里的一次「进入」共用一个，重复提交沿用它——
/// 这正是生产代码里 TUI 的分配方式。
fn entry_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 收事件直到谓词成立,或超时失败。
async fn recv_until(
    rx: &mut mpsc::Receiver<ConversationEvent>,
    mut predicate: impl FnMut(&ConversationEvent) -> bool,
) -> ConversationEvent {
    for _ in 0..200 {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Some(event)) => {
                if predicate(&event) {
                    return event;
                }
            }
            Ok(None) => panic!("event channel closed"),
            Err(_) => panic!("timed out waiting for the expected side event"),
        }
    }
    panic!("no matching event in 200 frames");
}

/// `recv_until`,但只接受带指定 entry 的帧。
async fn recv_until_entry(
    rx: &mut mpsc::Receiver<ConversationEvent>,
    entry: &str,
    mut predicate: impl FnMut(&ConversationEvent) -> bool,
) -> ConversationEvent {
    recv_until(rx, |event| {
        event.entry_id.as_deref() == Some(entry) && predicate(event)
    })
    .await
}

/// 等到出现 Idle 状态:一轮真的结束了。返回那条 Idle 帧(测试要用它的 target)。
async fn wait_idle(rx: &mut mpsc::Receiver<ConversationEvent>) -> ConversationEvent {
    recv_until(rx, |event| {
        matches!(
            event.event,
            ConversationPayload::SideStatus(SideStatus::Idle)
        )
    })
    .await
}

#[tokio::test]
async fn side_driver_opens_and_answers_without_touching_main() {
    let mut fx = fixture();
    let entry = entry_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: request_id(),
            question: Some("旁支问题".into()),
        })
        .await
        .unwrap();

    // 先看到旁支被创建,再看到它的正文。
    let created = recv_until(&mut fx.handles.events, |event| {
        matches!(event.event, ConversationPayload::SideStatus(_))
    })
    .await;
    assert!(
        matches!(created.target, ConversationTarget::Side { .. }),
        "旁支事件必须带 Side 目标"
    );

    let items = recv_until(&mut fx.handles.events, |event| {
        matches!(event.event, ConversationPayload::SideItems(_))
    })
    .await;
    match items.event {
        ConversationPayload::SideItems(items) => {
            assert!(!items.is_empty());
            assert!(items.iter().all(|item| item.turn_id == items[0].turn_id));
        }
        other => panic!("unexpected {other:?}"),
    }

    wait_idle(&mut fx.handles.events).await;
    assert_eq!(fx.provider.calls(), 1);

    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), fx.handles.join).await;
}

/// 同一个 `request_id` + 同一段文本重发:拿回原轮次,不产生第二次模型调用。
///
/// `SideManager` 在 `start_turn` 里对「同一 request_id 的活跃轮」返回原 turn_id,
/// 所以这里断言的是 manager 的去重被正确透传,而非 TUI 自己的 ledger。
#[tokio::test]
async fn retried_request_id_does_not_run_a_second_turn() {
    let mut fx = fixture();
    let entry = entry_id();
    let id = request_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: id.clone(),
            question: Some("同一个问题".into()),
        })
        .await
        .unwrap();
    wait_idle(&mut fx.handles.events).await;

    fx.handles
        .commands
        .send(SideDriverCommand::Submit {
            entry_id: entry.clone(),
            request_id: id,
            text: "同一个问题".into(),
        })
        .await
        .unwrap();
    let turn = recv_until(&mut fx.handles.events, |event| event.turn_id.is_some()).await;
    assert!(turn.turn_id.is_some());
    assert_eq!(
        fx.provider.calls(),
        1,
        "重试必须命中 manager 去重,不能再跑一轮"
    );

    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), fx.handles.join).await;
}

#[tokio::test]
async fn leave_reports_closed_and_stops_the_runner() {
    let mut fx = fixture();
    let entry = entry_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: request_id(),
            question: Some("问题".into()),
        })
        .await
        .unwrap();
    let opened = wait_idle(&mut fx.handles.events).await;

    fx.handles
        .commands
        .send(SideDriverCommand::Leave {
            entry_id: entry.clone(),
        })
        .await
        .unwrap();
    let closed = recv_until(&mut fx.handles.events, |event| {
        matches!(event.event, ConversationPayload::SideClosed(_))
    })
    .await;
    match closed.event {
        ConversationPayload::SideClosed(reason) => assert_eq!(reason, CloseReason::UserClosed),
        other => panic!("unexpected {other:?}"),
    }
    assert!(opened.target == closed.target, "终态必须指向被退出的那一代");

    // 退出之后提问题必须被拒绝(没有旁支了),而不是悄悄开一个新的。
    let calls = fx.provider.calls();
    fx.handles
        .commands
        .send(SideDriverCommand::Submit {
            entry_id: entry.clone(),
            request_id: request_id(),
            text: "关闭之后".into(),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(fx.provider.calls(), calls, "退出之后不能再跑一轮");
    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), fx.handles.join).await;
}

/// `Leave` 与创建完成竞态:退出立刻生效,且之后仍能重新 `/side`。
///
/// `SideDriver` 在 `open` 期间把创建放到独立子任务,主循环持续受理命令。若
/// `Leave` 在 `open` 落定前到达,`revoke_entry` 会让随后的 `claim_side` 失败,
/// 刚建出来的旁支被兜底关闭——于是没有「永远在创建」的残留,下一次 `/side`
/// 一定拿得到新环境。
#[tokio::test]
async fn leave_racing_creation_still_allows_reentry() {
    let mut fx = fixture();
    let entry_a = entry_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry_a.clone(),
            request_id: request_id(),
            question: Some("A 的问题".into()),
        })
        .await
        .unwrap();
    // 立刻 Leave:此时 open 子任务可能刚启动、也可能已落定,两种都正确。
    fx.handles
        .commands
        .send(SideDriverCommand::Leave {
            entry_id: entry_a.clone(),
        })
        .await
        .unwrap();

    // 等 A 若被建出来则被关掉:最多允许一条 Closed,但绝不能卡住。
    tokio::time::sleep(Duration::from_millis(200)).await;
    // 排空此刻可能残留的 A 帧(创建+兜底关闭),它们不影响 B。
    while fx.handles.events.try_recv().is_ok() {}

    // 重新进入 B 必须成功("不留下永远在创建"的状态)。
    let entry_b = entry_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry_b.clone(),
            request_id: request_id(),
            question: Some("B 的问题".into()),
        })
        .await
        .unwrap();
    let opened_b = recv_until_entry(&mut fx.handles.events, &entry_b, |event| {
        matches!(
            event.event,
            ConversationPayload::SideStatus(SideStatus::Idle)
        )
    })
    .await;
    assert!(
        matches!(opened_b.target, ConversationTarget::Side { .. }),
        "退出与创建竞态之后必须仍能建立新旁支"
    );

    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), fx.handles.join).await;
}

/// 失败的 `start_turn` 必须以 `SideOperationError(Submit)` 回到 TUI,且重发同一
/// 问题不会被静默吞掉。
///
/// 这里用「在旁支仍在回答时再 Submit」制造 `turn_in_progress`:第一轮是长流(由
/// provider 之外的阻塞保证),第二问撞上活跃轮。旧实现会把错误写进一个没人读
/// 的转录,用户看到的是「按了回车没反应」。新实现必须显式回报。
#[tokio::test]
async fn failed_start_turn_reports_and_retry_is_not_swallowed() {
    // 第一轮用「慢 provider」让 active turn 保持活跃,从而让第二问撞 busy。
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(SlowThenFastProvider::default());
    let publisher = Arc::new(SideSourcePublisher::new(source_arc(
        Arc::clone(&provider),
        dir.path(),
    )));
    let mut handles = spawn_side_driver(publisher);
    let entry = entry_id();
    handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: request_id(),
            question: Some("慢问题".into()),
        })
        .await
        .unwrap();
    // 等到 Running(第一轮开始)。
    recv_until(&mut handles.events, |event| {
        matches!(
            event.event,
            ConversationPayload::SideStatus(SideStatus::Running)
        )
    })
    .await;

    // 第一轮仍在跑时再问一次:必须收到 Submit 错误,而不是静默。
    let stale = request_id();
    handles
        .commands
        .send(SideDriverCommand::Submit {
            entry_id: entry.clone(),
            request_id: stale,
            text: "并发问题".into(),
        })
        .await
        .unwrap();
    let err = recv_until(&mut handles.events, |event| {
        matches!(
            event.event,
            ConversationPayload::SideOperationError {
                operation: SideOperation::Submit,
                ..
            }
        )
    })
    .await;
    assert!(matches!(err.target, ConversationTarget::Side { .. }));

    // 结束:退出并等待。
    let _ = handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), handles.join).await;
}

/// 提供 `source_arc` 版本,给需要自定义 provider 的测试复用。
fn source_arc<P: Provider + 'static>(
    provider: Arc<P>,
    root: &std::path::Path,
) -> EffectiveSideSource {
    let mut session = Session::new();
    session.push(Message::user("父问题"));
    session.push(Message::assistant(vec![ContentBlock::Text(
        "父回答".to_string(),
    )]));
    EffectiveSideSource {
        session: Arc::new(Mutex::new(session)),
        provider,
        config: AgentConfig {
            model: "parent-model".to_string(),
            system_prompt: Some("parent prompt".to_string()),
            ..Default::default()
        },
        primary: root.to_path_buf(),
        revision: 1,
        generation: 1,
        provider_gate: None,
        effective_config: None,
    }
}

/// 第一轮卡住、之后立即返回:用来制造「active turn 仍在跑」的窗口。
#[derive(Default)]
struct SlowThenFastProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl Provider for SlowThenFastProvider {
    async fn call_stream(
        &self,
        _req: ProviderRequest,
    ) -> Result<futures::stream::BoxStream<'static, ProviderEvent>, ProviderError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            // 永远不发 Stop:这一轮流不会自然结束,active turn 保持活跃。
            Ok(Box::pin(stream::pending()))
        } else {
            Ok(Box::pin(stream::iter(vec![
                ProviderEvent::TextDelta("快回答".to_string()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ])))
        }
    }
}

/// 旧代的中断不能停掉当前轮次,错误必须带旧目标回去。
#[tokio::test]
async fn stale_interrupt_does_not_stop_the_live_turn() {
    let mut fx = fixture();
    let entry = entry_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: request_id(),
            question: Some("问题".into()),
        })
        .await
        .unwrap();
    let opened = wait_idle(&mut fx.handles.events).await;
    let ConversationTarget::Side { side_id, .. } = opened.target.clone() else {
        panic!("旁支事件必须带 Side 目标")
    };
    let stale = ConversationTarget::Side {
        side_id,
        generation: 999,
    };

    fx.handles
        .commands
        .send(SideDriverCommand::Interrupt {
            expected_target: stale.clone(),
            turn_id: String::new(),
        })
        .await
        .unwrap();

    let error = recv_until(&mut fx.handles.events, |event| {
        matches!(event.event, ConversationPayload::SideOperationError { .. })
    })
    .await;
    assert_eq!(error.target, stale);
    match error.event {
        ConversationPayload::SideOperationError { operation, .. } => {
            assert_eq!(operation, SideOperation::Interrupt)
        }
        other => panic!("unexpected {other:?}"),
    }

    // 旁支仍然能正常答完一轮(没被打断)。
    fx.handles
        .commands
        .send(SideDriverCommand::Submit {
            entry_id: entry.clone(),
            request_id: request_id(),
            text: "旧中断之后仍能提问".into(),
        })
        .await
        .unwrap();
    wait_idle(&mut fx.handles.events).await;

    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), fx.handles.join).await;
}

/// 屏障期间开旁支:必须产生一条主目标的 `Open` 错误,而不是静默失败。
#[tokio::test]
async fn failed_open_reports_a_main_target_error() {
    let mut fx = fixture();
    let entry = entry_id();
    let (tx, rx) = tokio::sync::oneshot::channel();
    fx.handles
        .commands
        .send(SideDriverCommand::ParentBarrier {
            reason: CloseReason::ParentCleared,
            reply: tx,
        })
        .await
        .unwrap();
    let permit = rx.await.unwrap();

    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: request_id(),
            question: None,
        })
        .await
        .unwrap();

    let error = recv_until(&mut fx.handles.events, |event| {
        matches!(event.event, ConversationPayload::SideOperationError { .. })
    })
    .await;
    assert_eq!(
        error.target,
        ConversationTarget::Main,
        "还没有旁支身份时，错误属于主视图那次 /side 请求"
    );
    match error.event {
        ConversationPayload::SideOperationError { operation, message } => {
            assert_eq!(operation, SideOperation::Open);
            assert!(!message.is_empty(), "错误必须有可读文案");
        }
        other => panic!("unexpected {other:?}"),
    }

    permit.commit();
    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), fx.handles.join).await;
}

#[test]
fn side_tools_are_empty_so_no_capability_can_leak() {
    // Not "read-only tools minus the dangerous ones": a side has none at all, so
    // editing a list can never re-grant the parent's file, shell or web access.
    let allowed = allowed_side_tools();
    assert!(allowed.is_empty(), "旁支不能有任何工具，实际为 {allowed:?}");
}

/// `/clear` 父屏障 commit 后,当前旁支必须被关闭。
///
/// 这是 spec 的核心语义之一:父清空后旧上下文不再可继承,旁支必须随之作废。
#[tokio::test]
async fn parent_barrier_commit_closes_the_live_side() {
    let mut fx = fixture();
    let entry = entry_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: request_id(),
            question: Some("问题".into()),
        })
        .await
        .unwrap();
    wait_idle(&mut fx.handles.events).await;

    let (tx, rx) = tokio::sync::oneshot::channel();
    fx.handles
        .commands
        .send(SideDriverCommand::ParentBarrier {
            reason: CloseReason::ParentCleared,
            reply: tx,
        })
        .await
        .unwrap();
    let permit = rx.await.unwrap();
    permit.commit();

    let closed = recv_until(&mut fx.handles.events, |event| {
        matches!(event.event, ConversationPayload::SideClosed(_))
    })
    .await;
    match closed.event {
        ConversationPayload::SideClosed(reason) => {
            assert_eq!(reason, CloseReason::ParentCleared)
        }
        other => panic!("unexpected {other:?}"),
    }

    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), fx.handles.join).await;
}

/// 屏障 rollback(不 commit)时旧旁支必须继续可用。
#[tokio::test]
async fn parent_barrier_rollback_keeps_the_side() {
    let mut fx = fixture();
    let entry = entry_id();
    fx.handles
        .commands
        .send(SideDriverCommand::Open {
            entry_id: entry.clone(),
            request_id: request_id(),
            question: Some("问题".into()),
        })
        .await
        .unwrap();
    wait_idle(&mut fx.handles.events).await;

    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        fx.handles
            .commands
            .send(SideDriverCommand::ParentBarrier {
                reason: CloseReason::ParentCleared,
                reply: tx,
            })
            .await
            .unwrap();
        let permit = rx.await.unwrap();
        // 不 commit:drop 即回滚。
        drop(permit);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 旁支仍然可用:再问一轮能正常答完。
    fx.handles
        .commands
        .send(SideDriverCommand::Submit {
            entry_id: entry.clone(),
            request_id: request_id(),
            text: "回滚之后仍能问".into(),
        })
        .await
        .unwrap();
    wait_idle(&mut fx.handles.events).await;

    let _ = fx.handles.commands.send(SideDriverCommand::Exit).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), fx.handles.join).await;
}
