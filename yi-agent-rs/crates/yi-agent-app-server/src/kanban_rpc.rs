//! 看板面板的宿主侧支撑：**读**与**写**两条通道。
//!
//! 读：[`board_outcome_for`] 经通用的 `plugin.query` 通道取一次看板数据，并把
//! 「没板可看」压成 `unavailable` 这个正常状态。
//!
//! 写：[`query_project_command`] 把 `kanban/mergeRequest` / `kanban/mergeCancel`
//! 转发给项目看板，返回明确的成败（用户点了按钮，必须知道到底排上没有）。
//!
//! 另外负责把看板自述的监督清单部署到项目里，让既有 supervisor 管起进程。
//!
//! 这里**不认识**看板的数据形状：`board/list` 的应答原样转交给桌面。宿主一旦
//! 解析卡片字段，就等于把看板业务复制一份进宿主，下次看板改字段宿主得跟着改。
//! 这条纪律对写命令同样成立：卡的状态、锁、队列顺序都在看板侧，宿主只转发。

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// 清单名。与看板二进制的 `MANIFEST_NAME`、`switch_key` 是同一套约定。
const MANIFEST_NAME: &str = "superpowers-kanban";
/// 开关名。只在开发版可能为真，闸门在 `yi-agent-flags::store`。
// 本分支暂时没有生产调用者：`flags/set` 不再给所有项目部署清单（见
// `rpc/flags.rs`），接上这条链的 `kanban/add` 属于同一计划的 Task 5。
// 接线完成后这些 `allow` 应当删除。
const SWITCH_KEY: &str = "superpowers_kanban";

/// 开关名。与 [`crate::kanban_gate::KANBAN_FLAG`] 同源，供 gate 的对照测试引用。
#[cfg(test)]
pub(crate) fn switch_key() -> &'static str {
    SWITCH_KEY
}

/// 部署结果。`AlreadyCurrent` 让调用方不必关心「写没写」，只需知道可用了。
#[derive(Debug, PartialEq, Eq)]
// 本分支暂时没有生产调用者：`flags/set` 不再给所有项目部署清单（见
// `rpc/flags.rs`），接上这条链的 `kanban/add` 属于同一计划的 Task 5。
// 接线完成后这些 `allow` 应当删除。
pub(crate) enum ManifestOutcome {
    Deployed { path: PathBuf },
    AlreadyCurrent { path: PathBuf },
}

/// 看板不可用的细粒度原因。
///
/// 顶层线格式仍然只有 `state: "ok" | "unavailable"`（旧版远端前端可无缝消费）；
/// `reason` 是向后兼容的新增可选字段，用于前端分层文案与后端自愈分流。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnavailableReason {
    /// 项目 daemon / 看板进程正在启动中（刚触发拉起或 `in_flight`）。
    Starting,
    /// socket 不存在或连接被拒绝，服务未运行。
    NotRunning,
    /// socket 可连但读写超时（进程在忙或卡顿）。
    Busy,
    /// 全局开关 `superpowers_kanban` 为关。
    Disabled,
    /// 项目尚未添加看板（无清单且未记录 `added.json`）。
    NotAdded,
    /// 其它异常（socket 路径非法、清单缺 `query_socket`、传输/协议失败等）。
    Error,
}

impl UnavailableReason {
    /// 稳定的线协议字符串名，与桌面端 `KanbanUnavailableReason` 一一对应。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            UnavailableReason::Starting => "starting",
            UnavailableReason::NotRunning => "not_running",
            UnavailableReason::Busy => "busy",
            UnavailableReason::Disabled => "disabled",
            UnavailableReason::NotAdded => "not_added",
            UnavailableReason::Error => "error",
        }
    }
}

/// 读一次看板的结构化结果，供 `kanban/board` 决定是否触发按需自愈。
#[derive(Debug)]
pub(crate) enum BoardOutcome {
    Ok(Value),
    Unavailable {
        reason: UnavailableReason,
        detail: String,
    },
}

/// 构造向后兼容的 `unavailable` 线协议载荷。
pub(crate) fn unavailable_payload(reason: UnavailableReason, detail: impl Into<String>) -> Value {
    json!({
        "state": "unavailable",
        "reason": reason.as_str(),
        "detail": detail.into(),
    })
}

/// 判断 `QueryError::Io` 的错误文案是否表示读写超时。
///
/// Unix socket 的读写超时在 macOS 上表现为 `EAGAIN (os error 35)`、在 Linux 上
/// 为 `EAGAIN (os error 11)`（均带 `Resource temporarily unavailable`），也可能
/// 直接报告 `timed out` / `would block`。
fn io_message_is_timeout(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("would block")
        || lower.contains("resource temporarily unavailable")
}

/// 读一次看板，把结果包成线格式。
///
/// 三态只有两种：`ok` 与 `unavailable`。后者**不是错误**——看板没注册、进程
/// 没起来、socket 连不上，都是「现在没有板可看」，桌面隐藏面板即可。把它当错
/// 误会让会话页在正常的启停过程中闪红。
///
/// 只在测试里用：生产路径都已改为按项目读取（[`board_payload_for`]）。留作
/// 两参数形式的便利入口，让既有用例不必逐个补 `None`。
#[cfg(test)]
pub(crate) fn board_payload(workdir: &Path, timeout: std::time::Duration) -> Value {
    board_payload_for(workdir, None, timeout)
}

/// 读一个项目的看板并返回结构化 [`BoardOutcome`]；`project` 为 `None` 时沿用 `workdir`。
///
/// 当 `switch_on` 为 `false` 时，直接返回 [`UnavailableReason::Disabled`]，不触碰 socket。
pub(crate) fn board_outcome_for(
    workdir: &Path,
    project: Option<&Path>,
    switch_on: bool,
    timeout: std::time::Duration,
) -> BoardOutcome {
    use yi_agent_supervisors::query_client::QueryError;

    if !switch_on {
        return BoardOutcome::Unavailable {
            reason: UnavailableReason::Disabled,
            detail: "superpowers_kanban switch is off".to_string(),
        };
    }

    let root = project.unwrap_or(workdir);
    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(root);
    let manifests = yi_agent_supervisors::manifest::load_manifests(&layout.manifests_dir());
    let Some(manifest) = manifests.into_iter().find(|m| m.name == MANIFEST_NAME) else {
        let reason = if crate::kanban_install::is_added(root) {
            UnavailableReason::Error
        } else {
            UnavailableReason::NotAdded
        };
        return BoardOutcome::Unavailable {
            reason,
            detail: format!(
                "no `{MANIFEST_NAME}` manifest under {}",
                layout.manifests_dir().display()
            ),
        };
    };

    let state_dir = layout.state_dir(&manifest.name);
    let socket = match manifest.query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
    {
        Some(Ok(path)) => path,
        Some(Err(error)) => {
            return BoardOutcome::Unavailable {
                reason: UnavailableReason::Error,
                detail: format!("unusable socket path: {error}"),
            };
        }
        None => {
            return BoardOutcome::Unavailable {
                reason: UnavailableReason::Error,
                detail: "the manifest declares no query_socket".to_string(),
            };
        }
    };

    match yi_agent_supervisors::query_client::query(&socket, "list", &json!({}), timeout) {
        Ok(board) => BoardOutcome::Ok(board),
        Err(error) => {
            let reason = match &error {
                QueryError::Connect { .. } => UnavailableReason::NotRunning,
                QueryError::Io(message) if io_message_is_timeout(message) => {
                    UnavailableReason::Busy
                }
                _ => UnavailableReason::Error,
            };
            // `QueryError::Connect` 自带完整 socket 路径，不再重复拼接。
            BoardOutcome::Unavailable {
                reason,
                detail: error.to_string(),
            }
        }
    }
}

/// 读一个项目的看板；`project` 为 `None` 时沿用 `workdir`。
///
/// # 为什么必须能指定项目
///
/// `workdir` 是**宿主进程自己的**目录（桌面 sidecar 的用户主目录）。看板却是
/// **项目级**的：清单、状态目录、socket 全在 `<项目>/.yi-agent/` 下。只按宿主
/// 目录找，永远找不到项目里那份清单，于是开关为真、界面却什么也没有。
///
/// 传入 `project` 后，清单查找与 socket 路径都按该项目解析。`workdir` 仍作为
/// 回退保留，使不带参数的既有调用点（会话页面板、测试）行为不变。
#[cfg(test)]
pub(crate) fn board_payload_for(
    workdir: &Path,
    project: Option<&Path>,
    timeout: std::time::Duration,
) -> Value {
    match board_outcome_for(workdir, project, true, timeout) {
        BoardOutcome::Ok(board) => json!({ "state": "ok", "board": board }),
        BoardOutcome::Unavailable { reason, detail } => unavailable_payload(reason, detail),
    }
}

/// 探测一个项目的看板进程：区分「没有在跑」与「问了但没答上」。
///
/// [`board_payload_for`] 把两者都压成 `unavailable`，这对只读面板是对的（都没板
/// 可看），但对**移除**是危险的错误合并：清单不存在或进程没起时确实没有卡在跑，
/// 可以放心移除；而 socket 连上了却超时，说明进程**正忙着**，此刻删清单会让监督
/// 器停掉一个正在干活的看板，恰好打断用户要保住的产出。超时更容易发生在看板
/// 忙碌时，所以这条路径必须能区分。
#[derive(Debug)]
pub(crate) enum BoardProbe {
    /// 问到了板面。
    Answered(Value),
    /// 明确没有在跑：没有清单、清单没声明 socket、socket 路径不可用，或连不上
    /// socket。看板进程是卡片唯一的推进者，没有它就一定没有卡在跑。
    NotRunning,
    /// 进程应该在跑，但这一问没答上（超时、对端提前关闭、应答不可读）。
    /// 不能据此断言「没有卡在跑」。
    Busy(String),
}

/// 探测 `root` 的看板进程。判据与 [`board_payload_for`] 共用同一套路径解析。
pub(crate) fn probe_board(root: &Path, timeout: std::time::Duration) -> BoardProbe {
    use yi_agent_supervisors::query_client::QueryError;

    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(root);
    let manifests = yi_agent_supervisors::manifest::load_manifests(&layout.manifests_dir());
    let Some(manifest) = manifests.into_iter().find(|m| m.name == MANIFEST_NAME) else {
        return BoardProbe::NotRunning;
    };

    let state_dir = layout.state_dir(&manifest.name);
    let socket = match manifest.query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
    {
        Some(Ok(path)) => path,
        // 声明了 socket 却算不出可用路径：进程不可能在这个地址上应答。
        Some(Err(_)) | None => return BoardProbe::NotRunning,
    };

    match yi_agent_supervisors::query_client::query(&socket, "list", &json!({}), timeout) {
        Ok(board) => BoardProbe::Answered(board),
        // 连不上 = 进程没起（或 socket 已随进程消失）。
        Err(QueryError::Connect { .. }) => BoardProbe::NotRunning,
        // `QueryError::Connect` 自带完整 socket 路径，其它变体（如 Io）不含路径，
        // 仅在缺失路径时附带一次，既不丢定位线索也不重复拼接。
        Err(error) => {
            let detail = match &error {
                QueryError::Connect { .. } => error.to_string(),
                _ => format!("{}: {error}", socket.display()),
            };
            BoardProbe::Busy(detail)
        }
    }
}

/// 向**某个项目**的看板发一条会改状态的动作指令（合并 / 取消合并）。
///
/// 与 [`board_outcome_for`] 的区别只有一个：那边把「没板可看」压成 `unavailable`
/// 这个**正常状态**，这里要的是明确的成败——用户点了「合并」，必须知道到底排上
/// 没有。所以本函数返回 `Result`，失败带一句能直接展示给用户的中文。
///
/// 仍然**不解释**业务结论：`merge_request` 回 `{status:"denied", reason}` 之类的
/// 判断留在看板侧，宿主只做转发。
pub(crate) fn query_project_command(
    project: &Path,
    switch_on: bool,
    method: &str,
    params: &Value,
    timeout: std::time::Duration,
) -> Result<Value, String> {
    use yi_agent_supervisors::query_client::QueryError;

    if !switch_on {
        return Err("全局看板开关已关闭，无法执行合并操作".to_string());
    }

    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(project);
    let manifests = yi_agent_supervisors::manifest::load_manifests(&layout.manifests_dir());
    let Some(manifest) = manifests.into_iter().find(|m| m.name == MANIFEST_NAME) else {
        return Err("该项目尚未启用看板".to_string());
    };

    let state_dir = layout.state_dir(&manifest.name);
    let socket = match manifest.query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
    {
        Some(Ok(path)) => path,
        Some(Err(error)) => return Err(format!("看板查询通道路径无效：{error}")),
        None => return Err("看板清单未声明查询通道".to_string()),
    };

    yi_agent_supervisors::query_client::query(&socket, method, params, timeout).map_err(|error| {
        match &error {
            // 连不上 = 进程没起。这是用户最可能遇到的一种，文案要告诉他等一会再试。
            QueryError::Connect { .. } => "看板服务未运行，请稍后重试".to_string(),
            QueryError::Io(message) if io_message_is_timeout(message) => {
                "看板服务响应超时，请稍后重试".to_string()
            }
            _ => format!("看板操作失败：{error}"),
        }
    })
}

/// 在 `PATH` 上找一个可执行文件，返回绝对路径。
///
/// 抽出来是为了测试能用一个必然不存在的名字验证「找不到就是找不到」，
/// 而不必去伪造整个 `PATH`。
fn resolve_named_binary(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// 解析当前构建的看板二进制。
///
/// 优先用与本进程**同目录**的那份：`cargo build` 把 workspace 所有 bin 放在
/// 同一个 `target/<profile>/` 里，所以 app-server 旁边就是 `superpowers-kanban`。
/// 这条优先于 `PATH`，因为用户机器上的 `PATH` 可能指向一个旧版本（插件平台
/// 时代装到 `~/.cargo/bin` 的那种），那会让「改了代码却没生效」变成常态。
// 本分支暂时没有生产调用者：`flags/set` 不再给所有项目部署清单（见
// `rpc/flags.rs`），接上这条链的 `kanban/add` 属于同一计划的 Task 5。
// 接线完成后这些 `allow` 应当删除。
pub(crate) fn resolve_kanban_binary() -> Option<PathBuf> {
    const NAME: &str = "superpowers-kanban";

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(NAME);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    resolve_named_binary(NAME)
}

/// 构造清单。抽成纯函数，测试能直接比对字段而不写盘。
// 本分支暂时没有生产调用者：`flags/set` 不再给所有项目部署清单（见
// `rpc/flags.rs`），接上这条链的 `kanban/add` 属于同一计划的 Task 5。
// 接线完成后这些 `allow` 应当删除。
fn manifest_json(kanban_bin: &Path) -> Value {
    json!({
        "name": MANIFEST_NAME,
        "command": kanban_bin.to_string_lossy(),
        "args": [
            "run",
            "--runtime-dir", "{runtime_dir}",
            "--state-dir", "{state_dir}",
            "--project-root", "{workdir}"
        ],
        "switch_key": SWITCH_KEY,
        "stop_when_disabled": true,
        "session_driver": true,
        "restart_backoff_ms": 1000,
        "restart_backoff_max_ms": 30000,
        "query_socket": "{state_dir}/superpowers-kanban.sock"
    })
}

/// 确保 `<workdir>/.yi-agent/supervisors/superpowers-kanban.json` 存在且指向
/// `kanban_bin`。已一致则不动文件。
///
/// `command` 必须是绝对路径：supervisor 用 daemon 的 `PATH` 拉子进程，
/// 而构建产物在哪个 `target/` 下与那个 `PATH` 不保证一致。
// 本分支暂时没有生产调用者：`flags/set` 不再给所有项目部署清单（见
// `rpc/flags.rs`），接上这条链的 `kanban/add` 属于同一计划的 Task 5。
// 接线完成后这些 `allow` 应当删除。
pub(crate) fn ensure_supervisor_manifest(
    workdir: &Path,
    kanban_bin: &Path,
) -> Result<ManifestOutcome, String> {
    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir);
    let dir = layout.manifests_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let path = dir.join(format!("{MANIFEST_NAME}.json"));

    let wanted = serde_json::to_string_pretty(&manifest_json(kanban_bin))
        .map_err(|error| format!("cannot encode the manifest: {error}"))?;

    if let Ok(existing) = std::fs::read_to_string(&path)
        && existing.trim() == wanted.trim()
    {
        return Ok(ManifestOutcome::AlreadyCurrent { path });
    }

    std::fs::write(&path, format!("{wanted}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(ManifestOutcome::Deployed { path })
}

/// 删掉一个项目的看板监督清单。进程由监督器的对账循环在下一次 tick 停掉
/// （`supervisor.rs` 的 `manifest removed` 分支）。
///
/// 返回 `Ok(true)` 表示真的删了，`Ok(false)` 表示本来就没有——调用方据此决定
/// 要不要把「移除」当成功。**不删任何看板数据。**
// 调用方 `kanban/remove` RPC 在同分支的后续提交里接上（计划任务 6），接线后删除。
pub(crate) fn remove_supervisor_manifest(workdir: &Path) -> Result<bool, String> {
    let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir)
        .manifests_dir()
        .join(format!("{MANIFEST_NAME}.json"));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
    }
}

/// 清理「清单在、`added.json` 不在」的残留。
///
/// 这类项目的看板是本次改造前由 `flags/set` 批量部署出来的，没有用户的显式添加
/// 记录。按新规则它们必须表现为「未添加」，于是清单要清掉（进程随之被停）。
///
/// **只删清单**：`board.json`、`inbox/`、卡片一律不动，用户重新添加就全回来。
/// 返回被清理的项目路径，供实施记录与用户核对。
pub(crate) fn sweep_orphan_manifests(projects: &[std::path::PathBuf]) -> Vec<String> {
    sweep_orphan_manifests_with(projects, probe_board_short)
}

/// 启动清理要扫哪些项目。
///
/// 两处容易漏：
///
/// 1. **登记的 workspace 全要扫**——改造前的清单是「开关一开就批量部署」的
///    派生物，散在每个登记项目里。
/// 2. **宿主自己的工作目录也要扫**——`flags/set` 当年同样给它部署过清单，
///    只扫登记表会把它漏成「用户没添加过却仍被拉起」的那一个。
///
/// 抽成纯函数是为了能被直接断言：原先的验收靠 `include_str!` + 空白折叠去匹配
/// `serve()` 源码文本，改个换行或抽个局部变量就断，且断的时候只报「字符串不
/// 匹配」，看不出到底漏了哪一项。
pub(crate) fn sweep_targets(
    registered: impl IntoIterator<Item = PathBuf>,
    host_workdir: &Path,
) -> Vec<PathBuf> {
    let mut targets: Vec<PathBuf> = registered.into_iter().collect();
    targets.push(host_workdir.to_path_buf());
    targets
}

/// 清理时用的探测预算。
///
/// 启动清理发生在进入请求循环之前，拖太久会让整个 sidecar 迟迟不回话。本地
/// unix socket 一问通常是毫秒级；这里给足余量，只为覆盖「进程正忙」的情形，
/// 因为那种情形恰好也是**不该**删清单的情形。
const SWEEP_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);

fn probe_board_short(root: &Path) -> BoardProbe {
    probe_board(root, SWEEP_PROBE_TIMEOUT)
}

/// [`sweep_orphan_manifests`] 的可注入版本。
///
/// 探测要发真实 socket 询问，没法在纯文件系统夹具里造出来，所以把这一位抽成
/// 参数：测试用它喂 `Answered` / `Busy` / `NotRunning`，生产用
/// [`probe_board_short`]。
pub(crate) fn sweep_orphan_manifests_with(
    projects: &[std::path::PathBuf],
    probe: impl Fn(&Path) -> BoardProbe,
) -> Vec<String> {
    let mut swept = Vec::new();
    for project in projects {
        if crate::kanban_install::is_added(project) {
            continue;
        }
        // 先看一眼有没有卡真在跑。改造前批量部署过清单的项目里，有的正在推进
        // 任务；只按「没有 added.json」就停进程，等于把用户跑到一半的产出静默
        // 终止。删错了不可逆（进程被杀，卡的中间状态就丢了），所以这里一律往
        // 保守方向判：没答上也算「可能在跑」。
        match probe(project) {
            BoardProbe::NotRunning => {}
            BoardProbe::Answered(board) => {
                let running = crate::rpc::kanban::running_card_titles(&board);
                if !running.is_empty() {
                    tracing::warn!(
                        project = %project.display(),
                        cards = ?running,
                        "keeping an orphan kanban manifest: its board still has running cards"
                    );
                    continue;
                }
            }
            BoardProbe::Busy(detail) => {
                tracing::warn!(
                    project = %project.display(),
                    %detail,
                    "keeping an orphan kanban manifest: the board did not answer"
                );
                continue;
            }
        }
        match remove_supervisor_manifest(project) {
            Ok(true) => swept.push(project.to_string_lossy().to_string()),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    %error,
                    project = %project.display(),
                    "cannot sweep an orphan kanban manifest"
                );
            }
        }
    }
    swept
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 从已部署的清单文件读回它，避免测试重复写死占位替换逻辑。
    fn supervisor_manifest(path: &Path) -> yi_agent_supervisors::manifest::SupervisorManifest {
        yi_agent_supervisors::manifest::load_manifests(path.parent().unwrap())
            .into_iter()
            .find(|m| m.name == MANIFEST_NAME)
            .expect("the deployed manifest must be loadable")
    }

    /// 清单缺席时必须写出来，且能被既有加载器读回。
    #[test]
    fn a_missing_manifest_is_deployed_and_loadable() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");

        let outcome = ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        let ManifestOutcome::Deployed { path } = outcome else {
            panic!("a missing manifest must be deployed, got {outcome:?}");
        };

        let loaded = yi_agent_supervisors::manifest::load_manifests(path.parent().unwrap());
        let manifest = loaded
            .iter()
            .find(|m| m.name == "superpowers-kanban")
            .expect("the deployed manifest must be loadable by name");
        assert_eq!(manifest.switch_key, "superpowers_kanban");
        assert!(manifest.stop_when_disabled);
        assert!(manifest.session_driver);
        assert_eq!(
            manifest.command, "/opt/kanban/superpowers-kanban",
            "the command must be the absolute path it was given, never a bare name"
        );
    }

    /// 内容已一致时不再重写，避免每次开开关都动文件。
    #[test]
    fn a_current_manifest_is_left_alone() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        let first = ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        let ManifestOutcome::Deployed { path } = first else {
            panic!("first call must deploy");
        };
        let before = std::fs::read_to_string(&path).unwrap();

        let second = ensure_supervisor_manifest(workdir.path(), bin).unwrap();

        assert!(
            matches!(second, ManifestOutcome::AlreadyCurrent { .. }),
            "an unchanged manifest must not be rewritten, got {second:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    /// 清单缺失 → unavailable，且不是错误。桌面据此隐藏面板。
    #[test]
    fn a_missing_manifest_reports_unavailable() {
        let workdir = tempfile::tempdir().unwrap();
        let payload = board_payload(workdir.path(), std::time::Duration::from_millis(200));
        assert_eq!(payload["state"], "unavailable");
        assert!(
            payload["detail"].as_str().unwrap().contains("manifest"),
            "the detail must name the missing manifest: {payload}"
        );
    }

    /// 清单在但 socket 不在（进程没跑）→ unavailable，detail 指出 socket。
    ///
    /// socket 路径要经 `query_socket_path` 算，不能假设它就是
    /// `<state_dir>/superpowers-kanban.sock`：macOS 的 TMPDIR 本身就长，算上
    /// 项目路径必然超过 `sun_path` 的 103 字节上限，解析器会把它重写成
    /// `<tmp>/plugin-<hash>.sock`（看板侧用同一套规则 bind）。
    #[test]
    fn an_absent_socket_reports_unavailable_with_the_path() {
        let workdir = tempfile::tempdir().unwrap();
        let manifest = ensure_supervisor_manifest(workdir.path(), Path::new("/bin/true")).unwrap();
        let ManifestOutcome::Deployed { path } = manifest else {
            panic!("first call must deploy");
        };
        let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path());
        let state_dir = layout.state_dir(MANIFEST_NAME);
        let expected = supervisor_manifest(&path)
            .query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
            .expect("the deployed manifest declares a socket")
            .expect("the socket path resolves");

        let payload = board_payload(workdir.path(), std::time::Duration::from_millis(200));

        assert_eq!(payload["state"], "unavailable");
        let detail = payload["detail"].as_str().unwrap();
        assert!(
            detail.contains(&expected.display().to_string()),
            "detail must name {expected:?}, got: {detail}"
        );
    }

    /// 看板应答什么，宿主就转交什么——不解释、不改写。
    #[test]
    fn the_board_answer_is_relayed_verbatim() {
        let workdir = tempfile::tempdir().unwrap();
        let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path());
        let deployed = ensure_supervisor_manifest(workdir.path(), Path::new("/bin/true")).unwrap();
        let ManifestOutcome::Deployed { path } = deployed else {
            panic!("first call must deploy");
        };
        let state_dir = layout.state_dir(MANIFEST_NAME);
        std::fs::create_dir_all(&state_dir).unwrap();
        // 与看板侧 `plugin_socket_for` 同一套规则：短路径直通，长路径回退到
        // `<tmp>/plugin-<hash>.sock`。照抄 `<state_dir>/*.sock` 会在 macOS 上谈崩。
        let sock = supervisor_manifest(&path)
            .query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
            .expect("the deployed manifest declares a socket")
            .expect("the socket path resolves");
        if let Some(parent) = sock.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }

        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert!(
                line.contains("\"plugin.query\""),
                "unexpected request: {line}"
            );
            stream
                .write_all(br#"{"type":"plugin.result","value":{"cards":[{"id":"c1"}]}}"#.as_ref())
                .unwrap();
            stream.write_all(b"\n").unwrap();
        });

        let payload = board_payload(workdir.path(), std::time::Duration::from_secs(2));
        server.join().unwrap();

        assert_eq!(payload["state"], "ok", "payload: {payload}");
        assert_eq!(payload["board"]["cards"][0]["id"], "c1");
    }

    /// 二进制找不到时必须返回 None，而不是编一个路径让 supervisor 反复重启失败。
    #[test]
    fn a_missing_binary_resolves_to_none() {
        assert!(
            resolve_named_binary("yi-agent-kanban-must-not-exist-9f3a").is_none(),
            "an absent binary must resolve to None"
        );
    }

    /// 找得到就返回绝对路径。
    #[test]
    fn an_existing_binary_resolves_to_an_absolute_path() {
        let found = resolve_named_binary("sh").expect("`sh` is on PATH in any test env");
        assert!(
            found.is_absolute(),
            "got a relative path: {}",
            found.display()
        );
    }

    /// 二进制换路径（重建后 target 变了）必须重写清单，否则会一直跑旧产物。
    #[test]
    fn a_changed_binary_path_rewrites_the_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        ensure_supervisor_manifest(workdir.path(), Path::new("/old/bin")).unwrap();

        let outcome = ensure_supervisor_manifest(workdir.path(), Path::new("/new/bin")).unwrap();

        let ManifestOutcome::Deployed { path } = outcome else {
            panic!("a different command must redeploy, got {outcome:?}");
        };
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("/new/bin"),
            "manifest still points at the old binary: {text}"
        );
    }

    /// 指定项目时读的是**那个项目**的清单，而不是宿主进程自己的目录。
    ///
    /// 这是「开关为真却看不到板」的根因：桌面 sidecar 的 workdir 是用户主目录，
    /// 而清单由 supervisor 放在项目里。不带 `project` 时读的是宿主目录，于是
    /// 永远 unavailable。
    #[test]
    fn a_project_argument_reads_that_projects_manifest() {
        let host = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let project_dir = project.path().canonicalize().unwrap();
        let manifests =
            yi_agent_supervisors::supervisor::Layout::for_workdir(&project_dir).manifests_dir();
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(
            manifests.join("superpowers-kanban.json"),
            r#"{"name":"superpowers-kanban","command":"/bin/true","args":[],
                "switch_key":"superpowers_kanban","query_socket":"b.sock"}"#,
        )
        .unwrap();

        let payload = board_payload_for(
            host.path(),
            Some(&project_dir),
            std::time::Duration::from_millis(50),
        );

        let detail = payload["detail"].as_str().unwrap_or_default();
        assert!(
            !detail.contains("no `superpowers-kanban` manifest"),
            "the project manifest exists, so it must not be reported missing: {detail}"
        );
        assert!(
            detail.contains("b.sock"),
            "the project's socket must be the one attempted, got: {detail}"
        );
    }

    /// 移除看板要能删掉清单；本来没有则不算错误（幂等）。
    #[test]
    fn removing_a_manifest_is_idempotent() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        ensure_supervisor_manifest(workdir.path(), bin).unwrap();

        assert!(remove_supervisor_manifest(workdir.path()).unwrap());
        assert!(!remove_supervisor_manifest(workdir.path()).unwrap());
    }

    /// 没有清单 = 看板进程不可能在跑，探测必须答 `NotRunning` 而不是「忙」。
    #[test]
    fn probing_without_a_manifest_reports_not_running() {
        let workdir = tempfile::tempdir().unwrap();
        match probe_board(workdir.path(), std::time::Duration::from_millis(50)) {
            BoardProbe::NotRunning => {}
            other => panic!("expected NotRunning, got {other:?}"),
        }
    }

    /// 清单在但 socket 没人监听 = 进程没起，同样答 `NotRunning`（连不上）。
    #[test]
    fn probing_a_dead_socket_reports_not_running() {
        let workdir = tempfile::tempdir().unwrap();
        write_manifest_with_socket(workdir.path());
        match probe_board(workdir.path(), std::time::Duration::from_millis(100)) {
            BoardProbe::NotRunning => {}
            other => panic!("expected NotRunning, got {other:?}"),
        }
    }

    /// socket 连上了却不应答 = 进程正忙着。这绝不能当成「没在跑」：那会让移除
    /// 停掉一个正在干活的看板。移除臂据此拒绝，所以探测必须答 `Busy`。
    #[test]
    fn probing_an_unresponsive_socket_reports_busy() {
        let workdir = tempfile::tempdir().unwrap();
        let socket = write_manifest_with_socket(workdir.path());

        // 只 accept、不读不写：客户端会等到读超时。
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let held = std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });

        match probe_board(workdir.path(), std::time::Duration::from_millis(120)) {
            BoardProbe::Busy(detail) => {
                assert!(
                    detail.contains(&socket.display().to_string()),
                    "the busy detail must name the socket, got: {detail}"
                );
            }
            other => panic!("expected Busy, got {other:?}"),
        }
        let _ = held.join();
    }

    /// 手写一份清单，`query_socket` 用 `{state_dir}` 占位，让探测走真实解析链。
    ///
    /// 返回**解析后**的 socket 路径：路径过长时会回退到 `$TMPDIR/plugin-<hash>.sock`，
    /// 测试必须按同一套规则拿到真实位置，不能自己拼。
    fn write_manifest_with_socket(workdir: &Path) -> PathBuf {
        let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir);
        let dir = layout.manifests_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let state_dir = layout.state_dir(MANIFEST_NAME);
        std::fs::create_dir_all(&state_dir).unwrap();
        let manifest = json!({
            "name": MANIFEST_NAME,
            "command": "/nonexistent/superpowers-kanban",
            "args": ["run"],
            "switch_key": SWITCH_KEY,
            "query_socket": "{state_dir}/superpowers-kanban.sock",
        });
        let encoded = serde_json::to_string_pretty(&manifest).unwrap();
        std::fs::write(dir.join(format!("{MANIFEST_NAME}.json")), &encoded).unwrap();
        yi_agent_supervisors::manifest::SupervisorManifest::parse(&encoded)
            .expect("our own manifest parses")
            .query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
            .expect("declared")
            .expect("a short enough socket path")
    }

    // ---- 结构化 `reason` 分类（Task 2） ----

    /// 死 socket 文件（bind 后 drop，文件留在盘上）= 进程没了。
    ///
    /// 连接被拒的 `QueryError::Connect` 在 Display 里已经带了路径，所以 `detail`
    /// 里路径必须**只出现一次**：拼两次会让日志里同一路径出现两次，读不出
    /// 「哪个是端口、哪个是原因」。
    #[test]
    fn board_outcome_classifies_connect_error_as_not_running_without_duplicate_path() {
        let workdir = tempfile::tempdir().unwrap();
        let socket = write_manifest_with_socket(workdir.path());
        // bind 后立刻 drop：socket 文件留在盘上，但没人 listen。
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());

        let outcome = board_outcome_for(
            workdir.path(),
            None,
            true,
            std::time::Duration::from_millis(200),
        );

        match outcome {
            BoardOutcome::Unavailable { reason, detail } => {
                assert_eq!(reason, UnavailableReason::NotRunning, "detail: {detail}");
                let socket = socket.display().to_string();
                assert_eq!(
                    detail.matches(&socket).count(),
                    1,
                    "the socket path must appear exactly once in the detail: {detail}"
                );
            }
            other => panic!("expected Unavailable(NotRunning), got {other:?}"),
        }
    }

    /// socket 连上了却不回包 = 进程正忙着。桌面据此显示「响应较慢」而不是
    /// 「暂时不可用」，所以判据必须与 [`probe_board`] 的 `Busy` 一致。
    #[test]
    fn board_outcome_classifies_timeout_as_busy() {
        let workdir = tempfile::tempdir().unwrap();
        let socket = write_manifest_with_socket(workdir.path());

        // 只 accept、不读不写：客户端会等到读超时。
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let held = std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });

        let outcome = board_outcome_for(
            workdir.path(),
            None,
            true,
            std::time::Duration::from_millis(120),
        );

        match outcome {
            BoardOutcome::Unavailable { reason, detail } => {
                assert_eq!(reason, UnavailableReason::Busy, "detail: {detail}");
            }
            other => panic!("expected Unavailable(Busy), got {other:?}"),
        }
        let _ = held.join();
    }

    /// 开关为关 → `disabled`，且**根本不连 socket**。
    ///
    /// 「不连」是这里的关键：开关关着还去探测，等于把一次可能卡 3 秒的同步读
    /// 放在渲染面板的热路径上。用非阻塞 accept 证明没有连接挂上来。
    #[test]
    fn board_outcome_returns_disabled_when_switch_off() {
        let workdir = tempfile::tempdir().unwrap();
        let socket = write_manifest_with_socket(workdir.path());
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();

        let outcome = board_outcome_for(
            workdir.path(),
            None,
            false,
            std::time::Duration::from_millis(500),
        );

        match outcome {
            BoardOutcome::Unavailable { reason, .. } => {
                assert_eq!(reason, UnavailableReason::Disabled);
            }
            other => panic!("expected Unavailable(Disabled), got {other:?}"),
        }
        assert!(
            listener.accept().is_err(),
            "a disabled switch must not touch the socket"
        );
    }

    /// 空项目目录（无清单、无 `added.json`）→ `not_added`。桌面据此提示
    /// 「该项目尚未启用看板」，而不是让人去点重试。
    #[test]
    fn board_outcome_returns_not_added_when_manifest_missing_and_not_added() {
        let workdir = tempfile::tempdir().unwrap();

        let outcome = board_outcome_for(
            workdir.path(),
            None,
            true,
            std::time::Duration::from_millis(100),
        );

        match outcome {
            BoardOutcome::Unavailable { reason, .. } => {
                assert_eq!(reason, UnavailableReason::NotAdded);
            }
            other => panic!("expected Unavailable(NotAdded), got {other:?}"),
        }
    }

    /// 清单缺失但用户**添加过** → `error`。记录还在、清单没了属于真异常，
    /// 桌面该给「立即重试」；判成 `not_added` 会误导用户再添加一次。
    #[test]
    fn board_outcome_reports_error_when_an_added_project_lost_its_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        crate::kanban_install::mark_added(workdir.path(), true).unwrap();

        let outcome = board_outcome_for(
            workdir.path(),
            None,
            true,
            std::time::Duration::from_millis(100),
        );

        match outcome {
            BoardOutcome::Unavailable { reason, .. } => {
                assert_eq!(reason, UnavailableReason::Error);
            }
            other => panic!("expected Unavailable(Error), got {other:?}"),
        }
    }

    /// 线名必须稳定：前端按这些字符串分流文案，改名等于让旧前端全部退化成兜底。
    #[test]
    fn unavailable_reasons_have_stable_wire_names() {
        for (reason, expected) in [
            (UnavailableReason::Starting, "starting"),
            (UnavailableReason::NotRunning, "not_running"),
            (UnavailableReason::Busy, "busy"),
            (UnavailableReason::Disabled, "disabled"),
            (UnavailableReason::NotAdded, "not_added"),
            (UnavailableReason::Error, "error"),
        ] {
            assert_eq!(reason.as_str(), expected, "wire name of {reason:?}");
        }
    }

    /// 线格式只有一个出口：`state` 仍是 `unavailable`，`reason` 必带。
    #[test]
    fn unavailable_payload_carries_state_reason_and_detail() {
        let payload = unavailable_payload(UnavailableReason::Starting, "bring-up in flight");

        assert_eq!(payload["state"], "unavailable");
        assert_eq!(payload["reason"], "starting");
        assert_eq!(payload["detail"], "bring-up in flight");
    }

    /// `board_payload_for` 是 `board_outcome_for` 的薄包装：签名不变，新字段带上。
    #[test]
    fn board_payload_for_carries_the_reason() {
        let workdir = tempfile::tempdir().unwrap();

        let payload =
            board_payload_for(workdir.path(), None, std::time::Duration::from_millis(100));

        assert_eq!(payload["state"], "unavailable");
        assert_eq!(payload["reason"], "not_added");
        assert!(payload["detail"].is_string(), "payload: {payload}");
    }

    /// 超时的文案判据要同时覆盖 macOS 与 Linux 的 `EAGAIN` 写法（unix socket
    /// 的读写超时表现为 `EAGAIN`，不是 `ETIMEDOUT`）。
    #[test]
    fn an_io_timeout_message_is_recognized_on_macos_and_linux() {
        assert!(io_message_is_timeout(
            "cannot read the reply: Resource temporarily unavailable (os error 35)"
        ));
        assert!(io_message_is_timeout(
            "cannot read the reply: Resource temporarily unavailable (os error 11)"
        ));
        assert!(io_message_is_timeout("cannot read the reply: timed out"));
        assert!(!io_message_is_timeout(
            "cannot connect to the query socket at /tmp/x.sock: Connection refused (os error 61)"
        ));
        assert!(!io_message_is_timeout(
            "the peer closed the connection without replying"
        ));
    }

    /// 清单在、`added.json` 不在 = 改造前的残留。要清掉清单，且**不碰任何数据**。
    #[test]
    fn sweeping_removes_manifests_without_an_added_record() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        let board = crate::kanban_install::added_path(workdir.path())
            .parent()
            .unwrap()
            .join("board.json");
        // 真实的改造前残留一定已经有状态目录（看板跑过），所以这里也建出来：
        // 否则测不出「清理清单时不动同目录下的数据」。
        std::fs::create_dir_all(board.parent().unwrap()).unwrap();
        std::fs::write(&board, r#"{"cards":[],"next_order":0}"#).unwrap();
        // 用户明确要求 `inbox/` 也不能动：它装着还没进板的投递。
        let inbox_file = board.parent().unwrap().join("inbox").join("note.json");
        std::fs::create_dir_all(inbox_file.parent().unwrap()).unwrap();
        std::fs::write(&inbox_file, r#"{"id":"n1","title":"待办"}"#).unwrap();

        let swept = sweep_orphan_manifests(&[workdir.path().to_path_buf()]);

        assert_eq!(swept, vec![workdir.path().to_string_lossy().to_string()]);
        // 数据必须还在：清理只针对清单。
        assert!(board.exists());
        assert!(
            inbox_file.exists(),
            "inbox 下的投递不能随清理消失: {}",
            inbox_file.display()
        );
        let manifest = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(!manifest.exists());
    }

    /// 启动清理必须扫「登记的项目 + 宿主自己的工作目录」两处。
    #[test]
    fn sweep_targets_cover_registered_projects_and_the_host_workdir() {
        let targets = sweep_targets(
            [PathBuf::from("/proj/a"), PathBuf::from("/proj/b")],
            Path::new("/host"),
        );

        assert_eq!(
            targets,
            vec![
                PathBuf::from("/proj/a"),
                PathBuf::from("/proj/b"),
                PathBuf::from("/host")
            ],
            "the host workdir must be swept too: flags/set used to deploy a manifest there"
        );
    }

    /// 残留清单对应的看板若还有卡在跑，**不能**停它：那是用户的产出。
    ///
    /// 改造前批量部署过清单的项目里，真有看板在推进任务。只按 `added.json`
    /// 缺失就删清单，等于下次启动把它们静默停掉——用户看到的是「我的卡跑到一半
    /// 不见了」。所以清理前必须先问一次板面。
    #[test]
    fn sweeping_spares_a_project_whose_board_is_mid_run() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        ensure_supervisor_manifest(workdir.path(), bin).unwrap();

        let swept = sweep_orphan_manifests_with(&[workdir.path().to_path_buf()], |_root| {
            BoardProbe::Answered(json!({
                "cards": [{ "id": "c1", "title": "正在跑的卡", "state": "running" }],
            }))
        });

        assert!(
            swept.is_empty(),
            "a board with a running card must not be swept: {swept:?}"
        );
        let manifest = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(manifest.exists(), "the manifest was removed anyway");
    }

    /// 探测没答上（`Busy`）时按「可能在跑」处理，宁可不清理。
    #[test]
    fn sweeping_spares_a_project_when_the_probe_cannot_answer() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        ensure_supervisor_manifest(workdir.path(), bin).unwrap();

        let swept = sweep_orphan_manifests_with(&[workdir.path().to_path_buf()], |_root| {
            BoardProbe::Busy("timed out".to_string())
        });

        assert!(
            swept.is_empty(),
            "an unanswered probe must be treated as busy"
        );
        let manifest = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(manifest.exists());
    }

    /// 板面读到了、但只有已完成或 stale 的卡：可以清理。
    #[test]
    fn sweeping_proceeds_when_no_card_is_actually_running() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        ensure_supervisor_manifest(workdir.path(), bin).unwrap();

        let swept = sweep_orphan_manifests_with(&[workdir.path().to_path_buf()], |_root| {
            BoardProbe::Answered(json!({
                "cards": [
                    { "id": "c1", "title": "做完了", "state": "done" },
                    { "id": "c2", "title": "旧的", "state": "running", "stale": true },
                ],
            }))
        });

        assert_eq!(swept, vec![workdir.path().to_string_lossy().to_string()]);
    }

    /// 有 `added.json` 的项目，清单不能被动。
    #[test]
    fn sweeping_leaves_properly_added_projects_alone() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        crate::kanban_install::mark_added(workdir.path(), true).unwrap();

        let swept = sweep_orphan_manifests(&[workdir.path().to_path_buf()]);

        assert!(swept.is_empty());
        let manifest = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(manifest.exists());
    }

    // ---- `query_project_command`：合并 / 取消合并的转发（Task 2） ----
    //
    // 这一组只直接调本函数，**不经过** RPC 臂：它钉的是「宿主与看板之间那一行
    // JSON 的形状」（帧结构、超时、清单/socket 解析、以及开关关闭时的拒绝）。
    // 「RPC 名 → 看板方法名」这条映射由 `rpc/kanban.rs` 的臂决定，因此改由
    // `server/tests/kanban.rs` 里走完整分派的用例覆盖；这里传进去的
    // `merge_request` / `merge_cancel` 是**已经被映射好**的字面量。

    /// 转发合并指令：method 与 `card_id` 必须原样送到看板，应答原样交给调用方。
    ///
    /// 用真实 `UnixListener` 而不是伪造客户端，是因为这里要守的正是「宿主与看板
    /// 之间那一行 JSON 的形状」：帧是 `plugin.query`、参数键是看板侧的 `card_id`、
    /// 应答原样回传。方法名从参数进来，本用例传的就是映射后的 `merge_request`。
    #[test]
    fn query_project_command_relays_merge_request_over_socket() {
        let workdir = tempfile::tempdir().unwrap();
        let socket = write_manifest_with_socket(workdir.path());
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let server = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert!(
                line.contains("\"method\":\"merge_request\""),
                "the kanban method must be `merge_request`, got: {line}"
            );
            assert!(
                line.contains("\"card_id\":\"c1\""),
                "the card id must be forwarded verbatim, got: {line}"
            );
            stream
                .write_all(
                    br#"{"type":"plugin.result","value":{"status":"queued","position":1}}"#
                        .as_ref(),
                )
                .unwrap();
            stream.write_all(b"\n").unwrap();
        });

        let value = query_project_command(
            workdir.path(),
            true,
            "merge_request",
            &json!({ "card_id": "c1" }),
            std::time::Duration::from_secs(2),
        );
        server.join().unwrap();

        assert_eq!(
            value.unwrap(),
            json!({ "status": "queued", "position": 1 }),
            "the board answer must be relayed verbatim"
        );
    }

    /// 取消合并走同一条通道，只是方法名不同：分开测是因为看板侧是两个独立
    /// 方法，通道对两者的处理不该有差别（参数键、应答转交、错误映射都一样）。
    #[test]
    fn query_project_command_relays_merge_cancel_over_socket() {
        let workdir = tempfile::tempdir().unwrap();
        let socket = write_manifest_with_socket(workdir.path());
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let server = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert!(
                line.contains("\"method\":\"merge_cancel\""),
                "the kanban method must be `merge_cancel`, got: {line}"
            );
            assert!(
                line.contains("\"card_id\":\"c2\""),
                "the card id must be forwarded verbatim, got: {line}"
            );
            stream
                .write_all(br#"{"type":"plugin.result","value":{"status":"cancelled"}}"#.as_ref())
                .unwrap();
            stream.write_all(b"\n").unwrap();
        });

        let value = query_project_command(
            workdir.path(),
            true,
            "merge_cancel",
            &json!({ "card_id": "c2" }),
            std::time::Duration::from_secs(2),
        );
        server.join().unwrap();

        assert_eq!(value.unwrap(), json!({ "status": "cancelled" }));
    }

    /// 开关关闭时直接拒绝，且**不碰 socket**：合并是会改状态的动作，开关关着还去
    /// 连一次，等于给一个不该发生的操作留了发起入口。
    #[test]
    fn query_project_command_rejects_when_switch_off() {
        let workdir = tempfile::tempdir().unwrap();
        let socket = write_manifest_with_socket(workdir.path());
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();

        let error = query_project_command(
            workdir.path(),
            false,
            "merge_request",
            &json!({ "card_id": "c1" }),
            std::time::Duration::from_millis(500),
        )
        .expect_err("a disabled switch must refuse the command");

        assert!(
            error.contains("开关已关闭"),
            "the error must say the switch is off: {error}"
        );
        assert!(
            listener.accept().is_err(),
            "a disabled switch must not touch the socket"
        );
    }

    /// 项目没有看板清单 → 明确说「尚未启用」，不去猜 socket 在哪。
    #[test]
    fn query_project_command_rejects_when_manifest_missing() {
        let workdir = tempfile::tempdir().unwrap();

        let error = query_project_command(
            workdir.path(),
            true,
            "merge_request",
            &json!({ "card_id": "c1" }),
            std::time::Duration::from_millis(100),
        )
        .expect_err("a project without a manifest must refuse the command");

        assert!(
            error.contains("尚未启用看板"),
            "the error must say the board is not enabled: {error}"
        );
    }

    /// socket 连不上（进程没起）→ 文案要点出「服务未运行」，而不是抛一句英文
    /// 的 IO 错误给用户。
    #[test]
    fn query_project_command_reports_an_unreachable_socket_clearly() {
        let workdir = tempfile::tempdir().unwrap();
        // 清单在、socket 文件从未 bind：典型的「看板进程没起来」。
        let socket = write_manifest_with_socket(workdir.path());
        assert!(!socket.exists(), "the fixture must not bind the socket");

        let error = query_project_command(
            workdir.path(),
            true,
            "merge_request",
            &json!({ "card_id": "c1" }),
            std::time::Duration::from_millis(200),
        )
        .expect_err("an unreachable socket must be reported");

        assert!(
            error.contains("看板服务未运行"),
            "the error must explain that the service is not running: {error}"
        );
    }
}
