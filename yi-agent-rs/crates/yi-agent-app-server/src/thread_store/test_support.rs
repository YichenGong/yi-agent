use super::*;

impl ThreadStore {
    /// 直接把已读水位写成给定值。**仅供测试**模拟「时钟回拨后再标记」。
    #[cfg(test)]
    pub fn set_last_read_at_for_test(&self, id: &str, at: i64) -> io::Result<()> {
        self.update_meta(id, |meta| meta.last_read_at = at)?;
        Ok(())
    }

    /// 该 thread 在 SQLite 里已落盘多少条 item。**仅供测试**：集成测试用它观察
    /// 「turn 是否真的落盘了」——迁移后 `.jsonl` 不再被写，不能再靠读文件判断。
    #[cfg(any(test, feature = "test-support"))]
    pub fn persisted_item_count_for_test(&self, id: &str) -> io::Result<usize> {
        self.db().observe_item_count(id)
    }

    /// 该 thread 已落盘的 item，按 `seq` 升序、原始 JSON 形态。**仅供测试**：
    /// 取代过去「读 `<id>.jsonl` 第一行再取 `items`」的观察方式。
    #[cfg(any(test, feature = "test-support"))]
    pub fn persisted_item_jsons_for_test(&self, id: &str) -> io::Result<Vec<serde_json::Value>> {
        let full = self.db().observe_full(id)?;
        full.unwrap_or_else(crate::thread_db::DbFullThread::empty)
            .items
            .iter()
            .map(|it| serde_json::to_value(it).map_err(io_err))
            .collect()
    }

    /// 该 thread 已落盘的 item 与最新 `messages` 快照。**仅供测试**：需要同时
    /// 断言 items 与 messages 的用例（如 `turn/completed` 的落盘形状）用它。
    #[cfg(any(test, feature = "test-support"))]
    pub fn persisted_full_for_test(
        &self,
        id: &str,
    ) -> io::Result<(Vec<serde_json::Value>, Vec<yi_agent_core::Message>)> {
        let full = self
            .db()
            .observe_full(id)?
            .unwrap_or_else(crate::thread_db::DbFullThread::empty);
        let items = full
            .items
            .iter()
            .map(|it| serde_json::to_value(it).map_err(io_err))
            .collect::<io::Result<Vec<_>>>()?;
        Ok((items, full.messages))
    }

    /// 该 thread 已落盘的每回合耗时。**仅供测试**：timing 由 `read_items_page` /
    /// `load` 经同一连接带回，这条直接探库的入口用来独立验证 `thread_turn_timings`
    /// 表的行（例如 `delete` / `fork` 之后）。
    #[cfg(any(test, feature = "test-support"))]
    pub fn turn_timings_for_test(&self, id: &str) -> io::Result<Vec<super::TurnTimingRecord>> {
        self.db().read_turn_timings(id)
    }

    /// 把 SQLite 里某 thread 的全部行改挂到另一个 id 下。**仅供测试**：迁移后
    /// 「把一份已落盘的历史挪到另一个 thread 名」不能再靠改名 `.jsonl`，需要一个
    /// 与 `append_turn` 同构、但不经过 `ensure_migrated` 的搬移手段（播种用例要
    /// 造出「原 id 下已无任何痕迹」的冷启动形态）。
    #[cfg(any(test, feature = "test-support"))]
    pub fn rename_thread_rows_for_test(&self, from: &str, to: &str) -> io::Result<()> {
        let db_path = self.root.join("threads.db");
        if !db_path.exists() {
            return Ok(());
        }
        let db_err = |e: rusqlite::Error| io::Error::other(format!("thread db error: {e}"));
        let mut conn = rusqlite::Connection::open(&db_path).map_err(db_err)?;
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute(
            "UPDATE thread_items SET thread_id = ?2 WHERE thread_id = ?1",
            rusqlite::params![from, to],
        )
        .map_err(db_err)?;
        tx.execute(
            "UPDATE thread_context SET thread_id = ?2 WHERE thread_id = ?1",
            rusqlite::params![from, to],
        )
        .map_err(db_err)?;
        // `thread_turn_timings` 以 `thread_id` 为键，搬移会话行时计时行要一起跟走。
        // 老库可能还没有这张表：缺表即无行可搬，不该让搬移失败。
        let has_timings_table: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type = 'table' AND name = 'thread_turn_timings')",
                [],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if has_timings_table {
            tx.execute(
                "UPDATE thread_turn_timings SET thread_id = ?2 WHERE thread_id = ?1",
                rusqlite::params![from, to],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }
}
