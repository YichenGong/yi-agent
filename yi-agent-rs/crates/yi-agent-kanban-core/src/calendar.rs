use chrono::{DateTime, Local, NaiveTime, Weekday};
use serde::Deserialize;

/// 保守默认：配置缺失或损坏时使用。
pub const DEFAULT_MAX_TASKS: u16 = 3;

/// 推进循环的默认睡眠周期（秒）。与 supervisor 清单里历史硬编码的 10 保持一致。
pub const DEFAULT_INTERVAL_SECS: u64 = 10;

/// interval_secs 的合法上界：一小时。
const MAX_INTERVAL_SECS: u64 = 3600;

/// 终态卡片的默认归档宽限期（小时）。
pub const DEFAULT_ARCHIVE_GRACE_HOURS: u32 = 24;

/// 拿不到 plugin.lock 时的默认等待预算（秒）。超时即让位退出，不无限空转。
pub const DEFAULT_INSTANCE_WAIT_SECS: u32 = 10;

/// 读路径把 `interval_secs` 归一到 `[1, MAX_INTERVAL_SECS]`。
///
/// 写路径（`from_settings_json`）对越界是拒绝；读路径不同——文件可能是手改
/// 或旧版写的，`load_preferring_new` 的契约是「绝不 panic，损坏就回退默认」，
/// 不是「整份作废」。夹进合法区间既守住上界，也避免 `interval_secs = 0` 让
/// runner 以 `Duration::from_secs(0)` 忙转烧 CPU。
fn clamp_interval_secs(secs: u64) -> u64 {
    secs.clamp(1, MAX_INTERVAL_SECS)
}

/// 设置写路径的校验失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(String);

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid kanban settings: {}", self.0)
    }
}

impl std::error::Error for SettingsError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarError {
    Toml(String),
    Time(String),
    Day(String),
}

impl std::fmt::Display for CalendarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CalendarError::Toml(message) => write!(f, "invalid kanban.toml: {message}"),
            CalendarError::Time(message) => write!(f, "invalid time: {message}"),
            CalendarError::Day(message) => write!(f, "invalid day: {message}"),
        }
    }
}

impl std::error::Error for CalendarError {}

/// 一个并发窗口。区间为左闭右开；`all_day` 为真时忽略 `start`/`end`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcurrencyWindow {
    pub days: Vec<Weekday>,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub all_day: bool,
    pub max_tasks: u16,
}

impl ConcurrencyWindow {
    fn matches(&self, now: DateTime<Local>) -> bool {
        use chrono::{Datelike, Timelike};
        if !self.days.contains(&now.weekday()) {
            return false;
        }
        if self.all_day {
            return true;
        }
        let time =
            NaiveTime::from_hms_opt(now.hour(), now.minute(), 0).expect("valid time components");
        // 左闭右开；end 用 "24:00" 时归一为次日 00:00，等价于到 23:59:59。
        if self.end == NaiveTime::MIN {
            return time >= self.start;
        }
        time >= self.start && time < self.end
    }
}

/// 时段并发日历。`limit_at` 返回给定时刻允许的**任务级**并发上限。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcurrencyCalendar {
    pub default_max_tasks: u16,
    pub interval_secs: u64,
    /// 真终止态卡片的归档宽限期（小时）。`0` = 立即归档。
    pub archive_grace_hours: u32,
    /// 拿不到 plugin.lock 时的等待预算（秒）。`0` = 不等待、只试一次。
    pub instance_wait_secs: u32,
    /// 全局自动合并总开关。缺省 `false`；只认全局层（与并发字段同归属）。
    pub auto_merge: bool,
    pub windows: Vec<ConcurrencyWindow>,
}

impl Default for ConcurrencyCalendar {
    fn default() -> Self {
        Self {
            default_max_tasks: DEFAULT_MAX_TASKS,
            interval_secs: DEFAULT_INTERVAL_SECS,
            archive_grace_hours: DEFAULT_ARCHIVE_GRACE_HOURS,
            instance_wait_secs: DEFAULT_INSTANCE_WAIT_SECS,
            auto_merge: false,
            windows: Vec::new(),
        }
    }
}

impl ConcurrencyCalendar {
    /// 命中第一个匹配窗口；无命中取 `default_max_tasks`。
    pub fn limit_at(&self, now: DateTime<Local>) -> u16 {
        self.windows
            .iter()
            .find(|window| window.matches(now))
            .map(|window| window.max_tasks)
            .unwrap_or(self.default_max_tasks)
    }

    /// 解析 TOML 配置。
    pub fn from_toml(input: &str) -> Result<Self, CalendarError> {
        let file: CalendarFile =
            toml::from_str(input).map_err(|error| CalendarError::Toml(error.to_string()))?;
        let windows = file
            .window
            .into_iter()
            .map(RawWindow::into_window)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            default_max_tasks: file.default_max_tasks.unwrap_or(DEFAULT_MAX_TASKS),
            interval_secs: clamp_interval_secs(file.interval_secs.unwrap_or(DEFAULT_INTERVAL_SECS)),
            archive_grace_hours: file
                .archive_grace_hours
                .unwrap_or(DEFAULT_ARCHIVE_GRACE_HOURS),
            instance_wait_secs: file
                .instance_wait_secs
                .unwrap_or(DEFAULT_INSTANCE_WAIT_SECS),
            auto_merge: file.auto_merge,
            windows,
        })
    }

    /// 读取项目层配置；文件缺失、不可读或损坏一律回退默认，绝不 panic。
    /// 新名优先、旧名回退、都无则默认。
    ///
    /// `superpowers-kanban.toml` 是迁移后的名字；`kanban.toml` 是旧名，
    /// 仅在旧文件存在且新文件不存在时读取。**从不修改或删除旧文件。**
    ///
    /// 读完要按 [`Self::load_merged_in`] 合并——并发字段只认全局层。
    pub fn load_preferring_new(state_dir: &std::path::Path) -> Self {
        Self::load_project(state_dir)
    }

    /// 项目层：与配额无关的三个字段（节拍、归档宽限、抢锁等待）。
    pub fn load_project(state_dir: &std::path::Path) -> Self {
        let new = state_dir.join("superpowers-kanban.toml");
        if new.is_file() {
            return Self::load_or_default(&new);
        }
        let legacy = state_dir.join("kanban.toml");
        if legacy.is_file() {
            return Self::load_or_default(&legacy);
        }
        Self::default()
    }

    /// 全局层：并发字段（峰值与时段窗口）的**唯一**来源。
    ///
    /// 路径是插件自己的全局目录，不是项目里那份，也不是看板状态目录
    /// （`<状态>/leases` 放的是运行时的槽位锁，清理它不该抹掉用户配置）。
    pub fn load_global_in(home: &std::path::Path) -> Self {
        crate::layout::global_settings_path_in(home)
            .map(|path| Self::load_or_default(&path))
            .unwrap_or_default()
    }

    /// 合并视图：并发字段取全局层，其余取项目层。
    ///
    /// 项目层即便还写着 `default_max_tasks` / `window` 也**不读**——限的是总
    /// 流量，每项目各配一个峰值必然超发（A 配 4、B 配 10 → 全机能到 10）。
    pub fn load_merged_in(state_dir: &std::path::Path, home: &std::path::Path) -> Self {
        let global = Self::load_global_in(home);
        let project = Self::load_project(state_dir);
        Self {
            default_max_tasks: global.default_max_tasks,
            auto_merge: global.auto_merge,
            windows: global.windows,
            interval_secs: project.interval_secs,
            archive_grace_hours: project.archive_grace_hours,
            instance_wait_secs: project.instance_wait_secs,
        }
    }

    /// 合并视图的生产入口：`HOME` 决定全局层在哪。
    ///
    /// 没有 `HOME` 时没有全局层可读——并发回退内置默认，其余仍取项目层。
    pub fn load_merged(state_dir: &std::path::Path) -> Self {
        match Self::home_dir() {
            Some(home) => Self::load_merged_in(state_dir, &home),
            None => {
                let project = Self::load_project(state_dir);
                Self {
                    default_max_tasks: DEFAULT_MAX_TASKS,
                    auto_merge: false,
                    windows: Vec::new(),
                    ..project
                }
            }
        }
    }

    /// 当前用户的 home。与 `layout` 的解析口径一致（空值等于没有）。
    pub fn home_dir() -> Option<std::path::PathBuf> {
        yi_agent_paths::os_home()
    }

    pub fn load_or_default(path: &std::path::Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text).unwrap_or_else(|error| {
                tracing_fallback(&error, path);
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// 按规范形式渲染成 TOML。窗口的 `days` 压缩成 `Mon-Fri` 这类简写；
    /// 语义等价的往返才是目标，不追求与原文件逐字节相同。
    pub fn to_toml(&self) -> String {
        let mut out = format!(
            "default_max_tasks = {}\ninterval_secs = {}\narchive_grace_hours = {}\ninstance_wait_secs = {}\nauto_merge = {}\n",
            self.default_max_tasks,
            self.interval_secs,
            self.archive_grace_hours,
            self.instance_wait_secs,
            self.auto_merge
        );
        for window in &self.windows {
            out.push_str("\n[[window]]\n");
            out.push_str(&format!("days = \"{}\"\n", render_days(&window.days)));
            if window.all_day {
                out.push_str("all_day = true\n");
            } else {
                out.push_str(&format!(
                    "start = \"{}\"\n",
                    render_start_time(window.start)
                ));
                out.push_str(&format!("end = \"{}\"\n", render_time(window.end)));
            }
            out.push_str(&format!("max_tasks = {}\n", window.max_tasks));
        }
        out
    }

    /// 面向 UI / RPC 的设置载荷。
    pub fn settings_json(&self) -> serde_json::Value {
        let windows: Vec<serde_json::Value> = self
            .windows
            .iter()
            .map(|window| {
                serde_json::json!({
                    "days": render_days(&window.days),
                    "start": render_start_time(window.start),
                    "end": render_time(window.end),
                    "all_day": window.all_day,
                    "max_tasks": window.max_tasks,
                })
            })
            .collect();
        serde_json::json!({
            "default_max_tasks": self.default_max_tasks,
            "interval_secs": self.interval_secs,
            "archive_grace_hours": self.archive_grace_hours,
            "instance_wait_secs": self.instance_wait_secs,
            "auto_merge": self.auto_merge,
            "windows": windows,
        })
    }

    /// 从设置载荷构建并校验。任何非法字段都在此拒绝——调用方据此保证零落盘。
    pub fn from_settings_json(value: &serde_json::Value) -> Result<Self, SettingsError> {
        let default_max_tasks = value
            .get("default_max_tasks")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                SettingsError("default_max_tasks must be a non-negative integer".into())
            })?;
        let default_max_tasks = u16::try_from(default_max_tasks).map_err(|_| {
            SettingsError(format!(
                "default_max_tasks must be <= {}, got {default_max_tasks}",
                u16::MAX
            ))
        })?;
        let interval_secs = value
            .get("interval_secs")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| SettingsError("interval_secs must be an integer".into()))?;
        if !(1..=MAX_INTERVAL_SECS).contains(&interval_secs) {
            return Err(SettingsError(format!(
                "interval_secs must be in [1, {MAX_INTERVAL_SECS}], got {interval_secs}"
            )));
        }
        // 归档宽限期：缺省 24h；给了就必须是 u32（越界一律拒绝，与写路径同款）。
        let archive_grace_hours = match value.get("archive_grace_hours") {
            None | Some(serde_json::Value::Null) => DEFAULT_ARCHIVE_GRACE_HOURS,
            Some(raw) => u32::try_from(raw.as_u64().ok_or_else(|| {
                SettingsError("archive_grace_hours must be a non-negative integer".into())
            })?)
            .map_err(|_| SettingsError("archive_grace_hours must fit in u32".into()))?,
        };
        // 让位预算：缺省 10s；给了就必须是 u32（与上同款，越界一律拒绝）。
        let instance_wait_secs = match value.get("instance_wait_secs") {
            None | Some(serde_json::Value::Null) => DEFAULT_INSTANCE_WAIT_SECS,
            Some(raw) => u32::try_from(raw.as_u64().ok_or_else(|| {
                SettingsError("instance_wait_secs must be a non-negative integer".into())
            })?)
            .map_err(|_| SettingsError("instance_wait_secs must fit in u32".into()))?,
        };
        let raw_windows = value
            .get("windows")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| SettingsError("windows must be an array".into()))?;
        let mut windows = Vec::with_capacity(raw_windows.len());
        for (index, raw) in raw_windows.iter().enumerate() {
            windows.push(
                decode_window(raw)
                    .map_err(|error| SettingsError(format!("window #{index}: {error}")))?,
            );
        }
        let auto_merge = parse_optional_auto_merge(value, false)?;
        Ok(Self {
            default_max_tasks,
            interval_secs,
            archive_grace_hours,
            instance_wait_secs,
            auto_merge,
            windows,
        })
    }

    /// 仅更新设置在界面可见的全局字段（`default_max_tasks`、`windows`、`auto_merge`
    /// 均为可选补丁字段，省略或传 `null` 保留既有值），同时保留既有节拍与归档/抢锁
    /// 参数。任何非法字段都在此拒绝，保证调用方零落盘。
    pub fn from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError> {
        if !value.is_object() {
            return Err(SettingsError("settings patch must be a JSON object".into()));
        }
        let default_max_tasks = match value.get("default_max_tasks") {
            None | Some(serde_json::Value::Null) => self.default_max_tasks,
            Some(raw) => {
                let count = raw.as_u64().ok_or_else(|| {
                    SettingsError("default_max_tasks must be a non-negative integer".into())
                })?;
                u16::try_from(count).map_err(|_| {
                    SettingsError(format!(
                        "default_max_tasks must be <= {}, got {count}",
                        u16::MAX
                    ))
                })?
            }
        };
        let windows = match value.get("windows") {
            None | Some(serde_json::Value::Null) => self.windows.clone(),
            Some(raw) => {
                let raw_windows = raw
                    .as_array()
                    .ok_or_else(|| SettingsError("windows must be an array".into()))?;
                let mut parsed = Vec::with_capacity(raw_windows.len());
                for (index, item) in raw_windows.iter().enumerate() {
                    parsed.push(
                        decode_window(item)
                            .map_err(|error| SettingsError(format!("window #{index}: {error}")))?,
                    );
                }
                parsed
            }
        };
        let auto_merge = parse_optional_auto_merge(value, self.auto_merge)?;
        Ok(Self {
            default_max_tasks,
            interval_secs: self.interval_secs,
            archive_grace_hours: self.archive_grace_hours,
            instance_wait_secs: self.instance_wait_secs,
            auto_merge,
            windows,
        })
    }

    /// 原子写：临时文件 + rename。只写新名 `superpowers-kanban.toml`。
    ///
    /// 写的是**全局**那份（并发字段的唯一落点）。项目层用
    /// [`Self::save_project`]，它刻意不写并发字段。
    pub fn save_global_in(&self, home: &std::path::Path) -> std::io::Result<()> {
        let dir = crate::layout::global_plugin_dir(home);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("superpowers-kanban.toml");
        let tmp = dir.join(format!(
            "superpowers-kanban.toml.{}.tmp",
            std::process::id()
        ));
        std::fs::write(&tmp, self.to_toml())?;
        yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, &path)
    }

    /// 项目层只写与配额无关的三个字段。
    ///
    /// 刻意不写 `default_max_tasks` / `window`：写进去也读不到，只会让人以为
    /// 「在这里配了峰值」，实际生效的是全局那份。
    pub fn save_project(&self, state_dir: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(state_dir)?;
        let path = state_dir.join("superpowers-kanban.toml");
        let tmp = state_dir.join(format!(
            "superpowers-kanban.toml.{}.tmp",
            std::process::id()
        ));
        let text = format!(
            "interval_secs = {}\narchive_grace_hours = {}\ninstance_wait_secs = {}\n",
            self.interval_secs, self.archive_grace_hours, self.instance_wait_secs
        );
        std::fs::write(&tmp, text)?;
        yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, &path)
    }

    /// 旧名：写全局那份。留着只为不让既有调用点在这次改造里全部改签名。
    pub fn save(&self, _state_dir: &std::path::Path) -> std::io::Result<()> {
        match Self::home_dir() {
            Some(home) => self.save_global_in(&home),
            None => Err(std::io::Error::other(
                "cannot save the global settings: HOME is unset",
            )),
        }
    }
}

fn tracing_fallback(error: &CalendarError, path: &std::path::Path) {
    eprintln!(
        "superpowers board: {error}; falling back to default_max_tasks={DEFAULT_MAX_TASKS} ({})",
        path.display()
    );
}

#[derive(Debug, Deserialize)]
struct CalendarFile {
    default_max_tasks: Option<u16>,
    interval_secs: Option<u64>,
    archive_grace_hours: Option<u32>,
    instance_wait_secs: Option<u32>,
    #[serde(default)]
    auto_merge: bool,
    #[serde(default)]
    window: Vec<RawWindow>,
}

#[derive(Debug, Deserialize)]
struct RawWindow {
    days: Option<String>,
    start: Option<String>,
    end: Option<String>,
    #[serde(default)]
    all_day: bool,
    max_tasks: u16,
}

impl RawWindow {
    fn into_window(self) -> Result<ConcurrencyWindow, CalendarError> {
        let all_day = self.all_day;
        let days = self
            .days
            .as_deref()
            .map(parse_days)
            .transpose()?
            .unwrap_or_else(|| {
                // 未声明 days 视为每天。
                vec![
                    Weekday::Mon,
                    Weekday::Tue,
                    Weekday::Wed,
                    Weekday::Thu,
                    Weekday::Fri,
                    Weekday::Sat,
                    Weekday::Sun,
                ]
            });
        let (start, end) = if all_day {
            (NaiveTime::MIN, NaiveTime::MIN)
        } else {
            (
                parse_time(self.start.as_deref().unwrap_or("00:00"))?,
                parse_time(self.end.as_deref().unwrap_or("24:00"))?,
            )
        };
        Ok(ConcurrencyWindow {
            days,
            start,
            end,
            all_day,
            max_tasks: self.max_tasks,
        })
    }
}

/// "Mon-Fri,Sun" 形式：逗号分隔，每段可为 `X`、`X-Y` 或 `X..Y` 之外的简写。
fn parse_days(input: &str) -> Result<Vec<Weekday>, CalendarError> {
    let order = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];
    let mut indices = std::collections::BTreeSet::new();
    for part in input.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((from, to)) = part.split_once('-') {
            let from = weekday_index(from.trim())?;
            let to = weekday_index(to.trim())?;
            if from > to {
                return Err(CalendarError::Day(format!("reversed range: {part}")));
            }
            indices.extend(from..=to);
        } else {
            indices.insert(weekday_index(part)?);
        }
    }
    if indices.is_empty() {
        return Err(CalendarError::Day("no days given".into()));
    }
    Ok(indices.into_iter().map(|index| order[index]).collect())
}

fn weekday_index(name: &str) -> Result<usize, CalendarError> {
    match name.to_ascii_lowercase().as_str() {
        "mon" | "monday" => Ok(0),
        "tue" | "tuesday" => Ok(1),
        "wed" | "wednesday" => Ok(2),
        "thu" | "thursday" => Ok(3),
        "fri" | "friday" => Ok(4),
        "sat" | "saturday" => Ok(5),
        "sun" | "sunday" => Ok(6),
        other => Err(CalendarError::Day(other.to_string())),
    }
}

/// 解析 `HH:MM`；"24:00" 归一为 `NaiveTime::MIN`（表示当日末尾）。
fn parse_time(input: &str) -> Result<NaiveTime, CalendarError> {
    if input.trim() == "24:00" {
        return Ok(NaiveTime::MIN);
    }
    NaiveTime::parse_from_str(input.trim(), "%H:%M")
        .map_err(|error| CalendarError::Time(format!("{input}: {error}")))
}

/// `Vec<Weekday>` 压成 `Mon-Fri` 形式的简写。
fn render_days(days: &[Weekday]) -> String {
    use Weekday::*;
    let order = [Mon, Tue, Wed, Thu, Fri, Sat, Sun];
    let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let present: Vec<bool> = order.iter().map(|day| days.contains(day)).collect();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < 7 {
        if !present[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i + 1 < 7 && present[i + 1] {
            i += 1;
        }
        if i == start {
            parts.push(names[start].to_string());
        } else {
            parts.push(format!("{}-{}", names[start], names[i]));
        }
        i += 1;
    }
    parts.join(",")
}

/// 反渲染结束时间 `HH:MM`；当日末尾（`NaiveTime::MIN`）写回 `24:00`。
fn render_time(time: NaiveTime) -> String {
    if time == NaiveTime::MIN {
        return "24:00".to_string();
    }
    time.format("%H:%M").to_string()
}

/// 反渲染开始时间。开始时间合法值只到 `23:59`，`00:00` 必须原样写出——
/// 不能套用 `render_time`，否则午夜的开始时间会被写成 `24:00`，前端会当成
/// 非法开始时间把整条时段丢掉（默认新加的 `00:00-09:00` 时段正踩这条）。
fn render_start_time(time: NaiveTime) -> String {
    time.format("%H:%M").to_string()
}

/// 解析可选的 `auto_merge` 布尔字段：缺失或 `null` 用 `default`，
/// 非布尔一律拒绝（写路径零落盘的契约）。
fn parse_optional_auto_merge(
    value: &serde_json::Value,
    default: bool,
) -> Result<bool, SettingsError> {
    match value.get("auto_merge") {
        None | Some(serde_json::Value::Null) => Ok(default),
        Some(raw) => raw
            .as_bool()
            .ok_or_else(|| SettingsError("auto_merge must be a boolean".into())),
    }
}

/// 解一个 `windows` 数组元素；非法即报错。
fn decode_window(value: &serde_json::Value) -> Result<ConcurrencyWindow, String> {
    let all_day = value
        .get("all_day")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let max_tasks = value
        .get("max_tasks")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "max_tasks must be a non-negative integer".to_string())?;
    let max_tasks = u16::try_from(max_tasks)
        .map_err(|_| format!("max_tasks must be <= {}, got {max_tasks}", u16::MAX))?;
    let raw = RawWindow {
        days: value
            .get("days")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        start: value
            .get("start")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        end: value
            .get("end")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        all_day,
        max_tasks,
    };
    let window = raw.into_window().map_err(|error| error.to_string())?;
    // `NaiveTime::MIN` 是 "24:00" 的归一形式（当日末尾），恒晚于任何 start。
    if !window.all_day && window.end != NaiveTime::MIN && window.end <= window.start {
        return Err("start must be before end".into());
    }
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表驱动用例：`(case 名, 驱动闭包)`，失败消息必须带上 case 名。
    type CaseFn = (&'static str, fn(&str));
    use chrono::{TimeZone, Timelike};
    use std::path::Path;

    fn at(month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, month, day, hour, minute, 0)
            .single()
            .expect("valid local time")
    }

    /// 2026-10-01 是周四，2026-10-03 是周六。
    const SPEC_CONFIG: &str = r#"
default_max_tasks = 3

[[window]]
days = "Mon-Fri"
start = "09:00"
end = "24:00"
max_tasks = 3

[[window]]
days = "Mon-Fri"
start = "00:00"
end = "09:00"
max_tasks = 10

[[window]]
days = "Sat,Sun"
all_day = true
max_tasks = 10
"#;

    #[test]
    fn workday_and_weekend_windows_follow_the_spec_config() {
        let calendar = ConcurrencyCalendar::from_toml(SPEC_CONFIG).unwrap();
        let cases: &[(&str, u32, u32, u32, u32, u16)] = &[
            // 2026-10-01 是周四，2026-10-03 是周六，2026-10-04 是周日。
            ("workday_daytime_is_three", 10, 1, 9, 0, 3),
            ("workday_daytime_is_three", 10, 1, 12, 30, 3),
            ("workday_daytime_is_three", 10, 1, 23, 59, 3),
            ("workday_early_morning_is_ten", 10, 1, 0, 0, 10),
            ("workday_early_morning_is_ten", 10, 1, 8, 59, 10),
            (
                "the_0900_boundary_is_exclusive_on_the_early_side",
                10,
                1,
                8,
                59,
                10,
            ),
            (
                "the_0900_boundary_is_exclusive_on_the_early_side",
                10,
                1,
                9,
                0,
                3,
            ),
            ("weekends_are_ten_all_day", 10, 3, 3, 0, 10),
            ("weekends_are_ten_all_day", 10, 3, 14, 0, 10),
            ("weekends_are_ten_all_day", 10, 4, 14, 0, 10),
        ];
        for (name, month, day, hour, minute, expected) in cases {
            assert_eq!(
                calendar.limit_at(at(*month, *day, *hour, *minute)),
                *expected,
                "case `{name}`: 2026-{month:02}-{day:02} {hour:02}:{minute:02}"
            );
        }
    }

    #[test]
    fn calendar_defaults_match_builtin_values_and_can_be_overridden() {
        let cases: &[CaseFn] = &[
            ("no_windows_falls_back_to_default_max_tasks", |name| {
                let calendar = ConcurrencyCalendar::from_toml("default_max_tasks = 7").unwrap();
                assert_eq!(calendar.limit_at(at(10, 1, 12, 0)), 7, "case `{name}`");
            }),
            ("interval_secs_defaults_to_ten", |name| {
                let calendar = ConcurrencyCalendar::from_toml("default_max_tasks = 3").unwrap();
                assert_eq!(
                    calendar.interval_secs, DEFAULT_INTERVAL_SECS,
                    "case `{name}`"
                );
            }),
            (
                "archive_grace_defaults_to_24_and_can_be_overridden",
                |name| {
                    assert_eq!(
                        ConcurrencyCalendar::default().archive_grace_hours,
                        DEFAULT_ARCHIVE_GRACE_HOURS,
                        "case `{name}`: default"
                    );
                    let c = ConcurrencyCalendar::from_toml(
                        "default_max_tasks = 3\narchive_grace_hours = 0\n",
                    )
                    .unwrap();
                    assert_eq!(c.archive_grace_hours, 0, "case `{name}`: 0 = 立即归档");
                },
            ),
            (
                "instance_wait_defaults_to_ten_and_can_be_overridden",
                |name| {
                    assert_eq!(
                        ConcurrencyCalendar::default().instance_wait_secs,
                        10,
                        "case `{name}`: default"
                    );
                    let c = ConcurrencyCalendar::from_toml("instance_wait_secs = 0\n").unwrap();
                    assert_eq!(c.instance_wait_secs, 0, "case `{name}`: override");
                },
            ),
        ];
        for (name, run) in cases {
            run(name);
        }
    }

    #[test]
    fn project_calendar_file_prefers_new_name_then_legacy() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("kanban.toml"), "default_max_tasks = 3\n").unwrap();
        std::fs::write(
            dir.path().join("superpowers-kanban.toml"),
            "default_max_tasks = 10\n",
        )
        .unwrap();
        assert_eq!(
            ConcurrencyCalendar::load_project(dir.path()).default_max_tasks,
            10,
            "case `prefers_new_name`: superpowers-kanban.toml wins over kanban.toml"
        );

        let legacy_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            legacy_dir.path().join("kanban.toml"),
            "default_max_tasks = 3\n",
        )
        .unwrap();
        assert_eq!(
            ConcurrencyCalendar::load_project(legacy_dir.path()).default_max_tasks,
            3,
            "case `falls_back_to_legacy`: kanban.toml is read when the new file is absent"
        );
    }

    #[test]
    fn unreadable_calendar_falls_back_to_the_conservative_default() {
        assert!(
            ConcurrencyCalendar::from_toml("this is not toml = = =").is_err(),
            "case `broken_toml_is_rejected`: from_toml must reject broken TOML"
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kanban.toml");
        std::fs::write(&path, "this is not toml = = =").unwrap();
        let broken = ConcurrencyCalendar::load_or_default(&path);
        assert_eq!(
            broken.default_max_tasks, 3,
            "case `broken_file_loads_default`: default_max_tasks"
        );
        assert_eq!(
            broken.limit_at(at(10, 1, 12, 0)),
            3,
            "case `broken_file_loads_default`: limit_at"
        );

        let missing = ConcurrencyCalendar::load_or_default(Path::new("/nonexistent/kanban.toml"));
        assert_eq!(
            missing.default_max_tasks, 3,
            "case `missing_file_loads_default`: default_max_tasks"
        );
        assert_eq!(
            missing.limit_at(at(10, 1, 12, 0)),
            3,
            "case `missing_file_loads_default`: limit_at"
        );
    }

    #[test]
    fn window_matching_rules_follow_day_range_order_and_minute_precision() {
        // all_day windows ignore start/end.
        let all_day = ConcurrencyCalendar::from_toml(
            r#"
default_max_tasks = 1

[[window]]
days = "Wed"
all_day = true
max_tasks = 5
"#,
        )
        .unwrap();
        // 2026-10-07 is a Wednesday.
        assert_eq!(
            all_day.limit_at(at(10, 7, 0, 0)),
            5,
            "case `all_day_windows_ignore_start_and_end`: 00:00"
        );
        assert_eq!(
            all_day.limit_at(at(10, 7, 23, 59)),
            5,
            "case `all_day_windows_ignore_start_and_end`: 23:59"
        );

        // The first matching window wins.
        let first_wins = ConcurrencyCalendar::from_toml(
            r#"
default_max_tasks = 1

[[window]]
days = "Thu"
start = "00:00"
end = "24:00"
max_tasks = 4

[[window]]
days = "Thu"
start = "12:00"
end = "13:00"
max_tasks = 99
"#,
        )
        .unwrap();
        assert_eq!(
            first_wins.limit_at(at(10, 1, 12, 30)),
            4,
            "case `the_first_matching_window_wins`: earlier window wins"
        );

        // limit_at ignores seconds.
        let spec = ConcurrencyCalendar::from_toml(SPEC_CONFIG).unwrap();
        let nine = at(10, 1, 9, 0).with_second(59).unwrap();
        assert_eq!(
            spec.limit_at(nine),
            3,
            "case `limit_at_ignores_seconds`: 09:00:59 is inside [09:00, 24:00)"
        );
    }

    #[test]
    fn a_window_excludes_its_own_end_time() {
        // 单窗口、非 "24:00" 的 end：没有任何后续窗口能遮蔽 `end` 时刻的比较。
        let config = r#"
default_max_tasks = 1

[[window]]
days = "Mon"
start = "09:00"
end = "12:00"
max_tasks = 7
"#;
        let calendar = ConcurrencyCalendar::from_toml(config).unwrap();
        // 2026-10-05 是周一；12:00 落在 [09:00, 12:00) 之外，回落 default_max_tasks。
        assert_eq!(
            calendar.limit_at(at(10, 5, 12, 0)),
            1,
            "end 是排他的：12:00 不应命中该窗口"
        );
        assert_eq!(
            calendar.limit_at(at(10, 5, 11, 59)),
            7,
            "11:59 仍在 [09:00, 12:00) 之内"
        );
    }

    /// 读路径（runner 每 tick 重读的文件）必须把越界的 `interval_secs` 归一，
    /// 否则手改的 `0` 会让 runner 以 0 秒睡眠忙转、`> 3600` 被静默接受。
    /// 写路径仍拒绝越界，见 `from_settings_json_rejects_invalid_concurrency_values`。
    #[test]
    fn from_toml_clamps_an_out_of_range_interval() {
        let zero = ConcurrencyCalendar::from_toml("interval_secs = 0").unwrap();
        assert_eq!(zero.interval_secs, 1, "0 会忙转，夹到下界");

        let huge = ConcurrencyCalendar::from_toml("interval_secs = 99999").unwrap();
        assert_eq!(huge.interval_secs, MAX_INTERVAL_SECS, "超过上界夹到 3600");
    }

    #[test]
    fn toml_round_trip_preserves_all_fields() {
        let interval = ConcurrencyCalendar::from_toml("interval_secs = 30").unwrap();
        assert_eq!(
            interval.interval_secs, 30,
            "case `interval_secs_round_trips`: parsed"
        );
        let reparsed_interval = ConcurrencyCalendar::from_toml(&interval.to_toml()).unwrap();
        assert_eq!(
            reparsed_interval.interval_secs, 30,
            "case `interval_secs_round_trips`: reparsed"
        );

        // `archive_grace_hours` 与 `instance_wait_secs` 取非默认且互不相同的值：
        // `to_toml` 用同一个 `format!` 按顺序写这两个旋钮，把参数写反了必须被
        // 下面的断言抓住（相同或缺省值都抓不住）。
        let source = r#"
default_max_tasks = 3
interval_secs = 30
archive_grace_hours = 7
instance_wait_secs = 3

[[window]]
days = "Mon-Fri"
start = "09:00"
end = "24:00"
max_tasks = 3
"#;
        let calendar = ConcurrencyCalendar::from_toml(source).unwrap();
        let reparsed = ConcurrencyCalendar::from_toml(&calendar.to_toml()).unwrap();
        assert_eq!(
            reparsed.default_max_tasks, calendar.default_max_tasks,
            "case `windows_round_trip`: default_max_tasks"
        );
        assert_eq!(
            reparsed.interval_secs, calendar.interval_secs,
            "case `windows_round_trip`: interval_secs"
        );
        assert_eq!(
            reparsed.archive_grace_hours, calendar.archive_grace_hours,
            "case `windows_round_trip`: archive_grace_hours"
        );
        assert_eq!(
            reparsed.instance_wait_secs, calendar.instance_wait_secs,
            "case `windows_round_trip`: instance_wait_secs"
        );
        assert_eq!(
            reparsed.windows.len(),
            calendar.windows.len(),
            "case `windows_round_trip`: windows.len"
        );
        for (a, b) in reparsed.windows.iter().zip(calendar.windows.iter()) {
            assert_eq!(a.days, b.days, "case `windows_round_trip`: days");
            assert_eq!(a.start, b.start, "case `windows_round_trip`: start");
            assert_eq!(a.end, b.end, "case `windows_round_trip`: end");
            assert_eq!(a.all_day, b.all_day, "case `windows_round_trip`: all_day");
            assert_eq!(
                a.max_tasks, b.max_tasks,
                "case `windows_round_trip`: max_tasks"
            );
        }
    }

    #[test]
    fn settings_json_round_trips_through_the_calendar() {
        let calendar = ConcurrencyCalendar::from_toml(SPEC_CONFIG).unwrap();
        let json = calendar.settings_json();
        let rebuilt = ConcurrencyCalendar::from_settings_json(&json).unwrap();
        assert_eq!(rebuilt, calendar);
    }

    #[test]
    fn settings_json_writes_a_midnight_start_as_00_00_and_an_end_as_24_00() {
        // 桌面端把开始时间限定在 `00:00..=23:59`，`24:00` 只允许出现在结束时间上。
        // 若开始时间也写成 `24:00`，前端会把整条时段当成非法丢掉——默认新加的
        // `00:00-09:00` 时段正踩这条，所以这里同时钉住正常时段与全天时段。
        let calendar = ConcurrencyCalendar {
            default_max_tasks: 3,
            interval_secs: 10,
            archive_grace_hours: 24,
            instance_wait_secs: 30,
            auto_merge: false,
            windows: vec![
                ConcurrencyWindow {
                    days: vec![Weekday::Mon],
                    start: NaiveTime::MIN,
                    end: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                    all_day: false,
                    max_tasks: 5,
                },
                ConcurrencyWindow {
                    days: vec![Weekday::Sat, Weekday::Sun],
                    start: NaiveTime::MIN,
                    end: NaiveTime::MIN,
                    all_day: true,
                    max_tasks: 10,
                },
            ],
        };

        let json = calendar.settings_json();
        let windows = json["windows"].as_array().unwrap();
        assert_eq!(windows[0]["start"], "00:00");
        assert_eq!(windows[0]["end"], "09:00");
        assert_eq!(windows[1]["start"], "00:00");
        assert_eq!(windows[1]["end"], "24:00");

        // 写回的载荷必须能被解析回等价日历，且 TOML 侧同样写出 `00:00`。
        let rebuilt = ConcurrencyCalendar::from_settings_json(&json).unwrap();
        assert_eq!(rebuilt, calendar);
        let toml = calendar.to_toml();
        assert!(toml.contains("start = \"00:00\""), "{toml}");
        assert!(!toml.contains("start = \"24:00\""), "{toml}");
    }

    #[test]
    fn from_settings_json_rejects_invalid_concurrency_values() {
        let out_of_range = serde_json::json!({
            "default_max_tasks": 3,
            "interval_secs": 0,
            "windows": []
        });
        let error = ConcurrencyCalendar::from_settings_json(&out_of_range).unwrap_err();
        assert!(
            error.to_string().contains("interval_secs"),
            "case `interval`: {error}"
        );

        let reversed = serde_json::json!({
            "default_max_tasks": 3,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon", "start": "12:00", "end": "09:00", "max_tasks": 3 }
            ]
        });
        assert!(
            ConcurrencyCalendar::from_settings_json(&reversed).is_err(),
            "case `reversed_window`: start after end must be rejected"
        );

        // 65536 truncates to 0 in u16；必须在写入前拒绝，否则落盘结果与载荷矛盾。
        let too_big_default = serde_json::json!({
            "default_max_tasks": 65536,
            "interval_secs": 10,
            "windows": []
        });
        let error = ConcurrencyCalendar::from_settings_json(&too_big_default).unwrap_err();
        assert!(
            error.to_string().contains("default_max_tasks"),
            "case `default_above_u16`: {error}"
        );

        let too_big_window = serde_json::json!({
            "default_max_tasks": 3,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon", "all_day": true, "max_tasks": 65536 }
            ]
        });
        let error = ConcurrencyCalendar::from_settings_json(&too_big_window).unwrap_err();
        assert!(
            error.to_string().contains("max_tasks"),
            "case `window_above_u16`: {error}"
        );

        // 65537 若被截断成 1 会静默通过校验——正是必须堵住的路径。
        let truncating_window = serde_json::json!({
            "default_max_tasks": 3,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon", "all_day": true, "max_tasks": 65537 }
            ]
        });
        assert!(
            ConcurrencyCalendar::from_settings_json(&truncating_window).is_err(),
            "case `window_65537_must_not_truncate`"
        );
    }

    #[test]
    fn from_settings_json_accepts_boundary_max_tasks() {
        let zero = serde_json::json!({
            "default_max_tasks": 0,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon-Fri", "start": "00:00", "end": "09:00", "max_tasks": 0 }
            ]
        });
        let parsed = ConcurrencyCalendar::from_settings_json(&zero).unwrap();
        assert_eq!(parsed.default_max_tasks, 0, "case `zero_default`");
        assert_eq!(parsed.windows.len(), 1, "case `zero_window_count`");
        assert_eq!(parsed.windows[0].max_tasks, 0, "case `zero_window_max`");
        // 2026-10-01 是周四，08:00 命中窗口，10:00 回退默认，两者均为 0。
        assert_eq!(
            parsed.limit_at(at(10, 1, 8, 0)),
            0,
            "case `zero_window_limit`"
        );
        assert_eq!(
            parsed.limit_at(at(10, 1, 10, 0)),
            0,
            "case `zero_default_limit`"
        );

        let maximum = serde_json::json!({
            "default_max_tasks": 65535,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon", "all_day": true, "max_tasks": 65535 }
            ]
        });
        let calendar = ConcurrencyCalendar::from_settings_json(&maximum).unwrap();
        assert_eq!(
            calendar.default_max_tasks,
            u16::MAX,
            "case `u16_max_default`"
        );
        assert_eq!(
            calendar.windows[0].max_tasks,
            u16::MAX,
            "case `u16_max_window`"
        );
    }

    #[test]
    fn from_settings_json_rejects_negative_max_tasks() {
        let payload = serde_json::json!({
            "default_max_tasks": -1,
            "interval_secs": 10,
            "windows": []
        });
        assert!(ConcurrencyCalendar::from_settings_json(&payload).is_err());

        let bad_window = serde_json::json!({
            "default_max_tasks": 3,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon", "all_day": true, "max_tasks": -2 }
            ]
        });
        assert!(ConcurrencyCalendar::from_settings_json(&bad_window).is_err());
    }

    #[test]
    fn from_global_patch_json_preserves_runtime_fields_and_validates_concurrency() {
        let base = ConcurrencyCalendar {
            default_max_tasks: 3,
            interval_secs: 45,
            archive_grace_hours: 72,
            instance_wait_secs: 25,
            auto_merge: false,
            windows: Vec::new(),
        };
        let patch = serde_json::json!({
            "default_max_tasks": 0,
            "windows": [
                { "days": "Mon-Fri", "start": "00:00", "end": "09:00", "all_day": false, "max_tasks": 5 }
            ]
        });
        let updated = base.from_global_patch_json(&patch).unwrap();
        assert_eq!(updated.default_max_tasks, 0);
        assert_eq!(updated.windows.len(), 1);
        assert_eq!(updated.windows[0].max_tasks, 5);
        assert_eq!(updated.interval_secs, 45);
        assert_eq!(updated.archive_grace_hours, 72);
        assert_eq!(updated.instance_wait_secs, 25);

        // 非法窗口（start >= end）仍被拒绝。
        let bad_patch = serde_json::json!({
            "default_max_tasks": 2,
            "windows": [
                { "days": "Mon", "start": "12:00", "end": "09:00", "all_day": false, "max_tasks": 2 }
            ]
        });
        assert!(base.from_global_patch_json(&bad_patch).is_err());
    }

    #[test]
    fn save_then_load_prefers_the_new_file() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let calendar =
            ConcurrencyCalendar::from_toml("interval_secs = 45\ndefault_max_tasks = 7").unwrap();
        // 并发字段落全局层，其余落项目层；两处都写才是「保存」。
        calendar.save_global_in(home.path()).unwrap();
        calendar.save_project(dir.path()).unwrap();

        assert!(dir.path().join("superpowers-kanban.toml").is_file());
        let loaded = ConcurrencyCalendar::load_merged_in(dir.path(), home.path());
        assert_eq!(loaded.interval_secs, 45);
        assert_eq!(loaded.default_max_tasks, 7);
    }

    // --- 全局层 / 项目层的字段归属 ---------------------------------------

    #[test]
    fn the_global_settings_live_under_the_plugin_directory() {
        let home = Path::new("/home/someone");
        assert_eq!(
            crate::layout::global_settings_path_in(home),
            Some(
                Path::new("/home/someone")
                    .join(".yi-agent/plugins/superpowers-kanban/superpowers-kanban.toml")
            ),
            "并发配置必须落在插件自己的全局目录，而不是看板状态目录"
        );
    }

    #[test]
    fn a_project_level_max_tasks_is_ignored_in_favour_of_the_global_one() {
        let home = tempfile::TempDir::new().unwrap();
        let state = tempfile::TempDir::new().unwrap();
        // 项目文件里写 9：老版本会照它起 9 个，现在必须被忽略。
        std::fs::write(
            state.path().join("superpowers-kanban.toml"),
            "default_max_tasks = 9\ninterval_secs = 45\n",
        )
        .unwrap();
        ConcurrencyCalendar {
            default_max_tasks: 2,
            ..Default::default()
        }
        .save_global_in(home.path())
        .unwrap();

        let merged = ConcurrencyCalendar::load_merged_in(state.path(), home.path());
        assert_eq!(merged.default_max_tasks, 2, "并发峰值只认全局层");
        assert_eq!(merged.interval_secs, 45, "节拍仍来自项目层");
    }

    #[test]
    fn a_missing_global_file_falls_back_to_the_builtin_default() {
        let home = tempfile::TempDir::new().unwrap();
        let state = tempfile::TempDir::new().unwrap();
        std::fs::write(
            state.path().join("superpowers-kanban.toml"),
            "default_max_tasks = 9\n",
        )
        .unwrap();

        let merged = ConcurrencyCalendar::load_merged_in(state.path(), home.path());
        assert_eq!(
            merged.default_max_tasks,
            crate::calendar::DEFAULT_MAX_TASKS,
            "没有全局文件时用内置默认，绝不退回项目层的 9"
        );
        assert!(merged.windows.is_empty());
    }

    #[test]
    fn non_concurrency_fields_still_come_from_the_project_file() {
        let home = tempfile::TempDir::new().unwrap();
        let state = tempfile::TempDir::new().unwrap();
        std::fs::write(
            state.path().join("superpowers-kanban.toml"),
            "interval_secs = 45\narchive_grace_hours = 12\ninstance_wait_secs = 7\n",
        )
        .unwrap();
        ConcurrencyCalendar {
            default_max_tasks: 3,
            interval_secs: 999,
            ..Default::default()
        }
        .save_global_in(home.path())
        .unwrap();

        let merged = ConcurrencyCalendar::load_merged_in(state.path(), home.path());
        assert_eq!(merged.interval_secs, 45);
        assert_eq!(merged.archive_grace_hours, 12);
        assert_eq!(merged.instance_wait_secs, 7);
        assert_eq!(merged.default_max_tasks, 3, "并发字段反过来不读项目层");
    }

    #[test]
    fn saving_the_project_level_never_writes_the_concurrency_fields() {
        let state = tempfile::TempDir::new().unwrap();
        let calendar = ConcurrencyCalendar {
            default_max_tasks: 5,
            interval_secs: 45,
            ..Default::default()
        };
        calendar.save_project(state.path()).unwrap();

        let text = std::fs::read_to_string(state.path().join("superpowers-kanban.toml")).unwrap();
        assert!(
            !text.contains("default_max_tasks"),
            "项目层不该写峰值：写了也读不到，只会误导：{text}"
        );
        assert!(!text.contains("window"));
        assert!(text.contains("interval_secs = 45"));
    }

    #[test]
    fn auto_merge_defaults_false_and_roundtrips_toml_and_global_merge() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();

        let default_cal = ConcurrencyCalendar::default();
        assert!(!default_cal.auto_merge);

        let parsed_legacy = ConcurrencyCalendar::from_toml("default_max_tasks = 4\n").unwrap();
        assert!(!parsed_legacy.auto_merge);

        let enabled = ConcurrencyCalendar {
            auto_merge: true,
            ..ConcurrencyCalendar::default()
        };
        let toml_text = enabled.to_toml();
        assert!(toml_text.contains("auto_merge = true"));
        let roundtripped = ConcurrencyCalendar::from_toml(&toml_text).unwrap();
        assert!(roundtripped.auto_merge);
        assert_eq!(roundtripped.settings_json()["auto_merge"], true);

        enabled.save_global_in(&home).unwrap();
        std::fs::write(
            state.join("superpowers-kanban.toml"),
            "interval_secs = 15\nauto_merge = false\n",
        )
        .unwrap();
        let merged = ConcurrencyCalendar::load_merged_in(&state, &home);
        assert!(merged.auto_merge, "auto_merge must come from global layer");
        assert_eq!(merged.interval_secs, 15);
    }

    #[test]
    fn from_global_patch_json_updates_preserves_and_validates_auto_merge() {
        let base = ConcurrencyCalendar {
            auto_merge: true,
            ..ConcurrencyCalendar::default()
        };

        // Omitted auto_merge preserves existing value
        let preserved = base
            .from_global_patch_json(&serde_json::json!({
                "default_max_tasks": 2,
                "windows": []
            }))
            .unwrap();
        assert!(preserved.auto_merge);

        // Explicit `auto_merge: null` also preserves existing value
        let null_preserved = base
            .from_global_patch_json(&serde_json::json!({
                "default_max_tasks": 2,
                "windows": [],
                "auto_merge": null
            }))
            .unwrap();
        assert!(null_preserved.auto_merge);

        // Explicit boolean updates value
        let disabled = base
            .from_global_patch_json(&serde_json::json!({
                "default_max_tasks": 2,
                "windows": [],
                "auto_merge": false
            }))
            .unwrap();
        assert!(!disabled.auto_merge);

        // Non-boolean is rejected
        let err = base
            .from_global_patch_json(&serde_json::json!({
                "default_max_tasks": 2,
                "windows": [],
                "auto_merge": "yes"
            }))
            .unwrap_err();
        assert!(err.to_string().contains("auto_merge must be a boolean"));

        // `from_settings_json` shares the same parser: non-boolean rejected, missing/null -> false
        let settings_err = ConcurrencyCalendar::from_settings_json(&serde_json::json!({
            "default_max_tasks": 2,
            "interval_secs": 10,
            "windows": [],
            "auto_merge": "yes"
        }))
        .unwrap_err();
        assert!(
            settings_err
                .to_string()
                .contains("auto_merge must be a boolean"),
            "{settings_err}"
        );
        let settings_missing = ConcurrencyCalendar::from_settings_json(&serde_json::json!({
            "default_max_tasks": 2,
            "interval_secs": 10,
            "windows": []
        }))
        .unwrap();
        assert!(!settings_missing.auto_merge);
        let settings_null = ConcurrencyCalendar::from_settings_json(&serde_json::json!({
            "default_max_tasks": 2,
            "interval_secs": 10,
            "windows": [],
            "auto_merge": null
        }))
        .unwrap();
        assert!(!settings_null.auto_merge);
    }

    #[test]
    fn from_global_patch_json_supports_partial_field_updates() {
        let base = ConcurrencyCalendar {
            default_max_tasks: 4,
            interval_secs: 30,
            archive_grace_hours: 48,
            instance_wait_secs: 20,
            auto_merge: false,
            windows: vec![ConcurrencyWindow {
                days: vec![
                    Weekday::Mon,
                    Weekday::Tue,
                    Weekday::Wed,
                    Weekday::Thu,
                    Weekday::Fri,
                ],
                start: NaiveTime::MIN,
                end: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                all_day: false,
                max_tasks: 5,
            }],
        };

        // 1. 仅更新 auto_merge，保留 default_max_tasks 与 windows
        let only_auto_merge = base
            .from_global_patch_json(&serde_json::json!({ "auto_merge": true }))
            .unwrap();
        assert!(only_auto_merge.auto_merge);
        assert_eq!(only_auto_merge.default_max_tasks, 4);
        assert_eq!(only_auto_merge.windows.len(), 1);
        assert_eq!(only_auto_merge.interval_secs, 30);

        // 2. 仅更新 default_max_tasks，保留 windows 与 auto_merge
        let only_default = only_auto_merge
            .from_global_patch_json(&serde_json::json!({ "default_max_tasks": 0 }))
            .unwrap();
        assert_eq!(only_default.default_max_tasks, 0);
        assert!(only_default.auto_merge);
        assert_eq!(only_default.windows.len(), 1);

        // 3. 仅更新 windows，保留 default_max_tasks 与 auto_merge
        let only_windows = only_default
            .from_global_patch_json(&serde_json::json!({ "windows": [] }))
            .unwrap();
        assert_eq!(only_windows.default_max_tasks, 0);
        assert!(only_windows.auto_merge);
        assert!(only_windows.windows.is_empty());

        // 4. 显式 null 保留原值；非对象根值与非法类型仍拒绝
        let null_fields = base
            .from_global_patch_json(&serde_json::json!({
                "default_max_tasks": null,
                "windows": null,
                "auto_merge": null
            }))
            .unwrap();
        assert_eq!(null_fields.default_max_tasks, 4);
        assert_eq!(null_fields.windows.len(), 1);
        assert!(!null_fields.auto_merge);

        assert!(
            base.from_global_patch_json(&serde_json::json!(123))
                .is_err()
        );
        assert!(
            base.from_global_patch_json(&serde_json::json!({ "default_max_tasks": -1 }))
                .is_err()
        );
        assert!(
            base.from_global_patch_json(&serde_json::json!({ "windows": "not-an-array" }))
                .is_err()
        );
    }
}
