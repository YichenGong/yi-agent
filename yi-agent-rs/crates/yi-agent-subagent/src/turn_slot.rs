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
    /// 测试缝隙：`seed` 在「已经读过 `closed`、还没安装」这个窗口里停一下。
    ///
    /// 只有本模块的 I1 竞态测试会填它。这个窗口只有一次 `set` 那么宽，靠线程
    /// 调度去撞是撞不出来的；而它正是 `closed` 与安装顺序唯一可能倒置的地方，
    /// 所以用一个显式的门把顺序钉死，而不是用 sleep 去赌。生产构建里这个字段
    /// 根本不存在。
    #[cfg(test)]
    seed_window: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// 编译期断言：slot 会被 `Arc` 共享给多个工具的线程，必须可跨线程。
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TurnSlot>();
};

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
                // 先给上一回合那次未确认的关闭一次机会：它原本是一条永不清除的
                // 阻断，会让本进程内所有后续回合都派不出去。重发的是
                // `EndSessionTurn`（对未知/已关闭回合幂等），不会重放
                // `BeginSessionTurn`，所以这里没有新的副作用。
                guard.confirm_previous_close()?;
                match guard.prepare_turn(&owned) {
                    PreparedTurn::Ready { turn, execution } => Ok((turn, execution)),
                    PreparedTurn::NotReady(failure) => Err(failure),
                }
            }),
            closed: AtomicBool::new(false),
            #[cfg(test)]
            seed_window: None,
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
            #[cfg(test)]
            seed_window: None,
        })
    }

    /// 给 `seed` 装一道测试门：安装前在「读过 `closed`」与 `set` 之间回调一次。
    ///
    /// 与 `for_test_with` 同一理由留在本模块：集成测试看不到它，也不该为了
    /// 测试把它放成生产 API。
    #[cfg(test)]
    pub(crate) fn for_test_with_seed_window(
        self: Arc<Self>,
        window: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        // 这个缝隙只在测试的单线程建立阶段填一次：`seed` 之后读到的一直是它，
        // 所以不必在构造里塞一个自引用的闭包。
        let mut slot = Arc::try_unwrap(self)
            .unwrap_or_else(|_| panic!("the seed window must be installed before sharing"));
        slot.seed_window = Some(window);
        Arc::new(slot)
    }

    /// 把宿主在回合开始时那次“尽力而为”的准备结果填进来。
    ///
    /// `NotReady` 故意不填：留给 `acquire` 在调用时重试一次，而不是把一次
    /// 瞬时失败当成这回合的最终结论。
    ///
    /// 已关闭的 slot 也不填（C1）：`install_turn_tools` 的顺序是「先 seed、再
    /// 装工具」，而 `close_local()` 可能抢在这之前进来（用户中断、回合提前
    /// 结束）。此时把 turn 装进 cell，就再没有人会关它——`close_local` 已经
    /// 跑完，daemon 那边于是留着一个本宿主永不触碰的“活”回合。正确做法是
    /// 不安装、只把传进来的 turn 就地关掉，cell 保持为空，`acquire()` 随后
    /// 给出 `StaleTurn`。
    ///
    /// 反过来也要成立（I1）：上面那次 `closed` 读与下面的安装之间还有一道缝，
    /// `close_local()` 可能正落在这道缝里——它看到的 cell 还是空的，所以什么都没
    /// 关。安装成功后必须再判一次 `closed` 并补关，否则同样留一个没人关的活回合。
    pub fn seed(&self, prepared: PreparedTurn) {
        let PreparedTurn::Ready { turn, execution } = prepared else {
            return;
        };
        if self.closed.load(Ordering::Acquire) {
            // 已经是关闭态：这个 turn 不会交出去，所以就是它的最后一站。
            // 判 `is_closed` 只为避免重复写同一个标志，语义不变。
            if !turn.is_closed() {
                turn.close_locally();
            }
            tracing::warn!(
                turn_id = %turn.context().turn_id,
                slot_turn_id = %self.turn_id,
                "the turn slot is already closed; the seeded turn was closed instead"
            );
            return;
        }
        // 测试门：正好站在「读过 `closed`」与 `set` 之间，让 I1 的竞态可复现。
        #[cfg(test)]
        if let Some(window) = self.seed_window.as_ref() {
            window();
        }
        match self.attempt.set(Ok((Arc::clone(&turn), execution))) {
            Ok(()) => {
                // 安装成功也不算完：`closed` 是在这道门之前读的，`close_local()` 可能
                // 正好落在「读到 false」与「装进 cell」之间。那一刻它的
                // `attempt.get()` 只能看到空 cell，于是什么都没关；而 seed 之后
                // 本回合可能一次 `acquire()` 都不会有（工具没被调用过），这个 turn
                // 就永远没人关，daemon 那边留着一个本宿主不再触碰的“活”回合。
                //
                // 与 `acquire` 同一套补救：装完再判一次 `closed`，补关一次。判
                // `is_closed` 保证最多关一次；只在 `set` 成功时补关，也保证绝不会
                // 关到「不是 cell 里那份」的 turn（set 失败时 cell 里那一份可能正在用）。
                //
                // 顺序本身就是不变量：先读 `closed`（Acquire）、后关且 `close_local`
                // 以 Release 写，所以要么这里看见关闭，要么它看见非空 cell 自己关掉，
                // 两边不可能都漏。
                if self.closed.load(Ordering::Acquire) && !turn.is_closed() {
                    turn.close_locally();
                    tracing::warn!(
                        turn_id = %turn.context().turn_id,
                        slot_turn_id = %self.turn_id,
                        "the turn slot closed while seeding; the installed turn was closed too"
                    );
                }
            }
            Err(returned) => {
                // `set` 失败只有两种来路：重复 seed，或 seed 与已经建立的
                // `acquire` 撞车。两种情况下传进来的 turn 都不会再被使用，
                // 所以这里就是它的最后一站：不关就等于在 daemon 那边留一个
                // 本宿主永远不会再碰的“活” turn。
                //
                // 只关「不是 cell 里那份」的 turn：重复 seed 可能传同一个 `Arc`，
                // 那时关它就等于把正在用的 turn 关掉，是误伤。
                let stored = match self.attempt.get() {
                    Some(Ok((stored, _))) => Some(Arc::clone(stored)),
                    _ => None,
                };
                let stranded = !stored.is_some_and(|stored| Arc::ptr_eq(&stored, &turn));
                if stranded {
                    turn.close_locally();
                }
                tracing::warn!(
                    turn_id = %turn.context().turn_id,
                    slot_turn_id = %self.turn_id,
                    stranded,
                    "the turn slot was already filled; the seeded turn is not in use"
                );
                // `returned` 持有刚尝试写入的那份 Arc，显式丢弃以释放引用。
                drop(returned);
            }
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
    ///
    /// # 不要握着驱动的 `MutexGuard` 调它
    ///
    /// 建立动作会去取同一把 `Arc<Mutex<ThreadDelegation>>`，而
    /// `std::sync::Mutex` 不可重入：调用方在持锁状态下进来会自己死锁。
    pub fn acquire(&self) -> Result<Turn, DelegationFailure> {
        // 本地先判：回合已关闭的调用不必再碰驱动，也不必排队等锁。
        if self.closed.load(Ordering::Acquire) {
            return Err(self.stale_turn());
        }
        // 注意：`get_or_init` 在建立闭包 panic 时会留下空 cell，之后同一回合的
        // `acquire` 会再跑一次 `prepare`，也就是重放 `begin_session_turn`。
        // 这里不加 catch 层：闭包 panic 属于进程级缺陷，掩盖它比重放更危险。
        let attempt = self.attempt.get_or_init(&self.prepare);
        if self.closed.load(Ordering::Acquire) {
            // 关闭与建立之间有个窗口：`close_local` 在 cell 还空着时进来，它的
            // `attempt.get()` 只能看到 `None`，于是什么都没关，随后这里才把
            // turn 建起来。daemon 侧那一刻建的正是当前回合，它的写入会被接受，
            // 所以必须在交出 client 之前补关一次，并给出同样的拒绝。
            //
            // 用 `is_closed` 判而不是无条件关：已建立的路径上 `close_local`
            // 已经关过它了，这里再关一次只是重复写同一个标志；反过来，用
            // “进函数时 cell 是否为空”来判断会漏掉 seed 与 close 撞车的路径。
            if let Ok((turn, _)) = attempt
                && !turn.is_closed()
            {
                turn.close_locally();
            }
            return Err(self.stale_turn());
        }
        match attempt {
            Ok((turn, _)) => Ok(Arc::clone(turn)),
            Err(failure) => Err(failure.clone()),
        }
    }

    /// 回合已关闭时唯一的答复。与 `SessionTurnClient::ensure_open` 用同一个码，
    /// 宿主不必为“slot 关了”再理解第三种说法。
    fn stale_turn(&self) -> DelegationFailure {
        DelegationFailure::Refused(yi_agent_lifecycle::session_delegation::SessionFailure::new(
            yi_agent_lifecycle::session_delegation::SessionFailureCode::StaleTurn,
            format!("turn {} was closed locally", self.turn_id),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::RuntimeHandle;
    use std::path::PathBuf;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use yi_agent_lifecycle::foreground::{ExecutionIdentity, ExecutionKind, SecretCapability};
    use yi_agent_lifecycle::session_delegation::{
        SessionFailure, SessionFailureCode, SessionFence, SessionRef, SessionTurn,
    };

    /// 手搓一个不连任何 daemon 的 turn client：只关心它的 `closed` 标志。
    fn fake_turn_client() -> SessionTurnClient {
        SessionTurnClient::new(
            RuntimeHandle {
                socket_path: PathBuf::from("/tmp/yi-agent-turn-slot-test.sock"),
                workspace_root: PathBuf::from("/tmp"),
                session_id: "session-test".to_string(),
                task_id: "task-test".to_string(),
                capability: "binding-secret".to_string(),
            },
            SessionTurn {
                fence: SessionFence {
                    root: SessionRef {
                        session_id: "session-test".to_string(),
                        root_id: "root-test".to_string(),
                    },
                    generation: "generation-1".to_string(),
                    binding_epoch: 1,
                    driver_epoch: 1,
                },
                turn_id: "turn-test".to_string(),
                capability: SecretCapability::new("turn-secret"),
            },
        )
    }

    fn fake_execution() -> ExecutionIdentity {
        ExecutionIdentity {
            execution_id: "execution-test".to_string(),
            task_id: "task-test".to_string(),
            attempt_id: "attempt-test".to_string(),
            kind: ExecutionKind::Driver,
        }
    }

    /// 取出 `StaleTurn` 的拒绝，别的失败都算不符合预期。
    fn stale_turn_reason(failure: &DelegationFailure) -> String {
        match failure {
            DelegationFailure::Refused(SessionFailure { code, reason }) => {
                assert_eq!(*code, SessionFailureCode::StaleTurn, "expected StaleTurn");
                reason.clone()
            }
            other => panic!("expected a StaleTurn refusal, got {other:?}"),
        }
    }

    /// 取失败侧。`Result::expect_err` 要求 `Ok` 侧实现 `Debug`，而
    /// `SessionTurnClient` 故意不实现（它握着回合秘密），所以这里手写。
    fn expect_failure(result: Result<Turn, DelegationFailure>) -> DelegationFailure {
        match result {
            Ok(_) => panic!("expected a failure"),
            Err(failure) => failure,
        }
    }

    /// 单飞：同一回合的重复 acquire 只允许建立一次，且缓存的是同一个失败。
    #[test]
    fn session_spawn_always_available_slot_establishes_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test(Arc::clone(&calls), "no runtime");
        let first = slot.acquire();
        let second = slot.acquire();
        // 失败也要被缓存：两次拿到的必须是同一份理由，而不是各自重新试一次。
        let first = expect_failure(first);
        let second = expect_failure(second);
        assert_eq!(
            first,
            DelegationFailure::Unavailable("no runtime".to_string())
        );
        assert_eq!(first, second, "the cached failure must not be re-derived");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the slot must try once per turn"
        );
    }

    /// 单飞必须是跨线程的：并发进来的调用只能有一个真正建立。
    #[test]
    fn session_spawn_always_available_slot_is_single_flight_across_threads() {
        const THREADS: usize = 8;
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test_with(Arc::clone(&calls), || {
            // 拖住建立动作，让所有线程都挤进 `get_or_init` 的窗口里。
            std::thread::sleep(std::time::Duration::from_millis(50));
            Err(DelegationFailure::Unavailable("no runtime".to_string()))
        });
        let gate = Barrier::new(THREADS);
        let reasons = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let slot = Arc::clone(&slot);
                    let gate = &gate;
                    scope.spawn(move || {
                        // 先对齐起跑线，再一起冲进 acquire。
                        gate.wait();
                        expect_failure(slot.acquire())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("worker thread panicked"))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "concurrent acquires must establish the turn once"
        );
        let expected = DelegationFailure::Unavailable("no runtime".to_string());
        for reason in &reasons {
            assert_eq!(
                reason, &expected,
                "every thread must see the cached failure"
            );
        }
    }

    /// S5: a seeded failure is not a verdict. The first call still establishes,
    /// and later calls share that one attempt.
    #[test]
    fn session_spawn_always_available_seeded_failure_still_establishes_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test(Arc::clone(&calls), "the seeded prepare failed");
        // 回合开始那次尽力而为失败：`seed` 故意不写，slot 保持空白。
        slot.seed(PreparedTurn::NotReady(DelegationFailure::Unavailable(
            "the seeded prepare failed".into(),
        )));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "seed must not prepare");

        let first = slot.acquire();
        let second = slot.acquire();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the first call establishes, the second shares the same attempt"
        );
        assert_eq!(
            format!("{:?}", expect_failure(first)),
            format!("{:?}", expect_failure(second))
        );
    }

    /// S6: a closed slot refuses with the stable `StaleTurn` code and never prepares.
    ///
    /// 放在本 crate 的测试模块里：`for_test` 是 `#[cfg(test)] pub(crate)`，集成
    /// 测试看不到它，也不该为了测试把它放成生产 API。
    #[test]
    fn session_spawn_always_available_closed_slot_reports_stale_turn() {
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test(Arc::clone(&calls), "the daemon is down");
        slot.close_local();
        let failure = expect_failure(slot.acquire());
        assert_eq!(failure.code(), "stale_turn");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a closed slot must not even try to prepare"
        );
    }

    /// C1: slot 先关、seed 后端上来，不能把这回合的 turn “装进”一个已关闭的 slot。
    ///
    /// `install_turn_tools` 的顺序是「先 `slot.seed(prepared)`，再装工具」。如果
    /// `close_local()` 抢在这之前（用户中断、回合提前结束），而 `seed` 只看
    /// `OnceLock` 空不空，它就会把 turn 装进去；此后 `close_local` 已经跑完，
    /// 没人会再关这个 turn —— daemon 那边留一个本宿主永不触碰的“活”回合。
    ///
    /// 正确行为：已关闭的 slot 不安装任何尝试，只把传进来的 `Ready` turn 就地
    /// 关掉（本地封），cell 保持为空，于是 `acquire()` 给出 `StaleTurn`。
    #[test]
    fn session_spawn_always_available_seed_after_close_is_not_installed() {
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test(Arc::clone(&calls), "the daemon is down");
        slot.close_local();
        let seeded = Arc::new(fake_turn_client());
        slot.seed(PreparedTurn::Ready {
            turn: Arc::clone(&seeded),
            execution: fake_execution(),
        });
        assert!(
            seeded.is_closed(),
            "a turn seeded into a closed slot must be closed, not left open"
        );
        assert!(
            slot.execution().is_none(),
            "a closed slot must not adopt the seeded attempt"
        );
        let failure = expect_failure(slot.acquire());
        assert_eq!(
            stale_turn_reason(&failure),
            "turn turn-test was closed locally"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a closed slot must not prepare, seeded or not"
        );
    }

    /// I1：`seed` 自己的「读 `closed` → 安装」窗口里撞进 `close_local`，也必须补关。
    ///
    /// 这是 C1 的另一半，也是最容易漏的一半：`close_local()` 进得来、却发现
    /// cell 还空着，于是什么都没关；随后 `seed` 把 turn 装进 cell，而本回合未必
    /// 再调任何工具，`acquire()` 也就不会来补这一刀。daemon 那边于是留着一个
    /// 谁都不会关的“活”回合。
    ///
    /// 用 `for_test_with_seed_window` 把顺序钉死，而不是用 sleep 赌调度：回调
    /// 正好发生在「读过 `closed`」与 `attempt.set` 之间，在那里关 slot 即可。
    /// 生产构建里没有这个缝隙字段，所以这条测试是唯一能命中该窗口的入口。
    #[test]
    fn session_spawn_always_available_seed_racing_close_still_closes_the_turn() {
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Barrier::new(2));
        // 回调跑在 seed 的线程上：报告「已进窗口」，等测试关完 slot 再放行。
        // 只有 `Sender`/`Barrier` 这类 `Sync` 的东西才能进来。
        let (entered_tx, entered_rx) = mpsc::channel();
        let entered = Arc::new(Mutex::new(Some(entered_tx)));
        let window = {
            let gate = Arc::clone(&gate);
            Arc::new(move || {
                let sender = entered
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                    .expect("the seed window ran twice");
                sender.send(()).expect("the test is still waiting");
                gate.wait();
            })
        };
        // 必须在 clone 之前装：装缝隙要求 `Arc` 还是唯一的。
        let slot = TurnSlot::for_test_with_seed_window(
            TurnSlot::for_test_with(Arc::clone(&calls), || {
                unreachable!("this test must never establish a turn, only seed one")
            }),
            window,
        );
        let seeded = Arc::new(fake_turn_client());
        std::thread::scope(|scope| {
            let handle = {
                let slot = Arc::clone(&slot);
                let seeded = Arc::clone(&seeded);
                scope.spawn(move || {
                    slot.seed(PreparedTurn::Ready {
                        turn: seeded,
                        execution: fake_execution(),
                    });
                })
            };
            entered_rx
                .recv()
                .expect("seed must stop inside its closed/install window");
            // 此刻 seed 已经读到“未关闭”，但 cell 还是空的：close_local 只能
            // 看到空 cell，于是它自己关不到任何东西。
            slot.close_local();
            gate.wait();
            handle.join().expect("seed thread panicked")
        });
        // prepare 一次都不许跑：本测试的 turn 只能是 seed 交进来的那一个。
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "seed must not prepare anything"
        );
        assert!(
            slot.execution().is_some(),
            "the racing seed did install its attempt (the window is real)"
        );
        assert!(
            seeded.is_closed(),
            "a turn installed while the slot closed must be closed by seed's re-check, \
             or the daemon is left with an open turn nobody owns"
        );
        // 之后照常拒绝，且不会重跑建立。
        let failure = expect_failure(slot.acquire());
        assert_eq!(
            stale_turn_reason(&failure),
            "turn turn-test was closed locally"
        );
    }

    /// 关闭与建立撞车：`close_local` 在 cell 还空着时进来，之后建立起来的
    /// turn 必须被补关，并且不能交给调用方。
    #[test]
    fn session_spawn_always_available_acquire_after_close_does_not_open_a_turn() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel();
        // 包一层 `Mutex`：`mpsc::Sender` 不是 `Sync`，而建立闭包必须是 `Sync`。
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let release = Arc::new(Barrier::new(2));
        let produced = Arc::new(Mutex::new(Vec::new()));
        let slot = {
            let release = Arc::clone(&release);
            let produced = Arc::clone(&produced);
            TurnSlot::for_test_with(Arc::clone(&calls), move || {
                let client = Arc::new(fake_turn_client());
                produced
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(Arc::clone(&client));
                // 建立已经进入（cell 仍空），把控制权交给测试去关回合。
                let sender = entered_tx
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                    .expect("the prepare closure ran twice");
                sender.send(()).expect("the test is still waiting");
                release.wait();
                Ok((client, fake_execution()))
            })
        };
        let raced = std::thread::scope(|scope| {
            let worker_slot = Arc::clone(&slot);
            let handle = scope.spawn(move || worker_slot.acquire());
            // 建立动作确实已经进到窗口里，cell 这时还是空的。
            entered_rx.recv().expect("the prepare closure never ran");
            slot.close_local();
            release.wait();
            handle.join().expect("acquire thread panicked")
        });
        let failure = expect_failure(raced);
        assert_eq!(
            stale_turn_reason(&failure),
            "turn turn-test was closed locally"
        );
        let produced = produced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(produced.len(), 1, "the slot must establish exactly once");
        assert!(
            produced[0].is_closed(),
            "the turn opened after close_local must be closed locally"
        );
        drop(produced);

        // 之后再来一次：仍然是拒绝，且不许重跑建立。
        let again = expect_failure(slot.acquire());
        assert_eq!(
            stale_turn_reason(&again),
            "turn turn-test was closed locally"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "a closed slot must not prepare again"
        );
    }
}
