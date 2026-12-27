//! `sleep` 工具：持久模式下的可中断定时等待。
//!
//! 仅在持久模式开启时可用。等待期间用户插话会通过控制器上的 `watch<u64>`
//! 唤醒通道提前结束等待（见 [`PersistentModeController::subscribe_sleep_wake`]）。
//! 整轮取消由 `act_phase` 对 `call_stream` future 的直接 drop 处理。

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
#[cfg(test)]
use yi_agent_core::ContentBlock;
use yi_agent_core::{
    PersistentModeController, SLEEP_TOOL_NAME, Tool, ToolEvent, ToolMetadata, ToolResult,
};

/// 最短休眠秒数。
pub const MIN_SLEEP_SECONDS: u64 = 1;
/// 最长休眠秒数。
pub const MAX_SLEEP_SECONDS: u64 = 3600;

/// ToolEvents 通道容量（发送失败说明接收端已关闭，此时直接放弃通知）。
const EVENT_CHANNEL_CAPACITY: usize = 8;

/// 可外部注入的休眠器，测试里用它把秒数压缩成毫秒，避免真实墙钟等待。
#[derive(Clone)]
enum Sleeper {
    /// 真实墙钟休眠。
    Real,
    /// 按 `factor` 缩放（1 秒 → factor 毫秒），仅供测试。
    #[cfg(test)]
    Scaled(u64),
}

impl Sleeper {
    async fn sleep(&self, seconds: u64) {
        match self {
            Sleeper::Real => tokio::time::sleep(Duration::from_secs(seconds)).await,
            #[cfg(test)]
            Sleeper::Scaled(factor) => {
                tokio::time::sleep(Duration::from_millis(seconds.saturating_mul(*factor))).await
            }
        }
    }
}

/// `sleep` 工具：按需定时等待，可被用户插话提前唤醒。
#[derive(Clone)]
pub struct SleepTool {
    controller: PersistentModeController,
    sleeper: Sleeper,
}

impl SleepTool {
    /// 生产构造器：真实墙钟休眠。
    pub fn new(controller: PersistentModeController) -> Self {
        Self {
            controller,
            sleeper: Sleeper::Real,
        }
    }

    /// 测试用构造器：把每个秒数缩放到 `factor` 毫秒的墙钟等待。
    ///
    /// 只用于让单元测试保持毫秒级耗时；不影响生产路径。
    #[cfg(test)]
    fn with_scaled_sleeper(controller: PersistentModeController, factor: u64) -> Self {
        Self {
            controller,
            sleeper: Sleeper::Scaled(factor),
        }
    }
}

#[async_trait]
impl Tool for SleepTool {
    fn name(&self) -> &str {
        SLEEP_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Sleep for a bounded duration while waiting for an external event (build, deployment, \
         background process, remote state change). A new user message wakes the sleep early. \
         Only available while persistent mode is enabled."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "seconds": {
                    "type": "integer",
                    "description": "Number of seconds to sleep. Must be between 1 and 3600.",
                    "minimum": MIN_SLEEP_SECONDS,
                    "maximum": MAX_SLEEP_SECONDS
                },
                "reason": {
                    "type": "string",
                    "description": "Optional short note about what external event is being awaited."
                }
            },
            "required": ["seconds"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(EVENT_CHANNEL_CAPACITY);
        let drainer = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let result = self.call_stream(args, tx).await;
        let _ = drainer.await;
        result
    }

    async fn call_stream(
        &self,
        args: Value,
        tx: tokio::sync::mpsc::Sender<ToolEvent>,
    ) -> ToolResult {
        if !self.controller.is_enabled() {
            return ToolResult::error(
                "sleep tool is only available when persistent mode is enabled",
            );
        }

        let seconds = match parse_seconds(&args) {
            Ok(seconds) => seconds,
            Err(message) => return ToolResult::error(message),
        };
        let reason = parse_reason(&args);

        // 先对齐版本号，消除残留唤醒造成的误唤醒竞态（设计 §3.3.2）。
        let mut wake_rx = self.controller.subscribe_sleep_wake();
        wake_rx.borrow_and_update();

        let _ = tx
            .send(ToolEvent::SleepStarted {
                seconds,
                reason: reason.clone(),
            })
            .await;

        let started = std::time::Instant::now();
        let woken_by_user = tokio::select! {
            () = self.sleeper.sleep(seconds) => false,
            changed = wake_rx.changed() => changed.is_ok(),
        };
        let elapsed_seconds = started.elapsed().as_secs();

        let _ = tx
            .send(ToolEvent::SleepEnded {
                elapsed_seconds,
                reason: reason.clone(),
                woken_by_user,
            })
            .await;

        let outcome = if woken_by_user {
            "woken_by_user"
        } else {
            "completed"
        };
        let reason_suffix = reason
            .as_deref()
            .map(|r| format!(" Reason: {r}."))
            .unwrap_or_default();
        let tail = if woken_by_user {
            " Read the user message that follows and adjust accordingly."
        } else {
            ""
        };
        ToolResult::text(format!(
            "Slept for {elapsed_seconds}s ({outcome}).{reason_suffix}{tail}"
        ))
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            read_only: true,
            requires_confirmation: false,
            ..Default::default()
        }
    }
}

/// 解析并校验 `seconds`：必须是 `1..=3600` 的整数。
fn parse_seconds(args: &Value) -> Result<u64, String> {
    let raw = args
        .get("seconds")
        .ok_or_else(|| "missing required field `seconds`".to_string())?;
    let value = raw
        .as_i64()
        .ok_or_else(|| format!("`seconds` must be an integer, got {raw}"))?;
    let seconds = u64::try_from(value).map_err(|_| {
        format!(
            "`seconds` must be between {MIN_SLEEP_SECONDS} and {MAX_SLEEP_SECONDS}, got {value}"
        )
    })?;
    if !(MIN_SLEEP_SECONDS..=MAX_SLEEP_SECONDS).contains(&seconds) {
        return Err(format!(
            "`seconds` must be between {MIN_SLEEP_SECONDS} and {MAX_SLEEP_SECONDS}, got {value}"
        ));
    }
    Ok(seconds)
}

/// 解析可选 `reason`：去首尾空白，空串按 `None` 处理。
fn parse_reason(args: &Value) -> Option<String> {
    args.get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
fn result_text(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use yi_agent_core::PersistentBudgetConfig;

    fn enabled_controller() -> PersistentModeController {
        let controller = PersistentModeController::new(PersistentBudgetConfig::default());
        controller.set_enabled(true);
        controller
    }

    async fn collect_events(tool: &SleepTool, args: Value) -> (ToolResult, Vec<ToolEvent>) {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(EVENT_CHANNEL_CAPACITY);
        let handle = tokio::spawn({
            let tool = tool.clone();
            async move { tool.call_stream(args, tx).await }
        });
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        let result = handle.await.expect("call_stream task panicked");
        (result, events)
    }

    #[tokio::test]
    async fn rejects_when_persistent_mode_disabled() {
        let controller = PersistentModeController::new(PersistentBudgetConfig::default());
        let tool = SleepTool::with_scaled_sleeper(controller, 1);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(EVENT_CHANNEL_CAPACITY);
        let result = tool.call_stream(json!({"seconds": 1}), tx).await;

        assert!(result.is_error, "disabled sleep must be rejected");
        let text = result_text(&result);
        assert!(
            text.contains("sleep tool is only available when persistent mode is enabled"),
            "unexpected error text: {text}"
        );
        assert!(
            rx.try_recv().is_err(),
            "rejected call must not emit tool events"
        );
    }

    #[tokio::test]
    async fn validates_seconds_bounds() {
        let tool = SleepTool::with_scaled_sleeper(enabled_controller(), 1);

        for bad in [
            json!({"seconds": 0}),
            json!({"seconds": -1}),
            json!({"seconds": 3601}),
            json!({}),
        ] {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(EVENT_CHANNEL_CAPACITY);
            let result = tool.call_stream(bad.clone(), tx).await;
            assert!(result.is_error, "expected error for {bad}");
            assert!(
                rx.try_recv().is_err(),
                "invalid args must not emit events for {bad}"
            );
        }

        // 合法值只验证「不会因参数被拒」：用 0 缩放（瞬时完成）避免真等墙钟。
        let instant = SleepTool::with_scaled_sleeper(enabled_controller(), 0);
        for good in [1u64, 2, 3600] {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(EVENT_CHANNEL_CAPACITY);
            let result = instant.call_stream(json!({"seconds": good}), tx).await;
            assert!(
                !result.is_error,
                "expected success for seconds={good}: {}",
                result_text(&result)
            );
            let mut saw_started = false;
            while let Ok(ev) = rx.try_recv() {
                if matches!(ev, ToolEvent::SleepStarted { seconds, .. } if seconds == good) {
                    saw_started = true;
                }
            }
            assert!(saw_started, "expected SleepStarted for seconds={good}");
        }
    }

    #[tokio::test]
    async fn completes_and_emits_sleep_events() {
        let tool = SleepTool::with_scaled_sleeper(enabled_controller(), 1);

        let (result, events) =
            collect_events(&tool, json!({"seconds": 2, "reason": "  waiting for CI  "})).await;

        assert!(
            !result.is_error,
            "sleep should complete: {}",
            result_text(&result)
        );
        let text = result_text(&result);
        assert!(
            text.contains("completed"),
            "text should say completed: {text}"
        );
        assert!(
            text.contains("waiting for CI"),
            "text should mention reason: {text}"
        );

        assert_eq!(events.len(), 2, "expected SleepStarted + SleepEnded");
        match &events[0] {
            ToolEvent::SleepStarted { seconds, reason } => {
                assert_eq!(*seconds, 2);
                assert_eq!(reason.as_deref(), Some("waiting for CI"));
            }
            other => panic!("expected SleepStarted, got {other:?}"),
        }
        match &events[1] {
            ToolEvent::SleepEnded {
                elapsed_seconds,
                reason,
                woken_by_user,
            } => {
                assert_eq!(*elapsed_seconds, 0);
                assert_eq!(reason.as_deref(), Some("waiting for CI"));
                assert!(!woken_by_user);
            }
            other => panic!("expected SleepEnded, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn wakes_early_on_interjection_signal() {
        let controller = enabled_controller();
        let tool = SleepTool::with_scaled_sleeper(controller.clone(), 60);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(EVENT_CHANNEL_CAPACITY);
        let handle = {
            let tool = tool.clone();
            tokio::spawn(async move { tool.call_stream(json!({"seconds": 60}), tx).await })
        };

        let started = match rx.recv().await {
            Some(ToolEvent::SleepStarted { seconds, .. }) => seconds,
            Some(other) => panic!("unexpected event before SleepStarted: {other:?}"),
            None => panic!("channel closed before SleepStarted"),
        };
        assert_eq!(started, 60);

        controller.notify_sleep_wake();

        let ended = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("sleep should end promptly after interjection")
            .expect("channel must deliver SleepEnded");
        match ended {
            ToolEvent::SleepEnded {
                woken_by_user,
                reason,
                ..
            } => {
                assert!(woken_by_user, "interjection must mark woken_by_user");
                assert_eq!(reason, None);
            }
            other => panic!("expected SleepEnded, got {other:?}"),
        }

        let result = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("call_stream must return")
            .expect("task must not panic");
        assert!(!result.is_error);
        assert!(
            result_text(&result).contains("woken_by_user"),
            "text should say woken_by_user: {}",
            result_text(&result)
        );
    }

    #[tokio::test]
    async fn ignores_stale_wake_signal_before_sleep_starts() {
        let controller = enabled_controller();
        // 上一次睡眠留下的唤醒信号：必须在本次睡眠开始前被消化掉。
        controller.notify_sleep_wake();
        controller.notify_sleep_wake();

        let tool = SleepTool::with_scaled_sleeper(controller.clone(), 20);
        let (result, events) = collect_events(&tool, json!({"seconds": 20})).await;

        assert!(!result.is_error, "{}", result_text(&result));
        assert!(
            result_text(&result).contains("completed"),
            "stale wake must not wake the new sleep: {}",
            result_text(&result)
        );
        match events.last() {
            Some(ToolEvent::SleepEnded { woken_by_user, .. }) => {
                assert!(!woken_by_user, "stale signal must not set woken_by_user")
            }
            other => panic!("expected SleepEnded, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dropping_future_cancels_cleanly() {
        let controller = enabled_controller();
        let tool = SleepTool::with_scaled_sleeper(controller.clone(), 60);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(EVENT_CHANNEL_CAPACITY);
        let handle = {
            let tool = tool.clone();
            tokio::spawn(async move { tool.call_stream(json!({"seconds": 60}), tx).await })
        };

        match rx.recv().await {
            Some(ToolEvent::SleepStarted { .. }) => {}
            other => panic!("expected SleepStarted, got {other:?}"),
        }

        // 模拟 act_phase 对 call_token 取消时的 drop。
        handle.abort();
        let join = handle.await;
        assert!(join.is_err(), "aborted call_stream must cancel");

        // 取消后不应留下任何 SleepEnded 或泄漏的唤醒订阅。
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Err(_) => {}
            Ok(Some(other)) => panic!("unexpected event after cancel: {other:?}"),
            Ok(None) => {}
        }

        // 控制器仍然可用：下一次正常睡眠能完成。
        let tool = SleepTool::with_scaled_sleeper(controller, 1);
        let (result, events) = collect_events(&tool, json!({"seconds": 1})).await;
        assert!(!result.is_error, "{}", result_text(&result));
        assert_eq!(events.len(), 2, "next sleep must emit its own events");
    }
}
