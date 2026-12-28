//! flag 注册表：唯一真源。未在此登记的键一律不受理。

/// 一个功能开关的定义。
pub struct FlagDef {
    /// 唯一键，snake_case，发布后不改名（它就是 flags.json 里的键）。
    pub name: &'static str,
    /// 设置页上显示的一句话说明。
    pub summary: &'static str,
    /// 责任人。
    pub owner: &'static str,
    /// 过期日 `YYYY-MM-DD`，必填。到期后 `no_flag_is_past_its_expiry_date` 失败。
    pub expires_on: &'static str,
    /// 默认值。当前规则：必须全部为 `false`。
    pub default: bool,
}

/// 组长（lead agent）的总开关。名字一旦发布就是 `flags.json` 的键，不能改。
pub const LEAD_AGENT_FLAG: &str = "lead_agent";

/// 远程 SSH 执行的总开关。dev-only：stable 构建下恒关（spec §5.3.1）。
pub const REMOTE_SSH_FLAG: &str = "remote_ssh";

/// 普通会话跨项目异步互聊的总开关。dev-only，默认关闭。
pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";

/// 长跑持久模式（`/persistent`）的总开关。dev-only，默认关闭。
pub const PERSISTENT_MODE_FLAG: &str = "persistent_mode";

/// 对话流中将每轮 Agent 执行过程收进可折叠区域并展示耗时的实验开关。dev-only，默认关闭。
pub const COLLAPSIBLE_TURN_PROCESS_FLAG: &str = "collapsible_turn_process";

/// app-server 意外关闭重启后自动续跑运行中会话的总开关。dev-only，默认关闭。
pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";

pub const REGISTRY: &[FlagDef] = &[
    FlagDef {
        name: LEAD_AGENT_FLAG,
        summary: "组长（lead agent）：项目级常驻协调会话，可查看会话与看板、编排普通会话、双向异步沟通并记录决策",
        owner: "yichen",
        expires_on: "2027-01-31",
        default: false,
    },
    FlagDef {
        name: REMOTE_SSH_FLAG,
        summary: "远程执行：经 ssh 在远端项目里跑常驻 app-server，手机可见",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
    FlagDef {
        name: SESSION_MESSAGING_FLAG,
        summary: "会话互聊：允许不同项目的普通会话互相发现并异步发送消息",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
    FlagDef {
        name: PERSISTENT_MODE_FLAG,
        summary: "长跑持久模式：允许在主会话中通过 /persistent 临时开启滚动时间预算与 sleep 工具",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
    FlagDef {
        name: COLLAPSIBLE_TURN_PROCESS_FLAG,
        summary: "折叠执行过程：执行中展开完整过程，完成后自动折叠并展示本轮开发耗时，仅保留用户输入与最终报告",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
    FlagDef {
        name: AUTO_RESUME_ON_RESTART_FLAG,
        summary: "重启自动续跑：app-server 意外关闭并重启时，自动恢复并续跑关闭前仍在运行的普通、组长与看板会话（不含等待审批中的会话）",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
];

/// 按名字查注册表。
pub fn find(name: &str) -> Option<&'static FlagDef> {
    REGISTRY.iter().find(|def| def.name == name)
}

/// 测试用的注册项。`cfg(test)` 之外的代码看不到它，也进不了 `REGISTRY`。
#[cfg(test)]
pub(crate) mod registry_test_support {
    /// 测试里唯一被承认的 flag 名。
    pub(crate) const KNOWN: &str = "known";
}
/// 测试里承认的名字。生产代码永远返回 `false`（`cfg(test)` 之外不存在）。
#[cfg(test)]
pub(crate) fn is_test_known(name: &str) -> bool {
    name == registry_test_support::KNOWN
}

#[cfg(not(test))]
pub(crate) fn is_test_known(_name: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lead_agent_flag_is_registered() {
        let def = find("lead_agent").expect("lead_agent must be in the registry");
        assert!(!def.default, "the lead agent must default to off");
        assert!(
            !def.summary.is_empty(),
            "a summary is what the settings page shows"
        );
        assert!(
            !def.owner.is_empty(),
            "an expired flag needs someone to ask"
        );
    }

    #[test]
    fn live_preview_is_not_a_flag() {
        assert!(
            find("live_preview").is_none(),
            "live_preview has graduated to preferences.json as live_stage_enabled (settings -> 特色功能); \
             re-registering it as a flag would show a dead toggle in 实验功能"
        );
    }

    #[test]
    fn the_remote_ssh_flag_is_registered() {
        let def = find(crate::registry::REMOTE_SSH_FLAG).expect("remote_ssh must be registered");
        assert!(
            !def.default,
            "remote ssh must default to off: it is dev-only"
        );
        assert!(!def.summary.is_empty());
        assert!(!def.owner.is_empty());
    }

    #[test]
    fn the_persistent_mode_flag_is_registered() {
        let def = find("persistent_mode").expect("persistent_mode must be in the registry");
        assert!(!def.default, "persistent_mode must default to off");
        assert_eq!(def.name, PERSISTENT_MODE_FLAG);
        assert!(!def.summary.trim().is_empty());
    }

    #[test]
    fn the_session_messaging_flag_is_registered() {
        let def = find("session_messaging").expect("session_messaging must be in the registry");
        assert!(!def.default, "session_messaging must default to off");
        assert!(!def.summary.is_empty());
        assert!(!def.owner.is_empty());
    }

    #[test]
    fn inference_telemetry_is_not_a_flag() {
        assert!(
            find("inference_telemetry").is_none(),
            "inference_telemetry has graduated to preferences.json (settings -> 特色功能); \
             re-registering it as a flag would show a dead toggle in 实验功能"
        );
    }

    /// `side_conversation` 已于 2026-12-02 从实验功能毕业为默认功能：
    /// 正式版与开发版同等默认常开，不再受 `flags.json` 与 `build_kind == "dev"`
    /// 门控。若有人重新登记，会在「实验功能」页里造出一个无效的死开关。
    #[test]
    fn side_conversation_is_not_a_flag() {
        assert!(
            find("side_conversation").is_none(),
            "side_conversation graduated to a default feature; do not re-register it"
        );
    }

    #[test]
    fn dynamic_island_is_not_a_flag() {
        assert!(
            find("dynamic_island").is_none(),
            "dynamic_island has graduated to preferences.json (settings -> 特色功能); \
             re-registering it as a flag would show a dead toggle in 实验功能"
        );
    }

    #[test]
    fn every_flag_defaults_to_off() {
        for def in REGISTRY {
            assert!(
                !def.default,
                "flag `{}` must default to off: a true default means merging changes \
                 user-visible behavior",
                def.name
            );
        }
    }

    #[test]
    fn no_flag_is_past_its_expiry_date() {
        let today = crate::today();
        for def in REGISTRY {
            assert!(
                def.expires_on > today.as_str(),
                "flag `{}` expired on {} (today is {}) — delete it, or extend the \
                 date if the work is genuinely unfinished",
                def.name,
                def.expires_on,
                today
            );
        }
    }

    #[test]
    fn names_are_unique_and_snake_case() {
        let mut seen = std::collections::HashSet::new();
        for def in REGISTRY {
            assert!(seen.insert(def.name), "duplicate flag name: {}", def.name);
            assert!(
                def.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "flag `{}` must be snake_case (it becomes a JSON key)",
                def.name
            );
        }
    }

    #[test]
    fn expiry_dates_are_iso_formatted() {
        for def in REGISTRY {
            let bytes = def.expires_on.as_bytes();
            assert_eq!(
                bytes.len(),
                10,
                "flag `{}`: expiry must be YYYY-MM-DD",
                def.name
            );
            assert_eq!(
                bytes[4], b'-',
                "flag `{}`: expiry must be YYYY-MM-DD",
                def.name
            );
            assert_eq!(
                bytes[7], b'-',
                "flag `{}`: expiry must be YYYY-MM-DD",
                def.name
            );
        }
    }

    #[test]
    fn session_search_is_not_a_flag() {
        // 会话内搜索已转为常开功能，前端无条件注册 Cmd+F。这里守住"别再给它
        // 加闸门"：若有人重新登记，前端不会读它，注册表反而会误导用户在实验
        // 页拨一个无效开关。
        assert!(
            find("session_search").is_none(),
            "session search is always on; do not register it as a flag"
        );
    }

    /// `superpowers_kanban` 已于 2026-11-30 从实验功能毕业为默认功能：
    /// 正式版与开发版同等可用，按项目显式「添加看板」启用，不再受
    /// `flags.json` 与 `build_kind == "dev"` 门控。若有人重新登记，会在
    /// 「实验功能」页里造出一个无效的死开关。
    #[test]
    fn superpowers_kanban_is_not_a_flag() {
        assert!(
            find("superpowers_kanban").is_none(),
            "superpowers_kanban graduated to a default feature; do not re-register it"
        );
    }

    #[test]
    fn the_collapsible_turn_process_flag_is_registered() {
        let def = find(COLLAPSIBLE_TURN_PROCESS_FLAG)
            .expect("collapsible_turn_process must be in the registry");
        assert!(
            !def.default,
            "collapsible_turn_process must default to off (experimental only)"
        );
        assert!(!def.summary.is_empty());
        assert!(!def.owner.is_empty());
    }

    #[test]
    fn auto_resume_on_restart_flag_is_registered_and_default_off() {
        let def = find(AUTO_RESUME_ON_RESTART_FLAG)
            .expect("auto_resume_on_restart flag must be registered");
        assert!(!def.default, "auto_resume_on_restart must default to false");
        assert_eq!(def.owner, "yichen");
    }
}
