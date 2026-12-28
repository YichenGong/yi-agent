//! 普通会话跨项目互聊（`session_messaging`）的实时开关判定。
//!
//! 会话互聊是一组跨层能力（RPC、列表下发、投递路径）。它们必须由**同一个**判定
//! 控制——散落各处各写一遍 `is_enabled("session_messaging")` 时，抄错一个字符串
//! 就是静默失效，而且没有任何测试会失败。
//!
//! 形状与 [`crate::lead_gate`] 一致：判定是**闭包**而不是装配时算一次的 `bool`。
//! 用户在设置页拨开关时，装配快照会让「关掉」在已运行的宿主上完全无效；闭包在
//! 每个消费点现读，于是所有消费点都按当前值生效。
//!
//! 生产入口 [`from_process_environment`] 每次调用重读真实环境（`flags.json` +
//! 构建类型硬闸）。测试不走它——它们直接给 [`constant`] 或注入
//! `Arc<AtomicBool>`，在并行测试里不必碰进程级 `YI_AGENT_HOME`。

use std::path::Path;
use std::sync::Arc;

/// 会话互聊总开关的名字。与注册表同源：`the_flag_name_matches_the_registry` 钉住一致。
pub const SESSION_MESSAGING_FLAG: &str = yi_agent_flags::registry::SESSION_MESSAGING_FLAG;

/// 每请求判定会话互聊能力是否可用。
///
/// 是闭包而不是 `bool`：用户的开关值可能在运行中改变，装配时算一次的快照会让
/// 「关掉开关」在已运行的宿主上完全无效——那正是本功能要消除的状态。
pub type PeerMessagingGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 从 `flags.json` + 构建类型解析生效值。**不读环境变量**：那是进程级的，会让
/// 并行测试互相污染。
///
/// 不叫 `is_enabled` 是为了避免与 `yi_agent_flags::is_enabled` 混淆：后者读进程
/// 级 `YI_AGENT_HOME`，本函数只读调用方给的路径。
pub fn resolve_from_store(flags_path: &Path, build_kind: &str) -> bool {
    // 复用库的取值链（默认 → 文件 → 构建类型硬闸），但不走它的环境变量层。
    matches!(
        yi_agent_flags::store::status_at(flags_path, SESSION_MESSAGING_FLAG, build_kind, None),
        (true, _)
    )
}

/// 生产入口：每次调用都从真实环境重读，供装配点使用。
///
/// 这里**刻意**读进程级环境（与 [`resolve_from_store`] 相反）：生产进程里那正是
/// 当前 `flags.json` 与 `build_kind` 的权威来源，也是「运行中拨开关即时生效」
/// 的落点。测试不走它——它们直接给 [`constant`] 或注入自己的闭包。
pub fn from_process_environment() -> PeerMessagingGate {
    Arc::new(|| yi_agent_flags::is_enabled(SESSION_MESSAGING_FLAG))
}

/// 固定值闭包，供调用方（尤其是测试）注入一个不变的判定。
pub fn constant(enabled: bool) -> PeerMessagingGate {
    Arc::new(move || enabled)
}

/// 判定入口。`None` = 装配方漏传，**失败关闭**。
///
/// 失败关闭是刻意的：默认打开一个未验证的功能，代价远大于默认关闭。
pub fn is_session_messaging_enabled(gate: Option<&PeerMessagingGate>) -> bool {
    gate.is_some_and(|f| f())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 一条测试钉住整族契约：`None` 失败关闭、注入常量值优先、闭包随运行时翻转、
    /// 旗标名与注册表一致。
    #[test]
    fn gate_contract_fails_closed_follows_injection_and_live_flips() {
        // `None` 是「装配方漏传」的兜底，必须失败关闭，不能默认打开一个未验证的功能。
        assert!(!is_session_messaging_enabled(None));

        // 注入常量值优先。
        assert!(is_session_messaging_enabled(Some(&constant(true))));
        assert!(!is_session_messaging_enabled(Some(&constant(false))));

        // 闭包现读，随运行时翻转。
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let gate: PeerMessagingGate = Arc::new(move || flag_clone.load(Ordering::Relaxed));
        assert!(!is_session_messaging_enabled(Some(&gate)));
        flag.store(true, Ordering::Relaxed);
        assert!(is_session_messaging_enabled(Some(&gate)));
        flag.store(false, Ordering::Relaxed);
        assert!(!is_session_messaging_enabled(Some(&gate)));

        // 旗标名与实验注册表一致。
        assert_eq!(SESSION_MESSAGING_FLAG, "session_messaging");
        assert!(
            yi_agent_flags::find(SESSION_MESSAGING_FLAG).is_some(),
            "the gate and the registry must agree on the name"
        );
    }

    #[test]
    fn release_build_forces_flag_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flags_path = dir.path().join("flags.json");
        std::fs::write(
            &flags_path,
            r#"{"version":1,"flags":{"session_messaging":true}}"#,
        )
        .expect("write flags");
        assert!(resolve_from_store(&flags_path, "dev"));
        assert!(!resolve_from_store(&flags_path, "release"));
    }
}
