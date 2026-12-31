//! 合并状态机（[`MergeJournal`]）：合并门（`merge.lock` + holder）与在飞安全
//! 记录（`merge.attempt.json` v1）的唯一入口。
//!
//! # 锁顺序契约
//!
//! 全链路严格遵循：
//!
//! ```text
//! plugin.lock -> lease -> merge.lock -> board.lock
//! ```
//!
//! - `Inner` 内存互斥锁内**严禁**磁盘 I/O、`FileLock` 获取、子进程或
//!   `kill(pid, 0)` 存活探测。需要摘出 `MergeLock` / `Lease` 时只在短 `Inner`
//!   锁内取出句柄，drop 留到锁外（由调用方传入的 `take` 闭包完成）。
//! - 放门顺序固化在 [`MergeJournal::release_if_matches`] /
//!   [`MergeJournal::release_dispatch_resources`]：`CAS 删除 attempt` →
//!   `短 Inner 锁取出 merge_gate / lease` → `仍持 gate 时清 holder（仅当 CAS
//!   确实删掉了自己的记录）` → `锁外 drop gate / lease` →（服务层）清卡片 detail。
//! - 所有 attempt 阶段迁移（写 `Pending`、升 `Accepted`、转 `Uncertain`、CAS
//!   删除）只能在 [`MergeJournal::with_board`] 的闭包内、通过随闭包传入的
//!   [`BoardTx`] 见证调用；`merge_attempt` / `merge_lock` 的原始读写函数已收紧
//!   为 crate 内部实现，不再是 `service/` 可直接调用的入口。
//!
//! # 底层文件
//!
//! 物理布局与 v1 schema 100% 不变：`<state_dir>/merge.lock`、
//! `merge.lock.holder`、`merge.attempt.json`。重启/升级可无缝恢复。
//!
//! # 不变量（由 [`MergeJournal::recover_on_startup`] /
//! [`MergeJournal::release_if_matches`] 保留）
//!
//! - 坏 JSON / 未知 version / 语义不合法的 attempt 一律报错，绝不按「没有记录」
//!   处理；坏 holder 在决策路径上同样报错。
//! - `Uncertain` 只能显式恢复（[`MergeJournal::recover_offline`] 或服务层在线
//!   恢复）；归档/清卡不会擦除 attempt（它独立于 `board.json` 存在）。
//! - 没有 attempt 时的旧版孤儿 holder 依然阻断启动。
//! - CAS 未命中（记录已属于别的 card/action）时，绝不清 holder、绝不覆盖记录。

use std::path::{Path, PathBuf};

use yi_agent_kanban_core::board::Board;

use crate::lease::Lease;

pub(crate) use crate::merge_attempt::ATTEMPT_VERSION;
pub use crate::merge_attempt::{MergeAttemptRecord, MergePhase, StartupCheck};
pub use crate::merge_lock::{Holder, MergeAttempt, MergeLock};

/// 看板合并状态机。
///
/// 持有某个项目的 `state_dir`（`merge.lock` / `merge.lock.holder` /
/// `merge.attempt.json` 都落在它下面）。
#[derive(Debug, Clone)]
pub struct MergeJournal {
    state_dir: PathBuf,
}

/// 持有 `board.lock` 的证明：只能在 [`MergeJournal::with_board`] 的闭包内拿到。
///
/// attempt 的阶段迁移 API 都要求这个见证——没有它就无法在 `with_board` 之外
/// 裸写安全记录，从而消灭「结算与并发 `merge_recover` 竞态」的窗口。
pub struct BoardTx<'a> {
    state_dir: &'a Path,
}

impl BoardTx<'_> {
    /// 这个见证所对应的项目 `state_dir`。
    pub fn state_dir(&self) -> &Path {
        self.state_dir
    }
}

/// 放门时清 holder 的判据。
///
/// - [`HolderMatch::OwnPid`]：只清 `(card_id, 本进程 pid)` 的 holder——结算放门
///   时本进程还拿着 gate，别人的 holder 不能被误删（与既有
///   `clear_holder_if_matches` 逐字一致）。
/// - [`HolderMatch::AnyCardMatch`]：只要 holder 写着 `card_id` 就清（不看 pid）。
///   启动结算的残留来自上一进程（pid 可能已经不在、甚至是 0），此时本进程并未
///   持 gate，按卡号确认归属后清掉才是正确结局。
pub enum HolderMatch {
    OwnPid,
    AnyCardMatch,
}

impl MergeJournal {
    /// 绑定一个项目的 `state_dir`。
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
        }
    }

    /// 本状态机绑定的 `state_dir`。
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// 断言 `tx` 见证确实来自**这个**状态机（同一个 `state_dir`）。
    ///
    /// [`BoardTx`] 的私有字段已经保证它只能由 `with_board` 构造；这里再比一次
    /// 路径，防止把另一个项目（另一份 `MergeJournal`）的见证错传进来，把阶段
    /// 迁移写到错误的项目目录。
    fn require_tx(&self, tx: &BoardTx<'_>) -> Result<(), String> {
        if tx.state_dir != self.state_dir.as_path() {
            return Err(format!(
                "board witness belongs to {}, not {}",
                tx.state_dir.display(),
                self.state_dir.display()
            ));
        }
        Ok(())
    }

    /// 短暂持有 `board.lock`：只用于 attempt 的「读-比-删」临界区。
    ///
    /// 锁顺序契约是 `merge.lock -> board.lock`。这里的 guard 只覆盖一次 attempt
    /// 读/删，**必须在**取 `Inner`（`take()`）与 drop `MergeLock`/`Lease` 之前
    /// 释放：`board.lock` 绝不跨 `Inner`，也不跨 OS 锁释放。
    fn lock_board(&self) -> Result<yi_agent_paths::flock::FileLock, String> {
        yi_agent_paths::flock::lock_blocking(&self.state_dir.join("board.lock"))
            .map_err(|error| format!("could not lock the board: {error}"))
    }

    // ------------------------------------------------------------------
    // 看板锁内的 attempt 阶段迁移（唯一合法写入口）
    // ------------------------------------------------------------------

    /// 在 `board.lock` 内执行 `f`，并传入只有本模块能构造的 [`BoardTx`] 见证。
    ///
    /// 闭包内严禁调用 `BoardService` 方法（获取 `Inner`）、嵌套 `with_board`、
    /// 或启动子进程——与 [`crate::persist::with_board`] 同一纪律。
    pub fn with_board<T>(
        &self,
        f: impl FnOnce(&mut Board, &BoardTx<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        crate::persist::with_board(&self.state_dir, |board| {
            let tx = BoardTx {
                state_dir: &self.state_dir,
            };
            f(board, &tx)
        })
    }

    /// 记录一条 `Pending` 安全记录。
    ///
    /// **必须**在 `with_board` 闭包内、闭包返回 `Ok` 之前调用：`persist::with_board`
    /// 只在闭包返回 `Ok` 后保存看板，因此「先写安全记录、再落盘看板」是同一次
    /// 提交；中途崩溃留下的是「有记录 + 看板未变」，重启会保守阻塞而不是重派。
    pub fn record_pending_in_board(
        &self,
        tx: &BoardTx<'_>,
        record: &MergeAttemptRecord,
    ) -> Result<(), String> {
        self.require_tx(tx)?;
        if record.phase != MergePhase::Pending {
            return Err(format!(
                "record_pending_in_board only records a pending attempt, got {:?}",
                record.phase
            ));
        }
        crate::merge_attempt::save(&self.state_dir, record)
    }

    /// 把盘上属于 `(card_id, action_id)` 的 `Pending` 记录升为 `Accepted`。
    ///
    /// 返回 `Ok(false)` 表示盘上没有、不属于这次动作、或阶段不是 `Pending`
    /// （迟到的旧回报、已经被替换、或已经降级为 `Uncertain`）：此时**不写盘**，
    /// 也不得把别人的记录改成自己的。`Uncertain` 只能显式恢复，绝不能被一次
    /// 迟到的成功回报悄悄升回 `Accepted`。返回 `Ok(true)` 表示已升档。`thread_id`
    /// 为 `Some` 时覆盖记录里的绑定；为 `None` 保留原绑定（`Accepted` 仍必须带非空
    /// thread id，否则校验报错）。升档时清空 `reason`，不把旧判词带进已受理记录。
    pub fn promote_to_accepted_in_board(
        &self,
        tx: &BoardTx<'_>,
        card_id: &str,
        action_id: &str,
        thread_id: Option<String>,
    ) -> Result<bool, String> {
        self.require_tx(tx)?;
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Ok(false);
        };
        if current.card_id != card_id || current.action_id != action_id {
            return Ok(false);
        }
        if current.phase != MergePhase::Pending {
            return Ok(false);
        }
        let next_thread_id = thread_id.or_else(|| current.thread_id.clone());
        let accepted = MergeAttemptRecord {
            phase: MergePhase::Accepted,
            thread_id: next_thread_id,
            reason: None,
            ..current
        };
        crate::merge_attempt::save(&self.state_dir, &accepted)?;
        Ok(true)
    }

    /// 把盘上属于 `(card_id, action_id)` 的记录转成 `Uncertain` 并写下原因。
    ///
    /// 记录不属于这次动作时返回 `Ok(false)` 且**不写盘**（绝不用自己的原因覆盖
    /// 别人的安全门）。返回 `Ok(true)` 表示已转档。
    pub fn mark_uncertain_in_board(
        &self,
        tx: &BoardTx<'_>,
        card_id: &str,
        action_id: &str,
        reason: &str,
    ) -> Result<bool, String> {
        self.require_tx(tx)?;
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Ok(false);
        };
        if current.card_id != card_id || current.action_id != action_id {
            return Ok(false);
        }
        let uncertain = MergeAttemptRecord {
            phase: MergePhase::Uncertain,
            reason: Some(reason.to_string()),
            ..current
        };
        crate::merge_attempt::save(&self.state_dir, &uncertain)?;
        Ok(true)
    }

    /// 仅当盘上属于 `(card_id, action_id)` 的记录仍处于 `Pending` 阶段时，将其降级为
    /// `Uncertain` 并写下原因。
    ///
    /// 用于待回报超时兜底：已经升为 `Accepted`、已经带有明确原因的 `Uncertain`、
    /// 不存在或已换归属的记录一律返回 `Ok(false)` 且**不写盘**。
    pub fn mark_pending_uncertain_in_board(
        &self,
        tx: &BoardTx<'_>,
        card_id: &str,
        action_id: &str,
        reason: &str,
    ) -> Result<bool, String> {
        self.require_tx(tx)?;
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Ok(false);
        };
        if current.card_id != card_id
            || current.action_id != action_id
            || current.phase != MergePhase::Pending
        {
            return Ok(false);
        }
        let uncertain = MergeAttemptRecord {
            phase: MergePhase::Uncertain,
            reason: Some(reason.to_string()),
            ..current
        };
        crate::merge_attempt::save(&self.state_dir, &uncertain)?;
        Ok(true)
    }

    /// 在 `board.lock` 内 CAS 删除属于 `(card_id, action_id)` 的 attempt。
    ///
    /// 用于 `merge_recover` 这类「先改卡片、再删记录」必须在同一把 `board.lock`
    /// 内完成的操作。返回 `Ok(false)` 表示记录已经换了归属，什么都没删。
    pub fn clear_if_matches_in_board(
        &self,
        tx: &BoardTx<'_>,
        card_id: &str,
        action_id: &str,
    ) -> Result<bool, String> {
        self.require_tx(tx)?;
        crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id)
    }

    // ------------------------------------------------------------------
    // 读与校验
    // ------------------------------------------------------------------

    /// 严格读当前 attempt。`NotFound` 才是 `None`；坏记录报错。
    pub fn read_attempt(&self) -> Result<Option<MergeAttemptRecord>, String> {
        crate::merge_attempt::read(&self.state_dir)
    }

    /// 校验盘上一条可在线恢复的 `Uncertain` 记录：必须存在、阶段为 `Uncertain`、
    /// 且 `card_id`/`action_id` 精确匹配。仅读，不写。
    pub fn require_uncertain(
        &self,
        card_id: &str,
        action_id: &str,
    ) -> Result<MergeAttemptRecord, String> {
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Err("there is no merge attempt record to recover".to_string());
        };
        if current.phase != MergePhase::Uncertain {
            return Err(format!(
                "merge attempt {} is {:?}, not uncertain; refusing to interrupt a merge \
                 that may still be running",
                current.action_id, current.phase
            ));
        }
        if current.card_id != card_id {
            return Err(format!(
                "the merge attempt on record belongs to {}, not {card_id}",
                current.card_id
            ));
        }
        if current.action_id != action_id {
            return Err(format!(
                "the merge attempt on record is {}, not {action_id}; pass the exact action \
                 id (see `yi-agent kanban list`)",
                current.action_id
            ));
        }
        Ok(current)
    }

    /// 宽松读 holder 记录（**只用于显示**：坏记录回 `None`）。
    pub fn read_holder(&self) -> Option<Holder> {
        crate::merge_lock::read_holder(&self.state_dir)
    }

    /// 严格读 holder 记录（决策路径：只有文件不存在才回 `None`，坏记录报错）。
    pub fn read_holder_strict(&self) -> Result<Option<Holder>, String> {
        crate::merge_lock::read_holder_strict(&self.state_dir)
    }

    /// holder 里的进程是否还活着。
    pub fn holder_alive(&self, holder: &Holder) -> bool {
        crate::merge_lock::holder_alive(holder)
    }

    // ------------------------------------------------------------------
    // 合并门
    // ------------------------------------------------------------------

    /// 取合并门并写下 holder。封装 `merge_lock::acquire_with_holder`：先严格读旧
    /// holder，拿到 flock 后若旧持有者已死则自动接管（`Reclaimed`），否则
    /// `Granted`；有活着的持有者则 `Busy`。坏 holder / 写不进 holder 都报错。
    pub fn acquire_gate(&self, card_id: &str) -> Result<MergeAttempt, String> {
        crate::merge_lock::acquire_with_holder(&self.state_dir, card_id)
    }

    // ------------------------------------------------------------------
    // 放门与清理
    // ------------------------------------------------------------------

    /// 刚 CAS 删掉属于本卡的 attempt 之后，按 `holder_match` 清 holder。
    fn clear_holder_after_release(&self, card_id: &str, holder_match: HolderMatch) -> bool {
        match holder_match {
            HolderMatch::OwnPid => crate::merge_lock::clear_holder_if_matches(
                &self.state_dir,
                card_id,
                std::process::id(),
            ),
            HolderMatch::AnyCardMatch => {
                match crate::merge_lock::read_holder_strict(&self.state_dir) {
                    Ok(Some(holder)) if holder.card_id == card_id => {
                        crate::merge_lock::clear_holder(&self.state_dir);
                        true
                    }
                    _ => false,
                }
            }
        }
    }

    /// 放门：记录仍在盘上且属于本次动作时，CAS 删除 attempt 并释放 gate/lease。
    ///
    /// 顺序：在 `board.lock` 内做 attempt 的 CAS 删除（与 `merge_recover` /
    /// 阶段迁移串行化，guard 在取 `Inner` 之前释放）→ 仅当确实删掉了自己的记录，
    /// 才通过 `take` 在短 `Inner` 锁内取出本进程的 `merge_gate` / `lease` → 仍
    /// 持 gate 时按 `holder_match` 清 holder → 锁外 drop gate / lease。CAS 未
    /// 命中时**什么都不碰**并返回 `Ok(false)`：记录与 holder 都已归别人，绝不能
    /// 把别人的安全门拆了。
    pub fn release_if_matches(
        &self,
        card_id: &str,
        action_id: &str,
        holder_match: HolderMatch,
        take: impl FnOnce() -> (Option<MergeLock>, Option<Lease>),
    ) -> Result<bool, String> {
        let cleared = {
            let _board_lock = self.lock_board()?;
            crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id)?
        };
        if !cleared {
            return Ok(false);
        }
        let (gate, lease) = take();
        self.clear_holder_after_release(card_id, holder_match);
        drop(gate);
        drop(lease);
        Ok(true)
    }

    /// 放弃一次本进程发起的派发：释放进程内资源，并按 CAS 清理属于本次的
    /// attempt 与 holder。
    ///
    /// 语义（保留两种既有行为，同时拒绝拆别人的门）：
    /// - 自己的记录（card + action 都对上）→ 删掉它，取出并释放本进程的 gate/lease，
    ///   按 `(card_id, 本进程 pid)` CAS 清 holder，返回 `Ok(true)`。
    /// - 盘上**没有**记录（派发在写记录之前失败）→ 仍取出并释放本进程的 gate/lease
    ///   并清自己的 holder（否则进程内句柄永远留在 `Inner` 里，项目卡死在合并门上），
    ///   返回 `Ok(false)`。
    /// - 记录存在但属于别的 card/action（或同一张卡的**另一次** action）→ 什么都
    ///   不碰：不 `take`、不清 holder，返回 `Ok(false)`。一次迟到的旧清理绝不能
    ///   把同进程为更新动作拿到的 gate/lease 或 holder 拆掉。
    /// - 记录损坏（读不出来）→ 什么都不碰，传播 `Err`（保守结局：安全门仍在，
    ///   但调用方必须让人看见）。
    ///
    /// attempt 的「读-比-删」在同一把 `board.lock` 内完成，guard 在 `take()` 与
    /// drop OS 锁**之前**释放（满足 `merge.lock -> board.lock`，不跨 `Inner`）。
    /// 返回是否真的删掉了自己的 attempt。
    pub fn release_dispatch_resources(
        &self,
        card_id: &str,
        action_id: &str,
        take: impl FnOnce() -> (Option<MergeLock>, Option<Lease>),
    ) -> Result<bool, String> {
        let (release_own_resources, cleared) = {
            let _board_lock = self.lock_board()?;
            match crate::merge_attempt::read(&self.state_dir)? {
                None => (true, false),
                Some(current) if current.card_id == card_id && current.action_id == action_id => {
                    let cleared = crate::merge_attempt::clear_if_matches(
                        &self.state_dir,
                        card_id,
                        action_id,
                    )?;
                    (true, cleared)
                }
                Some(_) => (false, false),
            }
        };
        if !release_own_resources {
            return Ok(false);
        }
        let (gate, lease) = take();
        crate::merge_lock::clear_holder_if_matches(&self.state_dir, card_id, std::process::id());
        drop(gate);
        drop(lease);
        Ok(cleared)
    }

    /// 若 holder 仍写着 `card_id`，清掉它（容忍读坏：读不到就不碰）。
    ///
    /// 供 `merge_finish` 这类「本进程持有 gate、只清自己那张卡的 holder」用。
    pub fn clear_holder_if_card_matches(&self, card_id: &str) -> bool {
        match crate::merge_lock::read_holder(&self.state_dir) {
            Some(holder) if holder.card_id == card_id => {
                crate::merge_lock::clear_holder(&self.state_dir);
                true
            }
            _ => false,
        }
    }

    /// 若 holder 写着 `card_id` 且其 pid 已经不在，清掉这条残留。
    ///
    /// 只用于「没有安全记录、也没拿到 gate」时的旧版残留回收（`merge_finish` 的
    /// `Cleared` 路径）：不能凭它推断任何合并已经结束。
    pub fn clear_stale_holder(&self, card_id: &str) -> bool {
        match crate::merge_lock::read_holder(&self.state_dir) {
            Some(holder)
                if holder.card_id == card_id && !crate::merge_lock::holder_alive(&holder) =>
            {
                crate::merge_lock::clear_holder(&self.state_dir);
                true
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------------
    // 恢复
    // ------------------------------------------------------------------

    /// 启动安全检查：保留全部不变量（坏读报错、`Pending` 原样交给服务层决策、
    /// `Uncertain` 保持阻塞、`Accepted` 交给调用方接管、无记录时的旧版孤儿
    /// holder 阻断）。
    pub fn recover_on_startup(&self) -> Result<StartupCheck, String> {
        crate::merge_attempt::inspect_on_startup(&self.state_dir)
    }

    /// 离线人工恢复（必须 `--ack-stopped`）：校验 `plugin.lock`、`merge.lock`、
    /// 卡片不在 `Running`，再 CAS 清理记录并清 holder。
    pub fn recover_offline(
        &self,
        card_id: &str,
        action_id: &str,
        ack_stopped: bool,
    ) -> Result<String, String> {
        crate::merge_attempt::recover_offline(&self.state_dir, card_id, action_id, ack_stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge_attempt::ATTEMPT_FILE;
    use chrono::TimeZone;
    use std::path::PathBuf;

    fn record(card: &str, action: &str, phase: MergePhase) -> MergeAttemptRecord {
        MergeAttemptRecord {
            version: ATTEMPT_VERSION,
            action_id: action.to_string(),
            card_id: card.to_string(),
            thread_id: Some("thread-1".to_string()),
            expected_workdir: PathBuf::from("/tmp/project/card-1"),
            phase,
            merge_queued_at: chrono::Local
                .with_ymd_and_hms(2026, 10, 1, 9, 0, 0)
                .single(),
            merge_priority: None,
            reason: None,
        }
    }

    fn write_holder(state_dir: &Path, card: &str, pid: u32) {
        std::fs::write(
            state_dir.join("merge.lock.holder"),
            format!(r#"{{"card_id":"{card}","pid":{pid},"since":"2026-10-01T00:00:00+08:00"}}"#),
        )
        .unwrap();
    }

    #[test]
    fn cas_false_does_not_clear_holder() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        crate::merge_attempt::save(
            dir.path(),
            &record("card-2", "act-new", MergePhase::Pending),
        )
        .unwrap();
        write_holder(dir.path(), "card-2", 0);

        let took = std::cell::Cell::new(false);
        let cleared = journal
            .release_if_matches("card-1", "act-old", HolderMatch::AnyCardMatch, || {
                took.set(true);
                (None, None)
            })
            .unwrap();
        assert!(!cleared, "a foreign attempt must not report as cleared");
        assert!(
            !took.get(),
            "nothing may be taken when the attempt CAS missed"
        );
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().card_id,
            "card-2",
            "a foreign attempt must not be deleted or overwritten"
        );
        assert_eq!(
            journal
                .read_holder_strict()
                .unwrap()
                .map(|holder| holder.card_id),
            Some("card-2".to_string()),
            "a holder whose attempt was already replaced must not be cleared"
        );

        // 正对照：自己的记录 + 上一进程留下的死 pid holder 确实被清掉。
        crate::merge_attempt::save(
            dir.path(),
            &record("card-1", "act-old", MergePhase::Pending),
        )
        .unwrap();
        write_holder(dir.path(), "card-1", 0);
        let cleared = journal
            .release_if_matches("card-1", "act-old", HolderMatch::AnyCardMatch, || {
                took.set(true);
                (None, None)
            })
            .unwrap();
        assert!(cleared);
        assert!(took.get());
        assert_eq!(journal.read_attempt().unwrap(), None);
        assert_eq!(journal.read_holder_strict().unwrap(), None);
    }

    #[test]
    fn release_if_matches_own_pid_never_clears_another_processes_holder() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());

        crate::merge_attempt::save(dir.path(), &record("card-1", "act-1", MergePhase::Pending))
            .unwrap();
        write_holder(dir.path(), "card-1", 0);
        let cleared = journal
            .release_if_matches("card-1", "act-1", HolderMatch::OwnPid, || (None, None))
            .unwrap();
        assert!(cleared, "the matching attempt is deleted");
        assert!(
            journal.read_holder_strict().unwrap().is_some(),
            "OwnPid must not clear a holder that belongs to another pid"
        );

        // 本进程 pid 的 holder 才被 OwnPid 清掉。
        crate::merge_attempt::save(dir.path(), &record("card-1", "act-1", MergePhase::Pending))
            .unwrap();
        write_holder(dir.path(), "card-1", std::process::id());
        let cleared = journal
            .release_if_matches("card-1", "act-1", HolderMatch::OwnPid, || (None, None))
            .unwrap();
        assert!(cleared);
        assert_eq!(journal.read_holder_strict().unwrap(), None);
    }

    #[test]
    fn dispatch_release_frees_own_holder_without_an_attempt_but_never_a_foreign_one() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());

        // 派发在写记录前失败：盘上没有 attempt，只有本进程写下的 holder。
        write_holder(dir.path(), "card-1", std::process::id());
        let cleared = journal
            .release_dispatch_resources("card-1", "act-old", || (None, None))
            .unwrap();
        assert!(!cleared, "there was no attempt to delete");
        assert!(
            journal.read_holder_strict().unwrap().is_none(),
            "our own holder must be cleared even without an attempt"
        );

        // 别人的记录与 holder 一概不碰。
        crate::merge_attempt::save(
            dir.path(),
            &record("card-2", "act-new", MergePhase::Pending),
        )
        .unwrap();
        write_holder(dir.path(), "card-2", std::process::id());
        let cleared = journal
            .release_dispatch_resources("card-1", "act-old", || (None, None))
            .unwrap();
        assert!(!cleared);
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().card_id,
            "card-2",
            "a foreign attempt must survive release_dispatch_resources"
        );
        assert_eq!(
            journal
                .read_holder_strict()
                .unwrap()
                .map(|holder| holder.card_id),
            Some("card-2".to_string()),
            "a foreign card's holder must survive release_dispatch_resources"
        );
    }

    #[test]
    fn promote_to_accepted_refuses_uncertain_and_accepted_records() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());

        // `Uncertain` 只能显式恢复：一次迟到的成功回报绝不能把它悄悄升回
        // `Accepted`，更不能把旧判词带进「已受理」记录。
        let mut uncertain = record("card-1", "act-1", MergePhase::Uncertain);
        uncertain.reason = Some("lost reply".to_string());
        crate::merge_attempt::save(dir.path(), &uncertain).unwrap();
        let promoted = journal
            .with_board(|_board, tx| {
                journal.promote_to_accepted_in_board(tx, "card-1", "act-1", Some("thread-9".into()))
            })
            .unwrap();
        assert!(!promoted, "Uncertain must not be promoted by a late reply");
        let after = journal.read_attempt().unwrap().unwrap();
        assert_eq!(after.phase, MergePhase::Uncertain);
        assert_eq!(after.reason.as_deref(), Some("lost reply"));
        assert_eq!(after.thread_id.as_deref(), Some("thread-1"));

        // 已经是 `Accepted` 的记录不再升档（幂等的迟到回报返回 false，不重写盘）。
        let accepted = record("card-1", "act-1", MergePhase::Accepted);
        crate::merge_attempt::save(dir.path(), &accepted).unwrap();
        let promoted = journal
            .with_board(|_board, tx| {
                journal.promote_to_accepted_in_board(tx, "card-1", "act-1", Some("thread-9".into()))
            })
            .unwrap();
        assert!(!promoted, "Accepted must not be promoted again");
        let after = journal.read_attempt().unwrap().unwrap();
        assert_eq!(after.phase, MergePhase::Accepted);
        assert_eq!(
            after.thread_id.as_deref(),
            Some("thread-1"),
            "a refused promotion must not rewrite the record"
        );
    }

    #[test]
    fn dispatch_release_of_a_same_card_stale_action_never_takes_own_resources() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());

        // 同一张卡已经派发了新的 action：迟到的 `act-old` 清理必须什么都不碰，
        // 否则会把本进程为 `act-new` 拿到的 gate/lease/holder 全拆掉。
        crate::merge_attempt::save(
            dir.path(),
            &record("card-1", "act-new", MergePhase::Pending),
        )
        .unwrap();
        write_holder(dir.path(), "card-1", std::process::id());

        let took = std::cell::Cell::new(false);
        let cleared = journal
            .release_dispatch_resources("card-1", "act-old", || {
                took.set(true);
                (None, None)
            })
            .unwrap();
        assert!(!cleared, "a stale action must not report as cleared");
        assert!(
            !took.get(),
            "a stale action must not take the newer attempt's gate/lease"
        );
        let after = journal.read_attempt().unwrap().unwrap();
        assert_eq!(after.card_id, "card-1");
        assert_eq!(after.action_id, "act-new");
        assert_eq!(
            journal
                .read_holder_strict()
                .unwrap()
                .map(|holder| holder.card_id),
            Some("card-1".to_string()),
            "the newer attempt's holder must be left intact"
        );
    }

    #[test]
    fn dispatch_release_on_a_corrupt_record_neither_takes_nor_clears() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        write_holder(dir.path(), "card-1", std::process::id());
        std::fs::write(dir.path().join(ATTEMPT_FILE), b"{").unwrap();

        let took = std::cell::Cell::new(false);
        let outcome = journal.release_dispatch_resources("card-1", "act-1", || {
            took.set(true);
            (None, None)
        });
        assert!(
            outcome.is_err(),
            "a corrupt attempt must be reported, not treated as absent"
        );
        assert!(!took.get(), "nothing may be taken on a corrupt record");
        assert!(
            journal.read_holder_strict().unwrap().is_some(),
            "a corrupt record must not clear the holder"
        );
        assert!(
            journal.read_attempt().is_err(),
            "the corrupt record must be left in place"
        );
    }

    #[test]
    fn board_witness_from_another_journal_is_rejected() {
        let ours = tempfile::tempdir().unwrap();
        let theirs = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(ours.path());
        let other = MergeJournal::new(theirs.path());
        let foreign_tx = other
            .with_board(|_board, tx| {
                // 拿着别人的见证来动我们的记录必须报错，且不写盘。
                journal.record_pending_in_board(tx, &record("card-1", "act-1", MergePhase::Pending))
            })
            .expect_err("a witness from another journal must be rejected");
        assert!(foreign_tx.contains("belongs to"), "{foreign_tx}");
        assert_eq!(journal.read_attempt().unwrap(), None);
    }

    #[test]
    fn v1_attempt_deserializes_compatibly() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        let legacy_v1 = serde_json::json!({
            "version": ATTEMPT_VERSION,
            "action_id": "action-1",
            "card_id": "card-1",
            "thread_id": "thread-1",
            "expected_workdir": "/tmp/project/card-1",
            "phase": "uncertain",
            "merge_queued_at": null
        });
        std::fs::write(
            dir.path().join(ATTEMPT_FILE),
            serde_json::to_vec(&legacy_v1).unwrap(),
        )
        .unwrap();
        let loaded = journal.read_attempt().unwrap().unwrap();
        assert_eq!(loaded.phase, MergePhase::Uncertain);
        assert_eq!(
            loaded.reason, None,
            "a v1 record without reason reads as None"
        );

        // 未知版本与坏 JSON 必须报错，不能当「没有记录」。
        let mut future = record("card-1", "action-1", MergePhase::Pending);
        future.version = ATTEMPT_VERSION + 1;
        std::fs::write(
            dir.path().join(ATTEMPT_FILE),
            serde_json::to_vec(&future).unwrap(),
        )
        .unwrap();
        assert!(journal.read_attempt().is_err());
        std::fs::write(dir.path().join(ATTEMPT_FILE), b"{").unwrap();
        assert!(journal.read_attempt().is_err());
    }

    #[test]
    fn legacy_orphan_holder_blocks_startup() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        write_holder(dir.path(), "card-1", 0);
        match journal.recover_on_startup().unwrap() {
            StartupCheck::Blocked(reason) => {
                assert!(reason.contains("card-1"), "{reason}");
                assert!(reason.contains("holder"), "{reason}");
            }
            other => panic!("an orphan holder must block: {other:?}"),
        }
    }

    #[test]
    fn startup_recovery_keeps_pending_for_service_and_blocks_uncertain() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());

        let pending = record("card-1", "act-1", MergePhase::Pending);
        crate::merge_attempt::save(dir.path(), &pending).unwrap();
        assert_eq!(
            journal.recover_on_startup().unwrap(),
            StartupCheck::Pending(pending.clone())
        );
        assert_eq!(
            journal.read_attempt().unwrap(),
            Some(pending),
            "Pending must be left on disk for the service decision"
        );

        let uncertain = record("card-1", "act-2", MergePhase::Uncertain);
        crate::merge_attempt::save(dir.path(), &uncertain).unwrap();
        assert!(matches!(
            journal.recover_on_startup().unwrap(),
            StartupCheck::Blocked(_)
        ));

        let accepted = record("card-1", "act-3", MergePhase::Accepted);
        crate::merge_attempt::save(dir.path(), &accepted).unwrap();
        assert_eq!(
            journal.recover_on_startup().unwrap(),
            StartupCheck::Adopted(accepted)
        );
    }

    #[test]
    fn reclaimed_gate_is_adopted_and_live_holder_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        write_holder(dir.path(), "old", 0);
        let lock = match journal.acquire_gate("card-1").unwrap() {
            MergeAttempt::Reclaimed(lock) => lock,
            other => panic!("a dead holder must be reclaimed: {other:?}"),
        };
        let holder = journal.read_holder().unwrap();
        assert_eq!(holder.card_id, "card-1");
        assert_eq!(holder.pid, std::process::id());
        match journal.acquire_gate("card-2").unwrap() {
            MergeAttempt::Busy { card_id, pid } => {
                assert_eq!(card_id, "card-1");
                assert_eq!(pid, std::process::id());
            }
            other => panic!("a live holder must report busy: {other:?}"),
        }
        drop(lock);
    }

    #[test]
    fn board_witness_records_and_promotes_with_identity_match() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        let pending = record("card-1", "act-1", MergePhase::Pending);

        journal
            .with_board(|board, tx| {
                board.enqueue(
                    yi_agent_kanban_core::card::CardId::new("card-1"),
                    "spec.md".into(),
                    "plan.md".into(),
                    chrono::Local::now(),
                );
                journal.record_pending_in_board(tx, &pending)
            })
            .unwrap();
        assert_eq!(journal.read_attempt().unwrap(), Some(pending));
        assert!(
            crate::persist::read_board(dir.path())
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .is_some(),
            "the board was saved alongside the attempt"
        );

        // 身份不匹配：不升档、不写盘。
        let promoted = journal
            .with_board(|_board, tx| {
                journal.promote_to_accepted_in_board(
                    tx,
                    "card-1",
                    "act-other",
                    Some("thread-9".into()),
                )
            })
            .unwrap();
        assert!(!promoted, "a mismatched action must not be promoted");
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().phase,
            MergePhase::Pending
        );

        let promoted = journal
            .with_board(|_board, tx| {
                journal.promote_to_accepted_in_board(tx, "card-1", "act-1", Some("thread-9".into()))
            })
            .unwrap();
        assert!(promoted);
        let accepted = journal.read_attempt().unwrap().unwrap();
        assert_eq!(accepted.phase, MergePhase::Accepted);
        assert_eq!(accepted.thread_id.as_deref(), Some("thread-9"));
    }

    #[test]
    fn board_witness_mark_uncertain_never_overwrites_a_foreign_record() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        let pending = record("card-1", "act-1", MergePhase::Pending);
        journal
            .with_board(|_board, tx| journal.record_pending_in_board(tx, &pending))
            .unwrap();

        let marked = journal
            .with_board(|_board, tx| {
                journal.mark_uncertain_in_board(tx, "card-2", "act-1", "not mine")
            })
            .unwrap();
        assert!(!marked);
        assert_eq!(
            journal.read_attempt().unwrap(),
            Some(pending),
            "a foreign record must not be rewritten by demotion"
        );

        let marked = journal
            .with_board(|_board, tx| {
                journal.mark_uncertain_in_board(tx, "card-1", "act-1", "lost reply")
            })
            .unwrap();
        assert!(marked);
        let uncertain = journal.read_attempt().unwrap().unwrap();
        assert_eq!(uncertain.phase, MergePhase::Uncertain);
        assert_eq!(uncertain.reason.as_deref(), Some("lost reply"));
    }

    #[test]
    fn board_witness_rejects_an_accepted_record_without_a_thread() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        let mut pending = record("card-1", "act-1", MergePhase::Pending);
        pending.thread_id = None;
        journal
            .with_board(|_board, tx| journal.record_pending_in_board(tx, &pending))
            .unwrap();
        let outcome = journal.with_board(|_board, tx| {
            journal.promote_to_accepted_in_board(tx, "card-1", "act-1", None)
        });
        assert!(
            outcome.is_err(),
            "accepted without a thread must be refused"
        );
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().phase,
            MergePhase::Pending,
            "a refused promotion leaves the pending record intact"
        );
    }

    #[test]
    fn board_witness_only_records_a_pending_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        let accepted = record("card-1", "act-1", MergePhase::Accepted);
        let outcome =
            journal.with_board(|_board, tx| journal.record_pending_in_board(tx, &accepted));
        assert!(outcome.is_err());
        assert_eq!(journal.read_attempt().unwrap(), None);
    }

    #[test]
    fn require_uncertain_and_clear_in_board_match_identity() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        assert!(journal.require_uncertain("card-1", "act-1").is_err());

        let pending = record("card-1", "act-1", MergePhase::Pending);
        crate::merge_attempt::save(dir.path(), &pending).unwrap();
        let err = journal.require_uncertain("card-1", "act-1").unwrap_err();
        assert!(err.contains("not uncertain"), "{err}");

        let uncertain = record("card-1", "act-1", MergePhase::Uncertain);
        crate::merge_attempt::save(dir.path(), &uncertain).unwrap();
        assert!(
            journal
                .require_uncertain("card-2", "act-1")
                .unwrap_err()
                .contains("belongs to")
        );
        assert!(
            journal
                .require_uncertain("card-1", "act-2")
                .unwrap_err()
                .contains("act-2")
        );
        assert_eq!(
            journal.require_uncertain("card-1", "act-1").unwrap(),
            uncertain
        );

        let cleared = journal
            .with_board(|_board, tx| journal.clear_if_matches_in_board(tx, "card-1", "act-1"))
            .unwrap();
        assert!(cleared);
        assert_eq!(journal.read_attempt().unwrap(), None);
    }

    #[test]
    fn stale_and_card_matched_holder_helpers_only_touch_named_card() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MergeJournal::new(dir.path());
        write_holder(dir.path(), "card-2", 0);
        assert!(!journal.clear_stale_holder("card-1"));
        assert!(!journal.clear_holder_if_card_matches("card-1"));
        assert!(journal.read_holder().is_some());

        assert!(journal.clear_stale_holder("card-2"));
        assert!(journal.read_holder().is_none());

        write_holder(dir.path(), "card-2", std::process::id());
        assert!(
            !journal.clear_stale_holder("card-2"),
            "a live holder is not stale"
        );
        assert!(journal.clear_holder_if_card_matches("card-2"));
        assert!(journal.read_holder().is_none());
    }

    #[test]
    fn mark_pending_uncertain_in_board_only_transitions_matching_pending_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let journal = MergeJournal::new(&state_dir);

        // 1) 无记录 -> Ok(false)
        let missing = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "timed out")
            })
            .unwrap();
        assert!(!missing);

        // 2) 写入 Pending 记录，action_id 不匹配 -> Ok(false)，盘上仍是 Pending
        let record = MergeAttemptRecord {
            version: ATTEMPT_VERSION,
            card_id: "card-1".to_string(),
            action_id: "act-1".to_string(),
            thread_id: Some("thread-1".to_string()),
            expected_workdir: PathBuf::from("/tmp/wt"),
            merge_queued_at: None,
            merge_priority: None,
            phase: MergePhase::Pending,
            reason: None,
        };
        journal
            .with_board(|_, tx| journal.record_pending_in_board(tx, &record))
            .unwrap();

        let wrong_action = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-other", "wrong")
            })
            .unwrap();
        assert!(!wrong_action);
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().phase,
            MergePhase::Pending
        );

        // 3) 匹配 Pending -> Ok(true)，盘上变为 Uncertain 且写入 reason
        let marked = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "ack timeout")
            })
            .unwrap();
        assert!(marked);
        let after = journal.read_attempt().unwrap().unwrap();
        assert_eq!(after.phase, MergePhase::Uncertain);
        assert_eq!(after.reason.as_deref(), Some("ack timeout"));

        // 4) 已是 Uncertain -> Ok(false)，不覆写原 reason
        let second = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "overwrite")
            })
            .unwrap();
        assert!(!second);
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().reason.as_deref(),
            Some("ack timeout")
        );

        // 5) 已升 Accepted -> Ok(false)，绝不降级
        let accepted = MergeAttemptRecord {
            phase: MergePhase::Accepted,
            reason: None,
            ..record
        };
        crate::merge_attempt::save(&state_dir, &accepted).unwrap();
        let on_accepted = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "should not run")
            })
            .unwrap();
        assert!(!on_accepted);
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().phase,
            MergePhase::Accepted
        );
    }
}
