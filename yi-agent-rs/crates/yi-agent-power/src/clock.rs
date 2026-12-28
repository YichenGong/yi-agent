//! 睡眠感知时钟。
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Stamp(pub(crate) Duration);

impl Stamp {
    /// 由一个读数构造。只给测试与跨 crate 的夹具用——生产代码一律从
    /// `Clock::now()` / `Clock::wall()` 取戳，不要凭空造时间点。
    pub fn from_duration(duration: Duration) -> Self {
        Self(duration)
    }

    pub fn as_duration(&self) -> Duration {
        self.0
    }
}

pub fn sample_monotonic() -> Option<Duration> {
    platform_monotonic()
}

#[cfg(unix)]
fn platform_monotonic() -> Option<Duration> {
    #[cfg(target_os = "macos")]
    let clock_id = libc::CLOCK_MONOTONIC_RAW;
    #[cfg(target_os = "linux")]
    let clock_id = libc::CLOCK_BOOTTIME;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` 是本地可写的 `timespec`，`clock_id` 是合法常量。
        let rc = unsafe { libc::clock_gettime(clock_id, &mut ts) };
        if rc != 0 || ts.tv_sec < 0 {
            return None;
        }
        Some(
            Duration::from_secs(ts.tv_sec as u64)
                + Duration::from_nanos(ts.tv_nsec.clamp(0, 999_999_999) as u64),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(windows)]
fn platform_monotonic() -> Option<Duration> {
    // `GetTickCount64` includes system sleep/hibernation time, matching
    // Linux `CLOCK_BOOTTIME` and macOS `CLOCK_MONOTONIC_RAW` so grace
    // periods advance across sleep without false TrustGuard degradation.
    let ms = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    Some(Duration::from_millis(ms))
}

#[cfg(not(any(unix, windows)))]
fn platform_monotonic() -> Option<Duration> {
    None
}

fn wall_now() -> Option<Duration> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok()
}

pub(crate) fn is_suspicious(dt_mono: Duration, dt_wall: Duration) -> bool {
    let slept_for = dt_wall.saturating_sub(dt_mono);
    slept_for > Duration::from_secs(300) && dt_mono * 10 < slept_for
}

pub(crate) struct TrustGuard {
    suspects: u8,
    trusted: bool,
}

impl TrustGuard {
    pub(crate) fn new() -> Self {
        Self {
            suspects: 0,
            trusted: true,
        }
    }

    pub(crate) fn observe(&mut self, dt_mono: Duration, dt_wall: Duration) {
        if !self.trusted {
            return;
        }
        if is_suspicious(dt_mono, dt_wall) {
            self.suspects = self.suspects.saturating_add(1);
            if self.suspects >= 3 {
                self.trusted = false;
            }
        } else {
            self.suspects = 0;
        }
    }

    pub(crate) fn trusted(&self) -> bool {
        self.trusted
    }
}

pub trait Clock: Send + Sync {
    fn now(&self) -> Option<Stamp>;
    fn since(&self, stamp: Stamp) -> Duration;
    /// 墙钟读数。只用于看门狗度量「扛了多久」。
    fn wall(&self) -> Option<Stamp>;

    /// 一拍所需的双时钟读数。任一取不到即返回 `None`（调用方据此放弃保活）。
    fn sample(&self) -> Option<crate::policy::Sample> {
        Some(crate::policy::Sample {
            mono: self.now()?.0,
            wall: self.wall()?.0,
        })
    }
}

struct ClockState {
    last_mono: Option<Duration>,
    last_wall: Option<Duration>,
    guard: TrustGuard,
    platform_ok: bool,
}

pub struct SystemClock {
    state: Mutex<ClockState>,
    downgrades: AtomicU64,
}

impl SystemClock {
    pub fn new() -> Self {
        let platform_ok = sample_monotonic().is_some();
        if !platform_ok {
            tracing_warn_once("platform monotonic clock is unavailable; using wall clock");
        }
        Self {
            state: Mutex::new(ClockState {
                last_mono: None,
                last_wall: None,
                guard: TrustGuard::new(),
                platform_ok,
            }),
            downgrades: AtomicU64::new(0),
        }
    }

    pub fn self_check(&self) {
        let Some(mono) = sample_monotonic() else {
            return;
        };
        let Some(wall) = wall_now() else { return };
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let (Some(prev_mono), Some(prev_wall)) = (state.last_mono, state.last_wall) {
            let dt_mono = mono.saturating_sub(prev_mono);
            let dt_wall = wall.saturating_sub(prev_wall);
            let was_trusted = state.guard.trusted();
            state.guard.observe(dt_mono, dt_wall);
            if was_trusted && !state.guard.trusted() {
                self.downgrades.fetch_add(1, Ordering::Relaxed);
                tracing_warn_once(
                    "monotonic clock stopped tracking wall time; downgraded to wall clock",
                );
            }
        }
        state.last_mono = Some(mono);
        state.last_wall = Some(wall);
    }

    fn read(&self) -> Option<Duration> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.platform_ok
            && state.guard.trusted()
            && let Some(mono) = sample_monotonic()
        {
            return Some(mono);
        }
        wall_now()
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Option<Stamp> {
        self.self_check();
        self.read().map(Stamp)
    }
    fn since(&self, stamp: Stamp) -> Duration {
        match self.read() {
            Some(now) => now.saturating_sub(stamp.0),
            None => Duration::ZERO,
        }
    }
    fn wall(&self) -> Option<Stamp> {
        wall_now().map(Stamp)
    }
}

fn tracing_warn_once(message: &str) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| eprintln!("[yi-agent-power] {message}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_reads_are_non_decreasing() {
        let a = sample_monotonic().expect("platform clock must work");
        let b = sample_monotonic().expect("platform clock must work");
        assert!(b >= a);
    }

    #[test]
    fn system_clock_reports_a_stamp_and_a_non_negative_elapsed() {
        let clock = SystemClock::new();
        let start = clock.now().expect("clock must be readable");
        std::thread::sleep(std::time::Duration::from_millis(5));
        let elapsed = clock.since(start);
        assert!(
            elapsed >= std::time::Duration::from_millis(5),
            "{elapsed:?}"
        );
    }

    #[test]
    fn since_saturates_instead_of_going_negative() {
        let clock = SystemClock::new();
        let now = clock.now().unwrap();
        let future = Stamp(now.0 + std::time::Duration::from_secs(3600));
        assert_eq!(clock.since(future), std::time::Duration::ZERO);
    }

    /// `is_suspicious`：只有「睡过 5 分钟以上、且单调钟几乎没动」才算可疑
    /// （睡眠期间单调钟照常前进，所以差值 `dt_wall - dt_mono` 就是睡眠时长）。
    #[test]
    fn is_suspicious_is_table_driven() {
        // (case, mono, wall, expected)
        let cases: [(&str, Duration, Duration, bool); 4] = [
            (
                "stalled monotonic clock is suspicious even when not frozen solid",
                Duration::from_secs(20),
                Duration::from_secs(8 * 3600),
                true,
            ),
            (
                "normal sleep (both clocks advance) is not suspicious",
                Duration::from_secs(8 * 3600),
                Duration::from_secs(8 * 3600),
                false,
            ),
            (
                "a late tick (both clocks advance) is not suspicious",
                Duration::from_secs(50),
                Duration::from_secs(50),
                false,
            ),
            (
                "slept less than five minutes is not suspicious",
                Duration::from_secs(1),
                Duration::from_secs(300),
                false,
            ),
        ];
        for (case, mono, wall, expected) in cases {
            assert_eq!(is_suspicious(mono, wall), expected, "case: {case}");
        }
    }

    #[test]
    fn three_consecutive_suspects_flip_mono_trusted() {
        let mut guard = TrustGuard::new();
        let mono = std::time::Duration::from_secs(20);
        let wall = std::time::Duration::from_secs(3600);
        guard.observe(mono, wall);
        assert!(guard.trusted());
        guard.observe(mono, wall);
        assert!(guard.trusted());
        guard.observe(mono, wall);
        assert!(!guard.trusted());
    }

    #[test]
    fn trust_never_returns_after_a_flip() {
        let mut guard = TrustGuard::new();
        let mono = std::time::Duration::from_secs(20);
        let wall = std::time::Duration::from_secs(3600);
        for _ in 0..3 {
            guard.observe(mono, wall);
        }
        assert!(!guard.trusted());
        guard.observe(
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(60),
        );
        assert!(!guard.trusted());
    }

    #[cfg(target_os = "macos")]
    /// 生产代码用的是 `CLOCK_MONOTONIC_RAW`，它**把睡眠算进去**（读数 ≈ 自启动
    /// 以来的墙钟流逝）；`CLOCK_UPTIME_RAW` 只算唤醒时间。`is_suspicious` 正是
    /// 依赖这一点：跨一次睡眠时 `dt_wall - dt_mono ≈ 0`，睡眠才不会被误判成
    /// 「时钟停走」。
    ///
    /// 所以这条测试要钉的是「raw 含睡眠、uptime 不含」，而不是「raw > uptime」。
    /// 后者隐含「这台机器睡过」：本机累计睡过 41055 秒所以差值很大，而 Mac mini
    /// runner 从不休眠（差值 3 微秒）就必然失败——同一份代码两台机器一绿一红，
    /// 测的是机器习惯而不是语义。这里改用 `kern.boottime` 做机器无关的核对。
    ///
    /// 注意 `CLOCK_MONOTONIC_RAW` 是**未经 NTP 频率校正的晶体计数**，而墙钟与
    /// `CLOCK_MONOTONIC` 一起被 NTP 校准（实测 mini 上 `boot + MONOTONIC - wall`
    /// ≈ 0，但 `MONOTONIC - MONOTONIC_RAW` 开机 28 天后累积到 10.97s，约 4.5ppm）。
    /// 所以 `boot + raw` 与墙钟的偏差会随 uptime 线性增长：固定 10s 容差在长跑
    /// runner 上必然失守（2026-12-23 pipeline 2403 即因此红）。容差按 uptime
    /// 以 100ppm 缩放并保留 30s 常数项（覆盖 boottime 截断与 NTP 步进）；机器
    /// 真睡过数小时而 raw 漏算时偏差是小时/天级，仍会远超这个上界。
    #[test]
    fn raw_monotonic_includes_sleep_and_uptime_does_not() {
        fn read(id: libc::clockid_t) -> Option<Duration> {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: 本地可写 timespec + 合法 clock id。
            let rc = unsafe { libc::clock_gettime(id, &mut ts) };
            (rc == 0).then(|| {
                Duration::from_secs(ts.tv_sec as u64) + Duration::from_nanos(ts.tv_nsec as u64)
            })
        }

        /// 本次开机的墙钟时刻（UNIX 秒）。
        fn boot_epoch() -> Duration {
            let out = std::process::Command::new("sysctl")
                .args(["-n", "kern.boottime"])
                .output()
                .expect("sysctl must run");
            let text = String::from_utf8_lossy(&out.stdout);
            // 形态是 `{ sec = 1795532254, usec = 658107 } Tue Nov 24 ...`。
            // sec 只到秒，所以下面的容差按秒给。
            let sec: u64 = text
                .split("sec = ")
                .nth(1)
                .and_then(|rest| rest.split(',').next())
                .and_then(|v| v.trim().parse().ok())
                .expect("kern.boottime carries a sec field");
            Duration::from_secs(sec)
        }

        let raw = read(libc::CLOCK_MONOTONIC_RAW).expect("CLOCK_MONOTONIC_RAW must work");
        let uptime = read(libc::CLOCK_UPTIME_RAW).expect("CLOCK_UPTIME_RAW must work");
        let wall_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("wall clock must be after the epoch");

        // (1) raw 含睡眠：`boot + raw` 必须回到「现在」。sleep 0 秒与 sleep 11 小时
        // 的机器都成立，这才是机器无关的判据。但 raw 是未经 NTP 频率校正的晶体
        // 计数，与墙钟的偏差随 uptime 线性增长（实测约 4.5ppm），故容差按 uptime
        // 以 100ppm 缩放，再加 30s 常数项覆盖 boottime 截断与 NTP 步进。真漏算
        // 睡眠时偏差是小时/天级，不会被这条放宽放过。
        let tolerance = Duration::from_secs(30) + Duration::from_secs(uptime.as_secs() / 10_000);
        let since_boot = boot_epoch() + raw;
        let skew = since_boot.abs_diff(wall_now);
        assert!(
            skew < tolerance,
            "CLOCK_MONOTONIC_RAW 应当把睡眠算进去（≈ 自启动以来的墙钟流逝）：\
             boot={:?} raw={raw:?} wall_now={wall_now:?} skew={skew:?} tolerance={tolerance:?}",
            boot_epoch()
        );

        // (2) uptime 不含睡眠：它不可能超过 raw。从未休眠时两者相等，所以是 `<=`。
        assert!(
            uptime <= raw + Duration::from_secs(1),
            "CLOCK_UPTIME_RAW 是唤醒时间，不该超过含睡眠的 raw：raw={raw:?} uptime={uptime:?}"
        );

        assert_eq!(read(7), None, "CLOCK_BOOTTIME must not exist on macOS");
    }
}
