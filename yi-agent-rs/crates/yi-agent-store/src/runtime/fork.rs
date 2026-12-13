use super::*;

impl RuntimeCoordinator {
    /// Opens a fork upload for an authorized caller. A caller is either the
    /// application root or a subagent forking its own conversation, so the
    /// capability check is the same one every other child-scoped operation uses
    /// (`authorize_child_access`): the application root capability, or the
    /// caller's own worker capability. A foreign or forged capability is still
    /// refused. The payload's size is declared up front: an oversized upload is
    /// rejected here, before any bytes move, rather than being silently
    /// truncated later. A zero-byte declaration is refused too: an empty fork
    /// payload is never legitimate, and failing here beats failing later at JSON
    /// decode.
    pub async fn begin_fork_upload(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        total_bytes: u64,
    ) -> Result<String, RuntimeCoordinatorError> {
        self.authorize_child_access(session, caller, capability)
            .await?;
        if total_bytes == 0 {
            return Err(RuntimeCoordinatorError::ForkUpload(
                "fork upload declares zero bytes".into(),
            ));
        }
        if total_bytes > self.fork_max_bytes {
            return Err(RuntimeCoordinatorError::ForkTooLarge {
                total: total_bytes,
                max: self.fork_max_bytes,
            });
        }
        let token = Uuid::new_v4().to_string();
        lock_unpoisoned(&self.fork_uploads).insert(
            token.clone(),
            ForkUpload {
                session_id: session.clone(),
                caller_task_id: caller.clone(),
                expected_bytes: total_bytes,
                next_seq: 0,
                received: Vec::new(),
                deadline: Instant::now() + FORK_UPLOAD_TTL,
            },
        );
        Ok(token)
    }

    /// Appends one base64-encoded chunk and returns the cumulative decoded byte
    /// count. Sequence numbers are strict: `seq` must be exactly the next
    /// expected ordinal, so a gap, a replay, or a chunk past the declared length
    /// fails explicitly instead of corrupting the payload.
    pub fn append_fork_chunk(
        &self,
        token: &str,
        seq: u64,
        data: &str,
    ) -> Result<u64, RuntimeCoordinatorError> {
        let chunk = STANDARD.decode(data).map_err(|error| {
            RuntimeCoordinatorError::ForkUpload(format!("chunk is not valid base64: {error}"))
        })?;
        let mut uploads = lock_unpoisoned(&self.fork_uploads);
        let upload = uploads.get_mut(token).ok_or_else(|| {
            RuntimeCoordinatorError::ForkUpload("fork upload token is unknown".into())
        })?;
        if seq != upload.next_seq {
            return Err(RuntimeCoordinatorError::ForkUpload(format!(
                "fork chunk {seq} arrived out of order; expected {}",
                upload.next_seq
            )));
        }
        if upload.received.len() as u64 + chunk.len() as u64 > upload.expected_bytes {
            return Err(RuntimeCoordinatorError::ForkUpload(format!(
                "fork chunk {seq} would exceed the declared {} bytes",
                upload.expected_bytes
            )));
        }
        upload.received.extend_from_slice(&chunk);
        upload.next_seq += 1;
        Ok(upload.received.len() as u64)
    }

    /// Drops an upload. The token is invalid afterwards, and aborting an unknown
    /// token is an explicit error rather than a silent no-op.
    pub fn abort_fork_upload(&self, token: &str) -> Result<(), RuntimeCoordinatorError> {
        lock_unpoisoned(&self.fork_uploads)
            .remove(token)
            .map(|_| ())
            .ok_or_else(|| {
                RuntimeCoordinatorError::ForkUpload("fork upload token is unknown".into())
            })
    }

    /// Consumes a completed upload exactly once. The token alone is not enough:
    /// the session and caller must match the ones the upload was opened for, and
    /// every declared byte must have arrived, or the take is refused.
    ///
    /// Validation happens before the token is removed: a caller presenting a
    /// token that is not its own cannot destroy the legitimate owner's upload,
    /// and a premature take leaves the upload live for the remaining chunks.
    pub fn take_fork_messages(
        &self,
        token: &str,
        session: &RootSessionId,
        caller: &TaskId,
    ) -> Result<Vec<Message>, RuntimeCoordinatorError> {
        let mut uploads = lock_unpoisoned(&self.fork_uploads);
        {
            let upload = uploads.get(token).ok_or_else(|| {
                RuntimeCoordinatorError::ForkUpload("fork upload token is unknown".into())
            })?;
            if &upload.session_id != session || &upload.caller_task_id != caller {
                return Err(RuntimeCoordinatorError::ForkUpload(
                    "fork upload belongs to a different session or caller".into(),
                ));
            }
            if upload.received.len() as u64 != upload.expected_bytes {
                return Err(RuntimeCoordinatorError::ForkUpload(format!(
                    "fork upload is incomplete: received {} of {} bytes",
                    upload.received.len(),
                    upload.expected_bytes
                )));
            }
        }
        let upload = uploads
            .remove(token)
            .expect("fork upload token is present while its mutex is held");
        serde_json::from_slice::<Vec<Message>>(&upload.received).map_err(|error| {
            RuntimeCoordinatorError::ForkUpload(format!(
                "fork payload is not a message list: {error}"
            ))
        })
    }

    /// Drops every fork upload whose deadline has passed and returns how many
    /// were reclaimed. Non-blocking, like `prune_terminal_traces`: it only
    /// walks the in-memory map, so the daemon's sweep can call it every minute
    /// without touching the database.
    ///
    /// An expired upload is simply gone, so a late `AppendForkChunk` or
    /// `take_fork_messages` against its token fails with the ordinary "fork
    /// upload token is unknown" error. That is the intended treatment: an
    /// expired token is unknown, never a resurrected upload.
    pub fn prune_expired_fork_uploads(&self, now: Instant) -> usize {
        let mut uploads = lock_unpoisoned(&self.fork_uploads);
        let before = uploads.len();
        uploads.retain(|_, upload| upload.deadline > now);
        before - uploads.len()
    }
}
