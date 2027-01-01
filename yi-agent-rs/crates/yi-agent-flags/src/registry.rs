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

/// 长跑持久模式（`/persistent`）的总开关。dev-only，默认关闭。
pub const PERSISTENT_MODE_FLAG: &str = "persistent_mode";

/// app-server 意外关闭重启后自动续跑运行中会话的总开关。dev-only，默认关闭。
pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";

/// ChatGPT 订阅 OAuth 登录与推理的总开关。dev-only，默认关闭。
pub const CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str = "chatgpt_subscription_oauth";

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
        name: PERSISTENT_MODE_FLAG,
        summary: "长跑持久模式：允许在主会话中通过 /persistent 临时开启滚动时间预算与 sleep 工具",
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
    FlagDef {
        name: CHATGPT_SUBSCRIPTION_OAUTH_FLAG,
        summary: "ChatGPT 订阅 OAuth：通过 Sign in with ChatGPT 登录并使用个人订阅模型",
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

    /// 已毕业的开关不得重新登记：它们都已变成默认功能或迁入 `preferences.json`。
    /// 任何一条重新出现在注册表里，都会在「实验功能」页造出一个无效的死开关。
    #[test]
    fn graduated_flags_are_not_re_registered() {
        // (毕业的 flag 名, 为什么不能再登记)
        let graduated: [(&str, &str); 8] = [
            (
                "collapsible_turn_process",
                "graduated on 2026-12-30 to a default feature (always on in desktop main chat in release and dev)",
            ),
            (
                "session_messaging",
                "graduated on 2026-12-29 to a default feature (always on in release and dev)",
            ),
            (
                "live_preview",
                "graduated to preferences.json as live_stage_enabled (settings -> 特色功能)",
            ),
            (
                "inference_telemetry",
                "graduated to preferences.json (settings -> 特色功能)",
            ),
            (
                "side_conversation",
                "graduated on 2026-12-02 to a default feature (always on in release and dev)",
            ),
            (
                "dynamic_island",
                "graduated to preferences.json (settings -> 特色功能)",
            ),
            (
                "session_search",
                "always on (the frontend registers Cmd+F unconditionally)",
            ),
            (
                "superpowers_kanban",
                "graduated on 2026-11-30 to a default feature enabled per project",
            ),
        ];
        for (name, reason) in graduated {
            assert!(
                find(name).is_none(),
                "flag `{name}` must not be re-registered: it {reason}; \
                 re-registering it would show a dead toggle in 实验功能"
            );
        }
    }

    /// 每个当前开关都必须带着完整元数据出现在注册表里：名字对得上常量、
    /// 默认关、`summary` 与 `owner` 非空（设置页要展示它们）。
    #[test]
    fn registered_flags_carry_complete_metadata() {
        let expected = [
            ("lead_agent", LEAD_AGENT_FLAG),
            ("remote_ssh", REMOTE_SSH_FLAG),
            ("persistent_mode", PERSISTENT_MODE_FLAG),
            ("auto_resume_on_restart", AUTO_RESUME_ON_RESTART_FLAG),
            (
                "chatgpt_subscription_oauth",
                CHATGPT_SUBSCRIPTION_OAUTH_FLAG,
            ),
        ];
        for (name, constant) in expected {
            let def = find(name).unwrap_or_else(|| panic!("`{name}` must be registered"));
            assert_eq!(def.name, constant, "`{name}` must match its constant");
            assert!(!def.default, "`{name}` must default to off");
            assert!(
                !def.summary.trim().is_empty(),
                "`{name}` needs a summary for the settings page"
            );
            assert!(
                !def.owner.trim().is_empty(),
                "`{name}` needs an owner to ask when it expires"
            );
        }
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
    fn auto_resume_on_restart_flag_is_registered_and_default_off() {
        let def = find(AUTO_RESUME_ON_RESTART_FLAG)
            .expect("auto_resume_on_restart flag must be registered");
        assert!(!def.default, "auto_resume_on_restart must default to false");
        assert_eq!(def.owner, "yichen");
    }
}
