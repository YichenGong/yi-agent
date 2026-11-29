//! 通用常驻自愈循环：app 打开期间每 ~30s 确保登记表里的项目都有一个活进程。
//!
//! 这个文件里没有任何「插件」概念：它读的是**通用常驻登记**
//! （`yi_agent_store::resident`），交给 `yi_agent_supervisors::watch` 的统一
//! `ensure`。登记表里任何要求常驻的项目都会被照顾到，与是哪个插件申请的无关。

use std::path::PathBuf;
use std::time::Duration;

/// One budget for a whole resident-watch tick.
///
/// Long enough to start a couple of cold daemons, short enough that a wedged
/// daemon cannot stall subsequent ticks indefinitely.
pub(crate) const WATCH_TICK_BUDGET: Duration = Duration::from_secs(30);

/// 后台自愈循环:app 打开期间每 ~30s 一次,与常驻 watchman 重叠也无害(幂等)。
///
/// 单轮逻辑复用 `yi_agent_supervisors::watch::once_unattended_within`(读通用
/// 登记 → 交给 `ensure`),**不再另写一份**「读登记 → 拉起」的胶水;
/// `ensure_daemons_until` 同样是 CLI 与 watchman 共用的那一份。`resident_dir`
/// 由调用方传入,循环内不重读 `HOME`。
pub(crate) fn spawn_resident_watch_loop(resident_dir: PathBuf) {
    tokio::spawn(async move {
        loop {
            // The tick is blocking on purpose: reading the registration and starting
            // daemons are synchronous, and doing them on a Tokio worker would stall
            // every other task on that thread for as long as a cold daemon takes to
            // answer.
            let tick_dir = resident_dir.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                // One budget for the whole tick, shared across every ensure call.
                // A tick that ran out of time starts nothing further.
                let budget = yi_agent_lifecycle::deadline::Deadline::after(WATCH_TICK_BUDGET);
                yi_agent_supervisors::watch::once_unattended_within(
                    &tick_dir,
                    &budget,
                    &mut |projects| {
                        yi_agent_supervisors::watch::ensure_daemons_until(projects, &budget);
                    },
                );
            })
            .await
            {
                tracing::warn!(%error, "the resident-watch tick failed");
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}
