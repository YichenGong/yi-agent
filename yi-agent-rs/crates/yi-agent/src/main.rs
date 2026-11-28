//! yi-agent CLI 入口。

mod build_info;
mod config;
mod control_commands;
mod flags_cmd;
mod frontend_lease;
mod llm_prefix;
mod managed_runtime;
mod managed_startup;
mod onboarding_prompt;
mod resume;
mod schedule_intent;
mod session_store;
mod side_driver;
mod tracing_init;
mod tui;
mod turn_log;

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
    AgentAction, Cli, Command, DaemonAction, FlagsAction, InternalRuntimeAction, PairAction,
    ResidentAction, ScheduleAction,
};

fn format_ipc_error(code: yi_agent_store::ipc::IpcErrorCode, message: Option<String>) -> String {
    match message {
        Some(message) => format!("{code}: {message}"),
        None => code.to_string(),
    }
}

/// Tell the subagent layer what artifact this process is and where its instance
/// state lives.
///
/// The expected identity names *this* executable: for the TUI the daemon it owns
/// is itself, and for the desktop the sidecar is a copied build of the same crate,
/// so the same id describes both. The path is resolved at runtime because the
/// artifact may sit in an app bundle, a cached copy, or `target/debug`.
///
/// Best effort, like everything else about *optional* delegation: without a home
/// directory there is no instance to scope to, and refusing to start the CLI over
/// that would be worse than an embedded runtime.
fn install_managed_context(managed_frontend: bool) {
    let Some(instance_home) = yi_agent_store::paths::instance_home() else {
        return;
    };
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            tracing::debug!(%error, "cannot resolve the executable path for managed bring-up");
            return;
        }
    };
    yi_agent_subagent::attach::install_managed_context(yi_agent_subagent::attach::ManagedContext {
        expected: build_info::artifact_identity(executable),
        instance_home,
        // The declaration is the entry point's own: `main` derives it from the
        // command it is about to run, before anything can consult the policy.
        managed_frontend,
    });
}

/// Whether the command the user invoked is a *supported managed frontend*.
///
/// The design's rule is explicit: the desktop sidecar, the TUI and a headless `run`
/// select the managed policy; a manual `daemon`, the one-shot helpers and the
/// internal runtime subcommands keep owning (or joining) their runtime the way they
/// always did. That list lives here, in the binary, because it is a statement about
/// which entry points ship as managed -- not about what any process holding a lease
/// must do, which is the inference that was reverted for good reason.
///
/// `app-server` is included deliberately: the shell starts it with
/// `--listen stdio://` and speaks the private channel, and that channel *is* the
/// managed preparation path. A manually started `app-server --listen ws://` also
/// lands here, and that is correct: it still refuses to start anything until a
/// bootstrap-authenticated `_shell/prepare` asks it to, which is stricter than the
/// embedded path, not looser.
fn is_managed_frontend_entry(command: Option<&Command>) -> bool {
    match command {
        // The TUI: no subcommand at all.
        None => true,
        Some(Command::Run { .. }) => true,
        Some(Command::AppServer { listen, .. }) => {
            // Only the local stdio transport is a frontend of a local runtime. A
            // relay-only server forwards to a phone and owns no runtime of its own,
            // and a ws server is reached from the network -- neither should acquire
            // guardian-owned local work on the strength of a command name.
            parse_listen(listen)
                .map(|listen| matches!(listen, Listen::Stdio))
                .unwrap_or(false)
        }
        Some(
            Command::Daemon { .. }
            | Command::Web { .. }
            | Command::Resume { .. }
            | Command::Agents { .. }
            | Command::Agent { .. }
            | Command::Schedule { .. }
            | Command::Resident { .. }
            | Command::Pair { .. }
            | Command::Completions { .. }
            | Command::Flags { .. }
            | Command::InternalRuntime { .. },
        ) => false,
        // Any subcommand added later is not a managed frontend until somebody says
        // it is. Over-including is the failure that hands a manual command a
        // guardian-owned runtime.
        Some(_) => false,
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // 开关的构建类型硬闸读的是本 crate `build.rs` 注入的值；别的 crate 读不到
    // `rustc-env`，所以必须在这里显式注入一次。
    yi_agent_flags::set_build_info(build_info::BUILD_KIND, build_info::VERSION);

    // Only the binary knows its own artifact identity (`YI_AGENT_DAEMON_BUILD_ID`)
    // and where this instance keeps its state. Install both once, before any
    // command runs, so the app-server's project attach can consult the bring-up
    // policy without every transport signature growing two parameters.
    //
    // Whether this command is a *supported managed frontend* is a property of the
    // entry point, so it is decided here from the parsed command rather than inferred
    // from a process global later.
    install_managed_context(is_managed_frontend_entry(cli.command.as_ref()));

    // Completion scripts are pure stdout. Skip tracing for them so no log or
    // warning line can ever pollute the script a user redirects into their
    // shell config.
    let _trace_guard = if matches!(cli.command, Some(Command::Completions { .. })) {
        None
    } else {
        Some(tracing_init::init(cli.debug))
    };

    match cli.command {
        Some(Command::Web { ref host, ref port }) => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async {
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
                yi_agent_web::serve(host, *port, yi_agent_runtime::settings::settings_path()).await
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
        Some(Command::Pair { ref action }) => run_pair(action),
        Some(Command::Flags { ref action }) => run_flags(action),
        Some(Command::InternalRuntime { ref action }) => match action {
            InternalRuntimeAction::Identity { json } => run_internal_identity(*json),
            InternalRuntimeAction::Executor { owner, models } => {
                run_internal_executor(owner.clone(), models.clone())
            }
            InternalRuntimeAction::Guardian => run_internal_guardian(),
            InternalRuntimeAction::Daemon => run_internal_daemon(),
        },
        Some(Command::Resident { ref action }) => match action {
            // 死循环（或 HOME 缺失时 exit），正常控制流不会回到这里。
            ResidentAction::Watch { interval_secs } => {
                run_resident_watch(*interval_secs);
                Ok(())
            }
        },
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

/// Report this executable's static artifact identity.
///
/// Reads no configuration, opens no database, and starts nothing: it is what the
/// packaging pipeline and the bundle-manifest generator ask on a machine where no
/// runtime exists. `--json` is the machine form; the human form is for debugging
/// a version mismatch by hand.
/// Runs one client's worker executor.
///
/// Resolves the local runtime configuration the same way every other entry point
/// does, then hands the inherited descriptor to the executor. No public RPC is
/// involved, so a local process cannot ask this binary to execute anything.
fn run_internal_executor(owner: String, models: Option<std::path::PathBuf>) -> Result<()> {
    // Authorization first, and *before* any configuration read. Taking the
    // descriptor later would mean a hand-started process had already resolved
    // this machine's provider and credentials before being refused -- and the
    // refusal is the actual security boundary, not a courtesy check.
    let control = managed_runtime::take_executor_control()?;
    let overrides = yi_agent_runtime::config::ConfigOverrides::default();
    // This process resolves its own settings source: the daemon that spawned us
    // may have different overrides or environment, and a shared file path does
    // not make those shared. Only this process's fixed sources apply here.
    let (config, binding) = yi_agent_runtime::config::RuntimeConfig::load_lenient_with_binding(
        &overrides,
        &yi_agent_runtime::settings::settings_path(),
    )?;
    managed_runtime::run_executor_with_control(control, owner, models, config, Some(binding))
}

/// Serves one runtime as its guardian, resolving the scope from the environment.
///
/// The canonicalisation runs here rather than in the launcher so both sides agree
/// on the scope key even when the caller passed a symlinked path: a guardian and a
/// client that disagree about the key would watch different directories.
fn run_internal_guardian() -> Result<()> {
    // Authorization first: the descriptor is what proves this role was assigned by
    // a launcher, so its absence must be the reported reason.
    // Watched, not merely held. Holding the descriptor only proves the launcher was
    // alive at `exec`; reading it is what makes "the launcher is gone" observable,
    // and a guardian that never reads it serves forever after its launcher exits.
    let bootstrap = managed_runtime::take_guardian_bootstrap()?;
    let launcher = yi_agent_supervisors::lifecycle::guardian::LauncherLifeline::watch(bootstrap);
    let key = yi_agent_supervisors::lifecycle::roles::scope_key()?;
    let runtime_dir = std::path::PathBuf::from(&key);
    let instance_home = std::env::var_os("YI_AGENT_INSTANCE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            yi_agent_store::paths::instance_home().unwrap_or_else(|| runtime_dir.clone())
        });
    // The project is taken from the launcher's explicit declaration, never from
    // this process's working directory: the launcher starts the guardian inside the
    // runtime directory, so `current_dir()` describes the runtime and only
    // coincidentally describes the project.
    let project = std::path::PathBuf::from(yi_agent_supervisors::lifecycle::roles::project_key()?);
    let scope = yi_agent_supervisors::lifecycle::bringup::scope_for_existing(
        &runtime_dir,
        &project,
        &instance_home,
    )?;
    // The resolved scope must agree with the key the launcher named. A disagreement
    // means the two sides canonicalised different paths, and serving would attach
    // this guardian's control socket to a scope nobody is looking for.
    if !yi_agent_supervisors::lifecycle::bringup::scope_keys_agree(&key, &scope.key) {
        anyhow::bail!(
            "the launcher named scope {key}, but {} resolves to {}",
            project.display(),
            scope.key
        );
    }
    managed_runtime::run_guardian(scope, launcher)
}

/// Serves one runtime's business daemon as the managed role.
///
/// The daemon is its own process, so it cannot inherit the launcher's live
/// settings binding through memory: it resolves the same `settings.json` itself
/// and hands that one source to every worker factory it builds. A worker the
/// daemon starts therefore follows a save exactly like a session in the
/// launcher does, without either process having to know the other's state.
fn run_internal_daemon() -> Result<()> {
    let overrides = yi_agent_runtime::config::ConfigOverrides::default();
    let (config, binding) = yi_agent_runtime::config::RuntimeConfig::load_lenient_with_binding(
        &overrides,
        &yi_agent_runtime::settings::settings_path(),
    )?;
    managed_runtime::run_managed_daemon(config, Some(binding))
}

fn run_internal_identity(json: bool) -> Result<()> {
    let executable = std::env::current_exe()?;
    let identity = build_info::artifact_identity(&executable);
    if json {
        println!("{}", serde_json::to_string_pretty(&identity)?);
    } else {
        println!("build id          {}", identity.build_id);
        println!("display version   {}", identity.display_version);
        println!("executable        {}", identity.executable.display());
        println!(
            "schema range      {}..{}",
            identity.schema_min, identity.schema_max
        );
        println!(
            "business protocol {}..{}",
            identity.business_protocol_min, identity.business_protocol_max
        );
        println!("handover version  {}", identity.handover_version);
        println!("capabilities      {}", identity.capabilities.join(", "));
    }
    Ok(())
}

/// 常驻值守循环。由 launchd 托管，KeepAlive 负责它自己的存活。
///
/// 通用：读通用常驻登记，保证登记在册的项目各有一个活着的 daemon。见
/// `yi_agent_supervisors::watch`（同一份逻辑也被 app-server 内循环调用）。
fn run_resident_watch(interval_secs: u64) {
    let Some(resident_dir) = yi_agent_store::resident::default_dir() else {
        eprintln!("yi-agent: cannot run the resident watch: HOME is not set");
        std::process::exit(1);
    };
    let instance_home = resident_dir.clone();
    let interval = std::time::Duration::from_secs(interval_secs);
    loop {
        // A retired instance must stop being the thing that keeps daemons alive when
        // no frontend is around. The loop keeps running rather than exiting so a
        // migration confirmed while it is alive takes effect immediately; the marker
        // is re-read every tick for exactly that reason.
        yi_agent_supervisors::watch::once_unattended(
            &instance_home,
            &resident_dir,
            &mut |projects| {
                yi_agent_supervisors::watch::ensure_daemons(projects);
            },
        );
        std::thread::sleep(interval);
    }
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
    match mode {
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
    }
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

fn control_agent(cli: &Cli, action: AgentAction) -> Result<()> {
    let workdir = config::resolve_workdir(cli)?;
    let socket = yi_agent_store::ipc::socket_path_for(&runtime_directory_for(&workdir))?;
    let request = match action {
        AgentAction::Show { task_id } => yi_agent_store::ipc::IpcRequest::InspectTask { task_id },
        AgentAction::Events { task_id, follow } => {
            if follow {
                return follow_task_events(&socket, task_id);
            }
            yi_agent_store::ipc::IpcRequest::ReadTaskEvents {
                task_id,
                after_event_id: None,
            }
        }
        AgentAction::Mailbox { task_id } => {
            yi_agent_store::ipc::IpcRequest::ReadTaskMailbox { task_id }
        }
        AgentAction::Diff { task_id } => yi_agent_store::ipc::IpcRequest::ReadTaskDiff { task_id },
        AgentAction::Message { task_id, text, .. } => {
            yi_agent_store::ipc::IpcRequest::SendUserMessage {
                task_id,
                message: text,
            }
        }
        AgentAction::Cancel {
            task_id,
            recursive,
            yes,
            confirmation,
        } => {
            if !yes {
                return show_cancel_preview(&socket, task_id, recursive);
            }
            let confirmation_token = confirmation.ok_or_else(|| {
                anyhow::anyhow!(
                    "cancel confirmation token is required; rerun without --yes to create a preview"
                )
            })?;
            yi_agent_store::ipc::IpcRequest::ConfirmCancel {
                task_id,
                recursive,
                confirmation_token,
            }
        }
        AgentAction::Pause { task_id } => {
            let session_id = inspect_session(&socket, &task_id)?;
            yi_agent_store::ipc::IpcRequest::PauseTask {
                session_id,
                task_id,
            }
        }
        AgentAction::Resume { task_id } => {
            let session_id = inspect_session(&socket, &task_id)?;
            yi_agent_store::ipc::IpcRequest::ResumeTask {
                session_id,
                task_id,
            }
        }
        AgentAction::Retry { task_id } => {
            let session_id = inspect_session(&socket, &task_id)?;
            yi_agent_store::ipc::IpcRequest::RetryTask {
                session_id,
                task_id,
            }
        }
        other => {
            anyhow::bail!("agent control `{other:?}` is not yet supported by this daemon version")
        }
    };
    match yi_agent_store::ipc::send_request(&socket, request).map_err(|error| {
        anyhow::anyhow!("runtime daemon is unavailable; run `yi-agent daemon start`: {error}")
    })? {
        yi_agent_store::ipc::IpcResponse::TaskDetail(detail) => {
            println!("{} {}", detail.task_id, detail.state);
            Ok(())
        }
        yi_agent_store::ipc::IpcResponse::TaskEvents { events } => {
            for event in events {
                println!("{}", task_event_line(&event));
            }
            Ok(())
        }
        yi_agent_store::ipc::IpcResponse::TaskMailbox { messages } => {
            for message in messages {
                println!(
                    "{} {} {} {}",
                    message.message_id, message.kind, message.priority, message.payload_json
                );
            }
            Ok(())
        }
        yi_agent_store::ipc::IpcResponse::TaskDiff {
            task_id,
            delivery_json,
            diff,
        } => {
            println!("{task_id} {delivery_json}");
            if let Some(diff) = diff {
                println!("{diff}");
            }
            Ok(())
        }
        yi_agent_store::ipc::IpcResponse::TaskCancelled
        | yi_agent_store::ipc::IpcResponse::TaskPaused
        | yi_agent_store::ipc::IpcResponse::TaskResumed
        | yi_agent_store::ipc::IpcResponse::TaskRetried
        | yi_agent_store::ipc::IpcResponse::MessageQueued => Ok(()),
        yi_agent_store::ipc::IpcResponse::Error { code, message } => anyhow::bail!(
            "runtime daemon rejected request: {}",
            format_ipc_error(code, message)
        ),
        other => anyhow::bail!("unexpected runtime daemon response: {other:?}"),
    }
}

fn show_cancel_preview(socket: &std::path::Path, task_id: String, recursive: bool) -> Result<()> {
    match yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::PreviewCancel { task_id, recursive },
    )
    .map_err(|error| {
        anyhow::anyhow!("runtime daemon is unavailable; run `yi-agent daemon start`: {error}")
    })? {
        yi_agent_store::ipc::IpcResponse::CancelPreview {
            confirmation_token,
            task_ids,
            expires_in_secs,
            ..
        } => {
            println!("affected tasks: {}", task_ids.join(", "));
            println!(
                "rerun with --yes --confirmation {confirmation_token} within {expires_in_secs}s"
            );
            Ok(())
        }
        yi_agent_store::ipc::IpcResponse::Error { code, message } => anyhow::bail!(
            "runtime daemon rejected cancel preview: {}",
            format_ipc_error(code, message)
        ),
        other => anyhow::bail!("unexpected runtime cancel preview response: {other:?}"),
    }
}

fn follow_task_events(socket: &std::path::Path, task_id: String) -> Result<()> {
    let mut subscription = yi_agent_store::ipc::subscribe_with_filters(
        socket,
        0,
        yi_agent_store::ipc::SubscriptionFilters {
            task_ids: vec![task_id],
            kinds: Vec::new(),
        },
    )
    .map_err(|error| {
        anyhow::anyhow!("runtime daemon is unavailable; run `yi-agent daemon start`: {error}")
    })?;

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
            yi_agent_store::ipc::IpcResponse::Error { code, message } => {
                anyhow::bail!(
                    "runtime daemon rejected event subscription: {}",
                    format_ipc_error(code, message)
                )
            }
            other => anyhow::bail!("unexpected runtime event subscription response: {other:?}"),
        }
    }
}

fn task_event_line(event: &yi_agent_store::ipc::IpcEvent) -> String {
    format!("{} {} {}", event.event_id, event.kind, event.payload_json)
}

fn inspect_session(socket: &std::path::Path, task_id: &str) -> Result<String> {
    match yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::InspectTask {
            task_id: task_id.into(),
        },
    )? {
        yi_agent_store::ipc::IpcResponse::TaskDetail(detail) => Ok(detail.session_id),
        yi_agent_store::ipc::IpcResponse::Error { code, message } => {
            anyhow::bail!(
                "runtime daemon rejected request: {}",
                format_ipc_error(code, message)
            )
        }
        other => anyhow::bail!("unexpected runtime daemon response: {other:?}"),
    }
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
    match yi_agent_store::ipc::send_request(
        &socket,
        yi_agent_store::ipc::IpcRequest::CreateSchedule {
            cron: preview.definition.cron,
            objective: preview.definition.objective,
        },
    )? {
        yi_agent_store::ipc::IpcResponse::ScheduleCreated { schedule_id } => {
            println!("schedule created: {schedule_id}")
        }
        yi_agent_store::ipc::IpcResponse::Error { code, message } => {
            anyhow::bail!(
                "runtime daemon rejected schedule: {}",
                format_ipc_error(code, message)
            )
        }
        other => anyhow::bail!("unexpected runtime daemon response: {other:?}"),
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

pub(crate) fn control_daemon(cli: &Cli, action: DaemonAction) -> Result<()> {
    let workdir = config::resolve_workdir(cli)?;
    let runtime_dir = runtime_directory_for(&workdir);
    let runtime = yi_agent_store::ipc::socket_path_for(&runtime_dir)?;
    let database = runtime_database_path(&runtime_dir);
    match action {
        DaemonAction::Start => {
            if yi_agent_store::ipc::send_request(&runtime, yi_agent_store::ipc::IpcRequest::Status)
                .is_ok()
            {
                anyhow::bail!("runtime daemon is already running")
            }
            // A manually started daemon creates the same project-local state
            // root the embedded runtimes do, so it must self-ignore it too.
            ignore_project_local_runtime_state(&workdir);
            let mut child = std::process::Command::new(std::env::current_exe()?)
                .args(["daemon", "serve"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .current_dir(&workdir)
                .spawn()?;
            match wait_for_daemon(
                || {
                    yi_agent_store::ipc::send_request(
                        &runtime,
                        yi_agent_store::ipc::IpcRequest::Status,
                    )
                    .is_ok()
                },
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
            // Shipping host, so container writes must name an open turn: this is
            // the enforcing constructor, not the bare `start_with_factory`.
            let daemon = yi_agent_store::ipc::Daemon::start_with_factory_enforcing_session_turns(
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
            let result = daemon
                .wait()
                .map_err(|error| anyhow::anyhow!("runtime daemon failed: {error}"));
            supervisor.stop();
            // 同步退出路径：这里没有 reactor，用阻塞版等观察线程真的结束，
            // 而不是把「线程停了」变成退出时的猜测。
            if let Some(lease) = settings_lease.take() {
                lease.shutdown_blocking();
            }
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
    let request = match action {
        DaemonAction::Status => yi_agent_store::ipc::IpcRequest::Status,
        DaemonAction::Stop => yi_agent_store::ipc::IpcRequest::Stop,
        DaemonAction::Start | DaemonAction::Serve => {
            unreachable!("handled by its own arm")
        }
    };
    let response = yi_agent_store::ipc::send_request(runtime, request)
        .map_err(|error| anyhow::anyhow!("runtime daemon is unavailable: {error}"))?;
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
        yi_agent_store::ipc::IpcResponse::Error { code, message } => {
            anyhow::bail!(
                "runtime daemon rejected request: {}",
                format_ipc_error(code, message)
            )
        }
        other => anyhow::bail!("unexpected runtime daemon response: {other:?}"),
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
    managed: Option<&ManagedRunOwnership>,
) -> Result<HeadlessSetup> {
    // Both the builtin tools and the process manager are built from the same owner:
    // `build_tool_setup_owned` wires the managed spawner into `bash`, the process
    // tools *and* the MCP launcher. Building the builtins separately and patching
    // them afterwards would leave the process tools spawning directly, which is the
    // inconsistency this path exists to avoid.
    let mut setup = yi_agent_runtime::bootstrap::build_tool_setup_owned(
        config,
        false,
        std::slice::from_ref(&attached_root.workspace.path),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
            config.sandbox,
            config.sandbox_promotable,
        ),
        Vec::new(),
        managed.map(|ownership| ownership.owner.clone()),
    )?;
    let mut registry = (*setup.tools).clone();
    // A managed session brings the root the guardian authorized; building a second
    // one here would mean the tools act on a root nobody vouched for. Embedded
    // sessions have nothing to reuse and keep building one from the attach handle.
    let binding = managed
        .and_then(|ownership| ownership.root.as_ref().map(Arc::clone))
        .unwrap_or_else(|| crate::tui::subagents::root_binding(runtime_socket, attached_root));
    let delegation_controller = yi_agent_tools::SandboxController::new(
        yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
        config.sandbox,
        config.sandbox_promotable,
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
    /// The lease for this whole `run` invocation, or `None` under embedded mode.
    ///
    /// One per invocation, not one per task: `run` is a single frontend of the
    /// shared runtime even when it fans out to many subagents, and its exit is what
    /// says "stop reclaiming on my behalf".
    frontend_lease: Option<crate::frontend_lease::FrontendLeaseHandle>,
    /// What the managed start granted, or `None` under embedded mode.
    ///
    /// One field for the whole grant: the spawn owner and the authorized root come
    /// from the same start, and a session that carried only one of them would hand
    /// its tools a spawner with no authority behind it.
    managed: Option<ManagedRunOwnership>,
}

/// The runtime-owned half of a managed start: who may spawn, and under which root.
///
/// Cloned per tool rebuild rather than moved, because the `run` path rebuilds its
/// registry for every conversation root while the start itself happens once.
#[derive(Clone)]
struct ManagedRunOwnership {
    owner: (
        yi_agent_tools::ManagedProcessPolicy,
        yi_agent_tools::ManagedSpawner,
    ),
    /// The root the guardian authorized, when this run walked the managed start.
    ///
    /// `None` for an embedded run whose lease found a serving guardian: the spawn
    /// owner is real, but no authority was obtained for a root, so the delegation
    /// binding still comes from the attach handle.
    root: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
}

impl HeadlessRuntimeSession {
    /// Who owns this run's tool processes, and which root they must act on.
    ///
    /// The managed start is authoritative when there is one: it already opened the
    /// channel its admission gated on, and asking the lease again would open a
    /// second one no stage gated. An embedded run has no start, but it still
    /// registers as a frontend when a guardian happens to serve this scope -- its
    /// children must then belong to this run rather than to nobody, which is the
    /// behaviour the embedded path has always had.
    fn ownership(&self) -> Option<ManagedRunOwnership> {
        if let Some(start) = &self.managed {
            return Some(start.clone());
        }
        let owner = self
            .frontend_lease
            .as_ref()
            .and_then(|lease| lease.managed_owner())?;
        Some(ManagedRunOwnership { owner, root: None })
    }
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
    if let Some(session) = attach_managed_headless_runtime(config, conversation) {
        return session;
    }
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
    let embedded_daemon =
        match yi_agent_store::ipc::Daemon::start_with_factory_enforcing_session_turns(
            &runtime_dir,
            &database,
            build_daemon_worker_factory(cli, socket_path.clone())?,
        ) {
            Ok(daemon) => Some(daemon),
            Err(yi_agent_store::ipc::IpcError::AlreadyRunning { .. }) => None,
            Err(error) => anyhow::bail!("could not start subagent runtime: {error}"),
        };
    let response = yi_agent_store::ipc::send_request(
        &socket_path,
        attach_application_root_request(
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
        ),
    )
    .map_err(|error| anyhow::anyhow!("could not attach headless subagent runtime: {error}"))?;
    let yi_agent_store::ipc::IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        workspace,
    } = response
    else {
        anyhow::bail!("{}", runtime_attached_root_rejection(&response));
    };
    // A shared runtime with a guardian needs to know this process is alive while it
    // works; without the lease a long first turn looks like an abandoned client and
    // its work gets reclaimed. Embedded mode has no guardian to tell, and
    // `register` reports that as `None` rather than inventing a lease.
    let frontend_lease = crate::frontend_lease::FrontendLeaseHandle::register(
        &runtime_dir,
        yi_agent_lifecycle::types::ClientKind::Headless,
        crate::frontend_lease::new_client_run_id("run"),
    )
    .ok()
    .flatten();
    Ok(HeadlessRuntimeSession {
        socket_path,
        attached_root: crate::tui::subagents::AttachedRoot {
            session_id,
            task_id: root_task_id,
            capability: message_capability,
            workspace,
        },
        embedded_daemon,
        frontend_lease,
        managed: None,
    })
}

fn activate_headless_runtime_root(runtime: &HeadlessRuntimeSession, objective: &str) -> Result<()> {
    activate_tui_runtime_root(&runtime.socket_path, &runtime.attached_root, objective)
        .map_err(|error| anyhow::anyhow!("could not activate headless subagent runtime: {error}"))
}

fn detach_headless_runtime_root(runtime: &HeadlessRuntimeSession) {
    detach_tui_runtime_root(&runtime.socket_path, &runtime.attached_root);
}

fn build_tui_root_tools(
    base_registry: &yi_agent_core::ToolRegistry,
    config: &config::Config,
    runtime_socket: std::path::PathBuf,
    attached_root: &crate::tui::subagents::AttachedRoot,
    caller: crate::tui::subagents::CallerContext,
    mcp: &std::sync::Arc<yi_agent_mcp::McpManager>,
    // One value, not two `Option`s: the spawn owner and the authorized root always
    // come from the same start, and passing them separately let a caller supply
    // one without the other -- a managed spawner over an unauthorized root.
    managed: Option<&ManagedTuiStart>,
) -> yi_agent_core::ToolRegistry {
    let mut registry = base_registry.clone();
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
    //
    // A managed frontend spawns through the guardian so a tool process outlives no
    // client silently: `managed` carries the owner this TUI registered as plus the
    // factory that opens a private channel per child. `None` (embedded mode) keeps
    // the direct spawn, because there is no guardian to reclaim for.
    let controller = yi_agent_tools::SandboxController::new(
        yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
        config.sandbox,
        config.sandbox_promotable,
    );
    yi_agent_tools::register_builtin_tools_managed(
        &mut registry,
        vec![attached_root.workspace.path.clone()],
        controller,
        config.sandbox_writable_roots.clone(),
        Vec::new(),
        managed.map(|start| start.owner.clone()),
    );
    // Same rule as the headless builder: a managed start already holds an authorized
    // root, and the delegation tools must act on that one.
    let binding = match managed {
        Some(start) => Arc::clone(&start.root),
        None => crate::tui::subagents::root_binding(runtime_socket, attached_root),
    };
    let delegation_controller = yi_agent_tools::SandboxController::new(
        yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
        config.sandbox,
        config.sandbox_promotable,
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
    /// The ordered managed start this session came from, when the policy was managed.
    ///
    /// Present means the lease, the root authorization and the spawn channel were all
    /// taken *before* the attach, in that order, and the session may bind its foreground
    /// driver on the same lease. `None` is the embedded path, which keeps its historical
    /// shape: no guardian, so no lease and no authorization to reuse.
    managed: Option<Box<ManagedTuiStart>>,
}

/// A managed TUI start that ran every startup stage, including admission.
struct ManagedTuiStart {
    /// The admitted session: the lease, the root authority and the scope that were
    /// granted in that order. Held for the process lifetime.
    admitted: crate::managed_startup::AdmittedManagedStart,
    /// Opened during the start so a refused channel stops the session before the first
    /// turn rather than at the first tool call.
    owner: (
        yi_agent_tools::ManagedProcessPolicy,
        yi_agent_tools::ManagedSpawner,
    ),
    /// The conversation root this start attached.
    ///
    /// Built here, not per turn: the authority store, the scope key and the client run
    /// must be the ones the authorization was obtained with, and three call sites
    /// assembling them would eventually disagree.
    root: Arc<yi_agent_subagent::thread_root::ThreadRoot>,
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
fn runtime_attached_root_rejection(response: &yi_agent_store::ipc::IpcResponse) -> String {
    match response {
        yi_agent_store::ipc::IpcResponse::Error {
            code,
            message: Some(message),
        } => format!(
            "daemon rejected the runtime attachment: {code}: {message}; \
             subagent delegation is disabled for this session"
        ),
        yi_agent_store::ipc::IpcResponse::Error {
            code,
            message: None,
        } => format!(
            "daemon rejected the runtime attachment: {code}; \
             subagent delegation is disabled for this session"
        ),
        other => format!("daemon rejected the runtime attachment: {other:?}"),
    }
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

/// Maps the persisted runtime preference to what the TUI should do on launch.
///
/// The preference file is the single source of truth: a missing or malformed
/// file reads as `Ask`, so existing users keep today's behaviour.
fn startup_intent_for(
    workdir: &std::path::Path,
) -> Option<crate::tui::subagents::RuntimeStartupIntent> {
    use crate::tui::runtime_prefs::{self, RuntimePreference};
    use crate::tui::subagents::RuntimeStartupIntent;

    Some(match runtime_prefs::load(workdir) {
        RuntimePreference::Ask => RuntimeStartupIntent::Prompt,
        RuntimePreference::Always => RuntimeStartupIntent::AutoStart,
        RuntimePreference::Never => RuntimeStartupIntent::DisabledNotice {
            reason: format!(
                "已禁用子 Agent 委派（{}: never）；用 /runtime 开启",
                runtime_prefs::preferences_path(workdir).display()
            ),
        },
    })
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
/// The headless half of the managed dispatch.
///
/// Unlike the TUI this returns `Result`: `run` is a one-shot command whose exit
/// status is its contract, so a runtime the user explicitly asked for by policy
/// must not be silently swapped for an embedded one either.
fn attach_managed_headless_runtime(
    config: &config::Config,
    _conversation: Option<&str>,
) -> Option<Result<HeadlessRuntimeSession>> {
    use yi_agent_subagent::attach::{BringUpPolicy, process_bringup_choice};

    let choice = process_bringup_choice();
    if choice.policy != BringUpPolicy::Managed {
        return None;
    }
    let (Some(expected), Some(instance_home)) = (choice.expected, choice.instance_home) else {
        return Some(Err(anyhow::anyhow!(
            "managed runtime: this process never installed its artifact identity or instance home"
        )));
    };
    Some((|| {
        let runtime_dir = runtime_directory_for(&config.workdir);
        ignore_project_local_runtime_state(&config.workdir);
        let deadline = yi_agent_lifecycle::deadline::Deadline::after(
            yi_agent_subagent::attach::MANAGED_START_BUDGET,
        );
        // One conversation per `run` invocation. The key is stable for its lifetime,
        // which is what makes a retried authorization resolve to the same root.
        let thread_key = format!("run:{}:{}", std::process::id(), uuid::Uuid::new_v4());
        let observer = std::sync::Arc::new(crate::managed_startup::FileTraceObserver::from_env());
        // The whole start, in order, before any tool or turn exists: a refusal at any
        // stage must end the command instead of degrading it to a direct spawn.
        let started = crate::managed_startup::start_managed_run(
            crate::managed_startup::ManagedStartRequest {
                cfg: config,
                runtime_dir: runtime_dir.clone(),
                instance_home,
                expected,
                client_kind: yi_agent_lifecycle::types::ClientKind::Headless,
                client_run_id: crate::frontend_lease::new_client_run_id("run"),
                thread_key: thread_key.clone(),
                workspace: config.workdir.clone(),
                extra_roots: Vec::new(),
                deadline,
            },
            observer,
            // The conversation key doubles as the root's thread id: `run` has one
            // conversation per invocation, and delegation tagging must name the same
            // one the authority was obtained for.
            &thread_key,
        )
        .map_err(|refusal| anyhow::anyhow!("managed runtime: {refusal}"))?;
        Ok(HeadlessRuntimeSession {
            socket_path: started.admitted.attached.socket_path.clone(),
            attached_root: crate::tui::subagents::AttachedRoot {
                session_id: started.admitted.attached.attached_root.session_id.clone(),
                task_id: started.admitted.attached.attached_root.task_id.clone(),
                capability: started.admitted.attached.attached_root.capability.clone(),
                workspace: started.admitted.attached.attached_root.workspace.clone(),
            },
            embedded_daemon: None,
            frontend_lease: Some(started.admitted.lease.clone()),
            managed: Some(ManagedRunOwnership {
                owner: started.owner,
                root: Some(started.root),
            }),
        })
    })())
}

/// Attach through the managed policy, or report `None` when the policy is embedded.
///
/// `None` and `Unavailable` mean different things and must not be conflated: the
/// caller falls through to the embedded path on `None`, while `Unavailable` is the
/// managed path's own verdict and has to reach the user. Folding them together
/// would silently start an embedded daemon under a policy that forbids one.
fn attach_managed_tui_runtime(
    config: &config::Config,
    thread_key: &str,
) -> Option<TuiRuntimeSession> {
    use yi_agent_subagent::attach::{BringUpPolicy, process_bringup_choice};

    let choice = process_bringup_choice();
    if choice.policy != BringUpPolicy::Managed {
        return None;
    }
    let Some(expected) = choice.expected else {
        let reason = "managed runtime: this build did not identify its artifact".to_string();
        tracing::warn!("{reason}");
        return Some(TuiRuntimeSession::unavailable(reason));
    };
    let Some(instance_home) = choice.instance_home else {
        let reason = "managed runtime: no instance home to scope the daemon to".to_string();
        tracing::warn!("{reason}");
        return Some(TuiRuntimeSession::unavailable(reason));
    };
    let runtime_dir = runtime_directory_for(&config.workdir);
    ignore_project_local_runtime_state(&config.workdir);
    let deadline = yi_agent_lifecycle::deadline::Deadline::after(
        yi_agent_subagent::attach::MANAGED_START_BUDGET,
    );
    // Ordered start: bring-up, then *this process's* lease and heartbeat, then the
    // conversation's root authority, then the attach. Attaching first -- what this path
    // used to do -- asks a managed daemon for a root the guardian never authorized.
    let observer = std::sync::Arc::new(crate::managed_startup::FileTraceObserver::from_env());
    let pending = match crate::managed_startup::begin_managed_frontend(
        crate::managed_startup::ManagedStartRequest {
            cfg: config,
            runtime_dir: runtime_dir.clone(),
            instance_home,
            expected,
            client_kind: yi_agent_lifecycle::types::ClientKind::Tui,
            client_run_id: crate::frontend_lease::new_client_run_id("tui"),
            thread_key: thread_key.to_string(),
            workspace: config.workdir.clone(),
            extra_roots: Vec::new(),
            deadline,
        },
        observer,
    ) {
        Ok(pending) => pending,
        Err(refusal) => {
            let reason = format!("managed runtime: {refusal}");
            tracing::warn!(stage = ?refusal.stage, cause = %refusal.cause, "{reason}");
            return Some(TuiRuntimeSession::unavailable(reason));
        }
    };
    // The conversation root is built from the authorization the start just obtained, so
    // the foreground driver binds on that authority instead of asking the guardian for a
    // second one (and a second client) later.
    let root = match pending.managed_root(config, thread_key) {
        Ok(root) => root,
        Err(cause) => {
            let reason = format!("managed runtime: {cause}");
            tracing::warn!(%cause, "{reason}");
            return Some(TuiRuntimeSession::unavailable(reason));
        }
    };
    let mut pending = pending;
    // The order is the contract: a driver may only bind after a root is attached, and
    // only a bound driver may be given a channel. Binding proves the driver contract
    // before the session claims it has one; the returned handle is dropped deliberately
    // because a driver with no open turn reports nothing, and each turn re-binds with the
    // same stable operation id -- the pattern the app-server uses per turn.
    if let Err(refusal) = pending.bind_driver(&root) {
        let reason = format!("managed runtime: {refusal}");
        tracing::warn!(stage = ?refusal.stage, cause = %refusal.cause, "{reason}");
        return Some(TuiRuntimeSession::unavailable(reason));
    }
    let owner = match pending.open_managed_channel() {
        Ok(owner) => owner,
        Err(refusal) => {
            let reason = format!("managed runtime: {refusal}");
            tracing::warn!(stage = ?refusal.stage, cause = %refusal.cause, "{reason}");
            return Some(TuiRuntimeSession::unavailable(reason));
        }
    };
    let admitted = match pending.admit() {
        Ok(admitted) => admitted,
        Err(refusal) => {
            let reason = format!("managed runtime: {refusal}");
            tracing::warn!(stage = ?refusal.stage, cause = %refusal.cause, "{reason}");
            return Some(TuiRuntimeSession::unavailable(reason));
        }
    };
    // `AttachedProjectRuntime` owns a daemon handle and a supervision handle, so it is
    // moved into the session rather than cloned: the handles must be dropped by whoever
    // ends the session.
    let socket_path = admitted.attached.socket_path.clone();
    let project_root = admitted.attached.project_root.clone();
    let attached_root = crate::tui::subagents::AttachedRoot {
        session_id: admitted.attached.attached_root.session_id.clone(),
        task_id: admitted.attached.attached_root.task_id.clone(),
        capability: admitted.attached.attached_root.capability.clone(),
        workspace: admitted.attached.attached_root.workspace.clone(),
    };
    Some(TuiRuntimeSession::Attached(Box::new(AttachedTuiRuntime {
        socket_path,
        attached_root,
        // Managed mode never owns the daemon; the guardian does.
        embedded_daemon: None,
        supervisor: yi_agent_runtime::supervise::for_daemon_ownership(
            &project_root,
            // The directory, not the socket: supervision reads the flags file
            // beside it. `owns_daemon` is false here, so this only decides what
            // an idle handle would have looked like.
            &runtime_directory_for(&project_root),
            false,
        ),
        managed: Some(Box::new(ManagedTuiStart {
            admitted,
            owner,
            root,
        })),
    })))
}

fn attach_tui_runtime(
    cli: &Cli,
    config: &config::Config,
    conversation: Option<&str>,
) -> TuiRuntimeSession {
    // The per-conversation key a managed start authorizes a root under. It has to be
    // stable for the whole conversation, so it comes from the store that outlives
    // individual turns. A conversation with no store (persistence failed) still gets
    // one key; `attach_managed_tui_runtime` mints it once rather than per attach.
    let thread_key = conversation
        .map(str::to_string)
        .unwrap_or_else(|| format!("tui:{}", uuid::Uuid::new_v4()));

    // The policy decides *who owns the daemon*; everything below this branch is
    // the embedded path, which stays byte-for-byte as it was.
    if let Some(session) = attach_managed_tui_runtime(config, &thread_key) {
        return session;
    }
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
        match yi_agent_store::ipc::Daemon::start_with_factory_enforcing_session_turns(
            &runtime_dir,
            &database,
            factory,
        ) {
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
    let response = match yi_agent_store::ipc::send_request(
        &socket_path,
        attach_application_root_request(
            conversation.map(yi_agent_subagent::thread_root::application_root_key),
            idempotency_key,
            config.workdir.clone(),
        ),
    ) {
        Ok(response) => response,
        Err(error) => {
            let reason = format!("could not reach the runtime socket: {error}");
            tracing::warn!(error = %error, "{reason}");
            return TuiRuntimeSession::unavailable(reason);
        }
    };
    let yi_agent_store::ipc::IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        workspace,
    } = response
    else {
        let reason = runtime_attached_root_rejection(&response);
        tracing::warn!(response = ?response, "{reason}");
        return TuiRuntimeSession::unavailable(reason);
    };
    TuiRuntimeSession::Attached(Box::new(AttachedTuiRuntime {
        socket_path,
        attached_root: crate::tui::subagents::AttachedRoot {
            session_id,
            task_id: root_task_id,
            capability: message_capability,
            workspace,
        },
        embedded_daemon,
        supervisor: yi_agent_runtime::supervise::for_daemon_ownership(
            &config.workdir,
            &runtime_dir,
            owns_daemon,
        ),
        managed: None,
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

/// The `ThreadRoot` a TUI conversation drives its foreground activity through.
///
/// A *fixed* binding, because the TUI owns its daemon for the whole session: a
/// liveness failure must not be repaired behind the conversation's back. It still
/// carries the runtime directory, which is what lets the guardian be found at all --
/// without it a managed deployment would silently behave like an embedded one.
fn build_tui_foreground_root(
    workdir: &std::path::Path,
    socket_path: std::path::PathBuf,
    attached_root: crate::tui::subagents::AttachedRoot,
    conversation: Option<&str>,
) -> Arc<yi_agent_subagent::thread_root::ThreadRoot> {
    let handle = yi_agent_subagent::binding::RuntimeHandle {
        socket_path,
        workspace_root: attached_root.workspace.path.clone(),
        session_id: attached_root.session_id.clone(),
        task_id: attached_root.task_id.clone(),
        capability: attached_root.capability.clone(),
    };
    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed_in(
        runtime_directory_for(workdir),
        handle,
    );
    // The root is already attached -- the TUI got it from `attach_tui_runtime` -- so
    // this must adopt rather than re-attach: a second attach would be a new session
    // for the same conversation.
    //
    // Adopted under the *conversation's* key when the host has one. The attached
    // root's own session id is minted per attach, so adopting under it would
    // describe a different container than the one this conversation's turns fence
    // their writes with.
    match conversation {
        Some(thread_id) => {
            yi_agent_subagent::thread_root::ThreadRoot::adopt(binding, attached_root, thread_id)
        }
        None => yi_agent_subagent::thread_root::ThreadRoot::from_handle(binding, attached_root),
    }
}

/// The `ThreadRoot` one `run` invocation drives its delegation through.
///
/// A managed start already built this conversation's root from the authority the
/// guardian granted, and that root is the *only* thing the daemon will accept a
/// container attach for: on a managed runtime the attach key is the brokered
/// `rootcap1:` capability, which lives in the managed context. Rebuilding a plain
/// `ThreadRoot` from the attach handle therefore presenters the stable `thread:<id>`
/// key instead, which the guardian's ledger cannot resolve -- so every delegated turn
/// failed with the opaque *the daemon did not attach a session container*.
///
/// Embedded has no such authority, and the attach handle is all it needs.
fn foreground_root_for_run(
    managed_root: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    embedded: impl FnOnce() -> Arc<yi_agent_subagent::thread_root::ThreadRoot>,
) -> Arc<yi_agent_subagent::thread_root::ThreadRoot> {
    match managed_root {
        // Rebuilding a managed conversation's root would attach the same
        // conversation twice, and under the wrong authority.
        Some(root) => root,
        None => embedded(),
    }
}

/// Prepares one TUI turn's delegation: the only place a turn is opened for the
/// interactive host.
///
/// A turn is a *turn* fact, not an attach fact, so this runs on every turn:
/// the previous turn's capability is retired with it, and a new one is prepared
/// against the same container. What is **not** refreshed per turn is the worker
/// identity -- the delegation tools never act as a worker, and a second
/// registration would make one conversation look like two.
///
/// Extracted rather than inlined so the per-turn rule is testable without
/// standing up the whole event loop.
///
/// Authority follows the same per-turn rule, and a *refusal* is the interesting
/// half: an accepted authority (`Managed` / `Embedded`) is kept, because asking
/// again could only be answered by a different decision than the one this
/// conversation already runs under. A **recorded refusal** is provisional -- the
/// guardian may simply have been asked before the shell finished registering its
/// lease -- so it is re-asked on the next turn. Gating on "no authority at all"
/// instead would freeze the first answer for the life of the process and leave an
/// interactive conversation unable to delegate until it restarts.
fn prepare_tui_turn_delegation(
    root: Arc<yi_agent_subagent::thread_root::ThreadRoot>,
    delegation: &mut Option<
        std::sync::Arc<std::sync::Mutex<yi_agent_subagent::delegation::ThreadDelegation>>,
    >,
    identity_directory: &std::path::Path,
    turn_id: &str,
    authority: impl FnOnce() -> Option<yi_agent_subagent::thread_root::ForegroundAuthority>,
) -> yi_agent_subagent::delegation::PreparedTurn {
    if delegation.is_none() {
        *delegation = Some(std::sync::Arc::new(std::sync::Mutex::new(
            yi_agent_subagent::delegation::ThreadDelegation::for_thread(
                Arc::clone(&root),
                identity_directory,
            ),
        )));
    }
    // 锁只包住同步的 prepare：本函数是同步的，guard 不会跨 await。
    let mut driver = delegation
        .as_ref()
        .expect("just built")
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if driver.needs_authority_resolution()
        && let Some(authority) = authority()
    {
        driver.set_authority(authority);
    }
    driver.prepare_turn(turn_id)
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

/// resume 时带进 TUI 的既有会话。
pub(crate) struct ResumeSeed {
    /// 已按 `forkable_messages` 截断、可直接种进 `Session` 的转录。
    pub messages: Vec<yi_agent_core::Message>,
    /// 上次的完整 prompt 总量与 output，让 auto-compact 在首轮即生效。
    pub usage: Option<crate::session_store::SeedUsage>,
    /// 启动后立即发送的提示词。
    pub prompt: Option<String>,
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
    let session = crate::session_store::TuiSessionStore::open(&workdir, &thread_id)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let (messages, usage) = session.load_seed()?;

    run_agent_with_seed(
        cli,
        Some(ResumeSeed {
            messages,
            usage,
            prompt,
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
    all.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
    println!("{:<44}  {:<26}  更新时间", "ID", "标题");
    for m in all {
        let title = m.title.unwrap_or_else(|| "(untitled)".to_string());
        println!(
            "{:<44}  {:<26}  {}",
            m.thread_id,
            title.chars().take(26).collect::<String>(),
            crate::resume::format_millis_local(m.updated_at)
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

    let session = crate::session_store::TuiSessionStore::open(&workdir, &created)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let (messages, usage) = session.load_seed()?;

    run_agent_with_seed(
        cli,
        Some(ResumeSeed {
            messages,
            usage,
            prompt,
            store: session,
        }),
    )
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
    let config = yi_agent_runtime::models::resolve_effective(&config, &catalog, None);
    // 一台既没有配置、也拿不到 key 的机器，给出与 `run_headless` 同一条指引，
    // 而不是加载器那句干巴巴的 "API key required"。
    if let Some(line) = unconfigured_guidance(yi_agent_runtime::models::is_usable(&config)) {
        eprintln!("{line}");
        std::process::exit(1);
    }

    let agent_workdir = config.workdir.clone();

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
    yi_agent_tools::register_builtin_tools_with_sandbox(
        &mut registry,
        vec![config.workdir.clone()],
        config.sandbox,
        config.sandbox_writable_roots.clone(),
    );
    let process_manager = yi_agent_tools::ProcessManager::with_sandbox(
        config.workdir.clone(),
        yi_agent_tools::SandboxPolicy::new(
            config.sandbox,
            &config.workdir,
            config.sandbox_writable_roots.clone(),
        ),
    );
    yi_agent_tools::register_process_tools(&mut registry, process_manager.clone());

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

    let agent_config =
        yi_agent_runtime::bootstrap::build_agent_config(&config, prompt.system_prompt);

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
        live_settings,
        Some(settings_binding),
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
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.ok()?;
        Some("Ctrl+C")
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
    // 迁移必须在 `config::load` 之前：它决定了 `workdir` 从哪读。
    // 不弹引导——headless 可能跑在管道里，弹了会挂死在 stdin 上。
    let _ = prepare_environment();
    // Headless is a production host too: bind the live source so a settings save
    // that lands mid-run reaches the next safe point instead of the next process.
    let (config, settings_binding) = config::load_lenient_with_binding(&cli)?;
    // 与 TUI 同一条解析链：先让 `models.json` 的默认条目补上 provider/model/key，
    // 再判断是否可发起对话。只拿裸配置判定会把「模型只在清单里」的机器误判成
    // 未配置——那是设置页配好模型、却没设任何环境变量的常见状态。
    let catalog = yi_agent_runtime::models::load_catalog();
    let config = yi_agent_runtime::models::resolve_effective(&config, &catalog, None);
    if let Some(line) = unconfigured_guidance(yi_agent_runtime::models::is_usable(&config)) {
        eprintln!("{line}");
        std::process::exit(1);
    }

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
    let session_store = match resume.as_deref() {
        Some(spec) => {
            let store = yi_agent_app_server::thread_store::ThreadStore::new(&config.workdir);
            let id = resume::resolve_thread_id(&store, spec)?;
            Some(
                crate::session_store::TuiSessionStore::open(&config.workdir, &id)
                    .map_err(|e| anyhow::anyhow!("{e}"))?,
            )
        }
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
            let ownership = runtime.ownership();
            let setup = build_headless_root_tools(
                &config,
                runtime.socket_path.clone(),
                &runtime.attached_root,
                caller.clone(),
                ownership.as_ref(),
            )?;
            runtime_caller = Some(caller);
            setup
        }
        None => build_headless_setup(&config, naked)?,
    };
    let tools = setup.tools;
    // The process manager this run's shell/process tools actually use. A turn's
    // stop proof names whether the groups it started are gone, and this is the only
    // place that knows -- so it is captured here, next to the tools it belongs to.
    let process_manager = Arc::clone(&setup.process_manager);

    let agent_config =
        yi_agent_runtime::bootstrap::build_agent_config(&config, setup.system_prompt);
    let live_settings = yi_agent_runtime::bootstrap::live_source_for(
        &config,
        setup.catalog.as_ref(),
        Some(&settings_binding),
    );
    let mcp = setup.mcp;

    // resume 的种子：先升格崩溃残留的轮次，再读转录。顺序固定——反过来会
    // 读到未合流的旧状态。升格失败只记日志：`load` 自己也会合流 partial，
    // 消息不会丢，升格的意义是让磁盘也收尾。
    let mut seed_messages = Vec::new();
    let mut seed_usage = None;
    if let Some(store) = &session_store
        && resume.is_some()
    {
        if let Err(e) = store.promote_pending() {
            eprintln!("[yi-agent] 未能升格未收尾的轮次: {e}");
        }
        let (messages, usage) = store.load_seed()?;
        seed_messages = messages;
        seed_usage = usage;
    }

    let rt = tokio::runtime::Runtime::new()?;
    let headless_runtime_ref = headless_runtime.as_ref();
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

        // 必须在 `agent.run` 之前取：run 内部会 push 本轮 user message。
        let base_len = agent
            .session_handle()
            .lock()
            .map(|s| s.messages().len())
            .unwrap_or(0);
        let prompt_for_log = prompt_text.clone();

        // The same per-turn delegation the TUI and app-server prepare. `run` is a
        // single turn, so this happens once -- but it is still a *turn* fact: the
        // capability lives in this turn's tool set and is retired when the run ends,
        // which is what stops a slow call from spawning after the process is done.
        let turn_id_for_delegation = format!("run-turn-{}", uuid::Uuid::new_v4());
        // 本回合的 slot 要活到收尾：`close_local` 之后，这一回合的工具不再借驱动
        // 开新回合。它同时也是这回合唯一的能力凭证——宿主不再并行持有一份
        // `(turn, execution)`，收尾与停止证明都从 slot 取。
        let mut delegation_slot: Option<std::sync::Arc<yi_agent_subagent::turn_slot::TurnSlot>> =
            None;
        // 驱动是一次 `run` 的，但 slot 要把它包进 `Arc<Mutex<_>>` 共享给工具集。
        let mut delegation: Option<
            std::sync::Arc<std::sync::Mutex<yi_agent_subagent::delegation::ThreadDelegation>>,
        > = None;
        if let Some(runtime) = headless_runtime_ref {
            // A managed run already holds the root its authority names; rebuilding one
            // here would re-attach the conversation under the stable `thread:<id>` key,
            // which a managed daemon's ledger cannot resolve.
            let managed_root = runtime
                .managed
                .as_ref()
                .and_then(|managed| managed.root.clone());
            let root = foreground_root_for_run(managed_root, || {
                build_tui_foreground_root(
                    &runtime.attached_root.workspace.path,
                    runtime.socket_path.clone(),
                    runtime.attached_root.clone(),
                    session_store.as_ref().map(|store| store.thread_id()),
                )
            });
            let identity_directory = session_store
                .as_ref()
                .map(|store| store.session_identity_directory())
                .unwrap_or_else(|| {
                    runtime
                        .attached_root
                        .workspace
                        .path
                        .join(".session-identities")
                });
            let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
                Arc::clone(&root),
                &identity_directory,
            );
            // `run` is one invocation, so the guardian is asked here once rather
            // than per turn. A refusal is recorded verbatim and never downgraded to
            // the embedded resume secret.
            //
            // The host must act *as this frontend*, never register a second one.
            // A `:Tui` lease named `run-foreground` was created here and released
            // by nobody: it lives for a full expiry window after `run` exits, so
            // the guardian still counted a business client and never drained -- the
            // daemon outlived the last frontend by design violation. Reusing the
            // invocation's lease keeps one process equal to one client, which is
            // exactly what "the last frontend leaving stops the runtime" depends on.
            let foreground_host = runtime
                .frontend_lease
                .as_ref()
                .map(|lease| {
                    yi_agent_subagent::foreground::ForegroundHost::from_lease(lease.shared())
                })
                .or_else(|| {
                    // Embedded mode has no leased frontend to lend; the guardian
                    // is not there, so `connect` answers `None` and nothing is
                    // registered.
                    let runtime_dir = runtime_directory_for(&runtime.attached_root.workspace.path);
                    yi_agent_subagent::foreground::ForegroundHost::connect(
                        &runtime_dir,
                        yi_agent_lifecycle::types::ClientKind::Tui,
                        crate::frontend_lease::new_client_run_id("run-foreground"),
                    )
                    .ok()
                    .flatten()
                });
            if let Some(host) = foreground_host
                && let Ok(authority) =
                    host.authority(&root, &format!("run-delegation:{}", std::process::id()))
            {
                driver.set_authority(authority);
            }
            let prepared = driver.prepare_turn(&turn_id_for_delegation);
            delegation = Some(std::sync::Arc::new(std::sync::Mutex::new(driver)));

            let mut registry = (*agent.tools()).clone();
            let caller = yi_agent_subagent::CallerContext::unbound();
            caller.bind(agent.session_handle());
            let controller = yi_agent_tools::SandboxController::new(
                yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
                config.sandbox,
                config.sandbox_promotable,
            );
            // `run` 只有一轮，但工具照样持 slot：准备失败只是“这次没建起来”，
            // 调用时由 slot 再建一次，失败原因随调用返回。
            let slot = std::sync::Arc::new(yi_agent_subagent::turn_slot::TurnSlot::new(
                std::sync::Arc::clone(
                    delegation
                        .as_ref()
                        .expect("the delegation driver was just stored"),
                ),
                turn_id_for_delegation.clone(),
            ));
            delegation_slot = Some(std::sync::Arc::clone(&slot));
            // 不在这里额外留一份 `(turn, execution)`：turn 与执行身份都是 slot 的
            // 私有状态，回合末统一经 `slot.finish` / `slot.execution()` 取，否则
            // 两份状态一旦不一致，就会出现「关掉的不是记着的那一个」。
            let failure = yi_agent_subagent::delegation::install_turn_tools(
                &mut registry,
                std::sync::Arc::clone(&slot),
                prepared,
                controller,
                session_store
                    .as_ref()
                    .map(|store| store.thread_id().to_string()),
                caller,
            );
            if let Some(failure) = failure {
                eprintln!(
                    "[yi-agent] 本轮无法委派子 agent ({}): {}",
                    failure.code(),
                    failure.reason()
                );
            }
            agent.set_tools_for_next_run(std::sync::Arc::new(registry));
        }
        let processes_at_start: Vec<String> = process_manager
            .list()
            .into_iter()
            .map(|process| process.process_id)
            .collect();
        // Tracked, not plain: "the execution stopped" must be an observation this
        // process can back up, not a claim made while dropping a stream.
        let tracked = match agent
            .run_tracked_blocks(vec![yi_agent_core::ContentBlock::Text(prompt_text)])
            .await
        {
            Ok(tracked) => tracked,
            Err(e) => {
                eprintln!("error: {e}");
                // The execution that could not start still has to be retired: it was
                // registered before the run, so leaving it unsettled would refuse the
                // next host for a turn that never ran. `joined: false` says exactly
                // that, and the daemon keeps it as unproven rather than believing a
                // stop nobody observed.
                if let (Some(slot), Some(shared)) = (delegation_slot.take(), delegation.as_ref()) {
                    slot.close_local();
                    // 锁在下面那个 `.await`（没有）—— 这里全是同步调用，guard 只
                    // 包住 finish 与 record_stopped，不跨 await。
                    let mut guard = shared
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let execution = slot.execution();
                    slot.finish(&mut guard);
                    if let Some(execution) = execution {
                        let _ = guard.record_stopped(&execution, false, false);
                    }
                }
                return 1;
            }
        };
        let mut run_control = Some(tracked.control);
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

        // Retire this run's execution on every path, in the order that matters: the
        // turn closes locally first (so a tool that outlived the drain cannot
        // write), then the stop is reported with what this process observed -- the
        // run was joined, and the process groups it started are gone. Reporting a
        // `false` is legitimate: the daemon then keeps the execution unproven rather
        // than believing a stop nobody saw.
        // 先本地封回合：从这里起，这一回合的工具不再发出任何写入。
        if let Some(slot) = delegation_slot.take() {
            slot.close_local();
            if let Some(shared) = delegation.as_ref() {
                let joined = match run_control.as_mut() {
                    Some(control) => control
                        .stop_and_join(std::time::Duration::from_secs(2))
                        .await
                        .is_ok(),
                    None => false,
                };
                let tools_stopped = process_manager.list().iter().all(|process| {
                    if processes_at_start.contains(&process.process_id) {
                        return true;
                    }
                    matches!(
                        process.status,
                        yi_agent_tools::ProcessStatus::Exited { .. }
                            | yi_agent_tools::ProcessStatus::Killed
                            | yi_agent_tools::ProcessStatus::FailedToStart { .. }
                    )
                });
                // 锁在 `.await` 之后才取：guard 不能跨 await。执行身份也从 slot 取，
                // 与 `finish` 看的是同一个 turn。
                let mut guard = shared
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let execution = slot.execution();
                slot.finish(&mut guard);
                if let Some(execution) = execution
                    && let Err(error) = guard.record_stopped(&execution, joined, tools_stopped)
                {
                    eprintln!("[yi-agent] 本轮已结束，但停止状态未能上报: {error}");
                }
            }
        }

        // 落盘。与 TUI 一样挂在 stream 结束上而不是 `Done`：取消路径不发 Done。
        if let Some(store) = session_store.as_ref() {
            let messages = agent
                .session_handle()
                .lock()
                .map(|s| s.messages().to_vec())
                .unwrap_or_default();
            if let Some((items, usage, usage_total)) =
                turn_log.finish(&prompt_for_log, &messages, base_len, true)
            {
                if let Err(e) = store.append_turn(&items, &messages, usage, usage_total) {
                    eprintln!("[yi-agent] 落盘失败（对话继续）: {e}");
                }
                if let Err(e) = store.touch(&prompt_for_log) {
                    eprintln!("[yi-agent] 更新 meta 失败: {e}");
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

    if let Some(mut runtime) = headless_runtime {
        detach_headless_runtime_root(&runtime);
        // The detach comes first: the root is closed while this process is still a
        // live client, so the reclaim that follows cannot race an attach. Both the
        // success and the failure path land here -- a run that errored still owns
        // whatever work it started.
        if let Some(lease) = runtime.frontend_lease.take() {
            match lease.release() {
                Some(result) if !result.stopped => {
                    // Say it out loud: `run` exits with the turn's code, and a
                    // silent failed teardown would look like a clean exit.
                    eprintln!(
                        "[yi-agent] 退出时仍有工作未停止: {}",
                        result.failures.join("; ")
                    );
                }
                _ => {}
            }
        }
        let _embedded_daemon = runtime.embedded_daemon.as_ref();
        drop(runtime);
    }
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
        let entry_effort = config.gen_params.reasoning_effort.clone();
        Self {
            provider,
            config,
            live_settings,
            session_effort_override: None,
            entry_effort,
        }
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
    let roots = vec![primary.to_path_buf()];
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
        roots: roots.clone(),
        current_roots: Arc::new(yi_agent_tools::StaticSideRoots::new(roots)),
        attachments: Default::default(),
        revision,
        generation: 1,
        provider_gate: bindings.provider_gate,
        // 快照要读的权威缓存:与 `snapshot()` 里「读缓存盖掉 config」同一份。
        effective_config: Some(bindings.effective_config),
    };
    update.commit(source);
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
/// 首帧的 `publish_side_source`）会得到「父会话还没有可继承的历史」——明明刚
/// resume 了一整个会话。传真实 `Arc` 让这条窗口消失,而不是靠「用户不会那么快」。
fn side_source_snapshot_with_session(
    agent_config: &yi_agent_core::AgentConfig,
    provider: Arc<dyn Provider>,
    primary: std::path::PathBuf,
    session: Arc<std::sync::Mutex<yi_agent_core::Session>>,
) -> yi_agent_runtime::side_conversation::EffectiveSideSource {
    let roots = vec![primary.clone()];
    yi_agent_runtime::side_conversation::EffectiveSideSource {
        session,
        provider,
        // 父的 config 是**主会话**的:它的 prompt 里写着"你负责推进这个任务"。
        // 原样交给旁支,模型就会接着干父任务。`side_agent_config` 在末尾追加
        // 只读策略,与 app-server 路径的 `resolve_side_prompt` 得到同一形状。
        config: yi_agent_core::side_agent_config(agent_config),
        primary: primary.clone(),
        roots: roots.clone(),
        current_roots: Arc::new(yi_agent_tools::StaticSideRoots::new(roots)),
        attachments: Default::default(),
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
    live_settings: Option<yi_agent_core::live_settings::SharedSettingsSource>,
    // `/config` 要展示**当前**有效值与来源，所以这里需要绑定本身，而不是
    // 只有 agent 用的窄 source。
    settings_binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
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
        let (runtime_choice_tx, mut runtime_choice_rx) =
            mpsc::channel::<crate::tui::subagents::RuntimeStartupChoice>(1);
        let runtime_detach = Arc::new(std::sync::Mutex::new(None::<(
            std::path::PathBuf,
            crate::tui::subagents::AttachedRoot,
        )>));
        // The TUI is one frontend for the whole session: every thread it opens
        // shares this lease, and the lease is released once, on exit.
        let frontend_lease = Arc::new(std::sync::Mutex::new(
            None::<crate::frontend_lease::FrontendLeaseHandle>,
        ));
        let is_running = Arc::new(AtomicBool::new(false));

        // `always` reuses the existing attach path by pre-seeding the choice the
        // driver would otherwise wait for. Capacity is 1 and nothing has been
        // sent yet, so `try_send` cannot fail here.
        let runtime_intent = startup_intent_for(&workdir);
        if matches!(
            runtime_intent,
            Some(crate::tui::subagents::RuntimeStartupIntent::AutoStart)
        ) {
            let _ = runtime_choice_tx
                .try_send(crate::tui::subagents::RuntimeStartupChoice::Start);
        }

        enum DriverInput {
            Prompt(Option<String>),
            Control(Option<DriverControl>),
            RuntimeChoice(Option<crate::tui::subagents::RuntimeStartupChoice>),
        }

        // Spawn agent driver task (stays on the async runtime)
        let provider_clone = Arc::clone(&provider);
        let mut current_tools = Arc::clone(&tools);
        let mut current_checker = Arc::clone(&checker);
        let config_clone = agent_config.clone();
        let is_running_clone = Arc::clone(&is_running);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));
        // The live provider + the agent config every rebuild is built from,
        // bundled so a switch can never update one without the other. `SetModel`
        // swaps both (new provider, new model, new entry-default effort),
        // `SetReasoningEffort` only the override, so the two switches compose: a
        // later `/model` cannot resurrect an earlier model's effort, nor clobber
        // a `/effort` switch (Task 8 review R1).
        let mut live = LiveRebuild::with_live_settings(
            Arc::clone(&provider),
            agent_config.clone(),
            live_settings.clone(),
        );
        let rebuild_decision_rx = Arc::clone(&decision_rx);
        let runtime_detach_for_driver = Arc::clone(&runtime_detach);
        let frontend_lease_for_driver = Arc::clone(&frontend_lease);
        let mcp_for_driver = Arc::clone(&mcp);
        let mcp_for_teardown = Arc::clone(&mcp);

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
        let runtime_preference = match crate::tui::runtime_prefs::load(&snapshot_workdir) {
            crate::tui::runtime_prefs::RuntimePreference::Ask => "ask",
            crate::tui::runtime_prefs::RuntimePreference::Always => "always",
            crate::tui::runtime_prefs::RuntimePreference::Never => "never",
        };

        let tui_config = crate::tui::slash::TuiConfigSnapshot {
            provider: config.provider.clone(),
            model_injected: config.model_injected,
            workdir: snapshot_workdir.clone(),
            sandbox: config.sandbox.as_str().to_string(),
            yolo: config.yolo,
            max_turns: config.max_turns,
            compact_threshold: config.compact_threshold,
            mcp_master: mcp.master(),
            runtime_preference: runtime_preference.to_string(),
            runtime_preference_path: crate::tui::runtime_prefs::preferences_path(&snapshot_workdir),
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
        };

        // 会话存储：resume/fork 用调用方已打开的那份（它已持锁），
        // 否则现建一个新会话。建失败不阻断 TUI——只是这次会话不落盘，
        // 用户仍能对话。
        let (initial_messages, initial_usage, startup_prompt, seeded_store, replay_cells) =
            match seed {
                Some(seed) => {
                    // 回放要用落盘的 items，不是种进 session 的 messages：
                    // 前者是用户可见的条目，后者是发给 provider 的转录。
                    let cells = seed
                        .store
                        .load_for_replay()
                        .map(|loaded| {
                            let mut cells = crate::tui::replay::items_to_cells(&loaded.items);
                            if loaded.pending_turn {
                                cells.push(crate::tui::cell::HistoryCell::Separator {
                                    label: Some("上一轮已中断".into()),
                                });
                            }
                            cells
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
                    let model = agent_config.model.clone();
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
        let side_pool = Arc::new(yi_agent_tools::SideBlockingPool::new(8, 2, 8, 2));
        let mut side_commands_tx_for_driver = None;
        let mut side_commands_tx_for_tui_exit: Option<
            tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>,
        > = None;
        let mut side_driver_join_for_exit: Option<tokio::task::JoinHandle<()>> = None;
        // 旁问是实验功能：关掉时不建 resources、不 spawn driver，直接走既有的
        // `disabled()` 降级路径。这条路径本来就在 resources 初始化失败时使用，
        // 所以 TUI 各处（`side_capable` 的所有分支）都已按能力缺失处理过。
        //
        // 判定必须在**构造 resources 之前**：`SideHostResources::new` 会建宿主
        // 目录并取文件锁，关掉的构建不该留下这些副作用。
        let side_enabled =
            yi_agent_flags::is_enabled(yi_agent_flags::registry::SIDE_CONVERSATION_FLAG);
        let side_resources = if side_enabled {
            let side_instance_home = crate::side_driver::side_host_root(&snapshot_workdir);
            yi_agent_runtime::side_conversation::SideHostResources::new(
                side_instance_home,
                Arc::clone(&side_pool),
            )
            .map(Some)
        } else {
            Ok(None)
        };
        let (side_publisher, side_runtime) = match side_resources {
            Ok(Some(resources)) => {
                let publisher = Arc::new(yi_agent_runtime::side_conversation::SideSourcePublisher::new(
                    side_startup_source(
                        &agent_config,
                        Arc::clone(&provider),
                        snapshot_workdir.clone(),
                        &initial_messages,
                        initial_usage,
                    ),
                ));
                let handles = crate::side_driver::spawn_side_driver(
                    Arc::clone(&publisher),
                    resources,
                );
                side_commands_tx_for_driver = Some(handles.commands.clone());
                side_commands_tx_for_tui_exit = Some(handles.commands.clone());
                side_driver_join_for_exit = Some(handles.join);
                (
                    Some(publisher),
                    crate::tui::app::SideRuntime::new(handles.commands, handles.events),
                )
            }
            // 开关关掉（`Ok(None)`）：静默降级，这是正常路径而不是故障。
            Ok(None) => (None, crate::tui::app::SideRuntime::disabled()),
            Err(error) => {
                // 旁支不可用不该阻止主 TUI 启动:能力缺失会由 `/side` 明确告知。
                tracing::warn!(%error, "side conversations unavailable; continuing without them");
                (None, crate::tui::app::SideRuntime::disabled())
            }
        };


        // resume/fork 带进来的提示词：预置进输入队列，driver 一启动就会
        // 把它当成第一条 prompt。容量 16 且尚未消费任何一条，try_send 不会失败。
        if let Some(text) = startup_prompt {
            let _ = input_tx.try_send(text);
        }

        let driver_workdir = snapshot_workdir.clone();
        // The driver learns this session's owner mid-flight (on runtime attach) and
        // must be able to upgrade the shared process manager from inside the spawned
        // task. A clone of the same `Arc` is what makes that upgrade visible to the
        // TUI's process tools, which hold their own clone.
        let process_manager_for_driver = Arc::clone(&process_manager);
        let side_publisher_for_driver = side_publisher.as_ref().cloned();
        // 主 driver 也需要一个命令端:clear 前要建立父变更屏障。
        let side_commands_for_driver = side_publisher.as_ref().and(side_commands_tx_for_driver);
        let driver = tokio::spawn(async move {
            let mut root_activated = false;
            let mut lease_lost_reported = false;
            // The foreground driver for this conversation, once the runtime has
            // authorized one. `None` is the honest state for an embedded runtime, a
            // build without the contract, or a guardian that refused -- in all three
            // the turn simply runs with legacy semantics.
            let mut foreground: Option<yi_agent_subagent::foreground::ForegroundTurn> = None;
            // Kept apart from `current_runtime` because the driver holds it across
            // turns and must not be rebuilt when the agent is.
            let mut foreground_root: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>> = None;
            // One lease for this process, not one per conversation: the control channel
            // accounts for *clients*, and a lease per thread would look like several
            // frontends and keep the runtime alive after the window closed.
            let foreground_host = std::sync::Arc::new(std::sync::Mutex::new(
                None::<yi_agent_subagent::foreground::ForegroundHost>,
            ));
            let mut current_runtime: Option<TuiRuntimeSession> = None;
            // Per-turn delegation for this conversation.
            //
            // Its root is the *conversation's* container (`thread:<id>`), not the
            // project root the TUI attached for display: a turn's fence and the
            // parent a spawn is written under have to be the same task, or the
            // daemon refuses the write as `authority_denied`.
            //
            // Re-decided every turn on purpose: activation is a once-per-conversation
            // fact about the runtime, while delegation is a fact about *this* turn.
            // Nothing is inherited, so a turn that could not prepare cannot leave a
            // hook for the next one.
            let mut delegation: Option<
                std::sync::Arc<std::sync::Mutex<yi_agent_subagent::delegation::ThreadDelegation>>,
            > = None;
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
            let mut initial = yi_agent_core::Session::from_messages(initial_messages.clone());
            seed_session_usage(&mut initial, initial_usage);
            let session_handle = Arc::new(std::sync::Mutex::new(initial));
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

            loop {
                // Wait for user input, runtime startup choice, or a control command.
                let input = tokio::select! {
                    biased;
                    cmd = control_rx.recv() => DriverInput::Control(cmd),
                    choice = runtime_choice_rx.recv() => DriverInput::RuntimeChoice(choice),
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
                        DriverControl::RecoverRoot(action) => {
                            // Recovery runs here, in the task that holds the lease and
                            // the binding fence. The slash handler cannot: it is
                            // synchronous and sees neither, so a recovery it attempted
                            // would have to invent the fence -- which is exactly the
                            // caller-supplied id this design refuses.
                            let outcome = match (foreground_host.lock(), foreground.as_ref()) {
                                (Ok(host), Some(turn)) => match host.as_ref() {
                                    Some(host) => host
                                        .recover(&turn.binding().fence, &action)
                                        .map_err(|error| error.to_string()),
                                    None => Err(
                                        "this runtime serves no foreground contract for this conversation"
                                            .to_string(),
                                    ),
                                },
                                // No open turn means nothing is known to be current:
                                // a fence built from a guess would describe an attempt
                                // nobody verified, and the daemon would refuse it
                                // anyway. Say so instead of asking.
                                _ => Err(
                                    "no foreground binding is open for this conversation; start a turn first"
                                        .to_string(),
                                ),
                            };
                            let text = describe_recovery(&action, outcome);
                            if let Some(hint) = text {
                                let _ = agent_tx
                                    .send(yi_agent_core::AgentEvent::Notice {
                                        level: yi_agent_core::NoticeLevel::Info,
                                        text: hint,
                                    })
                                    .await;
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

                if let DriverInput::RuntimeChoice(choice) = input {
                    match choice {
                        Some(crate::tui::subagents::RuntimeStartupChoice::Start) => {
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
                                        managed,
                                    } = *attached;
                                    // Captured before the fields are consumed by the
                                    // tooling rebuild below: the foreground root needs
                                    // the same socket and root triple the tools were
                                    // handed.
                                    let socket_path_for_foreground = socket_path.clone();
                                    let attached_root_for_foreground = attached_root.clone();
                                    let runtime_workdir_for_foreground =
                                        attached_root.workspace.path.clone();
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
                                    // A managed session already holds its lease, its root
                                    // authority and its spawn channel: they were taken in
                                    // order by `attach_managed_tui_runtime`, *before* any
                                    // root was attached. Registering here would be a second
                                    // frontend for one process, and asking for a channel
                                    // again would open one the start did not gate on -- so
                                    // the managed arm reuses what the start proved.
                                    //
                                    // The embedded arm keeps its historical shape: no
                                    // guardian answers, so `register` reports `None` and the
                                    // tools spawn directly, which is correct when this
                                    // process owns the daemon.
                                    let (lease_handle, managed_owner) = match &managed {
                                        Some(start) => (
                                            Some(start.admitted.lease.clone()),
                                            Some(start.owner.clone()),
                                        ),
                                        None => {
                                            let lease = crate::frontend_lease::FrontendLeaseHandle::register(
                                                &runtime_directory_for(&runtime_workdir),
                                                yi_agent_lifecycle::types::ClientKind::Tui,
                                                crate::frontend_lease::new_client_run_id("tui"),
                                            )
                                            .ok()
                                            .flatten();
                                            let owner = lease
                                                .as_ref()
                                                .and_then(|lease| lease.managed_owner());
                                            (lease, owner)
                                        }
                                    };
                                    // The process manager is upgraded only after the
                                    // rebuild succeeds (see below). Upgrading it here
                                    // would leave it owned by a lease this arm may
                                    // still have to release, and a released lease
                                    // refuses every later channel -- so the tools
                                    // would fail one by one, minutes later.
                                    let managed_for_process = managed_owner.clone();
                                    let mut next_registry = build_tui_root_tools(
                                        &base_registry,
                                        &config,
                                        socket_path.clone(),
                                        &attached_root,
                                        caller_for_attach.clone(),
                                        &mcp_for_driver,
                                        managed.as_deref(),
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
                                            // The process tools were registered at
                                            // startup, before this session had an
                                            // owner. Upgrade the *same* manager so
                                            // later `process_start` calls belong to
                                            // this frontend too; rebuilding it would
                                            // drop the handles to anything already
                                            // running.
                                            if let Some((policy, spawner)) = managed_for_process
                                            {
                                                process_manager_for_driver
                                                    .adopt_managed(policy, spawner);
                                            }
                                            // The lease was taken above, before the
                                            // tools were built; hand it to the driver
                                            // now that the rebuild succeeded. A
                                            // runtime with a guardian counts this
                                            // process as a frontend, and without the
                                            // lease its work would be reclaimed as
                                            // abandoned after 30 s of tool calls.
                                            if let Some(lease) = lease_handle {
                                                *frontend_lease_for_driver
                                                    .lock()
                                                    .expect("frontend lease mutex poisoned") =
                                                    Some(lease);
                                            }
                                            // On the managed path the root was built from
                                            // the authorization the start already holds, so
                                            // the foreground driver binds on that authority
                                            // rather than asking for a second one. The
                                            // embedded path keeps building a root from the
                                            // attached handle, exactly as before.
                                            let managed_root =
                                                managed.as_ref().map(|start| {
                                                    Arc::clone(&start.root)
                                                });
                                            current_runtime =
                                                Some(TuiRuntimeSession::Attached(Box::new(
                                                    AttachedTuiRuntime {
                                                        socket_path,
                                                        attached_root,
                                                        embedded_daemon,
                                                        supervisor,
                                                        managed,
                                                    },
                                                )));
                                            root_activated = false;
                                            // A managed start already built this
                                            // conversation's root from the authority it
                                            // obtained, so use that one: rebuilding it here
                                            // would attach the same conversation twice.
                                            foreground_root = Some(match managed_root {
                                                Some(root) => root,
                                                // Embedded: the runtime is attached, so
                                                // this conversation now has a root a host
                                                // could drive. Whether it *may* is the
                                                // guardian's answer, asked on the first
                                                // turn (the authorization carries the
                                                // objective's operation, which does not
                                                // exist yet).
                                                None => build_tui_foreground_root(
                                                    &runtime_workdir_for_foreground,
                                                    socket_path_for_foreground.clone(),
                                                    attached_root_for_foreground.clone(),
                                                    session_store_for_driver
                                                        .as_ref()
                                                        .map(|store| store.thread_id()),
                                                ),
                                            });
                                            foreground = None;
                                        }
                                        Err(error) => {
                                            // The rebuild failed, so nothing here
                                            // holds a managed owner. Give the lease
                                            // back rather than dropping it: a
                                            // dropped lease stops renewing, and the
                                            // guardian would then reclaim work for a
                                            // frontend that is still running. Off the
                                            // driver task so a slow guardian cannot
                                            // stall the UI.
                                            if let Some(lease) = lease_handle {
                                                tokio::task::spawn_blocking(move || {
                                                    let _ = lease.release();
                                                });
                                            }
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
                        }
                        Some(crate::tui::subagents::RuntimeStartupChoice::ContinueWithoutDelegation) => {
                            tracing::info!("TUI subagent runtime disabled by user choice");
                        }
                        None => break,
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

                // Foreground activity is opened for this turn before any work runs,
                // and closed on every exit path below. A failure here is a diagnostic,
                // never a reason to abort: activity describes the conversation, it does
                // not control it.
                if let Some(root) = foreground_root.as_ref() {
                    let mut host_slot = foreground_host
                        .lock()
                        .expect("foreground host mutex poisoned");
                    if host_slot.is_none() {
                        // A managed start already holds the one lease this process may
                        // have. Registering a second `tui-foreground` client here would
                        // make the guardian count one terminal twice, and its reclaim
                        // would then target work the other lease still owns; so the
                        // managed arm drives the foreground on the startup lease.
                        //
                        // A missing lease is normal on the embedded path and means the
                        // conversation keeps legacy semantics.
                        let managed_lease = match current_runtime.as_ref() {
                            Some(TuiRuntimeSession::Attached(attached)) => attached
                                .managed
                                .as_ref()
                                .map(|start| start.admitted.lease.shared()),
                            _ => None,
                        };
                        match managed_lease {
                            Some(lease) => {
                                *host_slot = Some(
                                    yi_agent_subagent::foreground::ForegroundHost::from_lease(lease),
                                );
                            }
                            None => {
                                if let Ok(Some(host)) = yi_agent_subagent::foreground::ForegroundHost::connect(
                                    &runtime_directory_for(&driver_workdir),
                                    yi_agent_lifecycle::types::ClientKind::Tui,
                                    crate::frontend_lease::new_client_run_id("tui-foreground"),
                                ) {
                                    *host_slot = Some(host);
                                }
                            }
                        }
                    }
                    if let Some(host) = host_slot.as_ref() {
                        let turn_id = format!("tui-turn-{}", uuid::Uuid::new_v4());
                        match host.begin(root, &format!("tui-bind-{}", std::process::id()), &turn_id)
                        {
                            Ok(Some(turn)) => foreground = Some(turn),
                            Ok(None) => foreground = None,
                            Err(cause) => {
                                tracing::warn!(%cause, "foreground activity unavailable");
                                foreground = None;
                            }
                        }
                    }
                }

                // Delegation for this turn, decided here and only here.
                //
                // Order matters: prepare the container binding, open the turn, and
                // only then hand the tools back a capability. A turn that could not
                // prepare still runs (the conversation must stay usable) but ends up
                // with *no* delegation tools -- the legacy instances installed at
                // attach time are stripped either way, so nothing keeps answering
                // `spawn_agent` after its own turn closed.
                let turn_id_for_delegation = format!("tui-turn-{}", uuid::Uuid::new_v4());
                // 本回合的 slot 也从这一块里带出来：它要活到收尾，`close_local`
                // 之后这一回合的工具不再借共享驱动开新回合。
                // 本回合的 slot 是唯一的能力凭证：turn 与执行身份都是它的私有状态，
                // 收尾从它取，宿主不再并行维护一份。
                let (tool_registry, delegation_failure, mut delegation_slot) = {
                    let mut registry = (*current_tools).clone();
                    let prepared = match foreground_root.as_ref() {
                        Some(root) => {
                            // The store owns where this credential lives: a fork
                            // copies the transcripts root, so the secret must sit
                            // outside it and only this one place may decide that.
                            let identity_directory = session_store_for_driver
                                .as_ref()
                                .map(|store| store.session_identity_directory())
                                .unwrap_or_else(|| driver_workdir.join(".session-identities"));
                            prepare_tui_turn_delegation(
                                Arc::clone(root),
                                &mut delegation,
                                &identity_directory,
                                &turn_id_for_delegation,
                                // Asked once: it is a property of the host's lease, not
                                // of the turn. A refusal is recorded verbatim and later
                                // turns report it instead of quietly falling back to the
                                // secret.
                                || {
                                    let slot = foreground_host.lock().ok()?;
                                    let host = slot.as_ref()?;
                                    host.authority(
                                        root,
                                        &format!("tui-delegation:{}", std::process::id()),
                                    )
                                    .ok()
                                },
                            )
                        }
                        // No root or no store: this conversation cannot delegate. The
                        // tools are still stripped below, so nothing keeps answering
                        // `spawn_agent` from a stale assembly.
                        _ => yi_agent_subagent::delegation::PreparedTurn::NotReady(
                            yi_agent_subagent::delegation::DelegationFailure::Unavailable(
                                "this conversation has no delegation root".to_string(),
                            ),
                        ),
                    };
                    let caller = caller_for_attach.clone();
                    caller.bind(agent.session_handle());
                    let delegation_controller = yi_agent_tools::SandboxController::new(
                        yi_agent_core::autonomy::YoloSwitch::new(config.yolo),
                        config.sandbox,
                        config.sandbox_promotable,
                    );
                    // 本回合的 slot：驱动跨回合，slot 不跨。准备失败只是把 slot
                    // 留空，工具照样装——能不能派由 daemon 在每次写入时判定。
                    let slot = delegation.as_ref().map(|shared| {
                        std::sync::Arc::new(yi_agent_subagent::turn_slot::TurnSlot::new(
                            std::sync::Arc::clone(shared),
                            turn_id_for_delegation.clone(),
                        ))
                    });
                    // 不额外留 `(turn, execution)`：turn 与执行身份都是 slot 的私有
                    // 状态，收尾统一经 `slot.finish` / `slot.execution()` 取。
                    let failure = match slot.as_ref() {
                        Some(slot) => yi_agent_subagent::delegation::install_turn_tools(
                            &mut registry,
                            std::sync::Arc::clone(slot),
                            prepared,
                            delegation_controller,
                            session_store_for_driver
                                .as_ref()
                                .map(|store| store.thread_id().to_string()),
                            caller,
                        ),
                        None => {
                            // 没有驱动就没有 slot，不能凭空造一个。但装配期注册的
                            // 旧实例仍要摘掉：它们不带回合，只会在 daemon 那边被
                            // 拒，留下它们就还是「工具在、但永远失败」的旧形状。
                            yi_agent_subagent::delegation::strip_turn_tools(&mut registry, &prepared)
                        }
                    };
                    (registry, failure, slot)
                };
                if let Some(failure) = &delegation_failure {
                    // A visible fact, not a silent gap: the model may still try to
                    // delegate, so the reason is what tells the user why it cannot.
                    tracing::warn!(
                        code = %failure.code(),
                        reason = %failure.reason(),
                        "delegation unavailable for this turn"
                    );
                    let _ = agent_tx
                        .send(yi_agent_core::AgentEvent::Notice {
                            level: yi_agent_core::NoticeLevel::Warn,
                            text: format!("本轮无法委派子 agent: {}", failure.reason()),
                        })
                        .await;
                }
                agent.set_tools_for_next_run(std::sync::Arc::new(tool_registry));

                // The process groups already alive when this turn starts. Anything
                // this turn adds and still leaves running at exit is *not* proven
                // stopped, and the daemon must be told so.
                let processes_at_start: Vec<String> = process_manager_for_driver
                    .list()
                    .into_iter()
                    .map(|process| process.process_id)
                    .collect();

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
                // 必须在 `agent.run` 之前取：run 内部会 push 本轮 user message，
                // 取晚了基线含它，net 恒少 1。
                let base_len = agent
                    .session_handle()
                    .lock()
                    .map(|s| s.messages().len())
                    .unwrap_or(0);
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
                                    // **必须同样翻译**：取消轮也要落盘（只是会被下面的
                                    // 裁剪截短），否则 Ctrl+C 那轮永久丢失。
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
                                        Some(handle) => handle.interject(text.clone(), None),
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
                // 的那一轮静默丢失。stream 结束即落盘，是否截短由下面的 net 决定。
                if let Some(store) = session_store_for_driver.as_ref() {
                    let messages = agent
                        .session_handle()
                        .lock()
                        .map(|s| s.messages().to_vec())
                        .unwrap_or_default();

                    if let Some((items, usage, usage_total)) =
                        turn_log.finish(&prompt_for_log, &messages, base_len, true)
                    {
                        if let Err(e) = store.append_turn(&items, &messages, usage, usage_total) {
                            eprintln!("[yi-agent] 落盘失败（对话继续）: {e}");
                        }
                        if let Err(e) = store.touch(&prompt_for_log) {
                            eprintln!("[yi-agent] 更新 meta 失败: {e}");
                        }
                    }
                }
                // Close the turn on every path -- success, provider error and
                // cancellation all reach here, which is why this is not inside any one
                // of them. A turn left open would make the next one look like a second
                // statement about a turn that never ended.
                if let Some(mut turn) = foreground.take() {
                    turn.finish();
                }
                // Retirement runs on every path, and the order inside it is the point:
                //
                // 1. the turn closes **locally first**, so a tool that outlived the run
                //    cannot write even if the daemon never answers;
                // 2. the execution is retired with evidence this driver actually
                //    observed -- the run was joined, and the process groups it started
                //    are gone.
                //
                // A `false` is not papered over: the daemon then keeps the execution
                // unsettled and refuses the next driver, which is the correct answer
                // for "a process may still be writing".
                // 先本地封回合：从这里起，这一回合的工具不再发出任何写入。
                if let Some(slot) = delegation_slot.take() {
                    slot.close_local();
                    if let Some(shared) = delegation.as_ref() {
                        let joined = match run_control.as_mut() {
                            Some(control) => control
                                .stop_and_join(std::time::Duration::from_secs(2))
                                .await
                                .is_ok(),
                            // The run never started, so no control exists and no join
                            // can be claimed: `true` would describe a task that was
                            // never made.
                            None => false,
                        };
                        let tools_stopped = process_manager_for_driver
                            .list()
                            .iter()
                            .all(|process| {
                                if processes_at_start.contains(&process.process_id) {
                                    return true;
                                }
                                matches!(
                                    process.status,
                                    yi_agent_tools::ProcessStatus::Exited { .. }
                                        | yi_agent_tools::ProcessStatus::Killed
                                        | yi_agent_tools::ProcessStatus::FailedToStart { .. }
                                )
                            });
                        // 锁只包住这几步同步调用，`guard` 在下面那个 `.await` 之前
                        // 就已经释放（块表达式只交出一个 `Result`）。执行身份从
                        // slot 取，与 `finish` 看的是同一个 turn。
                        let stopped = {
                            let mut guard = shared
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let execution = slot.execution();
                            slot.finish(&mut guard);
                            match execution {
                                Some(execution) => {
                                    guard.record_stopped(&execution, joined, tools_stopped).err()
                                }
                                None => None,
                            }
                        };
                        if let Some(error) = stopped {
                            // Never silent: an unrecorded stop is the difference
                            // between "the next turn works" and "the next turn is
                            // refused as StopUnproven".
                            tracing::warn!(
                                turn_id = %slot.turn_id(),
                                %error,
                                "the turn closed but its execution stop was not recorded"
                            );
                            let _ = agent_tx
                                .send(yi_agent_core::AgentEvent::Notice {
                                    level: yi_agent_core::NoticeLevel::Warn,
                                    text: format!(
                                        "本轮已结束，但停止状态未能上报给 daemon: {error}"
                                    ),
                                })
                                .await;
                        }
                    }
                }
                is_running_clone.store(false, std::sync::atomic::Ordering::SeqCst);

                // If the runtime stopped counting this session as present, say so
                // once. The user is otherwise staring at a working UI while the
                // guardian is on its way to reclaiming this client's work, and the
                // first symptom would be a task that quietly vanished.
                let lost_client = frontend_lease_for_driver
                    .lock()
                    .expect("frontend lease mutex poisoned")
                    .as_ref()
                    .filter(|lease| lease.is_lost())
                    .map(|lease| lease.client_run_id().to_string());
                if let Some(client_run_id) = lost_client.filter(|_| !lease_lost_reported) {
                    lease_lost_reported = true;
                    tracing::warn!(%client_run_id, "frontend lease lost");
                    let _ = agent_tx
                        .send(yi_agent_core::AgentEvent::Notice {
                            level: yi_agent_core::NoticeLevel::Warn,
                            text: "运行时不再把本会话视为在线，其工作可能已被回收"
                                .to_string(),
                        })
                        .await;
                }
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
            crate::tui::app::run_tui(
                agent_rx,
                input_tx,
                interrupt_tx,
                kill_tx,
                control_tx,
                decision_tx,
                is_running,
                agent_config.model.clone(),
                runtime_intent,
                // The driver's `RuntimeChoice(None) => break` means this sender
                // must outlive the session: dropping it would end the run.
                Some(runtime_choice_tx),
                process_manager,
                workdir.clone(),
                mcp,
                tui_config,
                // 读一次模型清单供 TUI 的 `/model` 显示（机器级全局文件）；
                // 无文件即空清单，行为与今天一致。
                yi_agent_runtime::models::load_catalog(),
                replay_cells,
                side_runtime,
            )
        });

        let result = match tui_handle.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(anyhow::Error::from(e)),
            Err(e) => Err(anyhow::Error::from(e)),
        };

        // 退出顺序是硬约束:**先**让旁支调度停下并 join,再做 TUI/reactor 收尾。
        // 旁支持有真实 owner（资源槽、blocking 工作、provider 流）,如果让它
        // 比主循环活得更久,进程退出时那些资源会被直接丢弃,而不是被释放。
        let mut exit_coordinator = match (side_commands_tx_for_tui_exit, side_driver_join_for_exit) {
            (Some(commands), Some(join)) => {
                crate::tui::side::TuiExitCoordinator::new(Some(commands), Some(join))
            }
            _ => crate::tui::side::TuiExitCoordinator::disabled(),
        };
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

        // Leaving is explicit, and it happens after the detach: the root is closed
        // first so the reclaim that follows has nothing of ours left to interrupt.
        // A `None` result means the answer did not arrive -- the work may still be
        // stopping, and saying otherwise would be a claim nobody verified.
        if let Some(lease) = frontend_lease
            .lock()
            .expect("frontend lease mutex poisoned")
            .take()
        {
            match lease.release() {
                Some(result) if !result.stopped => {
                    tracing::warn!(
                        failures = ?result.failures,
                        "some work had not stopped when this session left"
                    );
                }
                _ => {}
            }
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
    /// Run one foreground-root recovery action on this host's own lease.
    ///
    /// Carried over the control channel rather than executed by the dispatch itself
    /// because the lease and the binding fence live inside this driver task: a
    /// synchronous slash handler can reach neither, and a recovery it ran would have
    /// to invent one. The token is not accepted from the slash command line for the
    /// same reason it never enters argv -- shell history and transcripts keep it.
    RecoverRoot(yi_agent_subagent::foreground::RecoveryAction),
}

/// Renders one recovery outcome for the transcript line.
///
/// Only `Committed` reads as success. `Preparing`, `Blocked` and `NeedsPreview` are
/// explicitly *not* it: reporting "recovered" for a blocked preparation would tell the
/// user work had been repaired while the daemon still refuses to confirm it.
///
/// The wording never carries a token or a capability. The preview's token is held in
/// the confirming component's memory; a transcript line that echoed it would put a
/// secret into the log the user later shares.
fn describe_recovery(
    action: &yi_agent_subagent::foreground::RecoveryAction,
    outcome: Result<yi_agent_subagent::foreground::RecoveryOutcome, String>,
) -> Option<String> {
    use yi_agent_lifecycle::foreground::RecoveryOperationStatus;
    use yi_agent_subagent::foreground::{RecoveryAction, RecoveryOutcome};

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(reason) => return Some(format!("恢复请求未完成：{reason}")),
    };
    Some(match (action, outcome) {
        (RecoveryAction::Inspect, RecoveryOutcome::Impact(impact)) => {
            let blocked = if impact.blocked_execution_ids.is_empty() {
                "无".to_string()
            } else {
                impact.blocked_execution_ids.join("、")
            };
            format!(
                "恢复影响（{root}/{attempt}）：原因 {reason}；将停止 {} 个执行；未能证明停止：{blocked}。确认前不会停止任何工作。",
                impact.stopped_execution_ids.len(),
                root = impact.root.root_id,
                attempt = impact.root.attempt_id,
                reason = impact.reason,
            )
        }
        (RecoveryAction::Prepare { operation_id }, RecoveryOutcome::Status(status))
        | (RecoveryAction::Confirm { operation_id }, RecoveryOutcome::Status(status)) => {
            match status {
                RecoveryOperationStatus::Preparing => {
                    format!("恢复 {operation_id} 正在停止旧执行…")
                }
                RecoveryOperationStatus::NeedsPreview => {
                    format!("恢复 {operation_id}：运行时已重启，需要重新准备（停止事实仍保留）")
                }
                RecoveryOperationStatus::Blocked(impact) => format!(
                    "恢复 {operation_id} 无法确认：仍有执行未能证明停止（{}）",
                    impact.blocked_execution_ids.join("、")
                ),
                RecoveryOperationStatus::Ready(preview) => format!(
                    "恢复 {operation_id} 已准备就绪：旧执行已停止，可用 `/recover-root confirm {operation_id}` 确认；有效期至 {}",
                    preview.expires_at.as_deref().unwrap_or("未给出")
                ),
                RecoveryOperationStatus::Committed(result) => format!(
                    "已完成恢复：{operation_id}，新 attempt {}",
                    result.successor.attempt_id
                ),
            }
        }
        (RecoveryAction::Operation { operation_id }, RecoveryOutcome::Operation(status)) => {
            match status {
                None => format!("运行时没有恢复操作 {operation_id} 的记录"),
                Some(status) => describe_recovery(
                    &RecoveryAction::Prepare {
                        operation_id: operation_id.clone(),
                    },
                    Ok(RecoveryOutcome::Status(status)),
                )
                .unwrap_or_default(),
            }
        }
        // The action and the answer are produced together by one call, so a mismatch
        // is a programming error rather than something a user can reach.
        _ => "恢复请求与结果类型不匹配".to_string(),
    })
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

    /// The managed-frontend list is a product decision, so it is pinned here.
    ///
    /// Two failures are worth preventing, and they are opposite:
    ///
    /// * a shipped frontend (TUI, headless `run`, the shell's stdio sidecar) that
    ///   forgot to declare itself would fall back to an embedded runtime, which has
    ///   no guardian to authorize a root -- the original bug this contract fixes;
    /// * a manual command (`daemon`, the helpers, a relay-only server) that acquired
    ///   the managed policy would be handed a guardian-owned runtime it never asked
    ///   for, and `yi-agent daemon status` would stop describing what it started.
    #[test]
    fn only_the_supported_frontends_declare_managed() {
        for (arguments, expected) in [
            // The TUI: no subcommand.
            (vec!["yi-agent"], true),
            (vec!["yi-agent", "run", "hi"], true),
            (vec!["yi-agent", "app-server", "--listen", "stdio://"], true),
            // Manual and internal entry points keep their own semantics.
            (vec!["yi-agent", "daemon", "status"], false),
            (vec!["yi-agent", "resident", "watch"], false),
            (vec!["yi-agent", "web"], false),
            (vec!["yi-agent", "agents"], false),
            (vec!["yi-agent", "completions", "zsh"], false),
            (vec!["yi-agent", "internal-runtime", "identity"], false),
            // A relay-only or ws server owns no local runtime: it forwards.
            (
                vec!["yi-agent", "app-server", "--listen", "ws://127.0.0.1:1"],
                false,
            ),
        ] {
            let cli = Cli::try_parse_from(&arguments)
                .unwrap_or_else(|error| panic!("{arguments:?} must parse: {error}"));
            assert_eq!(
                is_managed_frontend_entry(cli.command.as_ref()),
                expected,
                "{arguments:?} took the wrong side of the managed-frontend line"
            );
        }
    }

    /// TUI 每轮都换 turn，但不换 worker 身份。
    ///
    /// 两个层面必须分开：turn 是**回合**事实（这轮的写权限随本轮结束而失效），
    /// worker 是**会话**事实（一个会话只有一个容器，不该因为换了轮次就多出一个）。
    /// 把它们混在一起的旧写法只在 attach 时装一次工具，于是第二轮要么沿用上一轮
    /// 已关闭的 turn（写不进去），要么把同一会话注册成第二个 worker。
    ///
    /// 这条用例跑真实 daemon：两轮都准备成功、拿到的是**不同**的 turn、且执行
    /// 身份始终是本会话的容器任务、种类恒为 driver（不是 worker）。
    #[test]
    fn session_delegation_lifecycle_tui_entry_refreshes_turn_not_worker_identity() {
        let repo = tempfile::TempDir::new().unwrap();
        let runtime = tempfile::TempDir::new().unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .status()
            .expect("git init");
        std::process::Command::new("git")
            .args([
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=T",
                "commit",
                "--allow-empty",
                "-q",
                "-m",
                "init",
            ])
            .current_dir(repo.path())
            .status()
            .expect("git commit");

        let mut cfg = test_config();
        cfg.workdir = repo.path().to_path_buf();
        let models = repo.path().join("models.json");
        let attached = yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &models,
        )
        .expect("a clean git repo attaches");
        let root = build_tui_foreground_root(
            repo.path(),
            attached.socket_path.clone(),
            attached.attached_root.clone(),
            Some("thread-tui"),
        );

        let mut delegation: Option<
            std::sync::Arc<std::sync::Mutex<yi_agent_subagent::delegation::ThreadDelegation>>,
        > = None;
        let identities = repo.path().join(".session-identities");

        let first = prepare_tui_turn_delegation(
            Arc::clone(&root),
            &mut delegation,
            &identities,
            "tui-turn-1",
            || None,
        );
        let yi_agent_subagent::delegation::PreparedTurn::Ready {
            turn: first_turn,
            execution: first_execution,
        } = first
        else {
            panic!("the first TUI turn must prepare");
        };
        // 第二轮：同一个 driver、同一个容器，换的是 turn。
        let second = prepare_tui_turn_delegation(
            Arc::clone(&root),
            &mut delegation,
            &identities,
            "tui-turn-2",
            || None,
        );
        // A turn fences its writes against the **container** task, which is a
        // different task from the application root the host attached through.
        // Asserting they differ is what pins "acts as the container" rather than
        // "acts as whatever the attach handed back".
        let application_root = delegation
            .as_ref()
            .expect("the prepares built the driver")
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .root()
            .root_task_id()
            .expect("the application root is attached");
        match second {
            yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => {
                assert_ne!(
                    first_turn.context().turn_id,
                    turn.context().turn_id,
                    "each turn must carry its own turn id, not borrow the previous one"
                );
                assert_ne!(
                    first_execution.execution_id, execution.execution_id,
                    "each turn registers its own execution"
                );
                assert_eq!(
                    first_execution.task_id, execution.task_id,
                    "both turns belong to one container: the worker identity must not change"
                );
                assert_ne!(
                    execution.task_id, application_root,
                    "a turn must act as the conversation's container, not as the \
                     application root the attach minted"
                );
                assert_eq!(
                    execution.kind,
                    yi_agent_lifecycle::foreground::ExecutionKind::Driver,
                    "a foreground turn is a driver, never a worker"
                );
            }
            yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => {
                panic!("the second TUI turn must prepare: {failure:?}")
            }
        }
    }

    /// 启动时发布的旁支来源必须携带 resume 进来的真实历史。
    ///
    /// 这里用空 `Session` 会打开一个竞态窗口:driver 走到首帧 `publish_side_source`
    /// 之前，用户一进 TUI 敲 `/side` 就会收到「父会话还没有可继承的历史」，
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
        assert!(
            prompt.ends_with(yi_agent_core::SIDE_SYSTEM_POLICY),
            "the side policy still terminates the prompt: {prompt}"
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
        let resolve = ["models::resolve_effective(&config, &catalog", ", None)"].concat();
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
            "the catalog must be loaded before resolve_effective consumes it"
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

    /// `web` 入口也必须在 `yi_agent_web::serve` 之前迁移，否则 web 端读到的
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
        let serve_at = body
            .find("yi_agent_web::serve(")
            .expect("the web branch must serve");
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
            model_max_images: None,
            compact_user_budget_tokens: 8192,
            compact_tool_budget_tokens: 4096,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::WorkspaceWrite,
            sandbox_writable_roots: Vec::new(),
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: false,
            model_injected: false,
            notifications: true,
            notification_method: "auto".into(),
            notification_condition: "unfocused".into(),
            terminal_title: true,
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
            None,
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
        let response = yi_agent_store::ipc::IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::InvalidState,
            message: Some("worker startup failed: Git workspace error: parent worktree is dirty: /tmp/p — a coding root needs a clean checkout; commit or stash the changes first".into()),
        };

        let reason = runtime_attached_root_rejection(&response);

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
        let response = yi_agent_store::ipc::IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::Internal,
            message: None,
        };

        let reason = runtime_attached_root_rejection(&response);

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

    #[test]
    fn preference_maps_to_startup_intent() {
        use crate::tui::runtime_prefs::{RuntimePreference, save};
        use crate::tui::subagents::RuntimeStartupIntent;

        let dir = tempfile::TempDir::new().unwrap();

        save(dir.path(), RuntimePreference::Ask).unwrap();
        assert!(matches!(
            startup_intent_for(dir.path()),
            Some(RuntimeStartupIntent::Prompt)
        ));

        save(dir.path(), RuntimePreference::Always).unwrap();
        assert!(matches!(
            startup_intent_for(dir.path()),
            Some(RuntimeStartupIntent::AutoStart)
        ));

        save(dir.path(), RuntimePreference::Never).unwrap();
        assert!(matches!(
            startup_intent_for(dir.path()),
            Some(RuntimeStartupIntent::DisabledNotice { .. })
        ));
    }

    #[test]
    fn never_notice_is_chinese_and_points_at_the_command() {
        use crate::tui::runtime_prefs::{RuntimePreference, save};
        use crate::tui::subagents::RuntimeStartupIntent;

        let dir = tempfile::TempDir::new().unwrap();
        save(dir.path(), RuntimePreference::Never).unwrap();
        let Some(RuntimeStartupIntent::DisabledNotice { reason }) = startup_intent_for(dir.path())
        else {
            panic!("never must produce a disabled notice");
        };
        assert!(reason.contains("/runtime"), "reason: {reason}");
        assert!(reason.contains("已禁用"), "reason: {reason}");
    }

    #[test]
    fn reading_the_intent_does_not_create_the_preference_directory() {
        use crate::tui::runtime_prefs::preferences_path;
        use crate::tui::subagents::RuntimeStartupIntent;

        let dir = tempfile::TempDir::new().unwrap();
        // A project that never opted in has no `.yi-agent/`. Deriving the
        // startup intent must stay read-only: creating the directory would
        // dirty every project the user merely launched the TUI in.
        assert!(matches!(
            startup_intent_for(dir.path()),
            Some(RuntimeStartupIntent::Prompt)
        ));
        assert!(
            !preferences_path(dir.path()).exists(),
            "deriving the startup intent must not create .yi-agent/"
        );
    }
    // --- a wedged daemon must not survive a restart ---

    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};

    /// A stand-in for the daemon that wedged in the field: a live listener that
    /// answers ordinary requests with a bare `internal`, but whose `Stop` path
    /// still works (the real one's did -- `graceful_stop` uses in-memory state,
    /// while every other request opens a fresh repository connection first).
    ///
    /// It never touches a database, so the only thing under test is the client's
    /// decision to retire a wedged daemon and start a fresh one.
    struct InternalErrorDaemon {
        socket: PathBuf,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        non_status_requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        listener: Option<std::thread::JoinHandle<()>>,
    }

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
        let socket = yi_agent_lifecycle::scope::daemon_socket(&runtime_dir, &instance_home);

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

    #[test]
    fn resident_watch_parses_with_a_default_interval() {
        let cli = Cli::try_parse_from(["yi-agent", "resident", "watch"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Resident {
                action: ResidentAction::Watch { interval_secs: 30 }
            })
        ));
    }

    /// 旧别名 `boards` 已随看板面删除。这是个**有意的**破坏性变更：一台尚未
    /// 重装 launchd plist 的机器仍会跑 `boards watch`，它将在下次登录时解析
    /// 失败（直到重装值守）。现代替品是通用子命令 `resident watch`。
    #[test]
    fn the_legacy_boards_alias_is_gone() {
        assert!(
            Cli::try_parse_from(["yi-agent", "boards", "watch"]).is_err(),
            "the board-named alias must not come back"
        );
        // 通用子命令仍在，且是唯一入口。
        let cli = Cli::try_parse_from(["yi-agent", "resident", "watch"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Resident {
                action: ResidentAction::Watch { interval_secs: 30 }
            })
        ));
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
    /// The TUI's foreground root must keep the two things the guardian path needs.
    ///
    /// A fixed binding deliberately has no repair plan, so the runtime directory is the
    /// *only* thing that can tell a managed TUI where its guardian is. Dropping it
    /// would make a managed deployment behave like an embedded one, silently, with no
    /// error to notice -- which is exactly the kind of regression a test has to pin.
    #[test]
    fn tui_foreground_root_carries_its_runtime_directory_and_root_triple() {
        let workdir = std::path::Path::new("/tmp/tui-foreground-project");
        let socket = std::path::PathBuf::from("/tmp/tui-foreground-project/rt/runtime.sock");
        let root = build_tui_foreground_root(
            workdir,
            socket.clone(),
            crate::tui::subagents::AttachedRoot {
                session_id: "session-1".into(),
                task_id: "root-1".into(),
                capability: "cap-1".into(),
                workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                    lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                    repository_root: std::path::PathBuf::from("/tmp/tui-foreground-project"),
                    path: std::path::PathBuf::from("/tmp/tui-foreground-project"),
                    branch: String::new(),
                    parent_branch: String::new(),
                    base_commit: String::new(),
                },
            },
            None,
        );

        assert_eq!(
            root.thread_id(),
            "session-1",
            "the conversation, not the root task, is what keys a foreground root"
        );
        assert_eq!(
            root.root_task_id().as_deref(),
            Some("root-1"),
            "the already-attached root must be adopted, not re-minted"
        );
    }

    /// A conversation-keyed foreground root must key itself by the *conversation*.
    ///
    /// `AttachedRoot::session_id` is minted per attach, so adopting under it makes
    /// the conversation's container a different task from the root the host
    /// attached. The symptom is the reported bug: a turn fences its writes with one
    /// task and `spawn_agent` names the other, and the daemon refuses the spawn as
    /// `authority_denied` even though the conversation is open.
    #[test]
    fn tui_foreground_root_keys_itself_by_the_conversation() {
        let workdir = std::path::Path::new("/tmp/tui-conversation-project");
        let socket = std::path::PathBuf::from("/tmp/tui-conversation-project/rt/runtime.sock");
        let attached = || crate::tui::subagents::AttachedRoot {
            session_id: "session-minted-per-attach".into(),
            task_id: "root-1".into(),
            capability: "cap-1".into(),
            workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: std::path::PathBuf::from("/tmp/tui-conversation-project"),
                path: std::path::PathBuf::from("/tmp/tui-conversation-project"),
                branch: String::new(),
                parent_branch: String::new(),
                base_commit: String::new(),
            },
        };

        let keyed =
            build_tui_foreground_root(workdir, socket.clone(), attached(), Some("thread-42"));
        assert_eq!(
            keyed.thread_id(),
            "thread-42",
            "a conversation-keyed root must not fall back to the per-attach session id"
        );
        assert_eq!(
            keyed.root_task_id().as_deref(),
            Some("root-1"),
            "the attached root is still the task this conversation delegates from"
        );

        // Without a conversation there is nothing better to key by, so the old
        // behaviour stands rather than inventing a key.
        let unkeyed = build_tui_foreground_root(workdir, socket, attached(), None);
        assert_eq!(unkeyed.thread_id(), "session-minted-per-attach");
    }

    /// A managed `run` must delegate through the root its start obtained.
    ///
    /// The managed start already attached this conversation's container under the
    /// guardian's brokered capability. Rebuilding a plain root from the attach handle
    /// presents the stable `thread:<id>` key instead, which a managed daemon's ledger
    /// cannot resolve -- the reported symptom being every delegated turn failing with
    /// *the daemon did not attach a session container*.
    #[test]
    fn a_managed_run_delegates_through_the_root_its_start_obtained() {
        let workdir = std::path::Path::new("/tmp/managed-run-root");
        let socket = std::path::PathBuf::from("/tmp/managed-run-root/rt/runtime.sock");
        let attached = || crate::tui::subagents::AttachedRoot {
            session_id: "session-minted-per-attach".into(),
            task_id: "root-1".into(),
            capability: "cap-1".into(),
            workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: std::path::PathBuf::from("/tmp/managed-run-root"),
                path: std::path::PathBuf::from("/tmp/managed-run-root"),
                branch: String::new(),
                parent_branch: String::new(),
                base_commit: String::new(),
            },
        };
        // The root a managed start built: keyed by the conversation, adopted from the
        // authorized attach.
        let managed_root = build_tui_foreground_root(
            workdir,
            socket.clone(),
            attached(),
            Some("conversation-managed"),
        );
        let used = foreground_root_for_run(Some(Arc::clone(&managed_root)), || {
            panic!("a managed run must not rebuild the root its start already built")
        });
        assert!(
            Arc::ptr_eq(&used, &managed_root),
            "the managed start's root is the only one its authority names"
        );

        // Embedded has no start to reuse, so the attach handle is what it builds from.
        let rebuilt = build_tui_foreground_root(
            workdir,
            std::path::PathBuf::from("/tmp/managed-run-root/rt/runtime.sock"),
            attached(),
            Some("conversation-embedded"),
        );
        let used = foreground_root_for_run(None, || Arc::clone(&rebuilt));
        assert!(
            Arc::ptr_eq(&used, &rebuilt),
            "an embedded run keeps the root it built from its attach handle"
        );
    }

    /// Both frontends must consult the bring-up policy before starting a daemon.
    ///
    /// A source assertion is the honest tool here: the property is "this exact
    /// call site branches on the policy", and a behavioural test would need a real
    /// guardian plus a process-wide `OnceLock` for every case. Needles are built
    /// from fragments so the test's own source cannot satisfy them.
    #[test]
    fn both_frontends_dispatch_on_the_bring_up_policy() {
        let source = include_str!("main.rs");
        let caller = ["process_bringup", "_choice()"].concat();
        let managed = ["BringUpPolicy", "::Managed"].concat();

        for (name, anchor) in [
            ("tui", ["fn attach_managed_tui", "_runtime("].concat()),
            (
                "headless",
                ["fn attach_managed_headless", "_runtime("].concat(),
            ),
        ] {
            let body = source
                .split(&anchor)
                .nth(1)
                .and_then(|rest| rest.split("\nfn ").next())
                .unwrap_or_else(|| panic!("{name} managed dispatch must exist"));
            assert!(
                body.contains(&caller),
                "{name} must read the process bring-up choice"
            );
            assert!(
                body.contains(&managed),
                "{name} must branch on the managed policy"
            );
        }

        // And the embedded path must stay reachable: a policy that is not managed
        // returns early, which is what keeps today's behaviour byte-for-byte.
        let tui = source
            .split(&["fn attach_managed_tui", "_runtime("].concat())
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("tui dispatch");
        assert!(
            tui.contains("!= BringUpPolicy::Managed") && tui.contains("return None"),
            "a non-managed policy must fall through to the embedded path"
        );

        // The dispatch has to be *called*. Defining it and forgetting to invoke it
        // is the exact failure this whole change exists to fix, so assert the call
        // site in each entry point rather than only the helper's body.
        // Anchored on the `fn` name only: the parameter list is allowed to grow
        // (it carries the conversation now), and a needle that pins the old
        // one-line signature would fail for that reason rather than for a missing
        // dispatch.
        for (name, anchor, call) in [
            (
                "attach_tui_runtime",
                ["fn attach_tui", "_runtime("].concat(),
                ["attach_managed_tui", "_runtime(config"].concat(),
            ),
            (
                "attach_headless_runtime",
                ["fn attach_headless", "_runtime("].concat(),
                ["attach_managed_headless", "_runtime(config"].concat(),
            ),
        ] {
            let body = source
                .split(&anchor)
                .nth(1)
                .and_then(|rest| rest.split("\nfn ").next())
                .unwrap_or_else(|| panic!("{name} must exist"));
            assert!(
                body.contains(&call),
                "{name} must call its managed dispatch before starting a daemon"
            );
        }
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
    /// delegation driver. A user who turned delegation off must still get no tools:
    /// there is no driver to install them from, and that gate stays where it is.
    #[test]
    fn session_spawn_always_available_disabled_delegation_installs_no_tools() {
        let source = include_str!("main.rs");
        assert!(
            source.contains("if subagents {"),
            "headless must still gate the whole runtime on `--subagents`"
        );
        assert!(
            source.contains("RuntimePreference::Never => RuntimeStartupIntent::DisabledNotice"),
            "TUI `never` must still produce a notice instead of a runtime"
        );
    }

    /// S10: the CLI's two hosts install through the one shared function, and neither
    /// keeps a "failed prepare means no tools" branch.
    #[test]
    fn session_spawn_always_available_all_hosts_use_the_same_installer() {
        let cli = include_str!("main.rs");
        let installs = cli
            .matches("yi_agent_subagent::delegation::install_turn_tools")
            .count();
        assert!(
            installs >= 2,
            "both the TUI and `run` paths must install through the shared function, found {installs}"
        );
        for needle in [
            "fn prepare_tui_turn_delegation",
            "fn build_headless_root_tools",
        ] {
            assert!(cli.contains(needle), "entry point missing: {needle}");
        }
        // 片段拼接，避免这条断言匹配到它自己的源码。
        let skipped = ["Err(failure) => delegation", "_turn = None"].concat();
        assert!(
            !cli.contains(&skipped),
            "a failed prepare must never skip installing the tools"
        );
    }
}
