//! 看板开关的判定。
//!
//! 形状与 [`crate::side_gate`] 一致：取值链复用 `yi-agent-flags`，但**不**在 RPC
//! 臂里直接读进程级状态。这里提供的是每次调用都重读的闭包，因为用户会在设置里
//! 拨开关——装配时算一次的快照会让「关掉」在已运行的宿主上无效。
//!
//! 为什么必须可注入：判定链（`yi_agent_flags::store`）要求 `build_kind == "dev"`。
//! app-server 的 lib 测试从不注入 build info，`build_kind()` 恒为 `"release"`，
//! 于是「开关为开」这条路径在测试里**永远走不到**——而它正是 `kanban/add`、
//! `kanban/mergeRequest`、`kanban/mergeCancel` 与 `kanban/board` 的主干。
//!
//! 测试可用 `YI_AGENT_HOME` 指向 tempdir 后写 `flags.json`，但那条路要求
//! `set_build_info("dev", ..)`，是**进程级**的，会让并行测试互相污染（同
//! `lead_gate` / `side_gate` 的理由）。故与它们一样走注入。

use std::sync::Arc;

/// 看板开关的名字。与 `kanban_rpc::SWITCH_KEY`、看板清单的 `switch_key` 同源，
/// 由 `the_flag_name_matches_kanban_manifest` 钉住。
pub const KANBAN_FLAG: &str = "superpowers_kanban";

/// 每请求判定看板写操作是否可用。
///
/// 是闭包而不是 `bool`：用户拨开关后不该要求重启 sidecar。
pub type KanbanGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 生产入口：每次调用都从真实环境重读。
///
/// 与 `kanban_rpc` 里原本内联的那段逐字同义：`flags.json` 读不出来（没有 HOME、
/// 实例根解析失败）时按**关**处理——看板的写操作会改卡的状态，拿不到开关值时
/// 失败关闭。
pub fn from_process_environment() -> bool {
    yi_agent_flags::store::flags_path()
        .map(|path| {
            yi_agent_flags::store::status_for_switch_at(
                &path,
                KANBAN_FLAG,
                yi_agent_flags::build_kind(),
                None,
            )
            .0
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_name_matches_kanban_manifest() {
        assert!(
            yi_agent_flags::find(KANBAN_FLAG).is_some(),
            "the gate and the registry must agree on the name"
        );
        assert_eq!(
            KANBAN_FLAG,
            crate::kanban_rpc::switch_key(),
            "the gate, the manifest and `kanban_rpc` must agree on the name"
        );
    }

    /// 没有 `flags.json` 时失败关闭。
    ///
    /// 不读真实 home：显式给一个不存在的路径，验证「读不出来 = 关」。
    #[test]
    fn a_missing_flags_file_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.json");
        assert!(
            !yi_agent_flags::store::status_for_switch_at(&path, KANBAN_FLAG, "dev", None).0,
            "a project without a flags file must be treated as off"
        );
    }

    /// 生产入口在 lib 测试里恒为关：这是**有意的**，也正是注入通道存在的理由。
    #[test]
    fn the_process_environment_entry_is_off_in_a_lib_test() {
        assert_ne!(yi_agent_flags::build_kind(), "dev");
        assert!(
            !from_process_environment(),
            "the process-level entry cannot be on outside a dev build; the harness must inject instead"
        );
    }
}
