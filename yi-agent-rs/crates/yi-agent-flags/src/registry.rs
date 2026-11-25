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

/// 旁问（`/side`、`/btw`）的总开关。dev-only：stable 构建下恒关。
pub const SIDE_CONVERSATION_FLAG: &str = "side_conversation";

/// 灵动岛：macOS 屏幕上方常驻浮窗。dev-only：stable 构建下恒关。
pub const DYNAMIC_ISLAND_FLAG: &str = "dynamic_island";

/// 看板（superpowers-kanban）的总开关。dev-only：stable 构建下恒关。
///
/// 这个名字**同时是看板对宿主自述的 `switch_key`**（内建清单
/// `yi-agent-rs/kanban/supervisors/superpowers-kanban.json`）。两处同名是刻意
/// 设计：监督器只看这一个键决定要不要拉起看板进程，看板自己也只看这一个键决定
/// 要不要派活——若拆成两个键，就会出现「进程起着但不干活」这种无法用单一开关
/// 解释的状态。
pub const KANBAN_FLAG: &str = "superpowers_kanban";

pub const REGISTRY: &[FlagDef] = &[
    FlagDef {
        name: LEAD_AGENT_FLAG,
        summary: "组长：项目级常驻会话，负责分派与回收子任务",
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
        name: SIDE_CONVERSATION_FLAG,
        summary: "旁问：在主会话之外开一条只读临时分支（/side、/btw）",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
    FlagDef {
        name: DYNAMIC_ISLAND_FLAG,
        summary: "灵动岛：屏幕上方常驻浮窗，报告进行中与已完成的任务",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
    FlagDef {
        name: KANBAN_FLAG,
        summary: "看板：把 spec/plan 派发成并行任务并回收（实验）",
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
    fn the_side_conversation_flag_is_registered() {
        let def = find(SIDE_CONVERSATION_FLAG).expect("side_conversation must be registered");
        assert!(
            !def.default,
            "side conversations must default to off: it is an experimental feature"
        );
        assert!(!def.summary.is_empty(), "the settings page shows this line");
        assert!(!def.owner.is_empty());
        assert_eq!(
            SIDE_CONVERSATION_FLAG, "side_conversation",
            "the name is the flags.json key; renaming it after release orphans user settings"
        );
    }

    #[test]
    fn the_dynamic_island_flag_is_registered() {
        let def = find(DYNAMIC_ISLAND_FLAG).expect("dynamic_island must be in the registry");
        assert!(
            !def.default,
            "the dynamic island must default to off: it is dev-only"
        );
        assert!(!def.summary.is_empty(), "the settings page shows this line");
        assert!(!def.owner.is_empty());
        assert_eq!(
            DYNAMIC_ISLAND_FLAG, "dynamic_island",
            "the name is the flags.json key; renaming it after release orphans user settings"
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

    #[test]
    fn the_kanban_flag_is_registered() {
        // 这条测试原先断言 `find("superpowers_kanban").is_none()`，理由是
        // 「插件自己的开关由插件在清单里声明 `switch_key`，不进宿主注册表——
        // 否则主程序就得替每个插件预先登记一个名字，也和『加插件不用改主程序』
        // 直接冲突」。
        //
        // 那条理由**对第三方插件仍然成立**，但对看板不再成立：看板已内建为
        // 随二进发布的第一方组件，不再是「加插件」，主程序本来就认识它。
        // 而且它与清单 `switch_key` 同名（见 `KANBAN_FLAG` 的文档注释）正是
        // 刻意设计——监督器与派发逻辑必须读同一个键。
        //
        // 所以这是一次**规则收窄**，不是规则废除：第三方插件依旧不该在这里
        // 登记；只有内建第一方组件可以。看到这条注释时不要照旧断言把 flag 删掉。
        let def = find(KANBAN_FLAG).expect("the built-in kanban must be a host flag");
        assert!(
            !def.default,
            "the kanban must default to off: it is an experimental feature"
        );
        assert!(!def.summary.is_empty(), "the settings page shows this line");
        assert!(
            !def.owner.is_empty(),
            "an expired flag needs someone to ask"
        );
        assert_eq!(
            KANBAN_FLAG, "superpowers_kanban",
            "the name is both the flags.json key and the manifest switch_key; \
             changing one without the other silently disables the kanban"
        );
    }
}
