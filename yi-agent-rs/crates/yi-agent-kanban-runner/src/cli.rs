//! Superpowers 看板 CLI 的库入口：`yi-agent kanban <verb> ...`。
//!
//! 看板不再是独立二进制——它由主程序 `yi-agent` 以子命令形式暴露，本模块是那条
//! 子命令的唯一实现。`yi-agent` 把 `kanban` 之后的参数原样交给
//! [`run_from_args`]，由它返回退出码（主程序据此 `exit`），因此本模块不碰
//! `std::process::exit`，也不会初始化主程序的 tracing（`list`/`workdir`/
//! `manifest` 的 stdout 必须绝对纯净）。
//!
//! 用法：
//! - `yi-agent kanban run --runtime-dir <d> --state-dir <d> [--project-root <d>] [--interval-secs N]`
//! - `yi-agent kanban add <spec> <plan> [--state-dir <d>]`——把一对 spec/plan 投进 `inbox`
//! - `yi-agent kanban add-merge <source> [--base <ref>] [--state-dir <d>]`——投递一张合并卡
//! - `yi-agent kanban list [--state-dir <d>]`——打印队列与待消费的投递
//! - `yi-agent kanban on|off [--state-dir <d>]`——写项目层开关
//! - `yi-agent kanban workdir [--state-dir <d>]`——打印该状态目录对应的项目根（skill 用）
//! - `yi-agent kanban manifest`——打印本插件的 supervisor 清单（宿主 `plugin/install` 用）
//!
//! `run` 只做一件事：周期性推进队列；它由 supervisor 按清单拉起，直到进程被杀。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::Parser;

use crate::client::BoardDaemon;
use crate::dispatch::validate_delivery_deps;
use crate::service::BoardService;
use yi_agent_kanban_core::calendar::ConcurrencyCalendar;
use yi_agent_kanban_core::card_id::card_id_for;
use yi_agent_kanban_core::layout::{
    global_preferences_path, project_preferences_path, project_root,
};
use yi_agent_kanban_core::promotion::validate_promotion;
use yi_agent_kanban_core::switch::{BoardSwitch, SwitchValue, read_layer, resolve, write_layer};

/// `merge-finish --recover` 的三个参数。
///
/// `ack_stopped` 由离线路径强制校验（它要确认插件进程确实停了）；在线路径
/// 不需要它——daemon 自己在跑，正是「不要求人停进程」的那条路。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecoverArgs {
    action_id: String,
    ack_stopped: bool,
    /// `--state done|needs_you`：卡片仍 `Running` 时必须二选一。
    target_state: Option<String>,
}

#[derive(Debug)]
struct Args {
    /// supervisor 清单仍传 `--runtime-dir`，所以 CLI 必须继续接受它；但插件已不再
    /// 直连 daemon 建会话（改由宿主的通用驱动器每 tick 问插件 `driver/next`），
    /// 此字段暂无用途。
    #[allow(dead_code)]
    runtime_dir: PathBuf,
    state_dir: PathBuf,
    /// 预建 worktree 的落点。缺省为进程当前目录。
    project_root: PathBuf,
    /// 显式 `--interval-secs`。`None` 表示未指定，此时每个 tick 从插件设置读取
    /// `interval_secs`；只有显式给了才用这里的值覆盖配置。
    interval: Option<Duration>,
    /// 显式 `--probe-timeout-ms`：测试专用，压短探活预算。`None` 走生产缺省
    /// [`crate::client::DEFAULT_PROBE_TIMEOUT`]（2 秒）。
    probe_timeout: Option<Duration>,
}

/// 当前 tick 的睡眠周期：显式 CLI > 插件配置 > 默认 10 秒。
///
/// 每 tick 重新调用，因此设置界面改了 `interval_secs` 后下一个 tick 即生效，
/// 无需重启插件进程。
fn effective_interval(cli: Option<Duration>, state_dir: &std::path::Path) -> Duration {
    if let Some(cli) = cli {
        return cli;
    }
    let secs = ConcurrencyCalendar::load_merged(state_dir).interval_secs;
    Duration::from_secs(secs)
}

/// 会话自己这块看板的落点，由看板服务注入。
///
/// 插件平台下线后宿主不再注入 `YI_AGENT_PLUGIN_BINDING`，于是"项目从哪来"少
/// 了一层：卡片会话跑在 `.worktrees/kanban/<card>` 里，cwd 不是项目，拿它推
/// 默认目录会指向一块不存在的空看板，`state --self awaiting_merge` 直接报
/// `unknown card`。这个变量就是补那层：由服务在起会话时告诉 CLI 看板在哪。
const STATE_DIR_ENV: &str = "SUPERPOWERS_KANBAN_STATE_DIR";

/// 默认状态目录：`<项目>/.yi-agent/superpowers-kanban`。
///
/// **项目从哪来取决于模式**（设计 §7.3：不能默认为 worktree cwd，那会让会话
/// 写到另一块看板），优先级从高到低：
///
/// 1. 受管（宿主注入了 binding）：项目 = binding 里的项目。项目归属只能来自
///    binding，环境变量不能改写它。
/// 2. `SUPERPOWERS_KANBAN_STATE_DIR`：看板服务给卡片会话注入的权威落点。
///    空值当作没设——空字符串会变成空 `PathBuf`，之后所有写入都落到相对路径。
/// 3. standalone（无 binding，用户手动敲命令）：项目 = cwd，并沿用 supervisor
///    清单里 `{state_dir}` 的取值。
///
/// `--state-dir` 一律可覆盖（测试与多项目场景用）。
fn default_state_dir() -> Result<PathBuf, String> {
    resolve_default_state_dir(
        |name| std::env::var(name).ok(),
        || {
            std::env::current_dir()
                .map_err(|error| format!("could not read the current directory: {error}"))
        },
    )
}

/// `default_state_dir` 的纯函数内核：环境与 cwd 都注入，测试不必碰进程状态。
fn resolve_default_state_dir(
    lookup: impl Fn(&str) -> Option<String>,
    cwd: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    match crate::managed::context_from_env(&lookup) {
        Ok(Some(context)) => {
            return Ok(context
                .binding
                .project
                .join(".yi-agent")
                .join("superpowers-kanban"));
        }
        Ok(None) => {}
        Err(error) => return Err(error.to_string()),
    }
    if let Some(dir) = lookup(STATE_DIR_ENV).filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(cwd()?.join(".yi-agent").join("superpowers-kanban"))
}

/// 受管模式下的绑定项目（standalone 时 `None`）。
///
/// 半套上下文是错误而不是 standalone：宿主启动脚本改了、插件没跟上时，继续跑
/// 会拿 cwd 冒充项目，写进另一块看板且不报错。所以这里把 `Missing` 原样抛出，
/// 由调用方决定是拒绝启动还是报错退出。
fn managed_project() -> Result<Option<PathBuf>, String> {
    match crate::managed::context_from_env(|name| std::env::var(name).ok()) {
        Ok(Some(context)) => Ok(Some(context.binding.project)),
        Ok(None) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// 受管上下文的自检：保留键不得被插件自己的环境占用。
///
/// 只检查**当前进程环境**里出现的保留名——它们本来由宿主注入，所以"出现在环境
/// 里"是正常的；真正要拦的是插件在启动子进程/写配置时自行设置它们。当前实现
/// 不设置任何环境变量，因此这里只在**受管启动**时核对 binding 自洽（项目存在），
/// 不做猜测性的拒绝：拒绝一个由宿主自己注入的变量会让插件永远起不来。
fn check_managed_context() -> Result<(), String> {
    let Some(project) = managed_project()? else {
        return Ok(());
    };
    if project.as_os_str().is_empty() {
        return Err("the managed binding names an empty project".to_string());
    }
    Ok(())
}

/// 解析 `kanban` 之后的参数。
///
/// 接受显式的 token 序列而不是自己读 `std::env::args()`：主程序已经解析过
/// `yi-agent kanban <...>`，把尾巴交进来；单测也能不经过进程直接驱动解析器。
fn parse_args_from(tokens: impl IntoIterator<Item = String>) -> Result<Subcommand, String> {
    parse_subcommand(tokens)
}

/// `deps` 的一次调用要做的整表操作。
///
/// 全部省略（[`DepsOp::Show`]）是只读查看；其余四种是整表写入的不同入口。
/// 放在这里而不是四个布尔开关，是因为「同时给了 `--add` 和 `--clear`」在类型上
/// 就不该存在——解析期拒绝比运行期挑一个赢家安全。
#[derive(Debug, Clone, PartialEq, Eq)]
enum DepsOp {
    Show,
    Add(Vec<String>),
    Remove(Vec<String>),
    Set(Vec<String>),
    Clear,
}

impl DepsOp {
    fn is_write(&self) -> bool {
        !matches!(self, DepsOp::Show)
    }
}

#[derive(Debug)]
enum Subcommand {
    Run(Args),
    Add {
        state_dir: PathBuf,
        spec: String,
        plan: String,
        depends_on: Vec<String>,
    },
    AddPrequeued {
        state_dir: PathBuf,
        title: String,
    },
    Promote {
        state_dir: PathBuf,
        card_id: String,
        spec: String,
        plan: String,
        title: Option<String>,
        depends_on: Vec<String>,
    },
    /// 查看或整表改写一张卡的前置依赖。
    Deps {
        state_dir: PathBuf,
        card_id: String,
        op: DepsOp,
    },
    List {
        state_dir: PathBuf,
        all: bool,
    },
    AddMerge {
        state_dir: PathBuf,
        source: String,
        base: Option<String>,
    },
    Workdir {
        state_dir: PathBuf,
    },
    Switch {
        state_dir: PathBuf,
        value: SwitchValue,
    },
    Done {
        state_dir: PathBuf,
        card_id: String,
    },
    /// 模型声明一张卡的状态。`card_id` 为 `None` 时取 `SUPERPOWERS_KANBAN_CARD`。
    State {
        state_dir: PathBuf,
        card_id: Option<String>,
        state: String,
        detail: Option<String>,
    },
    MergeRequest {
        state_dir: PathBuf,
        card_id: String,
    },
    MergeFinish {
        state_dir: PathBuf,
        card_id: String,
        /// 人工恢复一条未结算的合并记录。必须与 `--attempt`、`--ack-stopped`
        /// 一起用；普通调用绝不走这条路。
        ///
        /// 第三个字段是 `--state`：只对「卡片仍 `Running`」的那一次恢复有意
        /// 意义——不给出结论就不许替它决定。`daemon` 在跑时送在线恢复，不在
        /// 时才退回离线路径。
        recover: Option<RecoverArgs>,
    },
    /// 退出合并队列。只在 `merge_queued` 上成立——已经开跑的合并不能退。
    MergeCancel {
        state_dir: PathBuf,
        card_id: String,
    },
    /// 把合并队列里的指定卡片置顶到队首（下一个合并）。
    MergePrioritize {
        state_dir: PathBuf,
        card_id: String,
    },
    Archive {
        state_dir: PathBuf,
        card_id: Option<String>,
        all_terminal: bool,
    },
    Purge {
        state_dir: PathBuf,
        card_id: Option<String>,
        all_archived: bool,
    },
    /// 打印本插件的 supervisor 清单（自述），供宿主的通用 `plugin/install` 安装。
    ///
    /// 不接受任何参数：清单里除 `command` 外的内容都不依赖运行环境，
    /// `command` 取**当前可执行文件**的绝对路径。
    Manifest,
}

const USAGE: &str =
    "usage: yi-agent kanban <run|add|add-prequeued|promote|add-merge|merge-request|merge-finish|merge-cancel|merge-prioritize|done|state|deps|archive|purge|list|on|off|workdir|manifest> [...]
  run            --runtime-dir <d> --state-dir <d> [--project-root <d>] [--interval-secs N]
  add            <spec> <plan> [--depends-on <id>]... [--state-dir <d>]
  add-prequeued  <title> [--state-dir <d>]
  promote        <card-id> <spec> <plan> [--title <t>] [--depends-on <id>]... [--state-dir <d>]
  add-merge      <source> [--base <ref>] [--state-dir <d>]
  merge-request <card-id> [--state-dir <d>]
  merge-finish  <card-id> [--state-dir <d>]
  merge-finish  <card-id> --recover --attempt <action-id> [--ack-stopped] [--state done|needs_you] [--state-dir <d>]
  merge-cancel  <card-id> [--state-dir <d>]
  merge-prioritize <card-id> [--state-dir <d>]
  done          <card-id> [--state-dir <d>]
  state         <card-id> <state> [--detail <t>] | --self <state> [--detail <t>] [--state-dir <d>]
  deps          <card-id> [--add <id>...|--remove <id>...|--set <id>...|--clear] [--state-dir <d>]
  archive       <card-id>|--all-terminal [--state-dir <d>]
  purge         <card-id>|--all-archived [--state-dir <d>]
  list          [--all] [--state-dir <d>]
  on|off        [--state-dir <d>]
  workdir       [--state-dir <d>]
  manifest      打印本插件的 supervisor 清单（宿主的通用 plugin/install 消费）";

/// The namespace the manifest puts in front of every CLI verb.
///
/// The release manifest names verbs `kanban:add`, because the manifest schema
/// requires a leading namespace and forbids hyphens in it (several real verbs
/// are hyphenated: `add-prequeued`, `merge-request`). The bare spelling is what
/// the skill and every existing invocation use, so both must resolve to the same
/// command: strip the prefix on the way in rather than carrying two names
/// through the whole parser.
const VERB_NAMESPACE: &str = "kanban:";

/// `clap` command tree for `yi-agent kanban`.
///
/// `USAGE` remains the single source of truth for the verb list (the skill and the
/// release docs are checked against it), so the clap tree is not allowed to drift
/// from it: `clap_subcommands_match_usage_verbs` compares the two.
///
/// `--state-dir` is `global` on purpose: it may appear anywhere after the verb —
/// after positional arguments and after `--depends-on` values included. Verbs that
/// do not need a state dir fall back to [`default_state_dir`]; `run` must be told
/// explicitly (see [`KanbanVerb::Run`]) and `manifest` rejects it outright.
#[derive(Debug, clap::Parser)]
#[command(name = "yi-agent kanban", disable_help_subcommand = true)]
struct KanbanCli {
    #[arg(long = "state-dir", global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    verb: KanbanVerb,
}

/// The clap form of the verbs listed in `USAGE`.
#[derive(Debug, clap::Subcommand)]
enum KanbanVerb {
    /// 常驻推进循环（supervisor 按清单拉起）。
    ///
    /// `--state-dir` 在这里是**必填**选项而不是全局可选项：`run` 是唯一没有
    /// `default_state_dir()` 兜底的动词，猜错目录会让插件推进另一块看板。
    Run {
        /// supervisor 清单仍传它，所以必须接受；插件已不再用它建会话。
        #[arg(long = "runtime-dir")]
        runtime_dir: PathBuf,
        #[arg(long = "state-dir")]
        state_dir: PathBuf,
        /// 预建 worktree 的落点，缺省为当前目录。
        #[arg(long = "project-root")]
        project_root: Option<PathBuf>,
        /// 显式覆盖 tick 间隔；缺省时每 tick 从插件设置读取。
        #[arg(long = "interval-secs")]
        interval_secs: Option<u64>,
        /// 测试专用：毫秒级 tick 间隔，用来压短进程测试的等待窗口。
        ///
        /// 隐藏开关，不进 `--help`、不进 `USAGE`，生产路径不传它；生产语义仍是
        /// `--interval-secs`。与 `--interval-secs` 互斥，避免两套间隔谁生效靠猜。
        #[arg(long = "interval-ms", hide = true, conflicts_with = "interval_secs")]
        interval_ms: Option<u64>,
        /// 测试专用：毫秒级探活预算，缺省是 2 秒的生产值。
        ///
        /// 隐藏开关，同上：只有进程测试传它，用来在极短窗口内收满三次失联。
        #[arg(long = "probe-timeout-ms", hide = true)]
        probe_timeout_ms: Option<u64>,
    },
    /// 把一对 spec/plan 投进 `inbox`。
    Add {
        spec: String,
        plan: String,
        /// 可重复：`--depends-on x --depends-on y`。
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
    },
    /// 只记一个想法的标题，不要求 spec/plan。
    AddPrequeued { title: String },
    /// 给一张 `PreQueued` 卡补上 spec/plan 并投递。
    Promote {
        card_id: String,
        spec: String,
        plan: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
    },
    /// 投递一张合并卡。
    AddMerge {
        source: String,
        #[arg(long)]
        base: Option<String>,
    },
    /// 申请把一张 `AwaitingMerge` 的卡送进合并队列。
    MergeRequest { card_id: String },
    /// 结算一次合并。`--recover` 是人工恢复分支，三个开关只对它有意义。
    MergeFinish {
        card_id: String,
        #[arg(long)]
        recover: bool,
        #[arg(long)]
        attempt: Option<String>,
        #[arg(long = "ack-stopped")]
        ack_stopped: bool,
        #[arg(long, value_parser = ["done", "needs_you"])]
        state: Option<String>,
    },
    /// 退出合并队列（只在 `merge_queued` 上成立）。
    MergeCancel { card_id: String },
    /// 把合并队列里的指定卡片置顶到队首（只在 `merge_queued` 上成立）。
    MergePrioritize { card_id: String },
    /// 标记一张卡完成并核对分支是否已合并。
    Done { card_id: String },
    /// 模型声明一张卡的状态：`<card-id> <state>` 或 `--self <state>`。
    State {
        #[arg(value_name = "card-id")]
        card_id: Option<String>,
        #[arg(value_name = "state")]
        state: Option<String>,
        /// 取会话自己的卡（`SUPERPOWERS_KANBAN_CARD`）。
        #[arg(long = "self")]
        self_card: bool,
        #[arg(long)]
        detail: Option<String>,
    },
    /// 只读查看（无 flag）或整表改写一张卡的前置依赖。
    #[command(group(
        clap::ArgGroup::new("deps_op")
            .args(["add", "remove", "set", "clear"])
            .multiple(false)
    ))]
    Deps {
        card_id: String,
        #[arg(long, num_args = 1.., action = clap::ArgAction::Append)]
        add: Vec<String>,
        #[arg(long, num_args = 1.., action = clap::ArgAction::Append)]
        remove: Vec<String>,
        #[arg(long, num_args = 1.., action = clap::ArgAction::Append)]
        set: Vec<String>,
        #[arg(long)]
        clear: bool,
    },
    /// 归档：一张卡或全部真终止态卡，二选一。
    #[command(group(
        clap::ArgGroup::new("archive_target")
            .args(["card_id", "all_terminal"])
            .required(true)
            .multiple(false)
    ))]
    Archive {
        card_id: Option<String>,
        #[arg(long = "all-terminal")]
        all_terminal: bool,
    },
    /// 清除：一张卡或全部已归档卡，二选一。
    #[command(group(
        clap::ArgGroup::new("purge_target")
            .args(["card_id", "all_archived"])
            .required(true)
            .multiple(false)
    ))]
    Purge {
        card_id: Option<String>,
        #[arg(long = "all-archived")]
        all_archived: bool,
    },
    /// 打印队列与待消费的投递。
    List {
        #[arg(long)]
        all: bool,
    },
    /// 打开本项目看板。
    On,
    /// 关闭本项目看板。
    Off,
    /// 打印该状态目录对应的项目根（skill 用）。
    Workdir,
    /// 打印 supervisor 清单（宿主 `plugin/install` 用，不依赖任何参数）。
    Manifest,
}

/// 预处理原始 token，再交给 `clap`：空参/帮助与 `kanban:` 前缀在这里收口。
///
/// 两件事必须发生在 clap 之前：
/// 1. 空参、`-h`/`--help`/`help` 打印的是看板自己的 `USAGE`（退出码 2），
///    不能让 clap 抢走并换成它自己的帮助。
/// 2. 清单里的动词带 `kanban:` 前缀（schema 要求命名空间、且不允许连字符），
///    而 skill 与既有调用用裸名——只剥离**动词位**上的一次前缀，别的位置出现
///    `kanban:` 仍是普通参数。
fn normalize_args(raw: Vec<String>) -> Result<Vec<String>, String> {
    if raw.is_empty() || matches!(raw[0].as_str(), "-h" | "--help" | "help") {
        return Err(USAGE.to_string());
    }
    let mut normalized = raw;
    // 动词位 = 首个既不是 `--state-dir` 也不是它的值的 token。
    let mut index = 0;
    while index < normalized.len() {
        let token = normalized[index].as_str();
        if token == "--state-dir" {
            index += 2;
        } else if token.starts_with("--state-dir=") {
            index += 1;
        } else {
            break;
        }
    }
    if let Some(token) = normalized.get_mut(index)
        && let Some(stripped) = token.strip_prefix(VERB_NAMESPACE)
    {
        *token = stripped.to_string();
    }
    let mut args = Vec::with_capacity(normalized.len() + 1);
    args.push("yi-agent kanban".to_string());
    args.extend(normalized);
    Ok(args)
}

/// Parsed from an explicit iterator so tests can drive it without a process.
///
/// The verb is mandatory: `run` used to be the implicit default, which left no
/// room for the queue-management verbs next to it. Parsing itself lives in the
/// `clap` tree above; this function only maps the parsed verb onto [`Subcommand`]
/// and applies the cross-flag rules clap cannot express.
fn parse_subcommand<I>(tokens: I) -> Result<Subcommand, String>
where
    I: IntoIterator<Item = String>,
{
    let cli = match KanbanCli::try_parse_from(normalize_args(tokens.into_iter().collect())?) {
        Ok(cli) => cli,
        Err(error) => {
            return Err(match error.kind() {
                // 帮助文本不算解析失败，但对外契约仍是「打印看板 USAGE、退出 2」。
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    USAGE.to_string()
                }
                _ => error.to_string(),
            });
        }
    };
    let explicit_state_dir = cli.state_dir;
    // 显式 `--state-dir` 永远最高优先；只有非 `run`/`manifest` 的动词才回退默认值。
    let state_dir = || match explicit_state_dir.clone() {
        Some(dir) => Ok(dir),
        None => default_state_dir(),
    };
    match cli.verb {
        KanbanVerb::Run {
            runtime_dir,
            state_dir,
            project_root,
            interval_secs,
            interval_ms,
            probe_timeout_ms,
        } => Ok(Subcommand::Run(Args {
            runtime_dir,
            state_dir,
            project_root: match project_root {
                Some(root) => root,
                None => std::env::current_dir()
                    .map_err(|error| format!("could not read the current directory: {error}"))?,
            },
            // clap 的 `conflicts_with` 已挡掉两者同时给出，所以这里的 `or_else`
            // 只是在两个互斥来源之间取值：`--interval-ms` 是测试专用，缺省仍然
            // 只有 `--interval-secs` 或「未指定，读配置」两条路。
            interval: interval_secs
                .map(Duration::from_secs)
                .or_else(|| interval_ms.map(Duration::from_millis)),
            probe_timeout: probe_timeout_ms.map(Duration::from_millis),
        })),
        KanbanVerb::Add {
            spec,
            plan,
            depends_on,
        } => Ok(Subcommand::Add {
            state_dir: state_dir()?,
            spec,
            plan,
            depends_on,
        }),
        KanbanVerb::AddPrequeued { title } => Ok(Subcommand::AddPrequeued {
            state_dir: state_dir()?,
            title,
        }),
        KanbanVerb::Promote {
            card_id,
            spec,
            plan,
            title,
            depends_on,
        } => Ok(Subcommand::Promote {
            state_dir: state_dir()?,
            card_id,
            spec,
            plan,
            title,
            depends_on,
        }),
        KanbanVerb::AddMerge { source, base } => Ok(Subcommand::AddMerge {
            state_dir: state_dir()?,
            source,
            base,
        }),
        KanbanVerb::MergeRequest { card_id } => Ok(Subcommand::MergeRequest {
            state_dir: state_dir()?,
            card_id,
        }),
        KanbanVerb::MergeFinish {
            card_id,
            recover,
            attempt,
            ack_stopped,
            state,
        } => {
            // 恢复语义只在 `--recover` 下成立；别的组合是调用方搞错了意图，
            // 解析期就拒绝，绝不替它挑一个赢家。
            if !recover && (attempt.is_some() || ack_stopped || state.is_some()) {
                return Err(
                    "--attempt, --ack-stopped, and --state are only meaningful with --recover"
                        .to_string(),
                );
            }
            let recover = if recover {
                let action_id = attempt.ok_or_else(|| {
                    "merge-finish --recover requires --attempt <action-id>".to_string()
                })?;
                Some(RecoverArgs {
                    action_id,
                    // 缺省为 false，由离线恢复函数再拒一次（双保险）。
                    ack_stopped,
                    target_state: state,
                })
            } else {
                None
            };
            Ok(Subcommand::MergeFinish {
                state_dir: state_dir()?,
                card_id,
                recover,
            })
        }
        KanbanVerb::MergeCancel { card_id } => Ok(Subcommand::MergeCancel {
            state_dir: state_dir()?,
            card_id,
        }),
        KanbanVerb::MergePrioritize { card_id } => Ok(Subcommand::MergePrioritize {
            state_dir: state_dir()?,
            card_id,
        }),
        KanbanVerb::Done { card_id } => Ok(Subcommand::Done {
            state_dir: state_dir()?,
            card_id,
        }),
        KanbanVerb::State {
            card_id,
            state,
            self_card,
            detail,
        } => {
            // `--self` 只带状态名；否则要「卡号 + 状态名」。
            let (card_id, state) = if self_card {
                match (card_id, state) {
                    (Some(state), None) => (None, state),
                    _ => {
                        return Err(format!(
                            "state --self takes exactly one state name\n{USAGE}"
                        ));
                    }
                }
            } else {
                match (card_id, state) {
                    (Some(card_id), Some(state)) => (Some(card_id), state),
                    _ => {
                        return Err(format!(
                            "state needs a card id and a state (or --self)\n{USAGE}"
                        ));
                    }
                }
            };
            Ok(Subcommand::State {
                state_dir: state_dir()?,
                card_id,
                state,
                detail,
            })
        }
        KanbanVerb::Deps {
            card_id,
            add,
            remove,
            set,
            clear,
        } => {
            // clap 的 ArgGroup 只保证「四个操作里最多一个被用到」；没用到任何
            // 一个就是只读查看，重复 `--add` 由 Append 合并成一张值表。
            let op = if !add.is_empty() {
                DepsOp::Add(add)
            } else if !remove.is_empty() {
                DepsOp::Remove(remove)
            } else if !set.is_empty() {
                DepsOp::Set(set)
            } else if clear {
                DepsOp::Clear
            } else {
                DepsOp::Show
            };
            Ok(Subcommand::Deps {
                state_dir: state_dir()?,
                card_id,
                op,
            })
        }
        KanbanVerb::Archive {
            card_id,
            all_terminal,
        } => Ok(Subcommand::Archive {
            state_dir: state_dir()?,
            card_id,
            all_terminal,
        }),
        KanbanVerb::Purge {
            card_id,
            all_archived,
        } => Ok(Subcommand::Purge {
            state_dir: state_dir()?,
            card_id,
            all_archived,
        }),
        KanbanVerb::List { all } => Ok(Subcommand::List {
            state_dir: state_dir()?,
            all,
        }),
        KanbanVerb::On => Ok(Subcommand::Switch {
            state_dir: state_dir()?,
            value: SwitchValue::Enabled,
        }),
        KanbanVerb::Off => Ok(Subcommand::Switch {
            state_dir: state_dir()?,
            value: SwitchValue::Disabled,
        }),
        KanbanVerb::Workdir => Ok(Subcommand::Workdir {
            state_dir: state_dir()?,
        }),
        KanbanVerb::Manifest => {
            // 清单里除 `command` 外都不依赖运行环境；接受 `--state-dir` 会暗示
            // 它依赖，所以明确拒绝。
            if explicit_state_dir.is_some() {
                return Err("manifest takes no arguments".to_string());
            }
            Ok(Subcommand::Manifest)
        }
    }
}

/// Reads the preference layers and resolves the switch.
///
/// 解析顺序：项目层 → 全局偏好层。看板已转正为默认功能，不再有宿主
/// `flags.json` 这一层；两层都没写时**默认开启**，某个项目仍可以用
/// `preferences.json` 单独关掉自己（`yi-agent kanban off`）。
///
/// Missing or broken files fall back to the next layer; 全部缺失 → enabled
/// （默认功能）。
///
/// The project layer sits beside the state directory, not inside it:
/// `<state_dir>/../preferences.json`, i.e. `<workdir>/.yi-agent/preferences.json`.
fn board_switch(state_dir: &std::path::Path) -> BoardSwitch {
    let global = global_preferences_path().as_deref().and_then(read_layer);
    let project = read_layer(&project_preferences_path(state_dir));
    resolve(global, project)
}

/// 本插件在 supervisor 清单里的名字。也是 `plugin/query` 用它拨 socket 的名字。
const MANIFEST_NAME: &str = "superpowers-kanban";

/// 自述的 supervisor 清单（spec §4.4 方案 A 的插件侧）。
///
/// 宿主不再知道「看板」是什么，也不该知道本插件的清单长什么样：它跑
/// `yi-agent kanban manifest`，把 stdout 原样写进
/// `<项目>/.yi-agent/supervisors/<name>.json`。因此**这份自述是清单的真相源**，
/// 随包分发的 `supervisors/superpowers-kanban.json` 退化为参考文档
/// （测试会比对两者，漂移即红）。
///
/// `command` 必须是**当前可执行文件**的绝对路径，不能是裸名：supervisor 用 daemon
/// 的 `PATH` 拉起子进程，而用户把插件装到了哪（`~/.cargo/bin`、`/opt/homebrew/bin`、
/// 或某个 `cargo build` 的 `target/`）与那个 `PATH` 不保证一致。宿主安装插件时
/// 就是执行这个子命令把绝对路径写进清单的，别再退化成裸名。
///
/// 其余字段的取值见 [`manifest_json`]；`args` 里的 `{runtime_dir}` / `{state_dir}` /
/// `{workdir}` 是 supervisor 展开的占位符，必须原样输出。
fn manifest_json(command: &std::path::Path) -> serde_json::Value {
    serde_json::json!({
        "name": MANIFEST_NAME,
        "command": command.to_string_lossy(),
        "args": [
            "kanban",
            "run",
            "--runtime-dir",
            "{runtime_dir}",
            "--state-dir",
            "{state_dir}",
            "--project-root",
            "{workdir}"
        ],
        "switch_key": "superpowers_kanban",
        // 看板已转正：无论构建类型与 `flags.json` 如何，监督器都该把它拉起来。
        // 这条与 `switch_key` 并存：`always_on` 决定进程起不起，`switch_key`
        // 对应的偏好仍决定派不派活（用户可以 `yi-agent kanban off` 只暂停推进）。
        "always_on": true,
        // 关掉 = 派活停下，不是进程停止。
        //
        // `always_on: true` 让监督器不管构建类型与 `flags.json` 都把这个 daemon
        // 拉起来；用户暂停走项目层 `preferences.json`（`yi-agent kanban off`），
        // 进程自己读它、sleep 后 continue，观测与 tick 照常，已在跑的会话不被
        // 取消。因此这里的 `stop_when_disabled` 对看板实际不可达（`always_on`
        // 的清单压根不走那一支），留 `true` 只是让字段对未来的非 `always_on`
        // 清单保持默认语义。
        //
        // 这不是单向门：偏好写在 `preferences.json`，`yi-agent kanban on|off` 与
        // 插件都能改，不需要 daemon 在场。
        "stop_when_disabled": true,
        // 宿主只通过这个通用字段发现「该问哪个插件下一步动作」。
        "session_driver": true,
        "restart_backoff_ms": 1000,
        "restart_backoff_max_ms": 30000,
        "query_socket": "{state_dir}/superpowers-kanban.sock"
    })
}

/// `manifest`：把自述清单打印到 stdout。
///
/// stdout 是这条命令的结果通道（与 `list`/`workdir` 一致）——宿主直接消费它，
/// 所以这里**不能**夹带任何别的东西；诊断信息走 stderr。
fn command_manifest() -> Result<String, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("could not locate this executable: {error}"))?;
    serde_json::to_string_pretty(&manifest_json(&exe))
        .map_err(|error| format!("could not serialize the manifest: {error}"))
}

/// `add`：先校验成对（存在且互不相同），再投递。校验在这一步做，是为了让调用方
/// 立刻拿到错误，而不是等 runner tick 之后卡片出现在 `inbox/rejected/` 里。
fn command_add(
    state_dir: &std::path::Path,
    spec: &str,
    plan: &str,
    depends_on: &[String],
) -> Result<String, String> {
    validate_promotion(std::path::Path::new(spec), std::path::Path::new(plan))
        .map_err(|error| error.to_string())?;
    let id = card_id_for(spec, plan);
    let depends_on = validate_delivery_deps(state_dir, &id, depends_on)?;
    yi_agent_kanban_core::inbox::deliver_card_with_deps(state_dir, &id, spec, plan, &depends_on)
        .map_err(|error| format!("could not deliver the card: {error}"))?;
    let suffix = if depends_on.is_empty() {
        String::new()
    } else {
        format!("\ndepends on: {}", depends_on.join(", "))
    };
    Ok(format!(
        "delivered {id} to {}\n{spec}\n{plan}{suffix}",
        yi_agent_kanban_core::inbox::inbox_dir(state_dir).display()
    ))
}

/// `add-prequeued`：只给标题，投递一张预排队卡，id 在这里定死。
///
/// 会话内的 agent 经 bash 调用本命令时，宿主已在装配期把当前 thread id 注入
/// 环境变量 `YI_AGENT_THREAD_ID`（模型看不到自己的 thread id，只能由装配期注入）。
/// 读不到（会话外手动调用、TUI 本地会话）就留空——关联是尽力而为，不阻断投递。
fn command_prequeued(state_dir: &std::path::Path, title: &str) -> Result<String, String> {
    if title.trim().is_empty() {
        return Err("add-prequeued needs a non-empty title".to_string());
    }
    let origin_thread_id = std::env::var("YI_AGENT_THREAD_ID")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let board = crate::persist::load_board(&state_dir.join("board.json"));
    let id = yi_agent_kanban_core::inbox::next_free_prequeued_id(
        &board,
        state_dir,
        title,
        chrono::Local::now(),
    )
    .0;
    yi_agent_kanban_core::inbox::deliver_prequeued_card(
        state_dir,
        &id,
        title,
        origin_thread_id.as_deref(),
    )
    .map_err(|error| format!("could not deliver the card: {error}"))?;
    Ok(format!(
        "delivered {id} to {}\n{title}",
        yi_agent_kanban_core::inbox::inbox_dir(state_dir).display()
    ))
}

/// `promote`：校验成对 + 卡确为 pre-queued（早报错），再投递提升。
fn command_promote(
    state_dir: &std::path::Path,
    card_id: &str,
    spec: &str,
    plan: &str,
    title: Option<&str>,
    depends_on: &[String],
) -> Result<String, String> {
    validate_promotion(std::path::Path::new(spec), std::path::Path::new(plan))
        .map_err(|error| error.to_string())?;
    let board = crate::persist::load_board(&state_dir.join("board.json"));
    let id = yi_agent_kanban_core::card::CardId::new(card_id);
    match board.get(&id) {
        None => return Err(format!("unknown card: {card_id}")),
        Some(card) if card.state != yi_agent_kanban_core::card::CardState::PreQueued => {
            return Err(format!(
                "card {card_id} is not pre-queued (state: {:?})",
                card.state
            ));
        }
        Some(_) => {}
    }
    let depends_on = validate_delivery_deps(state_dir, card_id, depends_on)?;
    yi_agent_kanban_core::inbox::deliver_promote_card_with_deps(
        state_dir,
        card_id,
        spec,
        plan,
        title,
        &depends_on,
    )
    .map_err(|error| format!("could not deliver the promote: {error}"))?;
    let suffix = if depends_on.is_empty() {
        String::new()
    } else {
        format!("\ndepends on: {}", depends_on.join(", "))
    };
    Ok(format!(
        "delivered promote for {card_id} to {}\n{spec}\n{plan}{suffix}",
        yi_agent_kanban_core::inbox::inbox_dir(state_dir).display()
    ))
}

/// `add-merge`：先校验 refs 与 source 分支存在，再投递一张合并卡。
fn command_add_merge(
    state_dir: &std::path::Path,
    source: &str,
    base: Option<&str>,
    project_root: &std::path::Path,
) -> Result<String, String> {
    let base = match base {
        Some(base) => base.to_string(),
        None => crate::merge::default_branch(project_root),
    };
    yi_agent_kanban_core::promotion::validate_merge_refs(source, &base)
        .map_err(|error| error.to_string())?;
    if !crate::merge::source_branch_exists(project_root, source) {
        return Err(format!("source branch does not exist: {source}"));
    }
    // 与已有卡撞名时用 next_free_merge_id 派生唯一 id。
    let board = crate::persist::load_board(&state_dir.join("board.json"));
    let id = board.next_free_merge_id(source, &base).0;
    yi_agent_kanban_core::inbox::deliver_merge_card(state_dir, &id, source, &base, None)
        .map_err(|error| format!("could not deliver the card: {error}"))?;
    Ok(format!(
        "delivered {id} to {}\n{source} -> {base}",
        yi_agent_kanban_core::inbox::inbox_dir(state_dir).display()
    ))
}

/// 卡片状态的规范文本：与 `board.json`、IPC 和桌面端一致的下划线风格。
///
/// 不能用 `format!("{state:?}").to_lowercase()`——多词变体会拼成
/// `awaitingmerge`，而所有其它入口都用 `awaiting_merge`。穷尽匹配让新增变体
/// 变成编译错误，而不是悄悄印出一个错词。
fn card_state_label(state: yi_agent_kanban_core::card::CardState) -> &'static str {
    use yi_agent_kanban_core::card::CardState;
    match state {
        CardState::PreQueued => "pre_queued",
        CardState::Queued => "queued",
        CardState::Running => "running",
        CardState::NeedsYou => "needs_you",
        CardState::AwaitingMerge => "awaiting_merge",
        CardState::MergeQueued => "merge_queued",
        CardState::Failed => "failed",
        CardState::Done => "done",
        CardState::Cancelled => "cancelled",
    }
}

/// `list`：先落盘的队列，再列出尚未被 runner 消费的投递。
/// 刚 `add` 完立刻 `list` 必须能看见东西，否则调用方会以为入队失败。
/// 一张 `Queued` 卡的阻塞摘要；就绪时为空串（不给普通排队加噪音）。
///
/// 全部是 `waiting` 说成 `[waiting: ...]`（正常等待，会自己好）；只要有异常项
/// 就说 `[blocked: ...]`（需要人处理，不会自己好）。两种措辞是给人分的岔路，
/// 不是同一件事的两种写法。
fn blocked_summary(
    board: &yi_agent_kanban_core::board::Board,
    id: &yi_agent_kanban_core::card::CardId,
) -> String {
    let Some(card) = board.get(id) else {
        return String::new();
    };
    let blocked = board.blocked_by(card);
    if blocked.is_empty() {
        return String::new();
    }
    let abnormal = blocked.iter().any(|entry| entry.reason.needs_attention());
    let label = if abnormal { "blocked" } else { "waiting" };
    let detail: Vec<String> = blocked
        .iter()
        .map(|entry| {
            let state = match entry.state {
                Some(state) => card_state_label(state).to_string(),
                None => "gone".to_string(),
            };
            let reason = match entry.reason {
                yi_agent_kanban_core::board::DependencyStatus::Waiting => state.clone(),
                other => format!("{:?}", other).to_lowercase(),
            };
            format!("{} ({reason})", entry.id.0)
        })
        .collect();
    format!(" [{label}: {}]", detail.join(", "))
}

fn command_list(state_dir: &std::path::Path, all: bool) -> Result<String, String> {
    let board = crate::persist::load_board(&state_dir.join("board.json"));
    let mut lines = Vec::new();
    // 默认只列未归档卡；`--all` 连归档卡一起列（行尾标 `[archived]`）。
    let visible: Vec<_> = if all {
        board.cards().iter().collect()
    } else {
        board.visible().collect()
    };
    let queued: Vec<_> = visible
        .iter()
        .filter(|card| card.state == yi_agent_kanban_core::card::CardState::Queued)
        .map(|card| card.id.clone())
        .collect();
    if visible.is_empty() {
        lines.push("no cards on the board".to_string());
    }
    for (position, id) in queued.iter().enumerate() {
        // 被前置挡住的队列卡要当场说清「在等谁、为什么」，否则用户只看到
        // 一张排在队首却一直不动、也不报错的卡。
        let blocked = blocked_summary(&board, id);
        lines.push(format!("{}. {} queued{blocked}", position + 1, id.0));
    }
    // 非 queued 的卡片（running / done / failed）也列出来，按 id 排序保证稳定。
    let mut others: Vec<_> = visible
        .iter()
        .filter(|card| card.state != yi_agent_kanban_core::card::CardState::Queued)
        .copied()
        .collect();
    others.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    // `stale` 只从观测旁路派生：卡写着 running 但会话已经没了。它是**展示**，
    // 不是状态——`state` 仍然是模型说了算（spec §3.3）。
    let observations = crate::observation::load(state_dir);
    // 谁在合并也只从 holder 派生：合并是一次会话回合，卡在那期间仍是 running，
    // 光看状态分不出「在写代码」和「在合并」。
    let holder = crate::merge_lock::read_holder(state_dir);
    for card in others {
        let where_ = card
            .workdir
            .as_ref()
            .map(|path| format!(" @ {}", path.display()))
            .unwrap_or_default();
        let archived = if card.archived { " [archived]" } else { "" };
        // 加载态一律走 `for_card` 的**同一个**投影，CLI 不自己再读一遍 `alive`：
        // 两处各自解释，迟早会出现「桌面说没加载、命令行说已加载」。
        //
        // 措辞刻意区分三件事：`not_loaded` 是**当前宿主**明确没加载（历史可能还在）
        // 并带上观测时刻；`unknown` 是根本没有有效证据（旧格式、查询失败、这一拍
        // 没问）；`loaded` 不加角标。只有**明确**没加载才落回旧的 `[stale]` 角标，
        // 因为那是既有调用方（脚本、人眼）认得的那一个。
        let observation = crate::observation::for_card(card, &observations);
        let stale = match observation {
            crate::observation::SessionObservation::NotLoaded => match card
                .thread_id
                .as_deref()
                .and_then(|thread| observations.threads.get(thread))
                .and_then(crate::observation::Observation::presentation_at)
            {
                Some(at) => format!(
                    " [stale] 当前宿主未加载（截至 {}；历史可能仍存在）",
                    at.to_rfc3339()
                ),
                None => " [stale] 当前宿主未加载（历史可能仍存在）".to_string(),
            },
            // 只有 running 且带执行 ID 的卡才谈得上有「加载问题」；其余卡片
            // `for_card` 已经回 unknown，这里不给它们加噪音角标。
            crate::observation::SessionObservation::Unknown
                if card.state == yi_agent_kanban_core::card::CardState::Running
                    && crate::observation::execution_thread_id(card).is_some() =>
            {
                " [observation unknown] 当前宿主未观测到（历史可能仍存在）".to_string()
            }
            _ => String::new(),
        };
        let merging = if holder
            .as_ref()
            .is_some_and(|holder| holder.card_id == card.id.0)
        {
            " [merging]"
        } else {
            ""
        };
        lines.push(format!(
            "{} {:?}{}{}{}{}",
            card.id.0, card.state, where_, archived, stale, merging
        ));
    }
    // 未结算的合并安全记录。它是**顶层**证据（卡归档/清掉也还在），而且离线恢复
    // 必须带精确的 action id——不在这里打出来，用户就只能去翻 JSON 文件。
    match crate::merge_attempt::read(state_dir) {
        Ok(Some(record)) => lines.push(format!(
            "merge attempt {} phase {} for {} (thread {}){}",
            record.action_id,
            match record.phase {
                crate::merge_attempt::MergePhase::Pending => "pending",
                crate::merge_attempt::MergePhase::Accepted => "accepted",
                crate::merge_attempt::MergePhase::Uncertain => "uncertain",
            },
            record.card_id,
            record.thread_id.as_deref().unwrap_or("<none>"),
            record.expected_workdir.display(),
        )),
        Ok(None) => {}
        // 坏记录不能当没有：它正是"不确定"的来源，必须让用户看见。
        Err(error) => lines.push(format!("merge attempt UNREADABLE: {error}")),
    }

    // 待消费投递。
    let inbox = yi_agent_kanban_core::inbox::inbox_dir(state_dir);
    if let Ok(entries) = std::fs::read_dir(&inbox) {
        let mut pending: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        pending.sort();
        for path in pending {
            let id = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_default();
            lines.push(format!("{id} pending (waiting for the next tick)"));
        }
    }
    Ok(lines.join("\n"))
}

/// `deps`：查看或整表改写一张卡的前置依赖。
///
/// 写路径与 `state` 同构：daemon 在听就走 IPC `card.deps`（它持有权威看板，
/// 且在文件锁内二次确认状态）；没人听才在 `persist::with_board` 的文件锁里
/// 自己校验并写盘。两条路径都用 `Board::set_depends_on` 做判决，因此规则只有一份。
fn command_deps(state_dir: &std::path::Path, card_id: &str, op: DepsOp) -> Result<String, String> {
    if !op.is_write() {
        return render_dependencies(state_dir, card_id);
    }
    let card = yi_agent_kanban_core::card::CardId::new(card_id);
    if op == DepsOp::Clear {
        return write_dependencies(state_dir, card_id, Vec::new());
    }
    // 增删改都要先拿到「现在这张卡上是什么」：整表写入是唯一收敛的语义。
    let board = crate::persist::load_board(&state_dir.join("board.json"));
    let current = board
        .get(&card)
        .ok_or_else(|| format!("unknown card: {card_id}"))?
        .depends_on
        .iter()
        .map(|dep| dep.0.clone())
        .collect::<Vec<_>>();
    let target = match op {
        DepsOp::Add(added) => {
            let mut target = current;
            for dep in added {
                if !target.contains(&dep) {
                    target.push(dep);
                }
            }
            target
        }
        DepsOp::Remove(removed) => current
            .into_iter()
            .filter(|dep| !removed.contains(dep))
            .collect(),
        DepsOp::Set(replaced) => replaced,
        DepsOp::Clear | DepsOp::Show => unreachable!("handled above"),
    };
    write_dependencies(state_dir, card_id, target)
}

/// 整表写入：在线优先，离线退回文件锁。成功时打印持久化后的列表。
fn write_dependencies(
    state_dir: &std::path::Path,
    card_id: &str,
    depends_on: Vec<String>,
) -> Result<String, String> {
    let params = serde_json::json!({ "id": card_id, "depends_on": depends_on });
    let saved = match query_live_daemon(state_dir, "card.deps", &params) {
        Some(Ok(value)) => value
            .get("depends_on")
            .and_then(serde_json::Value::as_array)
            .map(|deps| {
                deps.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        // 连上了却失败：结论明确（没写），原样上报，绝不能改走离线再写一次。
        Some(Err(error)) => return Err(error),
        None => {
            let id = yi_agent_kanban_core::card::CardId::new(card_id);
            let requested: Vec<yi_agent_kanban_core::card::CardId> = depends_on
                .iter()
                .cloned()
                .map(yi_agent_kanban_core::card::CardId::new)
                .collect();
            crate::persist::with_board(state_dir, |board| {
                board
                    .set_depends_on(&id, requested)
                    .map(|saved| saved.into_iter().map(|dep| dep.0).collect::<Vec<_>>())
                    .map_err(|error| error.to_string())
            })?
        }
    };
    if saved.is_empty() {
        return Ok(format!("{card_id} has no dependencies"));
    }
    Ok(format!("{card_id} depends on {}", saved.join(", ")))
}

/// 只读渲染：每个前置的当前状态与是否满足，以及正在等本卡的下游。
///
/// 已归档/已删除的前置**不丢行**：它的 id 正是用户要拿去处理的线索。
fn render_dependencies(state_dir: &std::path::Path, card_id: &str) -> Result<String, String> {
    let board = crate::persist::load_board(&state_dir.join("board.json"));
    let id = yi_agent_kanban_core::card::CardId::new(card_id);
    let card = board
        .get(&id)
        .ok_or_else(|| format!("unknown card: {card_id}"))?;
    let mut lines = vec![format!(
        "{card_id} depends on {} card(s):",
        card.depends_on.len()
    )];
    for item in board.dependency_items(card) {
        let state = match item.state {
            Some(state) => card_state_label(state).to_string(),
            None => "gone".to_string(),
        };
        let archived = if item.archived { ", archived" } else { "" };
        lines.push(format!(
            "  {} ({state}{archived}) - {}",
            item.id.0,
            if item.status.is_satisfied() {
                "satisfied"
            } else {
                "not satisfied"
            }
        ));
    }
    let dependents = board.dependents(&id);
    if dependents.is_empty() {
        lines.push("no cards are waiting on this one".to_string());
    } else {
        lines.push(format!("blocking {} card(s):", dependents.len()));
        for entry in dependents {
            lines.push(format!(
                "  {} ({})",
                entry.id.0,
                card_state_label(entry.state)
            ));
        }
    }
    Ok(lines.join("\n"))
}

/// 子代理 shell 的身份标记，由 `yi-agent-subagent` 装配 worker 工具时注入。
///
/// 子代理会默认继承父会话（看板主会话）的历史，从而看到「结束前必须把卡片设为
/// `awaiting_merge`」和带 `--state-dir` 的兜底命令。只要这个变量非空，
/// `kanban state` 就必须硬拒绝——子代理只负责自己的子任务，无权改整张卡的状态。
const SUBAGENT_ENV: &str = "YI_AGENT_SUBAGENT";

/// `state`：模型声明一张卡的状态。
///
/// `--self` 时卡号取自 `SUPERPOWERS_KANBAN_CARD`（宿主在驱动会话的 shell 里注入）。
fn command_state(
    state_dir: &std::path::Path,
    card_id: Option<&str>,
    state: &str,
    detail: Option<&str>,
) -> Result<String, String> {
    if std::env::var(SUBAGENT_ENV).is_ok_and(|value| !value.trim().is_empty()) {
        return Err(
            "refused: subagents cannot change kanban card state (only the main session owns card state; report your subtask result to your parent instead)"
                .to_string(),
        );
    }
    let card_id = match card_id {
        Some(id) => id.to_string(),
        None => std::env::var("SUPERPOWERS_KANBAN_CARD").map_err(|_| {
            "state --self needs SUPERPOWERS_KANBAN_CARD: this shell is not a kanban card session"
                .to_string()
        })?,
    };
    crate::dispatch::dispatch(
        state_dir,
        "card.state",
        &serde_json::json!({ "card_id": card_id, "state": state, "detail": detail }),
    )
    .map_err(|error| error.to_string())?;
    Ok(format!("{card_id} -> {state}"))
}

/// `merge-request`：申请一次合并名额，把结果如实打印。
///
/// `granted` 打印执行合并的 base worktree 与 source→base；调用方（会话里的 agent）
/// 据此前去执行 `git merge --no-ff`，完成后必须回 `merge-finish`。
fn command_merge_request(state_dir: &std::path::Path, card_id: &str) -> Result<String, String> {
    let value = crate::dispatch::dispatch(
        state_dir,
        "merge_request",
        &serde_json::json!({ "card_id": card_id }),
    )
    .map_err(|error| error.to_string())?;
    match value.get("status").and_then(serde_json::Value::as_str) {
        Some("granted") => {
            let workdir = value
                .get("workdir")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let source = value
                .get("source")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let base = value
                .get("base")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            Ok(format!(
                "granted\nworkdir: {workdir}\nmerge {source} into {base} in that worktree, then run `yi-agent kanban merge-finish {card_id}`"
            ))
        }
        Some("busy") => {
            let holder = value
                .get("card_id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .map(|id| format!("card {id} is merging"))
                .unwrap_or_else(|| "another merge is running in this project".to_string());
            Ok(format!("busy: {holder}\nwait for it to finish"))
        }
        // 入队成功（含重复调用的幂等返回）：队列由 daemon 每拍推进，所以这里
        // 只报排位，不报「合并已开始」。`position` 是前面还有几张，0 = 队首。
        Some("queued") => {
            let position = value
                .get("position")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            if position == 0 {
                Ok(format!(
                    "queued: {card_id} is at the head of the merge queue; \
                     the daemon starts it on the next tick"
                ))
            } else {
                Ok(format!(
                    "queued: {card_id} has {position} merge(s) ahead of it; \
                     the daemon starts it when it reaches the head"
                ))
            }
        }
        Some("denied") => Err(format!(
            "denied: {}",
            value
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("card cannot be merged")
        )),
        other => Err(format!("unexpected merge_request result: {other:?}")),
    }
}

/// `merge-finish`：释放合并名额。
///
/// 它**不**判断合并成没成——那要你自己看 git（例如
/// `git merge-base --is-ancestor <source> <base>`），然后
/// `yi-agent kanban state <card> done`。
/// 向运行中的 daemon 发一条 `plugin.query`，读回一行应答。
///
/// 回 `None` 表示**确定没有 daemon 在听**（socket 不存在或拒绝连接）；这正是
/// 退回离线路径的唯一凭据。其它错误（连上了却不说话、回帧坏了）一律回
/// `Some(Err)`，因为那时「有没有执行」不可知，静默改走离线路径会把一次已经
/// 发生的恢复重做一遍。
fn query_live_daemon(
    state_dir: &std::path::Path,
    method: &str,
    params: &serde_json::Value,
) -> Option<Result<serde_json::Value, String>> {
    let socket = match yi_agent_kanban_ipc::server::socket_path(state_dir) {
        Ok(socket) => socket,
        // 解析不出地址只可能是配置错误，不是「daemon 恰好不在」。
        Err(error) => return Some(Err(format!("could not resolve the query socket: {error}"))),
    };
    match yi_agent_kanban_ipc::query_client::query(
        &socket,
        method,
        params,
        std::time::Duration::from_secs(10),
    ) {
        Ok(value) => Some(Ok(value)),
        Err(error) if error.is_not_listening() => None,
        Err(error) => Some(Err(error.to_string())),
    }
}

/// `merge-finish --recover`：先问运行中的 daemon，连不上才退回离线路径。
///
/// 之所以在线优先：桌面端的监督器会在几百毫秒内把停掉的 daemon 拉起来，
/// 「先停进程再恢复」在那种环境下几乎必然撞上「插件还在运行」。在线路径由
/// daemon 自己在 `plugin.lock` 下完成，既不必停进程，也不会与重启抢跑。
fn command_merge_recover(
    state_dir: &std::path::Path,
    card_id: &str,
    args: &RecoverArgs,
) -> Result<String, String> {
    let mut params = serde_json::json!({
        "card_id": card_id,
        "action_id": args.action_id,
    });
    if let Some(target) = &args.target_state {
        params["target_state"] = serde_json::Value::String(target.clone());
    }
    match query_live_daemon(state_dir, "merge_recover", &params) {
        Some(Ok(value)) => Ok(format_recover_outcome(card_id, &value)),
        // 连上了但出错：结论未知，不能改走离线重做一遍。
        Some(Err(error)) => Err(error),
        None => {
            // 没有 daemon 在听：离线路径会自己校验 ack_stopped 与各种阻塞条件。
            if let Some(target) = &args.target_state {
                // 离线恢复不做状态迁移：卡片仍 `Running` 时先在离线路径上把结论
                // 记下来，再交回给人确认，比在 `plugin.lock` 之外悄悄改状态安全。
                return Err(format!(
                    "no running plugin answered; `--state {target}` needs the online recovery \
                     path. Start the plugin, or first decide the outcome with \
                     `yi-agent kanban state {card_id} {target}` and then recover offline"
                ));
            }
            crate::merge_attempt::recover_offline(
                state_dir,
                card_id,
                &args.action_id,
                args.ack_stopped,
            )
        }
    }
}

/// 把 `merge_recover` 的 JSON 结果说成一句话。
fn format_recover_outcome(card_id: &str, value: &serde_json::Value) -> String {
    let action_id = value
        .get("action_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match value.get("card_state").and_then(serde_json::Value::as_str) {
        Some(state) => format!(
            "recovered\nremoved the merge attempt record for {card_id} ({action_id}); \
             the card is now {state}"
        ),
        None => format!(
            "recovered\nremoved the merge attempt record for {card_id} ({action_id}); \
             the card is no longer on the board"
        ),
    }
}

fn command_merge_finish(state_dir: &std::path::Path, card_id: &str) -> Result<String, String> {
    let value = crate::dispatch::dispatch(
        state_dir,
        "merge_finish",
        &serde_json::json!({ "card_id": card_id }),
    )
    .map_err(|error| error.to_string())?;
    match value.get("status").and_then(serde_json::Value::as_str) {
        Some("released") => Ok(format!(
            "released\nmerge gate is free again. If the merge actually landed, run \
             `yi-agent kanban state {card_id} done`"
        )),
        Some("cleared") => Ok("cleared\nthe gate was not held by this process".to_string()),
        Some("waiting") => Ok(format!(
            "waiting\na merge attempt for {card_id} has not been settled yet; the daemon \
             releases the gate once the matching result has arrived and that session is next \
             observed idle. If it is stuck, confirm by hand that everything stopped and run: \
             yi-agent kanban merge-finish {card_id} --recover --attempt <action-id> \
             --ack-stopped --state-dir <absolute state dir>"
        )),
        other => Err(format!("unexpected merge_finish result: {other:?}")),
    }
}

/// `merge-cancel`：退出合并队列。
///
/// 只对 `merge_queued` 成立。已经排到队、开跑的那张不退——它已经是一轮在跑的
/// 会话，改回去会和那次合并打架。
fn command_merge_cancel(state_dir: &std::path::Path, card_id: &str) -> Result<String, String> {
    let value = crate::dispatch::dispatch(
        state_dir,
        "merge_cancel",
        &serde_json::json!({ "card_id": card_id }),
    )
    .map_err(|error| error.to_string())?;
    match value.get("status").and_then(serde_json::Value::as_str) {
        Some("cancelled") => Ok(format!(
            "cancelled\n{card_id} is back to awaiting_merge and out of the merge queue"
        )),
        other => Err(format!("unexpected merge_cancel result: {other:?}")),
    }
}

/// `merge-prioritize`：将合并队列里的一张卡置顶到队首（下一个合并）。
fn command_merge_prioritize(state_dir: &std::path::Path, card_id: &str) -> Result<String, String> {
    let value = crate::dispatch::dispatch(
        state_dir,
        "merge_prioritize",
        &serde_json::json!({ "card_id": card_id }),
    )
    .map_err(|error| error.to_string())?;
    match value.get("status").and_then(serde_json::Value::as_str) {
        Some("prioritized") => Ok(format!(
            "prioritized\n{card_id} is now #1 in the merge queue"
        )),
        other => Err(format!("unexpected merge_prioritize result: {other:?}")),
    }
}

/// `done`：把一张 `awaiting_merge` 的卡结算为 `done`。分支核对结果如实打印，
/// 但**不**据此阻断——合并权归人，这里只登记「已合并」这一事实。
fn command_done(
    state_dir: &std::path::Path,
    card_id: &str,
    project_root: &std::path::Path,
) -> Result<String, String> {
    use yi_agent_kanban_core::card::{CardId, CardState};
    let id = CardId::new(card_id);
    // 核对：推导分支并判是否已并入 base（分支可能已被删除——那时只能采信人工确认）。
    let source = format!("kanban/{}", crate::worktree::slugify(&id));
    let base = crate::merge::default_branch(project_root);
    let verdict = if !crate::merge::source_branch_exists(project_root, &source) {
        "branch-missing"
    } else if crate::merge::branch_merged_into(project_root, &source, &base) {
        "verified"
    } else {
        "not-merged"
    };
    // 状态变更在锁内落盘：daemon 在跑也不会覆盖（它下个 tick 读到的是新文件）。
    crate::persist::with_board(state_dir, |board| {
        match board.get(&id) {
            None => return Err(format!("unknown card: {card_id}")),
            Some(card) if card.state != CardState::AwaitingMerge => {
                return Err(format!(
                    "card {card_id} is {:?}, not awaiting_merge",
                    card.state
                ));
            }
            Some(_) => {}
        }
        board
            .transition(&id, CardState::Done)
            .map_err(|e| e.to_string())
    })?;
    Ok(format!(
        "card {card_id} -> done ({verdict}); auto-archives in 24h — \
         `yi-agent kanban archive {card_id}` to hide it now"
    ))
}

/// `archive`：按 id 或 `--all-terminal` 归档（隐藏但保留）。
fn command_archive(
    state_dir: &std::path::Path,
    card_id: Option<&str>,
    all_terminal: bool,
) -> Result<String, String> {
    use yi_agent_kanban_core::card::CardId;
    let archived = crate::persist::with_board(state_dir, |board| {
        if all_terminal {
            let due: Vec<CardId> = board
                .cards()
                .iter()
                .filter(|card| card.state.is_terminal() && !card.archived)
                .map(|card| card.id.clone())
                .collect();
            let count = due.len();
            for id in due {
                board.archive(&id).map_err(|e| e.to_string())?;
            }
            Ok(count)
        } else {
            let id = CardId::new(card_id.expect("parse guarantees an id or --all-terminal"));
            board.archive(&id).map_err(|e| e.to_string())?;
            Ok(1)
        }
    })?;
    Ok(format!("archived {archived} card(s)"))
}

/// `purge`：按 id 或 `--all-archived` 真删（仅限已归档，不可逆）。
fn command_purge(
    state_dir: &std::path::Path,
    card_id: Option<&str>,
    all_archived: bool,
) -> Result<String, String> {
    use yi_agent_kanban_core::card::CardId;
    let removed = crate::persist::with_board(state_dir, |board| {
        if all_archived {
            Ok(board.purge_archived())
        } else {
            let id = CardId::new(card_id.expect("parse guarantees an id or --all-archived"));
            board.purge(&id).map_err(|e| e.to_string())?;
            Ok(1)
        }
    })?;
    Ok(format!("purged {removed} card(s)"))
}

/// `on`/`off`：只写项目层。全局层留给人显式设置，避免 CLI 悄悄改全局偏好。
fn command_set_switch(state_dir: &std::path::Path, value: SwitchValue) -> Result<String, String> {
    let path = project_preferences_path(state_dir);
    write_layer(&path, value)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    let now = board_switch(state_dir);
    Ok(format!(
        "superpowers_kanban = {}\nwrote {}\nnow {}",
        matches!(value, SwitchValue::Enabled),
        path.display(),
        if now.is_enabled() {
            "enabled"
        } else {
            "disabled"
        }
    ))
}

/// 运行 `yi-agent kanban ...`（参数是 `kanban` 之后的那些），返回进程退出码。
///
/// `0` = 成功，`1` = 运行时错误，`2` = 用法错误——与原独立二进制完全一致，
/// 只是改由主程序统一 `exit`，本模块不再自己退出进程。
///
/// `run` 是常驻推进循环，它的退出码来自 [`run_daemon`]；其余动词都是
/// 「一次性查询/写入」，打印结果后用退出码表达成败。
pub fn run_from_args(args: Vec<String>) -> i32 {
    let subcommand = match parse_args_from(args) {
        Ok(subcommand) => subcommand,
        Err(message) => {
            eprintln!("yi-agent kanban: {message}");
            return 2;
        }
    };
    let outcome = match subcommand {
        Subcommand::Run(args) => return run_daemon(args),
        Subcommand::Add {
            state_dir,
            spec,
            plan,
            depends_on,
        } => command_add(&state_dir, &spec, &plan, &depends_on),
        Subcommand::AddPrequeued { state_dir, title } => command_prequeued(&state_dir, &title),
        Subcommand::Promote {
            state_dir,
            card_id,
            spec,
            plan,
            title,
            depends_on,
        } => command_promote(
            &state_dir,
            &card_id,
            &spec,
            &plan,
            title.as_deref(),
            &depends_on,
        ),
        Subcommand::Deps {
            state_dir,
            card_id,
            op,
        } => command_deps(&state_dir, &card_id, op),
        Subcommand::AddMerge {
            state_dir,
            source,
            base,
        } => {
            let project_root = yi_agent_kanban_core::layout::project_root(&state_dir);
            command_add_merge(&state_dir, &source, base.as_deref(), &project_root)
        }
        Subcommand::List { state_dir, all } => command_list(&state_dir, all),
        Subcommand::Workdir { state_dir } => Ok(project_root(&state_dir).display().to_string()),
        Subcommand::Switch { state_dir, value } => command_set_switch(&state_dir, value),
        Subcommand::Done { state_dir, card_id } => {
            let project_root = yi_agent_kanban_core::layout::project_root(&state_dir);
            command_done(&state_dir, &card_id, &project_root)
        }
        Subcommand::State {
            state_dir,
            card_id,
            state,
            detail,
        } => command_state(&state_dir, card_id.as_deref(), &state, detail.as_deref()),
        Subcommand::MergeRequest { state_dir, card_id } => {
            command_merge_request(&state_dir, &card_id)
        }
        Subcommand::MergeFinish {
            state_dir,
            card_id,
            recover,
        } => match recover {
            Some(args) => command_merge_recover(&state_dir, &card_id, &args),
            None => command_merge_finish(&state_dir, &card_id),
        },
        Subcommand::MergeCancel { state_dir, card_id } => {
            command_merge_cancel(&state_dir, &card_id)
        }
        Subcommand::MergePrioritize { state_dir, card_id } => {
            command_merge_prioritize(&state_dir, &card_id)
        }
        Subcommand::Archive {
            state_dir,
            card_id,
            all_terminal,
        } => command_archive(&state_dir, card_id.as_deref(), all_terminal),
        Subcommand::Purge {
            state_dir,
            card_id,
            all_archived,
        } => command_purge(&state_dir, card_id.as_deref(), all_archived),
        Subcommand::Manifest => command_manifest(),
    };
    match outcome {
        Ok(message) => {
            if !message.is_empty() {
                println!("{message}");
            }
            0
        }
        Err(message) => {
            eprintln!("yi-agent kanban: {message}");
            1
        }
    }
}

/// 把插件的查询入口接到 `dispatch` 上。
///
/// `service` 与推进循环是**同一个** `Arc<BoardService>`：查询里 `board.next_launch`
/// 占的槽位、`board.mark_running` 记的 thread，推进循环立刻看得见；反过来推进
/// 循环 `inbox::consume` 的入队也不会让查询读到过期快照。
struct QueryDispatch {
    service: Arc<BoardService>,
    state_dir: PathBuf,
}

impl yi_agent_kanban_ipc::server::Dispatch for QueryDispatch {
    fn dispatch(
        &self,
        method: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let global = global_preferences_path().as_deref().and_then(read_layer);
        crate::dispatch::dispatch_with_service(
            self.service.as_ref(),
            &self.state_dir,
            global,
            method,
            params,
        )
    }

    fn on_reply_write_failed(&self, method: &str, reply: &serde_json::Value) {
        if method != "driver/next" {
            return;
        }
        // `driver/next` 成功应答的顶层就是动作对象本身（`{"kind":...,"action_id":...}`，
        // 见 `DriverAction::to_json`）；无动作时是 `{"action": null}`。
        let Some(kind) = reply.get("kind").and_then(serde_json::Value::as_str) else {
            return;
        };
        if !matches!(kind, "launch" | "resume_append") {
            return;
        }
        if let Some(action_id) = reply
            .get("action_id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
        {
            self.service.rollback_undelivered_action(action_id);
        }
    }
}

/// 清一个候选路径上的陈旧 socket：连得上就保留，连不上就删。
///
/// 「连不上」是「绑定进程已不在」的可靠证据（Unix socket 语义）；不用 mtime/
/// 存在性——那些会被无关操作扰动。
#[cfg(unix)]
fn sweep_one_socket(path: &std::path::Path) {
    if !path.exists() {
        return;
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        return; // 有活实例，绝不误删。
    }
    let _ = std::fs::remove_file(path);
}

/// Windows Phase 0：没有可探测的 Unix socket，不做清理。
#[cfg(windows)]
fn sweep_one_socket(path: &std::path::Path) {
    let _ = path;
}

/// 清理本插件派生出的两个确定路径上的死 socket。
///
/// 只碰这两条确定路径（直连 + 回退），**不扫 `$TMPDIR`**——那里其它
/// `plugin-*.sock` 属于别的项目/别的 state_dir，无法证明归属。
fn sweep_stale_sockets(state_dir: &std::path::Path) {
    let direct = state_dir.join("superpowers-kanban.sock");
    sweep_one_socket(&direct);
    if let Ok(resolved) = yi_agent_kanban_ipc::server::socket_path(state_dir)
        && resolved != direct
    {
        sweep_one_socket(&resolved);
    }
}

/// 起查询服务线程。跑在自己的线程里，慢客户端不能拖住推进循环；
/// 进程退出即随之消失，不需要显式 join。
fn start_query_server(service: Arc<BoardService>, state_dir: &std::path::Path) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let socket = match yi_agent_kanban_ipc::server::socket_path(state_dir) {
        Ok(socket) => socket,
        Err(error) => {
            // 深到回退也放不下：静默下去只会让看板 UI 显示「插件不存在」。
            eprintln!("yi-agent kanban: query server disabled: {error}");
            return stop;
        }
    };
    eprintln!("yi-agent kanban: query socket at {}", socket.display());
    let dispatch = Arc::new(QueryDispatch {
        service,
        state_dir: state_dir.to_path_buf(),
    });
    let keep_going = Arc::clone(&stop);
    std::thread::spawn(move || {
        if let Err(error) = yi_agent_kanban_ipc::server::serve_with(&socket, dispatch, || {
            !keep_going.load(Ordering::SeqCst)
        }) {
            eprintln!("yi-agent kanban: query server stopped: {error} (queries will be refused)");
        }
    });
    stop
}

/// 周期性推进队列，直到进程被杀。
///
/// 这里**不再创建会话**：宿主每 tick 问一次 `driver/next`，由插件在 `driver_step`
/// 里认领队首卡并交出通用动作（起会话 / 追加一轮），宿主只负责执行。插件在这里
/// 只消费 inbox 把卡排进队列、收敛已并入的分支、归档终点卡，并落盘。
fn run_daemon(args: Args) -> i32 {
    // 受管启动的前置自检：半套上下文、空项目都拒绝，而不是拿 cwd 兜底。
    //
    // 只在 `run` 上做：一次性命令（add/list/state）缺 context 是合法的
    // standalone 用法，用户手敲命令时就该按 `--state-dir` 或 cwd 工作。
    if let Err(error) = check_managed_context() {
        eprintln!("yi-agent kanban: {error}");
        return 1;
    }
    // 先解析 daemon 地址，**再碰任何状态**。取不到地址就是配置错了，不是
    // "daemon 恰好不在"：此时建 state 目录、拿锁、开查询服务全都会留下副作用，
    // 让下一次排查误以为插件正常启动过。所以这里失败即 exit 1，什么都不创建。
    //
    // 这一步同时是探测循环的前提：有了确定的地址，后面的失败诊断才能打印
    // "到底探的是哪条路径"，而不是把不可达、超时、协议不符压成一句 daemon is gone。
    let daemon = match yi_agent_store::ipc::socket_path_for(&args.runtime_dir) {
        Ok(socket) => {
            eprintln!("yi-agent kanban: daemon socket at {}", socket.display());
            // 生产一律 `new`（2 秒预算）；只有隐藏的 `--probe-timeout-ms` 才换成
            // 毫秒预算，让进程测试在极短窗口内收满三次失联。
            Arc::new(match args.probe_timeout {
                Some(timeout) => BoardDaemon::with_probe_timeout(socket, timeout),
                None => BoardDaemon::new(socket),
            })
        }
        Err(error) => {
            eprintln!(
                "yi-agent kanban: cannot resolve the daemon socket for runtime={}: {error}",
                args.runtime_dir.display()
            );
            return 1;
        }
    };

    let calendar = ConcurrencyCalendar::load_merged(&args.state_dir);
    // 单实例：同一项目同一时刻只有一个插件推进队列。拿不到锁就在有界预算内
    // 重试，超时即让位退出——旧的无限等待会留下永不推进也不退出的空转进程。
    // 锁必须在函数存活期间一直持有：`_lock` 绑在这里，函数结束才 drop。
    let wait = Duration::from_secs(calendar.instance_wait_secs as u64);
    let _lock = match crate::single_instance::acquire_within(&args.state_dir, wait) {
        Some(lock) => lock,
        None => {
            eprintln!(
                "yi-agent kanban: another instance holds the lock at {}; exiting after {}s",
                args.state_dir.join("plugin.lock").display(),
                wait.as_secs()
            );
            return 0;
        }
    };

    // 推进循环与查询服务共享同一实例，槽位租约与看板状态因此只有一份真相。
    //
    // `managed` 决定常驻登记归谁：命中 binding 就是宿主管，插件不写宿主登记
    // 文件（设计 §7.1）。这里是 `run`，正是宿主拉起的入口，所以照实打开。
    let managed = managed_project()
        .map_err(|error| error.to_string())
        .is_ok_and(|p| p.is_some());
    let service = Arc::new(
        BoardService::new(args.state_dir.clone(), args.project_root.clone(), None)
            .with_managed(managed)
            .with_async_worktree(true),
    );

    // 合并安全检查必须在开始回答任何请求**之前**：此时还没有新合并可能被派出去。
    // 发现残留就标 uncertain 并阻塞本项目的合并，等人工确认（spec §8.3）。
    match service.recover_merge_attempt_on_startup() {
        Ok(Some(reason)) => eprintln!("yi-agent kanban: {reason}"),
        Ok(None) => {}
        Err(error) => eprintln!("yi-agent kanban: {error}"),
    }

    // 启动迁移：只把「写着 running 但根本没有 thread id」的历史卡片收成
    // `needs_you`（那不是「会话死了」，是旧数据从来没有会话）。有 thread id 的
    // 卡片**一律不动**——宿主重启不等于会话死了，那正是过去误报的主因。
    // 随后给还在跑的卡补领全局名额：重启后内存 lease 为空，不补领会让池子
    // 少算这些真的还在烧 token 的会话。
    service.migrate_legacy_running();
    service.adopt_running_leases(calendar.limit_at(chrono::Local::now()));

    // 清理上一次运行遗留的死 socket（当前实例尚未 bind，不会误删自己）。
    sweep_stale_sockets(&args.state_dir);
    // 查询通道与推进循环互不阻塞：宿主问状态时队列照常在动。
    let _query_server = start_query_server(Arc::clone(&service), &args.state_dir);

    let mut liveness = crate::single_instance::Liveness::default();
    // 只打印一次的启动标记：进程测试从这里开始计失联窗口，因此它必须在
    // 迁移/查询启动之后、首次 probe 之前。初始化耗时不计入窗口。
    eprintln!(
        "yi-agent kanban: daemon probe loop starting runtime={} socket={}",
        args.runtime_dir.display(),
        daemon.socket().display()
    );
    // 循环体里每一条离开的路径都是 `return <code>`（受管上下文或地址解析失败
    // 返回 1，让位与连续失联返回 0），所以它永不 `break`；`loop` 本身就是这个
    // 函数的返回表达式，后面没有可达语句——那样写才不会有 unreachable 警告。
    loop {
        // 先探 daemon，且必须在开关判断之前：开关关闭的孤儿走 `continue` 分支，
        // 若把探测放在其后，它永远发现不了 daemon 已死，会一直占着单实例锁。
        //
        // 退出预算是 "P/I/W 各自有界"（spec §7 A12），不是 "3 × interval" 的
        // 整进程硬上界：单次探测受 2 秒 IO 预算约束，循环间隔由 interval 决定，
        // 关掉开关时的空转 sleep 同样有界，三者的上界都不依赖工作负载。
        let result = daemon.probe();
        let should_exit = liveness.observe(result.is_ok(), 3);
        if let Err(error) = result {
            eprintln!(
                "yi-agent kanban: daemon probe failed runtime={} socket={} misses={}/3: {}{}",
                args.runtime_dir.display(),
                daemon.socket().display(),
                liveness.misses(),
                error,
                if should_exit {
                    "; consecutive probe failures; exiting to release instance lock"
                } else {
                    ""
                }
            );
        }
        if should_exit {
            return 0;
        }
        if !board_switch(&args.state_dir).is_enabled() {
            // 关掉开关只停止推进，绝不取消已在跑的会话。
            std::thread::sleep(effective_interval(args.interval, &args.state_dir));
            continue;
        }

        // 插件在这里只做一件事：把 inbox 里的投递排进共享看板并落盘。认领与
        // 会话推进都由宿主每 tick 经 `driver/next` 问出来，插件在 `driver_step`
        // 里决定——宿主不认看板，也不调任何 `board.*` 方法。
        for outcome in service.consume_inbox(chrono::Local::now()) {
            match outcome.result {
                Ok(()) => eprintln!("yi-agent kanban: enqueued {}", outcome.id),
                Err(reason) => eprintln!("yi-agent kanban: rejected {} ({reason})", outcome.id),
            }
        }

        // 合并轮不再由 runner 认领跑 git：它是**会话里的一回合**——插件经
        // `driver_step` 起会话，模型自己取名额、合并、判成败并写状态。插件不
        // 碰 git、不判结果。这里只留归档这类纯簿记。

        // 归档：真终止态过宽限期自动隐藏；awaiting_merge/needs_you 永不自动。
        let swept = service.archive_due(chrono::Local::now());
        if !swept.is_empty() {
            eprintln!("yi-agent kanban: archived {} finished card(s)", swept.len());
        }

        std::thread::sleep(effective_interval(args.interval, &args.state_dir));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DepsOp, Duration, KanbanCli, RecoverArgs, STATE_DIR_ENV, Subcommand, card_state_label,
        command_add, command_add_merge, command_archive, command_deps, command_done, command_list,
        command_manifest, command_merge_request, command_prequeued, command_promote, command_purge,
        command_set_switch, command_state, default_state_dir, effective_interval, parse_subcommand,
        resolve_default_state_dir,
    };
    #[cfg(unix)]
    use super::{command_merge_recover, sweep_one_socket, sweep_stale_sockets};
    use std::path::PathBuf;

    use yi_agent_kanban_core::switch::SwitchValue;

    fn parse(tokens: &[&str]) -> Result<Subcommand, String> {
        parse_subcommand(tokens.iter().map(|token| token.to_string()))
    }

    /// `run` 必须带自己的动词（它曾是隐式默认，旁边放了队列动词后不再允许）；
    /// `--runtime-dir` 仍被接受（supervisor 清单照传），未知 flag 必须拒绝。
    #[test]
    fn run_parses_its_own_verb_and_flags_and_refuses_bare_or_unknown_invocations() {
        match parse(&["run", "--runtime-dir", "/r", "--state-dir", "/s"]) {
            Ok(Subcommand::Run(args)) => {
                assert_eq!(args.runtime_dir.to_string_lossy(), "/r");
                assert_eq!(args.state_dir.to_string_lossy(), "/s");
            }
            other => panic!("expected a run subcommand, got {other:?}"),
        }

        let rejected: [(&str, &[&str]); 3] = [
            (
                "bare invocation without the run verb",
                &["--runtime-dir", "/r", "--state-dir", "/s"],
            ),
            (
                "foreign verb serve",
                &["serve", "--runtime-dir", "/r", "--state-dir", "/s"],
            ),
            (
                "unknown flag --oops",
                &["run", "--runtime-dir", "/r", "--state-dir", "/s", "--oops"],
            ),
        ];
        for (label, tokens) in rejected {
            assert!(parse(tokens).is_err(), "{label}: {tokens:?}");
        }
    }

    /// 隐藏的毫秒开关只服务进程测试：它们改的是测试的等待窗口，不该动摇
    /// `--interval-secs` 的整秒语义，也不该出现在 `--help` 里。
    #[test]
    fn hidden_ms_test_flags_are_parsed_hidden_and_never_replace_interval_secs() {
        match parse(&[
            "run",
            "--runtime-dir",
            "/r",
            "--state-dir",
            "/s",
            "--interval-ms",
            "100",
            "--probe-timeout-ms",
            "250",
        ]) {
            Ok(Subcommand::Run(args)) => {
                assert_eq!(args.interval, Some(Duration::from_millis(100)));
                assert_eq!(args.probe_timeout, Some(Duration::from_millis(250)));
            }
            other => panic!("expected a run subcommand, got {other:?}"),
        }

        // 生产调用不传这两个开关：间隔与预算都留空，走配置与 2 秒缺省。
        match parse(&["run", "--runtime-dir", "/r", "--state-dir", "/s"]) {
            Ok(Subcommand::Run(args)) => {
                assert_eq!(args.interval, None);
                assert_eq!(args.probe_timeout, None);
            }
            other => panic!("expected a run subcommand, got {other:?}"),
        }

        // `--interval-secs` 仍是整秒语义。
        match parse(&[
            "run",
            "--runtime-dir",
            "/r",
            "--state-dir",
            "/s",
            "--interval-secs",
            "3",
        ]) {
            Ok(Subcommand::Run(args)) => {
                assert_eq!(args.interval, Some(Duration::from_secs(3)));
            }
            other => panic!("expected a run subcommand, got {other:?}"),
        }

        // 两套间隔互斥：同时给出必须报错，而不是让其中一个悄悄赢。
        assert!(
            parse(&[
                "run",
                "--runtime-dir",
                "/r",
                "--state-dir",
                "/s",
                "--interval-secs",
                "1",
                "--interval-ms",
                "100",
            ])
            .is_err(),
            "--interval-secs and --interval-ms must conflict"
        );

        // 隐藏开关不进 help：顶层 help 与 `run` 子命令的 help 都必须干净，
        // 而可见的生产开关仍要在（否则就是隐藏过头了）。
        use clap::CommandFactory;
        let top = KanbanCli::command().render_long_help().to_string();
        let run_help = KanbanCli::command()
            .find_subcommand_mut("run")
            .expect("the run verb is a clap subcommand")
            .render_long_help()
            .to_string();
        for (label, help) in [("top-level help", &top), ("run help", &run_help)] {
            for flag in ["--interval-ms", "--probe-timeout-ms"] {
                assert!(
                    !help.contains(flag),
                    "hidden test flag {flag} leaked into {label}:\n{help}"
                );
            }
        }
        assert!(
            run_help.contains("--interval-secs"),
            "the production flag must stay visible:\n{run_help}"
        );
        // 对外契约的 `USAGE` 同样不能带上测试专用的毫秒开关。
        for flag in ["--interval-ms", "--probe-timeout-ms"] {
            assert!(
                !super::USAGE.contains(flag),
                "USAGE leaked the hidden flag {flag}"
            );
        }
    }

    #[test]
    fn add_requires_exactly_two_paths() {
        // 这些用例不带 --state-dir，`parse` 会走 default_state_dir() 读进程环境；
        // 不持锁就与其他改环境的用例竞争（实测偶发失败）。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            parse(&["add", "a.spec.md"]).is_err(),
            "one path is not enough"
        );
        assert!(parse(&["add"]).is_err(), "no path is not enough");
        assert!(
            parse(&["add", "a.spec.md", "a.plan.md", "extra"]).is_err(),
            "a third path must be refused rather than silently dropped"
        );
        match parse(&["add", "a.spec.md", "a.plan.md", "--state-dir", "/s"]) {
            Ok(Subcommand::Add {
                state_dir,
                spec,
                plan,
                ..
            }) => {
                assert_eq!(state_dir.to_string_lossy(), "/s");
                assert_eq!(spec, "a.spec.md");
                assert_eq!(plan, "a.plan.md");
            }
            other => panic!("expected an add subcommand, got {other:?}"),
        }
    }

    #[test]
    fn list_on_and_off_take_no_positional_arguments() {
        // 这些用例不带 --state-dir，`parse` 会走 default_state_dir() 读进程环境；
        // 不持锁就与其他改环境的用例竞争（实测偶发失败）。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(
            parse(&["list"]),
            Ok(Subcommand::List { all: false, .. })
        ));
        assert!(matches!(
            parse(&["list", "--all"]),
            Ok(Subcommand::List { all: true, .. })
        ));

        // done/archive/purge：id 与 --all-* 互斥，缺参报错。
        assert!(matches!(
            parse(&["done", "card-1", "--state-dir", "/s"]),
            Ok(Subcommand::Done { .. })
        ));
        assert!(matches!(
            parse(&["state", "card-1", "needs_you"]),
            Ok(Subcommand::State {
                card_id: Some(_),
                ..
            })
        ));
        assert!(matches!(
            parse(&["state", "card-1", "needs_you", "--detail", "blocked"]),
            Ok(Subcommand::State {
                detail: Some(_),
                ..
            })
        ));
        assert!(matches!(
            parse(&["archive", "card-1"]),
            Ok(Subcommand::Archive {
                all_terminal: false,
                ..
            })
        ));
        assert!(matches!(
            parse(&["archive", "--all-terminal"]),
            Ok(Subcommand::Archive {
                all_terminal: true,
                ..
            })
        ));
        assert!(matches!(
            parse(&["purge", "card-1"]),
            Ok(Subcommand::Purge { .. })
        ));
        assert!(matches!(
            parse(&["purge", "--all-archived"]),
            Ok(Subcommand::Purge {
                all_archived: true,
                ..
            })
        ));
        assert!(parse(&["done"]).is_err(), "done 缺 id");
        assert!(parse(&["archive"]).is_err(), "archive 缺 id/开关");
        assert!(parse(&["archive", "a", "b"]).is_err(), "archive 多参数");
        assert!(
            parse(&["purge", "--all-archived", "card-1"]).is_err(),
            "id 与 --all-archived 互斥"
        );
        assert!(matches!(
            parse(&["workdir"]),
            Ok(Subcommand::Workdir { .. })
        ));
        assert!(matches!(
            parse(&["on"]),
            Ok(Subcommand::Switch {
                value: SwitchValue::Enabled,
                ..
            })
        ));
        assert!(matches!(
            parse(&["off"]),
            Ok(Subcommand::Switch {
                value: SwitchValue::Disabled,
                ..
            })
        ));
        assert!(parse(&["on", "extra"]).is_err());
        assert!(parse(&["list", "extra"]).is_err());
    }

    #[test]
    fn add_refuses_a_missing_spec_before_touching_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("a.plan.md");
        std::fs::write(&plan, "# plan").unwrap();
        let spec = dir.path().join("a.spec.md");

        let error = command_add(
            dir.path(),
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            &[],
        )
        .expect_err("a missing spec must be refused here, not by the runner later");
        assert!(
            error.contains("a.spec.md"),
            "the error must name the file: {error}"
        );
        assert!(
            !dir.path().join("inbox").exists(),
            "nothing may be delivered when validation fails"
        );
    }

    /// 真 git 仓库 + 一张处于 `AwaitingMerge` 的实现卡；用于 `done` 的三种核对。
    fn repo_with_awaiting_card(
        card_id: &str,
    ) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&project)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "user.name", "t"]);
        std::fs::write(project.join("f.txt"), "hi").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "init"]);
        run(&["branch", "-M", "main"]);

        // 状态目录放在仓库之外：测试里的 `git add -A` 不该把 board.json 提交进去。
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut board = Board::new();
        let id = CardId::new(card_id);
        board.enqueue(
            id.clone(),
            "c.spec.md".into(),
            "c.plan.md".into(),
            chrono::Local::now(),
        );
        board.transition(&id, CardState::Running).unwrap();
        board.transition(&id, CardState::AwaitingMerge).unwrap();
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();
        (dir, project, state_dir)
    }

    fn card_state(state_dir: &std::path::Path, card_id: &str) -> String {
        let board = crate::persist::load_board(&state_dir.join("board.json"));
        let id = yi_agent_kanban_core::card::CardId::new(card_id);
        let card = board.get(&id).unwrap();
        card_state_label(card.state).to_string()
    }

    /// `done` 的分支核对三态：没有推导分支 → `branch-missing`（仍放行）；
    /// 分支已并入 base → `verified`；分支上有未进 base 的提交 → `not-merged`。
    /// 非 `awaiting_merge` 的卡必须拒绝且状态不变。
    #[test]
    fn done_verdicts_follow_the_derived_branch_and_refuse_non_awaiting_cards() {
        enum BranchState {
            Missing,
            Merged,
            Unmerged,
        }
        let run_git = |project: &std::path::Path, args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(project)
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        };
        let cases: [(&str, BranchState, &str); 3] = [
            ("no derived branch", BranchState::Missing, "branch-missing"),
            (
                "branch already merged into base",
                BranchState::Merged,
                "verified",
            ),
            (
                "branch with unmerged commits",
                BranchState::Unmerged,
                "not-merged",
            ),
        ];
        for (label, branch_state, expected) in cases {
            let (dir, project, state_dir) = repo_with_awaiting_card("card-1");
            let slug = crate::worktree::slugify(&yi_agent_kanban_core::card::CardId::new("card-1"));
            let branch = format!("kanban/{slug}");
            match branch_state {
                BranchState::Missing => {}
                BranchState::Merged => run_git(&project, &["branch", &branch]),
                BranchState::Unmerged => {
                    // 分支上多一个未进 main 的提交 → not-merged（仍放行）。
                    run_git(&project, &["checkout", "-q", "-b", &branch]);
                    std::fs::write(project.join("g.txt"), "work").unwrap();
                    run_git(&project, &["add", "-A"]);
                    run_git(&project, &["commit", "-q", "-m", "work"]);
                    run_git(&project, &["checkout", "-q", "main"]);
                }
            }
            let out = command_done(&state_dir, "card-1", &project).unwrap();
            assert!(out.contains(expected), "{label}: {out}");
            assert_eq!(card_state(&state_dir, "card-1"), "done", "{label}");
            drop(dir);
        }

        // 已 done → 再 done 报错，且状态不变。
        let (dir, project, state_dir) = repo_with_awaiting_card("card-1");
        command_done(&state_dir, "card-1", &project).unwrap();
        let err = command_done(&state_dir, "card-1", &project).unwrap_err();
        assert!(err.contains("not awaiting_merge"), "{err}");
        assert_eq!(card_state(&state_dir, "card-1"), "done");
        drop(dir);
    }

    #[test]
    fn archive_hides_a_terminal_card_and_purge_requires_archiving_first() {
        let (dir, project, state_dir) = repo_with_awaiting_card("card-1");
        command_done(&state_dir, "card-1", &project).unwrap();
        // 未归档不得 purge。
        assert!(command_purge(&state_dir, Some("card-1"), false).is_err());
        command_archive(&state_dir, Some("card-1"), false).unwrap();
        let listing = command_list(&state_dir, false).unwrap();
        assert!(
            !listing.contains("card-1"),
            "归档卡不出现在 list: {listing}"
        );
        assert!(
            command_list(&state_dir, true)
                .unwrap()
                .contains("[archived]"),
            "--all 显示归档标记"
        );
        command_purge(&state_dir, Some("card-1"), false).unwrap();
        assert!(!command_list(&state_dir, true).unwrap().contains("card-1"));
        drop(dir);
    }

    /// `list` 的 `[stale]` 只来自观测旁路：会话没了要显眼，但**不改**卡片状态。
    /// 离线恢复必须带精确的 `action_id`，而文本 `list` 是用户唯一能看见它的地方。
    ///
    /// 回归锁：早期 `list` 只列卡片，`merge-finish` 的 waiting 文案却让用户
    /// "see yi-agent kanban list"——照着做根本取不到这个 id。
    #[test]
    fn list_prints_the_unsettled_merge_attempt_and_its_action_id() {
        use crate::merge_attempt::{MergeAttemptRecord, MergePhase, save as save_attempt};
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path();

        assert!(
            !command_list(state_dir, false)
                .unwrap()
                .contains("merge attempt"),
            "没有任何 attempt 时不该编出一条"
        );

        save_attempt(
            state_dir,
            &MergeAttemptRecord {
                version: 1,
                action_id: "act-9f3a-7".to_string(),
                card_id: "card-1".to_string(),
                thread_id: Some("thread-1".to_string()),
                expected_workdir: std::path::PathBuf::from("/w/card-1"),
                phase: MergePhase::Uncertain,
                merge_queued_at: None,
                merge_priority: None,
                reason: None,
            },
        )
        .unwrap();

        let listing = command_list(state_dir, false).unwrap();
        assert!(listing.contains("act-9f3a-7"), "{listing}");
        assert!(listing.contains("card-1"), "{listing}");
        assert!(listing.contains("uncertain"), "{listing}");
        assert!(listing.contains("/w/card-1"), "{listing}");

        // 坏记录不能被当成"没有记录"而静默消失。
        std::fs::write(state_dir.join("merge.attempt.json"), b"{").unwrap();
        let listing = command_list(state_dir, false).unwrap();
        assert!(listing.contains("UNREADABLE"), "{listing}");
    }

    /// CLI `list` 的观测角标三态：旧格式只能报 `[observation unknown]`（不得声称
    /// 会话已不存在）、明确 `not_loaded` 才给 `[stale]` 并带 RFC3339 观测时刻、
    /// 已加载不加任何角标。观测永不迁移卡片状态。
    #[test]
    fn kanban_observation_cli_badges_follow_observation_evidence() {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let running_state_dir = || {
            let dir = tempfile::tempdir().unwrap();
            let id = CardId::new("card-1");
            let mut board = Board::new();
            board.enqueue(
                id.clone(),
                "a.spec.md".into(),
                "a.plan.md".into(),
                chrono::Local::now(),
            );
            board.transition(&id, CardState::Running).unwrap();
            board.set_thread_id(&id, "thread-1".into()).unwrap();
            crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();
            dir
        };

        // 旧格式观测（只有 `alive:false`，没有新字段）**不能**声称会话已经不存在。
        let legacy = running_state_dir();
        std::fs::write(
            legacy.path().join("observations.json"),
            r#"{"threads":{"thread-1":{"alive":false}}}"#,
        )
        .unwrap();
        let text = command_list(legacy.path(), false).unwrap();
        assert!(
            text.contains("[observation unknown]"),
            "legacy must report unknown: {text}"
        );
        assert!(
            !text.contains("[stale]"),
            "no explicit evidence must not claim not-loaded: {text}"
        );
        assert!(
            !text.contains("会话已不在"),
            "legacy false alarm must not return: {text}"
        );
        assert!(
            !text.contains("最后活动"),
            "legacy false alarm must not return: {text}"
        );
        assert_eq!(
            card_state(legacy.path(), "card-1"),
            "running",
            "observation never migrates"
        );

        // 明确 `not_loaded` 才给 `[stale]`，并带上观测时刻（RFC3339）。
        let not_loaded = running_state_dir();
        let now = chrono::Local::now();
        let mut observations = crate::observation::ObservationFile::default();
        observations.threads.insert(
            "thread-1".to_string(),
            crate::observation::Observation {
                alive: false,
                last_seen_alive_at: None,
                session_observation: Some("not_loaded".to_string()),
                observed_at: Some(now.to_rfc3339()),
                idle: None,
            },
        );
        crate::observation::save(not_loaded.path(), &observations).unwrap();
        let text = command_list(not_loaded.path(), false).unwrap();
        assert!(text.contains("[stale]"), "{text}");
        assert!(text.contains("当前宿主未加载"), "{text}");
        assert!(
            text.contains(&now.to_rfc3339()),
            "must report the observation time: {text}"
        );
        assert!(text.contains("历史可能仍存在"), "{text}");
        assert_eq!(
            card_state(not_loaded.path(), "card-1"),
            "running",
            "observation never migrates"
        );

        // 已加载的卡不加任何角标：健康状态不需要解释。
        let loaded = running_state_dir();
        let mut observations = crate::observation::ObservationFile::default();
        observations.observe("thread-1", true, chrono::Local::now());
        crate::observation::save(loaded.path(), &observations).unwrap();
        let text = command_list(loaded.path(), false).unwrap();
        assert!(!text.contains("[stale]"), "{text}");
        assert!(!text.contains("observation unknown"), "{text}");
        assert!(text.contains("card-1"), "{text}");
    }

    #[test]
    fn list_marks_a_running_card_stale_without_touching_its_state() {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path();
        let id = CardId::new("card-1");
        let mut board = Board::new();
        board.enqueue(
            id.clone(),
            "a.spec.md".into(),
            "a.plan.md".into(),
            chrono::Local::now(),
        );
        board.transition(&id, CardState::Running).unwrap();
        board.set_thread_id(&id, "thread-1".into()).unwrap();
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();

        // 还没观测过 ≠ 已经死了：不报警。
        assert!(!command_list(state_dir, false).unwrap().contains("[stale]"));

        let mut observations = crate::observation::ObservationFile::default();
        observations.observe("thread-1", false, chrono::Local::now());
        crate::observation::save(state_dir, &observations).unwrap();
        let listing = command_list(state_dir, false).unwrap();
        assert!(listing.contains("[stale]"), "{listing}");
        assert_eq!(card_state(state_dir, "card-1"), "running", "观测不是迁移");
    }

    #[test]
    fn add_delivers_into_the_inbox_and_list_shows_it_as_pending() {
        let dir = tempfile::tempdir().unwrap();
        let spec = dir.path().join("2026-10-01-a-feature.spec.md");
        let plan = dir.path().join("2026-10-01-a-feature.plan.md");
        std::fs::write(&spec, "# spec").unwrap();
        std::fs::write(&plan, "# plan").unwrap();

        let message = command_add(
            dir.path(),
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            &[],
        )
        .expect("a valid pair must be delivered");
        assert!(message.contains("delivered"), "{message}");

        // 刚投递、尚未 tick：list 必须报告 pending，否则调用方会以为入队失败。
        let listing = command_list(dir.path(), false).unwrap();
        assert!(
            listing.contains("pending"),
            "an unconsumed delivery must be visible immediately: {listing}"
        );
    }

    #[test]
    fn on_and_off_write_the_project_layer_beside_the_state_directory() {
        // state_dir = <workdir>/.yi-agent/superpowers-kanban
        let workdir = tempfile::tempdir().unwrap();
        let state_dir = workdir.path().join(".yi-agent").join("superpowers-kanban");

        command_set_switch(&state_dir, SwitchValue::Enabled).unwrap();
        let path = workdir.path().join(".yi-agent").join("preferences.json");
        assert!(path.is_file(), "the project layer must land at {path:?}");
        assert_eq!(
            yi_agent_kanban_core::switch::read_layer(&path),
            Some(SwitchValue::Enabled)
        );

        command_set_switch(&state_dir, SwitchValue::Disabled).unwrap();
        assert_eq!(
            yi_agent_kanban_core::switch::read_layer(&path),
            Some(SwitchValue::Disabled)
        );
    }

    /// 队列相关动词缺必填参数时必须报错，而不是静默接受。
    #[test]
    fn queue_verbs_reject_missing_arguments() {
        // 这些用例不带 --state-dir，`parse` 会走 default_state_dir() 读进程环境；
        // 不持锁就与其他改环境的用例竞争（实测偶发失败）。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let cases: [(&str, &[&str]); 4] = [
            ("add-merge without a source", &["add-merge"]),
            ("add-prequeued without a title", &["add-prequeued"]),
            ("promote without paths", &["promote", "idea"]),
            (
                "promote with only the spec",
                &["promote", "idea", "a.spec.md"],
            ),
        ];
        for (label, tokens) in cases {
            assert!(parse(tokens).is_err(), "{label}: {tokens:?}");
        }
    }

    #[test]
    fn merge_request_and_finish_parse_one_card_id() {
        // 这些用例不带 --state-dir，`parse` 会走 default_state_dir() 读进程环境；
        // 不持锁就与其他改环境的用例竞争（实测偶发失败）。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(
            parse(&["merge-request", "card-1", "--state-dir", "/s"]),
            Ok(Subcommand::MergeRequest { .. })
        ));
        assert!(matches!(
            parse(&["merge-finish", "card-1", "--state-dir", "/s"]),
            Ok(Subcommand::MergeFinish { .. })
        ));
        assert!(parse(&["merge-request"]).is_err(), "缺 card id");
        assert!(parse(&["merge-finish"]).is_err(), "缺 card id");
        assert!(parse(&["merge-request", "a", "b"]).is_err(), "多参数");
        assert!(matches!(
            parse(&["merge-cancel", "card-1", "--state-dir", "/s"]),
            Ok(Subcommand::MergeCancel { .. })
        ));
        assert!(parse(&["merge-cancel"]).is_err(), "缺 card id");
    }

    #[test]
    fn merge_prioritize_parses_one_card_id() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(
            parse(&["merge-prioritize", "card-b"]),
            Ok(Subcommand::MergePrioritize { card_id, .. }) if card_id == "card-b"
        ));
        assert!(parse(&["merge-prioritize"]).is_err(), "缺 card id");
    }

    #[test]
    fn merge_finish_recover_flags_parse_only_with_recover() {
        assert!(matches!(
            parse(&[
                "merge-finish",
                "card-1",
                "--recover",
                "--attempt",
                "act-1",
                "--ack-stopped",
                "--state-dir",
                "/s",
            ]),
            Ok(Subcommand::MergeFinish {
                recover: Some(RecoverArgs {
                    action_id: ref parsed,
                    ack_stopped: true,
                    target_state: None,
                }),
                ..
            }) if parsed == "act-1"
        ));
        // `--state` 只接受 done / needs_you，且必须与 --recover 同用。
        for (spelling, expected) in [("done", "done"), ("needs_you", "needs_you")] {
            assert!(
                matches!(
                    parse(&[
                        "merge-finish",
                        "card-1",
                        "--recover",
                        "--attempt",
                        "act-1",
                        "--state",
                        spelling,
                        "--state-dir",
                        "/s",
                    ]),
                    Ok(Subcommand::MergeFinish {
                        recover: Some(RecoverArgs {
                            target_state: Some(ref parsed),
                            ..
                        }),
                        ..
                    }) if parsed == expected
                ),
                "--state {spelling} must parse through"
            );
        }
        assert!(
            parse(&[
                "merge-finish",
                "card-1",
                "--recover",
                "--attempt",
                "act-1",
                "--state",
                "awaiting_merge",
                "--state-dir",
                "/s",
            ])
            .is_err(),
            "--state only accepts done or needs_you"
        );
        assert!(
            parse(&[
                "merge-finish",
                "card-1",
                "--state",
                "done",
                "--state-dir",
                "/s"
            ])
            .is_err(),
            "--state is only meaningful with --recover"
        );
        // 普通 finish 不能被顺手带上恢复语义。
        assert!(matches!(
            parse(&["merge-finish", "card-1", "--state-dir", "/s"]),
            Ok(Subcommand::MergeFinish { recover: None, .. })
        ));
        assert!(
            parse(&["merge-finish", "card-1", "--recover", "--state-dir", "/s"]).is_err(),
            "--recover without --attempt must be refused"
        );
        assert!(
            parse(&[
                "merge-finish",
                "card-1",
                "--ack-stopped",
                "--state-dir",
                "/s"
            ])
            .is_err(),
            "--ack-stopped is only meaningful with --recover"
        );
        assert!(
            parse(&[
                "merge-finish",
                "card-1",
                "--attempt",
                "act-1",
                "--state-dir",
                "/s"
            ])
            .is_err(),
            "--attempt is only meaningful with --recover"
        );
        // 别的动词不吃这些开关。
        assert!(parse(&["merge-request", "card-1", "--recover"]).is_err());
        assert!(parse(&["merge-cancel", "card-1", "--ack-stopped"]).is_err());
    }

    /// 起一个只答一条的假插件 socket，回 `reply`，并把收到的请求行交回给测试。
    #[cfg(unix)]
    fn serve_one_reply(
        state_dir: &std::path::Path,
        reply: serde_json::Value,
    ) -> (std::path::PathBuf, std::sync::mpsc::Receiver<String>) {
        use std::io::{BufRead, BufReader, Write};

        let socket = yi_agent_kanban_ipc::server::socket_path(state_dir)
            .expect("temp state dir fits the socket path");
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                reader.read_line(&mut line).unwrap();
                tx.send(line).unwrap();
                let mut stream = stream;
                writeln!(stream, "{reply}").unwrap();
                let _ = stream.flush();
            }
        });
        (socket, rx)
    }

    /// daemon 在跑时，`--recover` 必须走在线路径：把 `merge_recover` 发过去，
    /// 并按回复报告结果，而不是去抢 `plugin.lock` 做离线恢复。
    #[cfg(unix)]
    #[test]
    fn recover_queries_the_live_daemon_instead_of_going_offline() {
        let dir = tempfile::tempdir().unwrap();
        let (_socket, requests) = serve_one_reply(
            dir.path(),
            serde_json::json!({
                "type": "plugin.result",
                "value": { "status": "recovered", "card_id": "card-1",
                           "action_id": "act-1", "card_state": "needs_you" },
            }),
        );
        let message = command_merge_recover(
            dir.path(),
            "card-1",
            &RecoverArgs {
                action_id: "act-1".to_string(),
                // 在线路径不需要人先停进程，所以确认位可以不传。
                ack_stopped: false,
                target_state: Some("needs_you".to_string()),
            },
        )
        .unwrap();
        assert!(message.contains("recovered"), "{message}");
        assert!(message.contains("needs_you"), "{message}");

        let line = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let request: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(request["type"], "plugin.query");
        assert_eq!(request["method"], "merge_recover");
        assert_eq!(request["params"]["card_id"], "card-1");
        assert_eq!(request["params"]["action_id"], "act-1");
        assert_eq!(request["params"]["target_state"], "needs_you");
    }

    /// 没有 daemon 在听时必须退回离线路径（它自己会拒掉没有 `--ack-stopped`
    /// 的调用）。"连不上" 是唯一允许改走离线的证据。
    #[cfg(unix)]
    #[test]
    fn recover_falls_back_to_the_offline_path_when_no_daemon_answers() {
        let dir = tempfile::tempdir().unwrap();
        let error = command_merge_recover(
            dir.path(),
            "card-1",
            &RecoverArgs {
                action_id: "act-1".to_string(),
                ack_stopped: false,
                target_state: None,
            },
        )
        .expect_err("offline recovery without an acknowledgement must be refused");
        assert!(error.contains("ack-stopped"), "{error}");
    }

    /// `--state` 是状态迁移，离线路径不做：明确告诉调用方去起插件或先改状态。
    #[cfg(unix)]
    #[test]
    fn recover_offline_refuses_to_apply_a_target_state() {
        let dir = tempfile::tempdir().unwrap();
        let error = command_merge_recover(
            dir.path(),
            "card-1",
            &RecoverArgs {
                action_id: "act-1".to_string(),
                ack_stopped: true,
                target_state: Some("done".to_string()),
            },
        )
        .expect_err("offline recovery must not silently change the card state");
        assert!(error.contains("online"), "{error}");
        assert!(error.contains("state"), "{error}");
    }

    #[test]
    fn merge_request_prints_denied_and_exits_nonzero_on_a_bad_card() {
        let dir = tempfile::tempdir().unwrap();
        let err = command_merge_request(dir.path(), "nope").unwrap_err();
        assert!(err.contains("denied"), "{err}");
    }

    /// `merge-request` 现在只**入队**，CLI 必须把「排上了」如实打出来。
    ///
    /// 回归锁：早期实现只认 `granted`，入队成功会走进 `unexpected ...` 分支并以
    /// 非零退出——用户以为申请失败，其实卡已经在队里了。
    #[test]
    fn merge_request_prints_the_queue_position() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path();
        let mut board = yi_agent_kanban_core::board::Board::new();
        let id = yi_agent_kanban_core::card::CardId::new("card-1");
        board.enqueue(
            id.clone(),
            "a.spec.md".into(),
            "a.plan.md".into(),
            chrono::Local::now(),
        );
        board
            .transition(&id, yi_agent_kanban_core::card::CardState::AwaitingMerge)
            .unwrap();
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();

        let out = command_merge_request(state_dir, "card-1").expect("enqueue succeeds");
        assert!(out.starts_with("queued"), "{out}");
        assert!(out.contains("card-1"), "{out}");
        assert!(
            out.contains("head"),
            "first in the queue is the head: {out}"
        );
        // 重复调用是幂等的：仍在队里，不打错误、不重复入队。
        let again = command_merge_request(state_dir, "card-1").expect("idempotent");
        assert!(again.starts_with("queued"), "{again}");
        let saved = crate::persist::read_board(state_dir);
        let card = saved.get(&id).expect("card survives");
        assert_eq!(
            card.state,
            yi_agent_kanban_core::card::CardState::MergeQueued
        );
    }

    #[test]
    fn add_merge_parses_the_base_flag() {
        match parse(&[
            "add-merge",
            "kanban/a",
            "--base",
            "develop",
            "--state-dir",
            "/s",
        ]) {
            Ok(Subcommand::AddMerge {
                state_dir,
                source,
                base,
            }) => {
                assert_eq!(source, "kanban/a");
                assert_eq!(base.as_deref(), Some("develop"));
                assert_eq!(state_dir.to_string_lossy(), "/s");
            }
            other => panic!("expected add-merge, got {other:?}"),
        }
    }

    #[test]
    fn add_merge_refuses_an_unknown_source_branch() {
        let dir = tempfile::tempdir().unwrap();
        // 初始化一个真实仓库，且没有 feat/x 分支。
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["init", "-q", "-b", "main"])
                .status()
                .unwrap()
                .success()
        );
        let error = command_add_merge(dir.path(), "feat/x", Some("main"), dir.path())
            .expect_err("a missing source branch must be refused");
        assert!(error.contains("feat/x"), "{error}");
        assert!(
            !dir.path().join("inbox").exists(),
            "nothing delivered on failure"
        );
    }

    #[test]
    fn the_sample_calendar_expresses_the_three_and_ten_windows() {
        use yi_agent_kanban_core::calendar::ConcurrencyCalendar;
        let text = include_str!("../../../kanban/superpowers-kanban.toml");
        let calendar = ConcurrencyCalendar::from_toml(text).unwrap();
        use chrono::{Datelike, Local, TimeZone, Weekday};
        let at = |y, m, d, h| Local.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap();
        // 2026-10-01 是周四；2026-10-03 是周六；2026-10-04 是周日。
        assert_eq!(at(2026, 10, 1, 10).weekday(), Weekday::Thu);
        assert_eq!(calendar.limit_at(at(2026, 10, 1, 10)), 3, "周四上午 = 3");
        assert_eq!(calendar.limit_at(at(2026, 10, 1, 3)), 10, "周四凌晨 = 10");
        assert_eq!(calendar.limit_at(at(2026, 10, 3, 12)), 10, "周六全天 = 10");
        assert_eq!(calendar.limit_at(at(2026, 10, 4, 12)), 10, "周日全天 = 10");
    }

    /// tick 间隔优先级：显式 `--interval` > 项目层 `interval_secs` > 缺省 10s。
    #[test]
    fn effective_interval_follows_cli_then_project_config_then_default() {
        let cases: [(&str, &str, Option<u64>, u64); 3] = [
            (
                "the settings file drives the tick interval",
                "interval_secs = 42\n",
                None,
                42,
            ),
            (
                "an explicit CLI flag is an override",
                "interval_secs = 42\n",
                Some(5),
                5,
            ),
            ("a missing config falls back to ten", "", None, 10),
        ];
        for (label, toml, cli, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            if !toml.is_empty() {
                std::fs::write(dir.path().join("superpowers-kanban.toml"), toml).unwrap();
            }
            assert_eq!(
                effective_interval(cli.map(Duration::from_secs), dir.path()),
                Duration::from_secs(expected),
                "{label}"
            );
        }
    }

    #[test]
    fn two_concurrent_transactions_both_land_on_disk() {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::CardId;
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut board = Board::new();
        for id in ["a", "b"] {
            board.enqueue(
                CardId::new(id),
                format!("{id}.spec.md").into(),
                format!("{id}.plan.md").into(),
                chrono::Local::now(),
            );
        }
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();

        let a_dir = state_dir.clone();
        let b_dir = state_dir.clone();
        let a = std::thread::spawn(move || {
            crate::persist::with_board(&a_dir, |board| {
                board
                    .transition(
                        &CardId::new("a"),
                        yi_agent_kanban_core::card::CardState::Running,
                    )
                    .map_err(|e| e.to_string())
            })
        });
        let b = std::thread::spawn(move || {
            crate::persist::with_board(&b_dir, |board| {
                board
                    .transition(
                        &CardId::new("b"),
                        yi_agent_kanban_core::card::CardState::Running,
                    )
                    .map_err(|e| e.to_string())
            })
        });
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();

        let final_board = crate::persist::read_board(&state_dir);
        assert_eq!(
            final_board.get(&CardId::new("a")).unwrap().state,
            yi_agent_kanban_core::card::CardState::Running,
            "a 的写入必须留下"
        );
        assert_eq!(
            final_board.get(&CardId::new("b")).unwrap().state,
            yi_agent_kanban_core::card::CardState::Running,
            "b 的写入必须留下——锁内 load 才能做到"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sweep_removes_a_dead_socket_and_keeps_a_live_one() {
        use std::os::unix::net::{UnixListener, UnixStream};
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        // 死 socket：建了监听再关掉，文件留下但没人应答。
        let dead = state_dir.join("superpowers-kanban.sock");
        {
            let listener = UnixListener::bind(&dead).unwrap();
            drop(listener);
        }
        // 关掉监听后，内核对这条刚关闭 socket 的拆除不是瞬时的：紧接着 connect 有
        // 概率仍然成功（本机并行实测约 1/3），会让「死」socket 看着还活着。必须等到
        // connect 真的被拒，这才是产品判据 `sweep_one_socket` 判定「死」的同一个条件；
        // 不等就断言，等于在赌内核的拆除时序（单线程跑总是过，并行就偶发红）。
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(&dead).is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "前置：关掉的 socket 必须在预算内变成连不上"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            dead.exists(),
            "前置：死 socket 文件必须存在（没人应答但文件还在）"
        );

        // 活 socket：监听者活着。
        let live_dir = dir.path().join("live");
        std::fs::create_dir_all(&live_dir).unwrap();
        let live = live_dir.join("superpowers-kanban.sock");
        let _listener = UnixListener::bind(&live).unwrap();

        sweep_stale_sockets(&state_dir);
        assert!(!dead.exists(), "连不上的死 socket 必须被清掉");

        // 直接对 live 路径调一次（绕过 state_dir 推导），确认活 socket 不被删。
        sweep_one_socket(&live);
        assert!(live.exists(), "有活实例应答的 socket 绝不删");
    }

    /// 库入口的退出码契约：主程序把 `run_from_args` 的返回值原样交给
    /// `std::process::exit`，所以「无参 / `--help` / `-h` 打印 USAGE 并返回 2」
    /// 必须在这里就成立——它没有自己的 `main` 可以兜底了。
    ///
    /// 返回值由 `run_from_args` 断言；「打印什么」断言在 `parse_args_from` 的
    /// `Err` 载荷上——`run_from_args` 正是把这段文本 `eprintln!` 出去再返回 2，
    /// 只断言退出码会漏掉「不再打印用法」的回归。
    #[test]
    fn the_library_entry_point_prints_usage_and_returns_two() {
        // `default_state_dir()` 会读进程环境，与其它改环境的用例串行。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());

        // 无参：载荷就是 USAGE 本身。
        assert_eq!(
            super::parse_args_from(Vec::<String>::new()).unwrap_err(),
            super::USAGE,
            "no args must print exactly the usage banner"
        );

        // `--help` / `-h` 不是 help arm，走的是 unknown-subcommand，载荷里带 USAGE。
        for token in ["--help", "-h"] {
            let message = super::parse_args_from(vec![token.to_string()]).unwrap_err();
            assert!(
                message.contains(super::USAGE),
                "{token} must still print the usage banner, got: {message}"
            );
        }

        // 三条路径的退出码都必须是 2（用法错误）。
        for tokens in [vec![], vec!["--help".to_string()], vec!["-h".to_string()]] {
            assert_eq!(super::run_from_args(tokens), 2, "usage must exit 2");
        }
    }

    #[test]
    fn parses_add_prequeued_and_promote() {
        // 这些用例不带 --state-dir，`parse` 会走 default_state_dir() 读进程环境；
        // 不持锁就与其他改环境的用例竞争（实测偶发失败）。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(
            parse(&["add-prequeued", "一个想法"]),
            Ok(Subcommand::AddPrequeued { title, .. }) if title == "一个想法"
        ));
        assert!(matches!(
            parse(&["promote", "idea", "a.spec.md", "a.plan.md"]),
            Ok(Subcommand::Promote { card_id, spec, plan, title: None, .. })
                if card_id == "idea" && spec == "a.spec.md" && plan == "a.plan.md"
        ));
        assert!(matches!(
            parse(&["promote", "idea", "a.spec.md", "a.plan.md", "--title", "新标题"]),
            Ok(Subcommand::Promote { title: Some(t), .. }) if t == "新标题"
        ));
    }

    /// 清单里的 `kanban:` 前缀必须与裸动词等价。
    ///
    /// 两套写法都有真实调用方：清单是按 schema 要求带命名空间的那份，裸名是
    /// skill 与所有既有文档用的那份。只认一种，另一种就会在用户的命令行里失效，
    /// 而且失效方式只是「未知子命令」，看不出是前缀问题。
    #[test]
    fn the_manifested_namespace_is_optional_on_the_command_line() {
        // 这些用例不带 --state-dir，`parse` 会走 default_state_dir() 读进程环境；
        // 不持锁就与其他改环境的用例竞争（实测偶发失败）。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(
            parse(&["kanban:add-prequeued", "一个想法"]),
            Ok(Subcommand::AddPrequeued { title, .. }) if title == "一个想法"
        ));
        assert!(matches!(
            parse(&["kanban:promote", "idea", "a.spec.md", "a.plan.md"]),
            Ok(Subcommand::Promote { card_id, .. }) if card_id == "idea"
        ));
        // 前缀只剥离一次、只在开头：别的位置出现 `kanban:` 仍是普通参数。
        assert!(parse(&["kanban:kanban:add", "a", "b"]).is_err());
        assert!(parse(&["kanban:"]).is_err());
    }

    /// 同一秒的两次捕获必须拿到两个 id：只看看板的分配器会让第二次覆盖第一张卡在
    /// `inbox/` 里的投递文件（本分支修掉的数据丢失）。
    #[test]
    fn add_prequeued_allocates_against_pending_deliveries() {
        let dir = tempfile::tempdir().unwrap();
        let first = command_prequeued(dir.path(), "一个想法").unwrap();
        let second = command_prequeued(dir.path(), "一个想法").unwrap();
        assert!(first.contains("delivered"), "{first}");
        assert!(second.contains("delivered"), "{second}");
        let inbox = yi_agent_kanban_core::inbox::inbox_dir(dir.path());
        let delivered = std::fs::read_dir(&inbox).unwrap().count();
        assert_eq!(
            delivered, 2,
            "两次捕获必须各留下一份投递文件，第二次不得覆盖第一次"
        );
    }

    #[test]
    fn add_prequeued_refuses_a_blank_title() {
        let dir = tempfile::tempdir().unwrap();
        assert!(command_prequeued(dir.path(), "   ").is_err());
        assert!(!dir.path().join("inbox").exists(), "空标题不得投递任何东西");
    }

    /// 一张 `PreQueued` 卡 + 一对合法的 spec/plan。
    fn prequeued_card(
        card_id: &str,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::CardId;
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut board = Board::new();
        board.enqueue_prequeued(
            CardId::new(card_id),
            "一个想法".to_string(),
            None,
            chrono::Local::now(),
        );
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();
        let spec = dir.path().join("a.spec.md");
        let plan = dir.path().join("a.plan.md");
        std::fs::write(&spec, "# spec").unwrap();
        std::fs::write(&plan, "# plan").unwrap();
        (dir, state_dir, spec, plan)
    }

    /// `promote` 命令行：预排队卡成功投递（带标题）→ 投递文件 `kind=promote`；
    /// 非预排队卡与缺 spec 卡必须在落盘前拒绝，且不留 inbox。
    #[test]
    fn promote_delivers_prequeued_cards_and_refuses_invalid_targets() {
        // 成功路径：投递文件带 kind/id/title。
        let (dir, state_dir, spec, plan) = prequeued_card("idea");
        let message = command_promote(
            &state_dir,
            "idea",
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            Some("新标题"),
            &[],
        )
        .unwrap();
        assert!(message.contains("delivered promote for idea"), "{message}");
        let path = yi_agent_kanban_core::inbox::promote_path(&state_dir, "idea");
        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["kind"], "promote");
        assert_eq!(body["id"], "idea");
        assert_eq!(body["title"], "新标题");
        drop(dir);

        // 拒绝路径：非预排队（running）的卡不得投递。
        {
            use yi_agent_kanban_core::board::Board;
            use yi_agent_kanban_core::card::{CardId, CardState};
            let dir = tempfile::tempdir().unwrap();
            let state_dir = dir.path().join("state");
            std::fs::create_dir_all(&state_dir).unwrap();
            let mut board = Board::new();
            board.enqueue(
                CardId::new("idea"),
                "a.spec.md".into(),
                "a.plan.md".into(),
                chrono::Local::now(),
            );
            board
                .transition(&CardId::new("idea"), CardState::Running)
                .unwrap();
            crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();
            let spec = dir.path().join("a.spec.md");
            let plan = dir.path().join("a.plan.md");
            std::fs::write(&spec, "# spec").unwrap();
            std::fs::write(&plan, "# plan").unwrap();
            let error = command_promote(
                &state_dir,
                "idea",
                &spec.to_string_lossy(),
                &plan.to_string_lossy(),
                None,
                &[],
            )
            .unwrap_err();
            assert!(error.contains("not pre-queued"), "{error}");
            assert!(
                !yi_agent_kanban_core::inbox::promote_path(&state_dir, "idea").exists(),
                "被拒绝的提升不得留下投递文件"
            );
            drop(dir);
        }

        // 拒绝路径：缺 spec 在落盘前拒绝，且不留 inbox。
        let (dir, state_dir, spec, plan) = prequeued_card("idea");
        std::fs::remove_file(&spec).unwrap();
        let error = command_promote(
            &state_dir,
            "idea",
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            None,
            &[],
        )
        .unwrap_err();
        assert!(error.contains("a.spec.md"), "{error}");
        assert!(
            !state_dir.join("inbox").exists(),
            "校验失败时不得投递任何东西"
        );
        drop(dir);
    }

    /// 涉及进程级环境变量的测试必须串行，否则并行跑时互相干扰。
    static ENV_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 记录原值并在 drop 时还原，确保断言失败也不会把环境变量留给别的测试。
    struct EnvVarGuard {
        name: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(name: &'static str, value: &str) -> Self {
            let original = std::env::var_os(name);
            // SAFETY: 递归持有 ENV_TEST_MUTEX，进程内无人并发读写该变量。
            unsafe { std::env::set_var(name, value) };
            Self { name, original }
        }

        fn unset(name: &'static str) -> Self {
            let original = std::env::var_os(name);
            // SAFETY: 同上。
            unsafe { std::env::remove_var(name) };
            Self { name, original }
        }
    }

    /// 进程级 cwd 的临时改动，drop 时还原。与 `EnvVarGuard` 同样要求串行。
    struct SetCurrentDir {
        original: std::path::PathBuf,
    }

    impl SetCurrentDir {
        fn new(dir: &std::path::Path) -> Self {
            let original = std::env::current_dir().unwrap();
            std::env::set_current_dir(dir).unwrap();
            Self { original }
        }
    }

    impl Drop for SetCurrentDir {
        fn drop(&mut self) {
            // 还原失败只能忽略：panic 里的第二个 panic 会盖掉真正的失败原因。
            let _ = std::env::set_current_dir(&self.original);
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            // SAFETY: 同上。
            match &self.original {
                Some(value) => unsafe { std::env::set_var(self.name, value) },
                None => unsafe { std::env::remove_var(self.name) },
            }
        }
    }

    /// 绑定项目才是项目：会话 cwd 在 worktree 里、绑定指向项目根时，默认状态目录
    /// 必须落在项目根下，而不是 cwd 下（设计 §7.3）。
    #[test]
    fn the_managed_binding_decides_the_project_not_the_working_directory() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        let worktree = project.join(".worktrees/card-1");
        std::fs::create_dir_all(&worktree).unwrap();
        let _home = EnvVarGuard::set(
            "YI_AGENT_HOME",
            &dir.path().join("inst/.yi-agent").to_string_lossy(),
        );
        let _host = EnvVarGuard::set("YI_AGENT_PLUGIN_INSTANCE", "host-1");
        let _binding = EnvVarGuard::set(
            "YI_AGENT_PLUGIN_BINDING",
            &format!("{}:3:7:Write", project.display()),
        );
        let _cwd = SetCurrentDir::new(&worktree);

        assert_eq!(
            default_state_dir().unwrap(),
            project.join(".yi-agent/superpowers-kanban"),
            "the binding's project wins over the worktree cwd"
        );
    }

    /// 无绑定 = standalone：仍按 cwd 定位，行为与以前一致。
    #[test]
    fn without_a_binding_the_default_state_dir_follows_the_working_directory() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _home = EnvVarGuard::unset("YI_AGENT_HOME");
        let _host = EnvVarGuard::unset("YI_AGENT_PLUGIN_INSTANCE");
        let _binding = EnvVarGuard::unset("YI_AGENT_PLUGIN_BINDING");
        // 本用例要证明的是「什么都没设时按 cwd 走」。`SUPERPOWERS_KANBAN_STATE_DIR`
        // 在 cwd 之前生效（见 `resolve_default_state_dir`），而看板 worker 拉起的
        // 测试进程本身就带着它——不清掉的话，「按 cwd 定位」这个结论永远测不到，
        // 换了宿主注入就会失败。
        let _state_dir = EnvVarGuard::unset(STATE_DIR_ENV);
        let _cwd = SetCurrentDir::new(dir.path());

        // macOS 的 `/var` 是指向 `/private/var` 的软链：`current_dir` 返回规范化
        // 后的路径，`tempdir` 给的是未规范化的。只比项目根本身（它存在），不比
        // 还不存在的 `.yi-agent/...` 尾巴。
        let state_dir = default_state_dir().unwrap();
        assert!(
            state_dir.ends_with(".yi-agent/superpowers-kanban"),
            "{}",
            state_dir.display()
        );
        assert_eq!(
            state_dir
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .canonicalize()
                .unwrap(),
            dir.path().canonicalize().unwrap()
        );
    }

    /// 半套上下文是错误，不是 standalone：缺哪项要说出来。
    #[test]
    fn a_half_set_managed_context_is_an_error_not_a_fallback() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _home = EnvVarGuard::unset("YI_AGENT_HOME");
        let _host = EnvVarGuard::set("YI_AGENT_PLUGIN_INSTANCE", "host-1");
        let _binding = EnvVarGuard::unset("YI_AGENT_PLUGIN_BINDING");
        let _cwd = SetCurrentDir::new(dir.path());

        let error = default_state_dir().expect_err("half a context must not be guessed");
        assert!(error.contains("YI_AGENT_HOME"), "{error}");
    }

    /// `YI_AGENT_THREAD_ID` 环境变量决定预排队投递的 `origin_thread_id`：
    /// 有值就带上，缺省或空白视为没有（不写该键）。
    #[test]
    fn add_prequeued_origin_thread_follows_the_environment() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let cases: [(&str, Option<&str>, Option<&str>); 3] = [
            (
                "thread id from the environment",
                Some("thread-abc"),
                Some("thread-abc"),
            ),
            ("no env var still delivers", None, None),
            ("blank env var is ignored", Some("   "), None),
        ];
        for (label, env, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            {
                let _guard = match env {
                    Some(value) => EnvVarGuard::set("YI_AGENT_THREAD_ID", value),
                    None => EnvVarGuard::unset("YI_AGENT_THREAD_ID"),
                };
                command_prequeued(dir.path(), "my idea").unwrap();
            }
            let text = std::fs::read_to_string(dir.path().join("inbox/my-idea.json")).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            match expected {
                Some(expected_id) => {
                    assert_eq!(value["origin_thread_id"], expected_id, "{label}");
                }
                None => assert!(
                    value.get("origin_thread_id").is_none(),
                    "{label}: no origin_thread_id key may be written: {value}"
                ),
            }
        }
    }

    #[test]
    fn manifest_takes_no_arguments() {
        // 这些用例不带 --state-dir，`parse` 会走 default_state_dir() 读进程环境；
        // 不持锁就与其他改环境的用例竞争（实测偶发失败）。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(parse(&["manifest"]), Ok(Subcommand::Manifest)));
        assert!(
            parse(&["manifest", "--state-dir", "/s"]).is_err(),
            "the manifest does not depend on a state dir; accepting one would imply it does"
        );
    }

    /// 宿主直接消费这段 stdout：它必须是可解析的 JSON 对象，且 `command` 是绝对路径。
    #[test]
    fn manifest_names_the_running_executable_by_absolute_path() {
        let text = command_manifest().unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();

        assert_eq!(value["name"], "superpowers-kanban");
        let command = value["command"].as_str().unwrap();
        assert!(
            std::path::Path::new(command).is_absolute(),
            "a bare name would be resolved against the daemon's PATH, not the user's: {command}"
        );

        // 清单拉起的必须是 `yi-agent kanban run ...`：少了 `kanban` 那个词，
        // supervisor 会把 `run` 交给主程序，而主程序没有这个子命令。
        let args = value["args"].as_array().expect("args array");
        assert_eq!(
            args[0], "kanban",
            "the manifest must invoke the kanban subcommand"
        );
        assert_eq!(args[1], "run", "and then the daemon verb");

        // 语义上承重的字段不依赖可编辑的参考文件，单独钉住：缺
        // `session_driver` 会让看板静默停推；另外两个写明默认语义。
        assert_eq!(
            value.get("session_driver").and_then(|v| v.as_bool()),
            Some(true),
            "the manifest must drive sessions, or cards silently stop being dispatched"
        );
        assert_eq!(
            value.get("stop_when_disabled").and_then(|v| v.as_bool()),
            Some(true),
            "keep the field's default semantics explicit; it is unreachable for this \
             always_on manifest, whose pause is handled inside the daemon"
        );
        assert_eq!(
            value.get("always_on").and_then(|v| v.as_bool()),
            Some(true),
            "the board is a default feature; the supervisor must start it regardless \
             of build kind or flags.json"
        );
    }

    /// CLI 的全部动词，**从 `USAGE` 里读**，不另维护一份清单——否则这张表本身
    /// 就会成为下一个漂移点。
    fn usage_verbs() -> Vec<String> {
        let inside = crate::cli::USAGE
            .split_once('<')
            .and_then(|(_, rest)| rest.split_once('>'))
            .map(|(inside, _)| inside)
            .expect("USAGE must list the verbs between < and >");
        inside.split('|').map(str::to_string).collect()
    }

    /// 默认状态目录的解析优先级（设计 §7.3）：受管 binding 高于
    /// `SUPERPOWERS_KANBAN_STATE_DIR`，后者又高于 cwd；空环境变量等于没设（否则
    /// 会得到空 PathBuf）；半套 binding 是错误而不是回退。
    /// 显式 `--state-dir` 仍然最高优先。
    #[test]
    fn default_state_dir_resolution_follows_the_documented_precedence() {
        type StateDirLookup = fn(&str) -> Option<String>;
        // 每行：case 名、环境查询闭包、cwd、期望（Ok=路径，Err=错误文本包含其一）。
        let cases: [(&str, StateDirLookup, &str, Result<&str, ()>); 4] = [
            (
                "state dir env wins over cwd",
                |name| match name {
                    "SUPERPOWERS_KANBAN_STATE_DIR" => {
                        Some("/repo/.yi-agent/superpowers-kanban".into())
                    }
                    _ => None,
                },
                "/repo/.worktrees/kanban/card-1",
                Ok("/repo/.yi-agent/superpowers-kanban"),
            ),
            (
                "empty state dir env is treated as unset",
                |name| match name {
                    "SUPERPOWERS_KANBAN_STATE_DIR" => Some(String::new()),
                    _ => None,
                },
                "/repo",
                Ok("/repo/.yi-agent/superpowers-kanban"),
            ),
            (
                "managed binding wins over the state dir env",
                |name| match name {
                    "YI_AGENT_HOME" => Some("/home/.yi-agent".into()),
                    "YI_AGENT_PLUGIN_INSTANCE" => Some("inst-1".into()),
                    "YI_AGENT_PLUGIN_BINDING" => Some("/bound-repo:1:1:Write".into()),
                    "SUPERPOWERS_KANBAN_STATE_DIR" => {
                        Some("/other/.yi-agent/superpowers-kanban".into())
                    }
                    _ => None,
                },
                "/cwd",
                Ok("/bound-repo/.yi-agent/superpowers-kanban"),
            ),
            (
                "partial managed binding is an error even with the state dir env",
                |name| match name {
                    "YI_AGENT_PLUGIN_BINDING" => Some("/bound-repo:1:1:Write".into()),
                    "SUPERPOWERS_KANBAN_STATE_DIR" => {
                        Some("/other/.yi-agent/superpowers-kanban".into())
                    }
                    _ => None,
                },
                "/cwd",
                Err(()),
            ),
        ];
        for (label, lookup, cwd, expected) in cases {
            let actual = resolve_default_state_dir(lookup, || Ok(PathBuf::from(cwd)));
            match expected {
                Ok(path) => assert_eq!(actual, Ok(PathBuf::from(path)), "{label}"),
                Err(()) => {
                    let error = actual.expect_err(label);
                    assert!(
                        error.contains("YI_AGENT_HOME")
                            || error.contains("YI_AGENT_PLUGIN_INSTANCE"),
                        "{label}: unexpected error: {error}"
                    );
                }
            }
        }

        // 显式 `--state-dir` 仍然最高优先：测试与多项目场景靠它绕开全部默认推断。
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvVarGuard::set(
            "SUPERPOWERS_KANBAN_STATE_DIR",
            "/env/.yi-agent/superpowers-kanban",
        );
        let parsed = parse(&[
            "state",
            "--self",
            "awaiting_merge",
            "--state-dir",
            "/flag/.yi-agent/superpowers-kanban",
        ])
        .unwrap();
        match parsed {
            Subcommand::State { state_dir, .. } => {
                assert_eq!(
                    state_dir,
                    PathBuf::from("/flag/.yi-agent/superpowers-kanban")
                );
            }
            other => panic!("expected State, got {other:?}"),
        }
    }

    /// 端到端：会话在 worktree 里敲 `state --self awaiting_merge`，靠
    /// `SUPERPOWERS_KANBAN_STATE_DIR` 落到项目主看板，并真的把卡片推进状态。
    #[test]
    fn state_self_from_worktree_updates_main_board_via_state_dir_env() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let main_state_dir = dir.path().join("repo/.yi-agent/superpowers-kanban");
        std::fs::create_dir_all(&main_state_dir).unwrap();
        let worktree = dir.path().join("repo/.worktrees/kanban/card-1");
        std::fs::create_dir_all(&worktree).unwrap();

        crate::persist::with_board(&main_state_dir, |board| {
            let id = yi_agent_kanban_core::card::CardId::new("card-1");
            board.enqueue(
                id.clone(),
                PathBuf::from("spec.md"),
                PathBuf::from("plan.md"),
                chrono::Local::now(),
            );
            board
                .transition(&id, yi_agent_kanban_core::card::CardState::Running)
                .map_err(|e| e.to_string())?;
            Ok(())
        })
        .unwrap();

        // 受管上下文不参与这条路径：显式确认进程里没有半套 binding 干扰。
        let _subagent = EnvVarGuard::unset("YI_AGENT_SUBAGENT");
        let _home = EnvVarGuard::unset("YI_AGENT_HOME");
        let _host = EnvVarGuard::unset("YI_AGENT_PLUGIN_INSTANCE");
        let _binding = EnvVarGuard::unset("YI_AGENT_PLUGIN_BINDING");
        let _cwd = SetCurrentDir::new(&worktree);
        let _card = EnvVarGuard::set("SUPERPOWERS_KANBAN_CARD", "card-1");
        let _state_env = EnvVarGuard::set(
            "SUPERPOWERS_KANBAN_STATE_DIR",
            main_state_dir.to_str().unwrap(),
        );
        let parsed = parse(&["state", "--self", "awaiting_merge"]).unwrap();
        let (resolved_state_dir, card_id, state, detail) = match parsed {
            Subcommand::State {
                state_dir,
                card_id,
                state,
                detail,
            } => (state_dir, card_id, state, detail),
            other => panic!("expected State, got {other:?}"),
        };
        assert_eq!(resolved_state_dir, main_state_dir);
        let out = command_state(
            &resolved_state_dir,
            card_id.as_deref(),
            &state,
            detail.as_deref(),
        )
        .unwrap();
        assert_eq!(out, "card-1 -> awaiting_merge");

        let board = crate::persist::load_board(&main_state_dir.join("board.json"));
        assert_eq!(
            board
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::AwaitingMerge
        );
    }

    /// 子代理的 shell 带有 `YI_AGENT_SUBAGENT=1`，无论是 `--self` 还是显式
    /// `<card_id> --state-dir` 都必须被 `command_state` 硬拒绝，且绝不改写
    /// 看板上的卡片状态。
    #[test]
    fn state_rejects_subagent_even_with_explicit_card_id_and_state_dir() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let main_state_dir = dir.path().join("repo/.yi-agent/superpowers-kanban");
        std::fs::create_dir_all(&main_state_dir).unwrap();

        crate::persist::with_board(&main_state_dir, |board| {
            let id = yi_agent_kanban_core::card::CardId::new("card-1");
            board.enqueue(
                id.clone(),
                PathBuf::from("spec.md"),
                PathBuf::from("plan.md"),
                chrono::Local::now(),
            );
            board
                .transition(&id, yi_agent_kanban_core::card::CardState::Running)
                .map_err(|e| e.to_string())?;
            Ok(())
        })
        .unwrap();

        let _subagent = EnvVarGuard::set("YI_AGENT_SUBAGENT", "1");
        let err = command_state(&main_state_dir, Some("card-1"), "awaiting_merge", None)
            .expect_err("subagent must not be allowed to change card state");
        assert!(
            err.contains("subagent") && err.contains("main session"),
            "error should explain subagent restriction, got: {err}"
        );

        let board = crate::persist::load_board(&main_state_dir.join("board.json"));
        assert_eq!(
            board
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Running,
            "card state must remain Running after rejected subagent call"
        );
    }
    // ---- depends_on: execution ------------------------------------------------

    /// 一张 `Queued` 实现卡 + 一张指定的前置卡，落在临时 `board.json` 上。
    fn board_with_queued_card_and_parent(state_dir: &std::path::Path, card: &str, parent: &str) {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let mut board = Board::new();
        let now = chrono::Local::now();
        for id in [parent, card] {
            board.enqueue(
                CardId::new(id),
                format!("{id}.spec.md").into(),
                format!("{id}.plan.md").into(),
                now,
            );
        }
        // 前置已经跑起来了：它就不再是「可被调度」的候选，状态变化也证明依赖不追着改。
        board
            .transition(&CardId::new(parent), CardState::Running)
            .unwrap();
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();
    }

    fn deps_of(state_dir: &std::path::Path, card: &str) -> Vec<String> {
        let board = crate::persist::load_board(&state_dir.join("board.json"));
        board
            .get(&yi_agent_kanban_core::card::CardId::new(card))
            .unwrap()
            .depends_on
            .iter()
            .map(|dep| dep.0.clone())
            .collect()
    }

    /// 只读查看：打印每个前置的状态与满足与否，以及下游列表。
    #[test]
    fn deps_read_only_lists_each_dependency_with_its_status() {
        let dir = tempfile::tempdir().unwrap();
        board_with_queued_card_and_parent(dir.path(), "child", "parent");
        command_deps(dir.path(), "child", DepsOp::Add(vec!["parent".into()])).unwrap();

        let out = command_deps(dir.path(), "child", DepsOp::Show).unwrap();
        assert!(out.contains("parent"), "{out}");
        assert!(out.contains("running"), "status must be shown: {out}");
        assert!(
            out.contains("not satisfied") && !out.contains("- satisfied"),
            "a running parent must be reported unsatisfied: {out}"
        );
    }

    /// 只读渲染要覆盖三条易被静默回退的分支：已归档的 `Done` 前置、被 `purge`
    /// 掉（只剩 id）的前置、以及本卡的下游列表。三者都是「不丢行」的承诺，
    /// 一旦渲染回退成「只看 cards[]」，这里会立刻抓到。
    #[test]
    fn deps_read_only_renders_archived_missing_and_dependents() {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let dir = tempfile::tempdir().unwrap();
        let mut board = Board::new();
        let now = chrono::Local::now();
        for id in [
            "child",
            "archived-parent",
            "gone-parent",
            "merge-parent",
            "waiter-a",
            "waiter-b",
        ] {
            board.enqueue(
                CardId::new(id),
                format!("{id}.spec.md").into(),
                format!("{id}.plan.md").into(),
                now,
            );
        }
        // 子卡同时声明两个前置：一个已归档 Done，一个稍后被 purge。
        board
            .set_depends_on(
                &CardId::new("child"),
                vec![
                    CardId::new("archived-parent"),
                    CardId::new("gone-parent"),
                    // 多词状态：旧实现会印成 `awaitingmerge`。
                    CardId::new("merge-parent"),
                ],
            )
            .unwrap();
        board
            .transition(&CardId::new("merge-parent"), CardState::AwaitingMerge)
            .unwrap();
        // 两个下游卡等 `child`，验证 dependents 段的 `blocking N card(s):`。
        for waiter in ["waiter-a", "waiter-b"] {
            board
                .set_depends_on(&CardId::new(waiter), vec![CardId::new("child")])
                .unwrap();
        }
        // archived-parent：Done 后归档——满足，但不再出现在 `visible()` 里。
        board
            .transition(&CardId::new("archived-parent"), CardState::Done)
            .unwrap();
        board.archive(&CardId::new("archived-parent")).unwrap();
        // gone-parent：Done → 归档 → purge，`cards[]` 里只剩 child.depends_on 的 id。
        board
            .transition(&CardId::new("gone-parent"), CardState::Done)
            .unwrap();
        board.archive(&CardId::new("gone-parent")).unwrap();
        board.purge(&CardId::new("gone-parent")).unwrap();
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();

        let out = command_deps(dir.path(), "child", DepsOp::Show).unwrap();
        assert!(
            out.contains("archived-parent (done, archived) - satisfied"),
            "archived Done dependency must stay visible and satisfied: {out}"
        );
        assert!(
            out.contains("merge-parent (awaiting_merge) - not satisfied"),
            "multi-word states must use snake_case, not `awaitingmerge`: {out}"
        );
        assert!(
            out.contains("gone-parent (gone) - not satisfied"),
            "a purged dependency must show as gone, never silently drop: {out}"
        );
        assert!(
            out.contains("blocking 2 card(s):")
                && out.contains("waiter-a")
                && out.contains("waiter-b"),
            "dependents must be listed: {out}"
        );
        // 本卡自己没被 purge，就一定是 unknown-card 而不是空输出。
        assert!(
            command_deps(dir.path(), "ghost", DepsOp::Show)
                .expect_err("an unknown card must be an error")
                .contains("unknown card: ghost")
        );
    }

    /// 四种写操作对离线 board.json 都生效，且 `--clear` 是幂等的空操作。
    #[test]
    fn deps_add_remove_set_and_clear_rewrite_the_whole_list() {
        let dir = tempfile::tempdir().unwrap();
        board_with_queued_card_and_parent(dir.path(), "child", "parent");
        let mut extra = crate::persist::load_board(&dir.path().join("board.json"));
        extra.enqueue(
            yi_agent_kanban_core::card::CardId::new("other"),
            "other.spec.md".into(),
            "other.plan.md".into(),
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &extra).unwrap();

        command_deps(dir.path(), "child", DepsOp::Add(vec!["parent".into()])).unwrap();
        assert_eq!(deps_of(dir.path(), "child"), vec!["parent"]);
        // 重复添加不重复写入：整表校验会去重。
        command_deps(dir.path(), "child", DepsOp::Add(vec!["parent".into()])).unwrap();
        assert_eq!(deps_of(dir.path(), "child"), vec!["parent"]);

        command_deps(dir.path(), "child", DepsOp::Add(vec!["other".into()])).unwrap();
        assert_eq!(deps_of(dir.path(), "child"), vec!["parent", "other"]);

        command_deps(dir.path(), "child", DepsOp::Remove(vec!["parent".into()])).unwrap();
        assert_eq!(deps_of(dir.path(), "child"), vec!["other"]);

        command_deps(dir.path(), "child", DepsOp::Set(vec!["parent".into()])).unwrap();
        assert_eq!(deps_of(dir.path(), "child"), vec!["parent"]);

        command_deps(dir.path(), "child", DepsOp::Clear).unwrap();
        assert!(deps_of(dir.path(), "child").is_empty());
        // 已经空了再 clear：仍然成功。
        command_deps(dir.path(), "child", DepsOp::Clear).unwrap();
        assert!(deps_of(dir.path(), "child").is_empty());
    }

    /// 写入被拒时不落盘：未知前置、自身、以及离开 `Queued` 的卡。
    #[test]
    fn deps_rejections_leave_the_board_untouched() {
        let dir = tempfile::tempdir().unwrap();
        board_with_queued_card_and_parent(dir.path(), "child", "parent");

        let error = command_deps(dir.path(), "child", DepsOp::Add(vec!["ghost".into()]))
            .expect_err("an unknown dependency must be refused");
        assert!(error.contains("ghost"), "{error}");
        assert!(deps_of(dir.path(), "child").is_empty());

        let error = command_deps(dir.path(), "child", DepsOp::Add(vec!["child".into()]))
            .expect_err("a card cannot depend on itself");
        assert!(error.contains("itself"), "{error}");
        assert!(deps_of(dir.path(), "child").is_empty());

        // 前置卡已 Running：只读，改不了。
        let error = command_deps(dir.path(), "parent", DepsOp::Add(vec!["child".into()]))
            .expect_err("a card that left Queued is read-only");
        assert!(error.contains("cannot declare dependencies"), "{error}");
        assert!(deps_of(dir.path(), "parent").is_empty());

        let error = command_deps(dir.path(), "ghost", DepsOp::Clear)
            .expect_err("an unknown card must be refused");
        assert!(error.contains("ghost"), "{error}");
    }

    /// daemon 在听时必须走 IPC `card.deps`，而不是离线改盘。
    #[cfg(unix)]
    #[test]
    fn deps_write_queries_the_live_daemon_when_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        board_with_queued_card_and_parent(dir.path(), "child", "parent");
        let (_socket, requests) = serve_one_reply(
            dir.path(),
            serde_json::json!({
                "type": "plugin.result",
                "value": { "id": "child", "depends_on": ["parent"] },
            }),
        );
        let out = command_deps(dir.path(), "child", DepsOp::Add(vec!["parent".into()])).unwrap();
        assert!(out.contains("child"), "{out}");

        let line = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let request: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(request["method"], "card.deps");
        assert_eq!(request["params"]["id"], "child");
        assert_eq!(
            request["params"]["depends_on"],
            serde_json::json!(["parent"])
        );
        // 在线路径不改本地盘：daemon 才是权威。
        assert!(deps_of(dir.path(), "child").is_empty());
    }

    /// `add --depends-on` 合法时投递 JSON 带着依赖；不合法时一个文件都不写。
    #[test]
    fn add_with_depends_on_delivers_only_when_the_parent_exists() {
        let dir = tempfile::tempdir().unwrap();
        board_with_queued_card_and_parent(dir.path(), "child", "parent");
        let spec = dir.path().join("new.spec.md");
        let plan = dir.path().join("new.plan.md");
        std::fs::write(&spec, "# spec").unwrap();
        std::fs::write(&plan, "# plan").unwrap();

        let error = command_add(
            dir.path(),
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            &["ghost".to_string()],
        )
        .expect_err("an unknown dependency must be refused before touching the inbox");
        assert!(error.contains("ghost"), "{error}");
        assert!(!dir.path().join("inbox").exists(), "nothing may be written");

        command_add(
            dir.path(),
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            &["parent".to_string()],
        )
        .unwrap();
        let delivered = std::fs::read_dir(dir.path().join("inbox"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
            .expect("one delivery");
        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(delivered).unwrap()).unwrap();
        assert_eq!(body["depends_on"], serde_json::json!(["parent"]));
    }

    /// 同 tick 窗口：前置只是一条待消费投递时也算合法。
    #[test]
    fn add_accepts_a_parent_that_is_only_pending_in_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let spec = dir.path().join("new.spec.md");
        let plan = dir.path().join("new.plan.md");
        std::fs::write(&spec, "# spec").unwrap();
        std::fs::write(&plan, "# plan").unwrap();
        yi_agent_kanban_core::inbox::deliver_card(
            dir.path(),
            "pending-parent",
            "p.spec.md",
            "p.plan.md",
        )
        .unwrap();

        command_add(
            dir.path(),
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            &["pending-parent".to_string()],
        )
        .unwrap();
    }

    /// `list` 给被阻塞的 Queued 卡加摘要：等待前置 vs 前置异常。
    #[test]
    fn list_summarises_waiting_and_abnormal_blockers() {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let dir = tempfile::tempdir().unwrap();
        let mut board = Board::new();
        let now = chrono::Local::now();
        // `ready` 是真就绪的 Queued 卡：没有依赖，必须不带任何摘要。
        for id in [
            "waiter",
            "blocked",
            "running-parent",
            "failed-parent",
            "ready",
        ] {
            board.enqueue(
                CardId::new(id),
                format!("{id}.spec.md").into(),
                format!("{id}.plan.md").into(),
                now,
            );
        }
        board
            .transition(&CardId::new("running-parent"), CardState::Running)
            .unwrap();
        board
            .transition(&CardId::new("failed-parent"), CardState::Running)
            .unwrap();
        board
            .transition(&CardId::new("failed-parent"), CardState::Failed)
            .unwrap();
        board
            .set_depends_on(&CardId::new("waiter"), vec![CardId::new("running-parent")])
            .unwrap();
        board
            .set_depends_on(&CardId::new("blocked"), vec![CardId::new("failed-parent")])
            .unwrap();
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();

        let out = command_list(dir.path(), false).unwrap();
        let waiter_line = out.lines().find(|line| line.contains("waiter")).unwrap();
        assert!(
            waiter_line.contains("[waiting: running-parent (running)]"),
            "{waiter_line}"
        );
        let blocked_line = out.lines().find(|line| line.contains("blocked")).unwrap();
        assert!(
            blocked_line.contains("[blocked: failed-parent (failed)]"),
            "{blocked_line}"
        );
        // 就绪的 Queued 卡不加摘要。必须找 `ready` 自己的行：之前的写法找到的是
        // `blocked` 行（它含 `[blocked:` 且 `failed-parent` 是 Failed，不是 Queued），
        // 断言永远成立——这是一条抓不到回归的空断言。
        let ready_line = out
            .lines()
            .find(|line| line.contains(" ready "))
            .unwrap_or_else(|| panic!("no line for the ready card: {out}"));
        assert!(
            !ready_line.contains("[waiting:") && !ready_line.contains("[blocked:"),
            "a ready card must carry no blocker summary: {ready_line}"
        );
    }

    /// `promote --depends-on`：非法前置不写投递，合法前置进 JSON。
    #[test]
    fn promote_with_depends_on_validates_before_delivering() {
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::CardId;
        let dir = tempfile::tempdir().unwrap();
        let mut board = Board::new();
        let now = chrono::Local::now();
        board.enqueue(
            CardId::new("parent"),
            "parent.spec.md".into(),
            "parent.plan.md".into(),
            now,
        );
        board.enqueue_prequeued(CardId::new("idea"), "an idea".into(), None, now);
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();
        let spec = dir.path().join("idea.spec.md");
        let plan = dir.path().join("idea.plan.md");
        std::fs::write(&spec, "# spec").unwrap();
        std::fs::write(&plan, "# plan").unwrap();

        let error = command_promote(
            dir.path(),
            "idea",
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            None,
            &["ghost".to_string()],
        )
        .expect_err("an unknown dependency must be refused");
        assert!(error.contains("ghost"), "{error}");
        assert!(!dir.path().join("inbox").exists(), "nothing may be written");

        command_promote(
            dir.path(),
            "idea",
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            None,
            &["parent".to_string()],
        )
        .unwrap();
        let delivered = std::fs::read_dir(dir.path().join("inbox"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .next()
            .expect("one promote delivery");
        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(delivered).unwrap()).unwrap();
        assert_eq!(body["depends_on"], serde_json::json!(["parent"]));
    }

    // ---- depends_on: parsing --------------------------------------------------

    /// `add` / `promote` 接受可重复的 `--depends-on`，原样保留调用方顺序。
    #[test]
    fn add_and_promote_parse_repeated_depends_on() {
        match parse(&[
            "add",
            "a.spec.md",
            "a.plan.md",
            "--depends-on",
            "x",
            "--depends-on",
            "y",
            "--state-dir",
            "/s",
        ]) {
            Ok(Subcommand::Add { depends_on, .. }) => assert_eq!(depends_on, vec!["x", "y"]),
            other => panic!("expected add with deps, got {other:?}"),
        }
        match parse(&[
            "promote",
            "p",
            "a.spec.md",
            "a.plan.md",
            "--depends-on",
            "x",
            "--state-dir",
            "/s",
        ]) {
            Ok(Subcommand::Promote { depends_on, .. }) => assert_eq!(depends_on, vec!["x"]),
            other => panic!("expected promote with deps, got {other:?}"),
        }
        // 不带该选项时为空表，且老规则的错误照旧。
        match parse(&["add", "a.spec.md", "a.plan.md", "--state-dir", "/s"]) {
            Ok(Subcommand::Add { depends_on, .. }) => assert!(depends_on.is_empty()),
            other => panic!("expected add, got {other:?}"),
        }
        assert!(
            parse(&["add", "a.spec.md", "a.plan.md", "--depends-on"]).is_err(),
            "--depends-on needs a value"
        );
    }

    /// `deps` 五种形态与互斥规则。全部省略 = 只读查看。
    #[test]
    fn deps_parses_each_operation_and_rejects_conflicts() {
        match parse(&["deps", "c", "--state-dir", "/s"]) {
            Ok(Subcommand::Deps { card_id, op, .. }) => {
                assert_eq!(card_id, "c");
                assert_eq!(op, DepsOp::Show);
            }
            other => panic!("expected a read-only deps, got {other:?}"),
        }
        match parse(&["deps", "c", "--add", "a", "--add", "b", "--state-dir", "/s"]) {
            Ok(Subcommand::Deps { op, .. }) => {
                assert_eq!(op, DepsOp::Add(vec!["a".into(), "b".into()]))
            }
            other => panic!("expected --add, got {other:?}"),
        }
        match parse(&["deps", "c", "--remove", "a", "--state-dir", "/s"]) {
            Ok(Subcommand::Deps { op, .. }) => assert_eq!(op, DepsOp::Remove(vec!["a".into()])),
            other => panic!("expected --remove, got {other:?}"),
        }
        match parse(&["deps", "c", "--set", "a", "b", "--state-dir", "/s"]) {
            Ok(Subcommand::Deps { op, .. }) => {
                assert_eq!(op, DepsOp::Set(vec!["a".into(), "b".into()]))
            }
            other => panic!("expected --set, got {other:?}"),
        }
        match parse(&["deps", "c", "--clear", "--state-dir", "/s"]) {
            Ok(Subcommand::Deps { op, .. }) => assert_eq!(op, DepsOp::Clear),
            other => panic!("expected --clear, got {other:?}"),
        }

        // 互斥：一次只能选一个操作。
        assert!(parse(&["deps", "c", "--add", "a", "--clear", "--state-dir", "/s"]).is_err());
        assert!(
            parse(&[
                "deps",
                "c",
                "--set",
                "a",
                "--remove",
                "b",
                "--state-dir",
                "/s"
            ])
            .is_err()
        );
        assert!(
            parse(&["deps", "c", "--clear", "--state-dir", "/s", "--clear"]).is_err(),
            "repeating an operation flag is ambiguous"
        );
        // `--clear` 不带值；`--add`/`--remove`/`--set` 至少要一个值。
        assert!(parse(&["deps", "c", "--add", "--state-dir", "/s"]).is_err());
        assert!(
            parse(&["deps", "--add", "a", "--state-dir", "/s"]).is_err(),
            "needs a card id"
        );
        assert!(parse(&["deps", "c", "extra", "--state-dir", "/s"]).is_err());
        assert!(parse(&["deps", "c", "--oops", "--state-dir", "/s"]).is_err());
    }

    #[test]
    fn on_reply_write_failed_rolls_back_only_a_top_level_driver_next_launch() {
        use crate::service::BoardService;
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        use yi_agent_kanban_ipc::server::Dispatch;

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&project)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(project.join("README.md"), "seed\n").unwrap();
        std::fs::write(project.join(".gitignore"), ".yi-agent/\n.worktrees/\n").unwrap();
        git(&["add", "README.md", ".gitignore"]);
        git(&[
            "-c",
            "user.email=e@e",
            "-c",
            "user.name=E",
            "commit",
            "-q",
            "-m",
            "seed",
        ]);

        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut board = Board::new();
        board.enqueue(
            CardId::new("card-1"),
            "c.spec.md".into(),
            "c.plan.md".into(),
            chrono::Local::now(),
        );
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();
        // 装齐声明的上游技能：否则就绪检查会挡住自动启动。
        let instance_home = dir.path().join("home/.yi-agent");
        for declared in
            crate::readiness::declared_workflows(include_str!("../../../kanban/plugin.json"))
                .unwrap()
        {
            let skill = instance_home.join("skills").join(&declared.name);
            std::fs::create_dir_all(&skill).unwrap();
            std::fs::write(skill.join("SKILL.md"), "---\nname: x\n---\n").unwrap();
        }
        let service = std::sync::Arc::new(
            BoardService::new(
                state_dir.clone(),
                project.clone(),
                Some(dir.path().join("home")),
            )
            .with_instance_home(Some(instance_home)),
        );
        let dispatch = super::QueryDispatch {
            service: std::sync::Arc::clone(&service),
            state_dir: state_dir.clone(),
        };

        // 走一遍真实 driver/next 拿到顶层动作对象。
        let reply = dispatch
            .dispatch(
                "driver/next",
                &serde_json::json!({ "threads": [], "results": [] }),
            )
            .unwrap();
        assert_eq!(reply["kind"], "launch", "{reply}");
        assert!(
            reply["action_id"].as_str().is_some_and(|id| !id.is_empty()),
            "{reply}"
        );
        assert_eq!(
            crate::persist::read_board(&state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::Running
        );

        // 形状不对 / 方法不对的应答不得触发回滚：pending action 仍在，卡保持 Running。
        dispatch.on_reply_write_failed("driver/next", &serde_json::json!({ "action": reply }));
        dispatch.on_reply_write_failed("board/list", &reply);
        dispatch.on_reply_write_failed("driver/next", &serde_json::json!({ "action": null }));
        assert_eq!(
            crate::persist::read_board(&state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::Running,
            "non-matching replies must not roll back the launch"
        );

        dispatch.on_reply_write_failed("driver/next", &reply);

        let card = crate::persist::read_board(&state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .clone();
        assert_eq!(card.state, CardState::Queued);
        assert!(card.thread_id.is_none());
    }

    #[test]
    fn on_reply_write_failed_rolls_back_driver_next_resume_append_merge() {
        use crate::merge_journal::{MergeJournal, MergePhase};
        use crate::service::BoardService;
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        use yi_agent_kanban_ipc::server::Dispatch;

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&project)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(project.join("README.md"), "seed\n").unwrap();
        std::fs::write(project.join(".gitignore"), ".yi-agent/\n.worktrees/\n").unwrap();
        git(&["add", "README.md", ".gitignore"]);
        git(&[
            "-c",
            "user.email=e@e",
            "-c",
            "user.name=E",
            "commit",
            "-q",
            "-m",
            "seed",
        ]);

        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut board = Board::new();
        board.enqueue(
            CardId::new("card-1"),
            "c.spec.md".into(),
            "c.plan.md".into(),
            chrono::Local::now(),
        );
        crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();
        // 装齐声明的上游技能：否则就绪检查会挡住自动启动。
        let instance_home = dir.path().join("home/.yi-agent");
        for declared in
            crate::readiness::declared_workflows(include_str!("../../../kanban/plugin.json"))
                .unwrap()
        {
            let skill = instance_home.join("skills").join(&declared.name);
            std::fs::create_dir_all(&skill).unwrap();
            std::fs::write(skill.join("SKILL.md"), "---\nname: x\n---\n").unwrap();
        }
        let service = std::sync::Arc::new(
            BoardService::new(
                state_dir.clone(),
                project.clone(),
                Some(dir.path().join("home")),
            )
            .with_instance_home(Some(instance_home)),
        );
        let dispatch = super::QueryDispatch {
            service: std::sync::Arc::clone(&service),
            state_dir: state_dir.clone(),
        };
        let caps = serde_json::json!({ "actions": ["launch", "resume_append"] });

        // 走真实 driver/next 启动卡片、绑定会话、转 AwaitingMerge、入合并队列。
        let launch_reply = dispatch
            .dispatch(
                "driver/next",
                &serde_json::json!({
                    "threads": [],
                    "results": [],
                    "sessions": { "running": 0 },
                    "capabilities": caps,
                }),
            )
            .unwrap();
        assert_eq!(launch_reply["kind"], "launch", "{launch_reply}");
        let launch_id = launch_reply["action_id"].as_str().unwrap().to_string();
        dispatch
            .dispatch(
                "driver/next",
                &serde_json::json!({
                    "threads": [{ "thread_id": "thread-1", "alive": true, "idle": true }],
                    "results": [{ "action_id": launch_id, "ok": true, "thread_id": "thread-1" }],
                    "sessions": { "running": 0 },
                    "capabilities": caps,
                }),
            )
            .unwrap();
        service
            .mark_terminal("card-1", "awaiting_merge", None)
            .unwrap();
        service.merge_request("card-1").unwrap();

        let merge_reply = dispatch
            .dispatch(
                "driver/next",
                &serde_json::json!({
                    "threads": [{ "thread_id": "thread-1", "alive": true, "idle": true }],
                    "results": [],
                    "sessions": { "running": 0 },
                    "capabilities": caps,
                }),
            )
            .unwrap();
        assert_eq!(merge_reply["kind"], "resume_append", "{merge_reply}");
        assert_eq!(
            crate::persist::read_board(&state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::Running
        );
        let journal = MergeJournal::new(&state_dir);
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().phase,
            MergePhase::Pending
        );

        // 模拟 IPC 写回失败：resume_append 合并动作必须回滚到 MergeQueued。
        dispatch.on_reply_write_failed("driver/next", &merge_reply);

        assert_eq!(
            crate::persist::read_board(&state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::MergeQueued
        );
        assert!(journal.read_attempt().unwrap().is_none());
    }

    /// 解析器与状态枚举的对外一致性契约：clap 的动词表必须与 `USAGE` 逐字一致，
    /// 且每个 `CardState` 的 CLI 标签都是合法的 snake_case。`USAGE` 是文档与
    /// `usage_verbs()` 的唯一真相，clap 是解析的唯一真相，两边各写一份迟早漂移。
    #[test]
    fn cli_subcommands_and_state_labels_match_their_contracts() {
        use clap::CommandFactory;
        use yi_agent_kanban_core::card::CardState;

        let mut clap_verbs: Vec<String> = KanbanCli::command()
            .get_subcommands()
            .map(|command| command.get_name().to_string())
            .collect();
        clap_verbs.sort();
        let mut usage: Vec<String> = usage_verbs();
        usage.sort();
        assert_eq!(
            clap_verbs, usage,
            "KanbanCli subcommands drifted from USAGE"
        );
        assert!(usage.len() > 10, "sanity: parsed verbs = {usage:?}");

        // 状态标签是用户可见的 snake_case 词表：精确拼写、不重复、非空、全部
        // snake_case（`Debug` + `to_lowercase` 会把多词状态拼成 `awaitingmerge`）。
        let pairs = [
            (CardState::PreQueued, "pre_queued"),
            (CardState::Queued, "queued"),
            (CardState::Running, "running"),
            (CardState::NeedsYou, "needs_you"),
            (CardState::AwaitingMerge, "awaiting_merge"),
            (CardState::MergeQueued, "merge_queued"),
            (CardState::Failed, "failed"),
            (CardState::Done, "done"),
            (CardState::Cancelled, "cancelled"),
        ];
        let mut labels: Vec<&str> = Vec::new();
        for (state, expected) in pairs {
            let label = card_state_label(state);
            assert_eq!(label, expected, "state label for {state:?}");
            labels.push(label);
        }
        let mut unique = labels.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), labels.len(), "state labels must be unique");
        for label in labels {
            assert_eq!(
                label,
                label.to_ascii_lowercase(),
                "state label must be lowercase snake_case: {label}"
            );
            assert!(
                !label.contains(' '),
                "state label must not contain spaces: {label}"
            );
        }
    }
}
