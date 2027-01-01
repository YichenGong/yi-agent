use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_shell::process::{CommandEvent, TerminatedPayload};

use crate::remote::profile::{
    resolve_server_channel, validate_profile_id, ProfileKey, RemoteServer,
};
use crate::remote::{is_host_key_error, run_remote};

/// `preferences.json` key the sidecar reads its relay URL from. Mirrors
/// `yi_agent_app_server::settings_store::RELAY_URL_KEY`.
const RELAY_URL_KEY: &str = "relay_url";

/// `preferences.json` key for the Dynamic Island toggle. Mirrors
/// `yi_agent_app_server::settings_store::DYNAMIC_ISLAND_KEY`: the frontend
/// writes it through `ui/settings/write`, the shell reads it here at startup
/// to decide whether to pre-create the island window.
const DYNAMIC_ISLAND_KEY: &str = "dynamic_island_enabled";

/// Classification of one line received on the sidecar's stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// Server→client notification (has `method`, no `id`).
    Notification,
    /// Server→client reverse request (has both `method` and `id`).
    ReverseRequest,
    /// Response to a client request (has `id`, no `method`).
    Response,
    /// Not a JSON-RPC frame — drop and log, never crash.
    Garbage,
}

pub fn classify(value: &Value) -> Frame {
    let has_method = value.get("method").is_some();
    let has_id = value.get("id").is_some();
    match (has_method, has_id) {
        (true, true) => Frame::ReverseRequest,
        (true, false) => Frame::Notification,
        (false, true) => Frame::Response,
        (false, false) => Frame::Garbage,
    }
}

/// 安装/传输进度（`app-server://status/<slot>` 的 `progress` 字段）。
///
/// 所有可选字段在缺失时不序列化：前端用「有没有这个键」判断能不能画进度条，
/// 不应该同时处理 `undefined` 与 `null` 两种「没有」。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstallProgress {
    pub transferred_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_per_sec: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// 本地编译阶段的实时说明（当前 crate、已编译 crate 数、耗时）。
    /// 下载/上传阶段为 `None` 且不序列化，老前端不受影响。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 进度节流：高频字节回调会以每块 64 KiB 的频率触发，逐条 `set_state` + emit
/// 会把 IPC 淹没。规则：
/// - 阶段切换总是放行并重置计时；
/// - 无进度数字（`progress: None`）时同阶段只放行一次；
/// - 有进度时按「首帧 / 满 150ms / 百分比前进 >= 1 点 / 传输完成」放行。
/// - 「首帧」指每个阶段的第一条进度帧：即便 `total_bytes` 未知（算不出百分比）
///   也放行，否则 mode / resumed 指示要白等一个 150ms 窗口。
#[derive(Debug, Default)]
pub struct ProgressThrottle {
    last_emit: Option<Instant>,
    last_stage: Option<String>,
    last_percent: Option<u64>,
    /// 当前阶段是否已经放行过进度帧（阶段切换时重置）。
    emitted_progress: bool,
}

const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(150);

impl ProgressThrottle {
    pub fn new() -> Self {
        Self::default()
    }

    /// 以「已经处在 `stage`」初始化：调用方在回调之外已经把初始状态设成了该阶段，
    /// 于是重复的同名阶段事件天然被抑制（不会把已有进度抹成 `None`）。
    pub fn starting_at(stage: &str) -> Self {
        Self {
            last_emit: Some(Instant::now()),
            last_stage: Some(stage.to_string()),
            last_percent: None,
            emitted_progress: false,
        }
    }

    /// 可注入 `now` 的纯计时版本：单测不需要真的 sleep 150ms。
    pub fn should_emit_at(
        &mut self,
        now: Instant,
        stage: &str,
        progress: Option<&InstallProgress>,
    ) -> bool {
        if self.last_stage.as_deref() != Some(stage) {
            self.last_stage = Some(stage.to_string());
            self.last_emit = Some(now);
            self.last_percent = progress.and_then(progress_percent);
            // 阶段切换这一下若本身就带着进度，算作该阶段的首帧进度。
            self.emitted_progress = progress.is_some();
            return true;
        }

        let Some(progress) = progress else {
            return false;
        };

        let percent = progress_percent(progress);
        let completed = progress
            .total_bytes
            .is_some_and(|total| progress.transferred_bytes == total);
        let elapsed = self
            .last_emit
            .is_none_or(|last| now.saturating_duration_since(last) >= PROGRESS_THROTTLE_INTERVAL);
        let advanced = match (self.last_percent, percent) {
            (Some(last), Some(current)) => current >= last.saturating_add(1),
            (None, Some(_)) => true,
            _ => false,
        };

        if !self.emitted_progress || completed || elapsed || advanced {
            self.last_emit = Some(now);
            self.last_percent = percent;
            self.emitted_progress = true;
            true
        } else {
            false
        }
    }

    pub fn should_emit(&mut self, stage: &str, progress: Option<&InstallProgress>) -> bool {
        self.should_emit_at(Instant::now(), stage, progress)
    }
}

fn progress_percent(progress: &InstallProgress) -> Option<u64> {
    match progress.total_bytes {
        Some(total) if total > 0 => Some(
            progress
                .transferred_bytes
                .saturating_mul(100)
                .checked_div(total)
                .unwrap_or(0)
                .min(100),
        ),
        _ => None,
    }
}

/// 一个槽位的真实连接状态。
///
/// 以前这里只有一个「单元格里有没有子进程」的粗判据，于是「ssh 已起、还没收到
/// 任何协议帧」被当成 `connected`——UI 会显示已连上，随后所有 RPC 超时。真实的
/// 分档必须是：`Disconnected → Installing → Connecting → Connected`，且
/// `Connected` 只由**第一帧合法 JSON-RPC** 触发。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotState {
    Disconnected,
    /// 安装中。`stage` 是 `probing` / `downloading` / `uploading` / `unpacking`。
    Installing {
        stage: String,
        progress: Option<InstallProgress>,
    },
    /// 进程已起，尚未收到任何协议帧。
    Connecting,
    /// 已收到第一帧协议帧。
    Connected,
}

impl SlotState {
    /// 状态字符串是**外部契约**（前端按字符串匹配，见 CONTRACTS.md）。
    fn as_str(&self) -> &'static str {
        match self {
            SlotState::Disconnected => "disconnected",
            SlotState::Installing { .. } => "installing",
            SlotState::Connecting => "connecting",
            SlotState::Connected => "connected",
        }
    }

    fn stage(&self) -> Option<&str> {
        match self {
            SlotState::Installing { stage, .. } => Some(stage.as_str()),
            _ => None,
        }
    }

    fn progress(&self) -> Option<&InstallProgress> {
        match self {
            SlotState::Installing { progress, .. } => progress.as_ref(),
            _ => None,
        }
    }
}

/// `app-server://status/<slot>` 的载荷。
///
/// 字段名是 camelCase：前端直接读 `errorCode` / `stage`。可选字段缺失时**不
/// 序列化**，避免前端拿到 `undefined` 与 `null` 两种「没有」。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct StatusPayload {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<InstallProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
    /// 本次 ssh 实际拉起的远端二进制版本。
    ///
    /// 与 `remote.json` 里的目标版本（`binary_version` / 默认版本）分开：
    /// 用户改了目标版本但还没重连时，两者会不一致，设置页据此提示「重连并切换」。
    #[serde(skip_serializing_if = "Option::is_none")]
    running_version: Option<String>,
}

/// 纯构造：状态映射错了会在单测里直接暴露，而不是等前端显示错。
fn status_payload(
    state: &SlotState,
    reason: Option<String>,
    error_code: Option<String>,
    running_version: Option<String>,
) -> StatusPayload {
    StatusPayload {
        state: state.as_str(),
        stage: state.stage().map(str::to_string),
        progress: state.progress().cloned(),
        reason,
        error_code,
        running_version,
    }
}

/// Owns every spawned `app-server` child process, one per slot.
///
/// **锁的粒度是刻意的**：外层锁只保护"查表"，每个槽位有自己的内层锁。写 pipe
/// 是同步 IO（`SidecarChild::write_stdin` → `write_all`），远端链路一旦积压就会阻塞；
/// 若共用一把锁，一个卡住的远端会让所有槽位（含本地）的 RPC 全部卡死，表现为
/// 「整个 App 卡死」（spec §4.6 障碍三）。
pub struct Sidecar {
    slots: Mutex<HashMap<ProfileKey, Arc<Mutex<Option<SidecarChild>>>>>,
    /// 用户**希望**连着的槽位。
    ///
    /// 监督循环靠它区分「进程意外退出，应当重连」与「用户点了断开，应当安静
    /// 地待着」。没有这一层，`remote_disconnect` 杀掉进程后监督循环会立刻
    /// 重新拉起，按钮看起来完全无效。
    desired: Mutex<std::collections::HashSet<ProfileKey>>,
    /// 每个远端槽位最近一次失败原因。
    ///
    /// 只存**最后一次**：设置页要回答的是「现在为什么没连上」，历史原因对用户
    /// 没有可操作性。成功起进程时清空——留着一条旧错误会让界面在已连上时仍
    /// 显示红字。
    last_errors: Mutex<HashMap<ProfileKey, String>>,
    /// 每个槽位最近一次的错误码（机读）。现有取值：`host_key_untrusted`、
    /// `remote_binary_missing`。
    ///
    /// 与 `last_errors` 分开：`last_errors` 是给人看的一句话，这是给前端做分支
    /// 判断的枚举值。混在一起会让前端去匹配自然语言。
    error_codes: Mutex<HashMap<ProfileKey, String>>,
    /// 槽位状态。`remote_status` 与 `set_state` 的唯一真源。
    ///
    /// 与槽位句柄分开：句柄只回答「有没有子进程」，「进程起了但还没握手」与
    /// 「真的连上了」必须能区分。
    states: Mutex<HashMap<ProfileKey, SlotState>>,
    /// 每个远端槽位**实际拉起**的二进制版本。
    ///
    /// `remote.json` 里的是「用户希望跑的版本」，这里是「这次 ssh 真的跑起来的
    /// 版本」：改了配置但没重连时两者不同，设置页要靠这个差值给出「重连并切换」
    /// 引导。断开 / 安装中会被清空（那时没有进程在跑）。
    running_versions: Mutex<HashMap<ProfileKey, String>>,
    /// 每个槽位当前活跃监督循环的代数（单调递增）。
    ///
    /// `spawn` 每次为同一槽位启动新的监督循环都会递增该值并杀掉旧进程；旧循环
    /// 在每轮检查与子进程退出后核对自己的代数——若已过期则立刻静默退出，绝不
    /// 动新循环的句柄或状态，避免重复点击「连接」造成双监督循环互踩或孤儿 ssh。
    generations: Mutex<HashMap<ProfileKey, u64>>,

    /// 下一次拉起远端槽位时要带 `--replace` 的槽位。
    ///
    /// 只在「用户强制重装」（`remote_connect(force_reinstall: true)`）时写入，
    /// 由 `spawn_remote_once` **取走一次**（`take`）：强制重装后第一次 `attach`
    /// 必须换掉远端跑着的旧常驻进程，而此后监督循环的自动重连必须回到不带
    /// `--replace`——一次网络闪断不该重启一个本来健康的常驻进程。
    pending_replace: Mutex<std::collections::HashSet<ProfileKey>>,

    /// 正在退出。
    ///
    /// 与 `desired` 不同：`desired` 是「用户希望连着」，用户随时可以重新打开；
    /// 这里一旦置位就不可撤销。App 退出时 `kill_all_slots` 会终止 sidecar，而
    /// 监督循环每次重试前都会先看这一位，所以一个正在被杀掉的进程不会在退出
    /// 途中被重新拉起。
    shutting_down: std::sync::atomic::AtomicBool,
}

impl Sidecar {
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            // 本地槽位从构造那一刻起就是 desired：它是内建的、常驻的，
            // 没有任何「用户点了连接」的动作会去标记它。留空会让 `setup`
            // 里的监督循环第一轮就退出，侧车永远起不来。
            desired: Mutex::new(std::collections::HashSet::from([ProfileKey::Local])),
            last_errors: Mutex::new(HashMap::new()),
            error_codes: Mutex::new(HashMap::new()),
            states: Mutex::new(HashMap::new()),
            running_versions: Mutex::new(HashMap::new()),
            generations: Mutex::new(HashMap::new()),
            pending_replace: Mutex::new(std::collections::HashSet::new()),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 取某槽位的句柄，未登记时返回带槽位名的错误。
    fn slot_cell(&self, slot: &ProfileKey) -> Result<Arc<Mutex<Option<SidecarChild>>>, String> {
        self.slot(slot)
            .ok_or_else(|| format!("sidecar not running for slot `{}`", slot.as_str()))
    }

    /// 取某槽位的锁，不创建。外层锁在这里**立刻释放**。
    fn slot(&self, key: &ProfileKey) -> Option<Arc<Mutex<Option<SidecarChild>>>> {
        self.slots
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned())
    }

    /// 登记一个槽位（覆盖旧句柄）。
    fn set_slot(&self, key: ProfileKey, child: Arc<Mutex<Option<SidecarChild>>>) {
        if let Ok(mut guard) = self.slots.lock() {
            guard.insert(key, child);
        }
    }

    /// 所有已登记的槽位键。
    fn keys(&self) -> Vec<ProfileKey> {
        match self.slots.lock() {
            Ok(guard) => guard.keys().cloned().collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 某槽位的粗粒度状态。只用于 UI 展示与 `remote/relayTargets` 的 `available`。
    /// 记下最近一次失败原因（覆盖旧值）。
    fn note_error(&self, key: &ProfileKey, error: impl Into<String>) {
        if let Ok(mut guard) = self.last_errors.lock() {
            guard.insert(key.clone(), error.into());
        }
    }

    /// 起进程成功、或用户主动断开时清掉错误。
    fn clear_error(&self, key: &ProfileKey) {
        if let Ok(mut guard) = self.last_errors.lock() {
            guard.remove(key);
        }
        self.clear_error_code(key);
    }

    fn last_error(&self, key: &ProfileKey) -> Option<String> {
        self.last_errors
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned())
    }

    fn note_error_code(&self, key: &ProfileKey, code: &str) {
        if let Ok(mut guard) = self.error_codes.lock() {
            guard.insert(key.clone(), code.to_string());
        }
    }

    fn clear_error_code(&self, key: &ProfileKey) {
        if let Ok(mut guard) = self.error_codes.lock() {
            guard.remove(key);
        }
    }

    fn error_code(&self, key: &ProfileKey) -> Option<String> {
        self.error_codes
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned())
    }

    /// 记下某槽位这次拉起的二进制版本（`spawn_remote_once` 在起 ssh 前写入）。
    fn set_running_version(&self, key: &ProfileKey, version: String) {
        if let Ok(mut guard) = self.running_versions.lock() {
            guard.insert(key.clone(), version);
        }
    }

    /// 槽位没有进程在跑了（断开 / 安装中）：忘掉上一个运行版本。
    fn clear_running_version(&self, key: &ProfileKey) {
        if let Ok(mut guard) = self.running_versions.lock() {
            guard.remove(key);
        }
    }

    fn running_version(&self, key: &ProfileKey) -> Option<String> {
        self.running_versions
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned())
    }

    /// 当前状态。未登记的槽位就是 `Disconnected`——没有进程，也没有安装在进行。
    fn state_of(&self, key: &ProfileKey) -> SlotState {
        self.states
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned())
            .unwrap_or(SlotState::Disconnected)
    }

    fn store_state(&self, key: &ProfileKey, state: SlotState) {
        if let Ok(mut guard) = self.states.lock() {
            guard.insert(key.clone(), state);
        }
    }

    /// 有状态记录的槽位键。`remote_status` 用它补齐「有红字但没有句柄」的槽位。
    fn known_state_keys(&self) -> Vec<ProfileKey> {
        match self.states.lock() {
            Ok(guard) => guard.keys().cloned().collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 统一的状态迁移入口：更新内存 + 推送 `app-server://status/<slot>`。
    ///
    /// 所有迁移都必须走这里。分散地 `emit` 会让「内存说什么」与「UI 看到什么」
    /// 在某个分支上悄悄分叉，而这类分叉只能靠用户报告「界面显示已连上但没反应」
    /// 才发现。
    fn set_state<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        key: &ProfileKey,
        state: SlotState,
        reason: Option<String>,
        error_code: Option<String>,
    ) {
        self.store_state(key, state.clone());
        match &error_code {
            Some(code) => self.note_error_code(key, code),
            None => self.clear_error_code(key),
        }
        if let Some(reason) = &reason {
            self.note_error(key, reason.clone());
        }
        // 没有进程在跑的状态下不该报运行版本：断开 / 安装中一律清掉旧值，
        // 免得设置页在已断开时仍显示「运行中 0.1.31」。
        let running_version = match &state {
            SlotState::Disconnected | SlotState::Installing { .. } => {
                self.clear_running_version(key);
                None
            }
            SlotState::Connecting | SlotState::Connected => self.running_version(key),
        };
        let payload = status_payload(&state, reason, error_code, running_version);
        emit_with_log(app, &event_name(EventKind::Status, key), payload);
    }
}

impl Sidecar {
    /// 递增槽位的监督循环代数并返回新代数。
    fn bump_generation(&self, key: &ProfileKey) -> u64 {
        if let Ok(mut guard) = self.generations.lock() {
            let entry = guard.entry(key.clone()).or_insert(0);
            *entry = entry.wrapping_add(1);
            *entry
        } else {
            0
        }
    }

    /// 校验给定的代数是否仍是该槽位当前的监督循环。
    fn is_current_generation(&self, key: &ProfileKey, generation: u64) -> bool {
        self.generations
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).copied())
            .map(|current| current == generation)
            .unwrap_or(false)
    }

    /// 标记为「用户希望连着」。
    fn mark_desired(&self, key: &ProfileKey) {
        if let Ok(mut guard) = self.desired.lock() {
            guard.insert(key.clone());
        }
    }

    /// 当前被标记为「希望连着」的全部槽位键。
    fn desired_keys(&self) -> Vec<ProfileKey> {
        match self.desired.lock() {
            Ok(guard) => guard.iter().cloned().collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 是否仍然希望连着。监督循环每次重试前都问一次。
    fn is_desired(&self, key: &ProfileKey) -> bool {
        self.desired
            .lock()
            .map(|guard| guard.contains(key))
            .unwrap_or(false)
    }

    /// 撤销「希望连着」并返回它此前是否存在过。
    fn unmark_desired(&self, key: &ProfileKey) -> bool {
        self.desired
            .lock()
            .map(|mut guard| guard.remove(key))
            .unwrap_or(false)
    }

    /// 标下「这个槽位下一次拉起要带 `--replace`」（强制重装后调用一次）。
    fn mark_pending_replace(&self, key: &ProfileKey) {
        if let Ok(mut guard) = self.pending_replace.lock() {
            guard.insert(key.clone());
        }
    }

    /// 取走该槽位的 `--replace` 意图。**只能取一次**：取到即清空，监督循环的后续
    /// 重连因此自动回到「不替换」。
    fn take_pending_replace(&self, key: &ProfileKey) -> bool {
        self.pending_replace
            .lock()
            .map(|mut guard| guard.remove(key))
            .unwrap_or(false)
    }

    /// 是否已经开始退出。监督循环每次重试前都问一次。
    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 摘掉槽位登记（连同内层句柄一起）。
    fn remove_slot(&self, key: &ProfileKey) {
        if let Ok(mut guard) = self.slots.lock() {
            guard.remove(key);
        }
    }
}

/// 事件名契约的唯一来源：`desktop/bridge-events.json`。
///
/// 前端 `slots.ts` 从同一个 JSON 派生 `LOCAL_SLOT` / `EventKind` / `eventName`；
/// 这里的常量必须与它逐字一致，由单测
/// [`tests::bridge_event_constants_match_shared_json_contract`] 钉住。改契约时
/// 只改 JSON 一处，两边都会在编译/测试阶段对不上而报错。
const EVENT_SCHEME: &str = "app-server://";
const LOCAL_SLOT: &str = "local";

/// 桥接收到的三种帧各自对应一条前端事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum EventKind {
    Message,
    Request,
    Status,
}

impl EventKind {
    fn as_str(self) -> &'static str {
        match self {
            EventKind::Message => "message",
            EventKind::Request => "request",
            EventKind::Status => "status",
        }
    }
}

/// 事件名格式的唯一来源：`app-server://{kind}/{slot}`。
fn event_name(kind: EventKind, slot: &ProfileKey) -> String {
    format!("{EVENT_SCHEME}{}/{}", kind.as_str(), slot.as_str())
}

/// 前端的槽位标识 → `ProfileKey`。`"local"` 是保留字。
fn slot_key(raw: &str) -> ProfileKey {
    if raw == LOCAL_SLOT {
        ProfileKey::Local
    } else {
        ProfileKey::Remote(raw.to_string())
    }
}

/// 在 blocking 线程池内把已编码的字节写进槽位 stdin（只在非 async 上下文调用）。
///
/// 与 [`write_line_async`] 共用同一把槽位锁与同一条"槽位必须有活进程"的判定：
/// 取锁与 `child.write` 都在这里，调用方负责把它放进 `spawn_blocking`。
fn write_child_locked(
    cell: &Arc<Mutex<Option<SidecarChild>>>,
    slot: &ProfileKey,
    buf: &[u8],
) -> Result<(), String> {
    let mut guard = cell.lock().map_err(|e| e.to_string())?;
    let child = guard
        .as_mut()
        .ok_or_else(|| format!("sidecar not running for slot `{}`", slot.as_str()))?;
    child.write_stdin(buf).map_err(|e| e.to_string())
}

/// 把一条 JSON-RPC 帧异步写入槽位 stdin。
///
/// 序列化在调用线程完成（轻量 CPU 活），真正的阻塞 IO——取槽位锁 +
/// `child.write`——交给 tokio blocking 线程池，主线程（`WKURLSchemeHandler`
/// 调用栈）不再被远端 SSH 管道背压拖住。写顺序仍由每槽位的 `Mutex` 串行保护：
/// 同一槽位的并发帧不会字节交错。
async fn write_line_async(
    state: &Sidecar,
    slot: &ProfileKey,
    value: &serde_json::Value,
) -> Result<(), String> {
    let mut buf = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    buf.push(b'\n');

    // 外层表锁只持极短时间；只把槽位 `Arc` 交给 blocking 线程。
    let cell = state.slot_cell(slot)?;
    let slot_name = slot.as_str().to_string();
    let key = slot.clone();
    tokio::task::spawn_blocking(move || write_child_locked(&cell, &key, &buf))
        .await
        .map_err(|e| format!("write task failed (slot `{slot_name}`): {e}"))?
}

/// Frontend → sidecar: write one JSON-RPC request line.
#[tauri::command]
pub async fn rpc(
    state: State<'_, Sidecar>,
    slot: String,
    id: u64,
    method: String,
    params: serde_json::Value,
) -> Result<(), String> {
    let key = slot_key(&slot);
    write_line_async(
        &state,
        &key,
        &serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
    )
    .await
}

/// Frontend → sidecar: reply to a reverse request (permission approval).
#[tauri::command]
pub async fn rpc_respond(
    state: State<'_, Sidecar>,
    slot: String,
    id: String,
    result: serde_json::Value,
) -> Result<(), String> {
    let key = slot_key(&slot);
    write_line_async(
        &state,
        &key,
        &serde_json::json!({"jsonrpc":"2.0","id":id,"result":result}),
    )
    .await
}

/// How long to wait before respawning a sidecar that exited, given how many
/// times in a row it has already exited.
///
/// The first failure restarts promptly — one editor `save` can take the daemon
/// down and the user should not notice. Repeated exits back off exponentially
/// (capped) so a sidecar that cannot even start does not spin the CPU; the app
/// keeps retrying forever because a transient cause (a still-closing socket, a
/// temporary disk issue) resolves on its own and a permanent one should surface
/// as a visible, retried error rather than a dead app.
#[cfg(test)]
fn next_restart_delay(consecutive_restarts: u32) -> Duration {
    next_restart_delay_for(&ProfileKey::Local, consecutive_restarts)
}

/// 按槽位区分的退避。
///
/// 本地保持原样（200ms → 5s）：同机进程崩溃多半瞬时。
/// 远端上限抬到 60s（spec §4.3）：失败原因通常是网络断/服务器关机/VPN 掉线，
/// 会持续数分钟到数小时，5s 一次的 ssh 只是给服务器制造无意义的认证请求。
fn next_restart_delay_for(slot: &ProfileKey, consecutive_restarts: u32) -> Duration {
    const BASE_MS: u64 = 200;
    let cap_ms: u64 = match slot {
        ProfileKey::Local => 5_000,
        ProfileKey::Remote(_) => 60_000,
    };
    let shift = consecutive_restarts.min(16);
    let ms = (BASE_MS << shift).min(cap_ms);
    Duration::from_millis(ms)
}

/// Whether the supervisor should (re)start this slot right now.
///
/// Extracted from the loop so the two stop conditions are testable without a
/// real `AppHandle`: a sidecar crash is only allowed to become a respawn while
/// the slot is still wanted *and* the App is not quitting. Checking quitting
/// first is what stops a crash during quit from resurrecting a sidecar that the
/// quit path is in the middle of terminating.
fn should_respawn(state: &Sidecar, key: &ProfileKey) -> bool {
    !state.is_shutting_down() && state.is_desired(key)
}

/// 单次尝试保留的 SSH stderr 上限。
///
/// 只留**尾部**：真正的原因（`Host key verification failed`、`Permission denied`）
/// 总在最后几行，而 ssh 可能在前面刷上百行 `Warning: Permanently added ...`。
const STDERR_TAIL_LIMIT: usize = 4096;

/// 保留缓冲区尾部；按字符边界截断，避免把多字节字符切成两半。
fn append_tail(buffer: &mut String, chunk: &str) {
    buffer.push_str(chunk);
    if buffer.len() > STDERR_TAIL_LIMIT {
        let excess = buffer.len() - STDERR_TAIL_LIMIT;
        let cut = buffer
            .char_indices()
            .map(|(index, _)| index)
            .find(|index| *index >= excess)
            .unwrap_or(buffer.len());
        buffer.drain(..cut);
    }
}

/// 远端槽位在「从未连上就退出」时的判定结果。
///
/// 抽成纯函数：重试策略是这一层最容易出错、也最难端到端验证的部分
/// （要真的伪造一台主机指纹变了/没变的服务器）。
#[derive(Debug, PartialEq, Eq)]
enum ExitVerdict {
    /// 主机指纹未信任：立即停手，等用户点「信任此主机」。
    HostKeyUntrusted,
    /// 远端 `yi-agent` 不支持 `app-server attach`（旧版本或同号旧包）：确定性不兼容，立即停手。
    ProtocolIncompatible,
    /// 远端 `yi-agent` 二进制不见了（退出码 127 / 找不到文件）：可以自愈一次。
    BinaryMissing,
    /// 其它失败：照常退避重试，直到 5 次用尽。
    Retry,
}

/// 文本是否在说「远端那份二进制压根没有 `app-server attach`」。
///
/// 两种来源都要认：
/// - 我们自己拼的探针拒绝文案（[`ensure_installed`] 里的
///   `does not support \`app-server attach\``），走 `classify_connect_error`；
/// - clap 的用法报错（`unexpected argument 'attach'` / `unrecognized subcommand
///   'attach'`），走运行期退出码分类。
fn is_protocol_incompatible_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("does not support `app-server attach`")
        || lower.contains("does not support app-server attach")
    {
        return true;
    }
    lower.contains("attach")
        && (lower.contains("unexpected argument") || lower.contains("unrecognized subcommand"))
}

/// 把连接/安装失败的错误文本映射成前端认的机器可读 `errorCode`。
///
/// 每个失败都必须有码：前端的 `toneOfStatusRow` 只有在 `errorCode` 非空时才把
/// 状态行画成「错误」，否则一次确定的失败看起来只是「离线」。
fn classify_connect_error(error: &str) -> &'static str {
    if is_host_key_error(error) {
        "host_key_untrusted"
    } else if is_protocol_incompatible_error(error) {
        "remote_protocol_incompatible"
    } else {
        "connect_failed"
    }
}

/// stderr 是否在说「远端二进制不见了」。
///
/// 只认同时提到 `yi-agent` 与缺失词，避免把一般的「命令找不到」误判成缺失
/// （`ssh: ... not found` 之类的主机名解析失败不该触发重装）。
fn is_binary_missing_error(stderr_tail: &str) -> bool {
    let lower = stderr_tail.to_ascii_lowercase();
    let mentions_bin = lower.contains("yi-agent") || lower.contains(".yi-agent/bin");
    let mentions_missing =
        lower.contains("no such file or directory") || lower.contains("not found");
    mentions_bin && mentions_missing
}

/// 结合子进程退出码判定「这次退出该怎么办」。
///
/// 优先级：主机指纹未信任 > 协议不兼容 > 二进制缺失 > 重试。指纹问题必须原样报给
/// 用户，不能被自愈吞掉；`attach` 子命令被 clap 拒掉是确定性不兼容，重试 5 次
/// 只会让「正在连接」多挂半分钟；退出码 127（shell 的 command not found）单独
/// 足够定案，因为远端命令本身就是一条 `exec yi-agent`，127 只可能来自找不到它。
fn classify_exit_with_code(exit_code: Option<i32>, stderr_tail: &str) -> ExitVerdict {
    if is_host_key_error(stderr_tail) {
        ExitVerdict::HostKeyUntrusted
    } else if is_protocol_incompatible_error(stderr_tail) {
        ExitVerdict::ProtocolIncompatible
    } else if exit_code == Some(127) || is_binary_missing_error(stderr_tail) {
        ExitVerdict::BinaryMissing
    } else {
        ExitVerdict::Retry
    }
}

/// Spawn the sidecar, forward its stdout frames as Tauri events, and respawn it
/// whenever it exits.
///
/// The desktop app is only useful while its sidecar is alive: without a live
/// `yi-agent app-server` every RPC fails (the frontend surfaces `broken pipe`
/// when writing to the dead process's stdin). So the sidecar is supervised here
/// rather than spawned once — an unexpected exit is restarted with backoff and
/// announced on `app-server://status` so the UI can reconnect.
pub fn spawn(app: &AppHandle, key: ProfileKey) -> Result<(), String> {
    // 同一槽位重新 spawn（例如重复点「连接」或安装后接管）时，递增代数并杀掉
    // 旧子进程：旧监督循环醒来后看到代数过期会静默退出，不会覆盖新子进程句柄。
    let my_gen = app.state::<Sidecar>().bump_generation(&key);
    kill_sidecar(app, &key);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut consecutive_restarts: u32 = 0;
        // 远端二进制缺失的自愈只做一次：自愈后仍然缺失（或自愈本身失败）就停手，
        // 免得 ssh 退避重试在「二进制被人删了」这种确定性故障上空转 5 轮。
        // 每次真的连上过都会复位（见下面的 `reached_connected` 分支）。
        let mut self_healed_binary = false;
        loop {
            let state = app.state::<Sidecar>();
            if !state.is_current_generation(&key, my_gen) {
                eprintln!(
                    "[{}] superseded by newer supervisor; stopping",
                    key.as_str()
                );
                return;
            }
            if !should_respawn(&state, &key) {
                eprintln!("[{}] no longer desired; supervisor stops", key.as_str());
                return;
            }
            // `tauri::State` is a handle, not a lock guard: dropping it releases
            // nothing, so the borrow ends here instead of pretending to unlock.
            let _ = &state;
            // 每次尝试独立记账：上一轮的原因不能解释这一轮的退出。
            let mut stderr_buf = String::new();
            let mut reached_connected = false;
            // 这次子进程的退出码：127 = 远端 shell 找不到那条 `exec yi-agent`
            // 命令，是「二进制被外部清掉」最硬的信号（stderr 可能被 ssh 的
            // 诊断信息挤掉，退出码不会）。
            let mut last_exit_code: Option<i32> = None;
            match spawn_once(&app, &key) {
                Ok(mut rx) => {
                    // 本轮尝试的起点：远端握手期限从这里起算。放在这里而不是
                    // `spawn_once` 之前——`Ok(rx)` 只说明 ssh 起来了，之前的时间
                    // 不算握手。
                    let attempt_started_at = tokio::time::Instant::now();
                    // `Ok(rx)` only means `ssh` was spawned; it says nothing about
                    // reaching the host. A dead host still spawns successfully and
                    // then exits, so resetting here would make the 5-attempt cap
                    // unreachable and retry forever. The counter is reset after the
                    // loop, only when a frame actually arrived (`reached_connected`).
                    // 起来过就不再显示上一次的原因：设置页的红字要回答「现在
                    // 为什么没连上」，进程已经在跑时答案是「没有」。
                    app.state::<Sidecar>().clear_error(&key);
                    // 流式通知先缓冲到 16ms 窗口/上限再一次性投递；空闲时（缓冲为空）
                    // 不挂定时器，监督循环只在 `rx.recv()` 上等待，零额外唤醒。
                    let mut batcher = StdoutBatcher::new();
                    let mut batch_deadline: Option<tokio::time::Instant> = None;
                    loop {
                        if !app.state::<Sidecar>().is_current_generation(&key, my_gen) {
                            return;
                        }
                        let deadline =
                            if batcher.is_empty() {
                                batch_deadline = None;
                                None
                            } else {
                                Some(*batch_deadline.get_or_insert_with(|| {
                                    tokio::time::Instant::now() + BATCH_WINDOW
                                }))
                            };
                        // 定时分支只在有缓冲时才会就绪；空闲时 `await_batch_deadline(None)`
                        // 是 `pending()`，不创建任何定时器。
                        //
                        // 握手期限**每轮重算**：一旦收到首帧合法 JSON-RPC
                        // （`reached_connected` 翻真）期限就变成 `None`，否则一条
                        // 正常的远端连接会在 30 秒后被自己的握手定时器掐死。
                        let handshake_deadline = remote_handshake_deadline(
                            &key,
                            reached_connected,
                            attempt_started_at,
                            REMOTE_HANDSHAKE_TIMEOUT,
                        );
                        let next = tokio::select! {
                            event = rx.recv() => Next::Event(event),
                            _ = await_batch_deadline(deadline) => Next::WindowElapsed,
                            _ = await_batch_deadline(handshake_deadline) => Next::HandshakeTimeout,
                        };
                        // 被新一轮 `spawn` 接管的旧监督循环，任何事件（包括旧子进程
                        // 的 `Terminated` / 尾巴 stdout）都不能再处理，否则会给新
                        // 进程发假的 `exited` 或把新状态提前置成 `Connected`。
                        if !app.state::<Sidecar>().is_current_generation(&key, my_gen) {
                            return;
                        }
                        match next {
                            Next::WindowElapsed => {
                                flush_buffered(&app, &key, &mut batcher);
                                continue;
                            }
                            Next::HandshakeTimeout => {
                                // 远端既不吐帧也不退出（跳板机黑洞、远端 daemon 挂死）：
                                // 杀子进程并跳出内层循环，交给下面的重试/放弃机制处理，
                                // 否则槽位会永远停在 `Connecting`。
                                flush_buffered(&app, &key, &mut batcher);
                                append_tail(
                                    &mut stderr_buf,
                                    "remote handshake timed out waiting for app-server response",
                                );
                                eprintln!(
                                    "[{}] remote handshake timed out after {}s; killing ssh",
                                    key.as_str(),
                                    REMOTE_HANDSHAKE_TIMEOUT.as_secs()
                                );
                                kill_sidecar(&app, &key);
                                break;
                            }
                            Next::Event(Some(CommandEvent::Stdout(bytes))) => {
                                if forward_stdout(&app, &key, &bytes, &mut batcher) {
                                    reached_connected = true;
                                }
                            }
                            Next::Event(Some(CommandEvent::Stderr(bytes))) => {
                                let text = String::from_utf8_lossy(&bytes);
                                eprintln!("[{}] {text}", key.as_str());
                                append_tail(&mut stderr_buf, &text);
                            }
                            Next::Event(Some(CommandEvent::Terminated(payload))) => {
                                // 终止前先把缓冲里还没发的帧排空，保证不丢尾帧。
                                flush_buffered(&app, &key, &mut batcher);
                                last_exit_code = payload.code;
                                // 本地槽位保留历史上的 `exited` 语义：前端靠它
                                // 判定「宿主没了，需要重新握手」。远端槽位改由
                                // 下面的 set_state 统一给出 `disconnected`，
                                // 免得 UI 同时处理两种「断了」的表示。
                                if matches!(key, ProfileKey::Local) {
                                    emit_with_log(
                                        &app,
                                        &event_name(EventKind::Status, &key),
                                        serde_json::json!({"state":"exited","code":payload.code}),
                                    );
                                }
                            }
                            Next::Event(Some(_)) => {}
                            Next::Event(None) => {
                                // 事件流关闭：同样先排空缓冲再走清理流程。
                                flush_buffered(&app, &key, &mut batcher);
                                break;
                            }
                        }
                    }
                    // 若在等待期间已被新一轮 spawn 接管，绝不能 clear_child 或改状态，
                    // 否则会把新监督循环刚建好的子进程句柄和 Connected 状态清掉。
                    if !app.state::<Sidecar>().is_current_generation(&key, my_gen) {
                        return;
                    }
                    // The event stream closed: the process is gone. Drop the
                    // stale handle so `rpc` reports "sidecar not running" rather
                    // than writing into a dead pipe while we restart.
                    clear_child(&app, &key);

                    // 远端：从未连上就退出，且 stderr 里有内容时，把尾部原样交给
                    // UI。用户能看到的 `ssh: Could not resolve hostname ...` 比
                    // 一句「连接失败」有用得多。
                    let tail = stderr_buf.trim().to_string();
                    if matches!(key, ProfileKey::Remote(_)) && reached_connected {
                        // 已经连上的远端掉线：立刻置 `Disconnected`。不置的话，
                        // 状态表会一直停在 `Connected`，UI 在整个退避窗口（最长
                        // 60s）里都显示「已连接」而实际什么都没有。
                        app.state::<Sidecar>().set_state(
                            &app,
                            &key,
                            SlotState::Disconnected,
                            Some("connection lost".to_string()),
                            None,
                        );
                    }
                    if matches!(key, ProfileKey::Remote(_)) && !reached_connected {
                        if !tail.is_empty() {
                            app.state::<Sidecar>().note_error(&key, tail.clone());
                        }
                        match classify_exit_with_code(last_exit_code, &tail) {
                            ExitVerdict::HostKeyUntrusted => {
                                // 指纹没被信任时重试 5 次只是白撞同一面墙，而且每次
                                // 都让用户多等一轮退避。立刻停手并给出可操作的码。
                                let state = app.state::<Sidecar>();
                                state.set_state(
                                    &app,
                                    &key,
                                    SlotState::Disconnected,
                                    Some(tail),
                                    Some("host_key_untrusted".to_string()),
                                );
                                state.unmark_desired(&key);
                                eprintln!(
                                    "[{}] host key not trusted; stopping retries",
                                    key.as_str()
                                );
                                return;
                            }
                            ExitVerdict::ProtocolIncompatible => {
                                // 远端那份二进制没有 `app-server attach`（版本太老或
                                // 同号旧包）：确定性不兼容，退避重试只是让「正在连接」
                                // 多挂半分钟。立刻停手并给出可操作的码。
                                let reason = if tail.is_empty() {
                                    "remote yi-agent binary does not support `app-server attach`"
                                        .to_string()
                                } else {
                                    tail
                                };
                                let state = app.state::<Sidecar>();
                                state.set_state(
                                    &app,
                                    &key,
                                    SlotState::Disconnected,
                                    Some(reason),
                                    Some("remote_protocol_incompatible".to_string()),
                                );
                                state.unmark_desired(&key);
                                eprintln!(
                                    "[{}] remote binary does not support app-server attach; stopping retries",
                                    key.as_str()
                                );
                                return;
                            }
                            ExitVerdict::BinaryMissing if !self_healed_binary => {
                                // 远端二进制被外部清掉了（换容器、手工清理、升级中断）：
                                // 先自己装一次再重连，不让用户看到一轮无意义的退避。
                                self_healed_binary = true;
                                app.state::<Sidecar>().set_state(
                                    &app,
                                    &key,
                                    SlotState::Installing {
                                        stage: "probing".to_string(),
                                        progress: None,
                                    },
                                    None,
                                    None,
                                );
                                let heal_handle = app.clone();
                                let heal_key = key.clone();
                                let heal_outcome = tauri::async_runtime::spawn_blocking(
                                    move || -> Result<(), EnsureInstallError> {
                                        let home = instance_home().ok_or_else(|| {
                                            EnsureInstallError::Other(
                                                "home directory is unavailable".to_string(),
                                            )
                                        })?;
                                        let config_path = remote_config_path();
                                        let config = crate::remote::config::load(&config_path);
                                        let server_id = match &heal_key {
                                            ProfileKey::Remote(id) => id.clone(),
                                            ProfileKey::Local => {
                                                return Err(EnsureInstallError::Other(
                                                    "only remote slots can self-heal".to_string(),
                                                ))
                                            }
                                        };
                                        let server = config
                                            .servers
                                            .iter()
                                            .find(|server| server.id == server_id)
                                            .ok_or_else(|| {
                                                EnsureInstallError::Other(format!(
                                                    "unknown remote server `{server_id}`"
                                                ))
                                            })?;
                                        let channel = resolve_server_channel(
                                            server.binary_version.as_deref(),
                                        );
                                        let progress = install_progress_reporter(
                                            heal_handle,
                                            heal_key,
                                            Some(my_gen),
                                        );
                                        let outcome = ensure_installed(
                                            server, &home, &channel, None, false, &progress,
                                        );
                                        if let Ok(Some(target)) = &outcome {
                                            if server.remote_arch.as_deref()
                                                != Some(target.as_str())
                                            {
                                                persist_remote_arch(
                                                    &config_path,
                                                    &server.id,
                                                    target,
                                                );
                                            }
                                        }
                                        outcome.map(|_| ())
                                    },
                                )
                                .await
                                .map_err(|error| {
                                    EnsureInstallError::Other(format!(
                                        "self-heal task failed: {error}"
                                    ))
                                })
                                .and_then(|inner| inner);
                                // 回到 async 后先核对自己是否仍是当前监督循环、用户是否
                                // 仍然希望连着：期间用户点了「断开」就不该再拉起进程。
                                if !app.state::<Sidecar>().is_current_generation(&key, my_gen) {
                                    return;
                                }
                                if !should_respawn(&app.state::<Sidecar>(), &key) {
                                    eprintln!(
                                        "[{}] no longer desired; supervisor stops",
                                        key.as_str()
                                    );
                                    return;
                                }
                                match heal_outcome {
                                    Ok(()) => {
                                        eprintln!(
                                            "[{}] remote yi-agent binary reinstalled; respawning",
                                            key.as_str()
                                        );
                                        // 直接重来：不计入退避次数，也不睡眠。
                                        continue;
                                    }
                                    Err(error) => {
                                        let state = app.state::<Sidecar>();
                                        let code = Some(self_heal_error_code(&error));
                                        state.set_state(
                                            &app,
                                            &key,
                                            SlotState::Disconnected,
                                            Some(error.message().to_string()),
                                            code,
                                        );
                                        state.unmark_desired(&key);
                                        eprintln!(
                                            "[{}] remote binary self-heal failed; stopping retries",
                                            key.as_str()
                                        );
                                        return;
                                    }
                                }
                            }
                            ExitVerdict::BinaryMissing => {
                                // 自愈过一次仍然缺失：确定性故障，别再退避重试。
                                let reason = if tail.is_empty() {
                                    "remote yi-agent binary is missing".to_string()
                                } else {
                                    tail
                                };
                                let state = app.state::<Sidecar>();
                                state.set_state(
                                    &app,
                                    &key,
                                    SlotState::Disconnected,
                                    Some(reason),
                                    Some("remote_binary_missing".to_string()),
                                );
                                state.unmark_desired(&key);
                                eprintln!(
                                    "[{}] remote yi-agent binary still missing; stopping retries",
                                    key.as_str()
                                );
                                return;
                            }
                            ExitVerdict::Retry => {}
                        }
                    }
                    // 真的连上过才算「上一轮不是启动失败」：这样死主机连撞 5 次
                    // 就会按 spec §4.3 停手，而不是顶着「成功启动」的名义无限重试。
                    if reached_connected {
                        consecutive_restarts = 0;
                        // 连上过就说明远端那份二进制又能用了：下一次缺失仍然值得自愈。
                        self_healed_binary = false;
                    }
                    eprintln!("[{}] exited; restarting", key.as_str());
                }
                Err(e) => {
                    if !app.state::<Sidecar>().is_current_generation(&key, my_gen) {
                        return;
                    }
                    eprintln!("[{}] spawn failed: {e}", key.as_str());
                    app.state::<Sidecar>().note_error(&key, e);
                }
            }
            if !app.state::<Sidecar>().is_current_generation(&key, my_gen) {
                return;
            }
            if !should_retry(&key, consecutive_restarts) {
                let last = app.state::<Sidecar>().last_error(&key);
                let reason = match &last {
                    Some(detail) => {
                        format!("gave up after {REMOTE_MAX_RETRIES} attempts: {detail}")
                    }
                    None => format!("gave up after {REMOTE_MAX_RETRIES} attempts"),
                };
                app.state::<Sidecar>().set_state(
                    &app,
                    &key,
                    SlotState::Disconnected,
                    Some(reason.clone()),
                    // 放弃时也要给码：没有码，前端的 `toneOfStatusRow` 只会把这次
                    // 确定的失败画成一个普通的「离线」灰点。
                    Some("connect_retries_exhausted".to_string()),
                );
                eprintln!(
                    "[{}] giving up after {REMOTE_MAX_RETRIES} attempts",
                    key.as_str()
                );
                return;
            }
            let delay = next_restart_delay_for(&key, consecutive_restarts);
            consecutive_restarts = consecutive_restarts.saturating_add(1);
            tokio::time::sleep(delay).await;
        }
    });
    Ok(())
}

/// 远端连续失败这么多次后停止自动重试，转「断线」让人手动重连（spec §4.3）。
const REMOTE_MAX_RETRIES: u32 = 5;

/// 远端槽位拉起 ssh 后等待首帧合法 JSON-RPC 的上限。
///
/// 防止跳板机黑洞或远端 daemon 挂死时子进程既不退出也不吐帧，导致槽位永久卡在
/// `Connecting`。覆盖 ProxyJump + 远端冷启动常驻进程所需时间。
const REMOTE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// 这一轮尝试的握手期限：只有「还没连上过的远端槽位」才有。
///
/// 抽成纯函数是因为这条判据错了后果很不对称：漏给远端期限 → 又回到永久卡在
/// `Connecting`；给本机或已连上的槽位期限 → 把一条正常的连接在 30 秒后掐死。
fn remote_handshake_deadline(
    slot: &ProfileKey,
    reached_connected: bool,
    started_at: tokio::time::Instant,
    timeout: Duration,
) -> Option<tokio::time::Instant> {
    if matches!(slot, ProfileKey::Remote(_)) && !reached_connected {
        Some(started_at + timeout)
    } else {
        None
    }
}

fn should_retry(slot: &ProfileKey, consecutive_failures: u32) -> bool {
    match slot {
        ProfileKey::Local => true,
        ProfileKey::Remote(_) => consecutive_failures < REMOTE_MAX_RETRIES,
    }
}

/// The sidecar argv. Pure: no I/O, so it is directly unit-testable.
///
/// The base is a plain stdio app-server (today's behavior). When a relay URL is
/// configured we append `--relay <url>`, which makes the CLI serve stdio *and*
/// the relay in one `serve()` — so the desktop GUI and the phone share a single
/// app-server/session.
fn sidecar_args(relay: Option<&str>) -> Vec<String> {
    let mut args = vec!["app-server".into(), "--listen".into(), "stdio://".into()];
    if let Some(url) = relay {
        args.push("--relay".into());
        args.push(url.into());
    }
    args
}

/// 本地 sidecar 要额外继承的环境变量。
///
/// 目前只有 `PATH`：图形应用从 launchd 拿到的是一条极简 `PATH`，不含
/// `node` / `npm` / `brew`，代理跑构建和前端命令时会 `command not found`。
/// 登录 shell 的 `PATH` 由 [`crate::login_shell_path::resolve`] 在启动时探一次。
///
/// 空值**不注入**：把 `PATH` 设成空串会让子进程对所有命令都 `command not
/// found`，比继承那条极简 `PATH` 更糟。探测失败时宁可什么都不做。
fn sidecar_env(path: Option<&str>) -> Vec<(String, String)> {
    match path.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => vec![("PATH".to_string(), value.to_string())],
        None => Vec::new(),
    }
}

/// The relay URL the sidecar should advertise.
///
/// Two sources, in priority order: the `YI_AGENT_RELAY` environment variable
/// (explicit override for dev/launch scripts) and the `relay_url` key in
/// `<实例 home>/preferences.json` (what the desktop Settings page writes, and
/// the same file the sidecar reads once `spawn_once` anchors its cwd).
///
/// The pure part is [`resolve_relay`], so the priority rules are unit-tested
/// without touching the process env or the filesystem. Unset or blank in both
/// places → `None`, which reproduces the original stdio-only spawn exactly.
fn configured_relay() -> Option<String> {
    let home = instance_home();
    configured_relay_in(home.as_deref())
}

/// [`configured_relay`] with an injectable home directory, so tests never read
/// (or, in `set_relay_url`, never write) the developer's real `~`.
fn configured_relay_in(home: Option<&Path>) -> Option<String> {
    let stored = home.and_then(load_relay_url);
    resolve_relay(
        std::env::var("YI_AGENT_RELAY").ok().as_deref(),
        stored.as_deref(),
    )
}

/// Pure resolution of the two relay sources. Each is trimmed; a non-blank env
/// value wins (explicit override), otherwise a non-blank stored value is used.
fn resolve_relay(env: Option<&str>, stored: Option<&str>) -> Option<String> {
    let clean = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
    };
    clean(env).or_else(|| clean(stored))
}

/// The home directory, or `None` when the platform cannot report one.
fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// 实例状态根：`YI_AGENT_HOME` 优先，否则 `<home>/.yi-agent`；覆盖值若不以
/// `.yi-agent` 结尾会自动补上，纯空白覆盖视为未设置。
///
/// 规则由 [`yi_agent_paths`] 提供（全仓唯一实现，sidecar 侧读同一个环境变量，
/// 两侧因此解析到同一个目录）。这里只保留历史签名，方便调用方传 `Option`。
fn instance_home_from(
    override_value: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    yi_agent_paths::instance_home_from_env(override_value, home)
}

/// 进程级的实例状态根：`YI_AGENT_HOME` 环境变量 + `dirs::home_dir()`。
pub(crate) fn instance_home() -> Option<PathBuf> {
    let override_value = std::env::var_os("YI_AGENT_HOME").filter(|value| !value.is_empty());
    instance_home_from(override_value.as_deref(), home_dir().as_deref())
}

/// sidecar 进程的工作目录：实例 home 的**父目录**（sidecar 自己拼 `.yi-agent`）。
///
/// 打包 app 从 Finder 启动时继承 `/`，会让 agent 的 workdir（及其 runtime 目录）
/// 变成文件系统根，故必须显式锚定到一个真实目录。
fn sidecar_cwd_from(
    override_value: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    instance_home_from(override_value, home).map(|dir| {
        dir.parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.clone())
    })
}

/// `<instance home>/preferences.json` — the file the sidecar reads/writes.
///
/// 参数是**实例 home**（`~/.yi-agent`，或 `YI_AGENT_HOME` 归一到 `…/.yi-agent`），
/// 不是用户 `~`：`spawn_once` 把 sidecar 的 cwd 锚在实例 home 的**父目录**，sidecar
/// 自己再拼 `.yi-agent`，落点正是这里。以前这里把实例 home 当用户 home 又拼了一次
/// `.yi-agent`，读到的 `~/.yi-agent/.yi-agent/preferences.json` 永远不存在，于是
/// sidecar 不带 `--relay` 启动、手机配对只看得到「no computer connected」。
///
/// 与 `yi_agent_app_server::settings_store::preferences_path(workdir)` 对齐：
/// 那边的 `workdir` 是实例 home 的父目录，拼完 `.yi-agent` 后仍是同一个文件。
fn preferences_path(instance_home: &Path) -> PathBuf {
    instance_home.join("preferences.json")
}

/// Read `relay_url` from the preferences file. Missing/broken file, a
/// missing key, a non-string or a blank value all read as `None` — a bad
/// preference must never keep the sidecar from starting.
fn load_relay_url(instance_home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(preferences_path(instance_home)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get(RELAY_URL_KEY)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

/// 灵动岛是否开启。缺实例 home 时按关闭处理——岛是附加能力，解析失败绝不能让
/// 启动路径出现副作用。
///
/// 偏好已从 `yi-agent-flags` 的实验开关毕业为 `preferences.json` 里的正式键
/// （设置 → 特色功能），因此这里直接读文件，不再问 flags 注册表。
///
/// 非 macOS 平台不读（`lib.rs` 的 setup 也只在 macOS 调它）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn load_dynamic_island_enabled() -> bool {
    let Some(home) = instance_home() else {
        return false;
    };
    load_dynamic_island_enabled_in(&home)
}

/// Read `dynamic_island_enabled` from `<instance home>/preferences.json`.
///
/// Missing file, broken JSON, a missing key and a non-boolean value all read as
/// `false` (the documented default). A bad preference must never surface as a
/// startup error or as a spurious island window.
fn load_dynamic_island_enabled_in(instance_home: &Path) -> bool {
    let Some(text) = std::fs::read_to_string(preferences_path(instance_home)).ok() else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    value
        .get(DYNAMIC_ISLAND_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Write (or, for `None`/blank, remove) `relay_url` in the preferences
/// file: read-modify-write so `theme` / `board_watchman_enabled` /
/// `subagent_runtime` survive. The whole read-modify-write runs under the
/// cross-process `.preferences.json.lock` (other processes — the sidecar, the
/// CLI — write the same file) and lands through `fs_atomic` so a concurrent
/// reader sees only the old or the new document.
fn save_relay_url(instance_home: &Path, url: Option<&str>) -> std::io::Result<()> {
    let dir = instance_home;
    std::fs::create_dir_all(dir)?;
    let path = dir.join("preferences.json");
    let _lock = crate::fs_atomic::acquire_exclusive_lock(&dir.join(".preferences.json.lock"))?;
    let mut object = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    match url.map(str::trim).filter(|url| !url.is_empty()) {
        Some(url) => {
            object.insert(
                RELAY_URL_KEY.to_string(),
                serde_json::Value::String(url.to_string()),
            );
        }
        None => {
            object.remove(RELAY_URL_KEY);
        }
    }
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(object))
        .map_err(std::io::Error::other)?;
    crate::fs_atomic::write_file_atomic(&path, text.as_bytes())
}

/// Settings page → host: persist the sidecar's relay URL and restart the
/// sidecar so the new setting takes effect without restarting the app.
///
/// The write happens **before** the kill: the supervisor's respawn reads the
/// resolved relay, so killing first would restart the sidecar on the old value
/// and the setting would not take effect until the next exit.
#[tauri::command]
pub fn set_relay_url(app: AppHandle, url: Option<String>) -> Result<(), String> {
    let home = instance_home().ok_or_else(|| "home directory is unavailable".to_string())?;
    save_relay_url(&home, url.as_deref()).map_err(|error| error.to_string())?;
    // 不把 URL 打进日志(设计 §5.5):只说是否已配置。
    let configured = url
        .as_deref()
        .map(str::trim)
        .is_some_and(|url| !url.is_empty());
    eprintln!("[sidecar] relay setting saved (configured: {configured}); restarting");
    kill_sidecar(&app, &ProfileKey::Local);
    Ok(())
}

/// 前端引导完成后调用：杀掉当前侧车，让监督循环用刚写入的 `.env` 重新拉起。
///
/// 侧车在启动时把 `cfg` 与清单读进内存，所以新写的 `.env` 只有换一个进程才
/// 生效。这里只杀不拉：监管循环（`spawn`）会自动补上，前端经既有的
/// `exited → 重新握手` 路径刷回主界面。
#[tauri::command]
pub fn restart_sidecar(app: AppHandle) -> Result<(), String> {
    kill_sidecar(&app, &ProfileKey::Local);
    Ok(())
}

/// 两阶段关停里阶段一的宽限期（spec §3.5）：先让 `app-server` 自己收尾，
/// 超过这段时间还没退才整组强杀。
const SIDECAR_GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1500);

/// 宽限期内的轮询间隔（spec §3.5）。
const SIDECAR_SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// 强行整组终止后等待子进程被 reap 的上限。SIGKILL / TerminateJobObject
/// 通常立刻返回，这里只是防呆上限，避免关停路径无限挂住。
const SIDECAR_FORCE_REAP_TIMEOUT: Duration = Duration::from_secs(2);

/// 两阶段关停一组 sidecar 子进程（spec §3.5）。
///
/// 阶段一：对**所有**进程同时开始优雅关停（关 stdin + Unix 发 `SIGTERM` 给
/// 直接子进程），然后共享同一个 `grace` 截止时间，每 25ms 轮询一次是否退出。
/// 阶段二：到点仍在跑的进程整组强杀（Unix `kill(-pgid, SIGKILL)`；Windows
/// `TerminateJobObject`）。
///
/// 共享一个截止时间是刻意的：多槽位退出时总耗时有上限，而不是每槽位各等一轮。
fn shutdown_sidecar_children(mut children: Vec<SidecarChild>, grace: Duration) {
    for child in &mut children {
        child.begin_graceful_shutdown();
    }
    let deadline = Instant::now() + grace;
    loop {
        children.retain_mut(|child| match child.try_wait() {
            Ok(Some(_)) => false,
            Ok(None) | Err(_) => true,
        });
        if children.is_empty() {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep(SIDECAR_SHUTDOWN_POLL_INTERVAL.min(deadline - now));
    }
    // 先把强杀信号全部发出，再用一个共享的 reap 截止时间等全部退出：
    // 多槽位顽固进程不会各自消耗一轮 2 秒上限。
    for child in &mut children {
        child.signal_force_kill();
    }
    let reap_deadline = Instant::now() + SIDECAR_FORCE_REAP_TIMEOUT;
    loop {
        children.retain_mut(|child| match child.try_wait() {
            Ok(Some(_)) => false,
            Ok(None) | Err(_) => true,
        });
        if children.is_empty() {
            return;
        }
        let now = Instant::now();
        if now >= reap_deadline {
            break;
        }
        std::thread::sleep(SIDECAR_SHUTDOWN_POLL_INTERVAL.min(reap_deadline - now));
    }
}

/// Kill the current sidecar child so the supervisor loop respawns it with the
/// freshly persisted settings. An already-dead child is fine (its kill error is
/// ignored): the supervisor is about to restart it either way.
///
/// 两阶段关停（spec §3.5）：先关 stdin + 发 SIGTERM 给 `app-server` 自己的
/// 优雅收尾机会，宽限期到点还在才整组 SIGKILL。
fn kill_sidecar<R: tauri::Runtime>(app: &AppHandle<R>, slot: &ProfileKey) {
    let taken = app
        .state::<Sidecar>()
        .slot(slot)
        .and_then(|cell| cell.lock().ok().and_then(|mut guard| guard.take()));
    if let Some(child) = taken {
        shutdown_sidecar_children(vec![child], SIDECAR_GRACEFUL_SHUTDOWN_TIMEOUT);
    }
}

/// 退出流程的第一步：禁止所有槽位重生。
///
/// 必须在 `kill_all_slots` **之前**调用。晚一步的话，被杀的 sidecar 一退出，
/// 监督循环看见「进程没了」就立刻拉起一个新的——退出因此永远收不干净。
///
/// 只改状态、不动进程：真正的终止由 [`kill_all_slots`] 紧接着完成。
pub fn begin_shutdown<R: tauri::Runtime>(app: &AppHandle<R>) {
    // A window-only test app never manages `Sidecar`. Quitting still has to work
    // there, and there is no supervisor to freeze in that case.
    let Some(state) = app.try_state::<Sidecar>() else {
        return;
    };
    state
        .shutting_down
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // 撤销全部意图，让已经进入 `sleep` 等待重试的那一轮也不再继续。
    // 不能只遍历已登记槽位：`Local` 从构造起就是 desired 但首轮 `spawn`
    // 之前没有槽位，只按 `keys()` 清会把它漏掉。
    let mut keys = state.keys();
    for key in state.desired_keys() {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    for key in keys {
        state.unmark_desired(&key);
    }
}

/// 杀全部槽位。**只给 App 退出用**，不要变成默认可调用的
/// （spec §4.6 障碍一：改个中继配置就把所有远端项目一起断开是用户可见事故）。
///
/// 退出路径上紧跟 [`begin_shutdown`]：先禁止重生，再把进程真正杀掉。
///
/// 先把所有槽位的句柄取出来，再对**全部**槽位同时进入两阶段关停：一个共享的
/// 1500ms 宽限期，而不是每个槽位各等一轮（否则多槽位退出最坏 1.5s × N）。
pub fn kill_all_slots<R: tauri::Runtime>(app: &AppHandle<R>) {
    let state = app.state::<Sidecar>();
    let mut children = Vec::new();
    for key in state.keys() {
        if let Some(cell) = state.slot(&key) {
            if let Ok(mut guard) = cell.lock() {
                if let Some(child) = guard.take() {
                    children.push(child);
                }
            }
        }
    }
    if !children.is_empty() {
        shutdown_sidecar_children(children, SIDECAR_GRACEFUL_SHUTDOWN_TIMEOUT);
    }
}

/// 更新安装前等待 sidecar / ssh 槽位退出的上限。超时只记日志，绝不让更新卡住。
pub const UPDATE_CLEANUP_WAIT: Duration = Duration::from_secs(2);

/// 收集所有槽位当前子进程的 pid。必须在 `kill_all_slots` **之前**调用：
/// `kill_sidecar` 会把句柄从槽位拿走，之后就拿不到 pid 了。
fn live_slot_pids(state: &Sidecar) -> Vec<u32> {
    let mut keys = state.keys();
    for key in state.known_state_keys() {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.into_iter()
        .filter_map(|key| state.slot(&key))
        .filter_map(|cell| {
            cell.lock()
                .ok()
                .and_then(|guard| guard.as_ref().map(|child| child.pid()))
        })
        .collect()
}

/// `pid` 是否仍存活。Unix 用 `kill(pid, 0)`（`EPERM` 也算存在）；Windows 用
/// 打开句柄 + 零超时等待（与 `yi-agent-kanban-runner::merge_lock` 同一手法）。
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    let outcome = unsafe { libc::kill(pid, 0) };
    if outcome == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    if pid == 0 {
        return false;
    }
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: `OpenProcess` 只读内核状态；句柄非空时由本函数 `CloseHandle` 关闭。
    unsafe {
        let handle = OpenProcess(access, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        alive
    }
}

/// 等到 `pids` 全部退出，或到达 `deadline`。返回 `true` 表示都已退出。
async fn wait_for_pids_exit_with(
    pids: &[u32],
    deadline: std::time::Instant,
    alive: &(dyn Fn(u32) -> bool + Send + Sync),
) -> bool {
    loop {
        if pids.iter().all(|pid| !alive(*pid)) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// 更新前清理：禁止重生、杀掉全部槽位，并等它们真正退出（带上限）。
pub async fn prepare_for_update_impl<R: tauri::Runtime>(
    app: &AppHandle<R>,
    wait: Duration,
) -> Result<(), String> {
    // Freeze supervisors first so a slot killed below cannot be respawned
    // while we wait for its child to exit.
    begin_shutdown(app);
    let Some(state) = app.try_state::<Sidecar>() else {
        return Ok(());
    };
    let pids = live_slot_pids(&state);
    kill_all_slots(app);
    if pids.is_empty() {
        return Ok(());
    }
    let deadline = std::time::Instant::now() + wait;
    let all_exited = wait_for_pids_exit_with(&pids, deadline, &pid_alive).await;
    if !all_exited {
        eprintln!(
            "[update] cleanup wait capped at {}s; {} child(ren) still alive",
            wait.as_secs(),
            pids.iter().filter(|pid| pid_alive(**pid)).count()
        );
    }
    Ok(())
}

/// 前端在 `update.download`（含验签）成功之后、`update.install` 之前调用：
/// 停掉监督循环并杀掉全部 sidecar/ssh 进程，防止更新替换二进制时留下孤儿进程
/// （Windows 上尤其重要）。不能提前到下载之前调用——下载或验签失败会让
/// sidecar 永久处于 shutting_down 状态，桌面端彻底失联。
#[tauri::command]
pub async fn prepare_for_update(app: AppHandle) -> Result<(), String> {
    prepare_for_update_impl(&app, UPDATE_CLEANUP_WAIT).await
}

/// 关 `remote_ssh` 时调用：杀掉**全部**远端槽位，不留孤儿。
///
/// **与 `kill_all_slots` 的区别**：那个连本地槽位一起杀（只在 App 退出时用），
/// 这个只杀远端——本地 sidecar 跟 flag 无关，必须一直活着。
#[tauri::command]
pub fn kill_remote_slots(app: AppHandle) {
    let state = app.state::<Sidecar>();
    let mut keys: Vec<ProfileKey> = state.keys();
    for key in state.known_state_keys() {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    for key in keys {
        if matches!(key, ProfileKey::Remote(_)) {
            // 先撤销意图再杀：监督循环每轮都读 desired，漏掉这一步就会在
            // 关掉开关后立刻把 ssh 重新拉起来（"开关关了，远端还在跑"）。
            state.unmark_desired(&key);
            kill_sidecar(&app, &key);
            state.remove_slot(&key);
            state.clear_error(&key);
            state.set_state(&app, &key, SlotState::Disconnected, None, None);
        }
    }
}

/// `remote_ssh` 是否开启，**且**这是 dev 构建。
///
/// 两层判定缺一不可：
/// - `yi_agent_flags::is_enabled` 已经内含「非 dev 构建恒关」，但那是库的
///   硬闸；这里再显式看一次构建类型，让「为什么关着」在错误信息里说清楚。
/// - 本机判定（spec §5.2）：绝不能问 sidecar 的 `flags/list`——远端连接建立
///   后，那个 RPC 读到的是**远端机器**的 `flags.json`。
fn remote_enabled_now() -> bool {
    crate::remote::rpc::gate(
        yi_agent_flags::is_enabled(yi_agent_flags::registry::REMOTE_SSH_FLAG),
        yi_agent_flags::build_kind(),
    )
}

/// `remote_ssh` 闸门令牌。封装在私有子模块里。
///
/// 关键点：`RemoteGateToken(())` 的字段只在 `gate_token` 内可见，且外部唯一的
/// 铸造入口是 [`gate_token::acquire`]（它自己读取真实开关）——所以整个 crate 里
/// 能拿到令牌的路径**只有 [`remote_gate`]**。连本文件里的 `#[cfg(test)] mod tests`
/// （`use super::*` 之后看似能摸到 `RemoteGateToken`）也构造不出它：元组字段私有，
/// `check` 也私有，`acquire` 读的是真实 `remote_enabled_now()`。
///
/// 因此任何「做真实远端动作」的私有 helper 只要签名要求 `RemoteGateToken`，
/// 漏调闸门就是**编译错误**：拿不到 token 就没法调用 helper。这比原来用
/// `include_str!("bridge.rs")` 扫源码的静态审计更硬——那条测试只要求函数体
/// 里出现 `remote_gate()` 字样，写个永不执行的调用也能骗过它。
mod gate_token {
    /// 零大小证明：`remote_ssh` 闸门已经检查过。
    pub(super) struct RemoteGateToken(());

    /// 令牌铸造的真值表。**私有**：外部唯一入口是 [`acquire`]，它自己读取真实
    /// 开关；`bridge.rs` 根（含 `mod tests`）摸不到这个函数，也就伪造不出令牌。
    fn check(enabled: bool, flag: &str, build_kind: &str) -> Result<RemoteGateToken, String> {
        if enabled {
            Ok(RemoteGateToken(()))
        } else {
            Err(format!(
                "`{flag}` is off (build kind: {build_kind}, see 实验开关)"
            ))
        }
    }

    /// 读取真实开关并发放令牌。这是 `bridge.rs` 里**唯一**能拿到令牌的路径。
    pub(super) fn acquire() -> Result<RemoteGateToken, String> {
        check(
            super::remote_enabled_now(),
            yi_agent_flags::registry::REMOTE_SSH_FLAG,
            yi_agent_flags::build_kind(),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// `check` 的真值表：关时拒绝、开时放行。`check` 私有，只有本子模块能测它。
        #[test]
        fn check_only_mints_when_enabled() {
            assert!(check(false, "flag", "release").is_err());
            assert!(check(true, "flag", "dev").is_ok());
        }
    }
}

use gate_token::RemoteGateToken;

fn remote_gate() -> Result<RemoteGateToken, String> {
    gate_token::acquire()
}

/// 开始连一台远端服务器。启动后由监督循环维持（断线自动重连、退避到 60s）。
///
/// 首次连接自动安装（不给用户一个手装步骤）。安装是阻塞的 ssh/scp/下载，绝不能
/// 跑在 Tauri 的异步执行器线程上——那会让整个窗口在一次 20 秒的连接超时里僵住。
/// 每个阶段都通过 `set_state` 推 `Installing { stage }`，设置页因此能显示
/// 「正在下载 / 正在上传」，而不是一个静止的「连接中」。
#[tauri::command]
pub async fn remote_connect(
    app: AppHandle,
    server_id: String,
    // 气隙环境、或发布渠道里没有这台机器的产物时，用户自带一份同架构二进制。
    from_path: Option<String>,
    // 强制重装：远端已有目标版本也重新上传一遍。缺省视为 false，旧调用方不受影响。
    force_reinstall: Option<bool>,
) -> Result<(), String> {
    let gate = remote_gate()?;
    connect_remote(gate, app, server_id, from_path, force_reinstall).await
}

/// 安装进度是否还该写槽位状态。
///
/// `None` 表示没有代数守卫（`connect_remote` 自己发起的安装）；`Some(gen)` 要求
/// 这条安装仍属于该槽位**当前**的监督循环。抽成纯函数只为让这条判断能在不带
/// `AppHandle` 的单测里直接验证（`is_current_generation` 需要 `AppHandle` 取
/// `Sidecar`，而这里只收 `&Sidecar`）。
fn progress_guard_is_current(sidecar: &Sidecar, key: &ProfileKey, guard: Option<u64>) -> bool {
    match guard {
        None => true,
        Some(generation) => sidecar.is_current_generation(key, generation),
    }
}

/// 把 `ensure_installed` 的进度事件转成槽位状态推送。
///
/// `connect_remote` 与监督循环的二进制自愈跑的是同一套 `ensure_installed`：
/// 共用这一份实现，既保证两处的节流与阶段语义一致，也免得同一条状态迁移逻辑
/// 在文件里出现两份。
///
/// 调用方在起手前已经把状态设成 `probing`，节流器也以 `probing` 起手：
/// `ensure_installed` 开头那句 `Stage("probing")` 因此被抑制，不重复 emit，
/// 也不把已有进度抹掉。
///
/// `guard` 是代数守卫：`connect_remote` 自己发起的安装传 `None`（状态本来就归
/// 它管）；监督循环的自愈传自己的代数，安装跑在 `spawn_blocking` 里动辄几十秒，
/// 期间用户点了「重连」或「断开」时代数已递增，旧安装的进度不能再往状态表里写。
fn install_progress_reporter(
    app: AppHandle,
    key: ProfileKey,
    guard: Option<u64>,
) -> impl Fn(crate::remote::install::InstallEvent) {
    let current_stage = Mutex::new("probing".to_string());
    let throttle = Mutex::new(ProgressThrottle::starting_at("probing"));
    move |event: crate::remote::install::InstallEvent| {
        use crate::remote::install::InstallEvent;
        // 代数已过期：这条安装属于被取代的旧监督循环，它的进度绝不能再写槽位
        // 状态表——否则会把新循环已经写好的 `Connected` 覆盖回 `Installing`。
        if !progress_guard_is_current(&app.state::<Sidecar>(), &key, guard) {
            return;
        }
        match event {
            InstallEvent::Stage(stage) => {
                *current_stage
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = stage.to_string();
                // 阶段切换总是放行并重置节流窗口；同名阶段的重复事件被抑制，
                // 免得把正在推进的 progress 抹成 None。
                let emit = throttle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .should_emit(stage, None);
                if emit {
                    app.state::<Sidecar>().set_state(
                        &app,
                        &key,
                        SlotState::Installing {
                            stage: stage.to_string(),
                            progress: None,
                        },
                        None,
                        None,
                    );
                }
            }
            InstallEvent::Progress(transfer) => {
                let progress = InstallProgress {
                    transferred_bytes: transfer.transferred_bytes,
                    total_bytes: transfer.total_bytes,
                    bytes_per_sec: transfer.bytes_per_sec,
                    resumed: Some(transfer.resumed),
                    mode: Some(transfer.mode.to_string()),
                    detail: None,
                };
                emit_progress(&app, &key, &current_stage, &throttle, &progress);
            }
            // 本地编译：`transferred_bytes` 恒为 0（没有字节口径），进度全在
            // `detail` 里。前端据此画不确定进度条而不是显示「0 B」。
            InstallEvent::BuildProgress { mode, detail } => {
                let progress = InstallProgress {
                    transferred_bytes: 0,
                    total_bytes: None,
                    bytes_per_sec: None,
                    resumed: None,
                    mode: Some(mode.to_string()),
                    detail: Some(detail),
                };
                emit_progress(&app, &key, &current_stage, &throttle, &progress);
            }
        }
    }
}

/// 按 150ms 节流窗口把一帧进度写进槽位状态（持锁只做判定，`set_state` 在锁外）。
fn emit_progress(
    app: &AppHandle,
    key: &ProfileKey,
    current_stage: &Mutex<String>,
    throttle: &Mutex<ProgressThrottle>,
    progress: &InstallProgress,
) {
    let stage = current_stage
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let emit = throttle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .should_emit(&stage, Some(progress));
    if emit {
        app.state::<Sidecar>().set_state(
            app,
            key,
            SlotState::Installing {
                stage,
                progress: Some(progress.clone()),
            },
            None,
            None,
        );
    }
}

/// [`remote_connect`] 的真实实现。要求 [`RemoteGateToken`]：调用方必须先过闸。
async fn connect_remote(
    _gate: RemoteGateToken,
    app: AppHandle,
    server_id: String,
    from_path: Option<String>,
    force_reinstall: Option<bool>,
) -> Result<(), String> {
    validate_profile_id(&server_id).map_err(|e| e.to_string())?;
    let key = ProfileKey::Remote(server_id.clone());

    let config_path = remote_config_path();
    let server = crate::remote::config::load(&config_path)
        .servers
        .into_iter()
        .find(|server| server.id == server_id)
        .ok_or_else(|| format!("unknown remote server `{server_id}`"))?;
    let home = instance_home().ok_or_else(|| "home directory is unavailable".to_string())?;
    let channel = resolve_server_channel(server.binary_version.as_deref());
    let from_path = from_path.map(std::path::PathBuf::from);
    let force = force_reinstall.unwrap_or(false);

    // 立刻给出「安装中」，免得 UI 在第一次 ssh 往返（最长 20s）里毫无反馈。
    app.state::<Sidecar>().set_state(
        &app,
        &key,
        SlotState::Installing {
            stage: "probing".to_string(),
            progress: None,
        },
        None,
        None,
    );

    let handle = app.clone();
    let task_key = key.clone();
    let task_server = server.clone();
    let task_config = config_path.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let progress = install_progress_reporter(handle, task_key, None);
        let outcome = ensure_installed(
            &task_server,
            &home,
            &channel,
            from_path.as_deref(),
            force,
            &progress,
        );
        if let Ok(Some(target)) = &outcome {
            // 探测出来的架构要落盘：下一次连接就不必再问，也让设置页能显示它。
            // 只在缓存缺失或过期时写：`remote_arch` 是乐观缓存，宿主机/容器换架构后
            // 必须靠这里纠正回来，否则下一次连接又会按错架构预下载。
            if task_server.remote_arch.as_deref() != Some(target.as_str()) {
                persist_remote_arch(&task_config, &task_server.id, target);
            }
        }
        outcome
    })
    .await
    .map_err(|error| format!("install task failed: {error}"))?;

    match outcome {
        Ok(_) => {
            let state = app.state::<Sidecar>();
            // 强制重装后第一次拉起必须 `--replace`：远端可能正跑着旧版本的常驻
            // 进程，而用户刚上传的新二进制需要它让位。只标一次（见 `pending_replace`）。
            if force {
                state.mark_pending_replace(&key);
            }
            state.mark_desired(&key);
            spawn(&app, key)
        }
        Err(error) => {
            let state = app.state::<Sidecar>();
            let message = error.message().to_string();
            // 失败一定要带码：前端的 `toneOfStatusRow` 只在 `errorCode` 非空时才把
            // 状态行画成「错误」，空码会让一次确定的失败显示成普通的「离线」。
            // `install_error_code` 先判 `host_key_untrusted`、再判 dev 通道专属的
            // `remote_dev_binary_unavailable`，其余交给 `classify_connect_error`
            // 兜底（`remote_protocol_incompatible` / `connect_failed`）。
            let code = Some(
                install_error_code(&error)
                    .unwrap_or_else(|| classify_connect_error(&message).to_string()),
            );
            state.note_error(&key, message.clone());
            state.set_state(
                &app,
                &key,
                SlotState::Disconnected,
                Some(message.clone()),
                code,
            );
            Err(message)
        }
    }
}

/// 把探测到的架构写回 `remote.json`。
///
/// 失败只记日志：这是一个可丢的加速信息，不该让一次成功的安装变成失败。
fn persist_remote_arch(config_path: &Path, server_id: &str, target: &str) {
    let mut config = crate::remote::config::load(config_path);
    let Some(server) = config
        .servers
        .iter_mut()
        .find(|server| server.id == server_id)
    else {
        return;
    };
    if server.remote_arch.as_deref() == Some(target) {
        return;
    }
    server.remote_arch = Some(target.to_string());
    if let Err(error) = crate::remote::config::save(config_path, &config) {
        eprintln!("[remote] could not persist remote_arch: {error}");
    }
}

/// 跑一次合并探测命令；给了 mux 就走 ControlMaster 复用，否则走普通 ssh。
fn run_probe_command(
    server: &RemoteServer,
    version: &str,
    mux: Option<&Path>,
) -> Result<String, String> {
    let command = crate::remote::probe::probe_command(version);
    match mux {
        Some(mux) => crate::remote::install::run_remote_with_mux(
            server.host.as_str(),
            server.port,
            Some(mux),
            &command,
        ),
        None => run_remote(server.host.as_str(), server.port, &command),
    }
}

/// 决定探测结果落地后的去向：`Ok(None)` 表示短路（远端已有目标版本，不装），
/// `Ok(Some(sidecar))` 表示继续安装并带上本地准备好的 sidecar（或 `None`）。
///
/// 单独析出成纯函数，好让「短路时连 prep 的错误一起丢弃」这条顺序约束能被单测锁住：
/// 离线 / 内网环境下下载失败不该让远端本来就能用的重连失败。
///
/// `force_reinstall` 是用户的显式动作：远端已经装着目标版本也必须重新上传一遍
/// （文件被外部改坏、或想确认远端那份确实与发布产物一致时用）。
fn resolve_install_source(
    from: Option<&Path>,
    force_reinstall: bool,
    version_installed: bool,
    prep: Result<Option<PathBuf>, String>,
) -> Result<Option<Option<PathBuf>>, String> {
    // 用户显式给了文件、或显式要求重装，都不能短路。
    if from.is_none() && !force_reinstall && version_installed {
        return Ok(None);
    }
    prep.map(Some)
}

/// 让并行预下载的结果服从探测到的真实架构。
///
/// `server.remote_arch` 只是**乐观缓存**：它决定要不要并行预下载，不是事实。
/// 缓存与探测结果不符时（首次连接、或宿主机/容器换了架构），那份按旧架构产出的
/// sidecar / 缓存路径都不能交给安装路径，连它的错误一起丢弃，交给后面的
/// `local_sidecar` / 缓存 / 下载按真实 target 重来。
fn reconcile_prep_for_target(
    configured_arch: Option<&str>,
    probed_target: &str,
    prep: Result<Option<PathBuf>, String>,
) -> Result<Option<PathBuf>, String> {
    if configured_arch == Some(probed_target) {
        prep
    } else {
        Ok(None)
    }
}

/// 按 `(version, target)` 分键的进程内下载锁：同一份缓存 tar 的「查缓存 + 下载」
/// 同时只允许一个线程做，避免并发连接抢同一个 `.part` / 目的文件。
fn prep_download_lock(version: &str, target: &str) -> Arc<Mutex<()>> {
    static LOCKS: std::sync::OnceLock<Mutex<HashMap<(String, String), Arc<Mutex<()>>>>> =
        std::sync::OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks
        .entry((version.to_string(), target.to_string()))
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// 远端已装目标版本、但那份二进制不认 `app-server attach` 时该不该拒连。
///
/// 普通「连接」既不能把它当成就绪（会把用户丢进一个一拉起就退出的循环），也不该
/// 盲目重下一份同样的发布包（同样的二进制，同样的结局）。只放行两种刻意的覆盖动作：
/// - `from`：用户自己选了本地文件，本来就为了顶掉远端坏掉的那份；
/// - `force_reinstall`：设置页「重新安装并连接」按钮走的路径。同架构同版本时
///   它会直接复用本机 sidecar（这个仓库构建的二进制带 attach），装完就修好了。
fn rejects_incompatible_installed_binary(
    probe: &crate::remote::probe::RemoteProbe,
    from: Option<&Path>,
    force_reinstall: bool,
) -> bool {
    probe.version_installed
        && probe.supports_attach == Some(false)
        && from.is_none()
        && !force_reinstall
}

/// `ensure_installed` 的失败分类：`DevUnavailable` 是 dev 通道独有的「本地没有、
/// 也编译不出匹配远端的 dev 二进制」，要映射成专门的错误码；其余一律 `Other`，
/// 保持原有行为。
#[derive(Debug, Clone, PartialEq, Eq)]
enum EnsureInstallError {
    DevUnavailable(String),
    Other(String),
}

impl EnsureInstallError {
    fn message(&self) -> &str {
        match self {
            Self::DevUnavailable(m) | Self::Other(m) => m,
        }
    }
}

/// 状态 payload 的 `errorCode`。主机指纹未信任优先于一切：它是更靠前的阻塞，
/// 用户要先处理它才轮得到 dev 二进制的可用性。
fn install_error_code(err: &EnsureInstallError) -> Option<String> {
    if is_host_key_error(err.message()) {
        Some("host_key_untrusted".to_string())
    } else if matches!(err, EnsureInstallError::DevUnavailable(_)) {
        Some("remote_dev_binary_unavailable".to_string())
    } else {
        None
    }
}

/// 自愈失败的 `errorCode`：先把 `host_key_untrusted` /
/// `remote_dev_binary_unavailable` 透传给设置页，其余失败沿用既有的
/// `remote_binary_missing`（远端二进制确实仍不可用）。
fn self_heal_error_code(err: &EnsureInstallError) -> String {
    install_error_code(err).unwrap_or_else(|| "remote_binary_missing".to_string())
}

/// dev 通道装完之后复验远端 `--version`：整个通道都建立在 `--version` 精确相等上，
/// 而 `install_for_server` 成功只说明产物传上去并跑通了安装脚本，不保证它报的是
/// `expected_version`。不复验的话，陈旧的 sidecar（别的 commit 编的）、指错文件的
/// `--from`、workspace 与桌面端版本漂移、HEAD 恰好落在 release tag 上
/// （`crates/yi-agent/build.rs:72-76` 此时报裸 `0.1.31`，桌面端期待
/// `0.1.31-dev+<sha>`）都会退化成「每次重连重传一遍」的死循环，而不是
/// `remote_dev_binary_unavailable` 的整改横幅。
fn verify_dev_install_probe_output(
    output: &str,
    expected_version: &str,
) -> Result<(), EnsureInstallError> {
    let probe = crate::remote::probe::parse_probe(output, expected_version)
        .map_err(EnsureInstallError::Other)?;
    if probe.version_installed {
        return Ok(());
    }
    Err(EnsureInstallError::DevUnavailable(format!(
        "remote yi-agent reports {} after install, expected {}",
        probe.reported_version.as_deref().unwrap_or("<unknown>"),
        expected_version
    )))
}

/// dev 通道专用的「绝不允许下载」fetcher。
///
/// 把「dev 桌面端永不下载 GitHub Release」做成结构性保证：任何一条误走下载的
/// 代码路径都会立刻变成一条普通安装失败，而不是静默把 release 包装到远端。
struct NoopDevFetcher;

impl crate::remote::fetch::Fetcher for NoopDevFetcher {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        Err(format!(
            "dev channel must never download remote binaries (attempted {url})"
        ))
    }
}

/// 按通道分派：`release` 走原来的 GitHub 探测 + 下载流水线，`dev` 走本地
/// 解析/交叉编译 + 上传。两条路径互不回退。
fn ensure_installed(
    server: &RemoteServer,
    home: &Path,
    channel: &crate::remote::profile::RemoteChannel,
    from: Option<&Path>,
    force_reinstall: bool,
    progress: &dyn Fn(crate::remote::install::InstallEvent),
) -> Result<Option<String>, EnsureInstallError> {
    use crate::remote::profile::RemoteChannel;
    match channel {
        RemoteChannel::Release { version } => {
            ensure_installed_release(server, home, version, from, force_reinstall, progress)
                .map_err(EnsureInstallError::Other)
        }
        RemoteChannel::Dev {
            dir_key,
            expected_version,
            git_sha,
            desktop_dirty,
        } => {
            let spec = crate::remote::dev_build::DevBuildSpec {
                dir_key: dir_key.as_str(),
                git_sha: git_sha.as_deref(),
                desktop_dirty: *desktop_dirty,
            };
            ensure_installed_dev(
                server,
                home,
                &spec,
                expected_version,
                from,
                force_reinstall,
                progress,
            )
        }
    }
}

/// dev 通道：先探测远端，再本地解析（必要时交叉编译），最后走既有上传流水线。
///
/// 这里**没有**并行预下载线程：dev 通道不存在可下载的官方产物。
fn ensure_installed_dev(
    server: &RemoteServer,
    home: &Path,
    spec: &crate::remote::dev_build::DevBuildSpec<'_>,
    expected_version: &str,
    from: Option<&Path>,
    force_reinstall: bool,
    progress: &dyn Fn(crate::remote::install::InstallEvent),
) -> Result<Option<String>, EnsureInstallError> {
    use crate::remote::install::InstallEvent;
    use crate::remote::probe::parse_probe;

    let mux = crate::remote::install::mux_socket_path(home, server.host.as_str(), server.port);
    progress(InstallEvent::Stage("probing"));

    let output = run_probe_command(server, spec.dir_key, mux.as_deref())
        .map_err(EnsureInstallError::Other)?;
    let probe = parse_probe(&output, expected_version).map_err(EnsureInstallError::Other)?;
    let target = probe.target;

    if from.is_none() && !force_reinstall && probe.version_installed {
        return Ok(Some(target.to_string()));
    }

    // 同架构 + 干净构建的 sidecar 可原样上传：免编译、免下载。脏构建一律不用，
    // 否则会把 `-dirty` 二进制装进远端，与「只允许干净 commit」相悖。
    let sidecar = if !spec.desktop_dirty && current_host_target() == Some(target) {
        resolve_sidecar_path("yi-agent")
            .ok()
            .filter(|p| p.is_file())
    } else {
        None
    };

    let resolved_bin = crate::remote::dev_build::resolve_dev_binary(
        home,
        spec,
        target,
        from,
        sidecar.as_deref(),
        &|stage| progress(InstallEvent::Stage(stage)),
        &|bp| {
            progress(InstallEvent::BuildProgress {
                mode: bp.mode,
                detail: bp.detail,
            })
        },
    )
    .map_err(|e| EnsureInstallError::DevUnavailable(e.to_string()))?;

    crate::remote::install::install_for_server(
        &NoopDevFetcher,
        home,
        server,
        spec.dir_key,
        target,
        None,
        mux.as_deref(),
        Some(&probe),
        Some(&resolved_bin),
        Some(progress),
    )
    .map_err(EnsureInstallError::Other)?;

    // 上传成功不等于装对了：必须再探一次远端真实的 `--version`，否则错配的产物
    // 会变成每次重连都重传一遍，用户永远看不到整改横幅。
    let output = run_probe_command(server, spec.dir_key, mux.as_deref())
        .map_err(EnsureInstallError::Other)?;
    verify_dev_install_probe_output(&output, expected_version)?;
    Ok(Some(target.to_string()))
}

/// 远端已经有匹配版本的二进制就跳过，否则按两条路径之一装一次。
///
/// 返回 `Some(target)` 表示这次探测过架构（调用方据此回写 `remote_arch`）；
/// `None` 只在不需要探测的旧语义下出现。
///
/// 「先查后装」而不是「每次连接都装」：合并后的单次探测比再传一次十几 MB
/// 便宜一个数量级，而且重连是常态（断线重连、切回前台）。当远端架构已知时，
/// 探测与本机下载并行跑——首次连接最常见的等待是「探测 1 次 ssh + 下载 10MB」
/// 串联，并行后总耗时约等于两者较大者。
///
/// `force_reinstall` 时即使远端已装目标版本也照装，用于用户的显式重装。
fn ensure_installed_release(
    server: &RemoteServer,
    home: &Path,
    version: &str,
    from: Option<&Path>,
    force_reinstall: bool,
    progress: &dyn Fn(crate::remote::install::InstallEvent),
) -> Result<Option<String>, String> {
    use crate::remote::install::InstallEvent;
    use crate::remote::probe::parse_probe;

    // 用户显式给了文件就是显式动作：不能被「远端已经有一份」短路掉。他之所以
    // 自带文件，往往正是因为远端那份跑不起来，保留它等于把问题留在原地。
    let mux = crate::remote::install::mux_socket_path(home, server.host.as_str(), server.port);
    progress(InstallEvent::Stage("probing"));

    // `prep_result` 先不展开：远端已有目标版本时应当短路成功，本地下载失败
    // （离线 / 内网）不该让本来能连的重连失败。只有真的要走安装时才 `?` 它。
    let (output, prep_result) = if from.is_none() && server.remote_arch.is_some() {
        let target = server.remote_arch.as_deref().unwrap_or_default();
        let mux_ref = mux.as_deref();
        let (tx, rx) = std::sync::mpsc::channel::<InstallEvent>();
        let (probe_result, prep_result) = std::thread::scope(|scope| {
            let probe_handle = scope.spawn(move || run_probe_command(server, version, mux_ref));
            let prep_handle = scope.spawn(move || -> Result<Option<PathBuf>, String> {
                // 同架构、同版本的本机 sidecar 直接复用：免下载、免网络。
                if let Some(path) = local_sidecar_candidate(target, version) {
                    return Ok(Some(path));
                }
                // 两个并发连接（不同 host、同一 target+version）会撞同一个缓存文件与
                // `.part`：按 (version, target) 串行化「查缓存 + 下载」，后到的那个
                // 等锁期间缓存已落盘，直接返回不再重下。与 `install_for_server` 的
                // `install_lock`（按 host 分键）是两把不同的锁，不会互相等待。
                let cache_lock = prep_download_lock(version, target);
                let _cache_guard = cache_lock
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let cached = crate::remote::cache::cache_path(home, version, target);
                if cached.exists() {
                    // 缓存已就绪：装的时候 install_for_server 会直接用它，不必重下。
                    return Ok(None);
                }
                let _ = tx.send(InstallEvent::Stage("downloading"));
                let on_progress = |down: crate::remote::fetch::DownloadProgress| {
                    let _ = tx.send(InstallEvent::Progress(
                        crate::remote::transfer::TransferProgress {
                            transferred_bytes: down.transferred_bytes,
                            total_bytes: down.total_bytes,
                            bytes_per_sec: None,
                            resumed: down.resumed,
                            mode: crate::remote::transfer::DOWNLOAD_MODE,
                        },
                    ));
                };
                crate::remote::fetch::download_verified_with_progress(
                    &crate::remote::fetch::HttpFetcher::default(),
                    &crate::remote::fetch::resolve_release_base(),
                    target,
                    version,
                    &cached,
                    Some(&on_progress),
                )?;
                Ok(None)
            });

            // 进度回调（`&dyn Fn`，不要求 Send/Sync）只在主线程调用；下载线程
            // 通过 channel 把事件送过来，这里边收边转发，直到 channel 关闭。
            for event in rx {
                progress(event);
            }
            let probe_result = probe_handle
                .join()
                .unwrap_or_else(|_| Err("remote probe thread panicked".to_string()));
            let prep_result = prep_handle
                .join()
                .unwrap_or_else(|_| Err("local download thread panicked".to_string()));
            (probe_result, prep_result)
        });
        // 探测错误优先：主机指纹未信任这类问题必须原样浮出，不能被下载错误盖住。
        let output = probe_result?;
        (output, prep_result)
    } else {
        let output = run_probe_command(server, version, mux.as_deref())?;
        (output, Ok(None))
    };

    let probe = parse_probe(&output, version)?;
    // 远端已经装着「目标版本号」并不等于它认 `app-server attach`：同号旧包（发布
    // 版 0.1.31 没有常驻 attach）版本号会精确命中，装完一拉起就退出。
    if rejects_incompatible_installed_binary(&probe, from, force_reinstall) {
        let reported = probe.reported_version.as_deref().unwrap_or(version);
        return Err(format!(
            "remote yi-agent ({reported}) does not support `app-server attach`; upgrade the remote binary or reinstall from a compatible local build"
        ));
    }
    let target = probe.target;

    // `remote_arch` 只是乐观缓存，与探测结果不符时按真实 target 重来，不硬拒：
    // 同主机换架构（容器重建、换了台机器）不该把用户卡在死胡同里。
    let prep_result = reconcile_prep_for_target(server.remote_arch.as_deref(), target, prep_result);

    let prepared_sidecar = match resolve_install_source(
        from,
        force_reinstall,
        probe.version_installed,
        prep_result,
    )? {
        None => return Ok(Some(target.to_string())),
        Some(sidecar) => sidecar,
    };

    let local_sidecar = if from.is_none() {
        prepared_sidecar.or_else(|| local_sidecar_candidate(target, version))
    } else {
        None
    };

    let fetcher = crate::remote::fetch::HttpFetcher::default();
    crate::remote::install::install_for_server(
        &fetcher,
        home,
        server,
        version,
        target,
        from,
        mux.as_deref(),
        Some(&probe),
        local_sidecar.as_deref(),
        Some(progress),
    )?;
    Ok(Some(target.to_string()))
}

/// 用户主动断开：撤销「希望连着」再杀进程。
///
/// **只断开本地这条 SSH 连接**：远端常驻 `app-server` 不受影响，用户的任务继续
/// 在远端跑，重连后 `attach` 会接回同一个进程。要真的把远端服务停掉用
/// [`remote_stop_server`]。
///
/// **顺序很重要**：先撤销意图，监督循环才不会在下一轮立刻把进程拉回来。
///
/// **刻意不过闸**：这是收尾动作。开关刚被关掉时前端可能正在收尾，此时再要求
/// 「开关开着才能断开」会让远端进程留在那里没有入口可以杀——`kill_remote_slots`
/// 同理。这些收尾命令的签名都不接收 `RemoteGateToken`，所以「关着也可调用」由类型
/// 系统结构性保证。
#[tauri::command]
pub fn remote_disconnect(app: AppHandle, server_id: String) -> Result<(), String> {
    let key = ProfileKey::Remote(server_id);
    let state = app.state::<Sidecar>();
    state.unmark_desired(&key);
    kill_sidecar(&app, &key);
    state.remove_slot(&key);
    // 用户主动断开不是故障：清掉原因与错误码，否则设置页会一直挂着上一次的红字。
    state.clear_error(&key);
    state.set_state(&app, &key, SlotState::Disconnected, None, None);
    Ok(())
}

/// 停止远端常驻 `app-server`：`app-server stop`，一次性的短 ssh。
///
/// 与 [`remote_disconnect`] 的区别正是这个功能的用途：断开只是挂掉本地这条 SSH，
/// 远端进程还在跑；这台机器上的任务要真的停，必须有人过去发一条 `stop`。
///
/// **必须先过闸**：这条命令会在远端机器上杀进程，开关关着时不该可达。
/// `stop_remote_server` 的签名要求 [`RemoteGateToken`]，而令牌只有 [`remote_gate`]
/// 能铸造，所以漏闸是编译错误。
#[tauri::command]
pub async fn remote_stop_server(app: AppHandle, server_id: String) -> Result<(), String> {
    let gate = remote_gate()?;
    stop_remote_server(gate, app, server_id).await
}

/// [`remote_stop_server`] 的真实实现。要求 [`RemoteGateToken`]：调用方必须先过闸。
async fn stop_remote_server(
    _gate: RemoteGateToken,
    app: AppHandle,
    server_id: String,
) -> Result<(), String> {
    validate_profile_id(&server_id).map_err(|error| error.to_string())?;
    // 先把服务器配置读出来：未知 id 不该被当成一次「成功停止」（否则设置页会
    // 报一个假的成功）。读配置是纯本地操作，放在断开之前不影响任何副作用。
    let config = crate::remote::config::load(&remote_config_path());
    let server = config
        .servers
        .into_iter()
        .find(|server| server.id == server_id)
        .ok_or_else(|| format!("unknown remote server `{server_id}`"))?;
    // 断开本地槽位（与 `remote_disconnect` 同一套）：监督循环立刻停手，才不会在
    // 下面那条 `stop` 把守护进程杀掉后，又用 `attach` 把它拉起来。
    remote_disconnect(app, server_id)?;
    let home = instance_home().ok_or_else(|| "home directory is unavailable".to_string())?;
    let version = resolve_server_channel(server.binary_version.as_deref())
        .dir_key()
        .to_string();
    let mux = crate::remote::install::mux_socket_path(&home, server.host.as_str(), server.port);
    tauri::async_runtime::spawn_blocking(move || {
        stop_remote_daemon(&server, &version, mux.as_deref())
    })
    .await
    .map_err(|error| format!("remote stop task failed: {error}"))?
}

/// `remote_stop_server` 的单次 ssh 超时。
///
/// `app-server stop` 只会杀一个进程（自带 5s+2s 的等待上限），15s 是 SSH 握手
/// （含 ConnectTimeout=20 之下的慢网）加上那条命令本身；再久就该判卡住而不是
/// 让用户对着一个转圈的按钮等下去。
const REMOTE_STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// 跑一次 `app-server stop`（阻塞，最长 [`REMOTE_STOP_TIMEOUT`]）。
///
/// 远端没有装这一版二进制（退出码 127）视作「本来就没在跑」返回 `Ok(())`：
/// 用户点「停止远端服务」要的结果（这台机器上没有服务在跑）已经达成，报一条
/// `No such file or directory` 只会让人以为停不掉。
fn stop_remote_daemon(
    server: &RemoteServer,
    version: &str,
    mux: Option<&Path>,
) -> Result<(), String> {
    let argv = crate::remote::argv::remote_stop_argv_with_mux(server, version, mux)
        .map_err(|error| error.to_string())?;
    crate::remote::install::ensure_ssh_client_available("ssh")?;
    let (code, stderr_tail) = run_ssh_within(&argv, REMOTE_STOP_TIMEOUT)?;
    stop_verdict(code, &stderr_tail)
}

/// `app-server stop` 的退出码判定（纯函数，便于单测）。
///
/// - `0`：已停止，或本来就没在跑（`stop` 自己幂等）；
/// - `127`：远端 shell 找不到那条 `exec $HOME/.yi-agent/bin/<ver>/yi-agent`——同
///   样视作「没有服务在跑」。远端还没装这一版时这不是故障，用户的目的已达成；
/// - 其它：真失败（网络、权限、指纹未信任……），把 stderr 原样交给用户。
fn stop_verdict(exit_code: Option<i32>, stderr_tail: &str) -> Result<(), String> {
    match exit_code {
        Some(0) => Ok(()),
        Some(127) => Ok(()),
        Some(code) => Err(format!(
            "`app-server stop` failed (exit {code}): {}",
            stderr_tail.trim()
        )),
        None => Err(format!(
            "`app-server stop` was killed by a signal: {}",
            stderr_tail.trim()
        )),
    }
}

/// 起一条 `ssh` 并在 `timeout` 内等它退出，返回（退出码, stderr 尾部）。
///
/// **超时必须真的 kill**：超时后留着的 ssh 会在本机堆积——用户连点几次「停止
/// 远端服务」就是一排同样卡住的进程（与 `install::run_guarded` 同一个理由）。
/// 不走那边的 `run_guarded`：它的超时是 30s 且写死在安装链路里，而 `stop` 是
/// 一次幂等的收尾命令，15s 就该判卡住。
fn run_ssh_within(argv: &[String], timeout: Duration) -> Result<(Option<i32>, String), String> {
    let mut builder = std::process::Command::new("ssh");
    crate::remote::install::configure_no_window(&mut builder);
    builder.args(argv);
    // stdout 丢掉：`app-server stop` 没有要交给用户看的标准输出，留着不读的管道
    // 只会在远端意外多写几句时把子进程堵死。
    builder.stdout(Stdio::null());
    builder.stderr(Stdio::piped());
    let mut child = builder
        .spawn()
        .map_err(|error| format!("ssh spawn failed: {error}"))?;
    let stderr = child.stderr.take();
    let reader = thread::spawn(move || {
        use std::io::Read;
        let mut buffer = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_end(&mut buffer);
        }
        String::from_utf8_lossy(&buffer).into_owned()
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let tail = reader.join().unwrap_or_default();
                return Ok((status.code(), tail));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return Err(format!(
                        "`app-server stop` timed out after {}s",
                        timeout.as_secs()
                    ));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = reader.join();
                return Err(format!("ssh wait failed: {error}"));
            }
        }
    }
}

/// 当前所有槽位状态。只在远端开关开着时可用。
///
/// 数据源是**内存里的状态表**，不是「槽位里有没有子进程」：后者无法区分
/// 「ssh 起了但还没握手」与「真的连上了」。
#[tauri::command]
pub fn remote_status(app: AppHandle) -> Result<serde_json::Value, String> {
    let gate = remote_gate()?;
    remote_status_impl(gate, app)
}

fn remote_status_impl(_gate: RemoteGateToken, app: AppHandle) -> Result<serde_json::Value, String> {
    let state = app.state::<Sidecar>();
    let mut slots = serde_json::Map::new();
    for key in remote_status_keys(&state) {
        let slot_state = state.state_of(&key);
        let mut entry = serde_json::json!({ "status": slot_state.as_str() });
        if let Some(stage) = slot_state.stage() {
            entry["stage"] = serde_json::Value::String(stage.to_string());
        }
        if let Some(progress) = slot_state.progress() {
            entry["progress"] = serde_json::to_value(progress)
                .map_err(|error| format!("could not serialize progress: {error}"))?;
        }
        if let Some(version) = state.running_version(&key) {
            entry["runningVersion"] = serde_json::Value::String(version);
        }
        if let Some(error) = state.last_error(&key) {
            entry["lastError"] = serde_json::Value::String(error);
        }
        if let Some(code) = state.error_code(&key) {
            entry["errorCode"] = serde_json::Value::String(code);
        }
        slots.insert(key.as_str().to_string(), entry);
    }
    Ok(serde_json::json!({ "slots": slots }))
}

/// `remote_status` 要报告哪些槽位：已登记的句柄 + 有状态的槽位。
///
/// 两处都要看：安装失败时槽位从未登记句柄，但它有 `disconnected` 与错误码，
/// 设置页正需要显示那条红字。
fn remote_status_keys(state: &Sidecar) -> Vec<ProfileKey> {
    // 本地槽位不进这份表：`remote_status` 是远端设置页的数据源，本地 sidecar
    // 的可用性由 `rpc` 自己的错误回答，混进来只会让前端多一条要过滤的条目。
    let mut keys: Vec<ProfileKey> = state
        .keys()
        .into_iter()
        .filter(|key| matches!(key, ProfileKey::Remote(_)))
        .collect();
    for key in state.known_state_keys() {
        if matches!(key, ProfileKey::Remote(_)) && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// 前端渲染入口用：开关关着就不渲染任何远端 UI。
#[tauri::command]
pub fn remote_enabled() -> bool {
    remote_enabled_now()
}

/// 已配置的远端服务器 + 功能是否可用。
///
/// 闸门关时返回 `{enabled:false, servers:[]}` 而**不是**报错：设置页需要知道
/// 「这个功能不可用」才能不渲染入口，报错只会让它显示一条红色异常。
#[tauri::command]
pub fn remote_list() -> Result<serde_json::Value, String> {
    // 目标版本与本机 App 的**通道**强绑定：dev 桌面端要的是 `0.1.31-dev+<sha>`，
    // release 桌面端要的是 `0.1.31`。前端拿它当「没手工指定版本」时的期望版本。
    let default_version = resolve_server_channel(None).expected_version().to_string();
    if !remote_enabled_now() {
        return Ok(serde_json::json!({
            "enabled": false,
            "defaultBinaryVersion": default_version,
            "servers": [],
        }));
    }
    let config = crate::remote::config::load(&remote_config_path());
    Ok(serde_json::json!({
        "enabled": true,
        "defaultBinaryVersion": default_version,
        "servers": config.servers,
    }))
}

/// 新增或覆盖一台远端服务器（按 `id` 匹配）。
///
/// **纯本地操作，不发任何 ssh**：保存配置时连不上服务器是常态（用户先填好、
/// 之后再连），在这里探测会让「保存」按钮在断网时变成一条报错。
#[tauri::command]
pub async fn remote_upsert(server: serde_json::Value) -> Result<serde_json::Value, String> {
    let gate = remote_gate()?;
    upsert_remote(gate, server).await
}

async fn upsert_remote(
    _gate: RemoteGateToken,
    server: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let path = remote_config_path();
    let mut config = crate::remote::config::load(&path);
    // 编辑时把被编辑的那一条从「已占用 id」里排除：否则它会与自己冲突，
    // 被静默改名成 `<id>-2`。
    let editing_id = server
        .get("id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let existing_ids: Vec<String> = config
        .servers
        .iter()
        .filter(|existing| Some(&existing.id) != editing_id.as_ref())
        .map(|existing| existing.id.clone())
        .collect();

    let validated = crate::remote::rpc::validate_server_payload(&server, &existing_ids)?;
    // 合并逻辑（保留既有 `workspaces`、host/port 未变时保留缓存 `remote_arch`）
    // 放在 config 里，单测可直接覆盖，不必绕过闸门。
    let merged = crate::remote::config::upsert_server(&mut config, validated);
    crate::remote::config::save(&path, &config).map_err(|error| error.to_string())?;
    Ok(serde_json::json!({ "id": merged.id, "server": merged }))
}

/// 给一台服务器登记一个远端工作区目录（只写本机 `remote.json`，不连 ssh）。
///
/// 成功返回与 `remote_list` 同形的 `{ enabled: true, servers }`，前端一次替换
/// 整份清单即可。闸门关闭时由 `remote_gate()` 拒绝，不碰 `remote.json`。
#[tauri::command]
pub async fn remote_workspace_add(
    server_id: String,
    path: String,
) -> Result<serde_json::Value, String> {
    let gate = remote_gate()?;
    workspace_add(gate, server_id, path).await
}

async fn workspace_add(
    _gate: RemoteGateToken,
    server_id: String,
    path: String,
) -> Result<serde_json::Value, String> {
    mutate_remote_config(|config| crate::remote::config::add_workspace(config, &server_id, &path))
}

/// 从一台服务器名下移除一个远端工作区目录（幂等；不删远端磁盘目录）。
#[tauri::command]
pub async fn remote_workspace_remove(
    server_id: String,
    path: String,
) -> Result<serde_json::Value, String> {
    let gate = remote_gate()?;
    workspace_remove(gate, server_id, path).await
}

async fn workspace_remove(
    _gate: RemoteGateToken,
    server_id: String,
    path: String,
) -> Result<serde_json::Value, String> {
    mutate_remote_config(|config| {
        crate::remote::config::remove_workspace(config, &server_id, &path)
    })
}

/// 读-改-写 `remote.json` 并把最新 server 清单回给前端；`mutate` 失败时不落盘。
fn mutate_remote_config(
    mutate: impl FnOnce(&mut crate::remote::config::RemoteConfig) -> Result<(), String>,
) -> Result<serde_json::Value, String> {
    let path = remote_config_path();
    let mut config = crate::remote::config::load(&path);
    mutate(&mut config)?;
    crate::remote::config::save(&path, &config).map_err(|error| error.to_string())?;
    Ok(serde_json::json!({ "enabled": true, "servers": config.servers }))
}

/// 删掉一台远端服务器：先断开（否则监督循环会继续为重连而持有它），再落盘。
#[tauri::command]
pub fn remote_remove(app: AppHandle, server_id: String) -> Result<(), String> {
    let gate = remote_gate()?;
    remove_remote(gate, app, server_id)
}

fn remove_remote(_gate: RemoteGateToken, app: AppHandle, server_id: String) -> Result<(), String> {
    validate_profile_id(&server_id).map_err(|e| e.to_string())?;

    let path = remote_config_path();
    let mut config = crate::remote::config::load(&path);
    let before = config.servers.len();
    config.servers.retain(|server| server.id != server_id);
    if config.servers.len() == before {
        return Err(format!("unknown remote server `{server_id}`"));
    }
    // 顺序：先断开再落盘。断开撤销「希望连着」的意图并杀掉进程；此时 server
    // 还在 `remote.json` 里，所以即使监督循环恰好在这一刻醒来，它拉起的也是
    // 一个已知 server（随后被 kill_sidecar 收掉）。反过来的话，落盘成功后到
    // 断开之间会有一个窗口：槽位仍被标记为 desired，而 `remote.json` 里已经
    // 找不到它，重连表现为「unknown remote server」这种看不出因果的错误。
    remote_disconnect(app, server_id)?;
    crate::remote::config::save(&path, &config).map_err(|error| error.to_string())?;
    Ok(())
}

/// 信任一台主机：`ssh-keyscan` 取指纹并追加 `~/.ssh/known_hosts`。
///
/// **必须先过闸**：这是会往用户 `known_hosts` 写内容的动作，开关关着时不该
/// 可达。`trust_host` 的签名要求 `RemoteGateToken`，而令牌只有 `remote_gate()`
/// 能铸造，所以漏闸是编译错误。
#[tauri::command]
pub async fn remote_trust_host(host: String, port: Option<u16>) -> Result<String, String> {
    let gate = remote_gate()?;
    trust_host(gate, host, port).await
}

async fn trust_host(
    _gate: RemoteGateToken,
    host: String,
    port: Option<u16>,
) -> Result<String, String> {
    let host = host.trim().to_string();
    if host.is_empty() {
        return Err("host must not be empty".to_string());
    }
    let result = tauri::async_runtime::spawn_blocking(move || {
        // 这里也走 ssh 的白名单：把非法 host 交给 ssh-keyscan 等于把一条
        // 未经校验的字符串递进外部进程。
        if !crate::remote::profile::host_is_safe(&host) {
            return Err(format!(
                "host `{host}` must look like `user@host` with no shell metacharacters"
            ));
        }
        crate::remote::trust_host_key(&host, port)
    })
    .await
    .map_err(|error| format!("trust task failed: {error}"))?;
    result
}

/// 本地 sidecar 二进制的解析方式：与 `tauri-plugin-shell` 的 `sidecar()` 一致，
/// 取当前可执行文件所在目录（测试二进制在 `deps/` 时上移一级）下的同名文件，
/// Windows 补 `.exe`、非 Windows 去掉 `.exe` 后缀。
fn resolve_sidecar_path(name: &str) -> std::io::Result<PathBuf> {
    let exe_path = tauri::utils::platform::current_exe()?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| std::io::Error::other("current executable has no parent directory"))?;
    let base_dir = if exe_dir.ends_with("deps") {
        exe_dir.parent().unwrap_or(exe_dir)
    } else {
        exe_dir
    };
    let mut path = base_dir.join(name);
    #[cfg(windows)]
    {
        let already_exe = path.extension().is_some_and(|ext| ext == "exe");
        if !already_exe {
            path.as_mut_os_string().push(".exe");
        }
    }
    #[cfg(not(windows))]
    {
        if path.extension().is_some_and(|ext| ext == "exe") {
            path.set_extension("");
        }
    }
    Ok(path)
}

/// 当前桌面进程自身运行的目标三元组（仅发布矩阵内的三个）。
///
/// 只有远端架构与本机一致且版本相同，本机 sidecar 才能直接复用：否则会把
/// 错架构或错版本的二进制传到远端。
pub(crate) fn current_host_target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else {
        None
    }
}

/// 能否复用本机 sidecar 的纯判据：目标架构一致且版本就是本 App 的版本。
fn local_sidecar_reuse_allowed(
    host_target: Option<&str>,
    app_version: &str,
    target: &str,
    version: &str,
) -> bool {
    host_target.is_some_and(|host| host == target) && app_version == version
}

/// 纯可测版本：注入 host target / app version / 候选路径解析与存在性判断，
/// 单测不必依赖真实的 sidecar 文件。
fn local_sidecar_candidate_for(
    host_target: Option<&str>,
    app_version: &str,
    target: &str,
    version: &str,
    is_file: impl FnOnce(&Path) -> bool,
    resolve: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if !local_sidecar_reuse_allowed(host_target, app_version, target, version) {
        return None;
    }
    let path = resolve()?;
    is_file(&path).then_some(path)
}

/// 本机同架构、同版本的 sidecar 二进制路径（文件存在才返回）。
pub(crate) fn local_sidecar_candidate(target: &str, version: &str) -> Option<PathBuf> {
    local_sidecar_candidate_for(
        current_host_target(),
        env!("CARGO_PKG_VERSION"),
        target,
        version,
        |path| path.is_file(),
        || resolve_sidecar_path("yi-agent").ok(),
    )
}

#[cfg(windows)]
const SIDECAR_CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const SIDECAR_CREATE_SUSPENDED: u32 = 0x0000_0004;

/// Windows Job Object：`KILL_ON_JOB_CLOSE`，最后一个句柄关闭时整棵进程树随之终止。
///
/// 只给 sidecar 槽位用（`OnExitPolicy::Keep` 的分离守护进程不走这里）。
#[cfg(windows)]
struct SidecarJob {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// 句柄只在本结构体内部通过 Win32 API 使用，句柄值本身可跨线程传递。
#[cfg(windows)]
unsafe impl Send for SidecarJob {}
#[cfg(windows)]
unsafe impl Sync for SidecarJob {}

#[cfg(windows)]
impl SidecarJob {
    fn new() -> std::io::Result<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        // SAFETY: 匿名 Job，无属性；返回 NULL 表示失败。
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: info 在调用期间有效，长度与结构体一致。
        let ok = unsafe {
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: raw 是本函数刚创建的有效句柄。
            unsafe { CloseHandle(raw) };
            return Err(error);
        }
        Ok(Self { handle: raw })
    }

    /// 把还挂起的子进程分配给本 Job（它的后代会自动继承，无法逃出）。
    fn assign_child(&self, child: &std::process::Child) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        let process = child.as_raw_handle() as HANDLE;
        // SAFETY: 两个句柄在调用期间都有效。
        let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// 阶段二：一次调用终止 Job 内全部进程（整棵树）。
    fn terminate(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: handle 在 Drop 之前一直有效。
        unsafe {
            TerminateJobObject(self.handle, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for SidecarJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        if !self.handle.is_null() {
            // SAFETY: handle 由本结构体独占，Drop 只执行一次。
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// 恢复 `pid` 所有挂起的线程（`CREATE_SUSPENDED` 启动后、进 Job 之后调用）。
#[cfg(windows)]
fn resume_process_threads(pid: u32) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    // SAFETY: 只读的线程快照查询。
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0usize;
    let mut first_error: Option<std::io::Error> = None;
    // SAFETY: snapshot 有效，entry 长度已填。
    let mut more = unsafe { Thread32First(snapshot, &mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: 只申请挂起/恢复权限。
            let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if handle.is_null() {
                first_error.get_or_insert_with(std::io::Error::last_os_error);
            } else {
                // SAFETY: handle 是刚打开的有效线程句柄。
                let previous = unsafe { ResumeThread(handle) };
                if previous == u32::MAX {
                    first_error.get_or_insert_with(std::io::Error::last_os_error);
                } else {
                    resumed += 1;
                }
                // SAFETY: handle 用完即关。
                unsafe { CloseHandle(handle) };
            }
        }
        // SAFETY: snapshot 有效，entry 长度已填。
        more = unsafe { Thread32Next(snapshot, &mut entry) };
    }
    // SAFETY: snapshot 用完即关。
    unsafe { CloseHandle(snapshot) };
    if resumed == 0 {
        return Err(first_error.unwrap_or_else(|| {
            std::io::Error::other(format!("no resumable thread found for process {pid}"))
        }));
    }
    Ok(())
}

/// 无 Job Object 时的兜底：只终止直接子进程。
#[cfg(windows)]
fn terminate_pid(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    if pid == 0 {
        return;
    }
    // SAFETY: 只申请 TERMINATE 权限，句柄用完即关。
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

/// 一个 sidecar 槽位的子进程句柄（取代 `tauri-plugin-shell` 的 `CommandChild`）。
///
/// 除了 stdin 写入与事件流之外，额外负责进程树隔离与两阶段关停（spec §3.5）：
/// Unix 子进程自任进程组组长（`setpgid(0, 0)`，Linux 再加 `PR_SET_PDEATHSIG`），
/// Windows 挂起启动后进 `KILL_ON_JOB_CLOSE` Job Object 再恢复；强杀时整组 /
/// 整 Job 一起回收，不留孙进程孤儿。
struct SidecarChild {
    pid: u32,
    /// 阶段一关停时 `take()` 掉它，触发子进程 stdin EOF。
    stdin: Option<ChildStdin>,
    /// waiter 线程 reap 后写入退出状态；[`SidecarChild::try_wait`] 从这里读。
    status: Arc<Mutex<Option<ExitStatus>>>,
    /// Windows 的 Job Object；Unix 上进程组已经覆盖整棵树。
    #[cfg(windows)]
    job: Option<SidecarJob>,
}

impl SidecarChild {
    /// 以进程组 / Job Object 隔离方式启动 `cmd`，并启动 stdout / stderr 读取线程
    /// 与 waiter 线程，返回事件流接收端与句柄。
    ///
    /// 事件语义与 `tauri-plugin-shell` 一致：stdout/stderr 逐行发出
    /// `CommandEvent::Stdout/Stderr`，读取线程全部结束后才发
    /// `CommandEvent::Terminated`，保证退出前的尾帧不丢。
    fn spawn_with_process_group(
        mut cmd: std::process::Command,
    ) -> std::io::Result<(tauri::async_runtime::Receiver<CommandEvent>, SidecarChild)> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(SIDECAR_CREATE_NO_WINDOW | SIDECAR_CREATE_SUSPENDED);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let parent_pid = unsafe { libc::getpid() };
            // SAFETY: 闭包里只调用 async-signal-safe 的 setpgid / prctl / getppid。
            unsafe {
                cmd.pre_exec(move || {
                    if libc::setpgid(0, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    #[cfg(target_os = "linux")]
                    {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) == -1
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                        // fork 与 prctl 之间父进程若已消失，PDEATHSIG 不会补发；自查一次。
                        if libc::getppid() != parent_pid {
                            libc::_exit(1);
                        }
                    }
                    #[cfg(not(target_os = "linux"))]
                    let _ = parent_pid;
                    Ok(())
                });
            }
        }

        let mut child = cmd.spawn()?;
        let pid = child.id();
        #[cfg(windows)]
        let job = match SidecarJob::new() {
            Ok(job) => {
                if let Err(error) = job
                    .assign_child(&child)
                    .and_then(|()| resume_process_threads(pid))
                {
                    // 还挂起的子进程不能留下：收掉它并把错误交还调用方。
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
                Some(job)
            }
            Err(error) => {
                // Job 建不出来（例如宿主已在受限 Job 里）时降级：仍然恢复子进程，
                // 强杀阶段退化为只杀直接子进程（与改造前的能力相比不倒退）。
                eprintln!("[sidecar] CreateJobObject failed ({error}); using direct kill fallback");
                if let Err(resume_error) = resume_process_threads(pid) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(resume_error);
                }
                None
            }
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = tauri::async_runtime::channel::<CommandEvent>(1);
        let guard = Arc::new(RwLock::new(()));

        if let Some(stdout) = stdout {
            spawn_pipe_reader(tx.clone(), Arc::clone(&guard), stdout, CommandEvent::Stdout);
        }
        if let Some(stderr) = stderr {
            spawn_pipe_reader(tx.clone(), Arc::clone(&guard), stderr, CommandEvent::Stderr);
        }

        let status = Arc::new(Mutex::new(None));
        let waiter_status = Arc::clone(&status);
        thread::spawn(move || {
            let outcome = child.wait();
            // 子进程已被 reap 就立刻发布退出状态（在等 pipe reader 之前）：
            // 若某个后代继承了 stdout/stderr 把读线程拖住，`try_wait()` 仍须
            // 能看见真实退出，否则关停路径会误判它还在跑、白烧宽限期。
            if let Ok(exit_status) = &outcome {
                *waiter_status.lock().unwrap_or_else(|e| e.into_inner()) = Some(*exit_status);
            }
            // 取写锁 = 等两个读取线程都退出后再发 Terminated，保证尾帧在
            // Terminated 之前送达（与插件的 RwLock 守卫同一手法）。
            let _lock = guard.write().unwrap_or_else(|e| e.into_inner());
            let (payload, error) = match outcome {
                Ok(exit_status) => {
                    #[cfg(unix)]
                    let signal = {
                        use std::os::unix::process::ExitStatusExt;
                        exit_status.signal()
                    };
                    #[cfg(not(unix))]
                    let signal = None;
                    (
                        Some(TerminatedPayload {
                            code: exit_status.code(),
                            signal,
                        }),
                        None,
                    )
                }
                Err(error) => (None, Some(error.to_string())),
            };
            if let Some(error) = error {
                let _ = tx.blocking_send(CommandEvent::Error(error));
            }
            if let Some(payload) = payload {
                let _ = tx.blocking_send(CommandEvent::Terminated(payload));
            }
        });

        Ok((
            rx,
            SidecarChild {
                pid,
                stdin,
                status,
                #[cfg(windows)]
                job,
            },
        ))
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    /// 把整段字节写进子进程 stdin（同步 IO，调用方负责放到 blocking 线程）。
    fn write_stdin(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "sidecar stdin is closed")
        })?;
        stdin.write_all(bytes)
    }

    /// 阶段一（优雅）：关 stdin 触发 `app-server` 的 EOF 收尾，Unix 再给直接
    /// 子进程发 `SIGTERM`，让它能跑自己的优雅收尾（排空 turn / MCP 等）。
    /// Windows 没有 SIGTERM，靠 stdin EOF 走到正常退出。
    ///
    /// 已经被 waiter reap 的子进程直接跳过：历史 pid 可能已被系统回收，
    /// 不能再向它发信号。
    fn begin_graceful_shutdown(&mut self) {
        self.stdin.take();
        if self.try_wait().ok().flatten().is_some() {
            return;
        }
        #[cfg(unix)]
        {
            if let Some(pid) = signalable_pid(self.pid) {
                // SAFETY: 只向本句柄自己创建的进程发信号；已退出时返回 ESRCH，忽略。
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
        }
    }

    /// 非阻塞查退出状态：waiter 线程 reap 之前返回 `None`。
    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let status = *self.status.lock().unwrap_or_else(|e| e.into_inner());
        Ok(status)
    }

    /// 阶段二（兜底）：把整棵进程树强杀信号发出去（不等待 reap）。
    fn signal_force_kill(&mut self) {
        if self.try_wait().ok().flatten().is_some() {
            return;
        }
        #[cfg(unix)]
        {
            if let Some(pid) = signalable_pid(self.pid) {
                // SAFETY: 负 pid = 以 pid 为组长的整个进程组（setpgid(0, 0) 保证
                // pgid == pid）。组长已死时返回 ESRCH，忽略。
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        match &self.job {
            Some(job) => job.terminate(),
            None => terminate_pid(self.pid),
        }
    }
}

/// 把 `pid: u32` 转成可安全传给 `libc::kill` 的正数：0 或溢出都返回 `None`
/// （`kill(0, …)` 会打到调用方自己的进程组）。
#[cfg(unix)]
fn signalable_pid(pid: u32) -> Option<libc::pid_t> {
    if pid == 0 {
        return None;
    }
    i32::try_from(pid).ok().filter(|&pid| pid > 0)
}

/// 单个 stdio 管道的逐行读取线程：把每行包装成 `CommandEvent` 送进事件流。
///
/// 读取期间持共享读锁；waiter 发 `Terminated` 前取写锁，因此 `Terminated`
/// 一定排在全部 stdout/stderr 事件之后。
fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    tx: tauri::async_runtime::Sender<CommandEvent>,
    guard: Arc<RwLock<()>>,
    reader: R,
    wrapper: fn(Vec<u8>) -> CommandEvent,
) {
    thread::spawn(move || {
        let _lock = guard.read().unwrap_or_else(|e| e.into_inner());
        let mut reader = BufReader::new(reader);
        loop {
            let mut buf = Vec::new();
            match tauri::utils::io::read_line(&mut reader, &mut buf) {
                Ok(0) => break,
                Ok(_) => {
                    if tx.blocking_send(wrapper(buf)).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = tx.blocking_send(CommandEvent::Error(error.to_string()));
                    break;
                }
            }
        }
    });
}

/// Launch one `yi-agent app-server` and return its event stream.
fn spawn_once(
    app: &AppHandle,
    key: &ProfileKey,
) -> Result<tauri::async_runtime::Receiver<CommandEvent>, String> {
    match key {
        ProfileKey::Local => spawn_local_once(app, key),
        ProfileKey::Remote(id) => {
            let config = crate::remote::config::load(&remote_config_path());
            let server = config
                .servers
                .iter()
                .find(|server| &server.id == id)
                .ok_or_else(|| format!("unknown remote server `{id}`"))?;
            spawn_remote_once(app, key, server)
        }
    }
}

/// `<本机 instance_home>/remote.json`。
fn remote_config_path() -> PathBuf {
    instance_home()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("remote.json")
}

/// 远端槽位的启动：一条 `ssh <host> '<command>'`，stdio 即 RPC 通道。
///
/// 之所以能直接复用 stdio 协议：ssh 只负责把本地管道接到远端进程的
/// stdin/stdout，对上层完全等价于本地 sidecar。**代价**是 stderr 会混入 ssh
/// 自己的诊断信息（`Connection closed by ...`），所以远端日志必须能区分来源，
/// 而 `Host key verification failed` 更要被单独识别出来。
fn spawn_remote_once(
    app: &AppHandle,
    key: &ProfileKey,
    server: &RemoteServer,
) -> Result<tauri::async_runtime::Receiver<CommandEvent>, String> {
    let channel = resolve_server_channel(server.binary_version.as_deref());
    // 与安装阶段共享同一条 ControlMaster 连接：安装刚起的 master 还在
    // ControlPersist 窗口内，app-server 这条 ssh 可以直接复用它，省一次握手。
    let mux = instance_home().and_then(|home| {
        crate::remote::install::mux_socket_path(&home, server.host.as_str(), server.port)
    });
    // 强制重装后的第一次 spawn 带 `--replace`（取走即清空，监督循环后续重连不再带）。
    let replace = app.state::<Sidecar>().take_pending_replace(key);
    let argv = crate::remote::argv::remote_argv_with_options(
        server,
        channel.dir_key(),
        mux.as_deref(),
        replace,
    )
    .map_err(|error| error.to_string())?;

    let mut cmd = std::process::Command::new("ssh");
    cmd.args(argv);
    let (rx, child) = SidecarChild::spawn_with_process_group(cmd)
        .map_err(|error| format!("ssh spawn failed: {error}"))?;

    app.state::<Sidecar>()
        .set_slot(key.clone(), Arc::new(Mutex::new(Some(child))));
    // 这次 ssh 拉起的版本先记下：`Connecting` 起就会随状态一起推给前端，设置页
    // 据此知道「实际运行的是哪一版」。必须在 `set_state` 之前写，否则第一个
    // 状态帧里没有 `runningVersion`。
    app.state::<Sidecar>()
        .set_running_version(key, channel.expected_version().to_string());
    // 进程起来了但还没收到任何协议帧：只能是 `Connecting`，绝不是 `Connected`。
    app.state::<Sidecar>()
        .set_state(app, key, SlotState::Connecting, None, None);

    Ok(rx)
}

fn spawn_local_once(
    app: &AppHandle,
    key: &ProfileKey,
) -> Result<tauri::async_runtime::Receiver<CommandEvent>, String> {
    let binary = resolve_sidecar_path("yi-agent").map_err(|e| format!("sidecar not found: {e}"))?;
    let mut cmd = std::process::Command::new(binary);
    cmd.args(sidecar_args(configured_relay().as_deref()));

    // 从 Finder 启动时 `PATH` 只有 `/usr/bin:/bin:/usr/sbin:/sbin`，代理跑
    // `npm` / `node` / `brew` 会 `command not found`。登录 shell 才知道用户
    // 真正的那份 `PATH`，所以启动时问它一次。失败就不注入，继承原值。
    for (name, value) in sidecar_env(crate::login_shell_path::resolve().as_deref()) {
        cmd.env(name, value);
    }

    // A bundled app launched from Finder inherits `/` as its cwd, which would
    // make the agent's workdir (and its runtime directory) the filesystem root.
    // Anchor the sidecar to the instance home so packaged and dev launches
    // behave predictably, and so a second app (`YI_AGENT_HOME`) gets its own
    // runtime/threads instead of sharing the first app's.
    let override_value = std::env::var_os("YI_AGENT_HOME").filter(|value| !value.is_empty());
    match sidecar_cwd_from(override_value.as_deref(), home_dir().as_deref()) {
        Some(dir) => {
            cmd.current_dir(dir);
        }
        None => eprintln!("[sidecar] home_dir unavailable, using inherited cwd"),
    }

    let (rx, child) = SidecarChild::spawn_with_process_group(cmd)
        .map_err(|e| format!("sidecar spawn failed: {e}"))?;

    // Sidecar 以纯嵌入式 stdio 模式启动：壳既不给它设管理面环境变量，也不写
    // bootstrap 首帧——管理面已整体删除，这里只剩一条普通的业务 stdio 连接。
    app.state::<Sidecar>()
        .set_slot(key.clone(), Arc::new(Mutex::new(Some(child))));

    Ok(rx)
}

/// 只清空**该槽位**的句柄内容（保留槽位登记，监督循环会重新填）。
///
/// 若某个槽位从未登记过，这里什么也不做——不能因为一个未知 key 就动整张表
/// （spec §4.6 障碍二：任一槽位退出清空整张表，会让其余槽位的 RPC 立刻报
/// "sidecar not running"）。
fn clear_child(app: &AppHandle, key: &ProfileKey) {
    if let Some(cell) = app.state::<Sidecar>().slot(key) {
        if let Ok(mut guard) = cell.lock() {
            *guard = None;
        }
    }
}

/// 以限流日志转发 `app.emit`：sidecar stdout 每帧都会走这里，持续失败时
/// 只在首次与每 100 次打印一次，避免日志淹没 stderr 又不至于静默失败。
fn emit_with_log<R: tauri::Runtime, S: serde::Serialize + Clone>(
    app: &AppHandle<R>,
    event: &str,
    payload: S,
) {
    static EMIT_ERR_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Err(err) = app.emit(event, payload) {
        let n = EMIT_ERR_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n == 1 || n.is_multiple_of(100) {
            eprintln!("[sidecar] failed to emit {event} (count={n}): {err}");
        }
    }
}

/// 流式通知合批的时间窗口：约一帧，既摊薄 `evaluateJavaScript` 次数又不引入可感知延迟。
const BATCH_WINDOW: Duration = Duration::from_millis(16);

/// 单批最多帧数：防止一轮高频 delta 把一次 `evaluateJavaScript` 的载荷撑爆。
const BATCH_MAX_FRAMES: usize = 64;

/// 单批累计字节上限（256 KiB）。
const BATCH_MAX_BYTES: usize = 256 * 1024;

/// 只有高频流式通知可以合并进同一批；其余 method 必须立即直发，保证
/// 「先排空缓冲再发本帧」的严格 FIFO 语义。
fn is_coalescible_notification(value: &Value) -> bool {
    matches!(
        value.get("method").and_then(Value::as_str),
        Some("item/delta" | "thread/reasoningDelta" | "item/updated")
    )
}

/// `StdoutBatcher::push` 的决策结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BatchDecision {
    /// 已进缓冲，等时间窗口或后续帧触发排空。
    Buffered,
    /// 缓冲达到帧数或字节上限：调用方应立即 `flush()` 并发出。
    FlushBatch,
    /// 非合批帧：返回值已按 FIFO 排好（此前缓冲在前，本帧在最后），
    /// 调用方直接按序发出。
    Immediate(Vec<Value>),
}

/// 每槽位的 stdout 合批状态机（无 Tauri 依赖，纯逻辑，便于单测）。
///
/// 只缓冲高频流式通知；任何响应、反向请求或非流式通知都会把此前的缓冲
/// 原样带出来，确保帧顺序与侧车 stdout 完全一致。
pub(crate) struct StdoutBatcher {
    buf: Vec<Value>,
    bytes: usize,
}

impl StdoutBatcher {
    pub(crate) fn new() -> Self {
        Self {
            buf: Vec::new(),
            bytes: 0,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// 处理一帧：合批通知进入缓冲（触顶则要求调用方 flush），其余帧把缓冲
    /// 连同自身按 FIFO 顺序一次交出并清空内部状态。
    pub(crate) fn push(
        &mut self,
        value: Value,
        frame: Frame,
        approx_bytes: usize,
    ) -> BatchDecision {
        if frame == Frame::Notification && is_coalescible_notification(&value) {
            self.buf.push(value);
            self.bytes = self.bytes.saturating_add(approx_bytes);
            if self.buf.len() >= BATCH_MAX_FRAMES || self.bytes >= BATCH_MAX_BYTES {
                return BatchDecision::FlushBatch;
            }
            return BatchDecision::Buffered;
        }
        let mut frames = std::mem::take(&mut self.buf);
        self.bytes = 0;
        frames.push(value);
        BatchDecision::Immediate(frames)
    }

    /// 排空缓冲并返回已缓冲的帧（FIFO）。空缓冲返回空 `Vec`。
    pub(crate) fn flush(&mut self) -> Vec<Value> {
        self.bytes = 0;
        std::mem::take(&mut self.buf)
    }
}

/// 把一批 `app-server://message/<slot>` 帧投递给前端：单帧发单对象（与原线格式
/// 完全一致），多帧发一个 JSON 数组（单次 `evaluateJavaScript`）。统一走限频日志。
fn emit_message_batch<R: tauri::Runtime>(
    app: &AppHandle<R>,
    slot: &ProfileKey,
    frames: Vec<Value>,
) {
    let event = event_name(EventKind::Message, slot);
    match frames.len() {
        0 => {}
        1 => emit_with_log(app, &event, &frames[0]),
        _ => emit_with_log(app, &event, &Value::Array(frames)),
    }
}

/// 排空缓冲并通过 message 事件发出。
fn flush_buffered<R: tauri::Runtime>(
    app: &AppHandle<R>,
    slot: &ProfileKey,
    batcher: &mut StdoutBatcher,
) {
    let frames = batcher.flush();
    if !frames.is_empty() {
        emit_message_batch(app, slot, frames);
    }
}

/// 监督循环 `select!` 的一步：要么收到事件（`None` = 事件流关闭），要么 16ms 窗口到期，
/// 要么远端的握手期限到了。
enum Next {
    Event(Option<CommandEvent>),
    WindowElapsed,
    HandshakeTimeout,
}

/// 等待合批 deadline；`None` 时永远挂起（空闲时不创建定时器，零定时唤醒）。
///
/// 远端的握手期限也走这条：语义一样是「到点做一件事，`None` 就什么都不等」。
async fn await_batch_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

/// 把一帧 stdout 分发给前端。返回「这一帧是否让远端槽位首次进入 `Connected`」。
///
/// 返回而不是自己判「已经连过没有」是有意的：监督循环的每一次尝试都需要知道
/// **本轮**是否连上过，才能决定「从未连上就退出」时要不要把 stderr 尾部和
/// `host_key_untrusted` 报出去。
///
/// `bytes` 按 `\n` 逐行处理：`tauri-plugin-shell` 的 `read_line` 通常一次给一行，
/// 但多行 chunk 也要正确拆开逐帧归类，不能把两帧粘成一行丢掉。
fn forward_stdout<R: tauri::Runtime>(
    app: &AppHandle<R>,
    slot: &ProfileKey,
    bytes: &[u8],
    batcher: &mut StdoutBatcher,
) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let mut became_connected = false;
    for line in text.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            eprintln!("[sidecar] dropping non-JSON line: {line}");
            continue;
        };
        if forward_frame(app, slot, value, line.len(), batcher) {
            became_connected = true;
        }
    }
    became_connected
}

/// 单帧分发：更新远端连接态，再按帧类型决定合批或直发。
fn forward_frame<R: tauri::Runtime>(
    app: &AppHandle<R>,
    slot: &ProfileKey,
    value: Value,
    approx_bytes: usize,
    batcher: &mut StdoutBatcher,
) -> bool {
    // 第一帧能解析成 JSON-RPC = 远端 app-server 真的在说话（ssh 已连上且进程
    // 已 exec）。真正的 `initialize` 由前端发，桥接层只凭「有合法协议帧」判定
    // 可用——在那之前调用方看到的一直是 `Connecting`。
    // 只有**真的**是 JSON-RPC 帧才算连上。任何能解析的 JSON（比如把 `{}` 当
    // 答案）在 `classify` 里是 `Garbage`，而那说明对端根本没有在按协议说话——
    // 此时报 `connected` 就是给用户点了一盏假绿灯，紧接着每个 RPC 都会超时。
    let frame = classify(&value);
    let mut became_connected = false;
    if let ProfileKey::Remote(_) = slot {
        if frame != Frame::Garbage {
            let state = app.state::<Sidecar>();
            if state.state_of(slot) != SlotState::Connected {
                state.set_state(app, slot, SlotState::Connected, None, None);
                became_connected = true;
            }
        }
    }

    match frame {
        Frame::Garbage => {
            // 只报"有一帧非协议帧"，不打内容：静默丢弃会让排查变难，而整帧
            // 打印曾把凭据写进 stderr。
            eprintln!(
                "[{}] dropping a non-protocol frame ({} bytes)",
                slot.as_str(),
                approx_bytes
            );
        }
        Frame::ReverseRequest => {
            // 反向请求走 `request` 事件，绝不进 message 批次；此前缓冲的 message
            // 帧必须先按 FIFO 发出，本帧随后单独直发（零额外延迟）。
            let mut frames = match batcher.push(value, frame, approx_bytes) {
                BatchDecision::Immediate(frames) => frames,
                BatchDecision::Buffered | BatchDecision::FlushBatch => {
                    unreachable!("a reverse request is never coalescible")
                }
            };
            if let Some(request) = frames.pop() {
                emit_message_batch(app, slot, frames);
                emit_with_log(app, &event_name(EventKind::Request, slot), &request);
            }
        }
        Frame::Notification | Frame::Response => match batcher.push(value, frame, approx_bytes) {
            BatchDecision::Buffered => {}
            BatchDecision::FlushBatch => flush_buffered(app, slot, batcher),
            BatchDecision::Immediate(frames) => emit_message_batch(app, slot, frames),
        },
    }
    became_connected
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ---- 事件名契约与 remote_ssh 闸门（计划 03 · Task 3）----

    /// 共享契约 `desktop/bridge-events.json` 必须与本文件的常量逐字一致。
    ///
    /// 前端 `slots.ts` 从同一个 JSON 派生事件名，Rust 这边是事件的生产者。任何
    /// 一边改了字面量而没改 JSON（或反过来），这条测试就会红——比「两边各写一遍、
    /// 靠 review 记得同步」可靠。
    #[derive(serde::Deserialize)]
    struct BridgeEventsContract {
        scheme: String,
        #[serde(rename = "localSlot")]
        local_slot: String,
        // 反序列化成 `EventKind`：既校验 JSON 的 `kinds` 与枚举的 serde 线名一致
        // （`#[serde(rename_all = "snake_case")]`），又复用 `EventKind` 的 derive。
        kinds: Vec<EventKind>,
    }

    #[test]
    fn bridge_event_constants_match_shared_json_contract() {
        let raw = include_str!("../../bridge-events.json");
        let contract: BridgeEventsContract =
            serde_json::from_str(raw).expect("bridge-events.json must parse");

        assert_eq!(
            contract.scheme, EVENT_SCHEME,
            "scheme drifted from the JSON"
        );
        assert_eq!(
            contract.local_slot, LOCAL_SLOT,
            "localSlot drifted from the JSON"
        );
        assert_eq!(
            ProfileKey::Local.as_str(),
            LOCAL_SLOT,
            "ProfileKey::Local must equal the shared localSlot"
        );
        assert_eq!(
            contract.kinds,
            vec![EventKind::Message, EventKind::Request, EventKind::Status],
            "kinds (and their order) drifted from the JSON"
        );

        // 事件名本身也必须由契约常量拼出来。
        assert_eq!(
            event_name(EventKind::Message, &ProfileKey::Local),
            format!("{EVENT_SCHEME}message/{LOCAL_SLOT}")
        );
    }

    /// 闸门关着时 `remote_gate()` 必须返回错误。
    ///
    /// 测试构建里 `build_kind()` 恒为 `"release"`（`YI_BUILD_KIND` 从未注入），
    /// 所以 `remote_enabled_now()` 恒为 false——这正好把「关」这一半钉住。
    #[test]
    fn remote_gate_returns_err_when_disabled() {
        assert!(!remote_enabled_now(), "tests must run with the gate closed");
        // 不用 `expect_err`：`RemoteGateToken` 刻意不实现 `Debug`（它不该被打印）。
        match remote_gate() {
            Ok(_) => panic!("gate must be closed in tests"),
            Err(error) => assert!(
                error.contains(yi_agent_flags::registry::REMOTE_SSH_FLAG),
                "error must name the flag, got: {error}"
            ),
        }
    }

    /// 受闸门的命令在闸门关着时必须立刻报错，且**不碰任何真实副作用**。
    ///
    /// 闸门是每个命令的第一条语句：`remote_gate()?` 失败就在此返回，不会进入
    /// `app.state::<Sidecar>()`、ssh、配置读写。
    ///
    /// 覆盖面说明（C4 的 fallback）：`remote_upsert`、`remote_trust_host`、
    /// `remote_workspace_add`、`remote_workspace_remove` 不接收 `AppHandle`，可以直接
    /// 按真实入口行为级调用。另外三个（`remote_connect` / `remote_status` /
    /// `remote_remove`）需要 `AppHandle`，而 `#[tauri::command]`
    /// 把整个函数对 `Wry` 单态化、宏又拒绝泛型运行时，所以拿不到可传入的
    /// `MockRuntime` 句柄（实测 `E0277` / `E0308`）。它们的拒绝路径由两点保证：
    /// (1) 包装体是同一句 `let gate = remote_gate()?; helper(gate, app, …)`，闸门
    ///     失败即在进入 helper 前返回；(2) 各自的 helper 签名要求 `RemoteGateToken`，
    ///     而该令牌只有 `remote_gate()` 能铸造——漏闸就是编译错误。
    fn assert_gate_closed<T>(result: Result<T, String>, command: &str) {
        match result {
            Ok(_) => panic!("{command} must refuse when the gate is closed"),
            Err(error) => assert!(
                error.contains(yi_agent_flags::registry::REMOTE_SSH_FLAG),
                "{command} error must name the flag, got: {error}"
            ),
        }
    }

    #[test]
    fn remote_commands_deny_when_gate_closed() {
        assert_gate_closed(
            tauri::async_runtime::block_on(remote_upsert(json!({}))),
            "remote_upsert",
        );
        assert_gate_closed(
            tauri::async_runtime::block_on(remote_trust_host("host".into(), None)),
            "remote_trust_host",
        );
        assert_gate_closed(
            tauri::async_runtime::block_on(remote_workspace_add("gpu".into(), "/home/u/a".into())),
            "remote_workspace_add",
        );
        assert_gate_closed(
            tauri::async_runtime::block_on(remote_workspace_remove(
                "gpu".into(),
                "/home/u/a".into(),
            )),
            "remote_workspace_remove",
        );
    }

    /// 收尾动作必须**不**过闸：关开关时要能杀进程、清状态、回答「开关开了吗」。
    ///
    /// 它们从不接收 `RemoteGateToken`（签名里没有），所以「关着也可调用」是结构
    /// 事实。这里行为级确认 `remote_enabled()` 不 panic 且与闸门真值一致。
    #[test]
    fn cleanup_commands_remain_callable_when_gate_closed() {
        assert_eq!(remote_enabled(), remote_enabled_now());
        assert!(
            !remote_enabled(),
            "cleanup path must not panic and must read the gate"
        );
        // `remote_list` 关闸时返回 `{enabled:false, servers:[]}` 而不是报错。
        let listed = remote_list().expect("remote_list must not error when closed");
        assert_eq!(listed["enabled"], json!(false));
        assert_eq!(listed["servers"], json!([]));
        // 目标版本与本机 App 的通道强绑定：闸门关着也要报，前端不必猜默认值。
        assert_eq!(
            listed["defaultBinaryVersion"],
            json!(resolve_server_channel(None).expected_version())
        );
    }

    #[test]
    fn notification_has_method_without_id() {
        assert_eq!(
            classify(&json!({"method":"turn/started","params":{}})),
            Frame::Notification
        );
    }

    #[test]
    fn reverse_request_has_method_and_id() {
        assert_eq!(
            classify(&json!({"id":"perm-1","method":"item/toolCall/requestApproval","params":{}})),
            Frame::ReverseRequest
        );
    }

    #[test]
    fn response_has_id_without_method() {
        assert_eq!(classify(&json!({"id":1,"result":{}})), Frame::Response);
    }

    #[test]
    fn garbage_is_dropped() {
        assert_eq!(classify(&json!({"hello":"world"})), Frame::Garbage);
    }

    #[test]
    fn sidecar_args_add_relay_only_when_configured() {
        assert_eq!(sidecar_args(None), ["app-server", "--listen", "stdio://"]);
        assert_eq!(
            sidecar_args(Some("wss://r/connect?session=x")),
            [
                "app-server",
                "--listen",
                "stdio://",
                "--relay",
                "wss://r/connect?session=x"
            ]
        );
    }

    /// env 是显式覆盖:非空即赢,落盘值被忽略。
    #[test]
    fn resolve_relay_prefers_a_non_blank_env_value() {
        assert_eq!(
            resolve_relay(
                Some("wss://env/connect?session=e"),
                Some("wss://stored/connect?session=s")
            )
            .as_deref(),
            Some("wss://env/connect?session=e")
        );
        // 两侧都 trim:env 里的空白被剥掉后仍是非空,照样优先。
        assert_eq!(
            resolve_relay(Some("  wss://env  "), Some("wss://stored")).as_deref(),
            Some("wss://env")
        );
        // env 为空白等于未设置,让位给落盘值。
        assert_eq!(
            resolve_relay(Some("   "), Some("wss://stored  ")).as_deref(),
            Some("wss://stored")
        );
    }

    /// 无 env 时用落盘值;空白落盘值等于未设置。
    #[test]
    fn resolve_relay_uses_the_stored_value_when_env_is_unset() {
        assert_eq!(
            resolve_relay(None, Some("  wss://stored/connect?session=s  ")).as_deref(),
            Some("wss://stored/connect?session=s")
        );
        assert_eq!(resolve_relay(Some(""), Some("")), None);
        assert_eq!(resolve_relay(None, Some("  ")), None);
    }

    /// 两个来源都空 → None,即今日的纯 stdio 行为。
    #[test]
    fn resolve_relay_is_none_when_both_sources_are_empty() {
        assert_eq!(resolve_relay(None, None), None);
    }

    /// `resolve_relay` 只读入参,不碰进程 env——三分支因此可并行测。
    #[test]
    fn resolve_relay_reads_only_its_arguments() {
        let _guard = RELAY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var("YI_AGENT_RELAY").ok();
        std::env::set_var("YI_AGENT_RELAY", "wss://env/connect?session=e");
        assert_eq!(
            resolve_relay(None, Some("wss://stored")).as_deref(),
            Some("wss://stored"),
            "the env var must not leak into the pure resolver"
        );
        restore_relay_env(previous);
    }

    /// 落盘往返:save 后 load 读回同一个值,写入的是 `<实例 home>/preferences.json`。
    #[test]
    fn saving_the_relay_url_round_trips_through_the_preferences_file() {
        let dir = tempfile::TempDir::new().unwrap();
        save_relay_url(dir.path(), Some("wss://r/connect?session=x")).unwrap();
        assert!(dir.path().join("preferences.json").is_file());
        assert_eq!(
            load_relay_url(dir.path()).as_deref(),
            Some("wss://r/connect?session=x")
        );
    }

    /// `None` / 空白 → 删除键,而不是留空串。清除即回到纯 stdio。
    #[test]
    fn saving_an_empty_relay_url_removes_the_key() {
        for clear in [None, Some(""), Some("   ")] {
            let dir = tempfile::TempDir::new().unwrap();
            save_relay_url(dir.path(), Some("wss://r/connect?session=x")).unwrap();
            save_relay_url(dir.path(), clear).unwrap();
            assert_eq!(load_relay_url(dir.path()), None, "clear: {clear:?}");
            let text = std::fs::read_to_string(dir.path().join("preferences.json")).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert!(
                value.get("relay_url").is_none(),
                "a cleared key must be removed: {text}"
            );
        }
    }

    /// 读-改-写:侧车偏好文件里的 theme/值守/subagent_runtime 必须原样保留。
    #[test]
    fn saving_the_relay_url_preserves_unrelated_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("preferences.json"),
            r#"{"theme":"light","board_watchman_enabled":false,"subagent_runtime":"never"}"#,
        )
        .unwrap();
        save_relay_url(dir.path(), Some("wss://r/connect?session=x")).unwrap();

        let text = std::fs::read_to_string(dir.path().join("preferences.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["relay_url"], "wss://r/connect?session=x");
        assert_eq!(value["theme"], "light");
        assert_eq!(value["board_watchman_enabled"], false);
        assert_eq!(value["subagent_runtime"], "never");
    }

    /// 坏文件回退「未设置」,且覆盖写会把它修好,绝不阻断侧车启动。
    #[test]
    fn a_broken_preferences_file_reads_as_no_relay() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("preferences.json"), "not json").unwrap();
        assert_eq!(load_relay_url(dir.path()), None);

        save_relay_url(dir.path(), Some("wss://r/connect?session=x")).unwrap();
        assert_eq!(
            load_relay_url(dir.path()).as_deref(),
            Some("wss://r/connect?session=x")
        );
    }

    /// 落盘不留临时文件，且跨进程锁文件 `.preferences.json.lock` 留在同目录。
    #[test]
    fn saving_the_relay_url_leaves_no_temp_file_behind() {
        let dir = tempfile::TempDir::new().unwrap();
        save_relay_url(dir.path(), Some("wss://r/connect?session=x")).unwrap();
        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let stray: Vec<&String> = entries
            .iter()
            .filter(|name| {
                name.as_str() != "preferences.json" && name.as_str() != ".preferences.json.lock"
            })
            .collect();
        assert!(
            stray.is_empty(),
            "no temp file may survive a save: {stray:?}"
        );
        assert!(
            dir.path().join(".preferences.json.lock").is_file(),
            "the cross-process lock file must live beside preferences.json"
        );
    }

    // ---- 多槽位事件名与路由（计划 01 · Task 5）----

    #[test]
    fn event_names_are_per_slot() {
        let local = event_name(EventKind::Message, &ProfileKey::Local);
        let remote = event_name(EventKind::Message, &ProfileKey::Remote("alpha".into()));
        assert_eq!(local, "app-server://message/local");
        assert_eq!(remote, "app-server://message/alpha");
        assert_ne!(local, remote);
    }

    /// 本地槽位必须保持历史事件名 `app-server://message`（无后缀）。
    ///
    /// 但设计要求统一为 `/local`；这里锁定**新的**约定，并显式记录与旧名的
    /// 差异，防止有人为了让旧前端继续工作而把本地槽位改回无后缀、从而让
    /// 「本地」在前后端有第二套命名。
    #[test]
    fn local_slot_keeps_the_historical_event_prefix() {
        for kind in [EventKind::Message, EventKind::Request, EventKind::Status] {
            let name = event_name(kind, &ProfileKey::Local);
            assert!(
                name.starts_with(&format!("app-server://{}", kind.as_str())),
                "{name} must keep the app-server://{} prefix",
                kind.as_str()
            );
            assert_eq!(name, format!("app-server://{}/local", kind.as_str()));
        }
    }

    /// 往未登记的槽位写 RPC 必须**报错**，不能静默写入别的槽位。
    ///
    /// 静默误投会导致「发给远端项目 A 的请求被执行在本地项目上」这类数据损坏。
    #[test]
    fn writing_to_an_unknown_slot_is_an_error_not_a_silent_misdelivery() {
        let state = Sidecar::new();
        let result = tauri::async_runtime::block_on(write_line_async(
            &state,
            &ProfileKey::Remote("nobody-home".into()),
            &serde_json::json!({"jsonrpc":"2.0","id":1,"method":"ping","params":{}}),
        ));
        let err = result.expect_err("unknown slot must fail");
        assert!(
            err.contains("nobody-home"),
            "error must name the slot so the UI can tell which project broke: {err}"
        );
    }

    /// 读一行 `cat` 回显的 stdout 字节（测试辅助）。
    #[cfg(unix)]
    async fn read_echo_line(rx: &mut tauri::async_runtime::Receiver<CommandEvent>) -> Vec<u8> {
        loop {
            match rx.recv().await {
                Some(CommandEvent::Stdout(bytes)) => break bytes,
                Some(_) => continue,
                None => panic!("cat exited before echoing the written line"),
            }
        }
    }

    /// `rpc` / `rpc_respond` 的异步命令路径：真实写入一整行 JSON + `\n`，
    /// 未知槽位返回带槽位名的错误。
    ///
    /// 在 mock app 上起一个 `cat` 子进程充当"sidecar 的 stdin"：
    /// `cat` 会把写进去的字节原样回显到 stdout，使测试验证的是真实的 pipe 写入
    /// 路径（序列化、追加换行、取槽位锁、`SidecarChild::write_stdin`），而不是
    /// mock 出来的假句柄。
    #[cfg(unix)]
    #[tokio::test]
    async fn rpc_async_writes_complete_line_and_errors_on_unknown_slot() {
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_shell::init())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("mock app with the shell plugin");
        app.manage(Sidecar::new());

        let cat = std::process::Command::new("cat");
        let (mut rx, child) =
            SidecarChild::spawn_with_process_group(cat).expect("spawn cat as a stand-in sidecar");
        app.state::<Sidecar>()
            .set_slot(ProfileKey::Local, Arc::new(Mutex::new(Some(child))));

        // rpc 路径：写入一条 JSON-RPC 请求行。
        rpc(
            app.state::<Sidecar>(),
            "local".into(),
            7,
            "ping".into(),
            json!({ "x": 1 }),
        )
        .await
        .expect("rpc write must succeed");
        let echoed = tokio::time::timeout(Duration::from_secs(5), read_echo_line(&mut rx))
            .await
            .expect("timed out waiting for cat to echo the rpc line");
        assert!(
            echoed.ends_with(b"\n"),
            "a written frame must end with a newline: {:?}",
            String::from_utf8_lossy(&echoed)
        );
        let value: Value =
            serde_json::from_slice(&echoed).expect("echoed bytes must be one JSON frame");
        assert_eq!(
            value,
            json!({"jsonrpc":"2.0","id":7,"method":"ping","params":{"x":1}})
        );

        // rpc_respond 路径：写入一条对反向请求的应答行。
        rpc_respond(
            app.state::<Sidecar>(),
            "local".into(),
            "req-1".into(),
            json!({ "ok": true }),
        )
        .await
        .expect("rpc_respond write must succeed");
        let echoed = tokio::time::timeout(Duration::from_secs(5), read_echo_line(&mut rx))
            .await
            .expect("timed out waiting for cat to echo the rpc_respond line");
        let value: Value =
            serde_json::from_slice(&echoed).expect("echoed bytes must be one JSON frame");
        assert_eq!(
            value,
            json!({"jsonrpc":"2.0","id":"req-1","result":{"ok":true}})
        );

        // 未知槽位：两个命令都必须报错，且错误里带上槽位名。
        for err in [
            rpc(
                app.state::<Sidecar>(),
                "nobody-home".into(),
                1,
                "ping".into(),
                json!({}),
            )
            .await
            .expect_err("rpc must reject an unknown slot"),
            rpc_respond(
                app.state::<Sidecar>(),
                "nobody-home".into(),
                "req-1".into(),
                json!({}),
            )
            .await
            .expect_err("rpc_respond must reject an unknown slot"),
        ] {
            assert!(
                err.contains("nobody-home"),
                "error must name the slot so the UI can tell which project broke: {err}"
            );
        }

        // 结束 cat：取走句柄并关停，避免测试留下孤儿进程。
        if let Ok(cell) = app.state::<Sidecar>().slot_cell(&ProfileKey::Local) {
            if let Some(child) = cell.lock().unwrap().take() {
                shutdown_sidecar_children(vec![child], Duration::from_millis(200));
            }
        }
    }

    // ---- sidecar 两阶段关停与进程组回收（计划 04 · Task 5）----

    /// 轮询等待文件出现非空内容（最多 `deadline`），返回读到的内容。
    #[cfg(unix)]
    fn wait_for_nonempty_file(path: &std::path::Path, deadline: Duration) -> Option<String> {
        let started = std::time::Instant::now();
        loop {
            if let Ok(text) = std::fs::read_to_string(path) {
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
            if started.elapsed() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 轮询等待 `pid` 消失（`ESRCH`），最多 `deadline`。
    #[cfg(unix)]
    fn wait_until_pid_dead(pid: u32, deadline: Duration) -> bool {
        let started = std::time::Instant::now();
        loop {
            if !pid_alive(pid) {
                return true;
            }
            if started.elapsed() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 用 `sh -c <script>` 起一个测试子进程（走与生产相同的进程组隔离 spawn）。
    #[cfg(unix)]
    fn spawn_shell_sidecar(script: &str) -> SidecarChild {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", script]);
        let (rx, child) = SidecarChild::spawn_with_process_group(cmd).expect("spawn test shell");
        // 这些测试不读事件流：丢掉接收端，让 reader 线程的 send 立刻失败而不是阻塞。
        drop(rx);
        child
    }

    /// 阶段一（优雅）：SIGTERM 能送到直接子进程，让它自己的 trap 收尾，
    /// 而不是一上来就 SIGKILL。
    #[cfg(unix)]
    #[test]
    fn sidecar_graceful_shutdown_allows_sigterm_handler_to_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag = dir.path().join("cleanup.log");
        let ready = dir.path().join("ready.log");
        let script = format!(
            "trap 'echo clean > \"{}\"; exit 0' TERM; echo ready > \"{}\"; while :; do sleep 0.05; done",
            flag.display(),
            ready.display()
        );
        let child = spawn_shell_sidecar(&script);
        let pid = child.pid();
        wait_for_nonempty_file(&ready, Duration::from_secs(5))
            .expect("the shell must arm its SIGTERM trap before the test shuts it down");

        shutdown_sidecar_children(vec![child], Duration::from_secs(1));

        let contents = std::fs::read_to_string(&flag).unwrap_or_default();
        assert!(
            contents.contains("clean"),
            "the child's SIGTERM trap must have run (flag {flag:?} = {contents:?})"
        );
        assert!(
            wait_until_pid_dead(pid, Duration::from_secs(2)),
            "direct child {pid} must be gone after shutdown"
        );
    }

    /// 组长已退出但后代仍持有 stdout/stderr 时，waiter 必须立刻发布退出状态：
    /// 否则关停会误判组长还在跑，白等满整个宽限期。
    #[cfg(unix)]
    #[test]
    fn sidecar_publishes_exit_before_pipe_readers_finish() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pidfile = dir.path().join("holder.pid");
        // 组长退出但派生一个继承 stdout/stderr 的 Sleep 30 宿住管道。
        let script = format!("sleep 30 & echo $! > \"{}\"; exit 0", pidfile.display());
        let child = spawn_shell_sidecar(&script);
        let direct = child.pid();
        let recorded = wait_for_nonempty_file(&pidfile, Duration::from_secs(5))
            .expect("the shell must publish its pipe-holding descendant pid");
        let holder: u32 = recorded.trim().parse().expect("numeric holder pid");

        // 宽限期故意设得很大：只有 waiter 及时发布状态，关停才不会被拖满。
        let started = Instant::now();
        shutdown_sidecar_children(vec![child], Duration::from_secs(30));
        let elapsed = started.elapsed();

        // 收尾强杀进程组，别把 holder 留成孤儿。
        unsafe { libc::kill(-(direct as i32), libc::SIGKILL) };
        assert!(
            elapsed < Duration::from_secs(5),
            "graceful phase must not wait the full grace when the leader already exited (took {elapsed:?})"
        );
        assert!(
            wait_until_pid_dead(holder, Duration::from_secs(2)),
            "the process group must be force-killed once the leader is gone"
        );
    }

    /// 阶段二（兜底）：忽略 SIGTERM 的组长在宽限期后被整组 SIGKILL，
    /// 连同它派生的孙进程（同一个进程组）一起回收。
    #[cfg(unix)]
    #[test]
    fn sidecar_force_fallback_reaps_stubborn_process_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pidfile = dir.path().join("grandchild.pid");
        let script = format!(
            "trap '' TERM; sleep 30 >/dev/null 2>&1 & echo $! > \"{}\"; while :; do sleep 0.05; done",
            pidfile.display()
        );
        let child = spawn_shell_sidecar(&script);
        let direct = child.pid();
        let recorded = wait_for_nonempty_file(&pidfile, Duration::from_secs(5))
            .expect("the stubborn shell must publish its grandchild pid");
        let grandchild: u32 = recorded.trim().parse().expect("numeric grandchild pid");

        shutdown_sidecar_children(vec![child], Duration::from_millis(200));

        assert!(
            wait_until_pid_dead(direct, Duration::from_secs(2)),
            "direct child {direct} must be force-killed after the grace window"
        );
        assert!(
            wait_until_pid_dead(grandchild, Duration::from_secs(2)),
            "grandchild {grandchild} must be reaped with the process group"
        );
    }

    /// 异步命令不得占住异步执行器线程等待槽位锁。
    ///
    /// 让另一个线程持住槽位锁 200ms（模拟慢写入 / 远端 SSH 管道背压），再在
    /// 50ms 超时内轮询 `write_line_async`：若阻塞写发生在当前 async 线程里，
    /// 轮询会卡到锁释放后直接完成（得到 `Ok(Err(...))`）；只有把阻塞写交给
    /// `spawn_blocking`，future 才会在等待期间保持 pending、让超时先触发。
    #[tokio::test]
    async fn write_line_async_yields_the_executor_while_the_slot_lock_is_busy() {
        let state = Sidecar::new();
        let cell: Arc<Mutex<Option<SidecarChild>>> = Arc::new(Mutex::new(None));
        state.set_slot(ProfileKey::Local, Arc::clone(&cell));

        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let cell = Arc::clone(&cell);
            std::thread::spawn(move || {
                let _guard = cell.lock().unwrap();
                acquired_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(200));
            })
        };
        acquired_rx.recv().unwrap();

        let outcome = tokio::time::timeout(
            Duration::from_millis(50),
            write_line_async(
                &state,
                &ProfileKey::Local,
                &json!({"jsonrpc":"2.0","id":1,"method":"ping","params":{}}),
            ),
        )
        .await;
        assert!(
            outcome.is_err(),
            "the write must yield to the executor instead of blocking it on the slot lock; got {outcome:?}"
        );

        holder.join().unwrap();
    }

    /// 槽位状态只反映该槽位，不会因别的槽位有空句柄而误报。
    ///
    /// 「有句柄」**不再**等于 `connected`：进程起了但没握手的槽位是
    /// `Connecting`，而从未安装过的槽位是 `Disconnected`。
    #[test]
    fn state_is_per_slot() {
        let state = Sidecar::new();
        state.set_slot(ProfileKey::Local, Arc::new(Mutex::new(None)));
        state.store_state(&ProfileKey::Local, SlotState::Connecting);
        assert_eq!(state.state_of(&ProfileKey::Local), SlotState::Connecting);
        assert_eq!(
            state.state_of(&ProfileKey::Remote("alpha".into())),
            SlotState::Disconnected
        );
    }

    /// 槽位级运行版本表：每个槽位独立，清除只影响自己。
    #[test]
    fn running_version_is_tracked_and_cleared_per_slot() {
        let state = Sidecar::new();
        let a = ProfileKey::Remote("a".into());
        let b = ProfileKey::Remote("b".into());
        assert_eq!(state.running_version(&a), None);
        state.set_running_version(&a, "0.1.31".to_string());
        assert_eq!(state.running_version(&a).as_deref(), Some("0.1.31"));
        assert_eq!(state.running_version(&b), None);
        state.clear_running_version(&a);
        assert_eq!(state.running_version(&a), None);
    }

    // 闸门本身的真值表在 `remote::rpc` 里测（它现在是纯函数，注入两个输入
    // 就能穷举）；这里只留槽位语义。

    /// 槽位键不能因为 id 恰好叫 `local` 就撞上本地槽位。
    #[test]
    fn a_remote_slot_key_is_never_the_local_key() {
        assert_ne!(ProfileKey::Remote("local".into()), ProfileKey::Local);
        assert_eq!(slot_key("local"), ProfileKey::Local);
        assert_eq!(slot_key("local"), slot_key("local"));
        assert_ne!(slot_key("proj-foo"), ProfileKey::Local);
    }

    #[test]
    fn remote_status_starts_disconnected_for_an_unknown_server() {
        let state = Sidecar::new();
        assert_eq!(
            state.state_of(&ProfileKey::Remote("nope".into())),
            SlotState::Disconnected
        );
    }

    /// 设置页的红字要回答「现在为什么没连上」，所以只留最后一次原因。
    #[test]
    fn the_last_error_is_overwritten_by_a_newer_one() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("a".into());
        state.note_error(&key, "ssh: connect: timed out");
        state.note_error(&key, "permission denied");
        assert_eq!(state.last_error(&key).as_deref(), Some("permission denied"));
    }

    /// 起进程成功后必须清掉：留着旧原因会让已连上的项目一直显示红字。
    #[test]
    fn a_successful_spawn_clears_the_previous_error() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("a".into());
        state.note_error(&key, "ssh: connect: timed out");
        state.clear_error(&key);
        assert_eq!(state.last_error(&key), None);
    }

    /// 一个项目的错误不得显示在另一个项目上——多项目并行时这是误导性最强的
    /// 一类 bug：用户点 A 却看到 B 的报错。
    #[test]
    fn errors_do_not_leak_between_slots() {
        let state = Sidecar::new();
        let a = ProfileKey::Remote("a".into());
        let b = ProfileKey::Remote("b".into());
        state.note_error(&a, "boom");
        assert_eq!(state.last_error(&b), None);
        state.clear_error(&b);
        assert_eq!(state.last_error(&a).as_deref(), Some("boom"));
    }

    /// 本地槽位**天生**就是 desired：App 一起来就要有 sidecar。
    ///
    /// 回归 `05234ef9`：`desired` 是空集，而只有 `remote_connect` 会写它，
    /// 于是 `setup` 里 `spawn(Local)` 的监督循环第一轮就问出「不需要」，
    /// 打印 `[local] no longer desired; supervisor stops` 后直接退出——
    /// 侧车从未 spawn，界面永远停在「连接失败，正在重试」。
    #[test]
    fn the_local_slot_is_desired_from_construction() {
        let state = Sidecar::new();
        assert!(
            state.is_desired(&ProfileKey::Local),
            "本地槽位不需要任何人标记：App 启动就该有 sidecar"
        );
    }

    /// App 退出时监督循环必须停下。
    ///
    /// 与 `desired` 的区别是这里不可撤销：`desired` 回答「用户还想连着吗」，
    /// 用户随时能再打开；`shutting_down` 回答「App 是不是已经在退出」。退出
    /// 流程正在杀 sidecar，此时重生等于让退出永远收不干净。
    #[test]
    fn shutting_down_stops_every_slot_from_being_desired() {
        let state = Sidecar::new();
        let remote = ProfileKey::Remote("proj-foo".into());
        state.mark_desired(&remote);
        assert!(!state.is_shutting_down());

        // 直接置位（`begin_shutdown` 需要 AppHandle，这里测的是它留下的状态）。
        state
            .shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);

        assert!(state.is_shutting_down());
        assert!(
            state.is_desired(&ProfileKey::Local),
            "desired 仍未撤销：监督循环靠 shutting_down 先判定"
        );
    }

    /// 崩溃后是否重生，只看两件事：还想不想要、是不是在退出。
    ///
    /// `sidecar crash/respawn` 的真实进程路径需要 AppHandle，这里锁定它的判定
    /// 依据：正常崩溃必须重生，退出流程中的崩溃必须被拦下——否则正在被杀的
    /// 进程会在退出途中被重新拉起。
    #[test]
    fn a_crash_respawns_only_while_the_app_is_not_quitting() {
        let state = Sidecar::new();
        let key = ProfileKey::Local;
        assert!(
            should_respawn(&state, &key),
            "a live slot should be started"
        );

        // 模拟一次崩溃：句柄被清空、意图仍在 → 应当重生。
        state.set_slot(key.clone(), Arc::new(Mutex::new(None)));
        state.note_error(&key, "exited with code 1");
        assert!(
            should_respawn(&state, &key),
            "a crash alone must not stop the supervisor"
        );

        // 用户断开（撤销意图）→ 不重生。
        state.unmark_desired(&key);
        assert!(!should_respawn(&state, &key));
        state.mark_desired(&key);

        // App 开始退出 → 即使仍「想要」也不重生。
        state
            .shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!should_respawn(&state, &key));
    }

    /// 强制重装的 `--replace` 只作用于**下一次** spawn。
    ///
    /// 语义（spec §5.1）：`connect_remote(force_reinstall: true)` 之后第一次拉起
    /// 必须 `--replace`，把远端可能跑着的旧常驻进程换掉；此后的监督循环自动重连
    /// 必须回到不带 `--replace`（网络闪断不该重启一个健康的常驻进程）。
    #[test]
    fn pending_replace_is_consumed_by_one_spawn_only() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("gpu".into());
        assert!(
            !state.take_pending_replace(&key),
            "nothing pending before a forced reinstall"
        );

        state.mark_pending_replace(&key);
        assert!(
            state.take_pending_replace(&key),
            "the first spawn after a forced reinstall must carry --replace"
        );
        assert!(
            !state.take_pending_replace(&key),
            "a later supervisor respawn must not restart the daemon again"
        );
        assert!(
            !state.take_pending_replace(&ProfileKey::Remote("other".into())),
            "the flag is per slot"
        );
    }

    /// `app-server stop` 的退出码判定：0 与 127 都算「没有在跑」，其余是真失败。
    #[test]
    fn remote_stop_verdict_treats_a_missing_binary_as_not_running() {
        assert_eq!(stop_verdict(Some(0), ""), Ok(()));
        assert_eq!(
            stop_verdict(
                Some(127),
                "sh: 1: /home/u/.yi-agent/bin/0.1.31/yi-agent: not found"
            ),
            Ok(()),
            "远端没装这一版二进制时，stop 的目的（没有服务在跑）已经达成"
        );
        let failed = stop_verdict(Some(1), "ssh: connect to host 10.0.0.5 port 22: refused")
            .expect_err("a real failure must surface");
        assert!(failed.contains("1"), "{failed}");
        assert!(failed.contains("refused"), "{failed}");
        assert!(stop_verdict(None, "killed by signal 9").is_err());
    }

    /// `remote_stop_server` 必须在**任何副作用之前**过闸。
    ///
    /// 原先那条 `every_remote_command_is_gated_or_is_cleanup` 静态审计已经删掉
    /// （闸门现在由 `RemoteGateToken` 收口：helper 的签名要令牌，漏闸就编译不过）。
    /// 这条只补上令牌管不到的那一半——入口那一条 `remote_gate()?` 语句的位置：
    /// `remote_stop_server` 收 `AppHandle`，`#[tauri::command]` 把它按 `Wry`
    /// 单态化，行为级测不到它的拒绝路径（同 `remote_connect` / `remote_status`）。
    #[test]
    fn remote_stop_server_gates_before_any_side_effect() {
        let source = include_str!("bridge.rs");
        let entry = source
            .find("pub async fn remote_stop_server")
            .expect("remote_stop_server must exist in bridge.rs");
        let body = &source[entry..];
        let gate = body
            .find("remote_gate()?")
            .expect("remote_stop_server must call remote_gate()");
        let delegate = body
            .find("stop_remote_server(gate")
            .expect("remote_stop_server must hand the token to its helper");
        assert!(gate < delegate, "the gate must come before the helper call");
        // 闸门失败即返回：`?` 不能丢。
        assert!(
            body[..delegate].contains("remote_gate()?;"),
            "a bare `remote_gate()` would not stop the command: {body:?}"
        );
    }

    /// 用户主动断开后，监督循环必须能看出「这次不该重连」。
    #[test]
    fn disconnecting_revokes_the_desired_flag() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("proj-foo".into());
        state.mark_desired(&key);
        assert!(state.is_desired(&key));
        assert!(state.unmark_desired(&key));
        assert!(
            !state.is_desired(&key),
            "a disconnected slot must stay down"
        );
    }

    /// 一个槽位的断开不得影响另一个槽位——多项目并行时这是数据完整性问题。
    #[test]
    fn revoking_one_slot_leaves_the_others_desired() {
        let state = Sidecar::new();
        let a = ProfileKey::Remote("a".into());
        let b = ProfileKey::Remote("b".into());
        state.mark_desired(&a);
        state.mark_desired(&b);
        state.unmark_desired(&a);
        assert!(!state.is_desired(&a));
        assert!(
            state.is_desired(&b),
            "another project must keep reconnecting"
        );
    }

    // ---- 关开关后的清理（计划 01 · Task 9）----

    /// 关掉开关必须同时撤销「希望连着」与槽位登记。
    ///
    /// 只杀进程不撤销意图 = 监督循环在 200ms 后重新拉起 ssh，用户看到的正是
    /// 「开关关了但远端还在跑」。只撤销意图不摘槽位 = `remote_status` 继续报
    /// 一个早已死掉的槽位。
    #[test]
    fn revoking_a_remote_slot_clears_both_intent_and_registration() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("proj-foo".into());
        state.set_slot(key.clone(), Arc::new(Mutex::new(None)));
        state.mark_desired(&key);

        // `kill_remote_slots` 的三步，按同一顺序。
        assert!(state.unmark_desired(&key));
        state.remove_slot(&key);

        assert!(!state.is_desired(&key), "a revoked slot must not respawn");
        assert_eq!(state.state_of(&key), SlotState::Disconnected);
        assert!(state.keys().is_empty());
    }

    /// 本地槽位不受远端清理影响：它跟 flag 无关，必须一直活着。
    #[test]
    fn clearing_remote_slots_keeps_the_local_one() {
        let state = Sidecar::new();
        state.set_slot(ProfileKey::Local, Arc::new(Mutex::new(None)));
        state.set_slot(ProfileKey::Remote("a".into()), Arc::new(Mutex::new(None)));
        state.set_slot(ProfileKey::Remote("b".into()), Arc::new(Mutex::new(None)));

        let remotes: Vec<ProfileKey> = state
            .keys()
            .into_iter()
            .filter(|key| matches!(key, ProfileKey::Remote(_)))
            .collect();
        assert_eq!(remotes.len(), 2, "both remote slots must be found");
        for key in remotes {
            state.remove_slot(&key);
        }

        assert_eq!(state.keys(), vec![ProfileKey::Local]);
    }

    // ---- 槽位化的重试策略（计划 03 · Task 1）----

    /// 本地行为必须逐字不变：这是重构打底的前提，改了就是回归。
    #[test]
    fn local_backoff_keeps_its_five_second_cap() {
        assert_eq!(
            next_restart_delay_for(&ProfileKey::Local, 10),
            Duration::from_millis(5_000)
        );
    }

    /// 远端的失败原因通常是网络断/服务器关机，5s 一次的 ssh 只是白撞。
    #[test]
    fn remote_backoff_climbs_to_sixty_seconds() {
        let key = ProfileKey::Remote("p".into());
        assert_eq!(next_restart_delay_for(&key, 0), Duration::from_millis(200));
        assert_eq!(next_restart_delay_for(&key, 9), Duration::from_secs(60));
        // 上限是硬顶，不能因为移位溢出回绕成一个小值。
        assert_eq!(next_restart_delay_for(&key, 1_000), Duration::from_secs(60));
    }

    /// 更新前清理的等待必须有上限：进程迟迟不退时也不能把更新卡死。
    #[test]
    fn prepare_for_update_wait_returns_true_when_processes_exit() {
        let app = tauri::test::mock_app();
        app.manage(Sidecar::new());
        let pids = [4242u32];
        let calls = std::sync::atomic::AtomicU32::new(0);
        let alive = |_: u32| calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2;
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        let exited =
            tauri::async_runtime::block_on(wait_for_pids_exit_with(&pids, deadline, &alive));
        assert!(exited, "must report exit once the process is gone");
    }

    #[test]
    fn prepare_for_update_wait_caps_at_the_deadline() {
        let pids = [4242u32];
        let alive = |_: u32| true;
        let started = std::time::Instant::now();
        let deadline = started + Duration::from_millis(80);
        let exited =
            tauri::async_runtime::block_on(wait_for_pids_exit_with(&pids, deadline, &alive));
        assert!(!exited, "still-alive process must time out");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(70) && elapsed < Duration::from_secs(1),
            "the wait must cap at the deadline, took {elapsed:?}"
        );
    }

    #[test]
    fn prepare_for_update_is_a_noop_without_a_sidecar_state() {
        let app = tauri::test::mock_app();
        tauri::async_runtime::block_on(prepare_for_update_impl(
            app.handle(),
            Duration::from_millis(50),
        ))
        .expect("no sidecar state must still succeed");
    }

    /// `prepare_for_update` 必须先置位 `shutting_down`，否则被杀进程会被监督循环
    /// 立刻拉回来（与退出路径同一顺序保证）。
    #[test]
    fn prepare_for_update_stops_supervisors_before_killing() {
        let app = tauri::test::mock_app();
        app.manage(Sidecar::new());
        tauri::async_runtime::block_on(prepare_for_update_impl(
            app.handle(),
            Duration::from_millis(50),
        ))
        .expect("must succeed");
        let state = app.state::<Sidecar>();
        assert!(state.is_shutting_down());
        assert!(!state.is_desired(&ProfileKey::Local));
    }

    /// 远端连续失败这么多次后停止自动重试，转「断线」让人手动重连（spec §4.3）。
    #[test]
    fn remote_gives_up_after_five_consecutive_failures() {
        let key = ProfileKey::Remote("p".into());
        assert!(should_retry(&key, 4), "the 5th attempt still happens");
        assert!(
            !should_retry(&key, 5),
            "after 5 failures stop hammering the server"
        );
    }

    #[test]
    fn local_never_gives_up() {
        assert!(should_retry(&ProfileKey::Local, 1_000));
    }

    /// 远端握手超时只对「还没连上的远端槽位」生效：本机槽位与已经连上的远端
    /// 都不该被 30s 的握手期限掐断。
    #[test]
    fn remote_handshake_deadline_only_applies_to_unconnected_remote_slots() {
        let now = tokio::time::Instant::now();
        let timeout = Duration::from_secs(30);
        let remote = ProfileKey::Remote("gpu".to_string());

        assert_eq!(
            remote_handshake_deadline(&remote, false, now, timeout),
            Some(now + timeout)
        );
        assert_eq!(remote_handshake_deadline(&remote, true, now, timeout), None);
        assert_eq!(
            remote_handshake_deadline(&ProfileKey::Local, false, now, timeout),
            None
        );
    }

    /// `SlotState` → 事件载荷：状态串必须与 CONTRACTS.md 逐字一致。
    #[test]
    fn slot_states_map_to_the_contract_strings() {
        assert_eq!(SlotState::Disconnected.as_str(), "disconnected");
        assert_eq!(SlotState::Connecting.as_str(), "connecting");
        assert_eq!(SlotState::Connected.as_str(), "connected");
        assert_eq!(
            SlotState::Installing {
                stage: "downloading".into(),
                progress: None,
            }
            .as_str(),
            "installing"
        );
    }

    /// `stage` 只出现在 `Installing` 上，且四种阶段名是外部契约。
    #[test]
    fn only_the_installing_state_carries_a_stage() {
        for stage in ["probing", "downloading", "uploading", "unpacking"] {
            let payload = status_payload(
                &SlotState::Installing {
                    stage: stage.to_string(),
                    progress: None,
                },
                None,
                None,
                None,
            );
            assert_eq!(payload.state, "installing");
            assert_eq!(payload.stage.as_deref(), Some(stage));
        }
        for state in [
            SlotState::Disconnected,
            SlotState::Connecting,
            SlotState::Connected,
        ] {
            let payload = status_payload(&state, None, None, None);
            assert_eq!(payload.stage, None, "{state:?} must not claim a stage");
        }
    }

    /// 序列化后的字段名是 camelCase：前端读的是 `errorCode`，不是 `error_code`。
    #[test]
    fn the_status_payload_serializes_to_the_contract_shape() {
        let payload = status_payload(
            &SlotState::Installing {
                stage: "uploading".to_string(),
                progress: None,
            },
            Some("boom".to_string()),
            Some("host_key_untrusted".to_string()),
            None,
        );
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["state"], "installing");
        assert_eq!(value["stage"], "uploading");
        assert_eq!(value["reason"], "boom");
        assert_eq!(value["errorCode"], "host_key_untrusted");
        assert!(value.get("error_code").is_none(), "{value}");
    }

    /// 没有的可选字段不该出现（而不是出现为 `null`）：前端据此区分「没设置」。
    #[test]
    fn absent_optional_fields_are_omitted_from_the_payload() {
        let value =
            serde_json::to_value(status_payload(&SlotState::Connected, None, None, None)).unwrap();
        assert_eq!(value, serde_json::json!({"state": "connected"}));
    }

    /// `runningVersion` 是可选契约：有值才出现（camelCase），没有就整键缺席。
    #[test]
    fn status_payload_includes_running_version_only_when_present() {
        let with_ver = status_payload(
            &SlotState::Connected,
            None,
            None,
            Some("0.1.31".to_string()),
        );
        let json = serde_json::to_value(&with_ver).unwrap();
        assert_eq!(json["runningVersion"], "0.1.31");

        let without_ver = status_payload(&SlotState::Disconnected, None, None, None);
        let json = serde_json::to_value(&without_ver).unwrap();
        assert!(json.get("runningVersion").is_none());
    }

    /// 进度字段是可选契约：None 时整键缺席，Some 时 camelCase 且数值字段齐备。
    #[test]
    fn status_payload_omits_progress_when_none_and_serializes_camel_case_when_some() {
        let without = status_payload(
            &SlotState::Installing {
                stage: "uploading".to_string(),
                progress: None,
            },
            None,
            None,
            None,
        );
        let value = serde_json::to_value(&without).unwrap();
        assert_eq!(value["state"], "installing");
        assert_eq!(value["stage"], "uploading");
        assert!(value.get("progress").is_none(), "{value}");

        let progress = InstallProgress {
            transferred_bytes: 512,
            total_bytes: Some(2048),
            bytes_per_sec: Some(1024),
            resumed: Some(true),
            mode: Some("delta-zstd".to_string()),
            detail: None,
        };
        let with = status_payload(
            &SlotState::Installing {
                stage: "uploading".to_string(),
                progress: Some(progress.clone()),
            },
            None,
            None,
            None,
        );
        let value = serde_json::to_value(&with).unwrap();
        assert_eq!(value["state"], "installing");
        assert_eq!(value["stage"], "uploading");
        assert_eq!(
            value["progress"],
            serde_json::json!({
                "transferredBytes": 512,
                "totalBytes": 2048,
                "bytesPerSec": 1024,
                "resumed": true,
                "mode": "delta-zstd",
            })
        );
        assert_eq!(with.progress, Some(progress));

        // Optional inner fields are omitted, never `null`.
        let minimal = InstallProgress {
            transferred_bytes: 0,
            total_bytes: None,
            bytes_per_sec: None,
            resumed: None,
            mode: None,
            detail: None,
        };
        let value = serde_json::to_value(&minimal).unwrap();
        assert_eq!(value, serde_json::json!({ "transferredBytes": 0 }));
    }

    #[test]
    fn install_progress_serializes_detail_only_when_present() {
        let with_detail = InstallProgress {
            transferred_bytes: 0,
            total_bytes: None,
            bytes_per_sec: None,
            resumed: None,
            mode: Some("zigbuild".to_string()),
            detail: Some("yi-agent-app-server (18, 12s)".to_string()),
        };
        let v = serde_json::to_value(&with_detail).unwrap();
        assert_eq!(v["detail"], "yi-agent-app-server (18, 12s)");
        assert_eq!(v["mode"], "zigbuild");

        let without_detail = InstallProgress {
            transferred_bytes: 100,
            total_bytes: Some(200),
            bytes_per_sec: None,
            resumed: None,
            mode: None,
            detail: None,
        };
        let v2 = serde_json::to_value(&without_detail).unwrap();
        assert!(v2.get("detail").is_none(), "{v2}");
    }

    #[test]
    fn progress_throttle_emits_building_detail_after_interval() {
        let mut throttle = ProgressThrottle::starting_at("probing");
        let t0 = Instant::now();
        assert!(throttle.should_emit_at(t0, "building", None));

        let p1 = InstallProgress {
            transferred_bytes: 0,
            total_bytes: None,
            bytes_per_sec: None,
            resumed: None,
            mode: Some("zigbuild".to_string()),
            detail: Some("serde (1, 1s)".to_string()),
        };
        // First progress frame of stage always emits.
        assert!(throttle.should_emit_at(t0 + Duration::from_millis(10), "building", Some(&p1)));

        let p2 = InstallProgress {
            detail: Some("tokio (2, 1s)".to_string()),
            ..p1.clone()
        };
        // Within 150ms throttle window: suppressed.
        assert!(!throttle.should_emit_at(t0 + Duration::from_millis(50), "building", Some(&p2)));
        // After 150ms throttle window: emitted.
        assert!(throttle.should_emit_at(t0 + Duration::from_millis(200), "building", Some(&p2)));
    }

    #[test]
    fn ensure_installed_error_code_prioritizes_host_key_then_dev_unavailable() {
        assert_eq!(
            install_error_code(&EnsureInstallError::Other(
                "Host key verification failed.".to_string()
            )),
            Some("host_key_untrusted".to_string())
        );
        assert_eq!(
            install_error_code(&EnsureInstallError::DevUnavailable(
                "dirty working tree".to_string()
            )),
            Some("remote_dev_binary_unavailable".to_string())
        );
        assert_eq!(
            install_error_code(&EnsureInstallError::Other("network timeout".to_string())),
            None
        );
    }

    /// dev 通道装完后的复验：远端 `--version` 必须与期望精确相等。不等时必须
    /// 变成 `remote_dev_binary_unavailable`（用户看得到整改横幅），而不是被当成
    /// 成功——那会让下一次重连再上传一遍，陷入死循环。
    #[test]
    fn verify_dev_install_probe_output_accepts_exact_and_rejects_skewed_versions() {
        let expected = "0.1.31-dev+abc1234";
        let matching = format!(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent {expected}\nYI_TOOLS=zstd\nYI_PREV_VER=\n"
        );
        assert_eq!(verify_dev_install_probe_output(&matching, expected), Ok(()));

        for reported in ["0.1.31-dev+def5678", "0.1.31"] {
            let output = format!(
                "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent {reported}\nYI_TOOLS=zstd\nYI_PREV_VER=\n"
            );
            let err = verify_dev_install_probe_output(&output, expected).unwrap_err();
            assert!(
                matches!(err, EnsureInstallError::DevUnavailable(_)),
                "{err:?}"
            );
            assert_eq!(
                install_error_code(&err),
                Some("remote_dev_binary_unavailable".to_string())
            );
            let message = err.message().to_string();
            assert!(message.contains(reported), "{message}");
            assert!(message.contains(expected), "{message}");
        }
    }

    /// 探针输出里没有版本（空标记或根本没有标记）：绝不能当成功放过去。
    #[test]
    fn verify_dev_install_probe_output_rejects_missing_version() {
        let expected = "0.1.31-dev+abc1234";
        let empty = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=\nYI_TOOLS=zstd\nYI_PREV_VER=\n";
        let err = verify_dev_install_probe_output(empty, expected).unwrap_err();
        assert!(
            matches!(err, EnsureInstallError::DevUnavailable(_)),
            "{err:?}"
        );
        let message = err.message().to_string();
        assert!(message.contains("<unknown>"), "{message}");
        assert!(message.contains(expected), "{message}");

        let legacy = "YI_UNAME=Linux x86_64\nYI_TOOLS=zstd\nYI_PREV_VER=\n";
        let err = verify_dev_install_probe_output(legacy, expected).unwrap_err();
        assert!(
            matches!(err, EnsureInstallError::DevUnavailable(_)),
            "{err:?}"
        );
        assert_eq!(
            install_error_code(&err),
            Some("remote_dev_binary_unavailable".to_string())
        );
    }

    /// 探针输出本身不可解析（缺 `YI_UNAME=`）：归到 `Other`，与函数开头那次探测一致。
    #[test]
    fn verify_dev_install_probe_output_maps_unparseable_output_to_other() {
        let err = verify_dev_install_probe_output("garbage output\n", "0.1.31").unwrap_err();
        assert!(matches!(err, EnsureInstallError::Other(_)), "{err:?}");
        assert_eq!(install_error_code(&err), None);
    }

    /// dev 通道的「绝不下载」必须是结构性保证：`get` 与 `download_to_file` 都失败，
    /// 且磁盘上不留半成品 `.part`。
    #[test]
    fn noop_dev_fetcher_refuses_every_download_and_writes_nothing() {
        use crate::remote::fetch::Fetcher;

        let err = NoopDevFetcher.get("https://example.invalid/x").unwrap_err();
        assert!(err.contains("must never download"), "{err}");

        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("yi-agent.part");
        let err = NoopDevFetcher
            .download_to_file("https://example.invalid/x", &part, None)
            .unwrap_err();
        assert!(err.contains("must never download"), "{err}");
        assert!(
            !part.exists(),
            "noop fetcher must not create {}",
            part.display()
        );
    }

    /// 自愈失败也要把 dev / host-key 的码透传出去，其余沿用 `remote_binary_missing`。
    #[test]
    fn self_heal_error_code_surfaces_dev_and_host_key_and_falls_back_to_binary_missing() {
        assert_eq!(
            self_heal_error_code(&EnsureInstallError::DevUnavailable(
                "local repo has uncommitted tracked changes".to_string()
            )),
            "remote_dev_binary_unavailable"
        );
        assert_eq!(
            self_heal_error_code(&EnsureInstallError::Other(
                "Host key verification failed.".to_string()
            )),
            "host_key_untrusted"
        );
        assert_eq!(
            self_heal_error_code(&EnsureInstallError::Other("network timeout".to_string())),
            "remote_binary_missing"
        );
    }

    fn throttle_progress(transferred: u64, total: Option<u64>) -> InstallProgress {
        InstallProgress {
            transferred_bytes: transferred,
            total_bytes: total,
            bytes_per_sec: None,
            resumed: Some(false),
            mode: Some("zstd".to_string()),
            detail: None,
        }
    }

    /// 高频 10ms 回调被合并；150ms、>=1% 与完成（transferred == total）都会放行，
    /// 阶段切换总是放行并重置节流状态。
    #[test]
    fn progress_throttle_coalesces_high_frequency_updates_and_flushes_completion() {
        let start = Instant::now();
        let mut throttle = ProgressThrottle::new();

        // 1% 恒定，10ms 一次：只有首帧（t=0）与满 150ms（t=150）放行。
        let mut emitted = 0;
        for step in 0..16u64 {
            let now = start + Duration::from_millis(step * 10);
            if throttle.should_emit_at(now, "downloading", Some(&throttle_progress(10, Some(1000))))
            {
                emitted += 1;
            }
        }
        assert_eq!(emitted, 2, "high-frequency same-percent updates coalesce");

        // 百分比前进 >= 1（1% -> 2%）立刻放行，即便只过了 10ms。
        assert!(throttle.should_emit_at(
            start + Duration::from_millis(160),
            "downloading",
            Some(&throttle_progress(20, Some(1000)))
        ));
        // 同一百分比 10ms 后继续被抑制。
        assert!(!throttle.should_emit_at(
            start + Duration::from_millis(170),
            "downloading",
            Some(&throttle_progress(29, Some(1000)))
        ));

        // 完成（transferred == total）在 150ms 窗口内也强制放行。
        assert!(throttle.should_emit_at(
            start + Duration::from_millis(180),
            "downloading",
            Some(&throttle_progress(1000, Some(1000)))
        ));

        // 阶段切换必放行（即便 progress 为 None），同阶段重复的 None 被抑制。
        assert!(throttle.should_emit_at(start + Duration::from_millis(185), "uploading", None));
        assert!(!throttle.should_emit_at(start + Duration::from_millis(500), "uploading", None));

        // 新阶段第一帧进度立即放行。
        assert!(throttle.should_emit_at(
            start + Duration::from_millis(195),
            "uploading",
            Some(&throttle_progress(0, Some(100)))
        ));

        // 阶段切换（progress: None）之后的第一条进度帧——即便 `total_bytes` 未知、
        // 5ms 前才切过阶段——也必须立即放行，不能白等 150ms 才亮 mode / resumed。
        assert!(throttle.should_emit_at(start + Duration::from_millis(200), "extracting", None));
        assert!(throttle.should_emit_at(
            start + Duration::from_millis(205),
            "extracting",
            Some(&throttle_progress(10, None))
        ));
        // 第二帧同阶段、总数未知、未满 150ms：照常被抑制。
        assert!(!throttle.should_emit_at(
            start + Duration::from_millis(215),
            "extracting",
            Some(&throttle_progress(20, None))
        ));

        // 总数未知时按时间节流。
        let mut unknown_total = ProgressThrottle::new();
        assert!(unknown_total.should_emit_at(
            start,
            "downloading",
            Some(&throttle_progress(10, None))
        ));
        assert!(!unknown_total.should_emit_at(
            start + Duration::from_millis(10),
            "downloading",
            Some(&throttle_progress(20, None))
        ));
        assert!(unknown_total.should_emit_at(
            start + Duration::from_millis(150),
            "downloading",
            Some(&throttle_progress(30, None))
        ));

        // 完成条件单独生效：同阶段、同百分比、1ms 内也要放行。
        let mut completion = ProgressThrottle::new();
        completion.last_stage = Some("uploading".to_string());
        completion.last_emit = Some(start);
        completion.last_percent = Some(100);
        completion.emitted_progress = true;
        assert!(completion.should_emit_at(
            start + Duration::from_millis(1),
            "uploading",
            Some(&throttle_progress(1000, Some(1000)))
        ));
    }

    /// 以初始阶段起手的节流器：重复的同名阶段（`connect_remote` 已先设过状态，
    /// `ensure_installed` 开头又发一次 Stage("probing")）被抑制；真正的阶段切换
    /// 与切换后的第一帧进度照常放行。
    #[test]
    fn throttle_starting_at_suppresses_duplicate_initial_stage() {
        let start = Instant::now();
        let mut throttle = ProgressThrottle::starting_at("probing");

        assert!(!throttle.should_emit_at(start, "probing", None));
        assert!(!throttle.should_emit_at(start + Duration::from_millis(5), "probing", None));

        // 真正的阶段切换照常放行，并把同名阶段的重复事件继续抑制掉。
        assert!(throttle.should_emit_at(start + Duration::from_millis(10), "downloading", None));
        assert!(!throttle.should_emit_at(start + Duration::from_millis(20), "downloading", None));

        // 切换后的第一帧进度（总数未知）立即放行。
        assert!(throttle.should_emit_at(
            start + Duration::from_millis(25),
            "downloading",
            Some(&throttle_progress(10, None))
        ));
    }

    /// 远端已有目标版本时，本地准备（含下载）的 `Err` 被丢弃：离线 / 内网下
    /// 重连不该因为下载失败而失败。只有真要安装时才把 prep 错误浮出。
    #[test]
    fn short_circuit_discards_local_prep_errors() {
        let sidecar = PathBuf::from("/tmp/remote-cache/yi-agent.tar.gz");

        // 远端已装版本：短路，prep 的错误被无视。
        assert_eq!(
            resolve_install_source(None, false, true, Err("offline".to_string())),
            Ok(None)
        );
        assert_eq!(
            resolve_install_source(None, false, true, Ok(Some(sidecar.clone()))),
            Ok(None)
        );

        // 需要安装时才展开 prep 结果。
        assert_eq!(
            resolve_install_source(None, false, false, Err("offline".to_string())),
            Err("offline".to_string())
        );
        assert_eq!(
            resolve_install_source(None, false, false, Ok(None)),
            Ok(Some(None))
        );
        assert_eq!(
            resolve_install_source(None, false, false, Ok(Some(sidecar.clone()))),
            Ok(Some(Some(sidecar.clone())))
        );

        // 用户显式给了文件：从不短路，prep 结果原样带下去。
        let explicit = Path::new("/tmp/from/yi-agent");
        assert_eq!(
            resolve_install_source(Some(explicit), false, true, Ok(None)),
            Ok(Some(None))
        );
        assert_eq!(
            resolve_install_source(Some(explicit), false, true, Err("offline".to_string())),
            Err("offline".to_string())
        );
    }

    /// 强制重装：即使远端已装目标版本，也要走安装路径把文件替换掉。
    #[test]
    fn force_reinstall_bypasses_version_installed_short_circuit() {
        let sidecar = PathBuf::from("/tmp/yi-agent");
        let res = resolve_install_source(None, true, true, Ok(Some(sidecar.clone()))).unwrap();
        assert_eq!(res, Some(Some(sidecar)));

        let err = resolve_install_source(None, true, true, Err("download failed".into()));
        assert!(err.is_err());
    }

    /// `remote_arch` 只是乐观缓存：与探测结果不符时并行预下载的结果按旧架构产出，
    /// 必须丢弃（连它的错误一起），交给安装路径按真实 target 重来。
    #[test]
    fn reconcile_prep_discards_result_when_probed_arch_differs_from_cached() {
        let wrong_sidecar = PathBuf::from("/tmp/wrong-arch-sidecar");
        let kept = reconcile_prep_for_target(
            Some("x86_64-unknown-linux-gnu"),
            "x86_64-unknown-linux-gnu",
            Ok(Some(wrong_sidecar.clone())),
        )
        .unwrap();
        assert_eq!(kept, Some(wrong_sidecar.clone()));

        let discarded = reconcile_prep_for_target(
            Some("x86_64-unknown-linux-gnu"),
            "aarch64-apple-darwin",
            Ok(Some(wrong_sidecar)),
        )
        .unwrap();
        assert_eq!(discarded, None);

        let discarded_err = reconcile_prep_for_target(
            Some("x86_64-unknown-linux-gnu"),
            "aarch64-apple-darwin",
            Err("stale arch download failed".into()),
        )
        .unwrap();
        assert_eq!(discarded_err, None);
    }

    /// 下载锁按 (version, target) 分键：同键返回同一把锁（串行化同一份缓存的
    /// 查缓存+下载），不同键互不阻塞。
    #[test]
    fn prep_download_lock_is_keyed_by_version_and_target() {
        let a = prep_download_lock("0.1.19", "x86_64-unknown-linux-gnu");
        let b = prep_download_lock("0.1.19", "x86_64-unknown-linux-gnu");
        assert!(Arc::ptr_eq(&a, &b));

        let other_target = prep_download_lock("0.1.19", "aarch64-unknown-linux-gnu");
        assert!(!Arc::ptr_eq(&a, &other_target));

        let other_version = prep_download_lock("0.1.18", "x86_64-unknown-linux-gnu");
        assert!(!Arc::ptr_eq(&a, &other_version));

        // 持锁期间另一线程会等待，这里只确认同键可重入地拿到同一把锁对象。
        let guard = a.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        drop(guard);
    }

    /// 同架构本地复用必须同时满足「远端 target == 本机 target」与「版本就是本 App 版本」。
    #[test]
    fn local_sidecar_reuse_requires_matching_host_target_and_version() {
        assert!(local_sidecar_reuse_allowed(
            Some("aarch64-apple-darwin"),
            "0.1.19",
            "aarch64-apple-darwin",
            "0.1.19"
        ));
        assert!(!local_sidecar_reuse_allowed(
            Some("aarch64-apple-darwin"),
            "0.1.19",
            "x86_64-unknown-linux-gnu",
            "0.1.19"
        ));
        assert!(!local_sidecar_reuse_allowed(
            Some("aarch64-apple-darwin"),
            "0.1.19",
            "aarch64-apple-darwin",
            "0.1.18"
        ));
        assert!(!local_sidecar_reuse_allowed(
            None,
            "0.1.19",
            "aarch64-apple-darwin",
            "0.1.19"
        ));

        // 只有候选文件真实存在（is_file）时才返回路径；门禁不通过时连解析都不做。
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("yi-agent");
        std::fs::write(&file, b"bin").unwrap();
        assert_eq!(
            local_sidecar_candidate_for(
                Some("aarch64-apple-darwin"),
                "0.1.19",
                "aarch64-apple-darwin",
                "0.1.19",
                |path| path.is_file(),
                || Some(file.clone()),
            ),
            Some(file.clone())
        );
        assert_eq!(
            local_sidecar_candidate_for(
                Some("aarch64-apple-darwin"),
                "0.1.19",
                "aarch64-apple-darwin",
                "0.1.19",
                |path| path.is_file(),
                || Some(dir.path().join("missing")),
            ),
            None
        );
        assert_eq!(
            local_sidecar_candidate_for(
                Some("aarch64-apple-darwin"),
                "0.1.19",
                "x86_64-unknown-linux-gnu",
                "0.1.19",
                |_| true,
                || Some(file.clone()),
            ),
            None
        );
    }

    /// 状态表是 `remote_status` 的唯一真源：未登记的槽位默认 `Disconnected`。
    #[test]
    fn an_unrecorded_slot_is_disconnected() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("nope".into());
        assert_eq!(state.state_of(&key), SlotState::Disconnected);
        assert_eq!(state.error_code(&key), None);
    }

    #[test]
    fn the_state_map_tracks_the_latest_transition() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("a".into());
        state.store_state(
            &key,
            SlotState::Installing {
                stage: "probing".into(),
                progress: None,
            },
        );
        assert_eq!(state.state_of(&key).stage(), Some("probing"));
        state.store_state(&key, SlotState::Connected);
        assert_eq!(state.state_of(&key), SlotState::Connected);
        assert!(state.known_state_keys().contains(&key));
    }

    /// 主机指纹未信任时必须立刻停手：重试 5 次只是白撞同一面墙。
    #[test]
    fn a_host_key_failure_short_circuits_the_retry_loop() {
        assert_eq!(
            classify_exit_with_code(
                None,
                "Warning: Permanently added 'x'\nHost key verification failed."
            ),
            ExitVerdict::HostKeyUntrusted
        );
        assert_eq!(
            classify_exit_with_code(
                None,
                "ssh: connect to host example port 22: Connection refused"
            ),
            ExitVerdict::Retry
        );
        assert_eq!(classify_exit_with_code(None, ""), ExitVerdict::Retry);
    }

    /// 远端二进制在运行期被外部清掉：退出码 127 或「找不到文件」都算缺失，
    /// 但主机指纹未信任优先（它要被原样报给用户，不该被自愈吞掉）。
    #[test]
    fn classify_exit_with_code_prioritizes_host_key_then_binary_missing() {
        assert_eq!(
            classify_exit_with_code(
                Some(127),
                "Host key verification failed.\n/home/u/.yi-agent/bin/0.1.31/yi-agent: not found"
            ),
            ExitVerdict::HostKeyUntrusted
        );
        assert_eq!(
            classify_exit_with_code(Some(127), ""),
            ExitVerdict::BinaryMissing
        );
        assert_eq!(
            classify_exit_with_code(
                Some(1),
                "bash: /home/u/.yi-agent/bin/0.1.31/yi-agent: No such file or directory"
            ),
            ExitVerdict::BinaryMissing
        );
        assert_eq!(
            classify_exit_with_code(
                Some(255),
                "ssh: connect to host example port 22: Connection refused"
            ),
            ExitVerdict::Retry
        );
    }

    #[test]
    fn classify_exit_with_code_detects_attach_protocol_incompatibility() {
        assert_eq!(
            classify_exit_with_code(
                Some(2),
                "error: unexpected argument 'attach' found\n\nUsage: yi-agent app-server [OPTIONS]"
            ),
            ExitVerdict::ProtocolIncompatible
        );
        assert_eq!(
            classify_exit_with_code(Some(2), "error: unrecognized subcommand 'attach'\n"),
            ExitVerdict::ProtocolIncompatible
        );
        // 主机指纹未信任仍然最高优先。
        assert_eq!(
            classify_exit_with_code(
                Some(2),
                "Host key verification failed.\nerror: unexpected argument 'attach' found"
            ),
            ExitVerdict::HostKeyUntrusted
        );
        // 无关的退出码 2（stderr 里没有 attach 被拒的痕迹）照常重试。
        assert_eq!(
            classify_exit_with_code(Some(2), "ssh: connection closed by remote host"),
            ExitVerdict::Retry
        );
    }

    #[test]
    fn classify_connect_error_maps_machine_readable_codes() {
        assert_eq!(
            classify_connect_error("Host key verification failed."),
            "host_key_untrusted"
        );
        assert_eq!(
            classify_connect_error("remote yi-agent (0.1.31) does not support `app-server attach`"),
            "remote_protocol_incompatible"
        );
        assert_eq!(
            classify_connect_error("ssh: connect to host example.com port 22: Operation timed out"),
            "connect_failed"
        );
    }

    fn probe_fixture(
        version_installed: bool,
        supports_attach: Option<bool>,
    ) -> crate::remote::probe::RemoteProbe {
        crate::remote::probe::RemoteProbe {
            target: "x86_64-unknown-linux-gnu",
            version_installed,
            reported_version: Some("0.1.31".to_string()),
            supports_attach,
            tools: crate::remote::probe::RemoteTools::default(),
            prev_version: None,
        }
    }

    /// 远端已装目标版本、但那份二进制不认 `app-server attach`：普通「连接」必须
    /// 判死（不短路成「就绪」，也不白重下一份同样的发布包）。用户显式带文件或
    /// 显式要求重装是刻意的覆盖动作，放行。
    #[test]
    fn rejects_incompatible_installed_binary_only_for_plain_connect() {
        let incompatible = probe_fixture(true, Some(false));
        assert!(rejects_incompatible_installed_binary(
            &incompatible,
            None,
            false
        ));
        assert!(!rejects_incompatible_installed_binary(
            &incompatible,
            Some(Path::new("/tmp/yi-agent")),
            false
        ));
        assert!(!rejects_incompatible_installed_binary(
            &incompatible,
            None,
            true
        ));
        assert!(!rejects_incompatible_installed_binary(
            &probe_fixture(true, Some(true)),
            None,
            false
        ));
        // 旧探针输出（能力未知）不能当成不兼容。
        assert!(!rejects_incompatible_installed_binary(
            &probe_fixture(true, None),
            None,
            false
        ));
        // 压根没装：走正常安装，不是「不兼容」。
        assert!(!rejects_incompatible_installed_binary(
            &probe_fixture(false, Some(false)),
            None,
            false
        ));
    }

    /// stderr 缓冲只保留尾部：真正的原因总在最后几行。
    #[test]
    fn the_stderr_buffer_keeps_only_the_tail() {
        let mut buffer = String::new();
        for _ in 0..100 {
            append_tail(&mut buffer, "filler-line-before-the-real-error\n");
        }
        append_tail(&mut buffer, "Host key verification failed.\n");
        assert!(buffer.len() <= STDERR_TAIL_LIMIT, "{}", buffer.len());
        assert!(
            buffer.ends_with("Host key verification failed.\n"),
            "the tail must survive: {buffer}"
        );
        assert!(is_host_key_error(&buffer));
    }

    /// 多字节字符不能被截成半个（`String::drain` 的边界必须是字符边界）。
    #[test]
    fn the_stderr_buffer_never_splits_a_multibyte_char() {
        let mut buffer = String::new();
        for _ in 0..2000 {
            append_tail(&mut buffer, "远端拒绝连接\n");
        }
        assert!(buffer.len() <= STDERR_TAIL_LIMIT + 32);
        // 能走到这里就说明没有 panic；再确认它仍是合法 UTF-8 文本。
        assert!(buffer.contains("远端"));
    }

    // `configured_relay` reads a process-global env var. Cargo runs tests in
    // parallel threads of one process, so any test that mutates `YI_AGENT_RELAY`
    // must hold this lock and restore the previous value; otherwise a sibling
    // test could read a value it never set.
    static RELAY_ENV_LOCK: Mutex<()> = Mutex::new(());

    fn restore_relay_env(previous: Option<String>) {
        match previous {
            Some(value) => std::env::set_var("YI_AGENT_RELAY", value),
            None => std::env::remove_var("YI_AGENT_RELAY"),
        }
    }

    /// `configured_relay` 读 env 与 home 的偏好文件。测试传入一个空的临时 home,
    /// 免得读到开发者机器上真实的 `~/.yi-agent/preferences.json`。
    #[test]
    fn configured_relay_is_none_when_unset_or_blank() {
        let _guard = RELAY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var("YI_AGENT_RELAY").ok();
        let home = tempfile::TempDir::new().unwrap();

        std::env::remove_var("YI_AGENT_RELAY");
        assert_eq!(
            configured_relay_in(Some(home.path())),
            None,
            "unset and nothing stored must mean no relay"
        );

        std::env::set_var("YI_AGENT_RELAY", "   ");
        assert_eq!(
            configured_relay_in(Some(home.path())),
            None,
            "blank must mean no relay"
        );

        restore_relay_env(previous);
    }

    #[test]
    fn configured_relay_trims_a_set_url() {
        let _guard = RELAY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var("YI_AGENT_RELAY").ok();
        let home = tempfile::TempDir::new().unwrap();

        std::env::set_var("YI_AGENT_RELAY", "  wss://r/connect?session=x  ");
        assert_eq!(
            configured_relay_in(Some(home.path())).as_deref(),
            Some("wss://r/connect?session=x")
        );

        restore_relay_env(previous);
    }

    /// 无 env 时 `configured_relay` 用偏好文件里的值 —— 这正是本次修复的落点。
    #[test]
    fn configured_relay_falls_back_to_the_home_preferences_file() {
        let _guard = RELAY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var("YI_AGENT_RELAY").ok();
        let home = tempfile::TempDir::new().unwrap();

        std::env::remove_var("YI_AGENT_RELAY");
        save_relay_url(home.path(), Some("wss://stored/connect?session=s")).unwrap();
        assert_eq!(
            configured_relay_in(Some(home.path())).as_deref(),
            Some("wss://stored/connect?session=s")
        );

        restore_relay_env(previous);
    }

    #[test]
    fn first_restart_is_prompt() {
        assert_eq!(next_restart_delay(0), Duration::from_millis(200));
    }

    #[test]
    fn repeated_restarts_back_off_exponentially() {
        assert_eq!(next_restart_delay(1), Duration::from_millis(400));
        assert_eq!(next_restart_delay(2), Duration::from_millis(800));
        assert_eq!(next_restart_delay(3), Duration::from_millis(1600));
    }

    #[test]
    fn restart_backoff_is_capped() {
        // The doubling must stop well before it overflows a u64 shift and must
        // never exceed the cap, so a sidecar stuck in a start-up loop cannot
        // wedge the app with an absurd sleep.
        assert_eq!(next_restart_delay(5), Duration::from_millis(5_000));
        assert_eq!(next_restart_delay(50), Duration::from_millis(5_000));
        assert_eq!(next_restart_delay(u32::MAX), Duration::from_millis(5_000));
    }

    /// `YI_AGENT_HOME` 非空时赢，且不以 `.yi-agent` 结尾会自动补上。
    #[test]
    fn instance_home_prefers_a_non_blank_override() {
        let dir = tempfile::TempDir::new().unwrap();
        let value = dir.path().as_os_str().to_owned();
        let home = Path::new("/Users/example");
        assert_eq!(
            instance_home_from(Some(&value), Some(home)),
            Some(dir.path().join(".yi-agent"))
        );
    }

    /// 覆盖值已经叫 `.yi-agent` 时不再嵌套。
    #[test]
    fn instance_home_does_not_double_nest() {
        let dir = tempfile::TempDir::new().unwrap();
        let value = dir.path().join(".yi-agent");
        assert_eq!(
            instance_home_from(Some(value.as_os_str()), None),
            Some(value)
        );
    }

    /// 空白覆盖视同未设置，退化为 `<home>/.yi-agent`。
    #[test]
    fn instance_home_ignores_a_blank_override() {
        let home = Path::new("/Users/example");
        assert_eq!(
            instance_home_from(Some(std::ffi::OsStr::new("")), Some(home)),
            Some(home.join(".yi-agent"))
        );
        assert_eq!(
            instance_home_from(Some(std::ffi::OsStr::new("   ")), Some(home)),
            Some(home.join(".yi-agent"))
        );
    }

    /// 两侧都缺 → None。
    #[test]
    fn instance_home_is_none_without_any_home() {
        assert_eq!(instance_home_from(None, None), None);
    }

    /// 探测到的 `PATH` 必须以 `PATH` 这个键交给 sidecar。
    #[test]
    fn sidecar_env_hands_the_probed_path_over() {
        let env = sidecar_env(Some("/opt/homebrew/bin:/usr/bin"));
        assert_eq!(
            env,
            vec![("PATH".to_string(), "/opt/homebrew/bin:/usr/bin".to_string())]
        );
    }

    /// 没探测到时什么都不注入：空 `PATH` 会让子进程连 `/bin/ls` 都找不到，
    /// 比继承 launchd 那条极简 `PATH` 更糟。
    #[test]
    fn sidecar_env_injects_nothing_when_the_probe_failed() {
        assert!(sidecar_env(None).is_empty());
        assert!(sidecar_env(Some("")).is_empty());
        assert!(sidecar_env(Some("   ")).is_empty());
    }

    /// 桌面壳读的中继偏好必须与侧车实际读的那份是**同一个文件**。
    ///
    /// 侧车以 `workdir = <实例 home 的父目录>` 启动，它自己拼 `.yi-agent` 后读的是
    /// `<workdir>/.yi-agent/preferences.json`，也就是 `<实例 home>/preferences.json`。
    /// 桌面壳若在已经是实例 home 的路径上再多拼一次 `.yi-agent`，就会读到 `None`，
    /// sidecar 便不带 `--relay` 启动；手机连同一个 relay session 只会拿到
    /// `no computer connected for this session`，配对页显示「无法连接服务器」。
    #[test]
    fn the_relay_preference_is_the_file_the_sidecar_reads() {
        let user_home = Path::new("/Users/example");
        let instance = instance_home_from(None, Some(user_home)).unwrap();
        let workdir = sidecar_cwd_from(None, Some(user_home)).unwrap();

        assert_eq!(
            workdir.join(".yi-agent"),
            instance,
            "sidecar cwd must be the instance home's parent"
        );
        assert_eq!(
            preferences_path(&instance),
            workdir.join(".yi-agent").join("preferences.json"),
            "the desktop shell must read exactly the file the sidecar reads"
        );
    }

    /// relay 偏好落在实例 home，而不是真实 `~`。
    #[test]
    fn configured_relay_reads_the_instance_home_preferences() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path(); // 实例 home（`…/.yi-agent`），不是用户 `~`
        save_relay_url(home, Some("wss://instance/connect?session=i")).unwrap();
        assert_eq!(
            load_relay_url(home).as_deref(),
            Some("wss://instance/connect?session=i")
        );
        // 落点确认：写在 `<实例 home>/preferences.json`（sidecar 读的就是这份）。
        assert!(home.join("preferences.json").is_file());
    }

    /// 缺 `preferences.json`（全新安装）时灵动岛必须是关闭的。
    #[test]
    fn dynamic_island_is_off_without_a_preferences_file() {
        let dir = tempfile::TempDir::new().unwrap();
        // 连 `<实例 home>` 目录本身都不存在：读文件失败也要落回 `false`。
        let missing = dir.path().join("nope");
        assert!(!load_dynamic_island_enabled_in(&missing));
        assert!(!load_dynamic_island_enabled_in(dir.path()));
    }

    /// 显式 `true` / 显式 `false` 都必须如实读出——不靠「有键就算开」。
    #[test]
    fn dynamic_island_reads_explicit_booleans() {
        for (body, expected) in [
            (r#"{"dynamic_island_enabled":true}"#, true),
            (r#"{"dynamic_island_enabled":false}"#, false),
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert_eq!(
                load_dynamic_island_enabled_in(dir.path()),
                expected,
                "body: {body}"
            );
        }
    }

    /// 非布尔值与损坏的 JSON 一律落回默认 `false`，绝不 panic 也绝不当作开启。
    #[test]
    fn dynamic_island_falls_back_to_off_on_broken_or_non_bool() {
        for body in [
            "not json",
            "[]",
            "null",
            "{}",
            r#"{"dynamic_island_enabled":"true"}"#,
            r#"{"dynamic_island_enabled":1}"#,
            r#"{"dynamic_island_enabled":null}"#,
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert!(!load_dynamic_island_enabled_in(dir.path()), "body: {body}");
        }
    }

    /// 与其他偏好共存：`relay_url` / `theme` 在同一份文件里时互不影响，
    /// 桌面壳读的键和 sidecar 写的键落在同一个对象上。
    #[test]
    fn dynamic_island_coexists_with_other_preferences() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        save_relay_url(home, Some("wss://instance/connect?session=i")).unwrap();
        std::fs::write(
            preferences_path(home),
            serde_json::json!({
                "relay_url": "wss://instance/connect?session=i",
                "theme": "light",
                "dynamic_island_enabled": true,
            })
            .to_string(),
        )
        .unwrap();

        assert!(load_dynamic_island_enabled_in(home));
        assert_eq!(
            load_relay_url(home).as_deref(),
            Some("wss://instance/connect?session=i"),
            "the island key must not shadow relay_url"
        );
        let text = std::fs::read_to_string(preferences_path(home)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value.get("theme").and_then(|v| v.as_str()), Some("light"));
    }

    /// sidecar 的 cwd 用实例 home 的父目录，而不是真实 `~`。
    #[test]
    fn sidecar_cwd_prefers_the_instance_home() {
        let dir = tempfile::TempDir::new().unwrap();
        let value = dir.path().as_os_str().to_owned();
        assert_eq!(
            sidecar_cwd_from(Some(&value), None),
            Some(dir.path().to_path_buf())
        );
    }

    /// 没有覆盖值时 cwd 退化为 `<home>`（sidecar 自己拼 `.yi-agent`）。
    #[test]
    fn sidecar_cwd_falls_back_to_the_platform_home() {
        let home = Path::new("/Users/example");
        assert_eq!(sidecar_cwd_from(None, Some(home)), Some(home.to_path_buf()));
        assert_eq!(sidecar_cwd_from(None, None), None);
    }

    /// 重复 spawn 同一槽位时，代数单调递增并令旧监督循环立即失效；不同槽位互不干扰。
    #[test]
    fn bumping_generation_invalidates_previous_supervisor_only_for_that_slot() {
        let state = Sidecar::new();
        let a = ProfileKey::Remote("box-a".into());
        let b = ProfileKey::Remote("box-b".into());

        let gen_a1 = state.bump_generation(&a);
        let gen_b1 = state.bump_generation(&b);
        assert!(state.is_current_generation(&a, gen_a1));
        assert!(state.is_current_generation(&b, gen_b1));

        let gen_a2 = state.bump_generation(&a);
        assert_ne!(gen_a1, gen_a2);
        assert!(!state.is_current_generation(&a, gen_a1));
        assert!(state.is_current_generation(&a, gen_a2));
        assert!(
            state.is_current_generation(&b, gen_b1),
            "bumping slot a must not invalidate slot b"
        );
    }

    /// 自愈安装的进度上报只有在自己的代数仍然有效时才允许写槽位状态；无守卫的
    /// `connect_remote` 路径不受影响。回归：自愈安装期间用户点了「重连」，旧安装
    /// 的进度会把新循环写好的状态覆盖回 `Installing`。
    #[test]
    fn progress_guard_accepts_unguarded_and_current_generation_only() {
        let state = Sidecar::new();
        let key = ProfileKey::Remote("box-a".into());
        let gen1 = state.bump_generation(&key);

        assert!(
            progress_guard_is_current(&state, &key, None),
            "connect_remote passes no guard and must always report"
        );
        assert!(
            progress_guard_is_current(&state, &key, Some(gen1)),
            "the current supervisor's self-heal may report"
        );

        let gen2 = state.bump_generation(&key);
        assert_ne!(gen1, gen2);
        assert!(
            !progress_guard_is_current(&state, &key, Some(gen1)),
            "a superseded supervisor's self-heal must stay silent"
        );
        assert!(progress_guard_is_current(&state, &key, Some(gen2)));
        assert!(
            !progress_guard_is_current(&state, &ProfileKey::Remote("box-b".into()), Some(gen2)),
            "a guard from another slot must never match"
        );
    }

    // ---- stdout 批处理（spec §2.1）----

    /// 连续流式 delta 合并入缓冲；遇到 RPC 响应时先按 FIFO 排空缓冲，再直发响应。
    #[test]
    fn stdout_batcher_coalesces_deltas_and_flushes_before_response() {
        let mut batcher = StdoutBatcher::new();
        assert!(batcher.is_empty());

        let d1 =
            json!({"jsonrpc":"2.0","method":"item/delta","params":{"itemId":"i1","delta":"a"}});
        let d2 =
            json!({"jsonrpc":"2.0","method":"item/delta","params":{"itemId":"i1","delta":"b"}});
        let d3 =
            json!({"jsonrpc":"2.0","method":"item/delta","params":{"itemId":"i1","delta":"c"}});
        assert_eq!(
            batcher.push(d1.clone(), Frame::Notification, 64),
            BatchDecision::Buffered
        );
        assert_eq!(
            batcher.push(d2.clone(), Frame::Notification, 64),
            BatchDecision::Buffered
        );
        assert_eq!(
            batcher.push(d3.clone(), Frame::Notification, 64),
            BatchDecision::Buffered
        );
        assert!(
            !batcher.is_empty(),
            "deltas must stay buffered inside the window"
        );

        let response = json!({"jsonrpc":"2.0","id":7,"result":{"ok":true}});
        assert_eq!(
            batcher.push(response.clone(), Frame::Response, 48),
            BatchDecision::Immediate(vec![d1, d2, d3, response]),
            "a response must flush earlier deltas first, then itself, in strict FIFO order"
        );
        assert!(
            batcher.is_empty(),
            "the buffer must be drained by the immediate frame"
        );
        assert!(batcher.flush().is_empty());
    }

    /// 非流式通知（`turn/completed`）与反向请求（审批）都必须先排空缓冲再立即发送。
    #[test]
    fn stdout_batcher_flushes_before_turn_completed_and_reverse_request() {
        let mut batcher = StdoutBatcher::new();

        let delta = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"a"}});
        let turn_completed = json!({"jsonrpc":"2.0","method":"turn/completed","params":{}});
        assert_eq!(
            batcher.push(delta.clone(), Frame::Notification, 64),
            BatchDecision::Buffered
        );
        assert_eq!(
            batcher.push(turn_completed.clone(), Frame::Notification, 64),
            BatchDecision::Immediate(vec![delta, turn_completed]),
            "turn/completed is not coalescible and must drain the buffer first"
        );
        assert!(batcher.is_empty());

        // 其余两个合批方法同样进入缓冲，直到反向请求把它们排空。
        let reasoning =
            json!({"jsonrpc":"2.0","method":"thread/reasoningDelta","params":{"delta":"think"}});
        let updated = json!({"jsonrpc":"2.0","method":"item/updated","params":{"item":{}}});
        assert_eq!(
            batcher.push(reasoning.clone(), Frame::Notification, 64),
            BatchDecision::Buffered
        );
        assert_eq!(
            batcher.push(updated.clone(), Frame::Notification, 64),
            BatchDecision::Buffered
        );
        let request =
            json!({"jsonrpc":"2.0","id":"req-1","method":"item/approval/request","params":{}});
        assert_eq!(
            batcher.push(request.clone(), Frame::ReverseRequest, 64),
            BatchDecision::Immediate(vec![reasoning, updated, request]),
            "a reverse request must flush earlier streaming frames first"
        );
        assert!(batcher.is_empty());
    }

    /// 达到帧数上限（64）或累计字节上限（256KiB）时立即返回 `FlushBatch`。
    #[test]
    fn stdout_batcher_flushes_when_frame_or_byte_cap_reached() {
        assert_eq!(BATCH_WINDOW, Duration::from_millis(16));
        assert_eq!(BATCH_MAX_FRAMES, 64);
        assert_eq!(BATCH_MAX_BYTES, 256 * 1024);

        let mut batcher = StdoutBatcher::new();
        for i in 0..BATCH_MAX_FRAMES - 1 {
            let frame = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":i}});
            assert_eq!(
                batcher.push(frame, Frame::Notification, 16),
                BatchDecision::Buffered,
                "frame {i} must stay below the frame cap"
            );
        }
        let last = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"last"}});
        assert_eq!(
            batcher.push(last.clone(), Frame::Notification, 16),
            BatchDecision::FlushBatch,
            "the 64th frame must trigger an immediate flush"
        );
        let flushed = batcher.flush();
        assert_eq!(flushed.len(), BATCH_MAX_FRAMES);
        assert_eq!(flushed.last(), Some(&last));
        assert!(batcher.is_empty());

        let first = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"big"}});
        assert_eq!(
            batcher.push(first.clone(), Frame::Notification, BATCH_MAX_BYTES - 1),
            BatchDecision::Buffered
        );
        let second = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"big2"}});
        assert_eq!(
            batcher.push(second.clone(), Frame::Notification, 2),
            BatchDecision::FlushBatch,
            "crossing the byte cap must trigger an immediate flush"
        );
        assert_eq!(batcher.flush(), vec![first, second]);
        assert!(batcher.is_empty());

        // 单帧本身就超过字节上限时也要立即 flush，不能留在缓冲里。
        let huge = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"huge"}});
        assert_eq!(
            batcher.push(huge.clone(), Frame::Notification, BATCH_MAX_BYTES + 1),
            BatchDecision::FlushBatch
        );
        assert_eq!(batcher.flush(), vec![huge]);
    }

    /// 只有三种高频流式通知可合批；其余 method 与任何非 Notification 帧都不可合批。
    #[test]
    fn is_coalescible_notification_matches_only_streaming_methods() {
        for method in ["item/delta", "thread/reasoningDelta", "item/updated"] {
            assert!(
                is_coalescible_notification(&json!({"method": method})),
                "{method} must be coalescible"
            );
        }
        for other in [
            "turn/started",
            "turn/completed",
            "item/started",
            "thread/status/updated",
        ] {
            assert!(
                !is_coalescible_notification(&json!({"method": other})),
                "{other} must not be coalesced"
            );
        }
        assert!(!is_coalescible_notification(
            &json!({"id": 1, "result": {}})
        ));
        assert!(!is_coalescible_notification(&json!({"method": 42})));
    }

    /// 单帧发单对象（与既有行为一致），多帧发 JSON 数组（单次投递）。
    #[test]
    fn emit_message_batch_wraps_multiple_frames_in_one_array() {
        use tauri::Listener;

        let app = tauri::test::mock_app();
        let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        app.listen_any("app-server://message/local", move |event| {
            sink.lock().unwrap().push(event.payload().to_string());
        });

        let slot = ProfileKey::Local;
        let single = json!({"jsonrpc":"2.0","method":"item/updated","params":{"item":{}}});
        emit_message_batch(app.handle(), &slot, vec![single.clone()]);

        let a = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"a"}});
        let b = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"b"}});
        emit_message_batch(app.handle(), &slot, vec![a.clone(), b.clone()]);

        let payloads = received.lock().unwrap();
        assert_eq!(payloads.len(), 2, "each batch must be a single emit");
        let first: Value = serde_json::from_str(&payloads[0]).unwrap();
        assert_eq!(first, single, "a lone frame must stay a single object");
        let second: Value = serde_json::from_str(&payloads[1]).unwrap();
        assert_eq!(
            second,
            Value::Array(vec![a, b]),
            "multiple frames must be emitted as one array in FIFO order"
        );
    }

    /// 多行 chunk 逐行解析；非合批帧触发排空时，缓冲帧与本帧同批按 FIFO 发出；
    /// 反向请求之前缓冲的 message 帧先按序发出，请求随后单独走 `request` 事件。
    #[test]
    fn forward_stdout_splits_multiline_chunks_and_keeps_request_out_of_batches() {
        use tauri::Listener;

        let app = tauri::test::mock_app();
        app.manage(Sidecar::new());
        let slot = ProfileKey::Local;

        let messages: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let msg_sink = Arc::clone(&messages);
        let req_sink = Arc::clone(&requests);
        app.listen_any("app-server://message/local", move |event| {
            msg_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap());
        });
        app.listen_any("app-server://request/local", move |event| {
            req_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap());
        });

        let mut batcher = StdoutBatcher::new();
        let delta1 = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"a"}});
        let delta2 = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"b"}});
        let completed = json!({"jsonrpc":"2.0","method":"turn/completed","params":{}});
        let request =
            json!({"jsonrpc":"2.0","id":"req-1","method":"item/approval/request","params":{}});
        let chunk = format!("{delta1}\n{delta2}\n{completed}\n{request}\n");
        let became_connected = forward_stdout(app.handle(), &slot, chunk.as_bytes(), &mut batcher);
        assert!(
            !became_connected,
            "local slot never reports became_connected"
        );
        assert!(
            batcher.is_empty(),
            "the reverse request must drain the buffer"
        );

        {
            let emitted = messages.lock().unwrap();
            assert_eq!(
                emitted.len(),
                1,
                "buffered deltas + turn/completed go in one batch"
            );
            assert_eq!(
                emitted[0],
                Value::Array(vec![delta1.clone(), delta2.clone(), completed]),
                "FIFO order must be preserved: deltas first, then the immediate frame"
            );
        }
        let requests = requests.lock().unwrap();
        assert_eq!(requests.as_slice(), &[request]);
    }

    /// 远端槽位的第一帧合法协议帧让状态进入 `Connected` 并返回 `true`，此后恒 `false`。
    #[test]
    fn forward_stdout_reports_became_connected_on_remote_first_frame() {
        let app = tauri::test::mock_app();
        app.manage(Sidecar::new());
        let slot = ProfileKey::Remote("alpha".into());
        let mut batcher = StdoutBatcher::new();

        let delta = json!({"jsonrpc":"2.0","method":"item/delta","params":{"delta":"a"}});
        let line = format!("{delta}\n");
        assert!(
            forward_stdout(app.handle(), &slot, line.as_bytes(), &mut batcher),
            "first non-garbage frame must report became_connected"
        );
        assert_eq!(app.state::<Sidecar>().state_of(&slot), SlotState::Connected);
        assert!(
            !forward_stdout(app.handle(), &slot, line.as_bytes(), &mut batcher),
            "a second frame must not report became_connected again"
        );
        assert!(
            !forward_stdout(app.handle(), &slot, b"not json\n", &mut batcher),
            "garbage lines must not report became_connected"
        );
    }
}
