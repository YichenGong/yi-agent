//! 看板开关的判定。
//!
//! 关系链与 [`crate::side_gate`] 形状相似，但**已无实验开关**：看板从
//! 2026-11-30 起转为默认功能，`superpowers_kanban` 已从 `yi-agent-flags` 的
//! 实验注册表移除（见 `kanban_is_no_longer_an_experimental_flag`）。因此生产
//! 入口 [`from_process_environment`] 恒返回 `true`，dev 与 release 构建一致。
//!
//! 为什么仍保留可注入的 [`KanbanGate`] 闭包：`kanban/add`、`kanban/mergeRequest`、
//! `kanban/mergeCancel` 与 `kanban/board` 里有一条**显式关闭**的防御分支
//! （`board_outcome_for(..., switch_on: false, ...)` → `UnavailableReason::Disabled`）。
//! 大量测试注入 `Arc::new(|| false)` 来走那条路，验证「用户明确关掉时绝不连
//! socket」的契约。把闭包换成常量会删掉这条防线。
//!
//! 注意与 [`crate::side_gate`] 的差异：side 的开关仍要求 `build_kind == "dev"`，
//! 所以它必须保留注入来在 lib 测试里走「开」；看板不再有该要求，注入只服务于
//! 显式关闭态。

use std::sync::Arc;

/// 看板开关的名字。与 `kanban_rpc::SWITCH_KEY`、看板清单的 `switch_key` 同源，
/// 由 `kanban_is_no_longer_an_experimental_flag` 钉住（用于兼容旧清单）。
pub const KANBAN_FLAG: &str = "superpowers_kanban";

/// 每请求判定看板写操作是否可用。
///
/// 是闭包而不是 `bool`：即便默认恒开，测试仍要注入 `false` 来验证显式关闭态。
pub type KanbanGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 生产入口：恒为开。
///
/// 看板已是默认功能，不再受 `build_kind` 或 `flags.json` 门控。返回 `bool`
/// 而非常量值，是为了与 `KanbanGate` 的签名（`Arc<dyn Fn() -> bool>`）直接
/// 对齐，装配处无需为常量另写包装。
pub fn from_process_environment() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kanban_is_no_longer_an_experimental_flag() {
        assert!(
            yi_agent_flags::find(KANBAN_FLAG).is_none(),
            "kanban graduated to a default feature and must not be in the experimental registry"
        );
        assert_eq!(
            KANBAN_FLAG,
            crate::kanban_rpc::switch_key(),
            "the gate and `kanban_rpc` keep the same key name for legacy manifests"
        );
    }

    #[test]
    fn the_process_environment_entry_is_always_on() {
        assert!(
            from_process_environment(),
            "kanban is a default feature in all build kinds"
        );
    }
}
