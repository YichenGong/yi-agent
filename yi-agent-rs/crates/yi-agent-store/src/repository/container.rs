//! Durable session-container role and admission record.
//!
//! The role answers "is this task a session that owns delegation, or an
//! execution that may be settled?" — a question that must survive a restart and
//! must *not* be re-derived from `parent_id`, cwd, thread ids or the watchdog's
//! managed classification. The container record answers a different question: is
//! admission still open for this session? A historical `stalled` state answers
//! neither.
//!
//! Only the two durable facts survive here: the role and the `closed` tombstone.
//! The binding epochs and the host-execution set were the turn-fencing half of
//! this module and are gone with the fence itself.

use super::*;
use yi_agent_core::subagent::task::TaskRole;

/// One container's durable facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContainerRecord {
    /// The public thread key (`root_session_id`) the container was attached
    /// under, and the root task it was promoted from.
    pub session_id: String,
    pub root_id: String,
    pub closed: bool,
}

impl RuntimeRepository {
    /// The persisted role of a task.
    ///
    /// Missing rows are `TaskNotFound`, never a guessed default: a caller that
    /// cannot find the task must not silently treat it as an execution.
    pub fn task_role(&self, task: &TaskId) -> Result<TaskRole, RepositoryError> {
        let role: String = self
            .connection
            .query_row(
                "SELECT role FROM tasks WHERE id = ?1",
                params![task.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| RepositoryError::TaskNotFound {
                task: task.to_string(),
            })?;
        match role.as_str() {
            "execution" => Ok(TaskRole::Execution),
            "session_container" => Ok(TaskRole::SessionContainer),
            other => Err(RepositoryError::InvalidForegroundFact {
                root: task.to_string(),
                reason: format!("unknown task role {other}"),
            }),
        }
    }

    /// The container record for `task`, if it was ever promoted to one.
    ///
    /// Reads only `root_session_id` and `closed`. The legacy columns
    /// (`binding_epoch`, `driver_epoch`, `owner_run_id`, `resume_digest`,
    /// `legacy_upgrade_consumed`) may still exist in an old database; they are
    /// left alone rather than dropped, so an existing DB opens unchanged.
    pub fn session_container(
        &self,
        task: &TaskId,
    ) -> Result<Option<SessionContainerRecord>, RepositoryError> {
        self.connection
            .query_row(
                "SELECT root_session_id, root_task_id, closed
                 FROM session_containers WHERE root_task_id = ?1",
                params![task.to_string()],
                |row| {
                    Ok(SessionContainerRecord {
                        session_id: row.get(0)?,
                        root_id: row.get(1)?,
                        closed: row.get::<_, i64>(2)? != 0,
                    })
                },
            )
            .optional()
            .map_err(RepositoryError::from)
    }

    /// Marks a session permanently closed and revokes admission.
    ///
    /// Idempotent. This is the tombstone a plain attach or a daemon restart must
    /// never clear; "detach" is a different, non-permanent operation.
    pub fn close_session_container(&mut self, task: &TaskId) -> Result<(), RepositoryError> {
        let changed = self.connection.execute(
            "UPDATE session_containers SET closed = 1 WHERE root_task_id = ?1",
            params![task.to_string()],
        )?;
        if changed == 0 {
            return Err(RepositoryError::TaskNotFound {
                task: task.to_string(),
            });
        }
        Ok(())
    }
}
