use super::*;

impl BoardService {
    /// 合并视图配置：并发字段来自注入的 home（`None` 时回退真实 `$HOME`）。
    ///
    /// 峰值**只认全局层**（限的是全机总流量，每项目各配一个峰值必然超发），
    /// 项目层只贡献节拍、归档宽限这些与配额无关的字段。
    pub(super) fn calendar(&self) -> yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        use yi_agent_kanban_core::calendar::ConcurrencyCalendar;
        match self.home.as_deref() {
            Some(home) => ConcurrencyCalendar::load_merged_in(&self.state_dir, home),
            None => ConcurrencyCalendar::load_merged(&self.state_dir),
        }
    }

    /// 本看板此刻处于 `Running` 的卡片数。
    ///
    /// 只给「没有宿主快照」的手工通路用（`board.next_launch`）。自动化调度用
    /// 宿主下发的**全机**运行数——本看板的数只是它的子集，拿它再减一次就是
    /// 双重扣减。
    ///
    /// 口径就是「卡在这一刻是不是 `Running`」，不看槽位绑定：`MergeQueued`
    /// 尚未开跑、`AwaitingMerge`/`NeedsYou`/终态都已停，都不算。
    pub fn board_running_count(&self) -> usize {
        self.locked_cards()
            .iter()
            .filter(|card| card.state == CardState::Running)
            .count()
    }

    /// 本拍还能起几个会话：全机峰值 − **整机**已用。
    ///
    /// # 为什么不能直接用 `sessions_running`
    ///
    /// 宿主下发的 `sessions.running` 是**它自己那个进程**看到的全机数字。两个
    /// 实例各自拿它去比同一个总上限，两边都会看到"还有余量"，合计就超了
    /// （G3 §6.3）。这台机器上同时可能跑着桌面壳、CLI、以及另一个实例的插件。
    ///
    /// 所以已用量取两处证据的**较大者**，不相加：
    ///
    /// 1. 整机活动表：每个活实例在 `<quota-domain>/activity/` 下持有 flock 并
    ///    写着自己的会话数。存活由锁判定（进程退出释放、`SIGSTOP` 不释放），
    ///    不按时间猜。
    /// 2. 宿主上报值：旧宿主、或活动目录写不进去时，这是唯一来源。
    ///
    /// 不是相加的理由：本进程的会话既在自己的活动行里、又在宿主上报值里，相加
    /// 会把它算两遍，于是"还有一个名额"变成"一个都没有"。
    ///
    /// 活动表读不出来（配额域不可解析、目录损坏）时**退回宿主上报值**，而不是
    /// 当成 0：当成 0 会让每个读失败的实例都以为整机空闲，那正是超发的形态。
    pub(super) fn launch_budget(&self, sessions_running: Option<u32>) -> usize {
        let limit = self.calendar().limit_at(chrono::Local::now()) as usize;
        let Some(used) = self.machine_usage(sessions_running) else {
            // 配额都不存在就不该自动起任务（G3 §6.2）。没有配置时 `limit`
            // 来自内置默认值，此时保持原有「按日历限额」行为，但活动表读不到
            // 就别再假装知道整机状态。
            return match sessions_running {
                Some(running) => limit.saturating_sub(running as usize),
                None => limit,
            };
        };
        limit.saturating_sub(used as usize)
    }

    /// 整机已用会话数：活动表与宿主上报取**较大者**，不相加。`None` 表示
    /// 两处都没有可信证据。
    fn machine_usage(&self, sessions_running: Option<u32>) -> Option<u32> {
        let observed = self
            .quota_domain()
            .and_then(|domain| crate::quota::observe_machine(&domain).ok());
        match (observed, sessions_running) {
            (Some(observed), reported) => {
                let total = observed.total();
                // 本进程的会话已在活动行里；上报值可能更新（例如刚起了一个
                // 还没来的及发布的会话），取较大者既不会双扣也不会漏。
                Some(total.max(reported.unwrap_or(0)))
            }
            (None, Some(reported)) => Some(reported),
            (None, None) => None,
        }
    }

    /// 本实例的配额域。`None` 表示无法定位共享域——调用方必须**阻止**新的
    /// 自动任务，而不是自造一个池（G3 §6.2）。
    pub fn quota_domain(&self) -> Option<crate::quota::QuotaDomain> {
        let home = match self.home.clone() {
            Some(home) => home,
            None => yi_agent_paths::os_home()?,
        };
        crate::quota::QuotaDomain::resolve(&home)
    }

    /// 把本实例此刻的会话数发布到整机活动表。
    ///
    /// 每拍调用一次。失败只打日志：活动登记是**观测**，它坏了应当让
    /// `launch_budget` 退回宿主上报值，而不是让整拍失败——整拍失败会让宿主
    /// 把已消费的回报当成没送到而重发。
    pub(super) fn publish_activity(&self, sessions: u32) {
        let Some(domain) = self.quota_domain() else {
            eprintln!(
                "yi-agent kanban: no shared quota domain (HOME unset); \
                 cross-instance activity cannot be published"
            );
            return;
        };
        let owner = format!("{}-{}", self.instance_owner_prefix(), std::process::id());
        // 活动登记是**叶子锁**：`publish` 会写磁盘，绝不能把它塞进 `inner`。
        let mut guard = self.lock_activity();
        let activity = guard.get_or_insert_with(|| crate::quota::LocalActivity::new(domain, owner));
        if let Err(error) = activity.publish(sessions) {
            eprintln!("yi-agent kanban: could not publish activity: {error}");
        }
    }

    /// 本实例在整机活动表里的唯一名字。
    ///
    /// 只取项目目录末段 + pid **不够**：同一个宿主进程可以托管多个项目的看板
    /// （`dispatch_with_service` 里的两个 `BoardService` 就是），它们的 pid 相同、
    /// 项目名可能相同，于是两行活动会落到同一个文件——一个覆盖另一个，整机
    /// 用量少算一半，两个实例于是各自再拿一份额度。
    ///
    /// 所以名字里带**状态目录的全路径摘要**：路径本身已经是每个看板唯一的。
    /// 尾部仍留 pid，让人一眼看出是哪个进程写的。
    fn instance_owner_prefix(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(self.state_dir.to_string_lossy().as_bytes());
        let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
        format!("kanban-{hex}")
    }
}
