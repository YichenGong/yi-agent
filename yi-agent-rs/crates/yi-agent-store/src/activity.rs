//! 整机共享配额域（G3 §6.2 / §6.3）。
//!
//! # 这个模块只管什么
//!
//! 配额域 = `$HOME/.yi-agent/superpowers-kanban/`：
//!
//! - 租约 = 域内 `leases/slot-N.lock`（flock 槽位，已有实现）；
//! - 活动 = 域内 `activity/<owner>.activity`（本模块新增，见下）。
//!
//! `quota.json` 配置子系统已随旧插件平台移除：本模块不再读写任何配额配置，
//! 只负责「谁还活着、此刻有多少会话在跑」的整机观测。
//!
//! # 为什么活动要用「活锁 + 计数文件」而不是各实例自报
//!
//! `sessions.running` 是宿主**本进程**的数字。两个实例各自拿它去比总上限，
//! 两边都会看到"还有余量"，合计就超了（G3 §6.3）。要判断"别的实例此刻有多
//! 少会话在跑"，必须有一个跨进程、且能分辨「活着」与「留下了垃圾」的记录。
//!
//! `flock` 正好具备这个性质：进程退出（含 `SIGKILL`）内核释放，`SIGSTOP` 不
//! 释放。所以每个实例把自己的计数写进 `activity/<owner>.activity` 并**一直
//! 持有该文件的 flock**；别人扫这个目录时，能拿到锁的说明那人已经没了，跳过；
//! 拿不到的才计入合计。
//!
//! 计数写在文件里而不是靠文件是否存在：一个实例可能开着 0 个会话（它只是活着），
//! 这时它仍应参与「我活着」的判断，但贡献 0。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 配额域的目录名。租约与活动都必须在它下面。
const DOMAIN: &str = "superpowers-kanban";

/// 一次共享配额域定位的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaDomain {
    /// `$HOME/.yi-agent/superpowers-kanban`。
    pub root: PathBuf,
}

impl QuotaDomain {
    /// 按 `home` 定位配额域（`$HOME/.yi-agent/superpowers-kanban`）。
    pub fn resolve(home: &Path) -> Option<QuotaDomain> {
        Some(Self::from_instance_home(&home.join(".yi-agent")))
    }

    /// 按宿主实例目录（`YI_AGENT_HOME` 或 `$HOME/.yi-agent`）定位配额域。
    ///
    /// 宿主进程（`app-server` / `single_project`）已持有 `resident_dir`，直接用本入口
    /// 可与测试隔离目录对齐，同时在默认生产环境下与 `resolve(&os_home)` 指向同一目录。
    pub fn from_instance_home(instance_home: &Path) -> QuotaDomain {
        QuotaDomain {
            root: instance_home.join(DOMAIN),
        }
    }

    pub fn leases_dir(&self) -> PathBuf {
        self.root.join("leases")
    }

    pub fn activity_dir(&self) -> PathBuf {
        self.root.join("activity")
    }
}

/// 本实例在整机活动表里的那一行，**持锁期间有效**。
///
/// `Drop` 关闭描述符即释放 `flock`，别的实例下一轮就看不到这一行。
pub struct ActivityClaim {
    lock: yi_agent_paths::flock::FileLock,
}

impl ActivityClaim {
    pub fn path(&self) -> &Path {
        self.lock.path()
    }
}

/// 本实例的活动登记。持有它 = 声明"我还活着，我有 `sessions` 个会话在跑"。
pub struct LocalActivity {
    domain: QuotaDomain,
    owner: String,
    claim: Option<ActivityClaim>,
    sessions: u32,
}

impl LocalActivity {
    pub fn new(domain: QuotaDomain, owner: impl Into<String>) -> LocalActivity {
        LocalActivity {
            domain,
            owner: owner.into(),
            claim: None,
            sessions: 0,
        }
    }

    /// 更新本实例的会话数并确保登记文件存在且被本进程持锁。
    ///
    /// 每次调用都重写计数（同一把锁、同一个文件），所以文件内容总是最新值；
    /// 锁只在第一次建立，之后一直持有——中途释放再拿会让别人短暂看到"这个
    /// 实例没了"，从而多发名额。
    pub fn publish(&mut self, sessions: u32) -> Result<(), String> {
        self.sessions = sessions;
        if self.claim.is_none() {
            let dir = self.domain.activity_dir();
            let path = dir.join(format!("{}.activity", sanitize(&self.owner)));
            // `try_lock` 会自建父目录，并对真实 I/O 错误与「被占用」分别返回
            // `Err` / `Contended`，两者都不能当成"拿到了"。
            match yi_agent_paths::flock::try_lock(&path) {
                Ok(yi_agent_paths::flock::TryLockOutcome::Acquired(lock)) => {
                    self.claim = Some(ActivityClaim { lock });
                }
                Ok(yi_agent_paths::flock::TryLockOutcome::Contended) => {
                    // 同名登记被别人占着：说明同名 owner 还活着。这不是常见路径
                    // （owner 里带 pid），报出来比静默覆盖安全。
                    return Err(format!(
                        "activity file {} is held by another live instance; \
                         two instances must not share one owner name",
                        path.display()
                    ));
                }
                Err(error) => {
                    return Err(format!(
                        "could not lock activity file {}: {error}",
                        path.display()
                    ));
                }
            }
        }
        let claim = self.claim.as_ref().expect("just established");
        // 计数写在锁内：读到旧值的唯一可能是"上一个持有者已死"，那种情况下
        // 我们的锁已经拿到了，因此这里的写入必然是最新的。
        std::fs::write(claim.path(), self.sessions.to_string())
            .map_err(|error| format!("could not write {}: {error}", claim.path().display()))
    }

    /// 本实例最后一次发布的会话数。
    pub fn sessions(&self) -> u32 {
        self.sessions
    }

    /// 显式放弃登记（正常关停时调用）。`Drop` 也会做同样的事，这里只是想
    /// 让"关闭实例"在日志里可见。
    pub fn release(&mut self) {
        self.claim = None;
    }
}

/// 整机观测到的一次活动快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MachineActivity {
    /// 每个活实例报告的会话数，按 owner 去重（同一 owner 取最大值，不累加）。
    pub per_owner: BTreeMap<String, u32>,
    /// 本次扫描时**无法确认存活**的登记数（死实例留下的文件）。只为诊断；
    /// 回收靠的是"拿得到锁"，不是这个数字。
    pub dead_claims: usize,
}

impl MachineActivity {
    pub fn total(&self) -> u32 {
        self.per_owner.values().copied().sum()
    }

    pub fn is_empty(&self) -> bool {
        self.per_owner.is_empty()
    }
}

/// 扫一遍整机活动表，只计**活着的**实例。
///
/// 判据只有一条：能不能在它的登记文件上拿到 `flock`。拿得到 = 那人没了
/// （内核已释放），跳过；拿不到 = 活着，计入它写下的计数。
///
/// **不按 mtime / TTL 判断**：一个实例可能在等用户审批、被 `SIGSTOP` 暂停，
/// 这些都让它"很久没动"，但它确实还开着会话。按时间回收会把它的额度再发
/// 一次，于是整机超发。
pub fn observe_machine(domain: &QuotaDomain) -> Result<MachineActivity, String> {
    let dir = domain.activity_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MachineActivity::default());
        }
        Err(error) => return Err(format!("could not read {}: {error}", dir.display())),
    };

    let mut activity = MachineActivity::default();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("activity") {
            continue;
        }
        let Some(owner) = path
            .file_stem()
            .and_then(|name| name.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        // 探活规则只有一条：拿得到锁 = 持有者已死；拿不到 = 活着。
        // `Err`（含文件刚被删的 NotFound）不能证明已死，保守按活着计入：
        // 多算一个人只是少发名额，少算一个人会让整机超发。
        if let Ok(false) = yi_agent_paths::flock::probe_contended(&path) {
            activity.dead_claims += 1;
            continue;
        }
        let count = read_count(&path);
        activity
            .per_owner
            .entry(owner)
            .and_modify(|existing| *existing = (*existing).max(count))
            .or_insert(count);
    }
    Ok(activity)
}

/// 读登记文件里的计数。读不到或解析不了按 0 计：**不**按 1 计，因为把
/// 一个坏的登记当成"有一人在跑"会让名额永久少一个；而 0 最坏只是少算它
/// 自己，它自己的会话数始终由 `own` 兜底。
fn read_count(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// 文件名投影：可读前缀 + 摘要。
///
/// 只保留可读前缀会让 `a-b` 与 `a_b`、`p/a` 与 `p_a` 撞到同一个文件——两个
/// 不同实例共用一个活动登记，其中一个的计数会覆盖另一个。尾部摘要保证唯一。
fn sanitize(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(key.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let mut readable: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect();
    if readable.is_empty() {
        readable.push_str("instance");
    }
    format!("{readable}-{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 等整机活动表收敛到 `expected` 总数。
    ///
    /// 为什么不是一拍断言：`flock` 的释放与「探测」之间没有同步保证。进程退出
    /// 后内核异步释放锁；`fork` 与 `exec` 之间的子进程还与本进程共享同一个打开
    /// 文件描述（`cargo test` 并行跑时，别的用例正在 `spawn git`，正好落在这个
    /// 窗口里）。两者都让「刚刚关闭的实例」短暂地仍被判为活着。
    ///
    /// 这是 flock 的固有性质，不是泄漏：生产的调用方（每拍一次的观测）同样只
    /// 依赖最终一致。所以测试断言**有界收敛**，否则会随机红——那是把测试的
    /// 疏忽当成实现的缺陷。
    fn wait_until_total(domain: &QuotaDomain, expected: u32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let total = observe_machine(domain).unwrap().total();
            if total == expected {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "machine activity never converged to {expected} sessions; last saw {total}"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn domain() -> (tempfile::TempDir, QuotaDomain) {
        let dir = tempfile::tempdir().unwrap();
        let domain = QuotaDomain::resolve(dir.path()).expect("a home always resolves");
        (dir, domain)
    }

    #[test]
    fn from_instance_home_matches_resolve_for_default_layout() {
        let dir = tempfile::tempdir().unwrap();
        let via_home = QuotaDomain::resolve(dir.path()).unwrap();
        let via_instance = QuotaDomain::from_instance_home(&dir.path().join(".yi-agent"));
        assert_eq!(via_home, via_instance);
    }

    #[test]
    fn a_live_instance_contributes_its_session_count() {
        let (_dir, domain) = domain();
        let mut activity = LocalActivity::new(domain.clone(), "instance-a");
        activity.publish(3).unwrap();

        let observed = observe_machine(&domain).unwrap();
        assert_eq!(observed.total(), 3);
        assert_eq!(observed.dead_claims, 0);
    }

    #[test]
    fn a_zero_session_instance_is_alive_but_contributes_nothing() {
        let (_dir, domain) = domain();
        let mut activity = LocalActivity::new(domain.clone(), "instance-a");
        activity.publish(0).unwrap();

        let observed = observe_machine(&domain).unwrap();
        assert_eq!(observed.total(), 0);
        assert_eq!(observed.dead_claims, 0, "it is alive, not a dead claim");
    }

    #[test]
    fn a_dropped_instance_stops_counting() {
        // 实例关闭不能留下虚假活动。`Drop` 释放 flock 后，别人扫目录应当
        // 立刻把它算成死登记，而不是继续按它写的数字扣额度。
        let (_dir, domain) = domain();
        {
            let mut activity = LocalActivity::new(domain.clone(), "instance-a");
            activity.publish(5).unwrap();
            wait_until_total(&domain, 5);
        }
        wait_until_total(&domain, 0);
        assert_eq!(
            observe_machine(&domain).unwrap().dead_claims,
            1,
            "the closed instance must be reported as a dead claim, not silently ignored"
        );
    }

    #[test]
    fn two_owner_names_that_differ_only_in_separators_do_not_share_a_file() {
        let (_dir, domain) = domain();
        let mut a = LocalActivity::new(domain.clone(), "a-b");
        let mut b = LocalActivity::new(domain.clone(), "a_b");
        a.publish(2).unwrap();
        b.publish(3).unwrap();
        let observed = observe_machine(&domain).unwrap();
        assert_eq!(
            observed.total(),
            5,
            "distinct instances must not overwrite each other's count"
        );
    }

    #[test]
    fn a_second_instance_with_the_same_owner_is_refused() {
        // 同名 owner 会被同一把锁挡住。静默共用一份登记会让两个实例的计数
        // 互相覆盖，最终少算。
        let (_dir, domain) = domain();
        let mut a = LocalActivity::new(domain.clone(), "shared-name");
        a.publish(1).unwrap();
        let mut b = LocalActivity::new(domain.clone(), "shared-name");
        assert!(b.publish(2).is_err());
    }
}
