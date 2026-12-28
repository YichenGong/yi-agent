//! 纯策略状态机：零 I/O，全部可单测。
use std::time::Duration;

/// 默认宽限：条件消失后再扛 15 分钟。
pub const DEFAULT_GRACE: Duration = Duration::from_secs(15 * 60);
/// 默认看门狗余量：见 `Policy::decide` 的看门狗分支。
pub const DEFAULT_WATCHDOG_SLACK: Duration = Duration::from_secs(5 * 60);

/// 历史别名，保留是为了让既有的 `GRACE + WATCHDOG_SLACK` 计算（测试内两处）
/// 与语义引用不必改动。值必须与 `DEFAULT_*` 完全一致，有测试钉住。
pub const GRACE: Duration = DEFAULT_GRACE;
pub const WATCHDOG_SLACK: Duration = DEFAULT_WATCHDOG_SLACK;

/// 一拍的时间读数：两条时钟同时给出。
///
/// **为什么必须两条。** 宽限窗口要用「睡眠期间照常前进」的单调钟；而看门狗要
/// 检测的正是「这条单调钟不前进」。若看门狗的时长也用它来度量，单调钟冻结时
/// 差值恒为 0，判据永远不成立——兜底在最该生效的场景下失效。所以：
/// 时长由墙钟度量，增长由单调钟判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// 睡眠感知单调读数。宽限窗口用它。
    pub mono: Duration,
    /// 墙钟读数（自 `UNIX_EPOCH`）。只用于看门狗度量「扛了多久」。
    pub wall: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub on_ac: bool,
    pub online: bool,
    pub busy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Hold,
    Idle,
}

impl Snapshot {
    fn keeps_awake(&self) -> bool {
        self.online && (self.on_ac || self.busy)
    }
}

#[derive(Debug)]
pub struct Policy {
    /// 条件消失后还能扛多久。由调用方按设置下发。
    grace: Duration,
    /// 看门狗的额外余量。跟随 `grace` 缩放，推导在 `power_guard::slack_for`。
    watchdog_slack: Duration,
    last_ok: Option<Duration>,
    hold_since: Option<Sample>,
    disabled: bool,
}

impl Default for Policy {
    /// **必须手写。** 派生 `Default` 会把两个 `Duration` 字段置 0，
    /// 于是 `Policy::default()` 变成「立刻放弃保活」——而且不报错。
    fn default() -> Self {
        Self::new()
    }
}

impl Policy {
    /// 默认窗口。既有测试全部走这条路，源码零改动。
    pub fn new() -> Self {
        Self::with_windows(DEFAULT_GRACE, DEFAULT_WATCHDOG_SLACK)
    }

    pub fn with_windows(grace: Duration, watchdog_slack: Duration) -> Self {
        Self {
            grace,
            watchdog_slack,
            last_ok: None,
            hold_since: None,
            disabled: false,
        }
    }

    /// 运行时换窗口。**下一拍 `decide` 就按新值算**，不缓存、
    /// 不做「值变了才生效」的判断——`decide` 每拍现读字段。
    pub fn set_windows(&mut self, grace: Duration, watchdog_slack: Duration) {
        self.grace = grace;
        self.watchdog_slack = watchdog_slack;
    }

    pub fn on_disabled(&mut self) -> Decision {
        self.disabled = true;
        self.last_ok = None;
        self.hold_since = None;
        Decision::Idle
    }

    pub fn re_enable(&mut self) {
        self.disabled = false;
    }

    pub fn decide(&mut self, snapshot: &Snapshot, now: Sample) -> Decision {
        if self.disabled {
            return Decision::Idle;
        }

        // 看门狗：扛了多久由**墙钟**度量（单调钟冻结时它照样前进），
        // 「有没有前进」由**单调钟**判定。
        if let Some(since) = self.hold_since {
            let held_for = now.wall.saturating_sub(since.wall);
            let mono_grew = now.mono > since.mono;
            if !mono_grew && held_for > self.grace + self.watchdog_slack {
                self.last_ok = None;
                self.hold_since = None;
                return Decision::Idle;
            }
        }

        if snapshot.keeps_awake() {
            self.last_ok = Some(now.mono);
        }

        let hold = self
            .last_ok
            .is_some_and(|last| now.mono.saturating_sub(last) < self.grace);
        let decision = if hold { Decision::Hold } else { Decision::Idle };

        match (decision, self.hold_since) {
            (Decision::Hold, None) => self.hold_since = Some(now),
            // `last_ok` 也要清：否则「已释放 → 用户调长窗口」会让 hold 复活。
            // 重新有活时 `keeps_awake` 那行会立刻重新写入，故清空不影响正常路径。
            (Decision::Idle, _) => {
                self.hold_since = None;
                self.last_ok = None;
            }
            (Decision::Hold, Some(_)) => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Sample {
        Sample {
            mono: Duration::from_secs(secs),
            wall: Duration::from_secs(secs),
        }
    }

    /// 单调钟冻结、墙钟照走。
    fn frozen_mono(mono: u64, wall: u64) -> Sample {
        Sample {
            mono: Duration::from_secs(mono),
            wall: Duration::from_secs(wall),
        }
    }

    fn ac_online(busy: bool) -> Snapshot {
        Snapshot {
            on_ac: true,
            online: true,
            busy,
        }
    }

    /// 电池 + 有网：`keeps_awake == busy`。测「条件消失」只能用这个——
    /// `ac_online` 的 `on_ac` 恒为真，`busy` 参不参与判定，永远 Hold。
    fn battery(busy: bool) -> Snapshot {
        Snapshot {
            on_ac: false,
            online: true,
            busy,
        }
    }

    fn offline() -> Snapshot {
        Snapshot {
            on_ac: true,
            online: false,
            busy: false,
        }
    }

    #[test]
    fn ac_plus_online_holds_regardless_of_busy() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&ac_online(false), at(10)), Decision::Hold);
        assert_eq!(p.decide(&ac_online(true), at(20)), Decision::Hold);
    }

    #[test]
    fn a_fresh_policy_with_a_failing_snapshot_never_holds() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&offline(), at(10)), Decision::Idle);
        assert_eq!(p.decide(&offline(), at(20)), Decision::Idle);
    }

    #[test]
    fn the_first_tick_never_holds_even_with_zero_elapsed() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&battery(false), at(0)), Decision::Idle);
    }

    /// 资格判定：只有「有网 且（接电 或 有活）」才保活；首拍建立 `last_ok`。
    #[test]
    fn eligibility_table_decides_the_first_tick() {
        // (case, on_ac, online, busy, expected)
        let cases: [(&str, bool, bool, bool, Decision); 8] = [
            ("online + ac holds", true, true, false, Decision::Hold),
            ("online + ac + busy holds", true, true, true, Decision::Hold),
            (
                "online + busy on battery holds",
                false,
                true,
                true,
                Decision::Hold,
            ),
            (
                "offline + ac never holds",
                true,
                false,
                false,
                Decision::Idle,
            ),
            (
                "online + idle on battery never holds",
                false,
                true,
                false,
                Decision::Idle,
            ),
            (
                "offline + busy never holds",
                false,
                false,
                true,
                Decision::Idle,
            ),
            (
                "offline + ac + busy never holds",
                true,
                false,
                true,
                Decision::Idle,
            ),
            (
                "online + idle on ac holds",
                true,
                true,
                false,
                Decision::Hold,
            ),
        ];
        for (case, on_ac, online, busy, expected) in cases {
            let mut p = Policy::new();
            let snapshot = Snapshot {
                on_ac,
                online,
                busy,
            };
            assert_eq!(p.decide(&snapshot, at(0)), expected, "case: {case}");
        }
    }

    /// 条件消失后的宽限边界：严格小于宽限仍持有，恰好等于宽限即释放
    /// （判据是 `now - last_ok < grace`）。首拍必须有活，`last_ok` 才会被写入。
    #[test]
    fn grace_boundary_is_table_driven() {
        // (case, grace secs, slack secs, busy-while-holding ticks, expected ticks)
        type GraceCase<'a> = (&'a str, u64, u64, &'a [u64], &'a [(u64, Decision)]);
        let cases: [GraceCase; 6] = [
            (
                "network loss keeps holding for just under fifteen minutes",
                900,
                900,
                &[10],
                &[(10 + 899, Decision::Hold)],
            ),
            (
                "releases at exactly fifteen minutes",
                900,
                900,
                &[10],
                &[(10 + 900, Decision::Idle)],
            ),
            (
                "battery work finishing releases at the 15-minute boundary",
                900,
                900,
                &[0],
                &[(899, Decision::Hold), (900, Decision::Idle)],
            ),
            (
                "custom 300-second grace releases at its own boundary",
                300,
                300,
                &[0],
                &[(299, Decision::Hold), (300, Decision::Idle)],
            ),
            (
                "documented lower limit (1 minute) releases at 60 seconds",
                60,
                300,
                &[0],
                &[(59, Decision::Hold), (60, Decision::Idle)],
            ),
            (
                "documented upper limit (120 minutes) releases at 7200 seconds",
                7200,
                2400,
                &[0],
                &[(7199, Decision::Hold), (7200, Decision::Idle)],
            ),
        ];
        for (case, grace, slack, holding_ticks, checks) in cases {
            let mut p =
                Policy::with_windows(Duration::from_secs(grace), Duration::from_secs(slack));
            for &t in holding_ticks {
                assert_eq!(
                    p.decide(&battery(true), at(t)),
                    Decision::Hold,
                    "case: {case}: busy tick at t={t} must hold"
                );
            }
            for &(t, expected) in checks {
                assert_eq!(
                    p.decide(&battery(false), at(t)),
                    expected,
                    "case: {case}: tick at t={t}"
                );
            }
        }
    }

    /// 「调短窗口立即生效」「条件仍在时缩窄窗口不得释放」「调长窗口不复活已释放的
    /// hold」「调长后按新宽限继续持有」。窗口参数不缓存，下一拍 `decide` 就现读。
    #[test]
    fn runtime_window_changes_are_table_driven() {
        // (case, initial (grace, slack), steps)
        // 每步 `(set_windows, t, busy, expected)`；`set_windows = Some(..)` 表示在
        // 这一拍之前下发新窗口。
        type Step = (Option<(u64, u64)>, u64, bool, Decision);
        let cases: [(&str, (u64, u64), &[Step]); 4] = [
            (
                "shrinking the grace releases an in-flight hold immediately",
                (3600, 1200),
                &[
                    (None, 0, true, Decision::Hold),
                    (None, 1200, false, Decision::Hold),
                    (Some((300, 300)), 1201, false, Decision::Idle),
                ],
            ),
            (
                "shrinking the grace keeps holding while work is running",
                (3600, 1200),
                &[
                    (None, 0, true, Decision::Hold),
                    (None, 1200, true, Decision::Hold),
                    (Some((300, 300)), 1201, true, Decision::Hold),
                ],
            ),
            (
                "lengthening the window does not revive a released hold",
                (300, 300),
                &[
                    (None, 0, true, Decision::Hold),
                    (None, 400, false, Decision::Idle),
                    (Some((3600, 1200)), 401, false, Decision::Idle),
                ],
            ),
            (
                "a lengthened window extends an in-flight hold",
                (300, 300),
                &[
                    (None, 0, true, Decision::Hold),
                    (None, 400, false, Decision::Idle),
                    (Some((3600, 1200)), 410, true, Decision::Hold),
                    (None, 1610, false, Decision::Hold),
                ],
            ),
        ];
        for (case, (grace, slack), steps) in cases {
            let mut p =
                Policy::with_windows(Duration::from_secs(grace), Duration::from_secs(slack));
            for &(set, t, busy, expected) in steps {
                if let Some((g, s)) = set {
                    p.set_windows(Duration::from_secs(g), Duration::from_secs(s));
                }
                assert_eq!(
                    p.decide(&battery(busy), at(t)),
                    expected,
                    "case: {case}: tick at t={t}"
                );
            }
        }
    }

    #[test]
    fn releasing_then_re_holding_after_the_grace_expires() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&ac_online(true), at(0)), Decision::Hold);
        assert_eq!(p.decide(&offline(), at(900)), Decision::Idle);
        assert_eq!(p.decide(&ac_online(true), at(901)), Decision::Hold);
    }

    #[test]
    fn a_three_minute_network_blip_never_releases() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&ac_online(true), at(0)), Decision::Hold);
        for t in (10..=180).step_by(10) {
            assert_eq!(p.decide(&offline(), at(t)), Decision::Hold, "t={t}");
        }
        assert_eq!(p.decide(&ac_online(true), at(190)), Decision::Hold);
    }

    #[test]
    fn waking_after_eight_hours_with_a_failing_snapshot_releases_immediately() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&ac_online(true), at(0)), Decision::Hold);
        assert_eq!(p.decide(&offline(), at(8 * 3600 + 900)), Decision::Idle);
    }

    #[test]
    fn waking_after_eight_hours_with_a_passing_snapshot_keeps_holding() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&ac_online(true), at(0)), Decision::Hold);
        assert_eq!(p.decide(&ac_online(true), at(8 * 3600)), Decision::Hold);
    }

    #[test]
    fn a_late_tick_does_not_release_early() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&ac_online(true), at(0)), Decision::Hold);
        assert_eq!(p.decide(&offline(), at(300)), Decision::Hold);
    }

    #[test]
    fn disabling_releases_immediately_and_stays_idle() {
        let mut p = Policy::new();
        assert_eq!(p.decide(&ac_online(true), at(0)), Decision::Hold);
        assert_eq!(p.on_disabled(), Decision::Idle);
        assert_eq!(p.decide(&ac_online(true), at(10)), Decision::Idle);
    }

    /// 单调钟**完全冻结**（读数恒为 100）时，墙钟照样前进。
    /// 看门狗的时长必须由墙钟度量，否则 `now - hold_since` 恒为 0，永不释放。
    #[test]
    fn the_watchdog_releases_when_the_monotonic_clock_is_frozen() {
        let mut p = Policy::new();
        assert_eq!(
            p.decide(&ac_online(true), frozen_mono(100, 1_000)),
            Decision::Hold
        );
        let deadline = GRACE + WATCHDOG_SLACK;
        // 墙钟恰好走到边界：还没超过，不释放。
        assert_eq!(
            p.decide(
                &ac_online(true),
                frozen_mono(100, 1_000 + deadline.as_secs())
            ),
            Decision::Hold
        );
        // 越过边界：强制释放。
        assert_eq!(
            p.decide(
                &ac_online(true),
                frozen_mono(100, 1_000 + deadline.as_secs() + 1)
            ),
            Decision::Idle
        );
    }

    /// 单调钟在增长（时钟正常）时看门狗不该触发，哪怕 hold 持续远超 GRACE+SLACK。
    #[test]
    fn the_watchdog_stays_quiet_when_the_clock_advances() {
        let mut p = Policy::new();
        for t in (0..=3600).step_by(600) {
            assert_eq!(p.decide(&ac_online(true), at(t)), Decision::Hold, "t={t}");
        }
    }

    /// 单调钟增长过一点点就算「没冻结」：判据是「有增长」，不是「增长得够快」。
    /// 后者会把高负载下被调度变慢的正常时钟误判成坏钟。
    #[test]
    fn a_slowly_advancing_clock_is_not_treated_as_frozen() {
        let mut p = Policy::new();
        assert_eq!(
            p.decide(&ac_online(true), frozen_mono(100, 1_000)),
            Decision::Hold
        );
        let deadline = GRACE + WATCHDOG_SLACK;
        assert_eq!(
            p.decide(
                &ac_online(true),
                frozen_mono(101, 1_000 + deadline.as_secs() + 1)
            ),
            Decision::Hold
        );
    }

    /// 看门狗只在「单调钟冻结」的路径上生效，因此**必须**用 `frozen_mono()`。
    /// 用 `at()` 时 `mono_grew` 恒为真，看门狗分支根本不执行，测试会假通过。
    ///
    /// 断言点是宽限 60 分钟 + slack 20 分钟 = 80 分钟（4800 秒）。
    /// 不要写成「60 分钟就释放」——那是错的。
    #[test]
    fn the_watchdog_scales_with_the_grace_window() {
        let mut p = Policy::with_windows(Duration::from_secs(3600), Duration::from_secs(1200));
        // mono 冻结在 0，墙钟照走。首拍建立 hold_since = (mono 0, wall 0)。
        assert_eq!(p.decide(&battery(true), frozen_mono(0, 0)), Decision::Hold);
        // 墙钟到 4800 仍未严格超过 grace + slack。
        assert_eq!(
            p.decide(&battery(false), frozen_mono(0, 4800)),
            Decision::Hold
        );
        // 4801 严格大于 4800，看门狗强制释放。
        assert_eq!(
            p.decide(&battery(false), frozen_mono(0, 4801)),
            Decision::Idle
        );
    }

    /// 给「手写 `Default` 后忘了转调 `new()`」兜底：
    /// 若 `Default` 把宽限置 0，`battery(true)` 在 `at(0)` 同拍就会 idle
    /// （`0 - 0 < 0` 为假），这条测试立刻红。
    #[test]
    fn default_builds_the_documented_default_windows() {
        let mut p = Policy::default();
        assert_eq!(p.decide(&battery(true), at(0)), Decision::Hold);
        // 第 899 秒仍在 15 分钟宽限内。
        assert_eq!(p.decide(&battery(false), at(899)), Decision::Hold);
        // 第 900 秒到期。
        assert_eq!(p.decide(&battery(false), at(900)), Decision::Idle);
    }
}
