//! 项目看板按需自愈的进程内去重与指数退避登记表。
//!
//! 桌面端看板每 1–5 秒轮询一次 `kanban/board`。当项目的 daemon 被停掉时，不能让
//! 每次轮询都各自 spawn 一个 `ensure_managed` / `ensure_running_until`（既浪费
//! 进程也放大失败日志）；也不能在拉起持续失败时每秒重试打爆宿主机。
//!
//! 本模块保存纯内存态的每项目唤醒状态：
//! - `in_flight` 并发去重：同一项目同时只允许一个后台拉起任务在跑；
//! - 失败指数退避：`15s -> 30s -> 60s -> 120s -> 240s -> 300s`（封顶 300s）；
//! - `force_retry`（对应前端「立即重试」）：允许绕过冷却窗口，但仍受 `in_flight` 保护；
//! - 成功或外部确认 `ok` / `kanban/add` 时重置失败计数与冷却。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 首次拉起失败后的基础退避时间。
const BASE_COOLDOWN: Duration = Duration::from_secs(15);
/// 连续失败的退避封顶时间。
const MAX_COOLDOWN: Duration = Duration::from_secs(300);

/// 单个项目的唤醒状态。
#[derive(Debug, Default)]
struct WakeState {
    in_flight: bool,
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_error: Option<String>,
}

/// 尝试认领一次项目 daemon 拉起的结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ClaimOutcome {
    /// 成功认领：调用方应立即在后台执行拉起，完成后务必调用 `finish_ok` 或 `finish_err`。
    Claimed,
    /// 已有一次拉起正在进行中，调用方不应重复 spawn，直接返回 `starting`。
    AlreadyInFlight,
    /// 上次拉起失败且仍在指数退避冷却期内，本次不触发拉起。
    CoolingDown { last_error: Option<String> },
}

/// 进程内拉起看板 daemon 的钩子。生产走 [`crate::rpc::kanban::wake_project_daemon`]；
/// 测试注入一个不 spawn 进程的替身，避免拿 libtest 二进制当 daemon 起出去。
pub(crate) type KanbanWakeHook =
    std::sync::Arc<dyn Fn(&Path) -> Result<bool, String> + Send + Sync>;

/// 进程内按项目键控的看板自愈登记表。
///
/// 内部包一层 `Arc<Mutex<...>>`，克隆后可直接移入 `tokio::task::spawn_blocking`
/// 回调完成状态回写，与 `ProbeRegistry` 同构。
#[derive(Clone, Default)]
pub(crate) struct KanbanWakeRegistry {
    inner: Arc<Mutex<HashMap<PathBuf, WakeState>>>,
    wake_override: Option<KanbanWakeHook>,
}

impl KanbanWakeRegistry {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 带可注入唤醒钩子的构造：`Some` 时 [`Self::wake`] 走它而不是真的
    /// `spawn_detached` 拉起 daemon。生产传 `None`。
    pub(crate) fn with_wake_override(wake_override: Option<KanbanWakeHook>) -> Self {
        Self {
            wake_override,
            ..Self::default()
        }
    }

    /// 真正执行一次项目 daemon 拉起：优先用注入的钩子，否则走生产入口。
    pub(crate) fn wake(&self, project: &Path) -> Result<bool, String> {
        match &self.wake_override {
            Some(hook) => hook(project),
            None => crate::rpc::kanban::wake_project_daemon(project),
        }
    }

    /// 尝试认领 `project` 的一次拉起。`force_retry = true` 可绕过冷却，但不能绕过 `in_flight`。
    pub(crate) fn try_claim(&self, project: &Path, force_retry: bool) -> ClaimOutcome {
        self.try_claim_at(project, force_retry, Instant::now())
    }

    pub(crate) fn try_claim_at(
        &self,
        project: &Path,
        force_retry: bool,
        now: Instant,
    ) -> ClaimOutcome {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let state = map.entry(project.to_path_buf()).or_default();

        if state.in_flight {
            return ClaimOutcome::AlreadyInFlight;
        }
        if !force_retry
            && let Some(until) = state.cooldown_until
            && until > now
        {
            return ClaimOutcome::CoolingDown {
                last_error: state.last_error.clone(),
            };
        }

        state.in_flight = true;
        ClaimOutcome::Claimed
    }

    /// 后台拉起成功：结束 `in_flight` 并清空失败计数与冷却。
    pub(crate) fn finish_ok(&self, project: &Path) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = map.get_mut(project) {
            state.in_flight = false;
            state.consecutive_failures = 0;
            state.cooldown_until = None;
            state.last_error = None;
        }
    }

    /// 后台拉起失败：结束 `in_flight`，递增失败计数并设置指数退避冷却。
    pub(crate) fn finish_err(&self, project: &Path, error: impl Into<String>) {
        self.finish_err_at(project, error, Instant::now());
    }

    pub(crate) fn finish_err_at(&self, project: &Path, error: impl Into<String>, now: Instant) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let state = map.entry(project.to_path_buf()).or_default();
        state.in_flight = false;
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        state.cooldown_until = Some(now + cooldown_for(state.consecutive_failures));
        state.last_error = Some(error.into());
    }

    /// 外部重置（`kanban/board` 读到 `ok` 或 `kanban/add` 重新装配）：清除失败计数与冷却。
    ///
    /// 注意不强行清除 `in_flight`：如果真有后台任务还没返回，让它自己收尾，避免并发重入。
    pub(crate) fn reset(&self, project: &Path) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = map.get_mut(project) {
            state.consecutive_failures = 0;
            state.cooldown_until = None;
            state.last_error = None;
        }
    }
}

/// 第 `failures` 次（从 1 起）失败对应的冷却时长：`15s * 2^(n-1)`，封顶 `300s`。
fn cooldown_for(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(16);
    let secs = BASE_COOLDOWN
        .as_secs()
        .saturating_mul(1u64 << shift)
        .min(MAX_COOLDOWN.as_secs());
    Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_claim_deduplicates_until_finished() {
        let reg = KanbanWakeRegistry::new();
        let project = Path::new("/proj/a");
        let t0 = Instant::now();

        assert_eq!(reg.try_claim_at(project, false, t0), ClaimOutcome::Claimed);
        assert_eq!(
            reg.try_claim_at(project, false, t0),
            ClaimOutcome::AlreadyInFlight
        );
        // 即使 force_retry=true，in_flight 期间也绝不重复起任务。
        assert_eq!(
            reg.try_claim_at(project, true, t0),
            ClaimOutcome::AlreadyInFlight
        );

        reg.finish_ok(project);
        assert_eq!(reg.try_claim_at(project, false, t0), ClaimOutcome::Claimed);
    }

    #[test]
    fn failures_apply_exponential_backoff_capped_at_300s() {
        let reg = KanbanWakeRegistry::new();
        let project = Path::new("/proj/a");
        let mut now = Instant::now();

        let expected_secs = [15u64, 30, 60, 120, 240, 300, 300];
        for (idx, secs) in expected_secs.into_iter().enumerate() {
            let err_msg = format!("boom-{idx}");
            assert_eq!(
                reg.try_claim_at(project, false, now),
                ClaimOutcome::Claimed,
                "step {idx}"
            );
            reg.finish_err_at(project, err_msg.clone(), now);

            // 冷却结束前 1 秒：普通请求被拦在冷却期，并返回上次失败原因。
            assert_eq!(
                reg.try_claim_at(project, false, now + Duration::from_secs(secs - 1)),
                ClaimOutcome::CoolingDown {
                    last_error: Some(err_msg),
                },
                "step {idx} before cooldown end"
            );

            // 到达冷却终点：允许下一次认领。
            now += Duration::from_secs(secs);
        }
    }

    #[test]
    fn force_retry_bypasses_cooldown_and_ok_or_reset_clears_it() {
        let reg = KanbanWakeRegistry::new();
        let project = Path::new("/proj/a");
        let t0 = Instant::now();

        assert_eq!(reg.try_claim_at(project, false, t0), ClaimOutcome::Claimed);
        reg.finish_err_at(project, "first fail", t0);

        // 普通请求仍在 15s 冷却期。
        assert_eq!(
            reg.try_claim_at(project, false, t0 + Duration::from_secs(5)),
            ClaimOutcome::CoolingDown {
                last_error: Some("first fail".to_string()),
            }
        );

        // force_retry 绕过冷却，拿到 Claimed。
        assert_eq!(
            reg.try_claim_at(project, true, t0 + Duration::from_secs(5)),
            ClaimOutcome::Claimed
        );
        // 成功后清空失败计数与冷却。
        reg.finish_ok(project);
        assert_eq!(
            reg.try_claim_at(project, false, t0 + Duration::from_secs(6)),
            ClaimOutcome::Claimed
        );

        // 再次失败进入冷却，然后用外部 reset 清除。
        reg.finish_err_at(project, "second fail", t0 + Duration::from_secs(6));
        assert!(matches!(
            reg.try_claim_at(project, false, t0 + Duration::from_secs(7)),
            ClaimOutcome::CoolingDown { .. }
        ));
        reg.reset(project);
        assert_eq!(
            reg.try_claim_at(project, false, t0 + Duration::from_secs(7)),
            ClaimOutcome::Claimed
        );
    }
}
