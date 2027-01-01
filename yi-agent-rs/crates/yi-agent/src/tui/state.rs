//! Running task registry: tracks bash tool calls for status bar + popup.

use std::time::Instant;
use yi_agent_core::OutputStream;

/// Per-stream cap for retained output (last 64KB).
const MAX_STREAM_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Done,
    Failed,
    Timeout,
    /// Task was aborted because the agent turn ended (Done/Cancelled/Error)
    /// without a matching ToolExit. Distinguishes "we never heard back" from
    /// a genuine timeout or failure.
    Aborted,
}

#[derive(Debug, Clone)]
pub struct TaskState {
    pub id: String,
    pub tool_name: String,
    pub command: String,
    pub start_time: Instant,
    pub end_time: Option<Instant>,
    /// None = still running; Some(Some(code)) = exited; Some(None) = killed.
    pub exit_code: Option<Option<i32>>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: TaskStatus,
    /// Foreground wait budget (seconds) the bash call was given: once it
    /// elapses the command moves to the background instead of being killed.
    pub timeout_sec: u64,
}

impl TaskState {
    pub fn elapsed(&self) -> std::time::Duration {
        match self.end_time {
            Some(end) => end.duration_since(self.start_time),
            None => self.start_time.elapsed(),
        }
    }
}

pub struct RunningTaskRegistry {
    tasks: std::collections::HashMap<String, TaskState>,
    order: Vec<String>,
}

impl RunningTaskRegistry {
    pub fn new() -> Self {
        Self {
            tasks: Default::default(),
            order: Vec::new(),
        }
    }

    pub fn on_tool_call(&mut self, id: &str, tool_name: &str, command: &str, timeout_sec: u64) {
        let state = TaskState {
            id: id.into(),
            tool_name: tool_name.into(),
            command: command.into(),
            start_time: Instant::now(),
            end_time: None,
            exit_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            status: TaskStatus::Running,
            timeout_sec,
        };
        if self.tasks.insert(id.into(), state).is_none() {
            self.order.push(id.into());
        }
    }

    pub fn on_output_delta(&mut self, id: &str, stream: OutputStream, text: &str) {
        if let Some(t) = self.tasks.get_mut(id) {
            let buf = match stream {
                OutputStream::Stdout => &mut t.stdout,
                OutputStream::Stderr => &mut t.stderr,
            };
            buf.extend_from_slice(text.as_bytes());
            if buf.len() > MAX_STREAM_BYTES {
                let cut = buf.len() - MAX_STREAM_BYTES;
                buf.drain(..cut);
            }
        }
    }

    pub fn on_exit(&mut self, id: &str, code: Option<i32>) {
        if let Some(t) = self.tasks.get_mut(id) {
            t.end_time = Some(Instant::now());
            t.exit_code = Some(code);
            t.status = match code {
                Some(0) => TaskStatus::Done,
                Some(_) => TaskStatus::Failed,
                None => TaskStatus::Timeout,
            };
        }
    }

    /// Finalize a non-streaming tool when its result is delivered. Streaming
    /// tools may already be finalized by ToolExit or ToolTimeout, so preserve
    /// their more specific terminal status.
    pub fn on_result(&mut self, id: &str, is_error: bool) {
        if let Some(t) = self.tasks.get_mut(id)
            && t.status == TaskStatus::Running
        {
            t.end_time = Some(Instant::now());
            t.exit_code = None;
            t.status = if is_error {
                TaskStatus::Failed
            } else {
                TaskStatus::Done
            };
        }
    }

    pub fn on_timeout(&mut self, id: &str) {
        if let Some(t) = self.tasks.get_mut(id) {
            t.end_time = Some(Instant::now());
            t.exit_code = None;
            t.status = TaskStatus::Timeout;
        }
    }

    /// Abort all currently-running tasks. Used when a turn ends
    /// (Done/Cancelled/Error) without per-tool ToolExit events.
    pub fn abort_all_running(&mut self) {
        for t in self.tasks.values_mut() {
            if t.status == TaskStatus::Running {
                t.end_time = Some(Instant::now());
                t.exit_code = None;
                t.status = TaskStatus::Aborted;
            }
        }
    }

    #[allow(dead_code)]
    pub fn running_count(&self) -> usize {
        self.tasks
            .values()
            .filter(|t| t.status == TaskStatus::Running)
            .count()
    }

    pub fn get(&self, id: &str) -> Option<&TaskState> {
        self.tasks.get(id)
    }

    /// List all tasks, newest first (insertion order reversed).
    pub fn list(&self) -> Vec<&TaskState> {
        self.order
            .iter()
            .rev()
            .filter_map(|id| self.tasks.get(id))
            .collect()
    }
}

impl Default for RunningTaskRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_registry_lifecycle() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("t1", "bash", "ls -la", 60);
        assert_eq!(r.running_count(), 1);
        r.on_output_delta("t1", OutputStream::Stdout, "hello\n");
        r.on_output_delta("t1", OutputStream::Stderr, "warn\n");
        let state = r.get("t1").unwrap();
        assert!(state.stdout.windows(5).any(|w| w == b"hello"));
        assert!(state.stderr.windows(4).any(|w| w == b"warn"));
        r.on_exit("t1", Some(0));
        assert_eq!(r.running_count(), 0);
        assert_eq!(r.get("t1").unwrap().status, TaskStatus::Done);
    }

    #[test]
    fn test_registry_truncation() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("t1", "bash", "cat big", 60);
        let big = "x".repeat(100 * 1024);
        r.on_output_delta("t1", OutputStream::Stdout, &big);
        let state = r.get("t1").unwrap();
        assert!(state.stdout.len() <= MAX_STREAM_BYTES + 1024);
    }

    #[test]
    fn test_registry_listing_order() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("a", "bash", "cmd_a", 60);
        std::thread::sleep(std::time::Duration::from_millis(10));
        r.on_tool_call("b", "bash", "cmd_b", 60);
        let list = r.list();
        assert_eq!(list[0].id, "b"); // newest first
        assert_eq!(list[1].id, "a");
    }

    #[test]
    fn test_registry_failed_and_timeout_status() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("f", "bash", "exit 1", 60);
        r.on_exit("f", Some(1));
        assert_eq!(r.get("f").unwrap().status, TaskStatus::Failed);

        r.on_tool_call("t", "bash", "sleep 10", 1);
        r.on_timeout("t");
        assert_eq!(r.get("t").unwrap().status, TaskStatus::Timeout);
        assert_eq!(r.get("t").unwrap().exit_code, None);
    }

    #[test]
    fn test_result_finalizes_running_task_and_preserves_streaming_terminals() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("error", "web_search", "query", 60);
        r.on_result("error", true);
        assert_eq!(r.get("error").unwrap().status, TaskStatus::Failed);

        r.on_tool_call("exit", "bash", "echo hi", 60);
        r.on_exit("exit", Some(0));
        r.on_result("exit", true);
        assert_eq!(r.get("exit").unwrap().status, TaskStatus::Done);

        r.on_tool_call("timeout", "bash", "sleep 10", 60);
        r.on_timeout("timeout");
        r.on_result("timeout", false);
        assert_eq!(r.get("timeout").unwrap().status, TaskStatus::Timeout);
    }

    /// The wait budget is display-only: exhausting it moves the command to
    /// the background, so there is no "exceeded / stuck" state to derive.
    /// `on_tool_call` must still record the task and keep exactly the budget
    /// the caller gave it.
    #[test]
    fn test_registry_records_the_wait_budget() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("t", "bash", "sleep 5", 600);
        let task = r.get("t").unwrap();
        assert_eq!(task.timeout_sec, 600);
        assert_eq!(task.status, TaskStatus::Running);
        assert_eq!(r.running_count(), 1);

        // A finished task keeps the budget it was started with.
        r.on_exit("t", Some(0));
        assert_eq!(r.get("t").unwrap().timeout_sec, 600);
        assert_eq!(r.get("t").unwrap().status, TaskStatus::Done);
    }

    #[test]
    fn test_registry_duplicate_id_does_not_duplicate_order() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("t1", "bash", "a", 60);
        r.on_tool_call("t1", "bash", "b", 60); // same id, second call overwrites
        let list = r.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].command, "b");
    }

    #[test]
    fn test_abort_all_running_freezes_running_task() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("t1", "bash", "sleep 10", 60);
        assert_eq!(r.get("t1").unwrap().status, TaskStatus::Running);
        assert!(r.get("t1").unwrap().end_time.is_none());
        r.abort_all_running();
        assert_eq!(r.get("t1").unwrap().status, TaskStatus::Aborted);
        assert!(r.get("t1").unwrap().end_time.is_some());
        // Calling again is a no-op for already-aborted tasks.
        let end = r.get("t1").unwrap().end_time.unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        r.abort_all_running();
        assert_eq!(r.get("t1").unwrap().status, TaskStatus::Aborted);
        assert_eq!(r.get("t1").unwrap().end_time.unwrap(), end);
    }

    #[test]
    fn test_abort_all_running_aborts_only_running() {
        let mut r = RunningTaskRegistry::new();
        r.on_tool_call("a", "bash", "cmd_a", 60);
        r.on_tool_call("b", "bash", "cmd_b", 60);
        r.on_tool_call("c", "bash", "cmd_c", 60);
        // Finalize "a" normally, leave "b" and "c" running.
        r.on_exit("a", Some(0));
        assert_eq!(r.running_count(), 2);
        r.abort_all_running();
        assert_eq!(r.running_count(), 0);
        assert_eq!(r.get("a").unwrap().status, TaskStatus::Done);
        assert_eq!(r.get("b").unwrap().status, TaskStatus::Aborted);
        assert_eq!(r.get("c").unwrap().status, TaskStatus::Aborted);
        assert!(r.get("b").unwrap().end_time.is_some());
        assert!(r.get("c").unwrap().end_time.is_some());
    }
}
