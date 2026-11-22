//! 一个回合独占的委派上下文。
//!
//! 生命周期与 `ThreadDelegation` 不同：驱动是会话级（承载 resume secret、
//! host、guardian 授权），slot 是回合级。回合末 `close_local` 之后，任何
//! 调用只能看到 `StaleTurn`，不会借到下一回合的秘密。

use crate::delegation::{DelegationFailure, PreparedTurn, ThreadDelegation};
use crate::session_delegation::SessionTurnClient;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// 一次建立尝试的结果。`OnceLock` 保证只写一次，也就保证了单飞。
///
/// 带着 `ExecutionIdentity` 一起存：回合末 `record_stopped` 要它，而那个值只在
/// 建立时拿到一次。让 slot 持有它，工具与回合末逻辑就都能从同一处取，
/// 不必再让宿主在别处并行维护一份。
type Turn = Arc<SessionTurnClient>;
type Attempt = Result<(Turn, yi_agent_lifecycle::foreground::ExecutionIdentity), DelegationFailure>;

/// 建立动作。生产环境就是 `driver.prepare_turn`；测试注入一个可计数的闭包，
/// 这样不需要真的起一个 daemon 也能验证“只尝试一次”。
type Prepare = Box<dyn Fn() -> Attempt + Send + Sync>;

pub struct TurnSlot {
    turn_id: String,
    attempt: OnceLock<Attempt>,
    prepare: Prepare,
    closed: AtomicBool,
}

impl TurnSlot {
    /// 生产入口：本回合的建立动作是 `driver.prepare_turn(turn_id)`。
    ///
    /// 锁只包住同步的 `prepare_turn`，绝不跨 `.await`：`std::sync::Mutex`
    /// 的 guard 不是 `Send`，一旦有人把它带过 await 边界，编译期就会报错，
    /// 而不是在运行时变成一把静默的跨任务锁。
    pub fn new(driver: Arc<Mutex<ThreadDelegation>>, turn_id: impl Into<String>) -> Self {
        let turn_id = turn_id.into();
        let owned = turn_id.clone();
        Self {
            turn_id,
            attempt: OnceLock::new(),
            prepare: Box::new(move || {
                // 同名遮蔽：闭包捕获的是 `Arc`，锁出来的才是可变的驱动。
                let mut guard = driver
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match guard.prepare_turn(&owned) {
                    PreparedTurn::Ready { turn, execution } => Ok((turn, execution)),
                    PreparedTurn::NotReady(failure) => Err(failure),
                }
            }),
            closed: AtomicBool::new(false),
        }
    }

    /// 固定失败的夹具：只为证明 `acquire` 的行为，不构造真 turn。
    #[cfg(test)]
    pub(crate) fn for_test(
        calls: Arc<std::sync::atomic::AtomicUsize>,
        reason: &'static str,
    ) -> Arc<Self> {
        Self::for_test_with(calls, move || {
            Err(DelegationFailure::Unavailable(reason.to_string()))
        })
    }

    /// 可编程夹具：S5 需要「第 1 次失败、第 2 次成功」这种序列。
    #[cfg(test)]
    pub(crate) fn for_test_with(
        calls: Arc<std::sync::atomic::AtomicUsize>,
        prepare: impl Fn() -> Attempt + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            turn_id: "turn-test".into(),
            attempt: OnceLock::new(),
            prepare: Box::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                prepare()
            }),
            closed: AtomicBool::new(false),
        })
    }

    /// 把宿主在回合开始时那次“尽力而为”的准备结果填进来。
    ///
    /// `NotReady` 故意不填：留给 `acquire` 在调用时重试一次，而不是把一次
    /// 瞬时失败当成这回合的最终结论。
    pub fn seed(&self, prepared: PreparedTurn) {
        if let PreparedTurn::Ready { turn, execution } = prepared {
            let _ = self.attempt.set(Ok((turn, execution)));
        }
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    /// 停止新调用并关掉已经建立的 turn。
    ///
    /// 只关本地：daemon 侧的结束仍由回合末的 `finish_turn` 负责，因为那一步还要
    /// 带上停止证明。这里只保证“这一回合的 slot 不会再发出新写入”。
    pub fn close_local(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(Ok((turn, _))) = self.attempt.get() {
            turn.close_locally();
        }
    }

    /// 本回合建立成功时的那份执行身份，供回合末记录停止证明。
    pub fn execution(&self) -> Option<yi_agent_lifecycle::foreground::ExecutionIdentity> {
        match self.attempt.get() {
            Some(Ok((_, execution))) => Some(execution.clone()),
            _ => None,
        }
    }

    /// 回合末告诉 daemon 这一回合结束了。
    ///
    /// 收在这里而不是让宿主自己找 turn：turn 是 slot 的私有状态，宿主只该知道
    /// “这个回合结束了”。未建立起 turn 的回合无事可做，返回 `false` 供调用方
    /// 跳过停止证明。
    pub fn finish(&self, driver: &mut ThreadDelegation) -> bool {
        let Some(Ok((turn, _))) = self.attempt.get() else {
            return false;
        };
        driver.finish_turn(turn);
        true
    }

    /// 拿到本回合可用的 turn；没有就当场建立一次。
    pub fn acquire(&self) -> Result<Turn, DelegationFailure> {
        // 本地先判：回合已关闭的调用不必再碰驱动，也不必排队等锁。
        if self.closed.load(Ordering::Acquire) {
            return Err(DelegationFailure::Refused(
                yi_agent_lifecycle::session_delegation::SessionFailure::new(
                    yi_agent_lifecycle::session_delegation::SessionFailureCode::StaleTurn,
                    format!("turn {} was closed locally", self.turn_id),
                ),
            ));
        }
        let attempt = self.attempt.get_or_init(&self.prepare);
        match attempt {
            Ok((turn, _)) => Ok(Arc::clone(turn)),
            Err(failure) => Err(failure.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 单飞：同一回合的并发 acquire 只允许建立一次。
    #[test]
    fn session_spawn_always_available_slot_establishes_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test(Arc::clone(&calls), "no runtime");
        let first = slot.acquire();
        let second = slot.acquire();
        assert!(first.is_err() && second.is_err());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the slot must try once per turn"
        );
    }
}
