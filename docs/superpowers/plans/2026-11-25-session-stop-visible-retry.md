# 阶段一：停止上报失败可见 + 自动重试 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让"回合收尾时停止上报失败"从一行日志变成可重试、可看见的事实：下一次开回合前自动补报一次；仍失败时派活错误里写明原因。

**Architecture:** 在 `ThreadDelegation` 上记住"本回合准备退役但没报成功的执行"（`unrecorded_stop`），嵌进既有的 `confirm_previous_close` 重试时机（那里已经证明"对已关闭回合重发是幂等的"）。失败信息经既有的 `DelegationStatusUpdated` 通知与 `AdmissionClosed` 错误文案两条路到达用户。

**Tech Stack:** Rust 2024 edition（`yi-agent-subagent` / `yi-agent-app-server`）、TypeScript + vitest（`desktop/`）、`cargo nextest` 经 `just` 入口。

## Global Constraints

- 不改 `may_replace_driver(joined, tools_stopped)` 的语义；不放松 `StopUnproven`。
- 不新增 `SessionFailureCode` 变体，不改 IPC 协议版本。
- 重试只许重发 `Stopped`（幂等条件更新），绝不重发 `BeginSessionTurn`。
- 每个 task 结束前：`cargo fmt --all`，`cargo clippy --all-targets --all-features` 无新告警。
- 测试命令必须用项目入口，不要裸调 nextest：crate 级用 `just test-crate <crate>`
  （它带 `--profile ci` 与测试计数门禁），单条用
  `cargo nextest run --all-features --profile ci -p <crate> -E 'test(<name>)'`。
- 桌面用 `cd desktop && npm test`。

## File Structure

| 文件 | 职责 | 本阶段动作 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs` | driver 级状态：`unrecorded_stop`、重试、错误文案 | 改 |
| `yi-agent-rs/crates/yi-agent-subagent/src/session_delegation.rs` | 宿主级：已有 `record_stopped`，需暴露"能否重试"的判据 | 改（小） |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | 收尾失败调用点，负责把失败登记进 driver | 改 |
| `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs` | 现有 stop 相关集成测试所在 | 改（加用例） |

---

### Task 1: driver 记住"未上报的停止"

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`（`ThreadDelegation` 结构约 202-231 行，`record_stopped` 约 477-512 行）
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`

**Interfaces:**
- Consumes: `SessionHost::record_stopped(&self, evidence: StopEvidence) -> Result<(), SessionClientError>`（已存在，`session_delegation.rs:497`）
- Produces:
  - `ThreadDelegation::has_unrecorded_stop(&self) -> bool`
  - `ThreadDelegation::record_stopped(...)` 失败时把 `(ExecutionIdentity, fence 快照)` 存进 `unrecorded_stop: Option<UnrecordedStop>`

- [ ] **Step 1: 写失败测试**

在 `tests/attach_delegation.rs` 末尾追加：

```rust
#[test]
fn a_failed_stop_report_is_remembered_for_a_retry() {
    let mut driver = stopped_driver_fixture();
    // 注入一个必然失败的 record_stopped：fence 与执行不匹配，daemon 会拒绝。
    let execution = execution_fixture("exec-retry-1");
    let result = driver.record_stopped(&execution, true, true);
    assert!(result.is_err(), "the fixture must fail the report");
    assert!(
        driver.has_unrecorded_stop(),
        "a stop that could not be reported must be remembered"
    );
}

#[test]
fn a_successful_stop_report_clears_the_pending_retry() {
    let mut driver = stopped_driver_fixture();
    let execution = execution_fixture("exec-retry-2");
    // 第一次故意失败，第二次（补报）应成功并清空。
    let _ = driver.record_stopped(&execution, true, true);
    driver.force_next_stop_to_succeed_for_test();
    assert!(driver.retry_unrecorded_stop().is_ok());
    assert!(!driver.has_unrecorded_stop());
}
```

> 说明：`stopped_driver_fixture` / `execution_fixture` 若不存在，按本文件既有的
> `record_stopped(&execution, true, true)` 用例（约 1097、1867、1998 行）同型构造，
> 不要新起一套 daemon 启动代码。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(a_failed_stop_report_is_remembered_for_a_retry)'`
Expected: 编译失败，`has_unrecorded_stop` / `retry_unrecorded_stop` 不存在。

- [ ] **Step 3: 实现**

在 `delegation.rs` 的 `ThreadDelegation` 增加字段：

```rust
    /// 本回合要退役、但没能报成功的执行。
    ///
    /// 存在即意味着"daemon 那边这一行还是未结算"，下一次开回合前必须补报一次，
    /// 否则本进程后续所有 turn 都会被 `StopUnproven` 挡下。
    unrecorded_stop: Option<UnrecordedStop>,
```

在文件内定义：

```rust
/// 一次没能上报成功的停止，连同重发所需的全部事实。
struct UnrecordedStop {
    execution: yi_agent_lifecycle::foreground::ExecutionIdentity,
    joined: bool,
    tools_stopped: bool,
}
```

`record_stopped` 改为在失败时登记、成功时清除：

```rust
    pub fn record_stopped(
        &mut self,
        execution: &yi_agent_lifecycle::foreground::ExecutionIdentity,
        joined: bool,
        tools_stopped: bool,
    ) -> Result<(), SessionClientError> {
        let result = self.try_record_stopped(execution, joined, tools_stopped);
        match &result {
            Ok(()) => self.unrecorded_stop = None,
            Err(_) => {
                self.unrecorded_stop = Some(UnrecordedStop {
                    execution: execution.clone(),
                    joined,
                    tools_stopped,
                })
            }
        }
        result
    }

    /// 补报一次。幂等：`record_session_host_stop` 的条件更新对已 stopped 行不改动。
    pub fn retry_unrecorded_stop(&mut self) -> Result<(), SessionClientError> {
        let Some(pending) = self.unrecorded_stop.take() else {
            return Ok(());
        };
        let result =
            self.try_record_stopped(&pending.execution, pending.joined, pending.tools_stopped);
        if result.is_err() {
            // 失败要放回去，否则这次尝试就把唯一的重试依据丢了。
            self.unrecorded_stop = Some(pending);
        }
        result
    }

    pub fn has_unrecorded_stop(&self) -> bool {
        self.unrecorded_stop.is_some()
    }
```

把原函数体整体搬进私有 `try_record_stopped`（逻辑不变，仅改名）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(a_failed_stop_report_is_remembered_for_a_retry) or test(a_successful_stop_report_clears_the_pending_retry)'`
Expected: PASS

- [ ] **Step 5: 跑该 crate 全量，确认没破坏既有 stop 语义**

Run: `just test-crate yi-agent-subagent`
Expected: 全绿（含测试计数门禁）。特别确认 `attach_delegation.rs` 里既有 `record_stopped` 用例（1097/1867/1998）仍通过。

- [ ] **Step 6: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs \
        yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs
git commit -m "fix: remember a stop report that failed so it can be retried"
```

---

### Task 2: 开回合前自动补报一次

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`（`confirm_previous_close` 约 555-574 行）
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`

**Interfaces:**
- Consumes: Task 1 的 `retry_unrecorded_stop()`、`has_unrecorded_stop()`
- Produces: `confirm_previous_close()` 在无 `unconfirmed_turn` 时也会尝试补报停止

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn the_next_turn_reports_a_pending_stop_before_preparing() {
    let mut driver = stopped_driver_fixture();
    let execution = execution_fixture("exec-retry-3");
    let _ = driver.record_stopped(&execution, true, true);
    assert!(driver.has_unrecorded_stop());

    // `confirm_previous_close` 是每个新回合的准备前置（TurnSlot::new 里调用）。
    let _ = driver.confirm_previous_close();

    assert!(
        !driver.has_unrecorded_stop(),
        "a retry must be attempted before the next turn prepares"
    );
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(the_next_turn_reports_a_pending_stop_before_preparing)'`
Expected: FAIL —— `has_unrecorded_stop()` 仍为 true。

- [ ] **Step 3: 实现**

在 `confirm_previous_close` 开头、`let Some(turn) = ...` 之前插入：

```rust
        // 停止上报失败和"回合关闭未确认"是同一类问题：都是"本进程欠 daemon 一个
        // 结论"。它们共用这里，因为 `TurnSlot::new` 在每个新回合前都会调用本函数，
        // 且两个重发都是幂等的（关闭对已关闭回合返回 Ok，停止对已 stopped 行不改动）。
        // 顺序无关，但先补停止：它决定的是"能不能换 driver"，比关闭更硬。
        if self.unrecorded_stop.is_some() {
            // 失败保留在字段里，下一次再试；这里不把它变成新的错误，否则一个
            // 已收尾成功的回合会因为"补报失败"被误报成回合失败。
            let _ = self.retry_unrecorded_stop();
        }
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(the_next_turn_reports_a_pending_stop_before_preparing)'`
Expected: PASS

- [ ] **Step 5: 跑该 crate 全量**

Run: `just test-crate yi-agent-subagent`
Expected: 全绿（含测试计数门禁）

- [ ] **Step 6: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs \
        yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs
git commit -m "fix: retry a pending execution stop before the next turn prepares"
```

---

### Task 3: 让失败原因进到派活错误里

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`（`prepare_turn` 的 `NotReady` 构造处，约 300-375 行）
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`

**Interfaces:**
- Consumes: Task 1 的 `has_unrecorded_stop()`
- Produces: 当 `prepare_turn` 因 `StopUnproven` 失败且本地有 `unrecorded_stop` 时，错误文案追加一句可行动说明

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn a_stop_unproven_refusal_explains_the_unreported_stop() {
    let mut driver = stopped_driver_fixture();
    let execution = execution_fixture("exec-retry-4");
    let _ = driver.record_stopped(&execution, true, true);

    let outcome = driver.prepare_turn("turn-after-failure");
    let PreparedTurn::NotReady(failure) = outcome else {
        panic!("the fixture leaves an unsettled execution, so prepare must refuse");
    };
    let text = failure.to_string();
    assert!(
        text.contains("上一轮"),
        "the refusal must say the previous turn's stop was not reported, got: {text}"
    );
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(a_stop_unproven_refusal_explains_the_unreported_stop)'`
Expected: FAIL —— 文案里没有"上一轮"。

- [ ] **Step 3: 实现**

找到 `prepare_turn` 里产生 `StopUnproven` 的 `NotReady` 位置（若在 `establish` 内部产生，则在把 `SessionClientError` 转成 `PreparedTurn::NotReady` 的那一处统一处理），在转成用户可见文案前加：

```rust
    /// 给一个"停止未证明"的拒绝补上本进程知道的上下文。
    ///
    /// 只说 `stop_unproven` 会让用户以为是 daemon 的问题；真正可行动的信息是
    /// "上一轮收尾没报成功，所以这一轮被挡住了"。只在本地确实欠一次上报时添加，
    /// 避免把 daemon 的历史陈账说成本进程的错。
    fn explain_stop_unproven(
        &self,
        error: SessionClientError,
    ) -> SessionClientError {
        if !self.has_unrecorded_stop() {
            return error;
        }
        match error {
            SessionClientError::Rejected(mut failure)
                if failure.code == SessionFailureCode::StopUnproven =>
            {
                failure.reason = format!(
                    "{}；上一轮停止未上报，可能阻塞委派（下一次开回合前会自动重试）",
                    failure.reason
                );
                SessionClientError::Rejected(failure)
            }
            other => other,
        }
    }
```

在该路径的 `PreparedTurn::NotReady(DelegationFailure::from_client(error))` 之前调用 `let error = self.explain_stop_unproven(error);`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(a_stop_unproven_refusal_explains_the_unreported_stop)'`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs \
        yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs
git commit -m "fix: name the unreported stop when a delegation is refused"
```

---

### Task 4: 收尾失败把执行真正登记进 driver

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`（`finish_delegation!` 宏，约 490-560 行）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- Consumes: Task 1 的 `ThreadDelegation::record_stopped(...)` 新语义（失败即登记）
- Produces: 收尾路径不再无条件丢弃失败——`record_stopped` 的返回值仍用于通知，但 driver 侧已保留重试依据

- [ ] **Step 1: 写失败测试**

在 `server/tests/turn.rs` 加一个断言当前行为的用例：

```rust
#[tokio::test]
async fn a_failed_turn_close_keeps_the_stop_retryable() {
    // 构造：让 record_stopped 失败（沿用本文件既有的失败注入方式），
    // 断言 driver 上 has_unrecorded_stop() 为 true。
    let harness = failing_stop_harness().await;
    harness.run_one_turn_that_cannot_report_stop().await;
    assert!(
        harness.delegation().lock().unwrap().has_unrecorded_stop(),
        "the driver must keep the failed stop for the next turn"
    );
}
```

- [ ] **Step 2: 跑测试确认失败或不可编译**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-app-server -E 'test(a_failed_turn_close_keeps_the_stop_retryable)'`
Expected: FAIL / 编译失败（harness 需按本文件既有 fixture 补齐）

- [ ] **Step 3: 实现**

在 `finish_delegation!` 的 `guard.record_stopped(&execution, joined, tools_stopped)` 处无需改调用（Task 1 已让失败留在 driver 上）。只需确认 `shared` 是 `Arc<Mutex<ThreadDelegation>>` 且 `slot.finish` 走同一实例——若不是，改为经由同一个 `Arc` 调用，并在此写明 diff。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-app-server -E 'test(a_failed_turn_close_keeps_the_stop_retryable)'`
Expected: PASS

- [ ] **Step 5: 跑受影响范围**

Run: `just test-affected`（在 `yi-agent-rs/` 下执行）
Expected: 全绿

- [ ] **Step 6: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "test: cover the retryable stop after a failed turn close"
```

---

### Task 5: 桌面把 `ready:false` 显示出来

**Files:**
- Modify: `desktop/src/` 中订阅 `thread/delegationStatus/updated` 的状态层（新建 `desktop/src/lib/delegation-status.ts` 或并入既有 store）
- Test: `desktop/src/lib/delegation-status.test.ts`

**Interfaces:**
- Consumes: 既有通知 `thread/delegationStatus/updated { thread_id, turn_id, ready, failure?: { code, reason } }`
- Produces: `describeDelegationFailure(failure)` → 用户可读文案；store 暴露 `delegationWarning(threadId): string | null`

- [ ] **Step 1: 写失败测试**

```ts
import { describe } from 'vitest'
import { describeDelegationFailure } from './delegation-status'

describe('describeDelegationFailure', () => {
  it('turns a stop_unrecorded code into an actionable sentence', () => {
    const text = describeDelegationFailure({
      code: 'stop_unrecorded',
      reason: 'this turn\'s stop could not be reported to the daemon: timeout',
    })
    expect(text).toContain('上一轮收尾')
    expect(text).not.toContain('stop_unrecorded')
  })

  it('falls back to the reason for an unknown code', () => {
    expect(describeDelegationFailure({ code: 'other', reason: 'boom' })).toBe('boom')
  })
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npm test -- src/lib/delegation-status.test.ts`
Expected: FAIL —— 模块不存在

- [ ] **Step 3: 实现**

```ts
export interface DelegationFailurePayload {
  code: string
  reason: string
}

/** 把内部错误码变成用户能据以行动的一句话。 */
export function describeDelegationFailure(failure: DelegationFailurePayload): string {
  switch (failure.code) {
    case 'stop_unrecorded':
      return '上一轮收尾没能上报成功，下一次派活前会自动重试；若仍失败，这个会话可能暂时不能派活。'
    default:
      return failure.reason
  }
}
```

并在订阅处把 `ready === false` 且 `failure` 存在时写入 store 的 `delegationWarning[thread_id]`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npm test -- src/lib/delegation-status.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd desktop && npx tsc --noEmit
git add desktop/src/lib/delegation-status.ts desktop/src/lib/delegation-status.test.ts
git commit -m "feat(desktop): surface a failed delegation stop notice"
```

---

## Self-Review

**Spec 覆盖**

| Spec 条目 | 对应 task |
|---|---|
| §4.4 收尾失败可见 + 自动重试一次 | Task 1、2、4、5 |
| §4.4 错误文案带"上一轮停止未上报" | Task 3 |
| §4.1 桌面托管 | **不在本计划**，属阶段二 |
| §4.2 guardian 证明核销 | **不在本计划**，属阶段二 |
| §5 存量人工解封 | **不在本计划**，属阶段三 |

**占位符扫描**：Task 4 的 `failing_stop_harness()` 需要执行者按该文件既有 fixture 补齐；
已写明"沿用本文件既有的失败注入方式"，并给出断言目标，不构成 TBD。

**类型一致性**：`has_unrecorded_stop` / `retry_unrecorded_stop` 在 Task 1 定义，
Task 2、3、4 复用同一命名；`describeDelegationFailure` 在 Task 5 内自洽。

**已知风险**：Task 4 是否真的共享同一个 `Arc<Mutex<ThreadDelegation>>` 需要执行者
在 Step 3 现场确认并写明，若不同则本任务需改为显式转发。
