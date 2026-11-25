//! 通用常驻自愈循环：app 打开期间每 ~30s 确保登记表里的项目都有一个活进程。
//!
//! 这个文件里没有任何「插件」概念：它读的是**通用常驻登记**
//! （`yi_agent_store::resident`），交给 `yi_agent_supervisors::watch` 的统一
//! `ensure`。登记表里任何要求常驻的项目都会被照顾到，与是哪个插件申请的无关。

use std::path::PathBuf;
use std::time::Duration;

/// One budget for a whole resident-watch tick.
///
/// The tick runs under the instance gate, so this is also the longest a migration
/// can be made to wait by a tick that is already in flight. Long enough to start a
/// couple of cold daemons, short enough that a wedged one cannot wedge migrations.
pub(crate) const WATCH_TICK_BUDGET: Duration = Duration::from_secs(30);

/// 后台自愈循环:app 打开期间每 ~30s 一次,与常驻 watchman 重叠也无害(幂等)。
///
/// 单轮逻辑复用 `yi_agent_supervisors::watch::once_unattended_within`(读通用
/// 登记 → 交给 `ensure`),**不再另写一份**「读登记 → 拉起」的胶水;
/// `ensure_daemons_until` 同样是 CLI 与 watchman 共用的那一份。`resident_dir`
/// 由调用方传入,循环内不重读 `HOME`。
pub(crate) fn spawn_resident_watch_loop(
    resident_dir: PathBuf,
    bringup: std::sync::Arc<yi_agent_subagent::binding::BringUpChoice>,
) {
    // The resident directory *is* the instance home (`paths::instance_home`), so the
    // retirement marker sits beside the registration it governs. Deriving it instead
    // of re-reading `YI_AGENT_HOME` also keeps the injected dir used in tests.
    let instance_home = resident_dir.clone();
    // Whether this process owns an embedded daemon, decided once from the entry
    // point's own declaration. A managed frontend already has the guardian's
    // daemon; starting an embedded `daemon serve` here would make the two bind the
    // same socket, and the guardian's daemon is the one that loses -- every later
    // conversation then runs without delegation because its project can never
    // reach `managedReady`. Reading it outside the loop is deliberate: the entry
    // point cannot change while the process lives, and a per-tick read would make
    // the two branches look interchangeable.
    // Read from the same snapshot the attach path uses. Asking the entry point's
    // declaration a second time is how watch and attach came to disagree: an env
    // override would flip one and not the other.
    let embedded = bringup.policy == yi_agent_subagent::attach::BringUpPolicy::Embedded;
    tokio::spawn(async move {
        loop {
            // 两道闸门都在 `once_unattended_within` 里：进程级（本前端是不是 managed）
            // 与实例级（迁移标记）。前者是本轮补的——一个**全新**实例没有迁移标记，
            // 却已经是 managed，只看标记就会让它在这里起一个 embedded daemon，与
            // guardian 的 daemon 抢同一个 socket。登记仍然读，但「无人时应运行」的旧
            // 语义已被 managed 生命周期取代。循环**不退出**，因为迁移标记可以在同一
            // 进程存活期间写入（用户在 App 里确认迁移），退出会让状态永远停在旧判断上。
            // The tick is blocking on purpose: acquiring the instance gate,
            // re-reading the markers and starting daemons are all synchronous, and
            // doing them on a Tokio worker would stall every other task on that
            // thread for as long as a cold daemon takes to answer. `spawn_blocking`
            // also keeps the gate tied to the worker: dropping the async task does
            // not release it early, because the worker owns it.
            let tick_home = instance_home.clone();
            let tick_dir = resident_dir.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                // One budget for the whole tick, spent by both the gate wait and
                // the ensure calls. A tick that ran out of time starts nothing.
                let budget = yi_agent_lifecycle::deadline::Deadline::after(WATCH_TICK_BUDGET);
                yi_agent_supervisors::watch::once_unattended_within(
                    &tick_home,
                    &tick_dir,
                    embedded,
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
