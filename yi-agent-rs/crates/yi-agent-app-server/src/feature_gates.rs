//! 功能开关的统一判定。
//!
//! 本模块收口原先 7 个同构的 `*_gate.rs` 文件：
//! - `yi-agent-flags` 实验开关：组长（[`LEAD_AGENT_FLAG`]）、持久模式
//!   （[`PERSISTENT_MODE_FLAG`]）；
//! - 已转正为默认功能的历史开关：看板（[`KANBAN_FLAG`]）、旁问
//!   （[`SIDE_CONVERSATION_FLAG`]）、会话互聊（[`SESSION_MESSAGING_FLAG`]）、
//!   重启自动续跑（[`AUTO_RESUME_ON_RESTART_FLAG`]）；
//! - 进程级 `AtomicBool` 运行期闸门：实时演播台（`live_preview`）与
//!   CES Demo（重导出 [`yi_agent_runtime::ces_demo_gate`]）。
//!
//! 判定一律是**闭包**（[`FeatureGate`]）而不是装配时算一次的 `bool`。用户在设置页
//! 拨开关时，装配快照会让「关掉」在已运行的宿主上完全无效；闭包在每个消费点现读，
//! 于是 RPC、列表下发、新会话与恢复路径都按当前值生效。
//!
//! 生产入口按闸门来源区分：
//! - 实验开关用 [`flag_gate`]（每次调用重读 `flags.json` + 构建类型硬闸）；
//! - 已转正功能用 [`always_on`]（恒开，保留闭包形态只为测试注入关闭态）；
//! - 实时演播台用 [`live_preview_gate`]（读进程级 [`is_process_live_preview_enabled`]）。
//!
//! 测试不走生产入口——它们直接给 [`constant`] 或注入 `Arc<AtomicBool>`，在并行测试
//! 里不必碰进程级 `YI_AGENT_HOME`。

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// ---------------------------------------------------------------------------
// 共享原语
// ---------------------------------------------------------------------------

/// 每请求判定某功能是否可用。
///
/// 是闭包而不是 `bool`：用户的开关值可能在运行中改变，装配时算一次的快照会让
/// 「关掉开关」在已运行的宿主上完全无效。
pub type FeatureGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 从 `flags.json` + 构建类型解析指定实验开关的生效值。**不读环境变量**：那是
/// 进程级的，会让并行测试互相污染。
///
/// 不叫 `is_enabled` 是为了避免与 `yi_agent_flags::is_enabled` 混淆：后者读进程级
/// `YI_AGENT_HOME`，本函数只读调用方给的路径。
pub fn resolve_flag_from_store(flags_path: &Path, flag: &str, build_kind: &str) -> bool {
    // 复用库的取值链（默认 → 文件 → 构建类型硬闸），但不走它的环境变量层。
    matches!(
        yi_agent_flags::store::status_at(flags_path, flag, build_kind, None),
        (true, _)
    )
}

/// 生产入口（实验开关）：每次调用都从真实环境重读，供装配点使用。
///
/// 这里**刻意**读进程级环境（与 [`resolve_flag_from_store`] 相反）：生产进程里
/// 那正是当前 `flags.json` 与 `build_kind` 的权威来源，也是「运行中拨开关即时
/// 生效」的落点。测试不走它——它们直接给 [`constant`] 或注入自己的闭包。
pub fn flag_gate(flag: &'static str) -> FeatureGate {
    Arc::new(move || yi_agent_flags::is_enabled(flag))
}

/// 固定值闭包，供调用方（尤其是测试）注入一个不变的判定。
pub fn constant(enabled: bool) -> FeatureGate {
    Arc::new(move || enabled)
}

/// 已转正为默认功能的历史开关的生产入口：恒为开。
///
/// 仍返回闭包而非常量 `bool`：`kanban`/`side` 的消费点保留了「用户显式关掉」的
/// 防御分支，测试要注入 `Arc::new(|| false)` 验证那条路——把闭包换成 bool 会删掉
/// 这条防线。返回闭包也让装配处无需另写包装。
pub fn always_on() -> FeatureGate {
    constant(true)
}

/// 判定入口。`None` = 装配方漏传，**失败关闭**。
///
/// 失败关闭是刻意的：默认打开一个未验证的功能，代价远大于默认关闭。
pub fn is_enabled(gate: Option<&FeatureGate>) -> bool {
    gate.is_some_and(|f| f())
}

// ---------------------------------------------------------------------------
// Flag 常量
// ---------------------------------------------------------------------------

/// 组长总开关的名字。与注册表同源：`flags_match_the_registry_...` 钉住一致。
pub const LEAD_AGENT_FLAG: &str = "lead_agent";

/// 会话互聊开关的历史键名，仅用于守住它不再回到实验注册表。
pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";

/// 持久模式总开关的名字。与注册表同源。
pub const PERSISTENT_MODE_FLAG: &str = yi_agent_flags::registry::PERSISTENT_MODE_FLAG;

/// ChatGPT 订阅 OAuth 开关的名字。与注册表同源。
pub const CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str =
    yi_agent_flags::registry::CHATGPT_SUBSCRIPTION_OAUTH_FLAG;

/// 看板开关的名字。与 `rpc::kanban::ops` 的 `SWITCH_KEY`、看板清单的
/// `switch_key` 同源，由 `kanban_is_no_longer_an_experimental_flag` 钉住（用于
/// 兼容旧清单）。看板已转正，不在实验注册表内。
pub const KANBAN_FLAG: &str = "superpowers_kanban";

/// 旁问开关的历史键名，仅用于守住它不再回到实验注册表。
pub const SIDE_CONVERSATION_FLAG: &str = "side_conversation";

/// 重启自动续跑开关的历史键名，仅用于守住它不再回到实验注册表。
pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";

// ---------------------------------------------------------------------------
// 进程级运行期闸门：live_preview（实时演播台）
// ---------------------------------------------------------------------------
//
// 实时演播台已从实验开关毕业：不再是 `flags.json` 里的 `live_preview`（实验注册表
// 中已无此项），而是启动时从 `preferences.json` 载入、经 `ui/settings/write`
// 热切换的进程级 `AtomicBool` 闸门。

static LIVE_PREVIEW_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级实时演播台运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_live_preview_enabled(enabled: bool) {
    LIVE_PREVIEW_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级实时演播台运行期闸门当前状态。
pub fn is_process_live_preview_enabled() -> bool {
    LIVE_PREVIEW_ENABLED.load(Ordering::Relaxed)
}

/// 实时预览台的生产入口：每次调用都读进程级运行期闸门。
///
/// 闸门启动时由 `preferences.json` 的 `live_stage_enabled` 载入，之后每次
/// `ui/settings/write` 现改现生效。测试不走它——它们直接给 [`constant`]。
pub fn live_preview_gate() -> FeatureGate {
    Arc::new(is_process_live_preview_enabled)
}

/// 串行化所有读写 [`LIVE_PREVIEW_ENABLED`] 的测试。
///
/// 该开关是进程级 `AtomicBool`，`cargo test` 的同一个测试进程里多个用例并发
/// 跑时会互相踩；改动它的用例先取此锁。
#[cfg(test)]
pub(crate) static LIVE_PREVIEW_GATE_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

// ---------------------------------------------------------------------------
// 进程级运行期闸门：ces_demo（CES Demo 模式）
// ---------------------------------------------------------------------------
//
// 底层状态唯一真源位于 [`yi_agent_runtime::ces_demo_gate`]：此处重导出供
// `app-server` 内各模块调用，保证 `ui/settings/write` 翻转闸门后，
// `yi-agent-runtime`（历史图片上限自动收窄为 1）与 `app-server`（首轮重命名延迟）
// 读到的是同一份原子状态。

pub use yi_agent_runtime::ces_demo_gate::{
    CES_DEMO_MAX_HISTORY_IMAGES, effective_max_history_images, is_process_ces_demo_enabled,
    set_ces_demo_enabled,
};

/// 串行化所有读写进程级 CES Demo 闸门的测试，避免并行测试互相踩踏状态。
#[cfg(test)]
pub(crate) static CES_DEMO_GATE_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// RAII 守卫：在测试作用域内设置闸门值，离开（含 panic）时复位为 `false`。
#[cfg(test)]
pub(crate) struct CesDemoGateGuard;

#[cfg(test)]
impl CesDemoGateGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        set_ces_demo_enabled(enabled);
        Self
    }
}

#[cfg(test)]
impl Drop for CesDemoGateGuard {
    fn drop(&mut self) {
        set_ces_demo_enabled(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一条测试钉住整族契约：`None` 失败关闭、注入常量值优先、闭包随运行时翻转、
    /// `always_on` 可被测试注入的闭包覆盖。
    #[test]
    fn gate_contract_fails_closed_follows_injection_and_live_flips() {
        use std::sync::atomic::{AtomicBool, Ordering};
        // `None` 是「装配方漏传」的兜底，必须失败关闭，不能默认打开一个未验证的功能。
        assert!(!is_enabled(None));

        // 注入常量值优先。
        assert!(is_enabled(Some(&constant(true))));
        assert!(!is_enabled(Some(&constant(false))));

        // 闭包现读，随运行时翻转。
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let gate: FeatureGate = Arc::new(move || flag_clone.load(Ordering::Relaxed));
        assert!(!is_enabled(Some(&gate)));
        flag.store(true, Ordering::Relaxed);
        assert!(is_enabled(Some(&gate)));
        flag.store(false, Ordering::Relaxed);
        assert!(!is_enabled(Some(&gate)));

        // 已转正功能的生产入口恒开，但闭包形态仍允许测试注入显式关闭。
        assert!(is_enabled(Some(&always_on())));
        let off: FeatureGate = Arc::new(|| false);
        assert!(!is_enabled(Some(&off)));
    }

    /// 两个实验开关的常量名必须与 `yi-agent-flags` 注册表一致；且 stable 构建
    /// 忽略 `flags.json` 里的显式打开，dev 构建采纳。
    #[test]
    fn flags_match_the_registry_and_a_stable_build_always_reports_off() {
        assert_eq!(LEAD_AGENT_FLAG, "lead_agent");
        assert_eq!(PERSISTENT_MODE_FLAG, "persistent_mode");
        for flag in [LEAD_AGENT_FLAG, PERSISTENT_MODE_FLAG] {
            assert!(
                yi_agent_flags::find(flag).is_some(),
                "the gate and the registry must agree on the name: {flag}"
            );
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("flags.json");
        std::fs::write(
            &path,
            r#"{"version":1,"flags":{"lead_agent":true,"persistent_mode":true}}"#,
        )
        .expect("write flags");
        for flag in [LEAD_AGENT_FLAG, PERSISTENT_MODE_FLAG] {
            assert!(
                resolve_flag_from_store(&path, flag, "dev"),
                "a dev build honors an explicit on: {flag}"
            );
            assert!(
                !resolve_flag_from_store(&path, flag, "release"),
                "a stable build must ignore the file entirely: {flag}"
            );
        }
    }

    #[test]
    fn kanban_is_no_longer_an_experimental_flag() {
        assert!(
            yi_agent_flags::find(KANBAN_FLAG).is_none(),
            "kanban graduated to a default feature and must not be in the experimental registry"
        );
        assert_eq!(
            KANBAN_FLAG,
            crate::rpc::kanban::ops::switch_key(),
            "the gate and `rpc::kanban::ops` keep the same key name for legacy manifests"
        );
    }

    #[test]
    fn side_conversation_is_no_longer_an_experimental_flag() {
        assert!(
            yi_agent_flags::find(SIDE_CONVERSATION_FLAG).is_none(),
            "side_conversation graduated to a default feature and must not be in the experimental registry"
        );
    }

    #[test]
    fn session_messaging_is_no_longer_an_experimental_flag() {
        assert_eq!(SESSION_MESSAGING_FLAG, "session_messaging");
        assert!(
            yi_agent_flags::find(SESSION_MESSAGING_FLAG).is_none(),
            "session_messaging graduated to a default feature and must not be in the experimental registry"
        );
    }

    #[test]
    fn auto_resume_on_restart_is_no_longer_an_experimental_flag() {
        assert_eq!(AUTO_RESUME_ON_RESTART_FLAG, "auto_resume_on_restart");
        assert!(
            yi_agent_flags::find(AUTO_RESUME_ON_RESTART_FLAG).is_none(),
            "auto_resume_on_restart graduated to a default feature and must not be in the experimental registry"
        );
    }

    /// 测试结束（包括断言失败 panic）时把进程级闸门复位为 `false`，
    /// 免得把 `true` 泄漏给同一进程里并发的其它用例。
    struct LivePreviewReset;

    impl Drop for LivePreviewReset {
        fn drop(&mut self) {
            set_live_preview_enabled(false);
        }
    }

    /// 进程级实时演播台闸门默认关闭，且已装配的闭包与直接读闸门都立即跟随运行时翻转。
    #[tokio::test]
    async fn the_live_preview_process_gate_reflects_runtime_flips() {
        let _lock = LIVE_PREVIEW_GATE_TEST_LOCK.lock().await;
        let _reset = LivePreviewReset;
        set_live_preview_enabled(false);
        let gate = live_preview_gate();
        assert!(
            !is_enabled(Some(&gate)),
            "the process gate must default to off"
        );
        assert!(!is_process_live_preview_enabled());

        set_live_preview_enabled(true);
        assert!(is_process_live_preview_enabled());
        assert!(
            is_enabled(Some(&gate)),
            "a gate built earlier must observe the runtime flip"
        );

        set_live_preview_enabled(false);
        assert!(!is_process_live_preview_enabled());
        assert!(!is_enabled(Some(&gate)));
    }
}
