//! 旁问功能的开关判定。
//!
//! 形状与 [`crate::kanban_gate`] 一致，**已无实验开关**：旁问从 2026-12-02 起转为
//! 默认功能，`side_conversation` 已从 `yi-agent-flags` 的实验注册表移除（见
//! `side_conversation_is_no_longer_an_experimental_flag`）。因此生产入口
//! [`from_process_environment`] 恒返回 `true`，dev 与 release 构建一致。
//!
//! 为什么仍保留可注入的 [`SideGate`] 闭包：`rpc/side.rs` 与 `initialize` 保留了
//! 「能力未开放时返回 `-32601` 且优先于 scope 校验」的防御性契约，既有集成测试通过
//! 注入 `Arc::new(|| false)` 验证该边界。

use std::sync::Arc;

/// 旁问开关的历史键名，仅用于守住它不再回到实验注册表。
pub const SIDE_CONVERSATION_FLAG: &str = "side_conversation";

/// 每请求判定旁问是否可用。
///
/// 保持闭包形态以便测试注入 `false` 验证关闭态契约。
pub type SideGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 生产入口：恒为开。
///
/// 旁问已是默认功能，不再受 `build_kind` 或 `flags.json` 门控。返回 `bool`
/// 而非常量值，与 `SideGate` 签名直接对齐。
pub fn from_process_environment() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_conversation_is_no_longer_an_experimental_flag() {
        assert!(
            yi_agent_flags::find(SIDE_CONVERSATION_FLAG).is_none(),
            "side_conversation graduated to a default feature and must not be in the experimental registry"
        );
    }

    #[test]
    fn the_process_environment_entry_is_always_on() {
        assert!(
            from_process_environment(),
            "side conversation is a default feature in all build kinds"
        );
    }
}
