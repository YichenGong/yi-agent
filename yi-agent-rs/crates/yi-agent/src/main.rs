//! yi-agent CLI 入口。

mod build_info;
mod config;
mod control_commands;
mod flags_cmd;
mod kanban_host;
mod onboarding_prompt;
mod resume;
mod schedule_intent;
mod session_store;
mod side_driver;
mod tracing_init;
mod tui;
mod turn_log;
mod web;

#[cfg(test)]
mod control_commands_tests;

use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use yi_agent_core::Provider;
// Headless 模式的工具 + system prompt 构建结果。类型来自共享 crate
// (`ToolSetup` 的字段都是 `pub`),`build_headless_root_tools` 直接用
// `HeadlessSetup { tools, catalog, system_prompt, mcp, process_manager }`
// 字面量构造仍然成立。
use yi_agent_runtime::bootstrap::ToolSetup as HeadlessSetup;

use crate::config::{
    AgentAction, Cli, Command, DaemonAction, FlagsAction, PairAction, ScheduleAction,
};

fn main() -> Result<()> {
    let cli = Cli::parse();

    // The kanban board CLI is dispatched *here*, before anything else touches the
    // process: no flag build-info, no tracing.
    //
    // Why this early: its stdout is a machine contract. `yi-agent kanban manifest`
    // must emit one parseable JSON object, and `workdir` one path — a single
    // tracing or warning line on stdout breaks the host that consumes it. Its
    // stderr (usage text, diagnostics) is likewise the board's own.
    //
    // `as_ref` + `clone`: `args` is a `Vec<String>`, so destructuring the `Option`
    // by value here would move `cli.command` and the later `cli.command` uses
    // below would not compile. One clone at process start is cheap and obvious.
    if let Some(Command::Kanban { args }) = cli.command.as_ref() {
        // Global flags that appear *before* the subcommand (`yi-agent --debug kanban
        // list`) are parsed into `Cli` and then deliberately NOT forwarded: the board
        // owns its own verbosity and has no use for `--provider`/`--yolo`/`--debug`.
        // They are silently ignored rather than rejected — erroring would break the
        // natural `alias yk='yi-agent --debug kanban'` case for no benefit.
        //
        // `main` returns `Result<()>`; the board's contract is an exit *code*
        // (0 / 1 / 2), so this is the one place the process exits by code.
        let code = yi_agent_kanban_runner::cli::run_from_args(args.clone());
        std::process::exit(code);
    }

    // 开关的构建类型硬闸读的是本 crate `build.rs` 注入的值；别的 crate 读不到
    // `rustc-env`，所以必须在这里显式注入一次。
    yi_agent_flags::set_build_info(build_info::BUILD_KIND, build_info::VERSION);

    // Completion scripts are pure stdout. Skip tracing for them so no log or
    // warning line can ever pollute the script a user redirects into their
    // shell config.
    let _trace_guard = if matches!(cli.command, Some(Command::Completions { .. })) {
        None
    } else {
        Some(tracing_init::init(cli.debug))
    };

    // `kanban-host` 在这里分派，**在** `set_build_info` 与 tracing 初始化之后。
    // 两点都不能省：它跑的是与桌面端同一套驱动引擎，开关的构建类型必须一致
    // （否则 dev 构建里被门控的功能会在后台静默关闭）；它的 stdout/stderr 已被
    // `spawn_kanban_host_detached` 接到 /dev/null，文件日志是它**唯一**的诊断
    // 出口，少了 tracing 初始化和后面那些 `tracing::warn!` 就全是空操作。
    //
    // 位置也受所有权约束：这里必须用 `as_ref()` 借用 `project`，因为下面的
    // `match cli.command` 会按值移走 `command`，而 `Cli` 没有实现 `Clone`。
    if let Some(Command::KanbanHost { project }) = cli.command.as_ref() {
        return kanban_host::run_kanban_host(&cli, project);
    }

    match cli.command {
        Some(Command::Web {
            ref host,
            port,
            ref dist,
            open,
        }) => {
            let opts = web::WebServeOptions {
                host: host.clone(),
                port,
                dist: dist.clone(),
                open,
            };
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                // 唯一 `.env`：全局 `~/.yi-agent/.env`，无 HOME 时退回本地 `.yi-agent/.env`。
                let env_path = config::resolve_global_env_path()
                    .unwrap_or_else(|| std::path::PathBuf::from(".yi-agent").join(".env"));
                // 与 `run_agent` 同一迁移：web 也是用户面向入口。
                let migration = yi_agent_runtime::migrate::migrate_model_keys(
                    &env_path,
                    &yi_agent_runtime::models::models_path(),
                );
                yi_agent_runtime::migrate::log_outcome(&migration, &env_path);
                let outcome = yi_agent_runtime::migrate::migrate_env_settings(
                    &env_path,
                    &yi_agent_runtime::settings::settings_path(),
                    &yi_agent_tools::websearch_path(),
                );
                yi_agent_runtime::migrate::log_env_settings_outcome(&outcome, &env_path);
                web::serve(cli, opts).await
            })
        }
        Some(Command::Run {
            ref prompt,
            json,
            stdin,
            naked,
            subagents,
            ref resume,
        }) => {
            let prompt = prompt.clone();
            let resume = resume.clone();
            run_headless(cli, prompt, json, stdin, naked, subagents, resume)
        }
        Some(Command::Daemon { action }) => control_daemon(&cli, action),
        Some(Command::Agents { ref project, all }) => control_agents(&cli, project.clone(), all),
        Some(Command::Agent { ref action }) => control_agent(&cli, action.clone()),
        Some(Command::Schedule { ref action }) => control_schedule(&cli, action),
        Some(Command::AppServer { .. }) => run_app_server(cli),
        Some(Command::Completions { shell }) => print_completion(shell),
        // Dispatched before tracing init; the compiler cannot know that arm is dead.
        Some(Command::Kanban { .. }) => unreachable!("handled before tracing init"),
        Some(Command::KanbanHost { .. }) => unreachable!("handled above, after tracing init"),
        Some(Command::Pair { ref action }) => run_pair(action),
        Some(Command::Flags { ref action }) => run_flags(action),
        Some(Command::Resume {
            ref thread_id,
            last,
            ref prompt,
        }) => {
            // `resume --last "x"` 的 positional 被 clap 绑到 thread_id 上，
            // 但语义上它是提示词。clap 表达不了这种条件语义，在这里换位。
            let positional = thread_id.clone();
            let trailing = prompt.clone();
            let (spec, prompt) = if last {
                (None, positional.or(trailing))
            } else {
                (positional, trailing)
            };
            run_resume(cli, spec, last, prompt)
        }
        Some(Command::Threads) => run_threads(&cli),
        Some(Command::Fork {
            ref thread_id,
            ref prompt,
        }) => {
            let spec = thread_id.clone();
            let prompt = prompt.clone();
            run_fork(cli, spec, prompt)
        }
        None => run_agent(cli),
    }
}

/// 解析 `--listen`。支持 stdio、ws,以及 `relay://` 长写法的中继出站模式。
#[derive(Debug)]
enum Listen {
    Stdio,
    Ws(std::net::SocketAddr),
    /// 中继出站模式:值是中继的电脑侧端点(裸 `wss://…/connect?session=…`)。
    Relay(String),
}

fn parse_listen(listen: &str) -> Result<Listen> {
    if listen == "stdio://" {
        return Ok(Listen::Stdio);
    }
    if let Some(rest) = listen.strip_prefix("ws://") {
        let addr: std::net::SocketAddr = rest
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid ws address `{rest}`: {e}"))?;
        return Ok(Listen::Ws(addr));
    }
    if let Some(rest) = listen.strip_prefix("relay://") {
        if rest.is_empty() {
            anyhow::bail!("`relay://` needs a ws/wss endpoint after it");
        }
        // 中继端点必须是 ws/wss;提前拒绝 http 之类,避免把错误推迟到连接时。
        if !rest.starts_with("ws://") && !rest.starts_with("wss://") {
            anyhow::bail!("relay endpoint must start with ws:// or wss://, got `{rest}`");
        }
        return Ok(Listen::Relay(rest.to_string()));
    }
    anyhow::bail!(
        "unsupported app-server transport `{listen}`: expected `stdio://`, \
         `ws://host:port`, or `relay://wss://host/connect?session=<id>`"
    )
}

/// `app-server` 的实际传输形态。由 [`app_server_mode`] 从 `--listen`/`--relay`
/// 两个参数**纯粹地**推导出来,便于单测——不需要真的起 server 或建运行时。
#[derive(Debug)]
enum AppServerMode {
    /// 仅 stdio(桌面 GUI 侧车,今日默认)。
    Stdio,
    /// 仅直连 ws(监听 `host:port`,入站需配对 token)。
    Ws(std::net::SocketAddr),
    /// 仅中继:本地回环 ws + 出站中继客户端,没有 stdio 客户端。
    /// 来自 `--listen relay://<url>`(旧 `--relay` 的语义)。
    PureRelay(String),
    /// stdio 与中继**合一**:同一 `serve()` 同时服务桌面 stdio 与经中继接入的手机。
    /// 来自 `--relay <url>`(spec §6 的行为变更)。
    StdioWithRelay(String),
}

/// 把 `--listen` / `--relay` 映射到 [`AppServerMode`]。纯函数,无副作用。
///
/// 规则(spec §6):
/// - `--relay <url>` 且 `--listen` 缺省或为 `stdio://` → `StdioWithRelay`。
///   **这是行为变更**:改动前 `--relay` 独自出现表示「纯中继」。
/// - `--listen relay://<url>` → `PureRelay`(纯中继的现存写法,行为不变);
///   此时若同时给了 `--relay`,仍按改动前「`--relay` 优先」处理。
/// - `--relay <url>` 与 `--listen ws://…` 同时给出:该组合在改动前即「`--relay`
///   优先、走纯中继」,故**保留**原行为,不发明新语义。
/// - `--listen ws://host:port`(无 `--relay`)→ `Ws`。
/// - `--listen stdio://`(无 `--relay`)→ `Stdio`。
fn app_server_mode(cli: &Cli) -> Result<AppServerMode> {
    let Some(Command::AppServer { listen, relay }) = cli.command.as_ref() else {
        anyhow::bail!("internal: app_server_mode is only defined for `app-server`");
    };
    match relay.as_deref() {
        // `--relay` 的值必须与 `--listen relay://<url>` 里的 url 同形(ws/wss
        // 前缀、非空);改动前 `--relay` 也是经 `parse_listen` 校验的,这里保持
        // 同样的「启动即拒」而不是把错误推迟到连接时。
        Some(url) => {
            let url = relay_endpoint(url)?;
            match parse_listen(listen)? {
                // stdio(缺省或显式 `stdio://`):两路合一。
                Listen::Stdio => Ok(AppServerMode::StdioWithRelay(url)),
                // `--relay` 优先,与改动前一致:`--listen` 是 ws 还是 relay:// 都
                // 落回纯中继。relay:// 分支不额外用 listen 里的 url——`--relay` 赢。
                Listen::Ws(_) | Listen::Relay(_) => Ok(AppServerMode::PureRelay(url)),
            }
        }
        None => match parse_listen(listen)? {
            Listen::Stdio => Ok(AppServerMode::Stdio),
            Listen::Ws(addr) => Ok(AppServerMode::Ws(addr)),
            Listen::Relay(url) => Ok(AppServerMode::PureRelay(url)),
        },
    }
}

/// 校验 `--relay <url>` 的值并返回裸的中继端点。
///
/// 复用 `parse_listen` 的 `relay://` 校验,使 `--relay` 与 `--listen relay://`
/// 接受完全相同的形状(ws/wss 前缀、非空)。
fn relay_endpoint(url: &str) -> Result<String> {
    match parse_listen(&format!("relay://{url}"))? {
        Listen::Relay(endpoint) => Ok(endpoint),
        Listen::Stdio | Listen::Ws(_) => {
            unreachable!("a `relay://` prefix can only parse to Listen::Relay")
        }
    }
}

fn relay_parts(relay_url: &str) -> Result<(String, String)> {
    yi_agent_relay::parse_relay_parts(relay_url)
}

/// Emit a clap-generated shell completion script for `shell` on stdout.
///
/// The registered name is the binary name the script completes, not the clap
/// `name` attribute, so `yi-agent <TAB>` is what a shell expands.
fn print_completion(shell: clap_complete::Shell) -> Result<()> {
    let mut command = <Cli as clap::CommandFactory>::command();
    clap_complete::generate(shell, &mut command, "yi-agent", &mut std::io::stdout());
    Ok(())
}

/// Pairing helpers, sharing the same `pairing.json` + `devices.json` as the
/// app-server. A code minted here is redeemable by a `--relay`/`ws://`
/// app-server on the same machine (both read the same files).
fn run_pair(action: &PairAction) -> Result<()> {
    use yi_agent_app_server::device_store::{DeviceStore, default_path as devices_path};
    use yi_agent_app_server::pairing::PairingState;

    let pairing = PairingState::new(DeviceStore::new(devices_path()));
    match action {
        PairAction::Code { relay } => {
            let code = pairing.create_code();
            print!(
                "{}",
                format_pair_code_with_qr(&code.code, code.expires_in, relay.as_deref())
            );
        }
        PairAction::List => {
            let devices = pairing.store().list();
            print!("{}", format_device_list(&devices));
        }
        PairAction::Revoke { device_id } => {
            let removed = pairing
                .revoke(device_id)
                .map_err(|e| anyhow::anyhow!("failed to revoke device: {e:?}"))?;
            println!("{}", format_revoke_result(device_id, removed));
        }
    }
    Ok(())
}

/// 功能开关的 CLI 入口。写入失败（如未注册的名字）返回 exit 1。
fn run_flags(action: &FlagsAction) -> Result<()> {
    let code = match action {
        FlagsAction::List => flags_cmd::run_list()?,
        FlagsAction::Set { name, value } => {
            let enabled = match value.as_str() {
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                other => {
                    eprintln!("error: expected on|off, got `{other}`");
                    std::process::exit(1);
                }
            };
            flags_cmd::run_set(name, enabled)?
        }
        FlagsAction::Status { name } => flags_cmd::run_status(name)?,
    };
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// `ABCD-EFGH` + `(valid 300s)` — pure so it can be unit-tested.
fn format_pair_code(code: &str, expires_in: u64) -> String {
    format!("{code} (valid {expires_in}s)")
}

/// 文本码，外加（给了 `relay` 时）一个 Unicode 二维码。纯函数，便于单测。
fn format_pair_code_with_qr(code: &str, expires_in: u64, relay: Option<&str>) -> String {
    let mut out = format!("{}\n", format_pair_code(code, expires_in));
    if let Some(relay) = relay {
        let uri = yi_agent_app_server::pair_uri::build_pair_uri(relay, code);
        if let Ok(qr) = qrcode::QrCode::new(uri.as_bytes()) {
            let art = qr
                .render::<qrcode::render::unicode::Dense1x2>()
                .quiet_zone(true)
                .build();
            out.push_str(&art);
            out.push('\n');
        }
    }
    out
}

/// One device per line: `id  name  scope  created`. Pure for testing.
fn format_device_list(devices: &[yi_agent_app_server::device_store::Device]) -> String {
    if devices.is_empty() {
        return "no paired devices\n".to_string();
    }
    let mut out = String::new();
    for d in devices {
        out.push_str(&format!(
            "{}  {}  {:?}  {}\n",
            d.id, d.name, d.scope, d.created_at
        ));
    }
    out
}

fn format_revoke_result(device_id: &str, removed: bool) -> String {
    if removed {
        format!("revoked {device_id}")
    } else {
        format!("no such device: {device_id}")
    }
}

/// `app-server` 退出时等待 Tokio runtime 阻塞池收尾的上限。
/// `tokio::io::stdin()` 内部依赖 `spawn_blocking` 阻塞在 `read(0)` 上；
/// 默认 `Runtime::drop` 会无限等待，必须用 `shutdown_timeout` 兜底，
/// 确保桌面端监督循环能在数秒内拉起新 sidecar。
const APP_SERVER_RUNTIME_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

fn shutdown_app_server_runtime(rt: tokio::runtime::Runtime, timeout: std::time::Duration) {
    rt.shutdown_timeout(timeout);
}

/// Run the JSON-RPC 2.0 app-server over stdio for the desktop GUI sidecar, over
/// `ws://` for network clients, or as a merged stdio + relay session.
///
/// Which of these happens is decided by [`app_server_mode`], a pure function of
/// `--listen`/`--relay`, so the dispatch is unit-testable without a live server.
///
/// For stdio, stdout is the protocol channel and must stay free of log lines;
/// tracing writes to a file (and to stderr only when `YI_LOG` is set).
fn run_app_server(cli: Cli) -> Result<()> {
    let mode = app_server_mode(&cli)?;
    // Resolve the binding here, before any cwd drift: the settings path must be a
    // stable absolute path, and every session this process creates shares this
    // one source so a save is visible to all of them at once.
    let (config, settings_binding) = config::load_lenient_with_binding(&cli)?;
    let rt = tokio::runtime::Runtime::new()?;
    let res = match mode {
        AppServerMode::Stdio => rt.block_on(yi_agent_app_server::run_with_binding(
            tokio::io::stdin(),
            tokio::io::stdout(),
            config,
            Some(settings_binding),
        )),
        AppServerMode::Ws(addr) => rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind(addr).await?;
            let bound = listener.local_addr()?;
            if !bound.ip().is_loopback() {
                eprintln!(
                    "warning: ws app-server is bound to {bound}; every client must now \
                     authenticate with a paired device token (rejected with ws close 4401)"
                );
            }
            let workspaces =
                std::sync::Arc::new(yi_agent_app_server::workspace_index::WorkspaceIndex::new(
                    yi_agent_app_server::workspace_index::default_path(),
                ));
            // 与桌面 stdio 同一张设备表:手机在桌面 `pair/create` 铸出的码兑现
            // 出的 token,必须能被这台 ws server 认证。用 `default_path()` 让二者
            // 进程内/跨进程都读同一份 `~/.yi-agent/devices.json`。
            let pairing = std::sync::Arc::new(yi_agent_app_server::pairing::PairingState::new(
                yi_agent_app_server::device_store::DeviceStore::new(
                    yi_agent_app_server::device_store::default_path(),
                ),
            ));
            yi_agent_app_server::ws::serve_ws_with_binding(
                listener,
                config,
                workspaces,
                pairing,
                Some(settings_binding),
            )
            .await
        }),
        AppServerMode::PureRelay(url) => rt.block_on(run_relay_mode(config, url, settings_binding)),
        // stdio 与中继共用一个 serve():桌面 stdout/stdin 照旧,手机经中继接入。
        AppServerMode::StdioWithRelay(url) => {
            rt.block_on(yi_agent_app_server::serve_stdio_with_relay_and_binding(
                tokio::io::stdin(),
                tokio::io::stdout(),
                config,
                url,
                Some(settings_binding),
            ))
        }
    };
    shutdown_app_server_runtime(rt, APP_SERVER_RUNTIME_SHUTDOWN_TIMEOUT);
    res
}

/// 中继出站模式:本地起一个只监听环回的 ws app-server,再把它与中继桥起来。
///
/// 电脑侧**不开放入站端口**:本地 listener 绑在 `127.0.0.1:0`(仅本机可达),
/// 中继客户端作为 ws 客户端出站连它,因此网络路径上没有新增暴露面。
///
/// 本地 app-server 仍是「无 token 即 4401」:这里用与它**共享**的 `PairingState`
/// 取一枚本机设备 token(等价于本机走一次正常配对,`seed_local_device`),交给
/// 中继客户端连接本地 ws。**不**把本地 ws 改成免认证——那会削弱「准入即认证」
/// 的不变量。`seed_local_device` 按名字幂等,故重启复用同一台设备、不重复落表。
async fn run_relay_mode(
    config: yi_agent_runtime::config::RuntimeConfig,
    url: String,
    binding: yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding,
) -> Result<()> {
    let (relay_url, session) = relay_parts(&url)?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let workspaces =
        std::sync::Arc::new(yi_agent_app_server::workspace_index::WorkspaceIndex::new(
            yi_agent_app_server::workspace_index::default_path(),
        ));
    let pairing = std::sync::Arc::new(yi_agent_app_server::pairing::PairingState::new(
        yi_agent_app_server::device_store::DeviceStore::new(
            yi_agent_app_server::device_store::default_path(),
        ),
    ));
    // 本机中继桥的凭据:取一台 Control 设备(与 spec §5.4「新配对设备默认
    // control」一致),i.e. 桌面为「中继桥」这个本机客户端发的一张设备卡。按名字
    // 幂等:同名已铸过即复用同一张卡,不会被每次启动重复发放。
    let local_token = pairing.seed_local_device("relay-bridge");

    let serve_pairing = std::sync::Arc::clone(&pairing);
    tokio::spawn(async move {
        if let Err(e) = yi_agent_app_server::ws::serve_ws_with_binding(
            listener,
            config,
            workspaces,
            serve_pairing,
            Some(binding),
        )
        .await
        {
            eprintln!("local app-server for relay stopped: {e}");
        }
    });

    let relay_url = url::Url::parse(&relay_url)
        .map_err(|e| anyhow::anyhow!("invalid relay url `{relay_url}`: {e}"))?;
    let app_server_ws = url::Url::parse(&format!("ws://{addr}/ws")).expect("loopback ws url");
    eprintln!("relaying via {relay_url} (session {session}); local app-server on {addr}");

    yi_agent_relay::run_client(relay_url, app_server_ws, session, local_token).await
}

fn control_agents(cli: &Cli, project: Option<std::path::PathBuf>, all: bool) -> Result<()> {
    if project.is_some() {
        anyhow::bail!("project filtering is not available from this daemon version")
    }
    let workdir = config::resolve_workdir(cli)?;
    let socket = yi_agent_store::ipc::socket_path_for(&runtime_directory_for(&workdir))?;
    let mut subscription = yi_agent_store::ipc::subscribe(&socket, 0).map_err(|error| {
        anyhow::anyhow!("runtime daemon is unavailable; run `yi-agent daemon start`: {error}")
    })?;
    let yi_agent_store::ipc::IpcResponse::Subscription(snapshot) = subscription.next_response()?
    else {
        anyhow::bail!("runtime daemon returned an invalid task snapshot")
    };
    for task in snapshot
        .tasks
        .into_iter()
        .filter(|task| all || !matches!(task.state.as_str(), "completed" | "cancelled" | "failed"))
    {
        println!("{} {}", task.task_id, task.state);
    }
    Ok(())
}

/// Maps an IPC failure onto the CLI's diagnostic.
///
/// Kept as two arms on purpose: a transport failure means the daemon is not
/// there, while a rejection means it answered and said no. Reporting the second
/// as "unavailable" would tell the user to restart a healthy daemon.
fn daemon_control_error(action: &str, error: yi_agent_store::ipc::IpcError) -> anyhow::Error {
    match &error {
        yi_agent_store::ipc::IpcError::Remote { .. } => {
            anyhow::anyhow!("runtime daemon rejected {action}: {error}")
        }
        _ => anyhow::anyhow!("runtime daemon is unavailable; run `yi-agent daemon start`: {error}"),
    }
}

/// [`daemon_control_error`] for `yi-agent daemon status|stop`.
///
/// Those two commands predate the "run `yi-agent daemon start`" hint and their
/// transport line never carried it, so they keep one of their own rather than
/// having the hint appended to output nobody asked to change.
///
/// No rejection arm: its only caller sends through
/// [`DaemonClient::send`](yi_agent_store::ipc::DaemonClient::send), which hands
/// back an `Error` frame as `Ok(IpcResponse::Error { .. })` rather than
/// `Err(IpcError::Remote)`. Rejections are therefore recognised and formatted
/// at that call site, and by the time this is reached the failure can only be a
/// transport one.
fn daemon_lifecycle_error(error: yi_agent_store::ipc::IpcError) -> anyhow::Error {
    anyhow::anyhow!("runtime daemon is unavailable: {error}")
}

fn control_agent(cli: &Cli, action: AgentAction) -> Result<()> {
    let workdir = config::resolve_workdir(cli)?;
    let socket = yi_agent_store::ipc::socket_path_for(&runtime_directory_for(&workdir))?;
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket);
    let reject_request =
        |error: yi_agent_store::ipc::IpcError| daemon_control_error("request", error);
    match action {
        AgentAction::Show { task_id } => {
            let detail = client.inspect_task(&task_id).map_err(reject_request)?;
            println!("{} {}", detail.task_id, detail.state);
            Ok(())
        }
        AgentAction::Events { task_id, follow } => {
            if follow {
                return follow_task_events(&client, task_id);
            }
            let events = client.read_events(&task_id, None).map_err(reject_request)?;
            for event in events {
                println!("{}", task_event_line(&event));
            }
            Ok(())
        }
        AgentAction::Mailbox { task_id } => {
            let messages = client.read_mailbox(&task_id).map_err(reject_request)?;
            for message in messages {
                println!(
                    "{} {} {} {}",
                    message.message_id, message.kind, message.priority, message.payload_json
                );
            }
            Ok(())
        }
        AgentAction::Diff { task_id } => {
            let diff = client.read_diff(&task_id).map_err(reject_request)?;
            println!("{} {}", diff.task_id, diff.delivery_json);
            if let Some(diff) = diff.diff {
                println!("{diff}");
            }
            Ok(())
        }
        AgentAction::Message { task_id, text, .. } => client
            .send_user_message(&task_id, &text)
            .map_err(reject_request),
        AgentAction::Cancel {
            task_id,
            recursive,
            yes,
            confirmation,
        } => {
            if !yes {
                return show_cancel_preview(&client, task_id, recursive);
            }
            let confirmation_token = confirmation.ok_or_else(|| {
                anyhow::anyhow!(
                    "cancel confirmation token is required; rerun without --yes to create a preview"
                )
            })?;
            client
                .confirm_cancel(&task_id, recursive, &confirmation_token)
                .map_err(reject_request)
        }
        AgentAction::Pause { task_id } => client.pause_task(&task_id).map_err(reject_request),
        AgentAction::Resume { task_id } => client.resume_task(&task_id).map_err(reject_request),
        AgentAction::Retry { task_id } => client.retry_task(&task_id).map_err(reject_request),
        other => {
            anyhow::bail!("agent control `{other:?}` is not yet supported by this daemon version")
        }
    }
}

fn show_cancel_preview(
    client: &yi_agent_store::ipc::DaemonClient,
    task_id: String,
    recursive: bool,
) -> Result<()> {
    let preview = client
        .preview_cancel(&task_id, recursive)
        .map_err(|error| daemon_control_error("cancel preview", error))?;
    println!("affected tasks: {}", preview.task_ids.join(", "));
    println!(
        "rerun with --yes --confirmation {} within {}s",
        preview.confirmation_token, preview.expires_in_secs
    );
    Ok(())
}

fn follow_task_events(client: &yi_agent_store::ipc::DaemonClient, task_id: String) -> Result<()> {
    let mut subscription = client
        .subscribe_events(
            0,
            yi_agent_store::ipc::SubscriptionFilters {
                task_ids: vec![task_id],
                kinds: Vec::new(),
            },
        )
        .map_err(|error| daemon_control_error("event subscription", error))?;

    loop {
        match subscription.next_response()? {
            yi_agent_store::ipc::IpcResponse::Subscription(snapshot) => {
                for event in snapshot.events {
                    println!("{}", task_event_line(&event));
                }
            }
            yi_agent_store::ipc::IpcResponse::Event(event) => {
                println!("{}", task_event_line(&event));
            }
            yi_agent_store::ipc::IpcResponse::ResyncRequired => {
                anyhow::bail!(
                    "daemon event stream requires resync; rerun `yi-agent agent events --follow`"
                )
            }
            other => {
                if let Some(rejection) = yi_agent_store::ipc::remote_error(&other) {
                    anyhow::bail!("runtime daemon rejected event subscription: {rejection}");
                }
                anyhow::bail!("unexpected runtime event subscription response: {other:?}")
            }
        }
    }
}

fn task_event_line(event: &yi_agent_store::ipc::IpcEvent) -> String {
    format!("{} {} {}", event.event_id, event.kind, event.payload_json)
}

fn control_schedule(cli: &Cli, action: &ScheduleAction) -> Result<()> {
    let ScheduleAction::Add { request, confirm } = action;
    // 与 TUI / `run` 同一条解析链：宽松加载，再让清单的默认条目补上
    // provider/model/key。以前这里用严格加载器，于是「模型只在 models.json」
    // 的机器上 `schedule add` 直接报 `API key required`——那是加载器的错，
    // 不是用户的配置错。
    let config = config::load_lenient(cli)?;
    let catalog = yi_agent_runtime::models::load_catalog();
    let config = yi_agent_runtime::models::resolve_effective(&config, &catalog, None);
    // 宽松加载器不再因缺 key 报错，所以「未配置」必须在这里显式说清楚。
    // 不能省：省掉的话空 key 会一路传到 provider，变成一句更难懂的 401。
    if let Some(line) = unconfigured_guidance(yi_agent_runtime::models::is_usable(&config)) {
        anyhow::bail!("{line}");
    }
    let provider = yi_agent_runtime::bootstrap::build_provider(&config)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let preview = runtime.block_on(
        schedule_intent::ScheduleIntentParser::new(provider, config.model).preview(request),
    )?;
    if !*confirm {
        println!(
            "Schedule preview (not saved): {} -> {}\nRun again with --confirm to create it.",
            preview.definition.cron, preview.definition.objective
        );
        return Ok(());
    }
    let socket = yi_agent_store::ipc::socket_path_for(&runtime_directory_for(&config.workdir))?;
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket);
    // `CreateSchedule` has no typed method on `DaemonClient`: it is the CLI's
    // only caller, so a dedicated one would be a one-use wrapper. It still goes
    // through `send` on the client, which keeps `reply_budget`, and the
    // rejection is read with the same `remote_error` the typed methods use.
    let response = client.send(yi_agent_store::ipc::IpcRequest::CreateSchedule {
        cron: preview.definition.cron,
        objective: preview.definition.objective,
    })?;
    match response {
        yi_agent_store::ipc::IpcResponse::ScheduleCreated { schedule_id } => {
            println!("schedule created: {schedule_id}");
        }
        other => {
            if let Some(rejection) = yi_agent_store::ipc::remote_error(&other) {
                anyhow::bail!("runtime daemon rejected schedule: {rejection}");
            }
            anyhow::bail!("unexpected runtime daemon response: {other:?}");
        }
    }
    Ok(())
}

/// 停止句柄：置位后循环退出并 `stop_all`，用于测试与 daemon 退出时的回收。
/// `daemon start` 等待后端应答的总预算。
///
/// 原先是 50 次 × 10ms = 500ms。这个值只在轻载机器上够用：`just ci` 里全量
/// nextest 会同时拉起上千个测试与多个进程，`daemon serve` 光是走到监听就
/// 可能超过 500ms，于是 `daemon start` 报"未就绪"、测试判红，而 daemon 其实
/// 几百毫秒后就会正常起来。**这是测试环境暴露出来的真实缺陷**，不是测试写得
/// 太急：给后端启动留的预算必须覆盖真实负载，且失败原因要能区分。
///
/// 15s 的取舍：正常情况仍会在几十毫秒内返回（每 10ms 轮询一次），只有真的
/// 卡住才走满；同时远小于 nextest 的 slow-timeout，不会把慢测试变成超时。
const DAEMON_READY_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

/// 轮询间隔。
const DAEMON_READY_POLL: std::time::Duration = std::time::Duration::from_millis(10);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DaemonReady {
    /// 后端已应答。
    Ready,
    /// 子进程在我们放弃等待之前就退出了。
    ///
    /// 与 `TimedOut` 分开，因为两种情况的下一步完全不同：退出通常是配置或
    /// 端口冲突（重试无用，需要看它为什么死），超时则可能只是慢。
    Exited(String),
    /// 预算耗尽但子进程还活着。
    TimedOut,
}

/// 等待后端就绪。
///
/// `probe` 返回是否已应答；`reaped` 在子进程已退出时返回它的状态。
/// 两个闭包注入进来是为了能测"退出早于就绪"和"超时"，而不必真的起进程。
///
/// # 为什么每轮先 probe 再看 reaped
///
/// 后端可能在发出最后一个应答后立刻退出（例如被人 kill）。先 probe 能把这
/// 次已经成立的应答算成功；反过来先看 reaped 会把它误报成失败。
pub(crate) fn wait_for_daemon(
    mut probe: impl FnMut() -> bool,
    mut reaped: impl FnMut() -> Option<std::process::ExitStatus>,
    budget: std::time::Duration,
    mut sleep: impl FnMut(std::time::Duration),
) -> DaemonReady {
    let deadline = std::time::Instant::now() + budget;
    loop {
        if probe() {
            return DaemonReady::Ready;
        }
        if let Some(status) = reaped() {
            return DaemonReady::Exited(status.to_string());
        }
        if std::time::Instant::now() >= deadline {
            return DaemonReady::TimedOut;
        }
        sleep(DAEMON_READY_POLL);
    }
}

/// 一个 daemon 是否就站在那个 socket 上。
///
/// 语义刻意与旧的 `send_request(Status).is_ok()` 逐字一致：**只要读回一帧就算
/// 在**，哪怕那帧是 `Error`/`UnsupportedProtocol`。这正是
/// [`DaemonClient::answers`] 的契约，与 `probe_status` 不同：后者把这两种帧当
/// 成失败（它问的是"能读状态吗"，不是"有人应答吗"）。两处探针都只需要"有人
/// 在"这一层：一个卡在坏仓库上的 daemon 仍会对 `Status` 回 `Error(internal)`，
/// 旧代码据此判"已经在跑"并直接报错退出；若改用 `probe_status` 会判"没在跑"，
/// 去拉起第二个 daemon，白等一轮锁竞争。
///
/// 预算仍是 `reply_budget(Status)`（30s），并覆盖 connect / write / read ——
/// 旧的 `send_request` 只在 `read` 上设了超时。
fn daemon_answers(socket: &std::path::Path) -> bool {
    yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf()).answers(
        &yi_agent_store::deadline::Deadline::after(yi_agent_store::ipc::reply_budget(
            &yi_agent_store::ipc::IpcRequest::Status,
        )),
    )
}

pub(crate) fn control_daemon(cli: &Cli, action: DaemonAction) -> Result<()> {
    let workdir = config::resolve_workdir(cli)?;
    let runtime_dir = runtime_directory_for(&workdir);
    let runtime = yi_agent_store::ipc::socket_path_for(&runtime_dir)?;
    let database = runtime_database_path(&runtime_dir);
    match action {
        DaemonAction::Start => {
            if daemon_answers(&runtime) {
                anyhow::bail!("runtime daemon is already running")
            }
            // A manually started daemon creates the same project-local state
            // root the embedded runtimes do, so it must self-ignore it too.
            ignore_project_local_runtime_state(&workdir);
            let mut command = std::process::Command::new(std::env::current_exe()?);
            command
                .args(["daemon", "serve"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .current_dir(&workdir);
            let mut child =
                yi_agent_paths::process_util::spawn_new_process_group_no_window(&mut command)?;
            match wait_for_daemon(
                || daemon_answers(&runtime),
                || child.try_wait().ok().flatten(),
                DAEMON_READY_BUDGET,
                std::thread::sleep,
            ) {
                DaemonReady::Ready => {
                    println!("daemon started");
                    Ok(())
                }
                DaemonReady::Exited(status) => {
                    anyhow::bail!("daemon exited before it became ready ({status})")
                }
                DaemonReady::TimedOut => anyhow::bail!(
                    "daemon process did not become ready within {}ms",
                    DAEMON_READY_BUDGET.as_millis()
                ),
            }
        }
        DaemonAction::Serve => {
            // `daemon start` spawns this subcommand detached; a directly
            // invoked `serve` must record the same self-ignore so the project
            // state it creates never dirties the checkout.
            ignore_project_local_runtime_state(&workdir);
            // The daemon is a standard thread plus intermittent
            // `runtime.block_on` calls, so nothing polls the settings file on
            // its own. Without this lease a save made by another process (the
            // settings page, another sidecar) would not reach the queued
            // residents until a restart.
            let mut settings_lease = observe_live_settings_for_daemon(cli);
            let daemon = yi_agent_store::ipc::Daemon::start_with_factory(
                &runtime_dir,
                &database,
                build_daemon_worker_factory(
                    cli,
                    yi_agent_store::ipc::socket_path_for(&runtime_dir)?,
                )?,
            )
            .map_err(|error| anyhow::anyhow!("could not start runtime daemon: {error}"))?;
            // `daemon start` detaches this subcommand with its stderr on
            // `/dev/null`, but a directly invoked `serve` owns the terminal and
            // so keeps the historical line.
            let supervisor = yi_agent_runtime::supervise::serve(&workdir, &runtime_dir);
            report_reclaimed_orphans_to_stderr(daemon.reclaimed_orphans());
            // The console daemon is a console process: on Windows, Ctrl+C,
            // console close, logoff and shutdown would otherwise terminate it
            // without a graceful stop. Route those events to the daemon's
            // existing IPC `Stop` request.
            #[cfg(windows)]
            console_ctrl::install(Some(runtime.clone()));
            let result = daemon
                .wait()
                .map_err(|error| anyhow::anyhow!("runtime daemon failed: {error}"));
            supervisor.stop();
            // 同步退出路径：这里没有 reactor，用阻塞版等观察线程真的结束，
            // 而不是把「线程停了」变成退出时的猜测。
            if let Some(lease) = settings_lease.take() {
                lease.shutdown_blocking();
            }
            // Wake a close/logoff/shutdown console handler that is holding the
            // process alive for this teardown.
            #[cfg(windows)]
            console_ctrl::signal_teardown_done();
            result
        }
        DaemonAction::Status | DaemonAction::Stop => control_daemon_client(action, &runtime),
    }
}

/// Builds the worker factory that the daemon uses to spawn subagents.
///
/// Resolves its config exactly like the TUI's own turn does: leniently, then
/// through the model catalog. The strict loader knows only about CLI overrides
/// and real process environment variables, so on a catalog-only machine (the
/// normal state after model keys were migrated out of `.env` into
/// `models.json`) it bails with `API key required` -- and since this factory is
/// built before the daemon starts, that aborted the whole runtime attach on
/// launch. `worker_factory` then picks the subagent entry (or the catalog
/// default) from the config it is handed.
/// Starts the settings observation thread on behalf of a daemon-hosting process.
///
/// The daemon's main loop is a standard thread with intermittent
/// `runtime.block_on` calls, so the file is never read unless something asks.
/// This lease is that something: it refreshes the shared source once a second,
/// which is what turns "another process saved settings" into a wake-up for
/// queued residents.
///
/// Returns `None` when the settings file cannot be resolved leniently. A broken
/// settings file must not stop the daemon from serving -- the startup
/// configuration is still valid, it simply will not be refreshed.
///
/// Loading the binding a second time is deliberate and cheap: `LiveSettings`
/// is keyed on the absolute path in a process-wide registry, so this resolves to
/// the very instance the worker factory and its workers read. A second source
/// cannot appear here.
fn observe_live_settings_for_daemon(
    cli: &Cli,
) -> Option<yi_agent_runtime::live_settings::observer::SettingsObservationLease> {
    let (_config, binding) = config::load_lenient_with_binding(cli).ok()?;
    Some(binding.live.start_observing())
}

fn build_daemon_worker_factory(
    cli: &Cli,
    runtime_socket: std::path::PathBuf,
) -> Result<Arc<dyn yi_agent_core::subagent::worker::AgentWorkerFactory>> {
    let (config, binding) = config::load_lenient_with_binding(cli)?;
    let catalog = yi_agent_runtime::models::load_catalog();
    let config = yi_agent_runtime::models::resolve_effective(&config, &catalog, None);
    // The daemon's workers get the same binding the parent session uses: a save
    // then reaches an already-running worker at its next safe point instead of
    // waiting for the next delegation.
    let factory = yi_agent_subagent::attach::worker_factory_with_binding(
        &config,
        runtime_socket,
        &yi_agent_runtime::models::models_path(),
        Some(binding),
    )?;
    Ok(factory)
}

/// The runtime socket for a project, resolved identically everywhere.
///
/// The TUI's slash commands and the CLI must reach the same daemon, so both
/// resolve through here rather than each inventing their own location.
pub(crate) fn runtime_socket_for(
    workdir: &std::path::Path,
) -> Result<std::path::PathBuf, yi_agent_store::ipc::IpcError> {
    yi_agent_store::ipc::socket_path_for(&runtime_directory_for(workdir))
}

pub(crate) fn runtime_directory_for(workdir: &std::path::Path) -> std::path::PathBuf {
    yi_agent_subagent::attach::project_runtime_directory(workdir)
}

/// Single source of truth for the runtime database filename. The daemon and the
/// embedded TUI/headless runtimes must share one store, so they all resolve the
/// path here instead of hardcoding a name that can drift apart.
fn runtime_database_path(runtime_dir: &std::path::Path) -> std::path::PathBuf {
    runtime_dir.join("runtime.sqlite")
}

/// Keeps the daemon's own project-local state out of the checkout's git status.
///
/// The shared implementation is the single source of truth; this wrapper keeps
/// the existing call sites (and their regression tests) reading the same name.
fn ignore_project_local_runtime_state(workdir: &std::path::Path) {
    yi_agent_subagent::attach::ignore_project_local_runtime_state(workdir);
}

fn control_daemon_client(action: DaemonAction, runtime: &std::path::Path) -> Result<()> {
    let client = yi_agent_store::ipc::DaemonClient::with_socket(runtime.to_path_buf());
    let reject = |error: yi_agent_store::ipc::IpcError| daemon_lifecycle_error(error);
    // Raw frames on purpose: a version-skewed daemon answers `UnsupportedProtocol`,
    // which is neither a rejection nor a wrong variant. It has its own sentence
    // ("protocol is incompatible"), and the typed methods would fold it into a
    // generic unexpected-response error. `send` still keeps `reply_budget`.
    let request = match action {
        DaemonAction::Status => yi_agent_store::ipc::IpcRequest::Status,
        DaemonAction::Stop => yi_agent_store::ipc::IpcRequest::Stop,
        DaemonAction::Start | DaemonAction::Serve => {
            unreachable!("handled by its own arm")
        }
    };
    let response = client.send(request).map_err(reject)?;
    match response {
        yi_agent_store::ipc::IpcResponse::Status {
            high_water_event_id,
            live_apply_version,
        } => {
            // Saying "running" alone hides the thing the user actually asked
            // about: whether a settings save reaches work already in flight. An
            // old daemon is not an error, but it must not be described as if it
            // hot-reloads.
            println!("daemon running (event high-water: {high_water_event_id})");
            match live_apply_version {
                Some(version) => println!("live settings apply: supported (version {version})"),
                None => println!(
                    "live settings apply: unsupported -- this daemon applies a save only to \
                     work that has not started yet; restart it to pick up settings immediately"
                ),
            }
        }
        yi_agent_store::ipc::IpcResponse::Stopping => println!("daemon stopping"),
        yi_agent_store::ipc::IpcResponse::UnsupportedProtocol { .. } => {
            anyhow::bail!("runtime daemon protocol is incompatible")
        }
        other => {
            if let Some(rejection) = yi_agent_store::ipc::remote_error(&other) {
                anyhow::bail!("runtime daemon rejected request: {rejection}");
            }
            anyhow::bail!("unexpected runtime daemon response: {other:?}")
        }
    }
    Ok(())
}

/// Lists reclaimable worktrees, then reclaims the automatic scope.
///
fn build_headless_root_tools(
    config: &config::Config,
    runtime_socket: std::path::PathBuf,
    attached_root: &crate::tui::subagents::AttachedRoot,
    caller: crate::tui::subagents::CallerContext,
) -> Result<HeadlessSetup> {
    let max_image_dimension = config.max_image_dimension;
    let mut setup = yi_agent_runtime::bootstrap::build_tool_setup_owned(
        config,
        false,
        std::slice::from_ref(&attached_root.workspace.path),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
            config.sandbox,
            config.sandbox_promotable,
        )
        .with_windows_allow_unsandboxed(
            yi_agent_runtime::config::windows_default_allow_unsandboxed()
                && !config.windows_strict_sandbox,
        ),
        Vec::new(),
        // Headless has no runtime settings binding, so the dimension is frozen at
        // this session's config value, matching `build_tool_setup_in`'s default.
        Some(std::sync::Arc::new(move || max_image_dimension)),
    )?;
    let mut registry = (*setup.tools).clone();
    // Embedded sessions build the delegation binding from the attach handle: the
    // runtime their daemon just attached is the one root the tools act on.
    let binding = crate::tui::subagents::root_binding(runtime_socket, attached_root);
    let delegation_controller = yi_agent_tools::SandboxController::new(
        yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
        config.sandbox,
        config.sandbox_promotable,
    )
    .with_windows_allow_unsandboxed(
        yi_agent_runtime::config::windows_default_allow_unsandboxed()
            && !config.windows_strict_sandbox,
    );
    crate::tui::subagents::register_attached_root_tools(
        &mut registry,
        binding,
        delegation_controller,
        caller,
    );
    setup.tools = Arc::new(registry);
    Ok(setup)
}

struct HeadlessRuntimeSession {
    socket_path: std::path::PathBuf,
    attached_root: crate::tui::subagents::AttachedRoot,
    embedded_daemon: Option<yi_agent_store::ipc::Daemon>,
}

/// The attach request for an application root.
///
/// `conversation` is the stable key of the conversation this root *is*: when the
/// caller has one, the root and that conversation's container are the same task,
/// because a turn's writes name the container and a second root would be a parent
/// the daemon never opened a turn for. `fallback_key` is used only when there is no
/// conversation at all, which is the case for a process that will never delegate.
fn attach_application_root_request(
    conversation: Option<String>,
    fallback_key: String,
    workspace: std::path::PathBuf,
) -> yi_agent_store::ipc::IpcRequest {
    yi_agent_store::ipc::IpcRequest::AttachApplicationRoot {
        idempotency_key: conversation.unwrap_or(fallback_key),
        workspace,
        // The headless runtime runs single-root: it links no extra folders.
        extra_roots: Vec::new(),
        // Headless has no App run: its attach authenticates by the key alone.
        client_run_id: None,
    }
}

fn attach_headless_runtime(
    cli: &Cli,
    config: &config::Config,
    conversation: Option<&str>,
) -> Result<HeadlessRuntimeSession> {
    let runtime_dir = runtime_directory_for(&config.workdir);
    let database = runtime_database_path(&runtime_dir);
    let socket_path = yi_agent_store::ipc::socket_path_for(&runtime_dir)?;
    // Record the project-local state before the daemon creates it, otherwise
    // root worktree provisioning sees a checkout dirtied by our own store.
    ignore_project_local_runtime_state(&config.workdir);
    // A daemon wedged before this launch must not be adopted: its socket lives
    // in the project directory, so it would outlive any restart. Retire it so
    // the `start_with_factory` below replaces it with a working one.
    replace_wedged_daemon(&socket_path);
    let embedded_daemon = match yi_agent_store::ipc::Daemon::start_with_factory(
        &runtime_dir,
        &database,
        build_daemon_worker_factory(cli, socket_path.clone())?,
    ) {
        Ok(daemon) => Some(daemon),
        Err(yi_agent_store::ipc::IpcError::AlreadyRunning { .. }) => None,
        Err(error) => anyhow::bail!("could not start subagent runtime: {error}"),
    };
    let yi_agent_store::ipc::IpcRequest::AttachApplicationRoot {
        idempotency_key,
        workspace,
        extra_roots,
        client_run_id,
    } = attach_application_root_request(
        // The root *is* this conversation's container, so it is keyed the same
        // way: a `run` that delegates must attach the container its turn will
        // write as, not a second, process-specific root. A retry or a resumed
        // thread therefore adopts the same container instead of minting one.
        conversation.map(yi_agent_subagent::thread_root::application_root_key),
        format!(
            "headless:{}:{}:{}",
            std::process::id(),
            config.workdir.display(),
            uuid::Uuid::new_v4()
        ),
        config.workdir.clone(),
    )
    else {
        unreachable!("attach_application_root_request only builds an attach request")
    };
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket_path.clone());
    let attached = match client.attach_root(idempotency_key, workspace, extra_roots, client_run_id)
    {
        Ok(attached) => attached,
        Err(error @ yi_agent_store::ipc::IpcError::Remote { .. }) => {
            anyhow::bail!("{}", runtime_attached_root_rejection(&error))
        }
        Err(error) => {
            return Err(anyhow::anyhow!(
                "could not attach headless subagent runtime: {error}"
            ));
        }
    };
    Ok(HeadlessRuntimeSession {
        socket_path,
        attached_root: crate::tui::subagents::AttachedRoot {
            session_id: attached.session_id,
            task_id: attached.root_task_id,
            capability: attached.message_capability,
            workspace: attached.workspace,
        },
        embedded_daemon,
    })
}

fn activate_headless_runtime_root(runtime: &HeadlessRuntimeSession, objective: &str) -> Result<()> {
    activate_tui_runtime_root(&runtime.socket_path, &runtime.attached_root, objective)
        .map_err(|error| anyhow::anyhow!("could not activate headless subagent runtime: {error}"))
}

fn detach_headless_runtime_root(runtime: &HeadlessRuntimeSession) {
    detach_tui_runtime_root(&runtime.socket_path, &runtime.attached_root);
}

#[allow(clippy::too_many_arguments)]
fn build_tui_root_tools(
    base_registry: &yi_agent_core::ToolRegistry,
    config: &config::Config,
    runtime_socket: std::path::PathBuf,
    attached_root: &crate::tui::subagents::AttachedRoot,
    caller: crate::tui::subagents::CallerContext,
    mcp: &std::sync::Arc<yi_agent_mcp::McpManager>,
    // `/config` 的进程级绑定：`view_image` 的长边要从这里现读，否则换根重建会
    // 把启动时接好的解析器换成写死的 2048。
    settings_binding: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    // 会话级 persistent mode 控制器：根工具集重建时 `sleep` 必须跟着补回,
    // 否则切根/attach 之后模型就没有 `sleep` 可用了。
    persistent_mode: &yi_agent_core::PersistentModeController,
) -> yi_agent_core::ToolRegistry {
    let mut registry = base_registry.clone();
    yi_agent_tools::register_sleep_tool(&mut registry, persistent_mode.clone());
    // `base_registry` 只有 skills,`mcp_reload` 是在主注册表上登记的;切根目录
    // 重建时必须补回来,否则用户换根之后就再也改不了 MCP 配置了。
    let blocklist_fn: yi_agent_core::permission::BlocklistFn = std::sync::Arc::new(|cmd: &str| {
        yi_agent_tools::blocklist::is_blocked(cmd).map(str::to_string)
    });
    yi_agent_mcp::register_mcp_reload_tool(
        &mut registry,
        std::sync::Arc::clone(mcp),
        &attached_root.workspace.path,
        Some(blocklist_fn),
    );
    // 单根会话：FS 根集与 shell 沙箱可写根分别照原值传入。
    let controller = yi_agent_tools::SandboxController::new(
        yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
        config.sandbox,
        config.sandbox_promotable,
    )
    .with_windows_allow_unsandboxed(
        yi_agent_runtime::config::windows_default_allow_unsandboxed()
            && !config.windows_strict_sandbox,
    );
    let image_max_dim = yi_agent_runtime::bootstrap::image_dim_resolver(config, settings_binding);
    yi_agent_tools::register_builtin_tools_with_controller_env_and_image_dim(
        &mut registry,
        vec![attached_root.workspace.path.clone()],
        controller,
        config.sandbox_writable_roots.clone(),
        Vec::new(),
        Some(image_max_dim),
    );
    let binding = crate::tui::subagents::root_binding(runtime_socket, attached_root);
    let delegation_controller = yi_agent_tools::SandboxController::new(
        yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
        config.sandbox,
        config.sandbox_promotable,
    )
    .with_windows_allow_unsandboxed(
        yi_agent_runtime::config::windows_default_allow_unsandboxed()
            && !config.windows_strict_sandbox,
    );
    crate::tui::subagents::register_attached_root_tools(
        &mut registry,
        binding,
        delegation_controller,
        caller,
    );
    registry
}

/// The outcome of trying to attach the TUI to a runtime.
///
/// `Unavailable` is not an error: delegation is optional, so a runtime that
/// cannot start only disables delegation. It still carries the reason, so the
/// degradation is visible instead of appearing as a mysteriously absent tool.
enum TuiRuntimeSession {
    Attached(Box<AttachedTuiRuntime>),
    Unavailable { reason: String },
}

struct AttachedTuiRuntime {
    socket_path: std::path::PathBuf,
    attached_root: crate::tui::subagents::AttachedRoot,
    embedded_daemon: Option<yi_agent_store::ipc::Daemon>,
    /// 插件监督句柄。本 TUI 起了 daemon 才真的监督；借用别人的 daemon 时是空转。
    /// 生命周期交给 Drop：会话结束即停止监督，不必依赖调用点的纪律。
    supervisor: yi_agent_runtime::supervise::SuperviseHandle,
}

impl TuiRuntimeSession {
    fn unavailable(reason: String) -> Self {
        Self::Unavailable { reason }
    }
}

/// Explains, in one actionable line, why subagent delegation is unavailable.
///
/// Delegation is optional: a runtime that cannot start degrades the session to
/// no-delegation rather than aborting it. That degradation must still be
/// visible, because the symptom the user sees is merely a missing tool, which
/// is impossible to diagnose from the outside.
fn runtime_unavailable_reason(error: &yi_agent_store::ipc::IpcError) -> String {
    format!("subagent delegation unavailable: {error}")
}

/// The same actionable line for failures raised before the daemon exists.
///
/// Building the worker factory happens first (its config feeds the daemon), so
/// its errors are plain `anyhow` ones rather than IPC codes. They still mean
/// "delegation is unavailable", never "a turn failed".
fn worker_factory_unavailable_reason(error: &anyhow::Error) -> String {
    format!("subagent delegation unavailable: {error}")
}

/// Turns a rejected attach response into an actionable, human-readable reason.
///
/// A raw `{response:?}` dump buries the real cause (for example a dirty
/// checkout) behind `Error { code: InvalidState, message: Some(...) }`, which
/// reads like an internal admission fault rather than a local git state
/// problem the user can fix.
fn runtime_attached_root_rejection(error: &yi_agent_store::ipc::IpcError) -> String {
    // `IpcError::Remote` prints `code: message` when there is a message and a
    // bare `code` when there is not, which is exactly what the two old arms
    // rendered by hand.
    format!(
        "daemon rejected the runtime attachment: {error}; \
         subagent delegation is disabled for this session"
    )
}

/// Retires a *wedged* local daemon so the caller can replace it.
///
/// A daemon can be alive and listening while answering every ordinary request
/// with a bare `internal` (its per-request repository connection fails before it
/// can read anything, while `Stop` still succeeds because `graceful_stop` works
/// from in-memory state). Because the socket, database, and instance lock live
/// in the project directory rather than in the process, "restart yi-agent" then
/// reconnects to the same dud forever.
///
/// The probe is `Status`: it is read-only (no session or attachment is created),
/// it is the cheapest request a daemon can serve, and the wedged daemon failed
/// it exactly as it failed everything else. `internal` is the signal -- it means
/// the daemon could not read its own store, which is never a legitimate answer
/// to `Status` (a healthy daemon always reports its high-water mark), whereas
/// `InvalidState`/`Validation` etc. are legitimate rejections that must still be
/// reported, not "fixed" by a restart.
///
/// Returns `true` when a wedged daemon was retired (its files are gone, so a
/// fresh `Daemon::start` can take over), `false` for every other outcome --
/// including a `Stop` that could not be delivered, because that daemon is not
/// ours to replace.
fn replace_wedged_daemon(socket_path: &std::path::Path) -> bool {
    // One rule, shared with the desktop's self-heal: retire only a daemon that
    // answers `internal`, and only when it accepts the `Stop`.
    yi_agent_subagent::attach::retire_if_wedged(socket_path)
}

/// Builds the notice emitted when subagent-runtime bring-up fails after the
/// user asked for it (`y`, or a remembered `always`).
///
/// Returns the event rather than sending it so the classification is testable
/// without a live driver: the original bug was that this path produced
/// `AgentEvent::Error(ProviderTurnAdmission)`, rendering the raw cause as
/// `Error: provider turn admission failed: ...` with no hint that a restart
/// restores delegation. `stage` names the failing bring-up step and `cause`
/// carries the diagnostic; both go to the trace, never to the user's line.
fn runtime_unavailable_event(stage: &str, cause: impl Into<String>) -> yi_agent_core::AgentEvent {
    yi_agent_core::AgentEvent::SubagentRuntimeUnavailable {
        stage: stage.to_owned(),
        cause: cause.into(),
    }
}

/// Brings up the subagent runtime for this TUI session.
///
/// **This function cannot fail**, and that is deliberate. Its return type used to
/// be `Result<Option<TuiRuntimeSession>>`, which promised two outcomes it never
/// produced: no path ever returned `Ok(None)`, and the one `?`
/// (`socket_path_for`) let a bring-up problem escape as `Err`. The caller's `Err`
/// arm then wrapped it in `AgentError::ProviderTurnAdmission`, so a launch-time
/// configuration problem surfaced as
/// `Error: provider turn admission failed: API key required: ...` before the user
/// had typed anything.
///
/// Every failure here means the same thing to the user: *this session runs
/// without delegation, and here is why*. That is a notice, not a failed turn, so
/// the type says so: one infallible return value, and `Unavailable` carries the
/// reason. A startup error has no route to the turn-failure channel because no
/// such route exists in the signature.
///
/// `cli` is kept because the daemon worker factory resolves the user's model
/// configuration from the same overrides the TUI itself uses.
fn attach_tui_runtime(
    cli: &Cli,
    config: &config::Config,
    conversation: Option<&str>,
) -> TuiRuntimeSession {
    let runtime_dir = runtime_directory_for(&config.workdir);
    let database = runtime_database_path(&runtime_dir);
    // A socket path that cannot be derived is a configuration problem, not a
    // crashed process: the session still runs, just without delegation. Same
    // shape as every other bring-up failure below, and the reason stays actionable.
    let socket_path = match yi_agent_store::ipc::socket_path_for(&runtime_dir) {
        Ok(path) => path,
        Err(error) => {
            let reason = runtime_unavailable_reason(&error);
            tracing::warn!(error = %error, "{reason}");
            return TuiRuntimeSession::unavailable(reason);
        }
    };
    // Record the project-local state before the daemon creates it, otherwise
    // root worktree provisioning sees a checkout dirtied by our own store.
    ignore_project_local_runtime_state(&config.workdir);
    // A daemon wedged before this launch must not be adopted: its socket lives
    // in the project directory, so it would outlive any restart. Retire it so
    // the `start_with_factory` below replaces it with a working one.
    replace_wedged_daemon(&socket_path);
    // Build the factory before starting the daemon, but never let its failure
    // escape: a bring-up failure is a delegation notice, not a failed turn. The
    // strict loader used to bail here with `API key required`, and the escaping
    // `?` turned that into `Error: provider turn admission failed: ...` on a
    // launch where no turn had been attempted.
    let factory = match build_daemon_worker_factory(cli, socket_path.clone()) {
        Ok(factory) => factory,
        Err(error) => {
            let reason = worker_factory_unavailable_reason(&error);
            tracing::warn!(error = %error, "{reason}");
            return TuiRuntimeSession::unavailable(reason);
        }
    };
    let embedded_daemon =
        match yi_agent_store::ipc::Daemon::start_with_factory(&runtime_dir, &database, factory) {
            Ok(daemon) => Some(daemon),
            Err(yi_agent_store::ipc::IpcError::AlreadyRunning { .. }) => None,
            Err(error) => {
                let reason = runtime_unavailable_reason(&error);
                tracing::warn!(error = %error, "{reason}");
                return TuiRuntimeSession::unavailable(reason);
            }
        };
    // 只有"我起的 daemon"才该由我监督：借用了别人的 daemon 还去监督，
    // 两边会互相拉/停同一批插件进程。
    let owns_daemon = embedded_daemon.is_some();
    let idempotency_key = format!(
        "tui:{}:{}:{}",
        std::process::id(),
        config.workdir.display(),
        uuid::Uuid::new_v4()
    );
    let yi_agent_store::ipc::IpcRequest::AttachApplicationRoot {
        idempotency_key,
        workspace,
        extra_roots,
        client_run_id,
    } = attach_application_root_request(
        conversation.map(yi_agent_subagent::thread_root::application_root_key),
        idempotency_key,
        config.workdir.clone(),
    )
    else {
        unreachable!("attach_application_root_request only builds an attach request")
    };
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket_path.clone());
    let attached = match client.attach_root(idempotency_key, workspace, extra_roots, client_run_id)
    {
        Ok(attached) => attached,
        Err(error @ yi_agent_store::ipc::IpcError::Remote { .. }) => {
            let reason = runtime_attached_root_rejection(&error);
            tracing::warn!(error = %error, "{reason}");
            return TuiRuntimeSession::unavailable(reason);
        }
        Err(error) => {
            let reason = format!("could not reach the runtime socket: {error}");
            tracing::warn!(error = %error, "{reason}");
            return TuiRuntimeSession::unavailable(reason);
        }
    };
    TuiRuntimeSession::Attached(Box::new(AttachedTuiRuntime {
        socket_path,
        attached_root: crate::tui::subagents::AttachedRoot {
            session_id: attached.session_id,
            task_id: attached.root_task_id,
            capability: attached.message_capability,
            workspace: attached.workspace,
        },
        embedded_daemon,
        supervisor: yi_agent_runtime::supervise::for_daemon_ownership(
            &config.workdir,
            &runtime_dir,
            owns_daemon,
        ),
    }))
}

fn activate_tui_runtime_root(
    socket_path: &std::path::Path,
    root: &crate::tui::subagents::AttachedRoot,
    objective: &str,
) -> Result<()> {
    yi_agent_subagent::attach::activate_root(socket_path, root, objective)
        .map_err(|error| anyhow::anyhow!("{error}"))
}

fn detach_tui_runtime_root(
    socket_path: &std::path::Path,
    root: &crate::tui::subagents::AttachedRoot,
) {
    yi_agent_subagent::attach::detach_root(socket_path, root);
}

fn load_permission_checker_for_workdir(
    workdir: std::path::PathBuf,
    config: &config::Config,
) -> Result<Arc<yi_agent_core::permission::PermissionChecker>> {
    yi_agent_runtime::bootstrap::load_permission_checker(&workdir, config.yolo)
}

async fn load_permission_checker_for_workdir_async(
    workdir: std::path::PathBuf,
    config: &config::Config,
) -> Result<Arc<yi_agent_core::permission::PermissionChecker>> {
    let yolo = config.yolo;
    tokio::task::spawn_blocking(move || {
        yi_agent_runtime::bootstrap::load_permission_checker(&workdir, yolo)
    })
    .await
    .map_err(|e| anyhow::anyhow!("permission loader task failed: {e}"))?
}

/// 在 resume 时按优先级解析「生效配置 + UI 初始模型选择 + UI 初始 effort 覆盖」。
///
/// 优先级严格对齐 [`yi_agent_runtime::models::resolve_effective`] 的契约，并尊重
/// 用户当次的显式选择（命令行 `--model`，或退出前的整包注入）：
///
/// - **模型**：`--model` 或 `model_injected` 存在时，历史 `model_ref` 被忽略，
///   `resolve_effective` 走整包注入 / 清单默认；UI 的 `current_model_ref = None`。
///   否则，若历史的 `model_ref` 仍在 `catalog.models` 中，把它当会话覆盖交给
///   `resolve_effective`，并作为 UI 初始选中；条目已被删除则回落到默认并在
///   stderr 提示一句——**绝不阻断** resume（磁盘上的会话比清单里的一条更旧，
///   是常态，不是错误）。
/// - **effort**：`resolve_effective` 算出的 `effective.reasoning_effort` 是**条目
///   默认**（`entry_effort`）；这里原样保留它。历史覆盖只在属于七档白名单时
///   作为 `restored_effort` 单独返回，由调用方写进 `LiveRebuild::session_effort_override`，
///   从而让恢复后的 `/effort default` 回落到条目默认，而不是旧覆盖或 `None`。
///
/// 返回的配置**没有**把 `restored_effort` 写进 `reasoning_effort`——那一步是
/// 调用方的责任（构造 `agent_config` 与 `LiveRebuild` 时显式应用），否则条目默认
/// 会在第一步就被覆盖，`/effort default` 就无路可回。
fn resolve_resumed_session_overrides(
    config: &config::Config,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    cli_model_explicit: bool,
    seed_model_ref: Option<&str>,
    seed_reasoning_effort: Option<&str>,
) -> (config::Config, Option<String>, Option<String>) {
    let restored_effort = seed_reasoning_effort
        .filter(|tier| crate::tui::slash::REASONING_EFFORT_TIERS.contains(tier))
        .map(str::to_string);

    // 显式 CLI 或整包注入压过历史选择：用户是**当次**做了决定，旧的落盘值不能
    // 抢它。`model_injected` 为真时 `resolve_effective` 内部的 `effective_entry_for`
    // 会忽略清单默认，所以这里连会话覆盖都不能传。
    if cli_model_explicit || config.model_injected {
        let effective = yi_agent_runtime::models::resolve_effective(config, catalog, None);
        return (effective, None, restored_effort);
    }

    let known_model = seed_model_ref.and_then(|name| {
        catalog
            .models
            .iter()
            .find(|entry| entry.name == name)
            .map(|_| name)
    });
    match (seed_model_ref, known_model) {
        (Some(name), Some(known)) => {
            let effective =
                yi_agent_runtime::models::resolve_effective(config, catalog, Some(known));
            (effective, Some(name.to_string()), restored_effort)
        }
        (Some(name), None) => {
            // 条目被删：不阻断，回落默认并提示一句。这是宽容恢复，不是错误路径。
            eprintln!("[yi-agent] 历史会话模型 `{name}` 已不在模型清单中，已回落默认模型");
            let effective = yi_agent_runtime::models::resolve_effective(config, catalog, None);
            (effective, None, restored_effort)
        }
        (None, _) => {
            let effective = yi_agent_runtime::models::resolve_effective(config, catalog, None);
            (effective, None, restored_effort)
        }
    }
}

/// resume 时带进 TUI 的既有会话。
pub(crate) struct ResumeSeed {
    /// 已按 `forkable_messages` 截断、可直接种进 `Session` 的转录。
    pub messages: Vec<yi_agent_core::Message>,
    /// 上次的完整 prompt 总量与 output，让 auto-compact 在首轮即生效。
    pub usage: Option<crate::session_store::SeedUsage>,
    /// 上次的用户模型选择（清单显示名）。`None` = 跟随清单 `default_model`。
    pub model_ref: Option<String>,
    /// 上次的 effort 会话覆盖（七档之一）。与条目默认分开保存：恢复后
    /// `/effort default` 要回落到条目默认，而非把这个旧覆盖当成默认。
    pub reasoning_effort: Option<String>,
    /// 启动后立即发送的提示词。
    pub prompt: Option<String>,
    /// 打开会话时 `promote_pending()` 是否真的升格了一轮崩溃残留。
    ///
    /// 升格会把那一轮从 `.partial.json` 搬进主库并**清掉 partial**，于是随后
    /// `load_for_replay()` 看到的 `pending_turn` 恒为 false。中断标记不能再只靠
    /// `pending_turn`（否则升格成功反而把标记吞掉，逻辑是反的）；这个 bool 就是
    /// 「上一轮曾中断」的单据。
    pub promoted_partial: bool,
    /// 已打开的 store（持有跨进程锁）。
    pub store: crate::session_store::TuiSessionStore,
}

fn run_resume(cli: Cli, spec: Option<String>, last: bool, prompt: Option<String>) -> Result<()> {
    prepare_environment();
    let config = config::load_lenient(&cli)?;
    let workdir = config.workdir.clone();
    let store = yi_agent_app_server::thread_store::ThreadStore::new(&workdir);

    let thread_id = match (spec, last) {
        (Some(spec), _) => crate::resume::resolve_thread_id(&store, &spec)?,
        (None, true) => crate::resume::pick_last(&store, &workdir)
            .map(|m| m.thread_id)
            .ok_or_else(|| anyhow::anyhow!("当前目录没有可恢复的会话"))?,
        (None, false) => anyhow::bail!("需要会话 id，或加 `--last`"),
    };

    // cwd 已删必须明确报错，不得回退到当前 workdir——回退会让历史里的相对
    // 路径全部指向错误位置。`rebuild_meta` 重建出的老会话 cwd 是空串，那种
    // 情况视为「与当前目录相同」放行。
    let meta_cwd = store
        .load(&thread_id)?
        .map(|l| l.meta.cwd)
        .unwrap_or_default();
    if !meta_cwd.is_empty() && !std::path::Path::new(&meta_cwd).is_dir() {
        anyhow::bail!(
            "会话 {thread_id} 的工作目录已不存在：{meta_cwd}\n\
             如有需要，用 `yi-agent fork {thread_id}` 在新目录继续"
        );
    }

    // OpenError 区分「被占用」与「不存在」：前者提示 fork，后者提示 threads。
    let (session, promoted_partial) = open_resumed_session(&workdir, &thread_id)?;
    let seed = session.load_seed_with_meta()?;

    run_agent_with_seed(
        cli,
        Some(ResumeSeed {
            messages: seed.messages,
            usage: seed.usage,
            model_ref: seed.model_ref,
            reasoning_effort: seed.reasoning_effort,
            prompt,
            promoted_partial,
            store: session,
        }),
    )
}

fn run_threads(cli: &Cli) -> Result<()> {
    prepare_environment();
    let config = config::load_lenient(cli)?;
    let store = yi_agent_app_server::thread_store::ThreadStore::new(&config.workdir);
    let mut all = store.list()?;
    if all.is_empty() {
        println!("当前目录没有会话");
        return Ok(());
    }
    // 与 `resume::pick_last` 同口径：排序与展示时间都用 `sort_key()`，否则列表首行
    // 与 `--last` 选中的会话可能不是同一条，且时间列看起来与顺序相反。
    all.sort_by_key(|m| std::cmp::Reverse(m.sort_key()));
    println!("{:<44}  {:<26}  最近活动", "ID", "标题");
    for m in all {
        // 先取排序键再移动 `title`：`sort_key()` 借用 `m`，之后部分移动会冲突。
        let activity = m.sort_key();
        let title = m.title.unwrap_or_else(|| "(untitled)".to_string());
        println!(
            "{:<44}  {:<26}  {}",
            m.thread_id,
            title.chars().take(26).collect::<String>(),
            crate::resume::format_millis_local(activity)
        );
    }
    Ok(())
}

fn run_fork(cli: Cli, spec: String, prompt: Option<String>) -> Result<()> {
    prepare_environment();
    let config = config::load_lenient(&cli)?;
    let workdir = config.workdir.clone();
    let store = yi_agent_app_server::thread_store::ThreadStore::new(&workdir);
    let source = crate::resume::resolve_thread_id(&store, &spec)?;

    let new_id = format!("thread-{}", uuid::Uuid::new_v4());
    let created = store.fork_thread(&source, &new_id)?;

    let (session, promoted_partial) = open_resumed_session(&workdir, &created)?;
    let seed = session.load_seed_with_meta()?;

    run_agent_with_seed(
        cli,
        Some(ResumeSeed {
            messages: seed.messages,
            usage: seed.usage,
            model_ref: seed.model_ref,
            reasoning_effort: seed.reasoning_effort,
            prompt,
            promoted_partial,
            store: session,
        }),
    )
}

/// 打开要恢复/分叉的会话并立即升格崩溃残留的 partial checkpoint。
///
/// 顺序固定（先 `promote_pending`，再由调用方 `load_seed`），与 `run_headless`
/// 同口径：升格失败只记诊断不阻断，因为 `load()` 本身也会合流 partial。
///
/// 抽成一个函数、让 `run_resume` 与 `run_fork` 共用，是因为这两处曾各自
/// 直接调 `TuiSessionStore::open`，于是双双漏掉了升格——partial 是那一轮
/// 唯一的持久副本，不 append 就返回的话，用户下一条消息的 turn-start
/// checkpoint 会原子覆盖同一文件，该轮 items 永久丢失（而 session 上下文
/// 仍「记得」它们，造成 item 与上下文不一致）。
///
/// 返回的 bool 是「确实升格了一轮」——调用方拿它当「上一轮已中断」的单据。
/// 升格成功会清掉 partial，因此回放侧的 `pending_turn` 反而恒为 false；标记
/// 只能靠这个返回值，不能靠 `pending_turn`。
fn open_resumed_session(
    workdir: &std::path::Path,
    thread_id: &str,
) -> Result<(crate::session_store::TuiSessionStore, bool)> {
    let session = crate::session_store::TuiSessionStore::open(workdir, thread_id)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let promoted = match session.promote_pending() {
        Ok(promoted) => promoted,
        Err(e) => {
            eprintln!("[yi-agent] 未能升格未收尾的轮次: {e}");
            false
        }
    };
    Ok((session, promoted))
}

/// 退出 TUI 后该怎么接上这场对话。
///
/// 返回 `None` 表示没有值得恢复的内容——刚启动就退出、或 `/clear` 之后，
/// resume 出来仍是空的，提示只会让用户白跑一趟。
///
/// **必须在备用屏幕退出之后打印**：TUI 期间写的内容随备用屏幕一起消失
/// （与 `report_dropped_pending` 同一条理由）。
fn resume_hint(store: &crate::session_store::TuiSessionStore) -> Option<String> {
    if !store.has_resumable_content().ok()? {
        return None;
    }
    let id = store.thread_id();
    Some(format!(
        "会话已保存：{id}\n  yi-agent resume {id}   （或 yi-agent resume --last）\n"
    ))
}

fn run_agent(cli: Cli) -> Result<()> {
    run_agent_with_seed(cli, None)
}

/// 配置加载**之前**必须完成的迁移：`.env` → `settings.json` / `models.json`。
///
/// 所有需要 `config` 的入口（新会话、resume、fork、threads、headless）都必须
/// 先过这里。少调一次的后果不是「迁移没做」而是**解析到错误的 workdir**：老
/// 格式 `.env` 里的设置迁移前在 `.env`、迁移后在 `settings.json`，两条读取路径
/// 给出的 `workdir` 一旦不同，`resume` 就会去另一个目录的 threads 里找会话。
///
/// **只做非交互的事**：本函数会被 `threads`、headless 这类可能要跑在管道里的
/// 入口调用，弹引导会让它们挂死在 stdin 上。首启引导由交互入口自己调。
///
/// 幂等：两个迁移各自检查状态。
///
/// 返回 `preferences.json` 的路径，供调用方判断要不要弹引导。
fn prepare_environment() -> std::path::PathBuf {
    // 落点是全局 `~/.yi-agent/.env`——与桌面 / app-server(`resolve_global_env_path`)
    // 一致；只有在没有 HOME 时才退回到 workdir 内的本地路径。
    let env_path = config::resolve_global_env_path()
        .unwrap_or_else(|| std::path::PathBuf::from(".yi-agent").join(".env"));
    let prefs_path = env_path.with_file_name("preferences.json");
    // 一次性迁移必须在引导与 `config::load` 之前：`.env` 里的存量模型键要在被
    // 「忽略」之前先收边进清单。清单优先落盘、`.env` 后注释，任一步失败都只降级。
    let migration = yi_agent_runtime::migrate::migrate_model_keys(
        &env_path,
        &yi_agent_runtime::models::models_path(),
    );
    yi_agent_runtime::migrate::log_outcome(&migration, &env_path);
    // 运行参数迁移必须也在 `config::load_lenient` 之前：反过来会让 `.env` 先被
    // 注入进程环境、随后又被改名——配置看起来迁了，重启后消失。
    let outcome = yi_agent_runtime::migrate::migrate_env_settings(
        &env_path,
        &yi_agent_runtime::settings::settings_path(),
        &yi_agent_tools::websearch_path(),
    );
    yi_agent_runtime::migrate::log_env_settings_outcome(&outcome, &env_path);
    prefs_path
}

fn run_agent_with_seed(cli: Cli, seed: Option<ResumeSeed>) -> Result<()> {
    // 迁移与首启引导必须发生在 `config::load` 之前：此时还没有配置，
    // 加载器会直接报错；而迁移会移动 `workdir` 的读取来源。
    let prefs_path = prepare_environment();
    // 引导写进清单（与 `onboarding/apply` 同一路径）。先算一次清单路径，
    // 让 should_offer / prompt 与运行期读点一致。
    let models_path = yi_agent_runtime::models::models_path();
    if onboarding_prompt::should_offer(&prefs_path)
        && let Err(error) = onboarding_prompt::run_onboarding_prompt(&models_path, &prefs_path)
    {
        eprintln!("引导未完成：{error}");
    }

    // Same loader as every other entry point, but this one also hands back the
    // process-wide live-settings binding: a settings save must reach this
    // session's existing agent instead of waiting for a restart.
    let (config, settings_binding) = config::load_lenient_with_binding(&cli)?;
    // 条目默认档在**启动时**也要生效：与 app-server 同口径，走同一条解析链
    // （会话覆盖 > 整包注入 > 清单默认）。注入存在时（`model_injected`）整包压过
    // 清单默认；否则沿用清单 `default_model`，`/effort` 报出的即请求发出的。
    //
    // 这里必须用**宽松**加载器：清单接手模型配置之后（计划 Tasks 5/6 会把 `.env`
    // 的模型键搬进 `models.json` 并注释掉），一台只有清单的机器既没有 flag 也没有
    // 进程环境变量，严格加载器会在 `load_inner` 里直接 `API key required` bail——
    // 于是清单里的 key 永远等不到 `resolve_effective` 去取，CLI 根本起不来（Task 8
    // 的引导也救不了：它写的正是清单）。缺 key 由下面的指引负责，不由加载器负责。
    let catalog = yi_agent_runtime::models::load_catalog();
    let cli_model_explicit = cli.model.is_some();
    // resume 的种子决定是否还原上次的模型 / effort。`seed` 在这一步之前已从
    // `run_resume` / `run_fork` 带进来（`None` = 全新会话）。
    let (seed_model_ref, seed_reasoning_effort) = match seed.as_ref() {
        Some(seed) => (seed.model_ref.as_deref(), seed.reasoning_effort.as_deref()),
        None => (None, None),
    };
    let (config, restored_model_ref, restored_effort) = resolve_resumed_session_overrides(
        &config,
        &catalog,
        cli_model_explicit,
        seed_model_ref,
        seed_reasoning_effort,
    );
    // 一台既没有配置、也拿不到 key 的机器，给出与 `run_headless` 同一条指引，
    // 而不是加载器那句干巴巴的 "API key required"。
    if let Some(line) = unconfigured_guidance(yi_agent_runtime::models::is_usable(&config)) {
        eprintln!("{line}");
        std::process::exit(1);
    }

    let agent_workdir = config.workdir.clone();

    // TUI 存活租约：持有到本函数返回，也就是整个交互会话结束。
    //
    // 位置必须在这里而不是 `run_agent`：那是跳板，`let` 绑定会在它调用本函数时
    // 立刻 drop——TUI 会整场「看起来已经退出」，`kanban-host` 首拍就判
    // `AllTuisExited` 退出。绑到命名局部（不是 `_`）才会活到函数结束。
    //
    // 取不到租约不阻止 TUI 启动：它只影响「无桌面端时看板能否继续跑」，不该
    // 让终端本身不可用。
    let _tui_kanban_lease = kanban_host::acquire_tui_kanban_lease(&agent_workdir);

    // Load permissions and construct checker for the initial project workspace.
    let checker = load_permission_checker_for_workdir(agent_workdir.clone(), &config)?;
    let (decision_tx, decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);

    let provider = yi_agent_runtime::bootstrap::build_provider(&config)?;

    let mut registry = yi_agent_core::ToolRegistry::new();

    // --- Skills system setup ---
    let prompt = yi_agent_runtime::bootstrap::build_prompt_setup(&config)?;

    // Register Skill tool
    if let Some(svc) = &prompt.skills {
        registry.register(Arc::new(yi_agent_tools::SkillTool::new(svc.clone())));
    }

    // `base_registry` MUST stay skills-only: `build_tui_root_tools` clones it
    // and adds workspace-rooted builtin tools + subagent tools on top.
    let base_registry = registry.clone();
    // 单根会话：FS 根集与 shell 沙箱可写根分别照原值传入。
    //
    // `view_image detail: high` 的长边走**运行期**设置：这个进程持有
    // `settings_binding`，保存 `vision.max_image_dimension` 后下一次查看图片
    // 立即采用新值。曾经这里走不带解析器的注册函数，于是 `--max-image-dimension`
    // 与设置都停在写死的 2048。
    let image_max_dim =
        yi_agent_runtime::bootstrap::image_dim_resolver(&config, Some(&settings_binding));
    yi_agent_tools::register_builtin_tools_with_controller_env_and_image_dim(
        &mut registry,
        vec![config.workdir.clone()],
        // controller 参数与改动前的 `register_builtin_tools_with_sandbox` 逐字
        // 保持一致（yolo 关闭、不可提权）：本次只接图片长边解析器，不顺带改动
        // 沙箱与 YOLO 的耦合方式。
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            config.sandbox,
            false,
        )
        .with_windows_allow_unsandboxed(
            yi_agent_runtime::config::windows_default_allow_unsandboxed()
                && !config.windows_strict_sandbox,
        ),
        config.sandbox_writable_roots.clone(),
        Vec::new(),
        Some(image_max_dim),
    );
    let process_manager = yi_agent_tools::ProcessManager::with_sandbox(
        config.workdir.clone(),
        yi_agent_tools::SandboxPolicy::new(
            config.sandbox,
            &config.workdir,
            config.sandbox_writable_roots.clone(),
        )
        .with_windows_allow_unsandboxed(
            yi_agent_runtime::config::windows_default_allow_unsandboxed()
                && !config.windows_strict_sandbox,
        ),
    );
    yi_agent_tools::register_process_tools(&mut registry, process_manager.clone());

    // 会话级 persistent mode 控制器：TUI 的 `/persistent`、driver 的插话唤醒与
    // core 引擎共享同一份状态。这里只创建并挂上，是否开启由用户在本会话内决定。
    let persistent_controller = yi_agent_core::PersistentModeController::new(
        yi_agent_core::PersistentBudgetConfig::from_env(),
    );
    yi_agent_tools::register_sleep_tool(&mut registry, persistent_controller.clone());

    // Register MCP tools and keep the manager so the TUI can toggle servers and
    // the driver can refresh the registry at runtime. A bad MCP config must never
    // block the agent: warn and continue with an empty manager.
    let mcp = match yi_agent_mcp::register_mcp_tools(&mut registry, &config.workdir) {
        Ok(Some(manager)) => manager,
        Ok(None) => yi_agent_mcp::McpManager::empty(),
        Err(err) => {
            tracing::warn!("MCP disabled: {err:#}");
            yi_agent_mcp::McpManager::empty()
        }
    };

    // `mcp_reload` 必须**始终**存在,包括还没有 mcp.json 的时候——那正是用户
    // 想说"帮我加一个 MCP"的场景。与上面的 `mcp` 共享同一个 manager,否则
    // 它改完配置后本轮的工具集不会跟着变。
    let blocklist_fn: yi_agent_core::permission::BlocklistFn =
        Arc::new(|cmd: &str| yi_agent_tools::blocklist::is_blocked(cmd).map(str::to_string));
    yi_agent_mcp::register_mcp_reload_tool(
        &mut registry,
        Arc::clone(&mcp),
        &config.workdir,
        Some(blocklist_fn),
    );

    let tools = Arc::new(registry);

    // 这里**只**构造条目默认配置:恢复的 effort 覆盖由 `run_tui_agent` 里的
    // `LiveRebuild::start_for_session` 应用。若在这里先把它写进 `agent_config`，
    // 那份配置就同时带着「条目默认」和「恢复覆盖」两个身份，`LiveRebuild` 会把
    // 它当成 `entry_effort`，`/effort default` 将永远回落到旧覆盖。静态守卫
    // `the_resumed_override_never_reaches_live_rebuild_as_the_entry_default`
    // 钉住这一点。
    let mut agent_config =
        yi_agent_runtime::bootstrap::build_agent_config(&config, prompt.system_prompt);
    // 根主会话挂载 persistent mode 控制器与 flag 门控（关闭态零注入、天然隔离：
    // subagent / side conversation 不继承这两项）。
    agent_config.persistent_mode = Some(persistent_controller.clone());
    agent_config.persistent_mode_gate = Some(Arc::new(|| {
        yi_agent_flags::is_enabled(yi_agent_flags::registry::PERSISTENT_MODE_FLAG)
    }));

    // Build the source once from the same composer the static prompt came from;
    // every driver rebuild carries this `Arc` forward.
    let live_settings = yi_agent_runtime::bootstrap::live_source_for(
        &config,
        prompt.catalog.as_ref(),
        Some(&settings_binding),
    );

    run_tui_agent(
        provider,
        tools,
        agent_config,
        agent_workdir,
        checker,
        decision_tx,
        decision_rx,
        cli,
        config,
        base_registry,
        process_manager,
        prompt.catalog,
        mcp,
        seed,
        restored_model_ref,
        restored_effort,
        live_settings,
        Some(settings_binding),
        persistent_controller,
    )
}

/// Drain an `AgentEvent` stream to the provided writers in human-readable
/// (non-JSON) form. Returns the process exit code.
///
/// `AssistantText` deltas are written inline without forcing a newline
/// after every chunk, so streaming text renders as one continuous line
/// (the LLM's own newlines are preserved). A trailing newline is emitted
/// at the end of the stream if the last assistant text did not end with
/// one, so the shell prompt (or any following output) starts on a fresh
/// line.
///
/// ToolCall / ToolResult / Done / Cancelled / Error are routed to `err`.
/// Drain the stream while staying interruptible from the terminal.
///
/// Without this, a `SIGINT` (Ctrl+C) during `yi-agent run` hit the default
/// disposition: the process died on the spot, before the in-flight bash tool's
/// future was dropped. The bash tool reaps its process group only from
/// `ProcessGroupGuard::drop` / tokio's `kill_on_drop`, so nothing ran and the
/// command's whole group was **reparented to init and kept running forever** —
/// invisible to the user who had just pressed Ctrl+C. `SIGTERM` (`kill`, a
/// supervisor, a CI timeout) behaved the same way.
///
/// Here a signal takes the same path the TUI and the app-server already use:
/// cancel the agent, keep draining until the run loop emits `Cancelled` (which
/// drops the tool future and so reaps the group), then exit 130 like a shell
/// job killed by Ctrl+C. A second signal means the user is insisting, so it
/// falls through to the default disposition.
async fn drain_with_signals<W: std::io::Write, E: std::io::Write>(
    stream: futures::stream::BoxStream<'static, yi_agent_core::AgentEvent>,
    out: &mut W,
    err: &mut E,
    json: bool,
    agent: &yi_agent_core::Agent,
    turn_log: &mut crate::turn_log::TurnLog,
) -> i32 {
    use futures::StreamExt;

    let mut stream = std::pin::pin!(stream);
    let mut signal = std::pin::pin!(shutdown_signal());
    let mut interrupted = false;
    let mut exit_code = 0;
    // Mirrors `drain_stream_human`: text deltas are written inline, and a single
    // trailing newline is emitted at the end only when the last one lacked it.
    let mut mid_line = false;

    loop {
        tokio::select! {
            biased;
            name = &mut signal, if !interrupted => {
                if let Some(name) = name {
                    eprintln!("[interrupted:received {name}, stopping the current run]");
                    interrupted = true;
                    agent.cancel();
                }
            }
            event = stream.next() => {
                let Some(event) = event else { break };
                // 落盘口径与 TUI 完全一致：同一个 `TurnLog`，不存在第二套映射。
                turn_log.feed(event.clone());
                if json {
                    let line = serde_json::to_string(&event).unwrap_or_else(|_| "{}".into());
                    let _ = writeln!(out, "{line}");
                } else {
                    record_human(&event, out, err, &mut mid_line);
                }
                // Both output modes report the same outcome: a cancelled run is
                // 130 and a failed one is 1, in `--json` as much as in the human
                // rendering. A silent 0 would make automation read a cancelled
                // run as a success.
                exit_code = exit_code.max(event_exit_code(&event));
                if is_terminal(&event) {
                    break;
                }
            }
        }
    }

    if !json && mid_line {
        let _ = out.write_all(b"\n");
    }
    exit_code
}

/// The exit code an event implies once the stream reaches it.
fn event_exit_code(event: &yi_agent_core::AgentEvent) -> i32 {
    match event {
        yi_agent_core::AgentEvent::Cancelled => 130,
        yi_agent_core::AgentEvent::Error(_) => 1,
        yi_agent_core::AgentEvent::Done {
            reason: yi_agent_core::DoneReason::Interrupted { .. },
        } => 1,
        _ => 0,
    }
}

/// Render one event in the human format. Returns the exit code it implies and
/// leaves the trailing-newline bookkeeping to the caller.
fn record_human<W: std::io::Write, E: std::io::Write>(
    event: &yi_agent_core::AgentEvent,
    out: &mut W,
    err: &mut E,
    mid_line: &mut bool,
) {
    match event {
        yi_agent_core::AgentEvent::AssistantText(t) => {
            let _ = out.write_all(t.as_bytes());
            *mid_line = !t.ends_with('\n');
        }
        yi_agent_core::AgentEvent::ToolCall { name, input, .. } => {
            let _ = writeln!(err, "[tool:{name}] {input}");
        }
        yi_agent_core::AgentEvent::ToolResult { id, result } => {
            let _ = writeln!(
                err,
                "[result:{id}] error={} content={:?}",
                result.is_error, result.content
            );
        }
        yi_agent_core::AgentEvent::ToolRetry { id } => {
            let _ = writeln!(err, "[tool-retry:{id}]");
        }
        yi_agent_core::AgentEvent::ProviderRetry {
            attempt,
            max,
            cause,
            ..
        } => match cause {
            // The stall line keeps its historical shape (no suffix) so existing
            // log scrapers stay valid; a timeout adds one.
            yi_agent_core::RetryCause::IdleStall => {
                let _ = writeln!(err, "[provider-retry:{attempt}/{max}]");
            }
            yi_agent_core::RetryCause::RequestTimeout => {
                let _ = writeln!(err, "[provider-retry:{attempt}/{max} timeout]");
            }
            yi_agent_core::RetryCause::RateLimited => {
                let _ = writeln!(err, "[provider-retry:{attempt}/{max} rate-limited]");
            }
            yi_agent_core::RetryCause::ServerError => {
                let _ = writeln!(err, "[provider-retry:{attempt}/{max} server-error]");
            }
            yi_agent_core::RetryCause::NetworkError => {
                let _ = writeln!(err, "[provider-retry:{attempt}/{max} network-error]");
            }
        },
        yi_agent_core::AgentEvent::Done { reason } => match reason {
            // Normal completion is already signaled by exit code 0; the
            // [done:EndTurn] line is noise on stderr and is suppressed to match
            // the TUI, which renders EndTurn as a silent separator.
            yi_agent_core::DoneReason::EndTurn => {}
            yi_agent_core::DoneReason::MaxTurns => {
                let _ = writeln!(err, "[done:{reason:?}]");
            }
            yi_agent_core::DoneReason::Interrupted { reason } => {
                let _ = writeln!(err, "[interrupted:{reason}]");
            }
        },
        yi_agent_core::AgentEvent::Cancelled => {
            let _ = writeln!(err, "[cancelled]");
        }
        yi_agent_core::AgentEvent::Error(e) => {
            let _ = writeln!(err, "[error:{e}]");
        }
        // 回退/降级（design §7）在**状态行级**给一行：headless 的等价物是 stderr
        // 的一行，与 TUI 的 Separator、app-server 的 `thread/notice` 同源。
        // 只展示、不进正文：CoT 本身（`ReasoningDelta`）在此不渲染，因为
        // 「只输出答案」是 headless 的既定契约（与 `DecodeDelta` 同处理）。
        yi_agent_core::AgentEvent::Notice { text, .. } => {
            let _ = writeln!(err, "[notice] {text}");
        }
        _ => {}
    }
}

/// Announces a startup reclaim sweep on stderr.
///
/// The store used to print this itself as it reclaimed. That write is unsafe
/// whenever the daemon is embedded: it shares the process -- and the terminal --
/// with the front end that started it, so a bare `eprintln!` landed in the
/// middle of a live TUI frame and smeared the input box's styling. The store now
/// only reports the count; whoever owns the terminal decides what to do with it.
/// A TUI renders it as a transcript notice, everyone else keeps this line.
fn report_reclaimed_orphans_to_stderr(reclaimed: usize) {
    report_reclaimed_orphans(&mut std::io::stderr(), reclaimed);
}

/// The writer-injectable core of [`report_reclaimed_orphans_to_stderr`].
fn report_reclaimed_orphans<W: std::io::Write>(out: &mut W, reclaimed: usize) {
    if reclaimed > 0 {
        let _ = writeln!(
            out,
            "yi-agent runtime: reclaimed {reclaimed} orphaned task(s)"
        );
    }
}

fn is_terminal(event: &yi_agent_core::AgentEvent) -> bool {
    matches!(
        event,
        yi_agent_core::AgentEvent::Done { .. }
            | yi_agent_core::AgentEvent::Cancelled
            | yi_agent_core::AgentEvent::Error(_)
    )
}

/// Watcher for the signals that mean "stop this run": `SIGINT` (Ctrl+C) and
/// `SIGTERM` (`kill`, supervisor shutdown, CI timeout). Yields the signal name
/// once; the caller stops listening afterwards, leaving a second signal to the
/// default disposition so `Ctrl+C Ctrl+C` still terminates immediately.
async fn shutdown_signal() -> Option<&'static str> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut int), Ok(mut term)) = (
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
        ) else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = int.recv() => Some("SIGINT"),
            _ = term.recv() => Some("SIGTERM"),
        }
    }
    #[cfg(windows)]
    {
        console_ctrl::wait_for_stop().await
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::future::pending().await
    }
}

/// Windows console control events mapped onto the process's graceful stop.
///
/// Windows has no POSIX signals: `SIGINT`/`SIGTERM` do not exist, and the
/// default console disposition kills the process before any in-flight work is
/// cancelled or any daemon can stop cleanly. A `SetConsoleCtrlHandler` routine
/// receives Ctrl+C, Ctrl+Break, console close, logoff and shutdown; each one is
/// routed to the same graceful stop the process already answers on Unix.
///
/// Compiled under `test` on every platform so the event-classification and
/// teardown-wait logic (`handle_headless_event`) is covered by cross-platform
/// unit tests; only the Win32 registration (`routine`, `install`,
/// `wait_for_stop`) is `#[cfg(windows)]`.
#[cfg(any(windows, test))]
mod console_ctrl {
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    #[cfg(windows)]
    use std::path::PathBuf;

    #[cfg(windows)]
    use windows_sys::Win32::Foundation::{FALSE, TRUE};
    #[cfg(windows)]
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
        SetConsoleCtrlHandler,
    };

    // The same Win32 `CTRL_*_EVENT` values (`windows_sys::Win32::System::Console`),
    // mirrored for non-Windows builds so the event classification compiles — and
    // its unit tests run — on every platform (`windows-sys` is a Windows-only
    // dependency). Windows always uses the constants above.
    #[cfg(not(windows))]
    const CTRL_C_EVENT: u32 = 0;
    #[cfg(not(windows))]
    const CTRL_BREAK_EVENT: u32 = 1;
    #[cfg(not(windows))]
    const CTRL_CLOSE_EVENT: u32 = 2;
    #[cfg(not(windows))]
    const CTRL_LOGOFF_EVENT: u32 = 5;
    #[cfg(not(windows))]
    const CTRL_SHUTDOWN_EVENT: u32 = 6;

    /// Signal names indexed by the handler's event tag; index 0 means "none".
    #[cfg(windows)]
    const NAMES: [&str; 6] = [
        "",
        "Ctrl+C",
        "Ctrl+Break",
        "Ctrl+Close",
        "Ctrl+Logoff",
        "Ctrl+Shutdown",
    ];

    /// The daemon socket a console-hosted daemon answers `Stop` on, if any.
    #[cfg(windows)]
    static DAEMON_SOCKET: OnceLock<PathBuf> = OnceLock::new();
    /// Whether a console event has already been claimed by the headless path.
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    /// The tag of the last console event, indexing [`NAMES`].
    static EVENT: AtomicU8 = AtomicU8::new(0);
    /// Wakes [`wait_for_stop`] when an event arrives.
    static NOTIFY: tokio::sync::Notify = tokio::sync::Notify::const_new();
    /// Guards the one-time `SetConsoleCtrlHandler` registration.
    #[cfg(windows)]
    static REGISTERED: OnceLock<()> = OnceLock::new();
    /// Set once the console daemon has finished its teardown (`supervisor.stop()`
    /// and the settings lease shutdown), so a close/logoff/shutdown handler can
    /// hold the process alive until cleanup is really done.
    static TEARDOWN_DONE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();

    /// Reply budget for the `Stop` request the handler issues. Bounded well
    /// below the 30s `CLIENT_REQUEST_TIMEOUT`: the OS gives a close/logoff/
    /// shutdown handler only a few seconds before killing the process.
    #[cfg(windows)]
    const STOP_BUDGET: Duration = Duration::from_secs(3);
    /// Total wall-clock budget the handler may spend (stop request plus waiting
    /// for teardown), kept under the ~5s Windows allows before it terminates
    /// the process.
    const HANDLER_BUDGET: Duration = Duration::from_millis(4500);

    fn teardown_state() -> &'static (Mutex<bool>, Condvar) {
        TEARDOWN_DONE.get_or_init(|| (Mutex::new(false), Condvar::new()))
    }

    /// Signals that teardown is complete and wakes any handler waiting on it.
    ///
    /// Called by the daemon's `serve` path once `supervisor.stop()` and the
    /// settings lease shutdown have finished, and by the headless `run` path
    /// once its turn log is flushed and the runtime detached.
    pub(super) fn signal_teardown_done() {
        let (lock, ready) = teardown_state();
        *lock.lock().expect("teardown mutex poisoned") = true;
        ready.notify_all();
    }

    /// Drop guard that signals teardown completion on scope exit.
    ///
    /// Installed at the top of the headless `run` path so every return — an
    /// early `?` as much as the normal end — releases a close/logoff/shutdown
    /// handler that is holding the process alive in [`wait_for_teardown`].
    /// (`std::process::exit` skips destructors, so the exit paths drop it first.)
    #[cfg(windows)]
    pub(super) struct TeardownSignal;

    #[cfg(windows)]
    impl Drop for TeardownSignal {
        fn drop(&mut self) {
            signal_teardown_done();
        }
    }

    /// Blocks until teardown completes or `budget` elapses.
    fn wait_for_teardown(budget: Duration) {
        if budget.is_zero() {
            return;
        }
        let (lock, ready) = teardown_state();
        let done = lock.lock().expect("teardown mutex poisoned");
        let _ = ready.wait_timeout_while(done, budget, |done| !*done);
    }

    fn event_index(ctrl_type: u32) -> u8 {
        match ctrl_type {
            CTRL_C_EVENT => 1,
            CTRL_BREAK_EVENT => 2,
            CTRL_CLOSE_EVENT => 3,
            CTRL_LOGOFF_EVENT => 4,
            CTRL_SHUTDOWN_EVENT => 5,
            _ => 0,
        }
    }

    /// Headless/TUI branch of [`routine`]: hands the event to `shutdown_signal`.
    ///
    /// Only the first event is claimed; a second one falls through to the
    /// default disposition so an impatient Ctrl+C still terminates the process.
    /// Returns `true` when the event was claimed.
    fn handle_headless_event(ctrl_type: u32) -> bool {
        let index = event_index(ctrl_type);
        if index == 0 {
            return false;
        }
        if CLAIMED.swap(true, Ordering::AcqRel) {
            return false;
        }
        let started = Instant::now();
        EVENT.store(index, Ordering::Release);
        NOTIFY.notify_one();
        // Close/logoff/shutdown kill the process the moment the handler returns,
        // exactly like the daemon branch above. Hold it until the headless run
        // reports its teardown (agent cancel, turn-log flush, runtime detach) or
        // the handler budget runs out, instead of letting Windows kill a run
        // that is still flushing.
        if index >= event_index(CTRL_CLOSE_EVENT) {
            let remaining = HANDLER_BUDGET.saturating_sub(started.elapsed());
            wait_for_teardown(remaining);
        }
        true
    }

    #[cfg(windows)]
    unsafe extern "system" fn routine(ctrl_type: u32) -> windows_sys::Win32::Foundation::BOOL {
        let index = event_index(ctrl_type);
        if index == 0 {
            return FALSE;
        }
        // A console daemon answers the stop request itself, synchronously: a
        // close/logoff/shutdown event ends in the process being terminated as
        // soon as handlers return, so handing the work to another thread would
        // lose the graceful stop.
        if let Some(socket) = DAEMON_SOCKET.get() {
            let started = Instant::now();
            let client = yi_agent_store::ipc::DaemonClient::with_socket(socket.clone());
            // `Stop` answers with `Stopping` before the daemon has finished
            // tearing down, and the default 30s reply budget would outlive the
            // OS's close wait, so bound the request.
            let _ = client.send_bounded(yi_agent_store::ipc::IpcRequest::Stop, STOP_BUDGET);
            // Close/logoff/shutdown kill the process the moment the handler
            // returns, so hold it here until the main thread's teardown
            // (`supervisor.stop()`, settings lease shutdown) reports completion
            // or the handler budget runs out. (Indices 3..=5 are close, logoff,
            // shutdown.)
            if index >= event_index(CTRL_CLOSE_EVENT) {
                let remaining = HANDLER_BUDGET.saturating_sub(started.elapsed());
                wait_for_teardown(remaining);
            }
            return TRUE;
        }
        // Headless/TUI process: hand the event to `shutdown_signal`.
        if handle_headless_event(ctrl_type) {
            TRUE
        } else {
            FALSE
        }
    }

    /// Registers the console handler once. With `Some(socket)` every stop event
    /// sends the daemon's IPC `Stop` request against that socket.
    #[cfg(windows)]
    pub(super) fn install(socket: Option<PathBuf>) {
        if let Some(socket) = socket {
            let _ = DAEMON_SOCKET.set(socket);
        }
        REGISTERED.get_or_init(|| {
            // SAFETY: `routine` has the `PHANDLER_ROUTINE` signature and lives
            // for the whole process; `add = TRUE` registers it with the system.
            unsafe {
                SetConsoleCtrlHandler(Some(routine), TRUE);
            }
        });
    }

    /// Installs the handler and waits for the first stop event's name.
    #[cfg(windows)]
    pub(super) async fn wait_for_stop() -> Option<&'static str> {
        install(None);
        NOTIFY.notified().await;
        let index = EVENT.load(Ordering::Acquire);
        if index == 0 {
            return None;
        }
        Some(NAMES[index as usize])
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::mpsc;

        /// A close-class event (close, logoff, shutdown) ends in the process
        /// being terminated the moment the handler returns, so the handler must
        /// hold it until the headless run signals teardown — and must come back
        /// once that signal arrives, inside the OS handler budget.
        #[test]
        fn headless_close_event_waits_for_teardown_within_handler_budget() {
            let (tx, rx) = mpsc::channel();
            let handle = std::thread::spawn(move || {
                let _ = tx.send(handle_headless_event(CTRL_CLOSE_EVENT));
            });

            std::thread::sleep(Duration::from_millis(100));
            assert!(
                !handle.is_finished(),
                "close-class console event must wait for teardown before returning"
            );

            let signaled = Instant::now();
            signal_teardown_done();
            let claimed = rx
                .recv_timeout(HANDLER_BUDGET / 2)
                .expect("handler must wake once teardown is signaled");
            assert!(claimed, "the first event must be claimed");
            assert!(
                signaled.elapsed() < HANDLER_BUDGET,
                "handler must return within HANDLER_BUDGET after teardown"
            );
            handle.join().unwrap();
        }
    }
}

/// 根据 `naked` flag 构建 headless 模式用的工具集和 system prompt。
///
/// `naked = true`:不注册任何工具,不加载 skills,`system_prompt = None`(裸模型)。
/// `naked = false`:与 TUI `run_agent` 对齐 — 注册内置工具、加载 skills、
/// 注册 SkillTool、解析默认 prompt + 当前日期 + skills catalog。
fn build_headless_setup(config: &config::Config, naked: bool) -> Result<HeadlessSetup> {
    build_headless_setup_for_workspace(config, naked, config.workdir.clone())
}

fn build_headless_setup_for_workspace(
    config: &config::Config,
    naked: bool,
    workspace: std::path::PathBuf,
) -> Result<HeadlessSetup> {
    yi_agent_runtime::bootstrap::build_tool_setup_in(
        config,
        naked,
        std::slice::from_ref(&workspace),
    )
}

/// 未配置模型时给 `yi-agent run` 的一句可读指引；就绪则 `None`。
///
/// 判定基于 `run` 实际加载出的配置（含全局 `.env`、进程环境变量与 CLI 覆盖），
/// 避免「桌面/环境变量已配好却被拦下」的误判。
/// `usable` 为真表示配置足以发起一次对话；为假时给出可操作的指引。
///
/// 参数名刻意用 `usable` 而不是 `configured`：调用点应传入
/// `models::is_usable(&config)` 的**原值**。写成 `!is_usable(..)` 会把判断整个
/// 反转——曾经就是这样，导致「清单里配好模型」的机器反而报未配置。
pub(crate) fn unconfigured_guidance(usable: bool) -> Option<String> {
    if usable {
        None
    } else {
        Some(
            "尚未配置模型：请运行 `yi-agent` 完成初始化，或在设置中配置模型条目\
             （也可用 `--provider`/`--model`/`--api-key` 显式指定）。"
                .to_string(),
        )
    }
}

/// Run agent non-interactively: drain AgentEvent stream to stdout/stderr.
/// Used for headless CLI usage and end-to-end real-LLM testing.
fn run_headless(
    cli: Cli,
    prompt: Option<String>,
    json: bool,
    from_stdin: bool,
    naked: bool,
    subagents: bool,
    resume: Option<String>,
) -> Result<()> {
    // A close/logoff/shutdown console event on Windows holds the handler until
    // the run signals teardown; bind the guard first so every early return and
    // the explicit `process::exit` paths below release it.
    #[cfg(windows)]
    let teardown_signal = console_ctrl::TeardownSignal;

    // 迁移必须在 `config::load` 之前：它决定了 `workdir` 从哪读。
    // 不弹引导——headless 可能跑在管道里，弹了会挂死在 stdin 上。
    let _ = prepare_environment();
    // Headless is a production host too: bind the live source so a settings save
    // that lands mid-run reaches the next safe point instead of the next process.
    // 保留未解析的 `raw_config`：resume 若恢复出会话模型覆盖，必须从 `raw_config`
    // 重新解析，而不是在已填入默认条目的 `config` 上二次解析——否则默认条目的
    // `context_length` / `compact_threshold` / `model_max_images` 会泄漏给未声明
    // 这些字段的会话模型。
    let (config, settings_binding) = config::load_lenient_with_binding(&cli)?;
    let raw_config = config.clone();
    let catalog = yi_agent_runtime::models::load_catalog();
    let mut config = yi_agent_runtime::models::resolve_effective(&config, &catalog, None);

    // Resolve prompt: explicit stdin flag > no prompt arg > prompt arg
    let prompt_text = match (from_stdin, prompt) {
        (true, _) | (false, None) => {
            let mut buf = String::new();
            std::io::stdin().read_line(&mut buf)?;
            buf.trim_end_matches('\n').to_string()
        }
        (false, Some(p)) => p,
    };
    if prompt_text.is_empty() {
        anyhow::bail!("empty prompt");
    }

    if subagents && naked {
        anyhow::bail!("--subagents cannot be combined with --naked");
    }

    // 会话存储：resume 用既有的那份，否则新开一条。与 TUI 同一套 store，
    // 所以 `run` 跑过的会话之后能被 `resume` / TUI 接上。
    //
    // 建失败不阻断：headless 的首要职责是把这一问跑完并输出，落盘是附加价值。
    //
    // Built **before** the runtime attach, because the runtime root is this
    // conversation's container: attaching needs the conversation's stable key, and
    // a second, process-keyed root would be a parent no turn was ever opened for.
    //
    // resume 的会话 id 先解析出来：随后要读它的 meta 来恢复模型 / effort，
    // 而 `build_provider` 与工具装配都在那之后。硬编码 `resolve_effective(None)`
    // 会让 `run --resume` 静默回落到清单默认，与交互式 `resume` 分叉。
    let resume_thread_id = match resume.as_deref() {
        Some(spec) => {
            let store = yi_agent_app_server::thread_store::ThreadStore::new(&config.workdir);
            Some(resume::resolve_thread_id(&store, spec)?)
        }
        None => None,
    };
    let session_store = match resume_thread_id.as_deref() {
        Some(id) => Some(
            crate::session_store::TuiSessionStore::open(&config.workdir, id)
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        ),
        None => {
            let model = config.model.clone();
            match crate::session_store::TuiSessionStore::create_new(
                &config.workdir,
                &model,
                yi_agent_app_server::thread_store::ThreadMode::Normal,
                // The sandbox this conversation starts under, recorded with it:
                // a later settings change must not re-open it wider.
                config.sandbox,
                config.sandbox_promotable,
            ) {
                Ok(store) => Some(store),
                Err(e) => {
                    eprintln!("[yi-agent] 本次会话不落盘: {e}");
                    None
                }
            }
        }
    };
    let conversation_key = session_store
        .as_ref()
        .map(|store| store.thread_id().to_string());

    // 恢复会话级模型 / effort：与 TUI 的 `run_resume` 走**同一套**解析优先级
    // （显式 `--model` / 整包注入压过历史，历史条目已删则回落默认）。
    // 先升格崩溃残留的 partial，再读种子——顺序与 TUI 的 `open_resumed_session`
    // 一致，`load_seed_with_meta` 才能看到完整历史。
    let mut seed_messages = Vec::new();
    let mut seed_usage = None;
    if let Some(store) = session_store.as_ref()
        && resume.is_some()
    {
        if let Err(e) = store.promote_pending() {
            eprintln!("[yi-agent] 未能升格未收尾的轮次: {e}");
        }
        let seed = store.load_seed_with_meta()?;
        seed_messages = seed.messages;
        seed_usage = seed.usage;
        // 只有恢复出真实的会话覆盖时才从 `raw_config` 重解析：避免把默认条目
        // 的 `context_length` / `model_max_images` 泄漏给未声明这些字段的会话模型。
        if seed.model_ref.is_some() || seed.reasoning_effort.is_some() {
            let (resolved, _, restored_effort) = resolve_resumed_session_overrides(
                &raw_config,
                &catalog,
                cli.model.is_some(),
                seed.model_ref.as_deref(),
                seed.reasoning_effort.as_deref(),
            );
            config = resolved;
            // headless 没有 `LiveRebuild`，恢复的 effort 只能落进
            // `config.reasoning_effort`（TUI 走 `session_effort_override`）。
            // 它是**本进程一次性**的配置，没有后续读回，因此不会像 TUI 那样
            // 把旧覆盖误当成条目默认；`/effort default` 在 headless 里也不存在。
            if let Some(effort) = restored_effort {
                config.reasoning_effort = Some(effort);
            }
        }
    }
    if let Some(line) = unconfigured_guidance(yi_agent_runtime::models::is_usable(&config)) {
        eprintln!("{line}");
        // `process::exit` skips destructors: release a waiting console handler.
        #[cfg(windows)]
        drop(teardown_signal);
        std::process::exit(1);
    }

    let headless_runtime = if subagents {
        let runtime = attach_headless_runtime(&cli, &config, conversation_key.as_deref())?;
        // `yi-agent run` owns the terminal and streams its own diagnostics, so
        // the reclaim line keeps its historical home here.
        if let Some(reclaimed) = runtime
            .embedded_daemon
            .as_ref()
            .map(|daemon| daemon.reclaimed_orphans())
        {
            report_reclaimed_orphans_to_stderr(reclaimed);
        }
        if let Err(error) = activate_headless_runtime_root(&runtime, &prompt_text) {
            // `run` 是一次性调用：不因激活失败丢掉整轮。工具常驻，调用时报告原因。
            eprintln!("[yi-agent] 子 agent 运行时未激活: {error}");
        }
        Some(runtime)
    } else {
        None
    };
    let workdir = headless_runtime
        .as_ref()
        .map(|runtime| runtime.attached_root.workspace.path.clone())
        .unwrap_or_else(|| config.workdir.clone());
    // Headless mode: auto-allow non-blacklisted tools (yolo behavior)
    let checker = yi_agent_runtime::bootstrap::load_permission_checker(&workdir, true)?;
    let (decision_tx, decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    // Headless mode has no confirmation UI. Closing the sender makes a
    // blacklisted command resolve as Deny instead of waiting forever.
    drop(decision_tx);

    let provider = yi_agent_runtime::bootstrap::build_provider(&config)?;

    let mut runtime_caller: Option<crate::tui::subagents::CallerContext> = None;
    let setup = match &headless_runtime {
        Some(runtime) => {
            // One caller for this run, bound to the agent's live session right
            // after the agent is built below. A `fork:true` spawn in `run` mode
            // reads this handle at call time.
            let caller = crate::tui::subagents::CallerContext::unbound();
            let setup = build_headless_root_tools(
                &config,
                runtime.socket_path.clone(),
                &runtime.attached_root,
                caller.clone(),
            )?;
            runtime_caller = Some(caller);
            setup
        }
        None => build_headless_setup(&config, naked)?,
    };
    let tools = setup.tools;

    let agent_config =
        yi_agent_runtime::bootstrap::build_agent_config(&config, setup.system_prompt);
    let live_settings = yi_agent_runtime::bootstrap::live_source_for(
        &config,
        setup.catalog.as_ref(),
        Some(&settings_binding),
    );
    let mcp = setup.mcp;

    // resume 的种子已在解析模型 / effort 时提前读过（见上）：升格崩溃残留后
    // `load_seed_with_meta` 一并带回 messages 与 usage。这里不再重复打开。

    let rt = tokio::runtime::Runtime::new()?;
    let exit_code = rt.block_on(async move {
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let mut session = yi_agent_core::Session::from_messages(seed_messages);
        seed_session_usage(&mut session, seed_usage);
        let session_handle = Arc::new(std::sync::Mutex::new(session));

        let mut agent = yi_agent_runtime::bootstrap::attach_live_source(
            yi_agent_core::Agent::new(provider, tools, agent_config)
                .with_permission(checker, decision_rx)
                .with_session_arc(Arc::clone(&session_handle)),
            live_settings,
        );
        // The delegation tools were assembled with `runtime_caller`; binding it to
        // this agent's live session makes a `fork:true` spawn read the caller's
        // transcript at call time.
        if let Some(caller) = &runtime_caller {
            caller.bind(agent.session_handle());
        }

        let prompt_for_log = prompt_text.clone();

        // The delegation tools were registered while this agent's tool set was
        // assembled (`build_headless_root_tools`). One registration, no per-turn
        // secret: `run` is a single turn, and the tools resolve their root at call
        // time. A conversation that never attached simply has no such tools, which
        // is the `--naked` shape.
        // Tracked, not plain: "the execution stopped" must be an observation this
        // process can back up, not a claim made while dropping a stream.
        let tracked = match agent
            .run_tracked_blocks(vec![yi_agent_core::ContentBlock::Text(prompt_text)])
            .await
        {
            Ok(tracked) => tracked,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        };
        let stream = tracked.events;

        let mut turn_log = crate::turn_log::TurnLog::new(session_store.as_ref().map(|s| {
            yi_agent_app_server::translate::Translator::new(
                s.thread_id().to_string(),
                s.baseline_totals(),
            )
        }));
        turn_log.begin_turn();

        let stdout = std::io::stdout();
        let stderr = std::io::stderr();
        let mut out = stdout.lock();
        let mut err = stderr.lock();
        let code =
            drain_with_signals(stream, &mut out, &mut err, json, &agent, &mut turn_log).await;

        // The run's control owns its task tree, and dropping it cancels the run, so
        // it has to outlive the drain. Nothing is retired afterwards: there is no
        // turn record to close any more.
        let _run_control = tracked.control;

        // 落盘。与 TUI 一样挂在 stream 结束上而不是 `Done`：取消路径不发 Done。
        if let Some(store) = session_store.as_ref() {
            let messages = agent
                .session_handle()
                .lock()
                .map(|s| s.messages().to_vec())
                .unwrap_or_default();
            if let Some((items, usage, usage_total)) = turn_log.finish(&prompt_for_log, true) {
                if let Err(e) = store.append_turn(&items, &messages, usage, usage_total) {
                    eprintln!("[yi-agent] 落盘失败（对话继续）: {e}");
                }
                if let Err(e) = store.touch(&prompt_for_log) {
                    eprintln!("[yi-agent] 更新 meta 失败: {e}");
                }
                // 与 `touch` 同级：`sort_key()` 优先 `last_input_at`，不写它
                // `--last` / `threads` 就看不到这轮真实输入。
                if let Err(e) = store.mark_input() {
                    eprintln!("[yi-agent] 更新输入时间失败: {e}");
                }
            }
        }
        code
    });

    // Close MCP server connections on a running reactor so the child processes
    // are reaped; `std::process::exit` below would skip destructors. Done after
    // `block_on` so it also covers the early-error exit path.
    if let Some(manager) = &mcp {
        rt.block_on(manager.shutdown());
    }

    if let Some(runtime) = headless_runtime {
        // The detach comes first: the root is closed while this process is still a
        // live client. Both the success and the failure path land here -- a run that
        // errored still owns whatever work it started.
        detach_headless_runtime_root(&runtime);
        let _embedded_daemon = runtime.embedded_daemon.as_ref();
        drop(runtime);
    }
    // Teardown (turn-log flush, MCP shutdown, runtime detach) is complete:
    // release a close/logoff/shutdown console handler waiting on it. The
    // explicit drop also covers `process::exit` skipping destructors.
    #[cfg(windows)]
    drop(teardown_signal);
    std::process::exit(exit_code);
}

/// Rebuild the driver's agent around an existing session `Arc`.
///
/// Every `/clear`, `/compact`, `/model`, MCP-refresh and runtime-attach in the
/// TUI driver goes through here for one reason: the session `Arc` must survive
/// the rebuild. The delegation tools' [`crate::tui::subagents::CallerContext`]
/// is bound to that `Arc` after the runtime attaches, and `spawn_agent{fork}`
/// re-reads it live on each call. Swapping in a fresh session would leave the
/// bound handle pointing at a discarded transcript, so a later `fork:true` would
/// silently see the wrong conversation (or none).
#[allow(dead_code)] // Static facade: the tests and rebuilds without a live source use it.
fn rebuild_driver_agent(
    provider: Arc<dyn Provider>,
    tools: Arc<yi_agent_core::ToolRegistry>,
    config: yi_agent_core::AgentConfig,
    checker: Arc<yi_agent_core::permission::PermissionChecker>,
    decision_rx: Arc<
        tokio::sync::Mutex<tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>>,
    >,
    session: Arc<std::sync::Mutex<yi_agent_core::Session>>,
) -> yi_agent_core::Agent {
    rebuild_driver_agent_with_live_settings(
        provider,
        tools,
        config,
        checker,
        decision_rx,
        session,
        None,
    )
}

/// [`rebuild_driver_agent`] plus the session's live runtime-settings source.
///
/// Every rebuild replaces the `Agent` value, so the source has to be reattached
/// here rather than once at start-up (see `LiveRebuild::live_settings`).
#[allow(clippy::too_many_arguments)]
fn rebuild_driver_agent_with_live_settings(
    provider: Arc<dyn Provider>,
    tools: Arc<yi_agent_core::ToolRegistry>,
    config: yi_agent_core::AgentConfig,
    checker: Arc<yi_agent_core::permission::PermissionChecker>,
    decision_rx: Arc<
        tokio::sync::Mutex<tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>>,
    >,
    session: Arc<std::sync::Mutex<yi_agent_core::Session>>,
    live_settings: Option<yi_agent_core::live_settings::SharedSettingsSource>,
) -> yi_agent_core::Agent {
    let agent = yi_agent_core::Agent::new(provider, tools, config)
        .with_session_arc(session)
        .with_permission(checker, decision_rx);
    yi_agent_runtime::bootstrap::attach_live_source(agent, live_settings)
}

/// The live provider + agent config every driver rebuild is built from.
///
/// They are bundled into one struct on purpose. `provider` bakes in
/// construction-time state that a rebuild **must not** silently keep from a
/// previous model: the base URL / API key, the `reasoning_effort` the provider
/// self-fills when a request omits the field (so "clear the override" must fall
/// back to the *new* entry's default, not the old provider's baked value), and
/// the per-(base_url, model, channel) effort-rejection cache. Both fields must
/// therefore change together, which is why `apply_selection` writes them in one
/// step and is the only way the model is switched.
///
/// Bug this rules out: `/model X` then `/effort default` rebuilt the agent
/// against the `/model`-era provider, so the request omitted the field and the
/// OLD provider re-injected the PREVIOUS model's effort (Task 8 review R1).
#[derive(Clone)]
struct LiveRebuild {
    provider: Arc<dyn Provider>,
    config: yi_agent_core::AgentConfig,
    /// The session's live runtime-settings source, if this process loaded a
    /// binding. Carried on the rebuild state (not just the first agent) so every
    /// `/model`, `/effort`, `/clear`, `/compact` and MCP refresh keeps it: the
    /// agent value is replaced each time, and a dropped source would freeze the
    /// session at its start-up values with no visible symptom.
    live_settings: Option<yi_agent_core::live_settings::SharedSettingsSource>,
    /// The **session** effort override (`/effort <tier>`), or `None` when there
    /// is none. Kept apart from the entry default so a `/model` switch cannot
    /// erase it: design §4.2's precedence is 会话覆盖 → 条目默认 → 未设置, and a
    /// model switch changes level 2 only.
    session_effort_override: Option<String>,
    /// The **current catalog entry's** default effort (level 2), seeded from the
    /// startup config (already resolved by `models::resolve_effective`) and
    /// refreshed by every `apply_selection`. The request field is always
    /// `session_effort_override.or(entry_effort)`.
    entry_effort: Option<String>,
}

impl LiveRebuild {
    #[allow(dead_code)] // Static facade for callers/tests without a live source.
    fn new(provider: Arc<dyn Provider>, config: yi_agent_core::AgentConfig) -> Self {
        Self::with_live_settings(provider, config, None)
    }

    /// [`Self::new`] plus the session's live runtime-settings source.
    fn with_live_settings(
        provider: Arc<dyn Provider>,
        config: yi_agent_core::AgentConfig,
        live_settings: Option<yi_agent_core::live_settings::SharedSettingsSource>,
    ) -> Self {
        // Startup carries no session override (the TUI starts with `/effort`
        // unset), and the config's effort is the resolved entry default.
        Self::with_live_settings_and_effort_override(provider, config, live_settings, None)
    }

    /// [`Self::with_live_settings`] plus a **resumed** session effort override.
    ///
    /// `config.gen_params.reasoning_effort` is taken to be the catalog entry
    /// default (level 2) — the caller passes the config straight out of
    /// `resolve_effective`, never a value already overwritten with the override.
    /// That is what keeps `entry_effort` correct: the historical `/effort`
    /// override goes **only** into `session_effort_override`, so a later
    /// `/effort default` falls back to the entry default instead of to `None` or
    /// to the stale override. The request field still starts at
    /// `override.or(entry)` so the first request after resume already sends the
    /// restored tier.
    fn with_live_settings_and_effort_override(
        provider: Arc<dyn Provider>,
        config: yi_agent_core::AgentConfig,
        live_settings: Option<yi_agent_core::live_settings::SharedSettingsSource>,
        session_effort_override: Option<String>,
    ) -> Self {
        let entry_effort = config.gen_params.reasoning_effort.clone();
        let mut config = config;
        config.gen_params.reasoning_effort =
            session_effort_override.clone().or(entry_effort.clone());
        Self {
            provider,
            config,
            live_settings,
            session_effort_override,
            entry_effort,
        }
    }

    /// 会话启动/driver 重启时的唯一入口：同时给出**条目默认配置**与**恢复的
    /// `/effort` 覆盖**，并返回驱动首帧该用的 agent 配置。
    ///
    /// 存在的唯一理由是让「先记条目默认、再应用覆盖」这个顺序**无法写错**。
    /// 上一版把顺序留给调用方（先 cast `agent_config` 再原样传进来），结果生产
    /// 路径传进来的正是已经写进覆盖的配置，`entry_effort` 被污染，`/effort
    /// default` 永远回落到旧覆盖；而单测手工构造的是「条目默认配置」，恰好绕开
    /// 了这条路径，于是测试全绿、缺陷仍在。
    ///
    /// 因此这里**只读条目默认**，覆盖只作为参数进入 `session_effort_override`；
    /// 返回的配置已按 `override.or(entry)` 写好请求字段，故 resume 后首个请求
    /// 就带恢复档位，而 `rebuild()` 一直沿用同一份 `self.config`，首帧与后续
    /// 重建不会分叉。
    fn start_for_session(
        provider: Arc<dyn Provider>,
        entry_config: yi_agent_core::AgentConfig,
        live_settings: Option<yi_agent_core::live_settings::SharedSettingsSource>,
        session_effort_override: Option<String>,
    ) -> (Self, yi_agent_core::AgentConfig) {
        let live = Self::with_live_settings_and_effort_override(
            provider,
            entry_config,
            live_settings,
            session_effort_override,
        );
        let first_request = live.config.clone();
        (live, first_request)
    }

    /// Apply a catalog selection produced by `resolve_effective`: adopt the
    /// provider built for `effective` and the model + entry-default effort it
    /// resolved. Returns the newly assembled agent.
    ///
    /// Only level 2 (条目默认) changes: a session `/effort` override survives the
    /// switch (design §4.2), and the request field is recomputed as
    /// `override.or(entry)` — never overwritten with the entry value alone.
    /// The app-server's `SessionCommand::SetModel` does the same (clone the
    /// agent config, overwrite just `model`), so the two consumers agree.
    fn apply_selection(
        &mut self,
        effective: &config::Config,
        provider: Arc<dyn Provider>,
        tools: Arc<yi_agent_core::ToolRegistry>,
        checker: Arc<yi_agent_core::permission::PermissionChecker>,
        decision_rx: Arc<
            tokio::sync::Mutex<
                tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>,
            >,
        >,
        session: Arc<std::sync::Mutex<yi_agent_core::Session>>,
    ) -> yi_agent_core::Agent {
        self.config.model = effective.model.clone();
        self.config.compact_threshold = {
            let window = yi_agent_runtime::config::combine_context_length(
                effective.max_context_length,
                effective.model_context_length,
            );
            let threshold =
                yi_agent_runtime::config::compact_threshold_for(window, effective.compact_ratio);
            (effective.compact_ratio > 0 && threshold > 0).then_some(threshold)
        };
        self.config.request_max_images = effective.model_max_images.map(|n| n as usize);
        self.entry_effort = effective.reasoning_effort.clone();
        self.config.gen_params.reasoning_effort = self
            .session_effort_override
            .clone()
            .or(self.entry_effort.clone());
        self.provider = provider;
        self.rebuild(tools, checker, decision_rx, session)
    }

    /// Set (or clear, with `None`) the session effort override, keeping the
    /// current provider. Effort is a request-level parameter
    /// (`GenParams.reasoning_effort`); rebuilding the provider would throw away
    /// the channel probe cache and the effort-rejection cache for nothing.
    ///
    /// The override is stored and the request field recomputed as
    /// `override.or(entry)`, so `/effort default` reclaims the *current entry's*
    /// default (design §4.2 level 2) instead of sending no field at all.
    fn set_effort(&mut self, effort: Option<String>) {
        self.session_effort_override = effort;
        self.config.gen_params.reasoning_effort = self
            .session_effort_override
            .clone()
            .or(self.entry_effort.clone());
    }

    /// Reassemble the agent from the current provider + config, reusing the
    /// caller's session `Arc` (see [`rebuild_driver_agent`]).
    fn rebuild(
        &self,
        tools: Arc<yi_agent_core::ToolRegistry>,
        checker: Arc<yi_agent_core::permission::PermissionChecker>,
        decision_rx: Arc<
            tokio::sync::Mutex<
                tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>,
            >,
        >,
        session: Arc<std::sync::Mutex<yi_agent_core::Session>>,
    ) -> yi_agent_core::Agent {
        rebuild_driver_agent_with_live_settings(
            Arc::clone(&self.provider),
            tools,
            self.config.clone(),
            checker,
            decision_rx,
            session,
            self.live_settings.clone(),
        )
    }
}

/// 向旁支请求一次父变更屏障。
///
/// 返回的 permit 必须在主操作**成功之后**才 `commit`;提前 drop 就等价于
/// 「主操作失败,回滚」，旧旁支继续可用。拿不到 permit（没有旁支能力、调度
/// 已退出、或超时）时返回 `None`，主操作照常进行。
async fn side_parent_barrier(
    commands: &Option<tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>>,
) -> Option<crate::side_driver::ParentChangePermit> {
    let commands = commands.as_ref()?;
    let (reply, outcome) = tokio::sync::oneshot::channel();
    commands
        .send(crate::side_driver::SideDriverCommand::ParentBarrier {
            reason: yi_agent_runtime::side_conversation::CloseReason::ParentCleared,
            reply,
        })
        .await
        .ok()?;
    // 屏障只是逻辑状态,不该拖住清空:1 秒够调度回合应一次命令。
    tokio::time::timeout(std::time::Duration::from_secs(1), outcome)
        .await
        .ok()?
        .ok()
}

/// 把父会话的当前状态重新发布给旁支。
///
/// 每个改变「父会话有效来源」的入口都必须调用它:模型切换、effort 切换、
/// compact、clear、MCP 刷新。发布走 `begin_update` + `commit`,读侧因此永远
/// 不会看到「新 provider + 旧 config」这种半更新状态。
fn publish_side_source(
    publisher: Option<&Arc<yi_agent_runtime::side_conversation::SideSourcePublisher>>,
    agent: &yi_agent_core::Agent,
    primary: &std::path::Path,
) {
    let Some(publisher) = publisher else {
        return;
    };
    let Ok(update) = publisher.begin_update() else {
        // 另一个更新正在进行:放弃这一次,下一次重建会再发布。绝不能在这里
        // 强行覆盖,那会让读侧读到混搭的来源。
        return;
    };
    let bindings = agent.snapshot_bindings();
    let revision = publisher.revision().unwrap_or(1).saturating_add(1);
    let config = bindings
        .effective_config
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let source = yi_agent_runtime::side_conversation::EffectiveSideSource {
        session: bindings.session,
        provider: bindings.provider,
        // 与启动路径同一条规则:父 config 是主会话的口吻,旁支必须在末尾追加
        // 只读策略,否则模型会把继承来的父任务当成自己的待办继续执行。
        //
        // 这里用的是**父会话真正发出去的那份**配置(agent 的生效缓存),不是
        // 装配时的快照:设置页改过的 prompt/预算必须被旁支继承,而重算一遍
        // 会重新扫描项目规则与 skills——那正是旁支不该做的外部读取。
        config: yi_agent_core::side_agent_config(&config),
        primary: primary.to_path_buf(),
        revision,
        generation: 1,
        provider_gate: bindings.provider_gate,
        // 快照要读的权威缓存:与 `snapshot()` 里「读缓存盖掉 config」同一份。
        effective_config: Some(bindings.effective_config),
    };
    update.commit(source);
}

/// 从启动时的生效配置与已装配的 `Agent` 构造 `/context` 的元数据快照。
///
/// 与 app-server 的 `build_context_metadata` 同一口径：
/// - `context_window` 由模型声明窗口与用户全局软上限合并
///   （`combine_context_length`）；两边都未设置时回落到 200_000 兜底并把
///   `context_window_is_default` 置真。
/// - `model_context_length` 只记模型声明窗口，供 `/context` 热路径与实时软上限
///   重新合并。
/// - `compact_threshold` 归一化 `Some(0)` → `None`（自动压缩关闭）。
/// - `system_prompt_tokens` 取装配时写进 `AgentConfig` 的那一份估算。
fn build_context_metadata(
    cfg: &yi_agent_runtime::config::RuntimeConfig,
    agent: &yi_agent_core::Agent,
) -> yi_agent_core::ContextMetadata {
    let model_window = cfg.model_context_length.filter(|&v| v > 0);
    let user_max = cfg.max_context_length.filter(|&v| v > 0);
    let window = yi_agent_runtime::config::combine_context_length(user_max, model_window);
    let (builtin_tools, mcp_tools) =
        yi_agent_core::context_status::summarize_tools(&agent.tools().schemas());
    let agent_cfg = agent.config();
    yi_agent_core::ContextMetadata {
        model: agent_cfg.model.clone(),
        context_window: window,
        context_window_is_default: user_max.is_none() && model_window.is_none(),
        model_context_length: model_window,
        compact_threshold: agent_cfg.compact_threshold.filter(|&v| v > 0),
        compact_ratio: Some(cfg.compact_ratio),
        request_max_images: agent_cfg.request_max_images.map(|v| v as u32),
        preserve_thinking: agent_cfg.preserve_thinking,
        system_prompt_tokens: agent_cfg
            .system_prompt
            .as_deref()
            .map(yi_agent_core::token_estimate::estimate_text_tokens)
            .unwrap_or(0) as u32,
        builtin_tools,
        mcp_tools,
    }
}

/// `/model` 成功后刷新「跟随模型」的元数据（窗口 / 阈值 / 比例 / 图片上限）。
///
/// `apply_selection` 只改 `AgentConfig.model` 与 effort，不动阈值；那份阈值仍
/// 是启动时按旧模型算出的，不同步就会让 `/context` 按旧分母报余量。
fn sync_model_metadata(
    inspector: &yi_agent_core::ContextInspector,
    effective: &yi_agent_runtime::config::RuntimeConfig,
) {
    let model_window = effective.model_context_length.filter(|&v| v > 0);
    let user_max = effective.max_context_length.filter(|&v| v > 0);
    let window = yi_agent_runtime::config::combine_context_length(user_max, model_window);
    let threshold =
        yi_agent_runtime::config::compact_threshold_for(window, effective.compact_ratio);
    inspector.update_metadata(|m| {
        m.model = effective.model.clone();
        m.context_window = window;
        m.context_window_is_default = user_max.is_none() && model_window.is_none();
        m.model_context_length = model_window;
        m.compact_threshold = (effective.compact_ratio > 0 && threshold > 0).then_some(threshold);
        m.compact_ratio = Some(effective.compact_ratio);
        m.request_max_images = effective.model_max_images;
    });
}

/// MCP 重载 / 刷新成功后，从重建的 agent 重算内置 / MCP 两个工具桶。
fn sync_tool_buckets(inspector: &yi_agent_core::ContextInspector, agent: &yi_agent_core::Agent) {
    let (builtin_tools, mcp_tools) =
        yi_agent_core::context_status::summarize_tools(&agent.tools().schemas());
    inspector.update_metadata(|m| {
        m.builtin_tools = builtin_tools;
        m.mcp_tools = mcp_tools;
    });
}

/// 启动时发布的旁支来源。
///
/// 必须携带 **resume 进来的历史**:driver 走到首帧 `publish_side_source`
/// 之前，用户完全可能已经敲了 `/side`；用一个空 `Session` 会把「明明有一整段
/// 历史」报成 parent_not_started。这是本函数存在的唯一理由，抽出来是为了让
/// 测试跑的正是生产调用点，而不是一个平行实现。
fn side_startup_source(
    agent_config: &yi_agent_core::AgentConfig,
    provider: Arc<dyn Provider>,
    primary: std::path::PathBuf,
    initial_messages: &[yi_agent_core::Message],
    initial_usage: Option<crate::session_store::SeedUsage>,
) -> yi_agent_runtime::side_conversation::EffectiveSideSource {
    let mut seeded = yi_agent_core::Session::from_messages(initial_messages.to_vec());
    seed_session_usage(&mut seeded, initial_usage);
    side_source_snapshot_with_session(
        agent_config,
        provider,
        primary,
        Arc::new(std::sync::Mutex::new(seeded)),
    )
}

/// 把 resume 载入的用量基线灌进 session。两字段同源写入，避免一个有一个没有。
fn seed_session_usage(
    session: &mut yi_agent_core::Session,
    usage: Option<crate::session_store::SeedUsage>,
) {
    let Some(usage) = usage else { return };
    session.set_last_input_tokens(Some(usage.prompt_total_tokens));
    session.set_last_output_tokens(Some(usage.output_tokens));
}

/// 同上,但直接复用主 driver 真实持有的那个 session `Arc`。
///
/// 发布器在 TUI 启动**之前**就发布一次来源,而这时的历史可能是 resume 带进来
/// 的。如果只发布一个空 `Session`,用户一进 TUI 就敲 `/side`（driver 还没走到
/// 首帧的 `publish_side_source`）会得到「当前对话还没有内容，请先发送一条消息后再使用旁支」——明明刚
/// resume 了一整个会话。传真实 `Arc` 让这条窗口消失,而不是靠「用户不会那么快」。
fn side_source_snapshot_with_session(
    agent_config: &yi_agent_core::AgentConfig,
    provider: Arc<dyn Provider>,
    primary: std::path::PathBuf,
    session: Arc<std::sync::Mutex<yi_agent_core::Session>>,
) -> yi_agent_runtime::side_conversation::EffectiveSideSource {
    yi_agent_runtime::side_conversation::EffectiveSideSource {
        session,
        provider,
        // 父的 config 是**主会话**的:它的 prompt 里写着"你负责推进这个任务"。
        // 原样交给旁支,模型就会接着干父任务。`side_agent_config` 在末尾追加
        // 只读策略,与 app-server 路径的 `resolve_side_prompt` 得到同一形状。
        config: yi_agent_core::side_agent_config(agent_config),
        primary: primary.clone(),
        revision: 1,
        // generation 与父会话一致:父 clear/delete 会推进它并作废旁支。
        generation: 1,
        provider_gate: None,
        // The start-up snapshot is published before the driver exists, so there is
        // no parent agent to take a cached configuration from yet. The driver's
        // first `publish_side_source` replaces it, and that one carries the cache.
        effective_config: None,
    }
}

/// Run the ratatui TUI. Sets up channels, spawns agent driver task, calls run_tui.
#[allow(clippy::too_many_arguments)]
fn run_tui_agent(
    provider: Arc<dyn Provider>,
    tools: Arc<yi_agent_core::ToolRegistry>,
    agent_config: yi_agent_core::AgentConfig,
    workdir: std::path::PathBuf,
    checker: Arc<yi_agent_core::permission::PermissionChecker>,
    decision_tx: tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    decision_rx: tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>,
    cli: Cli,
    config: config::Config,
    base_registry: yi_agent_core::ToolRegistry,
    process_manager: Arc<yi_agent_tools::ProcessManager>,
    catalog: Option<yi_agent_runtime::bootstrap::SkillsCatalogHandle>,
    mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
    seed: Option<ResumeSeed>,
    // resume 解析出的 UI 初始模型选择（清单显示名）与 effort 覆盖。全新会话都是
    // `None`。模型选择若被显式 CLI / 注入压过，这里也是 `None`（解析函数已处理）。
    restored_model_ref: Option<String>,
    restored_effort: Option<String>,
    live_settings: Option<yi_agent_core::live_settings::SharedSettingsSource>,
    // `/config` 要展示**当前**有效值与来源，所以这里需要绑定本身，而不是
    // 只有 agent 用的窄 source。
    settings_binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    // 与根 agent / core 引擎共享的 persistent mode 控制器：`/persistent` 改的就是它。
    persistent_controller: yi_agent_core::PersistentModeController,
) -> Result<()> {
    use futures::StreamExt;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::mpsc;

    let rt = tokio::runtime::Runtime::new()?;
    let tui_result = rt.block_on(async move {
        // Channels between agent driver and TUI
        let (agent_tx, agent_rx) = mpsc::channel::<yi_agent_core::AgentEvent>(256);
        let (input_tx, mut input_rx) = mpsc::channel::<String>(16);
        let (interrupt_tx, mut interrupt_rx) = mpsc::channel::<()>(1);
        let (control_tx, mut control_rx) = mpsc::channel::<DriverControl>(8);
        // Mid-turn kill requests (TUI bash panel) need their own channel: the
        // control channel is consumed at prompt boundaries, and a kill has to
        // land while the tool is actually running.
        let (kill_tx, mut kill_rx) = mpsc::channel::<String>(8);
        let runtime_detach = Arc::new(std::sync::Mutex::new(None::<(
            std::path::PathBuf,
            crate::tui::subagents::AttachedRoot,
        )>));
        let is_running = Arc::new(AtomicBool::new(false));

        enum DriverInput {
            Prompt(Option<String>),
            Control(Option<DriverControl>),
        }

        // Spawn agent driver task (stays on the async runtime)
        let provider_clone = Arc::clone(&provider);
        let mut current_tools = Arc::clone(&tools);
        let mut current_checker = Arc::clone(&checker);
        let is_running_clone = Arc::clone(&is_running);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));
        // The live provider + the agent config every rebuild is built from,
        // bundled so a switch can never update one without the other. `SetModel`
        // swaps both (new provider, new model, new entry-default effort),
        // `SetReasoningEffort` only the override, so the two switches compose: a
        // later `/model` cannot resurrect an earlier model's effort, nor clobber
        // a `/effort` switch (Task 8 review R1).
        //
        // 恢复的 effort 覆盖在这里经 `start_for_session` 应用：它先记下条目默认
        // 作 `entry_effort`，再把覆盖写进 `session_effort_override`，并返回首帧
        // agent 该用的配置。`config_clone` 与 `live` 同源，避免「首帧一套、重建
        // 一套」。`restored_effort` 之后只给 TUI 播种显示，不再参与配置。
        //
        // TUI 窗口标题与状态栏显示的是**生效模型**；`start_for_session` 只动
        // effort，模型不变，所以先取一份，别让后面的 move 挡住首帧。
        let tui_model_name = agent_config.model.clone();
        let (mut live, config_clone) = LiveRebuild::start_for_session(
            Arc::clone(&provider),
            agent_config,
            live_settings.clone(),
            restored_effort.clone(),
        );
        let rebuild_decision_rx = Arc::clone(&decision_rx);
        let runtime_detach_for_driver = Arc::clone(&runtime_detach);
        let mcp_for_driver = Arc::clone(&mcp);
        let mcp_for_teardown = Arc::clone(&mcp);
        // 驱动侧持有同一控制器的克隆：插话被接受后立即唤醒 `sleep`。
        let persistent_for_driver = persistent_controller.clone();

        // One caller for the whole TUI session. It is handed to
        // `build_tui_root_tools` while assembling the runtime-attached registry
        // and bound to the driver's live session once the runtime is attached,
        // so the delegation tools read the current transcript at call time.
        // The binding is refreshed on every rebuild below: each rebuild reuses
        // the same session `Arc`, so the handle never goes stale.
        let caller = crate::tui::subagents::CallerContext::unbound();
        let caller_for_attach = caller.clone();


        // `workdir` is moved into the driver closure below, and `config` is moved
        // into it too, so both the snapshot and the TUI call site need values built
        // before the closure and a cloned workdir.
        let snapshot_workdir = workdir.clone();

        let tui_config = crate::tui::slash::TuiConfigSnapshot {
            provider: config.provider.clone(),
            model_injected: config.model_injected,
            workdir: snapshot_workdir.clone(),
            sandbox: config.sandbox.as_str().to_string(),
            yolo: config.yolo,
            max_turns: config.max_turns,
            compact_threshold: config.compact_threshold,
            mcp_master: mcp.master(),
            notifications: config.notifications,
            // 归一化：配置里的非法值（手改 settings.json）按默认处理，同时
            // 保证 `/config` 显示的是规范串而不是用户写错的原文。
            notification_method: crate::tui::notify::Method::parse(&config.notification_method)
                .unwrap_or(crate::tui::notify::Method::Auto)
                .as_str()
                .to_string(),
            notification_condition: crate::tui::notify::Condition::parse(
                &config.notification_condition,
            )
            .unwrap_or(crate::tui::notify::Condition::Unfocused)
            .as_str()
            .to_string(),
            effective_backend: {
                let method = crate::tui::notify::Method::parse(&config.notification_method)
                    .unwrap_or(crate::tui::notify::Method::Auto);
                crate::tui::notify::Notifier::new(
                    method,
                    crate::tui::notify::Condition::Unfocused,
                    &crate::tui::notify::TerminalEnv::from_process(),
                )
                .effective_backend()
                .to_string()
            },
            terminal_title: config.terminal_title,
            title_status: {
                let multiplexed = crate::tui::notify::is_multiplexed(
                    &crate::tui::notify::TerminalEnv::from_process(),
                );
                crate::tui::title::TitleWriter::new(config.terminal_title, multiplexed)
                    .status()
                    .to_string()
            },
            focus_degraded: false,
            live: settings_binding
                .clone()
                .map(crate::tui::slash::TuiLiveSettings::new),
            persistent_mode_flag_enabled: yi_agent_flags::is_enabled(
                yi_agent_flags::registry::PERSISTENT_MODE_FLAG,
            ),
        };

        // 会话存储：resume/fork 用调用方已打开的那份（它已持锁），
        // 否则现建一个新会话。建失败不阻断 TUI——只是这次会话不落盘，
        // 用户仍能对话。
        let (initial_messages, initial_usage, startup_prompt, seeded_store, replay_cells) =
            match seed {
                Some(seed) => {
                    // 回放要用落盘的 items，不是种进 session 的 messages：
                    // 前者是用户可见的条目，后者是发给 provider 的转录。
                    //
                    // 「上一轮曾中断」的判定与修正都收在 `resume_cells` 里：
                    // 升格成功会清掉 partial，`pending_turn` 因此恒为 false，光靠
                    // 它崩溃轮的标记反而会消失。
                    let cells = seed
                        .store
                        .load_for_replay()
                        .map(|loaded| {
                            crate::tui::replay::resume_cells(
                                &loaded.items,
                                seed.promoted_partial,
                                loaded.pending_turn,
                            )
                        })
                        .unwrap_or_else(|e| {
                            // 回放失败不阻断：上下文仍是对的，只是屏幕空着。
                            eprintln!("[yi-agent] 历史回放失败（对话可继续）: {e}");
                            Vec::new()
                        });
                    (
                        seed.messages,
                        seed.usage,
                        seed.prompt,
                        Some(Arc::new(seed.store)),
                        cells,
                    )
                }
                None => (Vec::new(), None, None, None, Vec::new()),
            };
        let session_store: Option<Arc<crate::session_store::TuiSessionStore>> =
            match seeded_store {
                Some(store) => Some(store),
                None => {
                    let model = config_clone.model.clone();
                    let mode = if config.yolo {
                        yi_agent_app_server::thread_store::ThreadMode::Yolo
                    } else {
                        yi_agent_app_server::thread_store::ThreadMode::Normal
                    };
                    match crate::session_store::TuiSessionStore::create_new(
                        &snapshot_workdir,
                        &model,
                        mode,
                        config.sandbox,
                        config.sandbox_promotable,
                    ) {
                        Ok(store) => Some(Arc::new(store)),
                        Err(e) => {
                            eprintln!("[yi-agent] 本次会话不落盘: {e}");
                            None
                        }
                    }
                }
            };
        let session_store_for_driver = session_store.clone();

        // 旁支:一份 source 发布器 + 一个独立调度任务。
        //
        // 发布器在这里创建,由主 driver 的每个重建入口（model/effort/compact/
        // clear/MCP）提交新快照;调度任务在下面独立 spawn,不排在主
        // `DriverControl` 队列后面,所以主任务跑到一半也能开旁支。
        //
        // 旁问是实验功能,但它是**纯内存**的:没有宿主目录、没有文件锁、
        // 没有资源池。所以这里**始终**构造,不再于启动时冻结实验开关——
        // 是否可用由 TUI 在进入 `/side` 时通过 `side_enabled` 实时判读。这让
        // 「测试里打开开关再敲 /side」与「生产里改了开关配置后重进 /side」都
        // 走同一条路径,也不会给关掉功能的构建留下任何磁盘副作用。
        let publisher = Arc::new(yi_agent_runtime::side_conversation::SideSourcePublisher::new(
            side_startup_source(
                &live.config,
                Arc::clone(&provider),
                snapshot_workdir.clone(),
                &initial_messages,
                initial_usage,
            ),
        ));
        let handles = crate::side_driver::spawn_side_driver(Arc::clone(&publisher));
        let side_commands_tx_for_tui_exit = handles.commands.clone();
        let side_driver_join_for_exit = handles.join;
        let side_publisher = Some(publisher);
        let side_runtime = crate::tui::app::SideRuntime::new(handles.commands, handles.events);

        // resume/fork 带进来的提示词：预置进输入队列，driver 一启动就会
        // 把它当成第一条 prompt。容量 16 且尚未消费任何一条，try_send 不会失败。
        if let Some(text) = startup_prompt {
            let _ = input_tx.try_send(text);
        }

        let driver_workdir = snapshot_workdir.clone();
        let side_publisher_for_driver = side_publisher.as_ref().cloned();
        // 主 driver 也需要一个命令端:clear 前要建立父变更屏障。
        let side_commands_for_driver = side_publisher.as_ref().map(|_| side_commands_tx_for_tui_exit.clone());

        // `/context`：会话句柄与只读快照句柄必须在 spawn **之前**建好——driver 在
        // 任务内填充元数据（它才拿得到装配好的 agent），TUI 在任务外读同一份 `Arc`。
        // 初始元数据留空，任务内首帧装配后立刻用真实值覆盖。
        let context_session = {
            let mut seeded = yi_agent_core::Session::from_messages(initial_messages.clone());
            seed_session_usage(&mut seeded, initial_usage);
            Arc::new(std::sync::Mutex::new(seeded))
        };
        let context_inspector = Arc::new(yi_agent_core::ContextInspector::new(
            Arc::clone(&context_session),
            yi_agent_core::ContextMetadata::default(),
        ));
        let context_inspector_for_driver = Arc::clone(&context_inspector);
        // `config` 之后会被移进别处；元数据只读它的两个静态字段，先克隆一份。
        let context_cfg = config.clone();

        // TUI 首帧的会话种子。构造在 driver spawn **之前**：`initial_usage` 与
        // `restored_*` 随后会被 driver 闭包 move 走，TUI 侧需要独立一份。
        // 状态栏只恢复上次**请求**的 prompt/output token——`UsageTotals` 不按模型
        // 分桶，无法还原 per-model 美元成本，故 `cost_tracker` 仍从 0 开始。
        let initial_seed = crate::tui::app::TuiSessionSeed {
            model_ref: restored_model_ref,
            effort_override: restored_effort,
            input_tokens: initial_usage
                .map(|usage| u64::from(usage.prompt_total_tokens))
                .unwrap_or(0),
            output_tokens: initial_usage
                .map(|usage| u64::from(usage.output_tokens))
                .unwrap_or(0),
        };

        let driver = tokio::spawn(async move {
            let mut root_activated = false;
            let mut current_runtime: Option<TuiRuntimeSession> = None;
            // 跨轮存活：committed 累计要连续，重建会把用量断在每轮边界上。
            // 跨轮存活：committed 累计要连续，重建会把用量断在每轮边界上。
            let mut turn_log = crate::turn_log::TurnLog::new(session_store_for_driver.as_ref().map(
                |s| {
                    yi_agent_app_server::translate::Translator::new(
                        s.thread_id().to_string(),
                        s.baseline_totals(),
                    )
                },
            ));
            let catalog = catalog;
            // session 必须在首次构造时就存在，且要跨 rebuild 存活——子 agent
            // 的 CallerContext 绑在它上面。resume 时用种子填进去；新会话等价于
            // 原来的空 session，行为零变化。
            // 会话句柄在 spawn 之前已建好并种入历史（见上面的 `context_session`），
            // 这里只取同一个 `Arc`：driver 的重建与 TUI 的 `/context` 读同一份。
            let session_handle = Arc::clone(&context_session);
            let mut agent = yi_agent_runtime::bootstrap::attach_live_source(
                yi_agent_core::Agent::new(
                    Arc::clone(&provider_clone),
                    Arc::clone(&current_tools),
                    config_clone,
                )
                .with_permission(Arc::clone(&current_checker), Arc::clone(&decision_rx))
                .with_session_arc(Arc::clone(&session_handle)),
                live_settings.clone(),
            );

            // 启动即发布一次来源:旁支继承的是「此刻父会话真正在用的东西」,
            // 所以每个可能改变它的入口都要重新发布（见下面的 publish_side_source 调用）。
            publish_side_source(
                side_publisher_for_driver.as_ref(),
                &agent,
                &driver_workdir,
            );

            // `/context`：把首帧装配出的元数据写进 spawn 之前建好的共享快照句柄。
            // 后续 `SetModel` / MCP 重载在各自成功分支里就地更新同一份 `Arc`。
            let real_metadata = build_context_metadata(&context_cfg, &agent);
            context_inspector_for_driver.update_metadata(|m| *m = real_metadata);

            // The TUI has no runtime preference: the local subagent runtime is
            // attached unconditionally, exactly once, before the driver starts
            // serving prompts. `run_tui` renders its first frame on another
            // thread, so a slow attach never delays the UI; a prompt typed
            // meanwhile waits in `input_rx` until the loop below starts.
            //
            // A failure here degrades to a session without delegation: the
            // `SubagentRuntimeUnavailable` event draws the dismissible notice
            // in the TUI, and the transcript stays usable.
            match attach_tui_runtime(
                &cli,
                &config,
                session_store_for_driver
                    .as_ref()
                    .map(|store| store.thread_id()),
            ) {
                TuiRuntimeSession::Unavailable { reason } => {
                    tracing::warn!(
                        cause = %reason,
                        "subagent runtime unavailable; continuing without delegation"
                    );
                    let _ = agent_tx
                        .send(runtime_unavailable_event("runtime attach", reason))
                        .await;
                }
                TuiRuntimeSession::Attached(attached) => {
                    let AttachedTuiRuntime {
                        socket_path,
                        attached_root,
                        embedded_daemon,
                        supervisor,
                    } = *attached;
                    if let Some(daemon) = &embedded_daemon {
                        tracing::info!("embedded subagent runtime started for TUI");
                        // A started daemon may have swept orphaned
                        // tasks. The count goes through the event
                        // stream so the TUI draws it in the
                        // transcript; printing it here would write
                        // into a live frame and smear the input box.
                        let reclaimed = daemon.reclaimed_orphans();
                        if reclaimed > 0 {
                            tracing::info!(
                                reclaimed,
                                "reclaimed orphaned subagent tasks"
                            );
                            let _ = agent_tx
                                .send(
                                    yi_agent_core::AgentEvent::OrphanedTasksReclaimed {
                                        count: reclaimed,
                                    },
                                )
                                .await;
                        }
                    }
                    *runtime_detach_for_driver
                        .lock()
                        .expect("runtime detach mutex poisoned") = Some((
                        socket_path.clone(),
                        attached_root.clone(),
                    ));
                    crate::tui::subagents::set_current_attached_root(
                        attached_root.clone(),
                    );
                    let runtime_workdir = attached_root.workspace.path.clone();
                    let mut next_registry = build_tui_root_tools(
                        &base_registry,
                        &config,
                        socket_path.clone(),
                        &attached_root,
                        caller_for_attach.clone(),
                        &mcp_for_driver,
                        settings_binding.as_ref(),
                        &persistent_for_driver,
                    );
                    mcp_for_driver.refresh_registry(&mut next_registry);
                    let next_tools = Arc::new(next_registry);
                    match load_permission_checker_for_workdir_async(runtime_workdir, &config).await {
                        Ok(next_checker) => {
                            // Reuse the session Arc across the
                            // rebuild, then bind the caller to it,
                            // so `spawn_agent{fork}` reads this
                            // conversation live.
                            let handle = agent.session_handle();
                            current_tools = next_tools;
                            current_checker = next_checker;
                            agent = live.rebuild(
                                Arc::clone(&current_tools),
                                Arc::clone(&current_checker),
                                Arc::clone(&rebuild_decision_rx),
                                Arc::clone(&handle),
                            );
                            caller_for_attach.bind(handle);
                            current_runtime =
                                Some(TuiRuntimeSession::Attached(Box::new(
                                    AttachedTuiRuntime {
                                        socket_path,
                                        attached_root,
                                        embedded_daemon,
                                        supervisor,
                                    },
                                )));
                            root_activated = false;
                        }
                        Err(error) => {
                            if let Some((socket, root)) = runtime_detach_for_driver
                                .lock()
                                .expect("runtime detach mutex poisoned")
                                .take()
                            {
                                detach_tui_runtime_root(&socket, &root);
                            }
                            let cause = error.to_string();
                            tracing::warn!(
                                %cause,
                                "subagent runtime attach failed; continuing without delegation"
                            );
                            let _ = agent_tx
                                .send(runtime_unavailable_event(
                                    "runtime attach",
                                    cause,
                                ))
                                .await;
                        }
                    }
                }
            }

            loop {
                // Wait for a prompt or a control command.
                let input = tokio::select! {
                    biased;
                    cmd = control_rx.recv() => DriverInput::Control(cmd),
                    text = input_rx.recv() => DriverInput::Prompt(text),
                };

                // Handle control commands first (rebuild agent, no prompt run).
                if let DriverInput::Control(Some(cmd)) = input {
                    match cmd {
                        DriverControl::Clear => {
                            // 先向旁支建立逻辑屏障:主清空**真的成功**之后才提交
                            // 作废。拿不到 permit（旁支不可用/通道关闭）就照常清空,
                            // 只是没有旁支需要作废。屏障本身不等待 5 秒关闭:它只
                            // 冻结创建/提问,作废是提交之后的事。
                            let permit = side_parent_barrier(&side_commands_for_driver).await;
                            // Rebuild agent with empty session. The session Arc is
                            // reused (not replaced) so the `CallerContext` bound to
                            // it stays live; the contents are emptied in place, and
                            // `last_input_tokens` is dropped like a fresh session.
                            let handle = agent.session_handle();
                            agent = live.rebuild(
                                Arc::clone(&current_tools),
                                Arc::clone(&current_checker),
                                Arc::clone(&rebuild_decision_rx),
                                Arc::clone(&handle),
                            );
                            handle.lock().unwrap().replace_messages(Vec::new());
                            // 手动清空丢掉了历史里已注入的持久模式指令块：通知控制器
                            // 复位，下一轮推理重新注入完整的 `<persistent_mode>` 块
                            // （spec §3.2.4）。`live.rebuild` 克隆配置，controller 内部
                            // 状态共享，故这里拿到的是同一个实例。
                            if let Some(controller) = agent.config().persistent_mode.as_ref() {
                                controller.on_compaction();
                            }
                            handle.lock().unwrap().clear_token_tracking();
                            // 持久化也要清：否则 resume 回来历史还在，与屏幕不符。
                            if let Some(store) = session_store_for_driver.as_ref()
                                && let Err(e) = store.clear()
                            {
                                eprintln!("[yi-agent] /clear 落盘失败: {e}");
                            }
                            // 用量累计归零：否则清空对话后状态栏仍显示旧总数，
                            // 用户会以为清空没生效。app-server 在同一位置调
                            // `translator.reset_totals()`（server.rs:5368）。
                            turn_log.reset_totals();
                            // clear 之后父的可继承历史为空:旁支不能再基于旧上下文,
                            // 所以这里先作废现有旁支（屏障 -> close）。发布新来源
                            // 让之后打开的空父旁支立刻得到 parent_not_started 的明确错误。
                            publish_side_source(
                                side_publisher_for_driver.as_ref(),
                                &agent,
                                &driver_workdir,
                            );
                            // 到这里清空已经落地（内存 + 磁盘都成功才走到这）,
                            // 旁支必须随之作废。失败路径不会执行到这里,
                            // permit 随作用域 drop 并自动回滚。
                            if let Some(permit) = permit {
                                permit.commit();
                            }
                            tracing::info!("agent session cleared via /clear");
                        }
                        DriverControl::Compact => {
                            // Keep the session Arc: compaction replaces the
                            // contents in place, so the bound caller handle is
                            // not left pointing at a discarded session.
                            let handle = agent.session_handle();
                            let session = agent.session();
                            let old_msg_count = session.messages().len();
                            // Manual compaction is its own provider operation:
                            // independent lease from the run's gate, and the
                            // compaction fields come from the latest settings
                            // rather than the static config captured at rebuild.
                            let live_source = agent.live_settings_source();
                            let gate = agent.provider_turn_gate();
                            match yi_agent_core::compact::compact_session_with_live_settings(
                                &live.provider,
                                &live.config,
                                &session,
                                live_source.as_deref(),
                                gate.as_deref(),
                            )
                            .await
                            {
                                Ok(Some(new_session)) => {
                                    let new_msg_count = new_session.messages().len();
                                    agent = live.rebuild(
                                        Arc::clone(&current_tools),
                                        Arc::clone(&current_checker),
                                        Arc::clone(&rebuild_decision_rx),
                                        Arc::clone(&handle),
                                    );
                                    handle.lock().unwrap().replace_messages(
                                        new_session.messages().to_vec(),
                                    );
                                    // 手动压缩同样丢掉了已注入的持久模式指令块：复位
                                    // 控制器，下一轮推理重新注入完整的 `<persistent_mode>`
                                    // 块（spec §3.2.4）。上面 `live.rebuild` 克隆配置，
                                    // controller 内部状态共享，故是同一个实例。
                                    if let Some(controller) = agent.config().persistent_mode.as_ref()
                                    {
                                        controller.on_compaction();
                                    }
                                    // The replaced session used to be brand new,
                                    // so its token count meant "no measurement
                                    // yet". Keep that: a stale pre-compaction
                                    // count would re-trigger auto-compaction on
                                    // the very next turn.
                                    handle.lock().unwrap().clear_token_tracking();
                                    // 持久化：只换上下文、不写 items——/compact 不改
                                    // 变用户可见的内容集合，回放时不该多出一段。
                                    if let Some(store) = session_store_for_driver.as_ref() {
                                        let snapshot = handle
                                            .lock()
                                            .map(|s| s.messages().to_vec())
                                            .unwrap_or_default();
                                        if let Err(e) = store.compact(&snapshot) {
                                            eprintln!("[yi-agent] /compact 落盘失败: {e}");
                                        }
                                    }
                                    // compact 只改变「未来的来源」,不关闭已开的旁支:
                                    // 旁支继承的是它创建时的上下文,父压缩不该把用户
                                    // 正在问的旁支腰斩。
                                    publish_side_source(
                                        side_publisher_for_driver.as_ref(),
                                        &agent,
                                        &driver_workdir,
                                    );
                                    tracing::info!("agent session compacted via /compact");
                                    let _ = agent_tx
                                        .send(manual_compaction_outcome_event(
                                            old_msg_count,
                                            Ok(new_msg_count),
                                        ))
                                        .await;
                                }
                                Ok(None) => {
                                    tracing::info!("no compactable session history");
                                    let _ = agent_tx
                                        .send(manual_compaction_outcome_event(
                                            old_msg_count,
                                            Err("没有可压缩的历史".into()),
                                        ))
                                        .await;
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "compact failed");
                                    let _ = agent_tx
                                        .send(manual_compaction_outcome_event(
                                            old_msg_count,
                                            Err(e.to_string()),
                                        ))
                                        .await;
                                }
                            }
                        }
                        DriverControl::McpReload => {
                            // 重新读盘:用户可能自己改过 mcp.json,所以要按磁盘
                            // 现状重建,而不是信任内存里的开关。只探测变化的 server。
                            let report = mcp_for_driver.reload(&driver_workdir, yi_agent_mcp::now_unix()).await;
                            for s in &report.servers {
                                if let Some(err) = &s.error {
                                    tracing::warn!(server = %s.name, error = %err, "MCP reload probe failed");
                                }
                            }
                            let label = if report.all_ok() {
                                let probed = report.servers.iter().filter(|s| s.probed).count();
                                let mut l = format!(
                                    "MCP 配置已重载（{} 个 server，重探 {probed} 个）",
                                    report.servers.len()
                                );
                                // 退避跳过的要如实说明:否则用户敲 reload 却什么都没探,
                                // 分不清「真没问题」与「被上一次失败的退避挡住」。
                                let skipped = report.skipped_backoff_names();
                                if !skipped.is_empty() {
                                    l.push_str(&format!(
                                        "，{} 个因退避窗口跳过（{}）",
                                        skipped.len(),
                                        skipped.join(", ")
                                    ));
                                }
                                l
                            } else {
                                let failed: Vec<&str> = report
                                    .servers
                                    .iter()
                                    .filter(|s| s.error.is_some())
                                    .map(|s| s.name.as_str())
                                    .collect();
                                format!("MCP 配置已重载，但探测失败: {}", failed.join(", "))
                            };
                            let mut refreshed = (*current_tools).clone();
                            mcp_for_driver.refresh_registry(&mut refreshed);
                            current_tools = Arc::new(refreshed);
                            let handle = agent.session_handle();
                            agent = live.rebuild(
                                Arc::clone(&current_tools),
                                Arc::clone(&current_checker),
                                Arc::clone(&rebuild_decision_rx),
                                handle,
                            );
                            let _ = agent_tx
                                .send(yi_agent_core::AgentEvent::Notice {
                                    level: yi_agent_core::NoticeLevel::Info,
                                    text: label,
                                })
                                .await;
                            publish_side_source(
                                side_publisher_for_driver.as_ref(),
                                &agent,
                                &driver_workdir,
                            );
                            sync_tool_buckets(&context_inspector_for_driver, &agent);
                            tracing::info!("MCP config reloaded from disk");
                        }
                        DriverControl::McpRefresh => {
                            let mut refreshed = (*current_tools).clone();
                            mcp_for_driver.refresh_registry(&mut refreshed);
                            current_tools = Arc::new(refreshed);
                            // Reuse the session Arc: a fresh one would orphan the
                            // handle the delegation caller is bound to.
                            let handle = agent.session_handle();
                            agent = live.rebuild(
                                Arc::clone(&current_tools),
                                Arc::clone(&current_checker),
                                Arc::clone(&rebuild_decision_rx),
                                handle,
                            );
                            publish_side_source(
                                side_publisher_for_driver.as_ref(),
                                &agent,
                                &driver_workdir,
                            );
                            sync_tool_buckets(&context_inspector_for_driver, &agent);
                            tracing::info!("MCP tool registry refreshed");
                        }
                        DriverControl::SetModel(display_name) => {
                            // display name → 清单条目 → provider/api_url/api_key/model。
                            // 载入清单在闭包里,不在 TUI 线程:切换只在控制命令这一刻读盘。
                            let model_catalog = yi_agent_runtime::models::load_catalog();
                            let effective = yi_agent_runtime::models::resolve_effective(
                                &config,
                                &model_catalog,
                                display_name.as_deref(),
                            );
                            // provider 构造放在最前:失败就短路,`agent` 尚未被消费,
                            // 旧 agent 原样保留(绝不半重建)。
                            match yi_agent_runtime::bootstrap::build_provider(&effective) {
                                Ok(provider) => {
                                    // `apply_selection` 一次性写回 **provider 与
                                    // config**:`/model` 之后每一次重建都基于新
                                    // provider,而不是启动时那个 —— 否则 `/effort
                                    // default` 会让请求省略字段,再被**旧** provider
                                    // 补回上一模型的档位(Task 8 评审 R1)。
                                    let handle = agent.session_handle();
                                    agent = live.apply_selection(
                                        &effective,
                                        provider,
                                        Arc::clone(&current_tools),
                                        Arc::clone(&current_checker),
                                        Arc::clone(&rebuild_decision_rx),
                                        handle,
                                    );
                                    publish_side_source(
                                        side_publisher_for_driver.as_ref(),
                                        &agent,
                                        &driver_workdir,
                                    );
                                    sync_model_metadata(&context_inspector_for_driver, &effective);
                                    // 切换成功才落盘：provider 构造失败时旧 agent 仍在用，
                                    // 此时写 meta 会让下次 resume 还原到一个从未生效的模型。
                                    // 只写 `model_ref` + 生效串，**不**调 `mark_input`——
                                    // 切换模型不是用户输入。失败只记日志，不阻断对话。
                                    if let Some(store) = session_store_for_driver.as_ref()
                                        && let Err(error) =
                                            store.set_model(display_name.as_deref(), &effective.model)
                                    {
                                        tracing::warn!(
                                            %error,
                                            ?display_name,
                                            "failed to persist /model selection; the session keeps the switch"
                                        );
                                    }
                                    tracing::info!(
                                        model = %effective.model,
                                        ?display_name,
                                        "agent model switched via /model"
                                    );
                                    let _ = agent_tx
                                        .send(yi_agent_core::AgentEvent::ModelChanged {
                                            model: effective.model,
                                        })
                                        .await;
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        %error,
                                        ?display_name,
                                        "model switch failed; keeping the old agent"
                                    );
                                    let _ = agent_tx
                                        .send(yi_agent_core::AgentEvent::Error(
                                            yi_agent_core::AgentError::Provider(
                                                yi_agent_core::ProviderError::InvalidRequest(
                                                    format!("/model 切换失败: {error}"),
                                                ),
                                            ),
                                        ))
                                        .await;
                                }
                            }
                        }
                        DriverControl::SetReasoningEffort(effort) => {
                            // `effort` 已由 TUI 按七档白名单校验；`None` = 清
                            // 覆盖，回落当前条目默认（`apply_selection` 写回的
                            // 就是这个默认值）。
                            //
                            // **不重建 provider**：effort 是请求级参数
                            // （`GenParams.reasoning_effort`），provider 持有的
                            // 是构造期的默认值，请求里的字段总是优先——重建会
                            // 白白丢掉已探测的 channel 缓存与 effort 拒绝缓存。
                            // `set_effort` 只动 config，`live.provider` 保持
                            // 当前（`/model` 之后即新 provider），故 `/effort
                            // default` 只会回落到**当前**条目默认。
                            live.set_effort(effort.clone());
                            let handle = agent.session_handle();
                            agent = live.rebuild(
                                Arc::clone(&current_tools),
                                Arc::clone(&current_checker),
                                Arc::clone(&rebuild_decision_rx),
                                handle,
                            );
                            publish_side_source(
                                side_publisher_for_driver.as_ref(),
                                &agent,
                                &driver_workdir,
                            );
                            // 落盘本次 effort 覆盖（`None` = 清覆盖）。与 `/model` 同理：
                            // 只写元信息，不伪造输入时间戳；失败只记日志、不阻断对话。
                            if let Some(store) = session_store_for_driver.as_ref()
                                && let Err(error) = store.set_reasoning_effort(effort.as_deref())
                            {
                                tracing::warn!(
                                    %error,
                                    ?effort,
                                    "failed to persist /effort selection; the session keeps the switch"
                                );
                            }
                            tracing::info!(
                                ?effort,
                                "agent reasoning effort switched via /effort"
                            );
                            // TUI 不预写成功行（与 `/model` 同理），由这条
                            // 状态行级告知闭环。文案只陈述用户刚下的命令，成功
                            // 与否由 TUI 依自身状态重算的生效值呈现。
                            let message = match &effort {
                                Some(tier) => format!("推理档已设为 {tier}"),
                                None => "推理档覆盖已清除（回落条目默认）".to_string(),
                            };
                            let _ = agent_tx
                                .send(yi_agent_core::AgentEvent::Notice {
                                    level: yi_agent_core::NoticeLevel::Info,
                                    text: message,
                                })
                                .await;
                        }
                    }
                    continue;
                }

                // Otherwise, a prompt arrived (or all channels closed).
                let DriverInput::Prompt(Some(text)) = input else {
                    break;
                };

                // Clear any stale interrupt signal
                let _ = interrupt_rx.try_recv();

                if !root_activated {
                    if let Some(TuiRuntimeSession::Attached(attached)) =
                        current_runtime.as_ref()
                    {
                        match activate_tui_runtime_root(
                            &attached.socket_path,
                            &attached.attached_root,
                            &text,
                        ) {
                            Ok(()) => root_activated = true,
                            Err(error) => {
                                // 激活失败是诊断，不是丢 prompt 的理由：工具已常驻，
                                // 调用时经 slot 自愈；下一回合仍会重试 activation。
                                let cause = error.to_string();
                                tracing::warn!(
                                    %cause,
                                    "could not activate TUI runtime root; continuing with this prompt"
                                );
                                let _ = agent_tx
                                    .send(runtime_unavailable_event("runtime activation", cause))
                                    .await;
                            }
                        }
                    } else {
                        root_activated = true;
                    }
                }

                // Delegation is not decided here. Its tools were registered when
                // this conversation's root was attached (`build_tui_root_tools`), and
                // each call resolves the live root. A conversation with no root simply
                // never got them -- the `--naked` shape -- so a turn has nothing to
                // install or strip.
                // 每轮开始前检查磁盘上的 MCP 配置是否被改过(用户手动编辑、
                // 或上一个进程写盘)。只探变化的 server,缓存命中则秒过。
                //
                // 第二项判定不能省:`mcp_reload` 工具在**本轮内**就调过
                // `reload()`,把 `last_seen` 指纹推到最新值;下一轮 `needs_reload`
                // 因此返回 false,而 `current_tools` 仍是旧的(工具在本轮执行期间
                // 加不进本轮工具表),新工具永远注册不进来。只看「磁盘变没变」是会
                // 被自己骗过的代理指标,必须再比一次「registry 与快照是否一致」。
                if mcp_for_driver.needs_reload(&driver_workdir, yi_agent_mcp::now_unix())
                    || mcp_for_driver.needs_registry_refresh(&current_tools)
                {
                    let report = mcp_for_driver.reload(&driver_workdir, yi_agent_mcp::now_unix()).await;
                    for s in &report.servers {
                        if let Some(err) = &s.error {
                            tracing::warn!(server = %s.name, error = %err, "MCP reload probe failed");
                        }
                    }
                    let mut refreshed = (*current_tools).clone();
                    mcp_for_driver.refresh_registry(&mut refreshed);
                    current_tools = Arc::new(refreshed);
                    let handle = agent.session_handle();
                    agent = live.rebuild(
                        Arc::clone(&current_tools),
                        Arc::clone(&current_checker),
                        Arc::clone(&rebuild_decision_rx),
                        handle,
                    );
                    tracing::info!("MCP config changed on disk; registry reloaded");
                }

                // Run agent
                is_running_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                if let Some(handle) = &catalog
                    && let Some(prompt) = handle.current_system_prompt() {
                        agent.set_system_prompt(Some(prompt));
                    }

                // 每轮重置累积器。`begin_turn` 内的 `set_turn` 必须先于
                // `on_event`：`alloc_item_id` 依赖 turn_id。
                // **不要**在这里重建 TurnLog 里的 Translator：那会清掉 committed 累计。
                turn_log.begin_turn();
                // `agent.run(text)` 会 move 掉 text；落盘与 touch 都需要它。
                let prompt_for_log = text.clone();

                // Tracked, not plain: a plain run detaches the loop's real task, so
                // "the execution stopped" would be a claim instead of an observation
                // the daemon can check. This is what makes a stop proof possible at
                // all, and it is why the TUI does not simply drop the stream.
                let mut run_control: Option<yi_agent_core::managed_run::ManagedRunControl> = None;
                let run = agent.run_tracked_blocks(vec![yi_agent_core::ContentBlock::Text(text)]).await;
                match run {
                    Ok(tracked) => {
                        run_control = Some(tracked.control);
                        let mut stream = Box::pin(tracked.events);
                        // 每次 run() 之后取一次：句柄只在本次 stream 的生命期内有效，
                        // 下一轮重新取（run() 内部会重建 inbox）。
                        let inbox = agent.inbox_handle();
                        loop {
                            // Concurrently forward events and listen for interrupt
                            tokio::select! {
                                event = stream.next() => {
                                    match event {
                                        Some(ev) => {
                                            // 翻译用 `ev.clone()`：AgentEvent 已派生 Clone。
                                            // 落盘口径与 app-server 完全一致，不存在第二套映射
                                            // （映射与裁剪都在 `TurnLog`，headless 共用同一份）。
                                            turn_log.feed(ev.clone());
                                            if agent_tx.send(ev).await.is_err() {
                                                break;
                                            }
                                        }
                                        None => break, // stream ended
                                    }
                                }
                                Some(tool_call_id) = kill_rx.recv() => {
                                    // The TUI's bash panel asked to stop one call.
                                    // The run keeps going; the model sees an error
                                    // result for the killed call.
                                    let killed = agent.cancel_tool_call(&tool_call_id);
                                    tracing::info!(
                                        tool_call = %tool_call_id,
                                        killed,
                                        "TUI requested a tool-call kill"
                                    );
                                }
                                _ = interrupt_rx.recv() => {
                                    // User pressed Ctrl+C/Esc: cancel agent
                                    agent.cancel();
                                    // Drain remaining events until Cancelled/Done。
                                    // **必须同样翻译**：取消轮也要落盘，否则 Ctrl+C
                                    // 那轮永久丢失；未配对的 tool_use 只从 messages
                                    // 裁掉（保证下一次请求合法），items 完整保留。
                                    while let Some(ev) = stream.next().await {
                                        turn_log.feed(ev.clone());
                                        if agent_tx.send(ev).await.is_err() { break; }
                                    }
                                    break;
                                }
                                Some(text) = input_rx.recv() => {
                                    // 本轮在途时的提交：折进当前轮次，而不是让 driver
                                    // 把它当成下一个 prompt（那要等整轮结束才生效）。
                                    // inbox 为 None 的窗口（attach/重建 agent 与首次
                                    // run() 之间）走回推分支，TUI 收到后把文本还给输入框。
                                    let outcome = match &inbox {
                                        Some(handle) => {
                                            let outcome = handle.interject(text.clone(), None);
                                            if outcome.is_ok() {
                                                // 用户插话被接受：立即唤醒正在 `sleep`
                                                // 的工具，让模型转向新要求。
                                                persistent_for_driver.notify_sleep_wake();
                                            }
                                            outcome
                                        }
                                        None => Err(yi_agent_core::InterjectError::NotRunning),
                                    };
                                    if let Err(error) = outcome {
                                        tracing::warn!(
                                            %error,
                                            "mid-turn interjection was not accepted"
                                        );
                                        if agent_tx
                                            .send(yi_agent_core::AgentEvent::InterjectionsReturned {
                                                items: vec![yi_agent_core::Interjection {
                                                    seq: 0,
                                                    text,
                                                    tag: None,
                                                }],
                                            })
                                            .await
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = agent_tx.send(yi_agent_core::AgentEvent::Error(e)).await;
                    }
                }

                // 落盘。**不能只挂在 Done 上**：取消路径（agent.rs 里 truncate 之后
                // 发 Cancelled 再 return）压根不发 Done，只挂 Done 会让每次 Ctrl+C
                // 的那一轮静默丢失。stream 结束即落盘，items 全量保留；`messages`
                // 的合法性裁剪由 agent.rs 的 `safe_cancel_truncate_len` 负责。
                if let Some(store) = session_store_for_driver.as_ref() {
                    let messages = agent
                        .session_handle()
                        .lock()
                        .map(|s| s.messages().to_vec())
                        .unwrap_or_default();

                    if let Some((items, usage, usage_total)) =
                        turn_log.finish(&prompt_for_log, true)
                    {
                        if let Err(e) = store.append_turn(&items, &messages, usage, usage_total) {
                            eprintln!("[yi-agent] 落盘失败（对话继续）: {e}");
                        }
                        if let Err(e) = store.touch(&prompt_for_log) {
                            eprintln!("[yi-agent] 更新 meta 失败: {e}");
                        }
                        // 同 headless：`sort_key()` 优先 `last_input_at`。
                        if let Err(e) = store.mark_input() {
                            eprintln!("[yi-agent] 更新输入时间失败: {e}");
                        }
                    }
                }
                // The run's control owns its task tree and cancels the run when it is
                // dropped, so it is held until here. Nothing retires a turn any more:
                // the turn ended when its stream did.
                drop(run_control.take());
                is_running_clone.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            if current_runtime.is_some()
                && let Some((socket, root)) = runtime_detach_for_driver
                    .lock()
                    .expect("runtime detach mutex poisoned")
                    .take()
                {
                    detach_tui_runtime_root(&socket, &root);
                }
        });

        // Run TUI on a dedicated blocking thread (it uses sync crossterm polling)
        let tui_handle = tokio::task::spawn_blocking(move || {
            crate::tui::app::run_tui(crate::tui::app::TuiLaunchParams {
                agent_rx,
                channels: crate::tui::app::TuiChannels {
                    input: input_tx,
                    interrupt: interrupt_tx,
                    kill: kill_tx,
                    control: control_tx,
                    decision: decision_tx,
                    side: None,
                },
                is_running,
                model: tui_model_name,
                process_manager,
                workdir: workdir.clone(),
                mcp,
                config: tui_config,
                // 读一次模型清单供 TUI 的 `/model` 显示（机器级全局文件）；
                // 无文件即空清单，行为与今天一致。
                catalog: yi_agent_runtime::models::load_catalog(),
                replay_cells,
                side_runtime,
                context_inspector: Some(Arc::clone(&context_inspector)),
                session_seed: initial_seed,
                persistent_mode: Some(persistent_controller.clone()),
            })
        });

        let result = match tui_handle.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(anyhow::Error::from(e)),
            Err(e) => Err(anyhow::Error::from(e)),
        };

        // 退出顺序是硬约束:**先**让旁支调度停下并 join,再做 TUI/reactor 收尾。
        // 旁支持有真实 owner（资源槽、blocking 工作、provider 流）,如果让它
        // 比主循环活得更久,进程退出时那些资源会被直接丢弃,而不是被释放。
        let mut exit_coordinator =
            crate::tui::side::TuiExitCoordinator::new(
                Some(side_commands_tx_for_tui_exit),
                Some(side_driver_join_for_exit),
            );
        match exit_coordinator.stop_all().await {
            Ok(true) => {}
            Ok(false) => {
                // 不谎称清理完成:旁支任务仍在后台，它的 owner 尚未释放。
                eprintln!("[yi-agent] 旁支未在 5 秒内结束，资源将在进程退出时释放");
            }
            Err(error) => {
                eprintln!("[yi-agent] 旁支退出通知失败: {}", error.message);
            }
        }

        // 退出后告诉用户怎么接上这场对话。
        //
        // **必须在这里打印**：TUI 用的是备用屏幕，进去写的东西随退出一起消失
        // （与 `report_dropped_pending` 同一条理由）。此刻已恢复主屏幕。
        //
        // 空会话不提示：刚启动就退出时，resume 出来仍是空的，提示它等于让人
        // 白跑一趟。写到 stderr 与既有的退出信息保持同一路，不污染 stdout。
        if let Some(hint) = session_store
            .as_ref()
            .map(|s| s.as_ref())
            .and_then(resume_hint)
        {
            eprint!("{hint}");
        }

        if let Some((socket, root)) = runtime_detach
            .lock()
            .expect("runtime detach mutex poisoned")
            .take()
        {
            detach_tui_runtime_root(&socket, &root);
        }

        // TUI exited; abort the driver task to clean up
        // (driver may still be blocked on input_rx.recv() if agent was idle)
        driver.abort();
        // Await the aborted handle so the driver future — and any `Arc<Client>`
        // clone it held mid-call — is dropped before shutdown. Otherwise
        // `shutdown`'s `Arc::try_unwrap` fails and the child is not reaped
        // deterministically. `await` on an aborted handle resolves promptly.
        let _ = driver.await;

        // Close MCP server connections while the reactor is still running so the
        // child processes are reaped before the runtime is dropped.
        mcp_for_teardown.shutdown().await;

        result
    });

    tui_result?;

    Ok(())
}

/// Control commands sent from the TUI to the agent driver task.
/// Allows the TUI to trigger agent session rebuilds (e.g. /clear, /compact)
/// without reconstructing the whole agent inline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DriverControl {
    /// Clear the agent session (rebuild with empty session).
    Clear,
    /// Compact the agent session (summarize old messages, keep recent turns).
    Compact,
    /// Rebuild the agent from a machine-level catalog entry, preserving the
    /// session. `Some(name)` selects that display name; `None` clears the
    /// session override and falls back to the catalog's `default_model`.
    ///
    /// Carries the display name rather than the model string: the driver
    /// re-reads `~/.yi-agent/models.json` and emits the entry's provider /
    /// api_url / api_key / model together, so a switch can move across
    /// providers. Sending only a model string would keep the old (possibly
    /// mismatched) key/url and silently fail at the first request.
    SetModel(Option<String>),
    /// Rebuild the agent with a different request-level `reasoning_effort`,
    /// preserving the session (and the provider: effort is a request parameter,
    /// so no channel probe or cache is thrown away). `Some(tier)` is one of the
    /// seven tiers; `None` clears the override and falls back to the current
    /// catalog entry's default, which `apply_selection` keeps in the live config.
    SetReasoningEffort(Option<String>),
    /// Rebuild the agent so its tool registry matches the MCP switches the TUI
    /// already applied directly to the shared `McpManager`.
    McpRefresh,
    /// Re-read `.yi-agent/mcp.json` from disk (re-probing only what changed),
    /// then rebuild the agent. Backs `/mcp reload`: the user may have edited the
    /// file themselves, so this cannot rely on `mcp/set` having been called.
    McpReload,
}

/// 把 `/compact` 的三种结果映射成 driver 回给 TUI 的事件。
///
/// `Ok(None)` 表示没有可安全缩减的历史（历史太短），**不是错误**，但对
/// pending 行「正在压缩对话...」而言它就是一次可报告的终局，因此同样落到
/// `ManualCompactFailed`，让状态行一定闭环。
fn manual_compaction_outcome_event(
    old_msg_count: usize,
    result: Result<usize, String>,
) -> yi_agent_core::AgentEvent {
    match result {
        Ok(new_msg_count) => yi_agent_core::AgentEvent::ManualCompacted {
            old_msg_count,
            new_msg_count,
        },
        Err(message) => yi_agent_core::AgentEvent::ManualCompactFailed { message },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The managed runtime surface is gone from the CLI.
    ///
    /// `internal-runtime` (identity / guardian / daemon) was the only way a
    /// caller could reach the managed bring-up roles. The embedded runtime needs
    /// no such entry point, so the subcommand must not parse, and the embedded
    /// entry points must keep parsing exactly as before. This is the regression
    /// guard: a later change that reintroduces a managed role trips here.
    #[test]
    fn the_managed_runtime_subcommand_is_gone_but_embedded_entries_parse() {
        assert!(
            Cli::try_parse_from(["yi-agent", "internal-runtime", "identity"]).is_err(),
            "the internal-runtime subcommand must no longer exist"
        );

        for arguments in [
            // The TUI: no subcommand.
            vec!["yi-agent"],
            vec!["yi-agent", "run", "hi"],
            vec!["yi-agent", "app-server", "--listen", "stdio://"],
            vec!["yi-agent", "daemon", "status"],
            vec!["yi-agent", "web"],
            vec!["yi-agent", "agents"],
            vec!["yi-agent", "completions", "zsh"],
            vec!["yi-agent", "app-server", "--listen", "ws://127.0.0.1:1"],
        ] {
            Cli::try_parse_from(&arguments)
                .unwrap_or_else(|error| panic!("{arguments:?} must parse: {error}"));
        }
    }

    /// Both CLI hosts register the delegation tools once, when the root is
    /// attached, and never swap the tool set mid-session.
    ///
    /// There is no per-turn capability to install or strip any more, so the two
    /// rules this replaces -- "every turn installs", "a failed prepare still
    /// installs" -- have nothing left to assert. What must stay true is that each
    /// host builds its tools through the attached-root registrar and that no host
    /// reaches for a turn-scoped install.
    #[test]
    fn both_cli_hosts_register_delegation_tools_at_assembly() {
        let cli = include_str!("main.rs");
        let registrations = cli
            .matches("crate::tui::subagents::register_attached_root_tools(")
            .count();
        assert!(
            registrations >= 2,
            "both the TUI and `run` paths must register through the attached-root \
             registrar, found {registrations}"
        );
        for needle in ["fn build_tui_root_tools(", "fn build_headless_root_tools("] {
            assert!(cli.contains(needle), "entry point missing: {needle}");
        }
        for gone in [
            concat!("yi_agent_subagent::delegation", "::install_turn_tools"),
            concat!("yi_agent_subagent::delegation", "::strip_turn_tools"),
            concat!("yi_agent_subagent::", "turn_slot::TurnSlot"),
            concat!("fn prepare_tui_turn", "_delegation"),
            concat!("agent.set_tools", "_for_next_run"),
        ] {
            assert!(
                !cli.contains(gone),
                "turn-scoped delegation must be gone from the CLI, still found: {gone}"
            );
        }
    }

    /// 启动时发布的旁支来源必须携带 resume 进来的真实历史。
    ///
    /// 这里用空 `Session` 会打开一个竞态窗口:driver 走到首帧 `publish_side_source`
    /// 之前，用户一进 TUI 敲 `/side` 就会收到「当前对话还没有内容，请先发送一条消息后再使用旁支」，
    /// 而屏幕上明明有一整段 resume 的历史。测试直接读发布器抓到的快照。
    #[tokio::test]
    async fn startup_side_source_carries_the_resumed_history() {
        let mut session = yi_agent_core::Session::new();
        session.push(yi_agent_core::Message::user("resume 里的问题"));
        session.push(yi_agent_core::Message::assistant(vec![
            yi_agent_core::ContentBlock::Text("resume 里的回答".into()),
        ]));

        let source = side_startup_source(
            &yi_agent_core::AgentConfig::default(),
            Arc::new(SideTestProvider),
            std::path::PathBuf::from("/tmp/proj"),
            session.messages(),
            None,
        );
        let publisher = yi_agent_runtime::side_conversation::SideSourcePublisher::new(source);
        let snapshot = publisher.snapshot().await.expect("resume 历史必须可继承");
        let messages = snapshot.session.lock().unwrap().messages().to_vec();
        assert!(
            messages
                .iter()
                .any(|m| format!("{m:?}").contains("resume 里的问题")),
            "启动来源里必须能读到 resume 的历史: {messages:?}"
        );
    }

    /// 一次重发布必须带上父会话**真正发出去**的配置。
    ///
    /// 装配时的 `live.config` 只是起点：设置页改过的 system prompt、预算都会在
    /// agent 的生效缓存里。重发布若读旧 `config`，用户「刚在设置里改了 prompt」
    /// 之后再开旁支会拿到旧口径——而且不会有任何错误提示。
    #[tokio::test]
    async fn republishing_a_parent_uses_its_effective_configuration() {
        let mut config = yi_agent_core::AgentConfig {
            model: "parent-model".into(),
            system_prompt: Some("装配时的旧提示".into()),
            ..Default::default()
        };
        let mut agent = yi_agent_core::Agent::new(
            Arc::new(SideTestProvider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        );
        agent
            .session_handle()
            .lock()
            .unwrap()
            .push(yi_agent_core::Message::user("父问题"));

        let publisher = Arc::new(
            yi_agent_runtime::side_conversation::SideSourcePublisher::new(
                side_source_snapshot_with_session(
                    &config,
                    Arc::new(SideTestProvider),
                    std::path::PathBuf::from("/tmp/proj"),
                    agent.session_handle(),
                ),
            ),
        );

        // 用户改了父会话的生效 prompt（真实请求之后缓存里才有这个值）。
        config.system_prompt = Some("用户刚改过的新提示".into());
        agent.set_system_prompt(Some("用户刚改过的新提示".into()));

        publish_side_source(Some(&publisher), &agent, std::path::Path::new("/tmp/proj"));

        let snapshot = publisher.snapshot().await.expect("父会话有可继承历史");
        let prompt = snapshot.config.system_prompt.unwrap_or_default();
        assert!(
            prompt.contains("用户刚改过的新提示"),
            "a republish must carry the parent's effective prompt: {prompt}"
        );
        // 后缀是 policy + boundary 两段;prompt 以 boundary 收尾,policy 必须仍在。
        assert!(
            prompt.contains(yi_agent_core::SIDE_SYSTEM_POLICY),
            "the side policy is missing from the prompt: {prompt}"
        );
        assert!(
            prompt.ends_with(yi_agent_core::SIDE_BOUNDARY),
            "the side boundary must still terminate the prompt: {prompt}"
        );
    }

    /// 这些测试只读来源，不发起任何 provider 请求；被调用即说明测试写错了。
    struct SideTestProvider;

    #[async_trait::async_trait]
    impl Provider for SideTestProvider {
        async fn call_stream(
            &self,
            _req: yi_agent_core::ProviderRequest,
        ) -> std::result::Result<
            futures::stream::BoxStream<'static, yi_agent_core::ProviderEvent>,
            yi_agent_core::ProviderError,
        > {
            panic!("side test provider must not be called")
        }
    }

    /// 后端一起手就死，必须在**预算内**立刻报 `Exited`。
    ///
    /// 防的是"所有失败都说没就绪"：那样用户看到的是"再等等"，而实际
    /// 需要看的是子进程为什么死。用 15s 的真实预算跑这条，如果实现退化成
    /// 等满预算，这条会因为测试时长而被看出（并且 `calls` 会远超 2）。
    #[test]
    #[cfg(unix)]
    fn a_daemon_that_exits_early_is_reported_as_exited_not_as_a_timeout() {
        let mut calls = 0;
        let mut slept = std::time::Duration::ZERO;
        let outcome = wait_for_daemon(
            || {
                calls += 1;
                false
            },
            || {
                Some(
                    std::process::Command::new("/bin/sh")
                        .args(["-c", "exit 3"])
                        .status()
                        .unwrap(),
                )
            },
            DAEMON_READY_BUDGET,
            |d| slept += d,
        );
        let DaemonReady::Exited(status) = outcome else {
            panic!("expected Exited, got {outcome:?}");
        };
        assert!(
            status.contains('3'),
            "the status must carry the exit code: {status}"
        );
        assert_eq!(
            calls, 1,
            "must give up on the first observation, not poll forever"
        );
        assert_eq!(
            slept,
            std::time::Duration::ZERO,
            "must not sleep before reporting"
        );
    }

    /// 子进程一直活着但不应答，预算到了必须报 `TimedOut`，而不是无限等。
    #[test]
    fn a_live_but_silent_daemon_times_out_instead_of_waiting_forever() {
        let budget = std::time::Duration::from_millis(80);
        let mut now = std::time::Duration::ZERO;
        let mut probes = 0;
        let outcome = wait_for_daemon(
            || {
                probes += 1;
                false
            },
            || None,
            budget,
            |d| now += d,
        );
        assert_eq!(outcome, DaemonReady::TimedOut);
        // 预算内应当轮询多次（10ms 一次 ≈ 8 次），而不是只试一次就放弃。
        assert!(
            probes >= 4,
            "expected repeated polling within the budget, got {probes}"
        );
    }

    /// 已经应答就算成功，哪怕子进程紧接着退出。
    ///
    /// 先 probe 再看 reaped 的顺序由这条钉住：反过来会把这个已经成立的
    /// 成功报成失败。
    #[test]
    #[cfg(unix)]
    fn an_answered_daemon_is_ready_even_if_it_exits_right_after() {
        let outcome = wait_for_daemon(
            || true,
            || {
                Some(
                    std::process::Command::new("/bin/sh")
                        .args(["-c", "exit 0"])
                        .status()
                        .unwrap(),
                )
            },
            DAEMON_READY_BUDGET,
            |_| panic!("must not sleep when the daemon already answered"),
        );
        assert_eq!(outcome, DaemonReady::Ready);
    }

    #[test]
    fn resume_hint_names_the_real_thread_id() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::session_store::TuiSessionStore::create_new(
            dir.path(),
            "m",
            yi_agent_app_server::thread_store::ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store
            .append_turn(
                &[yi_agent_app_server::protocol::Item::UserMessage {
                    id: "u1".into(),
                    text: "问".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links: Vec::new(),
                }],
                &[yi_agent_core::Message {
                    role: yi_agent_core::Role::User,
                    content: vec![yi_agent_core::ContentBlock::Text("问".into())],
                }],
                None,
                None,
            )
            .unwrap();

        let hint = resume_hint(&store).expect("有内容就该给提示");
        // 必须是可直接粘贴的命令，不是占位符。
        assert!(
            hint.contains(&format!("yi-agent resume {}", store.thread_id())),
            "提示里要带真实 id，实际: {hint}"
        );
        assert!(hint.contains("yi-agent resume --last"), "也要给省事的写法");
    }

    #[test]
    fn resume_hint_is_silent_for_a_fresh_session() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::session_store::TuiSessionStore::create_new(
            dir.path(),
            "m",
            yi_agent_app_server::thread_store::ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        assert!(
            resume_hint(&store).is_none(),
            "空会话 resume 出来还是空的，不该提示"
        );
    }

    /// 崩溃残留的 `.partial.json` 必须在打开会话时立刻升格。
    ///
    /// TUI 的 `run_resume` / `run_fork` 过去漏了 `run_headless` 已有的
    /// `promote_pending()`：partial 是那一轮唯一的持久副本，不升格就会被用户
    /// 下一条消息的 turn-start checkpoint 原子覆盖，该轮 items 永久丢失。
    #[test]
    fn open_resumed_session_promotes_pending_partial_before_loading_seed() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::session_store::TuiSessionStore::create_new(
            dir.path(),
            "m",
            yi_agent_app_server::thread_store::ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        let id = store.thread_id().to_string();
        drop(store);

        // 模拟崩溃残留的 .partial.json：主库里还没有这一轮。
        let raw_store = yi_agent_app_server::thread_store::ThreadStore::new(dir.path());
        raw_store
            .write_partial(
                &id,
                &yi_agent_app_server::thread_store::PartialTurn {
                    turn_id: "turn-1".into(),
                    items: vec![yi_agent_app_server::protocol::Item::UserMessage {
                        id: "u-partial".into(),
                        text: "crash prompt".into(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        links: Vec::new(),
                    }],
                    messages: vec![yi_agent_core::Message::user("crash prompt")],
                    usage: None,
                    usage_total: None,
                    started_at: None,
                },
            )
            .unwrap();

        let (reopened, promoted) = open_resumed_session(dir.path(), &id).unwrap();
        assert!(
            promoted,
            "本次打开确实升格了一轮——回放的中断标记只能靠这个 bool，\
             因为升格会清掉 partial 使 pending_turn 恒为 false"
        );
        let loaded = reopened.load_for_replay().unwrap();
        assert!(
            !loaded.pending_turn,
            "升格后不应再停留在 pending_turn，partial 已被采纳进主库"
        );
        assert_eq!(loaded.items.len(), 1, "崩溃那轮的 item 必须已进主库");
        assert_eq!(loaded.messages.len(), 1, "崩溃那轮的 messages 也必须保留");
        assert!(
            !raw_store.root().join(format!("{id}.partial.json")).exists(),
            "升格成功后 partial 应已清理"
        );
    }

    #[test]
    fn parse_listen_accepts_stdio() {
        assert!(matches!(parse_listen("stdio://").unwrap(), Listen::Stdio));
    }

    #[test]
    fn run_agent_offers_onboarding_before_loading_config() {
        // 新机器上还没有配置，引导必须抢在加载之前；且落点是全局 `.env`（与桌面 /
        // app-server 一致），不是 workdir 内的本地路径。
        // Needles built from fragments so this test's own source cannot satisfy them.
        let source = include_str!("main.rs");
        // 只取真正的入口本体，到下一个列 0 的 `fn` 为止：否则 needle 会被文件后面
        // 同名调用（`run_headless` 也调用 `load_lenient`）满足，断言就成了空转。
        // 注意切片目标是 `run_agent_with_seed`：`run_agent` 只是转调它的薄包装，
        // resume 复用的是同一个函数体，断言必须盯住真正执行逻辑的那个。
        // 环境前置被抽成 `prepare_environment`，引导语句仍在入口本体里。
        // 两段一起看：否则抽函数会让这条断言悄悄失效（它断的是「顺序」，
        // 而顺序跨了函数边界）。
        let helper = source
            .split("fn prepare_environment(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("prepare_environment must exist");
        let body = source
            .split("fn run_agent_with_seed(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("run_agent must exist");
        let offer = ["onboarding_prompt::should_offer(", "&prefs_path"].concat();
        let global = ["config::resolve_global", "_env_path()"].concat();
        // 宽松加载器：清单里已经有模型（无任何注入）的机器，严格加载器会因为
        // 「没有 key」直接 bail，用户永远起不来。与 `run_headless` 同形——缺 key
        // 由下面的指引接管，而不是加载器那句干巴巴的报错。
        // Same lenient loader, now returning the live-settings binding too. The
        // strict-loader prohibition below is the part that must not drift.
        let load = ["config::load_lenient_with_binding", "(&cli)"].concat();
        let strict = ["config::load(", "&cli)"].concat();
        let catalog = ["models::load_catalog", "()"].concat();
        // 解析收敛到 `resolve_resumed_session_overrides`：它内部按优先级调用
        // `resolve_effective`（会话覆盖 > 整包注入 > 清单默认），并把「清单必须先于
        // 解析加载」这条顺序关系一并带过去。这里断两者：目录加载点在前，解析入口在后。
        let resolve = ["resolve_resumed_session_overrides", "("].concat();
        // 判定收敛到 `models::is_usable`:必须作用在 `resolve_effective` 之后，
        // 且传原值(不是取反)。少任何一项，CI 都会在这里失败。
        let guide_call = ["unconfigured_guidance", "("].concat();
        let guide_condition = "unconfigured_guidance(yi_agent_runtime::models::is_usable(&config))";
        let offer_at = body.find(&offer).expect("run_agent must offer onboarding");
        let load_at = body
            .find(&load)
            .expect("run_agent must load config leniently");
        let catalog_at = body
            .find(&catalog)
            .expect("run_agent must load the catalog");
        let resolve_at = body
            .find(&resolve)
            .expect("run_agent must resolve the config through the catalog");
        assert!(
            !body.contains(&strict),
            "run_agent must not use the strict loader: a catalog-only machine has no key \
             until the catalog resolves, so the loader would bail before it can start"
        );
        assert!(
            offer_at < load_at,
            "the onboarding prompt must run before the config load"
        );
        assert!(
            catalog_at < resolve_at,
            "the catalog must be loaded before it is consumed by the resume resolver"
        );
        assert!(
            body.contains(&guide_call) && body.contains(guide_condition),
            "a machine with neither a key nor a catalog entry must get the guidance line, \
             and the check must require a non-empty model as well as a key"
        );
        // 全局 `.env` 路径在辅助函数里算，`prefs_path` 由它返回。
        assert!(
            helper.contains(&global),
            "onboarding must target the global env path"
        );
        assert!(
            body.contains("prepare_environment()"),
            "就绪步骤必须先跑一次，否则 workdir 会从旧路径解析"
        );
    }

    #[test]
    fn app_server_mode_uses_a_lenient_config_load() {
        // 生产入口缺 key 也必须能起来，否则新机器上引导 RPC 不可达。
        // Needle built from fragments: a literal here would match the test's own
        // source line and make this guard vacuously pass.
        let needle = ["config::load_lenient", "(&cli)"].concat();
        let source = include_str!("main.rs");
        assert!(
            source.contains(&needle),
            "run_app_server must use the lenient loader"
        );
    }

    /// The subagent worker factory feeds the daemon that the TUI attaches to on
    /// launch. It must resolve its config the same way the TUI's own turn does:
    /// leniently, then through the model catalog.
    ///
    /// A catalog-only machine (settings UI configured, `models.json` holds the
    /// key, no model env vars -- the normal state after model keys were migrated
    /// out of `.env`) has no key for the strict loader, so the strict loader
    /// bails with `API key required`. That error reached the driver's fallback
    /// arm and rendered as `Error: provider turn admission failed: ...` before
    /// the user typed anything.
    ///
    /// The guard is a source assertion because the regression is literally a
    /// one-word loader swap in one function, and because driving the real path
    /// needs a live daemon. `build_daemon_worker_factory` is isolated by slicing
    /// to the next column-0 `\nfn ` so a longer function further down cannot
    /// satisfy the needles.
    #[test]
    fn the_daemon_worker_factory_resolves_its_config_through_the_catalog() {
        // Needles built from fragments so this test's own source cannot match.
        let source = include_str!("main.rs");
        let body = source
            .split("fn build_daemon_worker_factory(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("build_daemon_worker_factory must exist");
        let strict = ["config::load(", "cli)"].concat();
        // The factory now also takes the live-settings binding for the workers it
        // starts; leniency (below) is the invariant under test.
        let lenient = ["config::load_lenient_with_binding", "(cli)"].concat();
        let catalog = ["models::load_catalog", "()"].concat();
        let resolve = ["models::resolve_effective", "(&config, &catalog"].concat();
        assert!(
            !body.contains(&strict),
            "the worker factory must not use the strict loader: a catalog-only machine has no \
             key until the catalog resolves, so the daemon would report `API key required`"
        );
        assert!(
            body.contains(&lenient),
            "the worker factory must load leniently, like run_agent and run_headless"
        );
        assert!(
            body.contains(&catalog) && body.contains(&resolve),
            "the worker factory must resolve the config through the model catalog"
        );
    }

    /// A startup failure must never be representable as a failed turn.
    ///
    /// The signature is the guard, not this test: `attach_tui_runtime` returns a
    /// bare `TuiRuntimeSession`, so there is no `Err` and no `Ok(None)` for a
    /// bring-up problem to travel through. Before it was infallible, an escaped
    /// factory error reached the driver's `Err` arm, which emitted
    /// `AgentError::ProviderTurnAdmission`; users saw
    /// `Error: provider turn admission failed: API key required: ...` on a launch
    /// where no turn had been attempted.
    ///
    /// This asserts the signature itself, so re-introducing a fallible return --
    /// the one edit that would silently restore the old channel -- fails here.
    #[test]
    fn attach_tui_runtime_reports_a_factory_failure_as_unavailable() {
        let source = include_str!("main.rs");
        let body = source
            .split("fn attach_tui_runtime(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("attach_tui_runtime must exist");
        let escaping = [
            "build_daemon_worker_factory(cli, socket_path.clone())",
            "?,",
        ]
        .concat();
        assert!(
            !body.contains(&escaping),
            "a worker-factory failure must become a TuiRuntimeSession::Unavailable notice, \
             not an escaping error that the driver renders as a failed turn"
        );
        let unavailable = ["TuiRuntimeSession::unavailable(", "reason)"].concat();
        assert!(
            body.contains(&unavailable),
            "attach_tui_runtime must funnel bring-up failures through the Unavailable notice"
        );
    }

    /// The startup path must have exactly one way to fail, and it must not be a
    /// `Result`.
    ///
    /// `attach_tui_runtime` is infallible by design: a bring-up problem is a
    /// delegation notice, never a failed turn. `Result` in its signature is the
    /// one edit that would restore the old `Error: provider turn admission
    /// failed: ...` channel, so it is asserted against directly.
    ///
    /// Needles are built from fragments so this test's own source cannot satisfy
    /// them.
    #[test]
    fn attach_tui_runtime_is_infallible() {
        let source = include_str!("main.rs");
        let header = source
            .split("fn attach_tui_runtime(")
            .nth(1)
            .and_then(|rest| rest.split('{').next())
            .expect("attach_tui_runtime must exist");
        let result = ["-> ", "Result<"].concat();
        let option = ["-> ", "Option<"].concat();
        assert!(
            !header.contains(&result),
            "attach_tui_runtime must not return Result: a startup error with a return type to \
             escape through is how it reached the turn-failure channel. Got header: {header}"
        );
        assert!(
            !header.contains(&option),
            "attach_tui_runtime must not return Option: no path ever produced a `None` session, \
             and the dead arm only invited the bug. Got header: {header}"
        );
        assert!(
            header.contains("TuiRuntimeSession"),
            "attach_tui_runtime must return the session type directly, got: {header}"
        );
    }

    /// One loader, not two.
    ///
    /// The strict loader answered "this machine is configured" differently from
    /// the lenient one, and whichever startup path picked the wrong answer turned
    /// a catalog-only machine into a launch failure. With one loader there is no
    /// wrong pick; `models::is_usable` is the only judge of usability.
    /// `migrate_env_settings` 的调用点必须在 `config::load_lenient` 之前。
    /// 反过来会让 `.env` 先被注入进程环境、随后又被改名——配置看起来迁了，
    /// 重启后消失。与 `only_the_lenient_loader_exists` 同一手法：静态扫源码。
    #[test]
    fn the_env_migration_runs_before_config_loading() {
        let source = include_str!("main.rs");
        // 迁移被抽进 `prepare_environment`，入口只负责先调它。这里断两件事：
        // 迁移确实在辅助函数里、且辅助函数先于 `config::load_lenient` 被调。
        let helper = source
            .split("fn prepare_environment(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("prepare_environment must exist");
        helper
            .find("migrate::migrate_env_settings(")
            .expect("prepare_environment must migrate .env");

        let entry = source
            .split("fn run_agent_with_seed(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("run_agent_with_seed must exist");
        let prepare_at = entry
            .find("prepare_environment()")
            .expect("the entry must run the migration helper");
        // The entry now takes the lenient loader *with* the live-settings
        // binding; the ordering requirement is unchanged, only the callee name is.
        let load_at = entry
            .find("config::load_lenient_with_binding(")
            .expect("run_agent must load config");
        assert!(
            prepare_at < load_at,
            "the .env migration must run before the config is loaded, otherwise values get \
             injected into the process env and then lost on the next start"
        );
    }

    /// `web` 入口也必须在 `web::serve` 之前迁移，否则 web 端读到的
    /// 仍是 `.env` 里的旧口径。
    #[test]
    fn the_web_entry_migrates_before_serving() {
        let source = include_str!("main.rs");
        let web_at = source
            .find("Some(Command::Web {")
            .expect("the web branch must exist");
        let body = &source[web_at..];
        let body = body
            .split("Some(Command::Run {")
            .next()
            .expect("branch ends");

        let migration_at = body
            .find("migrate::migrate_env_settings(")
            .expect("the web branch must migrate .env settings");
        let serve_at = body.find("web::serve(").expect("the web branch must serve");
        assert!(
            migration_at < serve_at,
            "the web branch must migrate before serving"
        );
    }

    #[test]
    fn only_the_lenient_loader_exists() {
        let source = include_str!("main.rs");
        let strict_needle = ["config::load(", "cli)"].concat();
        let strict_with_ref = ["config::load(", "&cli)"].concat();
        assert!(
            !source.contains(&strict_needle) && !source.contains(&strict_with_ref),
            "the strict loader must not be called: it and the lenient one disagree about \
             whether a catalog-only machine is configured"
        );
    }

    #[test]
    fn guidance_is_returned_when_the_env_has_no_model() {
        let line = unconfigured_guidance(false).expect("must report an unconfigured machine");
        assert!(line.contains("尚未配置模型"), "got {line}");
        // 文案必须点名"模型"，否则用户会以为只要填了 key 就能用——那正是
        // 本次修复前的隐式假设。
        assert!(line.contains("模型条目"), "got {line}");
    }

    #[test]
    fn no_guidance_when_the_env_is_complete() {
        assert!(unconfigured_guidance(true).is_none());
    }

    /// 两个入口都必须把「可用的原值」传给 `unconfigured_guidance`。
    ///
    /// 该函数曾经叫 `configured`，而调用点写成 `!is_usable(..)`——极性反了，
    /// 于是清单里配好模型、却没有环境变量的机器上 `yi-agent run` 直接报
    /// 「尚未配置模型」。这个断言挡住同类笔误再溜进来。
    #[test]
    fn every_entry_point_passes_the_usable_value_through_unchanged() {
        let source = include_str!("main.rs");
        for (needle, why) in [
            (
                [
                    "unconfigured_guidance(!",
                    "yi_agent_runtime::models::is_usable(&config)",
                ]
                .concat(),
                "call sites must not invert is_usable",
            ),
            (
                [
                    "if let Some(line) = unconfigured_guidance(",
                    "yi_agent_runtime::models::is_usable(&config)) {",
                ]
                .concat(),
                "call sites must pass is_usable(&config) directly",
            ),
        ] {
            if why.contains("must not invert") {
                assert!(!source.contains(&needle), "{why}");
            } else {
                // Every entry that can reach a provider must check usability
                // after resolving the catalog: `run`, the TUI, and `schedule`
                // (the latter stopped relying on the loader's bail once the
                // strict loader was removed). A floor, not an exact count --
                // pinning the number made adding a fourth entry a test failure
                // for no reason.
                let count = source.matches(&needle).count();
                assert!(
                    count >= 3,
                    "every entry that can call a provider must check usability after \
                     resolving the catalog; found {count} call sites, expected at least 3 \
                     (`run`, the TUI, `schedule`) ({why})"
                );
            }
        }
    }

    /// `run` 必须让清单的默认条目补全配置后再判定，否则「模型只在 models.json」
    /// 的机器会被误判成未配置。
    #[test]
    fn run_headless_resolves_the_catalog_before_deciding() {
        let source = include_str!("main.rs");
        let body = source
            .split("fn run_headless(")
            .nth(1)
            .expect("run_headless must exist");
        let body = &body[..body.find("// Resolve prompt").expect("prompt marker")];
        assert!(
            body.contains("resolve_effective(&config, &catalog, None)"),
            "run_headless must resolve the catalog default before the unconfigured check"
        );
    }

    #[test]
    fn set_model_control_command_distinguishes_its_payload() {
        // Guards against a `PartialEq` that ignores the payload (e.g. compares only
        // the discriminant): two different models must not compare equal, and
        // `SetModel` must not compare equal to a payload-less variant.
        let a = DriverControl::SetModel(Some("claude-opus-4-1".into()));
        let b = DriverControl::SetModel(Some("claude-sonnet-4-5".into()));
        assert_ne!(a, b);
        assert_ne!(a, DriverControl::McpRefresh);
        // `None` clears the override and must not compare equal to a named switch.
        assert_ne!(DriverControl::SetModel(None), a);
        assert_eq!(DriverControl::SetModel(Some("claude-opus-4-1".into())), a,);
    }

    #[test]
    fn set_reasoning_effort_control_command_distinguishes_its_payload() {
        // Same guard as `SetModel`: a `PartialEq` that ignored the payload would
        // make two different tiers equal, and a clear (`None`) indistinguishable
        // from "no command".
        let high = DriverControl::SetReasoningEffort(Some("high".into()));
        assert_ne!(high, DriverControl::SetReasoningEffort(Some("low".into())));
        assert_ne!(DriverControl::SetReasoningEffort(None), high);
        assert_ne!(high, DriverControl::McpRefresh);
        assert_eq!(DriverControl::SetReasoningEffort(Some("high".into())), high);
    }

    /// `/effort` must rebuild the agent with the new request-level effort while
    /// (a) keeping the session `Arc` and (b) reusing the live provider — effort
    /// is a request parameter, so dropping the provider would throw away the
    /// channel probe cache and the effort-rejection cache.
    ///
    /// The rebuild is a private closure step in the driver loop, so this mirrors
    /// it against the same primitives the loop uses.
    #[test]
    fn effort_rebuild_applies_gen_params_and_keeps_the_session() {
        let mut agent = yi_agent_core::Agent::new(
            Arc::new(NeverCalledProvider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            yi_agent_core::AgentConfig::default(),
        );
        let session = agent.session_handle();
        session
            .lock()
            .unwrap()
            .push(yi_agent_core::Message::user("before the rebuild"));
        let dir = tempfile::tempdir().expect("tempdir");
        let checker = yi_agent_runtime::bootstrap::load_permission_checker(dir.path(), true)
            .expect("checker");
        let (decision_tx, decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
        drop(decision_tx);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let provider: Arc<dyn Provider> = Arc::new(NeverCalledProvider);
        let mut rebuild_config = yi_agent_core::AgentConfig::default();

        // `SetReasoningEffort(Some("high"))`, exactly as the driver handles it.
        let mut next_config = rebuild_config.clone();
        next_config.gen_params.reasoning_effort = Some("high".into());
        agent = rebuild_driver_agent(
            Arc::clone(&provider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            next_config.clone(),
            Arc::clone(&checker),
            Arc::clone(&decision_rx),
            Arc::clone(&session),
        );
        rebuild_config = next_config;

        assert_eq!(
            agent.config().gen_params.reasoning_effort.as_deref(),
            Some("high")
        );
        assert!(
            Arc::ptr_eq(&session, &agent.session_handle()),
            "the /effort rebuild must not replace the session Arc"
        );
        assert_eq!(
            session.lock().unwrap().messages().len(),
            1,
            "the transcript must survive the effort switch"
        );

        // `SetReasoningEffort(None)` clears it again.
        let mut cleared = rebuild_config.clone();
        cleared.gen_params.reasoning_effort = None;
        agent = rebuild_driver_agent(
            provider,
            Arc::new(yi_agent_core::ToolRegistry::new()),
            cleared.clone(),
            checker,
            decision_rx,
            Arc::clone(&session),
        );
        assert_eq!(
            agent.config().gen_params.reasoning_effort,
            None,
            "clearing must fall back to no field sent"
        );
    }

    /// Regression for Task 8 review R1: `/model` must move the **live provider**
    /// too, so a following `/effort default` rebuilds against the new provider.
    ///
    /// The reviewed bug rebuilt against the startup provider, whose baked
    /// `reasoning_effort` the request omits and re-fills — after `/effort
    /// default` cleared the override that re-injected the *previous* model's
    /// effort. The composition below fails if the live provider is not tracked.
    #[test]
    fn model_switch_moves_the_provider_used_by_a_later_effort_switch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let checker = yi_agent_runtime::bootstrap::load_permission_checker(dir.path(), true)
            .expect("checker");
        let (decision_tx, decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
        drop(decision_tx);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let startup_provider: Arc<dyn Provider> = Arc::new(NeverCalledProvider);
        let switched_provider: Arc<dyn Provider> = Arc::new(NeverCalledProvider);
        let mut live = LiveRebuild::new(
            Arc::clone(&startup_provider),
            yi_agent_core::AgentConfig::default(),
        );
        let mut agent = yi_agent_core::Agent::new(
            Arc::clone(&startup_provider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            yi_agent_core::AgentConfig::default(),
        );
        let session = agent.session_handle();

        // `/model <entry>` where the catalog entry resolves model `model-b` and
        // declared a default effort of `medium`.
        let mut effective = test_config();
        effective.model = "model-b".into();
        effective.reasoning_effort = Some("medium".into());
        agent = live.apply_selection(
            &effective,
            Arc::clone(&switched_provider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            Arc::clone(&checker),
            Arc::clone(&decision_rx),
            Arc::clone(&session),
        );
        assert_eq!(agent.config().model, "model-b");
        assert_eq!(
            agent.config().gen_params.reasoning_effort.as_deref(),
            Some("medium")
        );

        // `/effort default`: clear the override. The rebuild must use the
        // SWITCHED provider (effort is a request parameter, so the provider is
        // deliberately kept) — otherwise its stale baked effort wins.
        live.set_effort(None);
        let cleared = live.rebuild(
            Arc::new(yi_agent_core::ToolRegistry::new()),
            Arc::clone(&checker),
            Arc::clone(&decision_rx),
            Arc::clone(&session),
        );
        assert!(
            Arc::ptr_eq(&live.provider, &switched_provider),
            "the live provider must track /model so a later /effort rebuilds on \
             the new provider (R1)"
        );
        assert_eq!(
            cleared.config().gen_params.reasoning_effort.as_deref(),
            Some("medium"),
            "/effort default must reclaim the current entry's default (design \
             §4.2 level 2), not resurrect the previous model's effort nor send \
             no field at all"
        );
        assert_eq!(cleared.config().model, "model-b");
        assert!(
            Arc::ptr_eq(&session, &cleared.session_handle()),
            "the switch must keep the caller's session Arc"
        );
    }

    /// Task 8 review R2 (second hole): a `/model` switch must not drop the
    /// **session** `/effort` override, and the effort the driver sends must keep
    /// equalling the effort `/effort` reports.
    ///
    /// The reviewed bug: `apply_selection` wrote `effective.reasoning_effort`
    /// straight into `gen_params.reasoning_effort`, so `/effort high` followed by
    /// a `/model` whose entry is silent cleared the field — while the TUI (which
    /// never clears `effort_override` on `ModelSelected`) went on printing
    /// `high（会话覆盖）`. Design §4.2 precedence is 会话覆盖 → 条目默认 → 未设置:
    /// `/model` changes level 2 only, never level 1. The app-server reference
    /// (`SessionCommand::SetModel`) clones the agent config and overwrites just
    /// `model`, so its thread-level effort survives; the TUI must match.
    #[test]
    fn a_model_switch_keeps_the_session_effort_override() {
        use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
        let entry = |name: &str, effort: Option<&str>| ModelEntry {
            name: name.into(),
            provider: ModelProvider::Openai,
            api_url: "https://x.example".into(),
            model: name.into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: effort.map(str::to_string),
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        };
        // `/model Y`: Y declares no effort of its own.
        let catalog = ModelCatalog {
            models: vec![entry("Y", None)],
            default_model: Some("Y".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let checker = yi_agent_runtime::bootstrap::load_permission_checker(dir.path(), true)
            .expect("checker");
        let (decision_tx, decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
        drop(decision_tx);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let startup_provider: Arc<dyn Provider> = Arc::new(NeverCalledProvider);
        let switched_provider: Arc<dyn Provider> = Arc::new(NeverCalledProvider);
        let mut live = LiveRebuild::new(
            Arc::clone(&startup_provider),
            yi_agent_core::AgentConfig::default(),
        );
        let mut agent = yi_agent_core::Agent::new(
            Arc::clone(&startup_provider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            yi_agent_core::AgentConfig::default(),
        );
        let session = agent.session_handle();

        // `/effort high`: the session override (level 1), provider kept.
        live.set_effort(Some("high".into()));
        assert_eq!(
            live.config.gen_params.reasoning_effort.as_deref(),
            Some("high")
        );

        // `/model Y`, Y silent: level 2 changes, level 1 must survive.
        let mut effective = test_config();
        effective.model = "Y".into();
        effective.reasoning_effort = None;
        agent = live.apply_selection(
            &effective,
            Arc::clone(&switched_provider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            Arc::clone(&checker),
            Arc::clone(&decision_rx),
            session,
        );
        let sent = agent.config().gen_params.reasoning_effort.clone();
        let (reported, source) =
            crate::tui::app::resolve_effort_state(Some("high"), &catalog, Some("Y"), false);
        assert_eq!(
            sent.as_deref(),
            Some("high"),
            "/model must not drop the session effort override"
        );
        assert_eq!(
            sent, reported,
            "the driver sent {sent:?} but /effort reported {reported:?}"
        );
        assert_eq!(source, crate::tui::app::EffortSource::Session);

        // Same again when the entry declares a DIFFERENT effort: level 1 still
        // beats level 2, and sent still equals reported.
        let loud = ModelCatalog {
            models: vec![entry("Y", Some("low"))],
            default_model: Some("Y".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };
        let mut loud_effective = test_config();
        loud_effective.model = "Y".into();
        loud_effective.reasoning_effort = Some("low".into());
        agent = live.apply_selection(
            &loud_effective,
            switched_provider,
            Arc::new(yi_agent_core::ToolRegistry::new()),
            checker,
            decision_rx,
            agent.session_handle(),
        );
        let sent = agent.config().gen_params.reasoning_effort.clone();
        let (reported, _) =
            crate::tui::app::resolve_effort_state(Some("high"), &loud, Some("Y"), false);
        assert_eq!(sent.as_deref(), Some("high"));
        assert_eq!(sent, reported);

        // `/effort default` now reclaims level 2 — the current entry's default —
        // rather than clearing the field outright.
        live.set_effort(None);
        assert_eq!(
            live.config.gen_params.reasoning_effort.as_deref(),
            Some("low")
        );
    }

    /// 构造一个带指定默认条目的最小清单，供 resume 解析测试复用。
    fn resume_catalog_with(
        default: &str,
        effort: Option<&str>,
    ) -> yi_agent_runtime::models::ModelCatalog {
        use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
        ModelCatalog {
            models: vec![ModelEntry {
                name: default.into(),
                provider: ModelProvider::Openai,
                api_url: "https://x.example".into(),
                model: default.into(),
                api_key: "sk-secret".into(),
                api_style: None,
                reasoning_effort: effort.map(str::to_string),
                reasoning_capabilities: None,
                context_length: None,
                limits: None,
            }],
            default_model: Some(default.into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        }
    }

    /// resume 还原历史模型与合法 effort：模型按会话覆盖选条目，effort 作为独立
    /// 的 `restored_effort` 返回，而不是混进 `effective.reasoning_effort`。
    #[test]
    fn resolve_resumed_session_overrides_restores_saved_model_and_effort() {
        let mut config = test_config();
        config.model_injected = false;
        let catalog = resume_catalog_with("Saved", Some("low"));

        let (effective, model_ref, effort) = resolve_resumed_session_overrides(
            &config,
            &catalog,
            false,
            Some("Saved"),
            Some("high"),
        );
        assert_eq!(model_ref.as_deref(), Some("Saved"), "UI 应还原选中项");
        assert_eq!(effort.as_deref(), Some("high"), "合法覆盖应被还原");
        assert_eq!(effective.model, "Saved");
        // 关键：条目默认仍是条目自己的值，没有被恢复的覆盖覆盖掉。
        assert_eq!(
            effective.reasoning_effort.as_deref(),
            Some("low"),
            "effective.reasoning_effort 必须是条目默认，供 /effort default 回落"
        );
    }

    /// 显式 `--model` 或整包注入压过历史 `model_ref`：UI 初始选中为 `None`，
    /// 模型解析走注入/清单默认，而不是被历史值拽走。
    #[test]
    fn resolve_resumed_session_overrides_respects_explicit_cli_model_or_injection() {
        let catalog = resume_catalog_with("Saved", Some("low"));

        // `--model` 显式给出：历史 model_ref 被忽略。
        let config = test_config();
        let (_, model_ref, _) =
            resolve_resumed_session_overrides(&config, &catalog, true, Some("Saved"), Some("high"));
        assert_eq!(model_ref, None, "显式 CLI 模型必须压过历史选择");

        // 整包注入存在：同样忽略历史 model_ref。
        let mut injected = test_config();
        injected.model_injected = true;
        let (_, model_ref, _) = resolve_resumed_session_overrides(
            &injected,
            &catalog,
            false,
            Some("Saved"),
            Some("high"),
        );
        assert_eq!(model_ref, None, "整包注入必须压过历史选择");
    }

    /// 历史 `model_ref` 已不在清单里：回落默认，UI 选中为 `None`，不阻断。
    #[test]
    fn resolve_resumed_session_overrides_falls_back_when_saved_model_missing_from_catalog() {
        let config = test_config();
        let catalog = resume_catalog_with("Current", Some("low"));

        let (effective, model_ref, effort) =
            resolve_resumed_session_overrides(&config, &catalog, false, Some("Gone"), Some("high"));
        assert_eq!(model_ref, None, "缺失条目必须回落到默认，不得选中幽灵模型");
        assert_eq!(effective.model, "Current", "必须回落到清单默认条目");
        // effort 仍可独立还原：模型条目没了不代表 effort 覆盖失效（仍属七档）。
        assert_eq!(effort.as_deref(), Some("high"));
    }

    /// 恢复的会话覆盖必须只写 `session_effort_override`，`entry_effort` 保持条目
    /// 默认；这样 `/effort default` 回落到条目默认（`low`），而不是 `None` 或
    /// 旧的 `high`。
    ///
    /// 这是本任务最易错的一处：若把恢复值写进 `entry_effort`，`/effort default`
    /// 会回落到 `high`（旧覆盖）而不是 `low`（条目默认），用户以为清掉了却没变。
    #[test]
    fn live_rebuild_preserves_entry_effort_when_initialized_with_resumed_override() {
        let provider: Arc<dyn Provider> = Arc::new(NeverCalledProvider);
        // 条目默认 "low"——由 `resolve_effective` 写进 config.gen_params。
        let mut config = yi_agent_core::AgentConfig::default();
        config.gen_params.reasoning_effort = Some("low".into());

        let live = LiveRebuild::with_live_settings_and_effort_override(
            Arc::clone(&provider),
            config,
            None,
            Some("high".into()),
        );
        assert_eq!(
            live.entry_effort.as_deref(),
            Some("low"),
            "entry_effort 必须是条目默认，而不是恢复的覆盖"
        );
        assert_eq!(
            live.session_effort_override.as_deref(),
            Some("high"),
            "恢复的覆盖只进 session_effort_override"
        );
        assert_eq!(
            live.config.gen_params.reasoning_effort.as_deref(),
            Some("high"),
            "resume 后首个请求就必须发出恢复的档位"
        );

        // `/effort default`：清覆盖，回落到条目默认 "low"，而非 None 或 "high"。
        let mut live = live;
        live.set_effort(None);
        assert!(live.session_effort_override.is_none());
        assert_eq!(
            live.config.gen_params.reasoning_effort.as_deref(),
            Some("low"),
            "/effort default 必须回落到条目默认，而不是 None 或旧覆盖"
        );
    }

    /// 生产路径的顺序守卫：resume + 恢复 effort 后，`entry_effort` 必须是**条目
    /// 默认**，首帧 agent 与后续 `rebuild()` 必须发**恢复的覆盖**。
    ///
    /// 上一个测试手工构造 `LiveRebuild`，恰好绕开了生产路径——真实路径曾先把
    /// 覆盖写进 `agent_config`，再把它当条目默认传进来，于是 `entry_effort` 被
    /// 污染、`/effort default` 永远回落到旧覆盖，而所有测试都是绿的。这里调用
    /// 生产同款入口 `start_for_session`，因此能抓住那一版：
    ///
    /// 变异（把覆盖提前写进 `entry_config`，即回到旧写法）→
    /// `entry_effort` 变成 `Some("high")`，第一条与最后一条断言同时失败。
    #[test]
    fn resumed_session_keeps_entry_effort_separate_from_the_restored_override() {
        let provider: Arc<dyn Provider> = Arc::new(NeverCalledProvider);
        // 条目默认 "low"，由 `resolve_effective` 写进 `config.gen_params`。
        let mut entry_config = yi_agent_core::AgentConfig::default();
        entry_config.gen_params.reasoning_effort = Some("low".into());

        let (mut live, first_request) = LiveRebuild::start_for_session(
            Arc::clone(&provider),
            entry_config,
            None,
            Some("high".into()),
        );
        assert_eq!(
            live.entry_effort.as_deref(),
            Some("low"),
            "entry_effort 必须保持条目默认：启动路径不得把恢复的覆盖当成条目默认"
        );
        assert_eq!(
            live.session_effort_override.as_deref(),
            Some("high"),
            "恢复的档位只能进 session_effort_override"
        );
        // 首个请求 = driver 首帧 agent 用的配置 = 之后每次 rebuild 用的配置。
        assert_eq!(
            first_request.gen_params.reasoning_effort.as_deref(),
            Some("high"),
            "resume 后首个请求必须带上恢复的档位"
        );
        assert_eq!(
            live.config.gen_params.reasoning_effort.as_deref(),
            Some("high"),
            "首帧配置与重建配置必须同源，不能一套带覆盖、一套不带"
        );

        // `/effort default` 必须回到条目默认，证明 `entry_effort` 没被污染。
        live.set_effort(None);
        assert_eq!(
            live.config.gen_params.reasoning_effort.as_deref(),
            Some("low"),
            "/effort default 必须回落到条目默认，而不是恢复的旧覆盖"
        );
    }

    /// 上面那个测试只能证明「给定条目默认配置时顺序是对的」；真正出过事的是
    /// **调用方喂错了参数**——它先把恢复的覆盖写进 `agent_config`，再当作条目
    /// 默认传给 `LiveRebuild`。参数本身就错的缺陷，行为断言抓不到（喂什么就
    /// 断言什么），所以这里静态钉住生产的两端：
    ///
    /// 1. `run_agent_with_seed` 交给 `run_tui_agent` 的 `agent_config` 必须是
    ///    `build_agent_config` 的直接产物，中间不得写入 `reasoning_effort`；
    /// 2. `run_tui_agent` 必须经 `start_for_session` 构造 `live`，并且把恢复的
    ///    覆盖作为**第四个参数**传入，而不是提前烘焙进配置。
    ///
    /// 变异：恢复 `if let Some(tier) = &restored_effort { agent_config.gen_params
    /// .reasoning_effort = ... }`，或把 `start_for_session` 换回
    /// `with_live_settings_and_effort_override(.., agent_config.clone(), ..)` → 本
    /// 测试失败。
    #[test]
    fn the_resumed_override_never_reaches_live_rebuild_as_the_entry_default() {
        let source = include_str!("main.rs");

        // (1) `run_agent_with_seed` 交给 `run_tui_agent` 的配置必须是条目默认，
        //     不得在函数内被写入恢复的覆盖。
        let entry = source
            .split("fn run_agent_with_seed(")
            .nth(1)
            .expect("run_agent_with_seed must exist");
        let entry = &entry[..entry.find("\nfn ").expect("run_agent_with_seed must end")];
        assert!(
            !entry.contains("agent_config.gen_params.reasoning_effort"),
            "run_agent_with_seed 不得把恢复的 effort 覆盖写进 agent_config：那份配置是\
             entry_effort 的唯一来源，写进去会让 /effort default 永远回落到旧覆盖\
             （这正是上一版的缺陷）"
        );

        // (2) driver 侧必须用会话启动入口，并把覆盖作为独立参数传入。
        let driver = source
            .split("fn run_tui_agent(")
            .nth(1)
            .expect("run_tui_agent must exist");
        let driver = &driver[..driver.find("\nfn ").expect("run_tui_agent must end")];
        let call = driver
            .split("let (mut live, config_clone) = LiveRebuild::start_for_session(")
            .nth(1)
            .expect("run_tui_agent must build `live` via LiveRebuild::start_for_session")
            .split(");")
            .next()
            .expect("start_for_session call must be terminated");
        assert!(
            call.contains("restored_effort"),
            "恢复的覆盖必须作为 start_for_session 的参数传入，而不是烘焙进配置"
        );
        assert!(
            !call.contains("agent_config.clone()"),
            "start_for_session 的第二个参数是条目默认配置；传 agent_config 的克隆\
             会诱导后人再把覆盖写回去。这里直接传 agent_config（所有权移交）"
        );
    }

    /// Mirror of the above with **no** session override: the entry default must
    /// track `/model` (silent entry → unsent, loud entry → sent) and stay equal
    /// to what `/effort` reports. Paired with
    /// `startup_sends_the_effort_the_tui_reports`, this pins design §4.2 level 2
    /// end to end.
    #[test]
    fn a_model_switch_tracks_the_entry_default_without_an_override() {
        use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
        let entry = |name: &str, effort: Option<&str>| ModelEntry {
            name: name.into(),
            provider: ModelProvider::Openai,
            api_url: "https://x.example".into(),
            model: name.into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: effort.map(str::to_string),
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        };
        let catalog = ModelCatalog {
            models: vec![entry("Y", None), entry("Z", Some("low"))],
            default_model: Some("Y".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let checker = yi_agent_runtime::bootstrap::load_permission_checker(dir.path(), true)
            .expect("checker");
        let (decision_tx, decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
        drop(decision_tx);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let mut live = LiveRebuild::new(
            Arc::new(NeverCalledProvider) as Arc<dyn Provider>,
            yi_agent_core::AgentConfig::default(),
        );
        let mut agent = yi_agent_core::Agent::new(
            Arc::new(NeverCalledProvider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            yi_agent_core::AgentConfig::default(),
        );
        let session = agent.session_handle();

        // `/model Y` (silent): unset stays unset, and stays unsent.
        let mut y = test_config();
        y.model = "Y".into();
        y.reasoning_effort = None;
        agent = live.apply_selection(
            &y,
            Arc::new(NeverCalledProvider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            Arc::clone(&checker),
            Arc::clone(&decision_rx),
            Arc::clone(&session),
        );
        let sent = agent.config().gen_params.reasoning_effort.clone();
        let (reported, source) =
            crate::tui::app::resolve_effort_state(None, &catalog, Some("Y"), false);
        assert_eq!(sent, None, "a silent entry must send no field");
        assert_eq!(sent, reported);
        assert_eq!(source, crate::tui::app::EffortSource::Unset);

        // `/model Z` (loud `low`): the entry default now applies to both sides.
        let mut z = test_config();
        z.model = "Z".into();
        z.reasoning_effort = Some("low".into());
        agent = live.apply_selection(
            &z,
            Arc::new(NeverCalledProvider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            Arc::clone(&checker),
            Arc::clone(&decision_rx),
            Arc::clone(&session),
        );
        let sent = agent.config().gen_params.reasoning_effort.clone();
        let (reported, source) =
            crate::tui::app::resolve_effort_state(None, &catalog, Some("Z"), false);
        assert_eq!(sent.as_deref(), Some("low"));
        assert_eq!(sent, reported);
        assert_eq!(source, crate::tui::app::EffortSource::Entry);
    }

    /// Task 8 review R2 (residual): the effort the TUI **sends** at startup and
    /// the effort its `/effort` status **reports** must come from ONE
    /// entry-selection rule.
    ///
    /// `resolve_effort_state` (and the app-server's `resolve_effective`) select
    /// session override → catalog `default_model`. Startup previously preferred
    /// the entry matching `config.model`, so with `YI_AGENT_MODEL` naming a
    /// non-default entry the request carried that entry's effort while `/effort`
    /// printed the `default_model` entry's — reported `Unset` != sent `low`. This
    /// cross-check fails under the old `config.model`-first rule and is the
    /// regression guard for the unified rule.
    #[test]
    fn startup_sends_the_effort_the_tui_reports() {
        use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
        let entry = |name: &str, effort: Option<&str>| ModelEntry {
            name: name.into(),
            provider: ModelProvider::Openai,
            api_url: "https://x.example".into(),
            model: name.into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: effort.map(str::to_string),
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        };
        let make_catalog = |default: &str| ModelCatalog {
            models: vec![
                entry("HORIZON-OG-Luna", Some("low")),
                entry("HORIZON-DeepSeek", None),
            ],
            default_model: Some(default.into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };

        // The env model ("HORIZON-OG-Luna") is NOT the catalog default and
        // declares a different effort than the default entry.
        let catalog = make_catalog("HORIZON-DeepSeek");
        let mut config = test_config();
        config.model = "HORIZON-OG-Luna".into();
        config.reasoning_effort = None; // `load_inner`'s hardcoded default

        let sent =
            yi_agent_runtime::models::resolve_effective(&config, &catalog, None).reasoning_effort;
        let (reported, source) = crate::tui::app::resolve_effort_state(None, &catalog, None, false);
        assert_eq!(
            sent, reported,
            "startup reported {reported:?} ({source:?}) but sent {sent:?}"
        );
        // The unified rule follows `default_model`, whose entry is silent here:
        // unset stays unset (zero regression for the owner's setup).
        assert_eq!(sent, None);

        // A `default_model` entry that declares an effort applies to startup and
        // is what `/effort` reports.
        let loud = make_catalog("HORIZON-OG-Luna");
        let sent =
            yi_agent_runtime::models::resolve_effective(&config, &loud, None).reasoning_effort;
        let (reported, _) = crate::tui::app::resolve_effort_state(None, &loud, None, false);
        assert_eq!(sent.as_deref(), Some("low"));
        assert_eq!(sent, reported);
    }

    /// Task 3 review fix round 1 (Finding 2): with an **injected** package the
    /// send path suppresses the catalog entry, so `/effort` must suppress it too.
    ///
    /// The reviewed defect: `/effort` picked the entry without knowing about
    /// injection (session override → `current_model_ref` → catalog
    /// `default_model`), while `effective_entry_for` returns `None` under
    /// injection. With an injected package, no `/model` selection, and a catalog
    /// default that declares an effort, `/effort` named that tier (清单条目默认)
    /// while the request carried nothing — reported != sent, the exact Task 8 R2
    /// defect the deleted `startup_config_from_catalog` existed to prevent. The
    /// existing guard could not see it: `test_config()` hardcodes
    /// `model_injected: false`, a state the strict loader could never produce and
    /// which the catalog-only path now *does* produce.
    #[test]
    fn an_injected_startup_reports_the_effort_it_sends() {
        use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
        let entry = |name: &str, effort: Option<&str>| ModelEntry {
            name: name.into(),
            provider: ModelProvider::Openai,
            api_url: "https://x.example".into(),
            model: name.into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: effort.map(str::to_string),
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        };
        let catalog = ModelCatalog {
            models: vec![
                entry("HORIZON-OG-Luna", Some("low")),
                entry("HORIZON-DeepSeek", None),
            ],
            default_model: Some("HORIZON-OG-Luna".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };

        // The injected package: provider + api_key supplied out-of-band. The
        // catalog default declares `low`, but injection beats it (chain level 2).
        let mut config = test_config();
        config.model_injected = true;
        config.reasoning_effort = None; // `load_inner`'s hardcoded default

        // No `/model` selection: the catalog default's tier must NOT leak into
        // the report, because the request does not carry it.
        let sent =
            yi_agent_runtime::models::resolve_effective(&config, &catalog, None).reasoning_effort;
        let (reported, source) = crate::tui::app::resolve_effort_state(None, &catalog, None, true);
        assert_eq!(
            sent, reported,
            "injected startup reported {reported:?} ({source:?}) but sent {sent:?}"
        );
        assert_eq!(sent, None, "the injected package declares no effort");
        assert_eq!(
            source,
            crate::tui::app::EffortSource::Unset,
            "an injected package must report 未设置, not the catalog default's tier"
        );

        // A `/model` selection beats the injection on BOTH legs (chain level 1:
        // session override > injection > catalog default).
        let sent =
            yi_agent_runtime::models::resolve_effective(&config, &catalog, Some("HORIZON-OG-Luna"))
                .reasoning_effort;
        let (reported, source) =
            crate::tui::app::resolve_effort_state(None, &catalog, Some("HORIZON-OG-Luna"), true);
        assert_eq!(sent.as_deref(), Some("low"));
        assert_eq!(sent, reported);
        assert_eq!(source, crate::tui::app::EffortSource::Entry);
    }

    /// Startup must adopt the catalog entry's `api_style`, not just its
    /// `reasoning_effort`.
    ///
    /// Startup previously mirrored only the effort field
    /// (noted explicitly in its old doc comment), leaving `RuntimeConfig.api_style`
    /// at the hardcoded `Auto` that `load_inner` sets. `Auto` targets
    /// `/responses` for an unknown gateway, so a catalog entry pinned to
    /// `"chat"` — the only channel that round-trips DeepSeek's
    /// `reasoning_content` (spec §8.2) — was silently ignored at CLI/TUI
    /// startup while the desktop and the TUI's `/model` switch honored it. The
    /// two entry-selection sites must agree on `api_style` exactly as they do
    /// on effort.
    #[test]
    fn startup_adopts_the_entries_api_style() {
        use yi_agent_core::ApiStyle;
        use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
        let entry = |name: &str, style: Option<&str>| ModelEntry {
            name: name.into(),
            provider: ModelProvider::Openai,
            api_url: "https://llmapi.horizon.auto/v1".into(),
            model: name.into(),
            api_key: "sk-secret".into(),
            api_style: style.map(str::to_string),
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        };
        let catalog = |default: &str| ModelCatalog {
            models: vec![
                entry("HORIZON-DeepSeek", Some("chat")),
                entry("HORIZON-OG-Luna", Some("responses")),
            ],
            default_model: Some(default.into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };

        // The default entry declares "chat": startup must send it (today it
        // silently stays `Auto` -> `/responses`, the reported bug).
        let mut config = test_config();
        config.api_style = ApiStyle::Auto; // `load_inner`'s hardcoded default
        let sent = yi_agent_runtime::models::resolve_effective(
            &config,
            &catalog("HORIZON-DeepSeek"),
            None,
        )
        .api_style;
        assert_eq!(sent, ApiStyle::Chat);

        // A different default entry's style flows through too.
        let sent =
            yi_agent_runtime::models::resolve_effective(&config, &catalog("HORIZON-OG-Luna"), None)
                .api_style;
        assert_eq!(sent, ApiStyle::Responses);

        // An entry that is silent on `api_style` leaves the startup default
        // (`Auto`) untouched — zero regression for catalogs that don't set it.
        let silent = ModelCatalog {
            models: vec![entry("HORIZON-X", None)],
            default_model: Some("HORIZON-X".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };
        let sent = yi_agent_runtime::models::resolve_effective(&config, &silent, None).api_style;
        assert_eq!(sent, ApiStyle::Auto);
    }

    #[test]
    fn manual_compaction_outcome_events_preserve_counts_and_errors() {
        use yi_agent_core::AgentEvent;
        assert!(matches!(
            manual_compaction_outcome_event(9, Ok(4)),
            AgentEvent::ManualCompacted {
                old_msg_count: 9,
                new_msg_count: 4
            }
        ));
        assert!(matches!(
            manual_compaction_outcome_event(3, Err("没有可压缩的历史".into())),
            AgentEvent::ManualCompactFailed { message } if message == "没有可压缩的历史"
        ));
    }

    #[test]
    #[cfg(unix)]
    fn the_supervisor_loop_starts_a_manifest_when_its_switch_is_on() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path();
        // 假子进程：写标记后睡。
        let marker = workdir.join("child.pid");
        let child = workdir.join("child.sh");
        std::fs::write(
            &child,
            format!("#!/bin/sh\necho $$ > {}\nsleep 30\n", marker.display()),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&child).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&child, perms).unwrap();
        }
        let manifests = workdir.join(".yi-agent/supervisors");
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(
            manifests.join("demo.json"),
            format!(
                // 键必须在注册表里：未注册的名字一律读成关（只有注册表里的
                // 才能开），用一个自造的键会让这条测试永远等不到子进程。
                r#"{{"name":"demo","command":"{}","args":[],"switch_key":"example_plugin_switch","restart_backoff_ms":50,"restart_backoff_max_ms":200}}"#,
                child.display()
            ),
        )
        .unwrap();
        // 开关在**全局层**（`flags.json`），项目层 `preferences.json` 不参与进程
        // 起停——那个键由插件自己写，停掉进程就没人能拨回来。
        let flags = workdir.join("flags.json");
        std::fs::write(
            &flags,
            r#"{"version":1,"flags":{"example_plugin_switch":true}}"#,
        )
        .unwrap();

        // 转发表按 daemon 的 runtime 目录分区；这条测试不起 daemon，给一个
        // 项目内路径即可，与生产侧 `Layout::for_workdir` 的推导一致。
        //
        // 两处注入都是必须的：测试二进制的构建类型恒为 `release`（`build_kind()`
        // 只有 `yi-agent` 启动时才被注入），而 `release` 下任何 flag 都不生效——
        // 不注入 dev 就永远看不到子进程被拉起，测试会变成在断言一条死路径。
        let runtime_dir = workdir.join(".yi-agent/runtime");
        // 不刷新清单：假子进程忽略 argv，被当成 `manifest` 调会立刻写出 marker
        // （假阳性）并空等满超时。校准行为由 supervisors 的集成测试覆盖。
        let handle = yi_agent_runtime::supervise::serve_without_manifest_refresh(
            workdir,
            &runtime_dir,
            Some(flags),
            Some("dev"),
        );
        // 宽预算：本测试断言的是「监督器会拉起子进程」，不是「它 3 秒内拉起」。
        // 实测全量并发下这一拍要 3.03s（单跑 0.52s），固定 3s 只是把机器负载
        // 写进了断言。30s 是 backstop，不是期望值——正常情况下 1s 内就返回。
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut started = false;
        while Instant::now() < deadline {
            if marker.exists() {
                started = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        handle.stop();
        assert!(started, "the supervisor loop should have started the child");
    }

    #[test]
    fn parse_listen_accepts_ws_with_an_address() {
        match parse_listen("ws://127.0.0.1:8790").unwrap() {
            Listen::Ws(addr) => assert_eq!(addr.port(), 8790),
            _ => panic!("ws:// must parse to a Ws listener"),
        }
    }

    #[test]
    fn parse_listen_rejects_other_transports() {
        assert!(parse_listen("tcp://127.0.0.1:9000").is_err());
        assert!(parse_listen("ws://not-an-address").is_err());
    }

    /// `--listen relay://<ws-url>` 是 `--relay` 的等价长写法:剥掉 `relay://`
    /// 前缀后应得到裸的 `wss://` 电脑侧端点。
    #[test]
    fn parse_listen_accepts_a_relay_url() {
        match parse_listen("relay://wss://relay.example/connect?session=abc").unwrap() {
            Listen::Relay(url) => assert_eq!(url, "wss://relay.example/connect?session=abc"),
            other => panic!("relay:// must parse to a Relay listener, got {other:?}"),
        }
    }

    /// `relay://` 后面必须是 `ws://`/`wss://`,且不能为空。
    #[test]
    fn parse_listen_rejects_a_malformed_relay_url() {
        assert!(parse_listen("relay://").is_err());
        assert!(parse_listen("relay://http://relay.example").is_err());
    }

    /// 行为变更(spec §6):`--relay` 不给 `--listen` 时**不再是**纯中继,而是
    /// 「stdio + 中继合一」,即桌面 GUI 的 stdio 与手机的中继共用一个 `serve()`。
    #[test]
    fn app_server_relay_without_listen_is_merged() {
        use clap::Parser;
        let cli = Cli::parse_from([
            "yi-agent",
            "app-server",
            "--relay",
            "wss://r/connect?session=x",
        ]);
        match app_server_mode(&cli).unwrap() {
            AppServerMode::StdioWithRelay(url) => {
                assert_eq!(url, "wss://r/connect?session=x");
            }
            other => panic!("--relay alone must be stdio+relay, got {other:?}"),
        }
    }

    /// 显式写 `--listen stdio://` 与默认值等价,同样是「stdio + 中继」。
    #[test]
    fn app_server_relay_with_explicit_stdio_listen_is_merged() {
        use clap::Parser;
        let cli = Cli::parse_from([
            "yi-agent",
            "app-server",
            "--listen",
            "stdio://",
            "--relay",
            "wss://r/connect?session=x",
        ]);
        assert!(matches!(
            app_server_mode(&cli).unwrap(),
            AppServerMode::StdioWithRelay(url) if url == "wss://r/connect?session=x"
        ));
    }

    /// 纯中继的**唯一**形态:`--listen relay://<url>`(旧的 `--relay` 语义),
    /// 仍然走 `run_relay_mode`。
    #[test]
    fn app_server_listen_relay_is_pure_relay() {
        use clap::Parser;
        let cli = Cli::parse_from([
            "yi-agent",
            "app-server",
            "--listen",
            "relay://wss://r/connect?session=x",
        ]);
        match app_server_mode(&cli).unwrap() {
            AppServerMode::PureRelay(url) => {
                assert_eq!(url, "wss://r/connect?session=x");
            }
            other => panic!("--listen relay:// must stay pure relay, got {other:?}"),
        }
    }

    /// 不带 `--relay`:`--listen ws://` 仍是直连 ws。
    #[test]
    fn app_server_ws_listen_without_relay_is_ws() {
        use clap::Parser;
        let cli = Cli::parse_from(["yi-agent", "app-server", "--listen", "ws://127.0.0.1:8790"]);
        match app_server_mode(&cli).unwrap() {
            AppServerMode::Ws(addr) => assert_eq!(addr.port(), 8790),
            other => panic!("ws:// without --relay must be Ws, got {other:?}"),
        }
    }

    /// 不带 `--relay`:`--listen stdio://`(默认)仍是纯 stdio。
    #[test]
    fn app_server_stdio_listen_without_relay_is_stdio() {
        use clap::Parser;
        let cli = Cli::parse_from(["yi-agent", "app-server"]);
        assert!(matches!(
            app_server_mode(&cli).unwrap(),
            AppServerMode::Stdio
        ));
    }

    /// `--relay` 与 `--listen ws://` 同时给出:这一组合在改动前就是「`--relay`
    /// 优先、走纯中继」,故按「不发明未提及的新语义」保留原行为。
    #[test]
    fn app_server_relay_with_ws_listen_keeps_pre_existing_pure_relay() {
        use clap::Parser;
        let cli = Cli::parse_from([
            "yi-agent",
            "app-server",
            "--listen",
            "ws://127.0.0.1:8790",
            "--relay",
            "wss://r/connect?session=x",
        ]);
        assert!(matches!(
            app_server_mode(&cli).unwrap(),
            AppServerMode::PureRelay(url) if url == "wss://r/connect?session=x"
        ));
    }

    /// 从中继端点里拆出 `session` 参数:返回「去掉 session 的 URL」+「session id」,
    /// 供 `run_client` 分别使用(它会自己补 `?session=`;若不摘掉就会重复)。
    #[test]
    fn relay_parts_extracts_the_session_and_strips_it() {
        let (url, session) = relay_parts("wss://relay.example/connect?session=abc&pin=1").unwrap();
        assert_eq!(session, "abc");
        assert_eq!(url.as_str(), "wss://relay.example/connect?pin=1");
    }

    #[test]
    fn relay_parts_requires_a_session() {
        assert!(relay_parts("wss://relay.example/connect").is_err());
    }

    #[test]
    fn format_pair_code_includes_code_and_validity() {
        assert_eq!(format_pair_code("ABCD-EFGH", 300), "ABCD-EFGH (valid 300s)");
    }

    #[test]
    fn pair_code_without_relay_is_unchanged() {
        assert_eq!(
            format_pair_code_with_qr("ABCD-EFGH", 300, None),
            "ABCD-EFGH (valid 300s)\n"
        );
    }

    #[test]
    fn pair_code_with_relay_appends_a_qr_block() {
        let out = format_pair_code_with_qr("ABCD-EFGH", 300, Some("wss://r/ws?session=x"));
        assert!(out.starts_with("ABCD-EFGH (valid 300s)\n"));
        // Unicode 半块字符是 QR 渲染的标志。
        assert!(out.contains('█') || out.contains('▀') || out.contains('▄'));
    }

    #[test]
    fn format_device_list_renders_rows_and_an_empty_notice() {
        use yi_agent_app_server::device_store::Device;
        use yi_agent_app_server::protocol::Scope;

        assert_eq!(format_device_list(&[]), "no paired devices\n");

        let devices = vec![Device {
            id: "dev-1".into(),
            name: "iPhone".into(),
            scope: Scope::Control,
            token_hash: "h".into(),
            created_at: 42,
            last_seen_at: 42,
        }];
        let rendered = format_device_list(&devices);
        assert!(rendered.contains("dev-1"));
        assert!(rendered.contains("iPhone"));
        assert!(rendered.contains("Control"));
    }

    #[test]
    fn format_revoke_result_distinguishes_hit_and_miss() {
        assert_eq!(format_revoke_result("dev-1", true), "revoked dev-1");
        assert_eq!(
            format_revoke_result("dev-9", false),
            "no such device: dev-9"
        );
    }

    /// `pair <sub>` 子命令可被 clap 解析。
    #[test]
    fn pair_subcommand_parses_code_list_and_revoke() {
        use clap::Parser;
        let cli = Cli::try_parse_from(["yi-agent", "pair", "code"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Pair {
                action: PairAction::Code { relay: None }
            })
        ));
        let cli = Cli::try_parse_from(["yi-agent", "pair", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Pair {
                action: PairAction::List
            })
        ));
        let cli = Cli::try_parse_from(["yi-agent", "pair", "revoke", "dev-1"]).unwrap();
        match cli.command {
            Some(Command::Pair {
                action: PairAction::Revoke { device_id },
            }) => assert_eq!(device_id, "dev-1"),
            other => panic!("expected pair revoke, got {other:?}"),
        }
    }

    #[test]
    fn default_system_prompt_requires_a_workdir_for_isolation() {
        let prompt = yi_agent_core::AgentConfig::default_system_prompt();
        assert!(
            prompt.contains("git worktree add"),
            "default prompt must tell a parent to prepare an isolated workdir"
        );
        assert!(
            prompt.contains("workdir"),
            "default prompt must name the spawn_agent workdir argument"
        );
        assert!(
            prompt.contains("git merge --no-ff"),
            "default prompt must still tell parents to integrate the delivered commit"
        );
        assert!(
            prompt.contains("coding_requires_git"),
            "the system prompt must tell the model to ask the user when a coding child is refused"
        );
        assert!(
            prompt.contains("read_only"),
            "the fallback after a refusal is a read-only child, which must be discoverable here"
        );
    }

    // --- drain_stream_human tests ---

    use futures::stream::{self, BoxStream, StreamExt};
    use yi_agent_core::{AgentEvent, DoneReason};

    fn scripted_stream(events: Vec<AgentEvent>) -> BoxStream<'static, AgentEvent> {
        stream::iter(events).boxed()
    }

    // --- build_headless_setup tests ---

    use crate::config::Config;
    use std::path::PathBuf;

    fn test_config() -> Config {
        Config {
            provider: "anthropic".into(),
            api_url: "https://api.anthropic.com".into(),
            api_key: "test-key".into(),
            model: "claude-sonnet-4-5".into(),
            api_style: yi_agent_core::ApiStyle::Auto,
            reasoning_effort: None,
            max_turns: 50,
            max_resident_subagents: yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT,
            max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
            workdir: PathBuf::from("/tmp"),
            system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            max_context_length: None,
            model_max_images: None,
            max_history_images: None,
            max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
            compact_user_budget_tokens: 8192,
            compact_tool_budget_tokens: 4096,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::WorkspaceWrite,
            sandbox_writable_roots: Vec::new(),
            windows_strict_sandbox: false,
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: false,
            model_injected: false,
            notifications: true,
            notification_method: "auto".into(),
            notification_condition: "unfocused".into(),
            terminal_title: true,
            role_prompt: None,
        }
    }

    fn attached_root_for_main_tests() -> crate::tui::subagents::AttachedRoot {
        crate::tui::subagents::AttachedRoot {
            session_id: "session-1".into(),
            task_id: "task-1".into(),
            capability: "capability-1".into(),
            workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: "/tmp/repo".into(),
                path: "/tmp/repo/.worktrees/root".into(),
                branch: "feat/root".into(),
                parent_branch: "main".into(),
                base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
            },
        }
    }

    #[test]
    fn headless_root_tools_include_delegation_only_when_attached() {
        let config = test_config();
        let ordinary = build_headless_setup(&config, false)
            .expect("ordinary setup")
            .tools;
        assert!(ordinary.get("spawn_agent").is_none());

        let root = attached_root_for_main_tests();
        let registry = build_headless_root_tools(
            &config,
            "/tmp/runtime.sock".into(),
            &root,
            crate::tui::subagents::CallerContext::unbound(),
        )
        .expect("attached headless setup");
        let names = registry
            .tools
            .schemas()
            .into_iter()
            .map(|schema| schema.name)
            .collect::<Vec<_>>();
        assert!(names.contains(&"spawn_agent".to_string()));
        assert!(names.contains(&"send_message".to_string()));
        assert!(names.contains(&"wait_agent".to_string()));
        assert!(!names.contains(&"accept_review".to_string()));
    }

    /// A bring-up failure must come back as a reportable session, never as an
    /// `Err` the driver renders as `Error: ...`.
    ///
    /// The reported symptom was an English internal string where a Chinese
    /// notice belonged. `attach_tui_runtime` signals every ordinary bring-up
    /// failure (including a runtime directory the daemon cannot create) by
    /// returning `Unavailable`, so the driver has something to show the user.
    /// Only the `?` sites inside still raise, and those are configuration
    /// failures that happen before the daemon is involved.
    #[test]
    fn a_failed_runtime_bring_up_is_reported_rather_than_raised() {
        // `attach_tui_runtime` only reads the non-subcommand fields, so the
        // default command line is enough to exercise bring-up — plus a full
        // model injection (`--provider` and `--api-key` together), so this test
        // neither depends on the machine exporting `MODEL_API_KEY` nor trips the
        // "half an injection is an error" guard before bring-up is attempted.
        // The bring-up must fail for the uncreatable workdir, not for a missing
        // key, which is what makes the reported-not-raised path reachable.
        let cli = <Cli as clap::Parser>::parse_from([
            "yi-agent",
            "--provider",
            "anthropic",
            "--api-key",
            "test-key",
        ]);
        let mut config = test_config();
        // A path no process can create the runtime directory under, so bring-up
        // fails regardless of the machine's `$TMPDIR` or permissions.
        config.workdir = std::path::PathBuf::from(format!("/{}", "a".repeat(200)));

        // No `Err` / `Ok(None)` arms exist because the signature cannot produce
        // them. That is the whole point of the infallible return type: the old
        // test had to panic on an escaped error, which is a runtime guard where
        // the type should have been the guard.
        match attach_tui_runtime(&cli, &config, None) {
            TuiRuntimeSession::Unavailable { reason } => {
                assert!(
                    !reason.trim().is_empty(),
                    "an unavailable runtime must explain itself"
                );
            }
            TuiRuntimeSession::Attached(_) => {
                panic!("bring-up was expected to fail for an uncreatable workdir")
            }
        }
    }

    /// A runtime that cannot start must say so. Silently continuing left the
    /// user with no visible reason why `spawn_agent` was missing from the tool
    /// list, which is exactly how the long-socket-path failure hid for days.
    #[test]
    fn a_failed_runtime_attach_reports_an_actionable_reason() {
        let reason =
            runtime_unavailable_reason(&yi_agent_store::ipc::IpcError::SocketPathTooLong {
                path: "/very/long/path/runtime.sock".into(),
                limit: yi_agent_store::ipc::MAX_SOCKET_PATH_BYTES,
            });

        assert!(
            reason.contains("socket"),
            "the reason must name the failing mechanism, got: {reason}"
        );
        // The old remedy ("shorten the project path", "set YI_AGENT_RUNTIME_DIR") is
        // gone: the socket now lives under the instance home, so neither knob changes
        // its length. What is left is the fact — bytes over the limit — and a stale
        // suggestion here would be worse than none.
        assert!(
            reason.contains("103") && reason.contains("/very/long/path/runtime.sock"),
            "the reason must state the limit and the path, got: {reason}"
        );
        assert!(
            !reason.contains("YI_AGENT_RUNTIME_DIR") && !reason.contains("restart"),
            "the reason must not suggest a remedy that no longer applies, got: {reason}"
        );
    }

    #[test]
    fn build_tui_root_tools_registers_subagent_tools_for_attached_runtime() {
        let config = test_config();
        let root = attached_root_for_main_tests();
        let mcp = yi_agent_mcp::McpManager::empty();
        let registry = build_tui_root_tools(
            &yi_agent_core::ToolRegistry::new(),
            &config,
            "/tmp/runtime.sock".into(),
            &root,
            crate::tui::subagents::CallerContext::unbound(),
            &mcp,
            None,
            &yi_agent_core::PersistentModeController::new(
                yi_agent_core::PersistentBudgetConfig::default(),
            ),
        );
        let names = registry
            .schemas()
            .into_iter()
            .map(|schema| schema.name)
            .collect::<Vec<_>>();

        assert!(names.contains(&"spawn_agent".to_string()));
        assert!(names.contains(&"send_message".to_string()));
        assert!(names.contains(&"wait_agent".to_string()));
        assert!(names.contains(&"bash".to_string()));
        // 换根之后仍然要能改 MCP 配置:否则用户一旦 attach,就失去了
        // "帮我加一个 MCP" 的入口。
        assert!(
            names.contains(&"mcp_reload".to_string()),
            "mcp_reload must survive a root switch; got {names:?}"
        );
    }

    /// A provider that is never called: the rebuild tests only exercise the
    /// session handle, not a turn.
    struct NeverCalledProvider;

    #[async_trait::async_trait]
    impl Provider for NeverCalledProvider {
        async fn call_stream(
            &self,
            _req: yi_agent_core::ProviderRequest,
        ) -> Result<BoxStream<'static, yi_agent_core::ProviderEvent>, yi_agent_core::ProviderError>
        {
            Ok(futures::stream::iter(Vec::new()).boxed())
        }
    }

    /// The driver's agent is rebuilt on `/clear`, `/compact`, `/model`,
    /// MCP-refresh and runtime attach. Every one of those must keep the SAME
    /// session `Arc`, or the `CallerContext` bound for `spawn_agent{fork}` goes
    /// stale and a later fork reads a discarded transcript.
    #[test]
    fn every_driver_rebuild_keeps_the_callers_session_handle() {
        let caller = crate::tui::subagents::CallerContext::unbound();

        let mut agent = yi_agent_core::Agent::new(
            Arc::new(NeverCalledProvider),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            yi_agent_core::AgentConfig::default(),
        );
        let session = agent.session_handle();
        session
            .lock()
            .unwrap()
            .push(yi_agent_core::Message::user("before the rebuilds"));
        caller.bind(Arc::clone(&session));

        let dir = tempfile::tempdir().expect("tempdir");
        let checker = yi_agent_runtime::bootstrap::load_permission_checker(dir.path(), true)
            .expect("checker");
        let (decision_tx, decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
        drop(decision_tx);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        for _ in 0..2 {
            agent = rebuild_driver_agent(
                Arc::new(NeverCalledProvider),
                Arc::new(yi_agent_core::ToolRegistry::new()),
                yi_agent_core::AgentConfig::default(),
                Arc::clone(&checker),
                Arc::clone(&decision_rx),
                Arc::clone(&session),
            );
            assert!(
                Arc::ptr_eq(&session, &agent.session_handle()),
                "a rebuild replaced the session Arc"
            );
        }
        assert_eq!(
            caller.snapshot().map(|messages| messages.len()),
            Some(1),
            "the caller bound before the rebuilds must still see the live session"
        );
    }

    /// `/compact` replaces the session's contents in place (same `Arc`) and
    /// drops the stale token count -- exactly what the old `Session::new()`
    /// replacement did. A leftover pre-compaction count would re-trigger
    /// auto-compaction on the very next turn.
    #[test]
    fn compact_reuses_the_session_handle_and_drops_the_stale_token_count() {
        struct SummaryProvider;

        #[async_trait::async_trait]
        impl Provider for SummaryProvider {
            async fn call_stream(
                &self,
                _req: yi_agent_core::ProviderRequest,
            ) -> Result<
                BoxStream<'static, yi_agent_core::ProviderEvent>,
                yi_agent_core::ProviderError,
            > {
                Ok(futures::stream::iter(vec![
                    yi_agent_core::ProviderEvent::TextDelta("checkpoint".into()),
                    // A well-formed response ends with a terminal stop; a
                    // stop-less stream is an incomplete-response failure.
                    yi_agent_core::ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ])
                .boxed())
            }
        }

        let mut session = yi_agent_core::Session::new();
        session.push(yi_agent_core::Message::user("fix it"));
        session.push(yi_agent_core::Message::assistant(vec![
            yi_agent_core::ContentBlock::ToolUse {
                id: "old".into(),
                name: "read".into(),
                input: serde_json::json!({}),
            },
        ]));
        session.push(yi_agent_core::Message::tool_results(vec![
            yi_agent_core::ContentBlock::ToolResult {
                tool_use_id: "old".into(),
                content: vec![yi_agent_core::ContentBlock::Text("x".repeat(60_000))],
                is_error: false,
            },
        ]));
        session.push(yi_agent_core::Message::assistant(vec![
            yi_agent_core::ContentBlock::ToolUse {
                id: "new".into(),
                name: "read".into(),
                input: serde_json::json!({}),
            },
        ]));
        session.push(yi_agent_core::Message::tool_results(vec![
            yi_agent_core::ContentBlock::ToolResult {
                tool_use_id: "new".into(),
                content: vec![yi_agent_core::ContentBlock::Text("new result".into())],
                is_error: false,
            },
        ]));

        let handle = Arc::new(std::sync::Mutex::new(session));
        handle.lock().unwrap().set_last_input_tokens(Some(123));
        let caller = crate::tui::subagents::CallerContext::new(Arc::clone(&handle));
        assert_eq!(
            caller.snapshot().map(|messages| messages.len()),
            Some(5),
            "the caller starts bound to the full transcript"
        );

        let provider: Arc<dyn Provider> = Arc::new(SummaryProvider);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let compacted = rt
            .block_on(yi_agent_core::compact_session(
                &provider,
                &yi_agent_core::AgentConfig::default(),
                &handle.lock().unwrap(),
            ))
            .expect("compaction must not fail")
            .expect("the transcript must compact");

        // What the `/compact` arm does: in place, on the same Arc.
        handle
            .lock()
            .unwrap()
            .replace_messages(compacted.messages().to_vec());
        handle.lock().unwrap().set_last_input_tokens(None);

        assert_eq!(
            caller.snapshot().map(|messages| messages.len()),
            Some(compacted.len()),
            "the caller bound before compaction must see the compacted transcript"
        );
        assert_eq!(
            handle.lock().unwrap().last_input_tokens(),
            None,
            "a stale token count would re-trigger auto-compaction"
        );
    }

    #[test]
    fn build_headless_setup_naked_has_no_tools_and_no_system_prompt() {
        let config = test_config();
        let setup = build_headless_setup(&config, true).expect("setup should succeed");
        assert!(
            setup.tools.schemas().is_empty(),
            "naked mode should register zero tools, got: {:?}",
            setup
                .tools
                .schemas()
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
        );
        assert!(
            setup.system_prompt.is_none(),
            "naked mode should pass None as system_prompt, got: {:?}",
            setup.system_prompt
        );
    }

    #[test]
    fn build_headless_setup_default_registers_builtin_tools() {
        let config = test_config();
        let setup = build_headless_setup(&config, false).expect("setup should succeed");
        assert!(
            !setup.tools.schemas().is_empty(),
            "default mode should register builtin tools, got empty set"
        );
        let names: Vec<String> = setup
            .tools
            .schemas()
            .iter()
            .map(|s| s.name.clone())
            .collect();
        // 至少应该有 read/write/bash 这几个核心工具
        assert!(
            names.iter().any(|n| n == "read"),
            "default mode should register 'read' tool, got: {names:?}"
        );
        assert!(
            names.iter().any(|n| n == "write"),
            "default mode should register 'write' tool, got: {names:?}"
        );
        assert!(
            names.iter().any(|n| n == "bash"),
            "default mode should register 'bash' tool, got: {names:?}"
        );
        assert!(
            names.iter().any(|n| n == "process_start"),
            "non-naked headless setup must register process tools, got: {names:?}"
        );
    }

    #[test]
    fn build_headless_setup_default_includes_current_date_in_system_prompt() {
        let config = test_config();
        let setup = build_headless_setup(&config, false).expect("setup should succeed");
        let sp = setup
            .system_prompt
            .as_ref()
            .expect("default mode should produce a system prompt");
        assert!(
            sp.contains("Current date:"),
            "default system_prompt should contain current date marker, got: {sp}"
        );
    }

    // Sync wrapper around `drain_stream_human` so tests can drive the async
    // stream without spinning up a multi-thread runtime.
    /// Drive the production drain path with no agent attached: the signal
    /// branch is inert (no real signal is delivered in a unit test), so these
    /// assertions pin the event rendering that the human/JSON formats guarantee.
    #[test]
    fn drain_stream_json_emits_one_line_per_event_and_reports_cancelled() {
        let stream = scripted_stream(vec![
            AgentEvent::AssistantText("hi".into()),
            AgentEvent::Cancelled,
        ]);
        let mut out = Vec::new();
        let code = drain_stream_json_sync(stream, &mut out);
        let lines: Vec<&str> = std::str::from_utf8(&out).unwrap().lines().collect();
        assert_eq!(lines.len(), 2, "one JSONL line per event, got {lines:?}");
        assert!(lines[0].contains("hi"), "first line: {}", lines[0]);
        assert_eq!(code, 130, "a cancelled --json run still reports 130");
    }

    /// The reclaim line belongs to whoever owns the terminal. `daemon serve`
    /// and a headless run have a real stderr, so the sweep must still announce
    /// itself there.
    #[test]
    fn reclaim_report_names_the_count_on_a_plain_stream() {
        let mut out = Vec::new();
        report_reclaimed_orphans(&mut out, 3);
        assert_eq!(
            String::from_utf8(out).unwrap().trim(),
            "yi-agent runtime: reclaimed 3 orphaned task(s)"
        );
    }

    /// A clean start must stay silent: a `0` line is pure noise.
    #[test]
    fn reclaim_report_stays_silent_when_nothing_was_reclaimed() {
        let mut out = Vec::new();
        report_reclaimed_orphans(&mut out, 0);
        assert!(out.is_empty(), "a zero count must not print: {out:?}");
    }

    fn drain_stream_human_sync<W: std::io::Write, E: std::io::Write>(
        stream: BoxStream<'static, AgentEvent>,
        out: &mut W,
        err: &mut E,
    ) -> i32 {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        let agent = test_agent();
        let mut turn_log = crate::turn_log::TurnLog::new(None);
        rt.block_on(drain_with_signals(
            stream,
            out,
            err,
            false,
            &agent,
            &mut turn_log,
        ))
    }

    fn drain_stream_json_sync<W: std::io::Write>(
        stream: BoxStream<'static, AgentEvent>,
        out: &mut W,
    ) -> i32 {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        let agent = test_agent();
        let mut err = Vec::new();
        let mut turn_log = crate::turn_log::TurnLog::new(None);
        rt.block_on(drain_with_signals(
            stream,
            out,
            &mut err,
            true,
            &agent,
            &mut turn_log,
        ))
    }

    /// A real `Agent` over a provider that is never called. `drain_with_signals`
    /// only ever uses it to cancel, and no prompt is run.
    fn test_agent() -> yi_agent_core::Agent {
        struct NeverCalled;
        #[async_trait::async_trait]
        impl yi_agent_core::Provider for NeverCalled {
            async fn call_stream(
                &self,
                _req: yi_agent_core::ProviderRequest,
            ) -> Result<
                BoxStream<'static, yi_agent_core::ProviderEvent>,
                yi_agent_core::ProviderError,
            > {
                Ok(futures::stream::iter(Vec::new()).boxed())
            }
        }
        yi_agent_core::Agent::new(
            Arc::new(NeverCalled),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            yi_agent_core::AgentConfig::default(),
        )
    }

    #[test]
    fn drain_stream_human_concatenates_text_deltas_without_extra_newlines() {
        // Bug regression: each AssistantText delta should NOT be on its own
        // line. Three chunks "chunk1" "chunk2" "chunk3" must produce
        // "chunk1chunk2chunk3\n" (one trailing newline), not
        // "chunk1\nchunk2\nchunk3\n".
        let stream = scripted_stream(vec![
            AgentEvent::AssistantText("chunk1".into()),
            AgentEvent::AssistantText("chunk2".into()),
            AgentEvent::AssistantText("chunk3".into()),
            AgentEvent::Done {
                reason: DoneReason::MaxTurns,
            },
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = drain_stream_human_sync(stream, &mut out, &mut err);

        assert_eq!(code, 0, "exit code should be 0 for Done::MaxTurns");
        let stdout = String::from_utf8(out).unwrap();
        assert_eq!(
            stdout, "chunk1chunk2chunk3\n",
            "AssistantText deltas should concatenate without per-chunk newlines"
        );
        assert!(
            String::from_utf8(err).unwrap().contains("[done:MaxTurns]"),
            "MaxTurns is an abnormal non-error termination and should be reported on stderr"
        );
    }

    #[test]
    fn drain_stream_human_suppresses_done_endturn_on_stderr() {
        // Bug regression: normal completion (EndTurn) is already signaled by
        // exit code 0. The [done:EndTurn] line is noise on stderr and should
        // be suppressed, matching the TUI which renders EndTurn as a silent
        // separator. Only abnormal terminations (MaxTurns/Cancelled/Error)
        // emit diagnostic lines to stderr.
        let stream = scripted_stream(vec![
            AgentEvent::AssistantText("hello".into()),
            AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = drain_stream_human_sync(stream, &mut out, &mut err);

        assert_eq!(code, 0, "exit code should be 0 for Done::EndTurn");
        let stdout = String::from_utf8(out).unwrap();
        assert_eq!(stdout, "hello\n");
        let stderr = String::from_utf8(err).unwrap();
        assert!(
            !stderr.contains("[done:"),
            "EndTurn must not emit [done:EndTurn] on stderr; got: {stderr:?}"
        );
    }

    /// 回退/降级必须在 headless 也看得见（design §7），但 CoT 不能混进答案流。
    #[test]
    fn drain_stream_human_reports_notices_on_stderr_and_keeps_reasoning_out_of_stdout() {
        let stream = futures::stream::iter(vec![
            AgentEvent::ReasoningDelta {
                text: "let me think".into(),
                kind: yi_agent_core::ReasoningKind::Content,
            },
            AgentEvent::Notice {
                level: yi_agent_core::NoticeLevel::Info,
                text: "该模型不支持所配推理档，已忽略".into(),
            },
            AgentEvent::AssistantText("answer\n".into()),
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        drain_stream_human_sync(stream.boxed(), &mut out, &mut err);

        let stdout = String::from_utf8(out).unwrap();
        let stderr = String::from_utf8(err).unwrap();
        assert!(
            stderr.contains("[notice] 该模型不支持所配推理档，已忽略"),
            "the notice must reach stderr; got {stderr:?}"
        );
        assert!(
            !stdout.contains("let me think"),
            "reasoning must not leak into the answer stream; got {stdout:?}"
        );
        assert_eq!(stdout, "answer\n");
    }

    #[test]
    fn drain_stream_human_reports_provider_retry_on_stderr() {
        let stream = futures::stream::iter(vec![
            AgentEvent::AssistantText("partial".into()),
            AgentEvent::ProviderRetry {
                attempt: 1,
                max: 3,
                idle_secs: 60,
                cause: yi_agent_core::RetryCause::IdleStall,
            },
            AgentEvent::Done {
                reason: yi_agent_core::DoneReason::EndTurn,
            },
        ])
        .boxed();
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();

        let code = drain_stream_human_sync(stream, &mut out, &mut err);

        assert_eq!(code, 0);
        let err_text = String::from_utf8(err).unwrap();
        assert!(
            err_text.contains("[provider-retry:1/3]"),
            "the retry must be announced on stderr, got: {err_text}"
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "partial\n",
            "stdout must carry only assistant text"
        );
        // A stall line keeps its historical shape (no suffix) for scrapers.
        assert!(
            !err_text.contains("timeout]"),
            "an idle stall must not be labelled a timeout, got: {err_text}"
        );
    }

    #[test]
    fn drain_stream_human_marks_a_timeout_retry_on_stderr() {
        let stream = futures::stream::iter(vec![
            AgentEvent::AssistantText("partial".into()),
            AgentEvent::ProviderRetry {
                attempt: 1,
                max: 3,
                idle_secs: 0,
                cause: yi_agent_core::RetryCause::RequestTimeout,
            },
            AgentEvent::Done {
                reason: yi_agent_core::DoneReason::EndTurn,
            },
        ])
        .boxed();
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();

        let code = drain_stream_human_sync(stream, &mut out, &mut err);

        assert_eq!(code, 0);
        let err_text = String::from_utf8(err).unwrap();
        // The suffix distinguishes a deadline from a stall without changing the
        // stall line's existing format.
        assert!(
            err_text.contains("[provider-retry:1/3 timeout]"),
            "a timeout retry must be labelled on stderr, got: {err_text}"
        );
    }

    #[test]
    fn drain_stream_human_preserves_embedded_newlines_in_text() {
        // The LLM's own newlines inside AssistantText must be preserved.
        let stream = scripted_stream(vec![
            AgentEvent::AssistantText("line one\n".into()),
            AgentEvent::AssistantText("line two\n".into()),
            AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let _ = drain_stream_human_sync(stream, &mut out, &mut err);

        let stdout = String::from_utf8(out).unwrap();
        assert_eq!(
            stdout, "line one\nline two\n",
            "embedded newlines preserved, no extra trailing newline added"
        );
    }

    #[test]
    fn drain_stream_human_adds_trailing_newline_only_when_missing() {
        // If the final AssistantText does NOT end with '\n', drain_stream
        // should add exactly one so the shell prompt starts on a fresh line.
        let stream = scripted_stream(vec![
            AgentEvent::AssistantText("hello".into()),
            AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let _ = drain_stream_human_sync(stream, &mut out, &mut err);

        let stdout = String::from_utf8(out).unwrap();
        assert_eq!(stdout, "hello\n", "exactly one trailing newline added");
    }

    #[test]
    fn drain_stream_human_no_trailing_newline_when_text_already_ends_with_newline() {
        let stream = scripted_stream(vec![
            AgentEvent::AssistantText("hello\n".into()),
            AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let _ = drain_stream_human_sync(stream, &mut out, &mut err);

        let stdout = String::from_utf8(out).unwrap();
        assert_eq!(
            stdout, "hello\n",
            "no duplicate trailing newline when text already ends with \\n"
        );
    }

    #[test]
    fn drain_stream_human_routes_tool_events_to_err_not_out() {
        // ToolCall and ToolResult must go to stderr, not stdout, so they
        // don't pollute the assistant text stream.
        let stream = scripted_stream(vec![
            AgentEvent::AssistantText("let me run ".into()),
            AgentEvent::AssistantText("a command\n".into()),
            AgentEvent::ToolCall {
                id: "tool_1".into(),
                name: "bash".into(),
                input: serde_json::json!({"cmd": "echo hi"}),
            },
            AgentEvent::ToolResult {
                id: "tool_1".into(),
                result: yi_agent_core::ToolResult::text("hi\n"),
            },
            AgentEvent::AssistantText("done\n".into()),
            AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let _ = drain_stream_human_sync(stream, &mut out, &mut err);

        let stdout = String::from_utf8(out).unwrap();
        let stderr = String::from_utf8(err).unwrap();
        assert_eq!(
            stdout, "let me run a command\ndone\n",
            "stdout should contain only assistant text, concatenated"
        );
        assert!(
            stderr.contains("[tool:bash]"),
            "stderr should contain tool call: {stderr}"
        );
        assert!(
            stderr.contains("[result:tool_1]"),
            "stderr should contain tool result: {stderr}"
        );
    }

    #[test]
    fn drain_stream_human_cancelled_returns_exit_130() {
        let stream = scripted_stream(vec![AgentEvent::Cancelled]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = drain_stream_human_sync(stream, &mut out, &mut err);

        assert_eq!(code, 130, "Cancelled should produce exit code 130");
    }

    #[test]
    fn drain_stream_human_error_returns_exit_1() {
        let stream = scripted_stream(vec![AgentEvent::Error(
            yi_agent_core::AgentError::Provider(yi_agent_core::ProviderError::Network(
                "boom".into(),
            )),
        )]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = drain_stream_human_sync(stream, &mut out, &mut err);

        assert_eq!(code, 1, "Error should produce exit code 1");
        let stderr = String::from_utf8(err).unwrap();
        assert!(
            stderr.contains("[error:"),
            "stderr should contain error: {stderr}"
        );
    }

    #[test]
    fn attach_application_root_request_uses_the_configured_workdir() {
        let yi_agent_store::ipc::IpcRequest::AttachApplicationRoot {
            idempotency_key,
            workspace,
            extra_roots,
            client_run_id,
        } = attach_application_root_request(
            None,
            "test-key".into(),
            std::path::PathBuf::from("/projects/b"),
        )
        else {
            panic!("expected an application-root attach request");
        };
        assert_eq!(idempotency_key, "test-key");
        assert_eq!(workspace, std::path::PathBuf::from("/projects/b"));
        assert!(extra_roots.is_empty());
        // Headless has no App run to speak for, and a client id it invented would
        // be an owner claim it cannot back.
        assert_eq!(client_run_id, None);
    }

    #[test]
    fn task_event_line_uses_the_stable_event_wire_fields() {
        let event = yi_agent_store::ipc::IpcEvent {
            event_id: 42,
            task_id: "task-1".into(),
            kind: "task_progress".into(),
            payload_json: r#"{"done":true}"#.into(),
        };

        assert_eq!(task_event_line(&event), "42 task_progress {\"done\":true}");
    }

    #[test]
    fn attach_rejection_reason_surfaces_the_daemon_message_not_a_debug_dump() {
        let error = yi_agent_store::ipc::IpcError::Remote {
            code: yi_agent_store::ipc::IpcErrorCode::InvalidState,
            message: Some("worker startup failed: Git workspace error: parent worktree is dirty: /tmp/p — a coding root needs a clean checkout; commit or stash the changes first".into()),
        };

        let reason = runtime_attached_root_rejection(&error);

        assert!(
            reason.contains("parent worktree is dirty"),
            "the user must see the real cause, got: {reason}"
        );
        assert!(
            reason.contains("commit or stash"),
            "the reason must offer an actionable remedy, got: {reason}"
        );
        assert!(
            !reason.contains("Some("),
            "the reason must not leak a Debug dump, got: {reason}"
        );
    }

    #[test]
    fn attach_rejection_reason_degrades_gracefully_without_a_message() {
        let error = yi_agent_store::ipc::IpcError::Remote {
            code: yi_agent_store::ipc::IpcErrorCode::Internal,
            message: None,
        };

        let reason = runtime_attached_root_rejection(&error);

        assert!(reason.contains("internal"), "got: {reason}");
        assert!(reason.contains("delegation is disabled"), "got: {reason}");
    }

    #[test]
    fn ignoring_project_local_runtime_state_keeps_a_clean_checkout_usable() {
        use std::process::Command;

        let directory = tempfile::TempDir::new().unwrap();
        let run = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(directory.path())
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?} failed"
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "tests@example.com"]);
        run(&["config", "user.name", "Tests"]);
        std::fs::write(directory.path().join("README.md"), "base\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-m", "base"]);
        let porcelain = || {
            let output = Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(directory.path())
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(porcelain(), "");

        // The daemon hook runs before the state dir exists.
        ignore_project_local_runtime_state(directory.path());

        assert_eq!(
            porcelain(),
            "",
            "the hook alone must not dirty the checkout"
        );

        // Once the daemon creates its store, the checkout must stay clean.
        std::fs::create_dir_all(directory.path().join(".yi-agent/runtime")).unwrap();
        std::fs::write(
            directory.path().join(".yi-agent/runtime/runtime.sqlite"),
            "state",
        )
        .unwrap();
        std::fs::create_dir_all(directory.path().join(".yi-agent/threads")).unwrap();
        std::fs::write(
            directory.path().join(".yi-agent/threads/thread-1.jsonl"),
            "log",
        )
        .unwrap();

        assert_eq!(
            porcelain(),
            "",
            "the daemon's own state must never dirty the checkout"
        );
    }

    #[test]
    fn ignoring_project_local_runtime_state_is_a_no_op_outside_git() {
        let directory = tempfile::TempDir::new().unwrap();

        // Must not panic or create stray files in a non-git workdir.
        ignore_project_local_runtime_state(directory.path());

        assert!(!directory.path().join(".git").exists());
    }

    /// The user pressed `y` and the runtime did not come up. That outcome must
    /// reach the session as a notice, never as `Error`: an error reads as a
    /// failed turn, and the code this replaced sent `ProviderTurnAdmission`,
    /// which rendered the raw `IpcError` text as `Error: provider turn
    /// admission failed: ...` and never mentioned the restart that fixes it.
    ///
    /// This pins the classification. Reverting the emit site to the error path
    /// used to leave every test green, so the regression could only be caught
    /// by hand-driving a TUI.
    #[test]
    fn a_runtime_bring_up_failure_becomes_a_notice_not_an_error() {
        let event = runtime_unavailable_event("runtime attach", "file is not a database");
        match event {
            yi_agent_core::AgentEvent::SubagentRuntimeUnavailable { stage, cause } => {
                assert_eq!(stage, "runtime attach");
                assert_eq!(cause, "file is not a database");
            }
            other => panic!("bring-up failure must be a notice, not a turn error: {other:?}"),
        }
    }

    /// The activation step reports the same remedy, so it takes the same
    /// notice path with its own stage label.
    #[test]
    fn a_runtime_activation_failure_takes_the_same_notice_path() {
        let event = runtime_unavailable_event("runtime activation", "daemon rejected: internal");
        match event {
            yi_agent_core::AgentEvent::SubagentRuntimeUnavailable { stage, .. } => {
                assert_eq!(stage, "runtime activation");
            }
            other => panic!("activation failure must be a notice: {other:?}"),
        }
    }

    // --- a wedged daemon must not survive a restart ---

    #[cfg(unix)]
    use std::io::{BufRead, BufReader, Write};
    #[cfg(unix)]
    use std::os::unix::net::{UnixListener, UnixStream};

    /// A stand-in for the daemon that wedged in the field: a live listener that
    /// answers ordinary requests with a bare `internal`, but whose `Stop` path
    /// still works (the real one's did -- `graceful_stop` uses in-memory state,
    /// while every other request opens a fresh repository connection first).
    ///
    /// It never touches a database, so the only thing under test is the client's
    /// decision to retire a wedged daemon and start a fresh one.
    #[cfg(unix)]
    struct InternalErrorDaemon {
        socket: PathBuf,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        non_status_requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        listener: Option<std::thread::JoinHandle<()>>,
    }

    #[cfg(unix)]
    impl InternalErrorDaemon {
        fn start(socket: &std::path::Path) -> Self {
            // The real daemon creates `<instance_home>/sockets/<hash>/` right before
            // binding; this stand-in has to do the same or `bind` fails with ENOENT.
            if let Some(parent) = socket.parent() {
                std::fs::create_dir_all(parent).expect("socket directory");
            }
            let listener = UnixListener::bind(socket).expect("probe socket binds");
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let thread_stop = std::sync::Arc::clone(&stop);
            let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let thread_requests = std::sync::Arc::clone(&requests);
            let non_status_requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let thread_non_status = std::sync::Arc::clone(&non_status_requests);
            let handle = std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if thread_stop.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else { break };
                    let _ = answer_like_a_wedged_daemon(
                        stream,
                        &thread_stop,
                        &thread_requests,
                        &thread_non_status,
                    );
                }
            });
            Self {
                socket: socket.to_path_buf(),
                stop,
                requests,
                non_status_requests,
                listener: Some(handle),
            }
        }

        fn socket_path(&self) -> &std::path::Path {
            &self.socket
        }

        /// How many requests reached the probe, and how many asked for anything
        /// other than a read-only `Status`. The wedge fix must never write.
        fn request_counts(&self) -> (usize, usize) {
            (
                self.requests.load(std::sync::atomic::Ordering::Acquire),
                self.non_status_requests
                    .load(std::sync::atomic::Ordering::Acquire),
            )
        }
    }

    #[cfg(unix)]
    impl Drop for InternalErrorDaemon {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            // Wake the accept loop so shutdown does not wait for its sleep.
            let _ = UnixStream::connect(&self.socket);
            if let Some(handle) = self.listener.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    /// A bare `internal` for everything except `Stop`, which stops the probe --
    /// exactly how the field daemon behaved.
    #[cfg(unix)]
    fn answer_like_a_wedged_daemon(
        mut stream: UnixStream,
        stop: &std::sync::atomic::AtomicBool,
        requests: &std::sync::atomic::AtomicUsize,
        non_status_requests: &std::sync::atomic::AtomicUsize,
    ) -> std::io::Result<()> {
        stream.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let request: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
        let request_id = request
            .get("request_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        let kind = request
            .get("command")
            .and_then(|command| command.get("type"))
            .and_then(|kind| kind.as_str())
            .unwrap_or_default();
        requests.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if kind != "Status" {
            non_status_requests.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        let result = if kind == "Stop" {
            stop.store(true, std::sync::atomic::Ordering::Release);
            serde_json::json!({"type": "Stopping"})
        } else {
            serde_json::json!({"type": "Error", "code": "internal"})
        };
        let body = serde_json::json!({
            // Speak the version the real client accepts: a stale literal would
            // make the response a protocol mismatch instead of an `internal`
            // answer, and these tests are about the latter.
            "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
            "request_id": request_id,
            "result": result,
        });
        writeln!(stream, "{body}")?;
        stream.flush()
    }

    /// A daemon that answers `internal` is *unhealthy*, but it still looks
    /// "already running". Adopting it is exactly the field bug: the user
    /// restarts yi-agent, and the restart reconnects to the same wedged daemon
    /// and reports the same failure forever.
    #[test]
    #[cfg(unix)]
    fn an_existing_daemon_that_answers_internal_is_retired_not_adopted() {
        let dir = tempfile::TempDir::new().unwrap();
        let runtime_dir = dir.path().join(".yi-agent/runtime");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        let probe = InternalErrorDaemon::start(&runtime_dir.join("runtime.sock"));

        assert!(
            replace_wedged_daemon(probe.socket_path()),
            "an `internal` Status answer must retire the daemon, not adopt it"
        );
        let (requests, non_status) = probe.request_counts();
        assert!(
            requests >= 2,
            "retirement must probe and then stop, saw {requests} request(s)"
        );
        assert_eq!(
            non_status, 1,
            "the only non-Status request may be the `Stop`; a health probe must not write"
        );
    }

    /// The healthy case must stay cheap: one probe round trip and no stop.
    #[test]
    #[cfg(unix)]
    fn a_daemon_that_answers_status_is_not_retired() {
        let dir = tempfile::TempDir::new().unwrap();
        let runtime_dir = dir.path().join(".yi-agent/runtime");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        let database = runtime_dir.join("runtime.sqlite");
        let daemon =
            yi_agent_store::ipc::Daemon::start(&runtime_dir, &database).expect("daemon starts");
        let socket = daemon.socket_path().to_path_buf();

        assert!(
            !replace_wedged_daemon(&socket),
            "a healthy daemon must never be retired"
        );
        assert!(
            yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Status)
                .is_ok(),
            "a healthy daemon must remain reachable"
        );
    }

    /// The recovery the notice promises -- "restart yi-agent" -- only works if a
    /// wedged daemon is actually stopped and replaced. This drives the real
    /// retirement path, then proves the next launch serves the request that used
    /// to fail.
    #[test]
    #[cfg(unix)]
    fn retiring_a_wedged_daemon_lets_the_next_launch_start_a_working_runtime() {
        // `/private/tmp` and an explicit instance home: the socket now lives at
        // `<instance_home>/sockets/<16 hex>/runtime.sock`, which neither fits under
        // the default (68-byte) temp dir nor should be resolved from the developer's
        // real `YI_AGENT_HOME`.
        let dir = tempfile::Builder::new()
            .prefix("wedged")
            .tempdir_in("/private/tmp")
            .unwrap();
        let instance_home = dir.path().join("instance/.yi-agent");
        let runtime_dir = dir.path().join(".yi-agent/runtime");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::create_dir_all(&instance_home).unwrap();
        let database = runtime_dir.join("runtime.sqlite");
        // `Daemon::start` resolves the socket from the environment, so the variable is
        // pinned here too: the probe and the replacement daemon must agree on one path,
        // and the process's real instance home has no business hosting a test socket.
        // `YI_AGENT_INSTANCE_HOME` wins over `YI_AGENT_HOME`/`HOME` and is taken
        // verbatim, so the path below is exactly what the daemon will bind.
        //
        // SAFETY: set_var is unsafe because concurrent reads of the environment are
        // UB. Nothing else in this binary's tests reads these variables, and this is
        // the only writer.
        let previous_instance_home = std::env::var_os("YI_AGENT_INSTANCE_HOME");
        unsafe {
            std::env::set_var("YI_AGENT_INSTANCE_HOME", &instance_home);
        }
        // Restored on the way out: other tests in this binary build scopes of their
        // own, and a leaked instance home would silently redirect them.
        struct RestoreInstanceHome(Option<std::ffi::OsString>);
        impl Drop for RestoreInstanceHome {
            fn drop(&mut self) {
                // SAFETY: same single-writer argument as the `set_var` above.
                unsafe {
                    match self.0.take() {
                        Some(value) => std::env::set_var("YI_AGENT_INSTANCE_HOME", value),
                        None => std::env::remove_var("YI_AGENT_INSTANCE_HOME"),
                    }
                }
            }
        }
        let _restore_instance_home = RestoreInstanceHome(previous_instance_home);
        let socket = yi_agent_store::scope::daemon_socket(&runtime_dir, &instance_home);

        let probe = InternalErrorDaemon::start(&socket);
        assert!(
            replace_wedged_daemon(&socket),
            "the run must retire the wedged daemon"
        );
        // The retirement itself sends `Stop`; the probe only exits its accept
        // loop once it sees it, so a bug that skips the stop shows up here.
        assert!(
            probe.stop.load(std::sync::atomic::Ordering::Acquire),
            "the wedged daemon must actually receive `Stop`"
        );
        drop(probe);

        let daemon =
            yi_agent_store::ipc::Daemon::start(&runtime_dir, &database).expect("fresh daemon");
        assert_eq!(
            daemon.socket_path(),
            socket.as_path(),
            "the replacement daemon must bind where the probe and the client look"
        );
        let response =
            yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Status)
                .expect("the replacement daemon answers");
        assert!(
            matches!(response, yi_agent_store::ipc::IpcResponse::Status { .. }),
            "a restarted runtime must delegate again, got {response:?}"
        );
        drop(daemon);
    }

    /// `yi-agent resident watch` was the launchd-driven watch loop. The feature
    /// (and its LaunchAgent installer) is gone, so the subcommand must no longer
    /// parse — a machine still running an old plist must fail fast rather than
    /// silently drive a loop the product no longer owns.
    #[test]
    fn resident_watch_is_gone() {
        assert!(
            Cli::try_parse_from(["yi-agent", "resident", "watch"]).is_err(),
            "the resident watch subcommand must no longer exist"
        );
    }

    /// 旧别名 `boards` 已随看板面删除，通用子命令 `resident watch` 也随后台值守
    /// 功能整体移除。两者都不得回来。
    #[test]
    fn the_legacy_boards_alias_is_gone() {
        assert!(
            Cli::try_parse_from(["yi-agent", "boards", "watch"]).is_err(),
            "the board-named alias must not come back"
        );
    }

    #[test]
    fn resident_watch_once_ensures_every_registered_project() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        yi_agent_store::resident::require(dir.path(), &a, "example-plugin").unwrap();
        yi_agent_store::resident::require(dir.path(), &b, "example-plugin").unwrap();

        let mut seen: Vec<PathBuf> = Vec::new();
        let count = yi_agent_supervisors::watch::once(dir.path(), &mut |projects: &[PathBuf]| {
            seen.extend_from_slice(projects)
        });
        assert_eq!(count, 2);
        assert_eq!(seen, vec![a, b]);
    }
    /// S8: a failed session activation is a diagnostic, never a reason to drop the
    /// user's prompt or abort a one-shot run.
    #[test]
    fn session_spawn_always_available_hosts_keep_the_prompt_on_activation_failure() {
        let source = include_str!("main.rs");

        // 正向断言：旧文案「continuing without delegation」正是丢 prompt 的那条路径。
        // 断言它已经消失、新文案存在，比「截一段文本里没有 continue」可靠得多
        // （截取式断言很容易变成恒真）。
        // 片段拼接：字面量写全会让这条断言匹配到它自己的源码。
        let dropped = [
            "could not activate TUI runtime root; continuing ",
            "without delegation",
        ]
        .concat();
        assert!(
            !source.contains(&dropped),
            "the old branch dropped the prompt; it must be gone"
        );
        assert!(
            source.contains("could not activate TUI runtime root; continuing with this prompt"),
            "the TUI must warn and then carry on with the prompt it already has"
        );

        // headless：不能再 `?` 掉整轮。
        let headless = source
            .split("fn run_headless(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("run_headless exists");
        assert!(
            !headless.contains("activate_headless_runtime_root(&runtime, &prompt_text)?;"),
            "a failed headless activation must not abort the run"
        );
        assert!(
            headless.contains(
                "if let Err(error) = activate_headless_runtime_root(&runtime, &prompt_text)"
            ),
            "the headless activation failure must be handled, not propagated"
        );
    }

    /// S9: the "tools are always installed" rule is about sessions that *have* a
    /// delegation driver. The headless host still gates the whole runtime on
    /// `--subagents`; the TUI has no preference to gate on any more, because the
    /// local subagent runtime is attached unconditionally on launch.
    #[test]
    fn session_spawn_always_available_disabled_delegation_installs_no_tools() {
        let source = include_str!("main.rs");
        assert!(
            source.contains("if subagents {"),
            "headless must still gate the whole runtime on `--subagents`"
        );
        // The needle is assembled at run time so this assertion's own text
        // cannot satisfy (or defeat) it.
        let preference_needle = concat!("RuntimePreference", "::Never");
        assert!(
            !source.contains(preference_needle),
            "TUI subagent runtime is always on and must not gate on a runtime preference"
        );
    }

    /// S10: a turn has nothing to install or strip.
    ///
    /// The old rule was "both hosts install through one shared per-turn function".
    /// With one registration at assembly there is no per-turn function at all, so
    /// the assertion flips to the absence of that machinery -- the failure mode to
    /// catch is a partial revert that re-adds it to only one host.
    #[test]
    fn session_spawn_no_host_swaps_the_tool_set_per_turn() {
        let cli = include_str!("main.rs");
        for gone in [
            concat!("yi_agent_subagent::delegation", "::install_turn_tools"),
            concat!("yi_agent_subagent::delegation", "::strip_turn_tools"),
            concat!("agent.set_tools", "_for_next_run"),
            concat!("yi_agent_subagent::delegation", "::PreparedTurn"),
        ] {
            assert!(
                !cli.contains(gone),
                "per-turn delegation machinery must be gone, still found: {gone}"
            );
        }
    }

    #[test]
    fn shutdown_app_server_runtime_returns_within_timeout_with_stuck_blocking_task() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        rt.spawn_blocking(move || {
            let _ = started_tx.send(());
            std::thread::sleep(std::time::Duration::from_secs(30));
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("blocking task should start");

        let started = std::time::Instant::now();
        shutdown_app_server_runtime(rt, std::time::Duration::from_millis(100));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "runtime shutdown must not block indefinitely on stuck stdin/blocking threads"
        );
    }
}
