//! CLI 配置适配层:把 clap 解析出的 [`Cli`] 转成共享 crate 的覆盖项。
//!
//! 实际的配置加载语义(覆盖项 + 环境变量 > 默认值)由
//! `yi_agent_runtime::config` 拥有,CLI 与未来的 GUI 共用同一实现。
//! 本模块只负责参数解析与类型转换。

use std::path::PathBuf;

use anyhow::Result;

/// CLI 侧仍以 `Config` 之名引用运行时配置;实际类型来自共享 crate。
pub type Config = yi_agent_runtime::config::RuntimeConfig;

/// clap CLI 参数定义。
#[derive(clap::Parser, Debug)]
#[command(name = "yi-agent", version = crate::build_info::CLAP_VERSION, about = "Interactive AI agent CLI")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// LLM provider: "anthropic" or "openai" (overrides YI_AGENT_PROVIDER)
    #[arg(long)]
    pub provider: Option<String>,

    /// API endpoint URL (overrides MODEL_API_URL)
    #[arg(long)]
    pub api_url: Option<String>,

    /// API key (overrides MODEL_API_KEY)
    #[arg(long)]
    pub api_key: Option<String>,

    /// Model to use
    #[arg(long)]
    pub model: Option<String>,

    /// Max agent turns per conversation
    #[arg(long)]
    pub max_turns: Option<u32>,

    /// Working directory for file system tools
    #[arg(long)]
    pub workdir: Option<PathBuf>,

    /// Replace the built-in default system prompt (skills catalog, project instructions, and tools still apply)
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Append custom instructions after the system prompt
    #[arg(long)]
    pub append_system_prompt: Option<String>,

    /// Model max context length in tokens (fallback: 200000)
    #[arg(long)]
    pub model_context_length: Option<u32>,

    /// Percentage of context length triggering auto-compact (default: 80)
    #[arg(long)]
    pub compact_ratio: Option<u32>,

    /// Retained real user context budget during compact.
    #[arg(long)]
    pub compact_user_budget_tokens: Option<usize>,

    /// Retained complete tool context budget during compact; zero disables it.
    #[arg(long)]
    pub compact_tool_budget_tokens: Option<usize>,

    /// Skip permission prompts (except blacklisted commands)
    #[arg(long)]
    pub yolo: bool,

    /// Process sandbox: read-only, workspace-write, or danger-full-access.
    #[arg(long, value_enum)]
    pub sandbox: Option<yi_agent_tools::SandboxMode>,

    /// Additional directory a workspace-write sandbox may modify (repeatable).
    #[arg(long = "sandbox-writable-root")]
    pub sandbox_writable_roots: Vec<PathBuf>,

    /// Alias for --yolo
    #[arg(long = "dangerously-skip-permissions")]
    pub skip_permissions: bool,

    /// Maximum bytes for the skills catalog in the system prompt (default: 8192)
    #[arg(long)]
    pub skills_catalog_budget: Option<usize>,

    /// Maximum number of history images retained per model request (1-1000)
    #[arg(
        long,
        value_parser = clap::value_parser!(u32).range(
            yi_agent_runtime::config::MAX_HISTORY_IMAGES_MIN as i64
                ..=yi_agent_runtime::config::MAX_HISTORY_IMAGES_MAX as i64
        )
    )]
    pub max_history_images: Option<u32>,

    /// Maximum longest edge in pixels for vision images (256-6000, default: 2048)
    #[arg(
        long,
        value_parser = clap::value_parser!(u32).range(
            yi_agent_runtime::config::MAX_IMAGE_DIMENSION_MIN as i64
                ..=yi_agent_runtime::config::MAX_IMAGE_DIMENSION_MAX as i64
        )
    )]
    pub max_image_dimension: Option<u32>,

    /// Enable debug-level tracing for conversation content (LLM messages and responses)
    #[arg(long)]
    pub debug: bool,
}

/// 子命令
#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Run a prompt non-interactively and exit (headless mode).
    Run {
        /// Prompt text. If omitted, reads from stdin.
        prompt: Option<String>,

        /// Output events as JSONL (one AgentEvent per line).
        #[arg(long)]
        json: bool,

        /// Read prompt from stdin even if prompt arg is given.
        #[arg(long)]
        stdin: bool,

        /// 裸模型模式:不注册任何工具,不加载 skills,不补 system prompt。
        /// 等同于直接对话裸 LLM,无任何附加能力。
        #[arg(long)]
        naked: bool,

        /// Enable local subagent delegation for this headless run.
        #[arg(long)]
        subagents: bool,

        /// 恢复一个既有会话再跑。跑完的内容会追加进同一份日志。
        ///
        /// 支持完整 id 或唯一前缀。这是 resume 链路在 TUI 之外唯一的
        /// 可自动化载体（TUI 是全屏应用，测不了）。
        #[arg(long)]
        resume: Option<String>,
    },
    /// Start browser Web UI
    Web {
        /// Host to bind
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Port to bind
        #[arg(long, default_value = "7292")]
        port: u16,

        /// Serve frontend assets from this directory instead of embedded ones
        #[arg(long)]
        dist: Option<PathBuf>,

        /// Open the one-time login URL in the system browser
        #[arg(long, default_value_t = false)]
        open: bool,
    },
    /// Inspect or stop the manually started local subagent runtime daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// List daemon-owned agent tasks.
    Agents {
        /// Limit to a project path when the daemon supports project filtering.
        #[arg(long)]
        project: Option<PathBuf>,
        /// Include terminal tasks.
        #[arg(long)]
        all: bool,
    },
    /// Inspect or control one daemon-owned agent task.
    Agent {
        #[command(subcommand)]
        action: AgentAction,
    },
    /// Preview or confirm a natural-language Cron schedule.
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },
    /// Run the JSON-RPC app-server. Used by the desktop GUI sidecar and, over
    /// `ws://`, by network clients.
    AppServer {
        /// Listen transport: `stdio://` (default), `ws://host:port`,
        /// `relay://wss://host/connect?session=<id>`, or `unix://<path>` (a
        /// persistent Unix domain socket; Unix platforms only).
        ///
        /// The ws transport authenticates every client with a paired device
        /// token (unauthenticated clients are closed with ws code 4401). The unix
        /// transport relies on the socket file's `0600` permission instead: only
        /// the same user can connect, and every connection is Admin.
        #[arg(long, default_value = "stdio://")]
        listen: String,
        /// Compose stdio with a reverse WSS relay: one session, both clients.
        ///
        /// Takes the relay's computer-side endpoint, e.g.
        /// `wss://relay.example/connect?session=<id>`. The app-server keeps
        /// serving the stdio client (the desktop GUI) and *also* dials the relay
        /// outbound from a loopback ws server on 127.0.0.1:0, so the phone joins
        /// the very same session (same `serve()` and hub). For the pure-relay
        /// form, with no stdio client, use `--listen relay://<same url>` instead.
        #[arg(long)]
        relay: Option<String>,
        /// Management subcommand for the persistent Unix-socket app-server.
        ///
        /// Absent = the historical behaviour: serve whatever `--listen`/`--relay`
        /// say on this process's own stdio.
        #[command(subcommand)]
        action: Option<AppServerAction>,
    },
    /// Generate a shell completion script on stdout (bash, zsh, fish, powershell).
    Completions {
        /// Target shell.
        shell: clap_complete::Shell,
    },
    /// Superpowers 看板 CLI（队列管理与推进循环）。
    ///
    /// 所有参数原样转交给看板自己的解析器，包括 `--help` 与空参数：clap 的
    /// help 标志在这里被关掉，否则 `yi-agent kanban --help` 会打印 `yi-agent`
    /// 的帮助，而不是看板 `USAGE`，退出码也不再是看板契约的 2。
    ///
    /// 这一支在主程序里早退：不初始化 tracing、不装 managed context，保证
    /// `manifest` 等子命令的 stdout 可以直接被 `serde_json` 解析。
    #[command(disable_help_flag = true)]
    Kanban {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Pairing helpers: mint a one-time code, list paired devices, or revoke one.
    ///
    /// Reads/writes the same `~/.yi-agent/pairing.json` + `devices.json` as the
    /// app-server, so a code minted here is redeemable by a `--relay`/`ws://`
    /// app-server on the same machine.
    Pair {
        #[command(subcommand)]
        action: PairAction,
    },
    /// 功能开关（仅 dev 构建可开；stable 构建一律读作关）。
    Flags {
        #[command(subcommand)]
        action: FlagsAction,
    },
    /// 恢复一个既有会话并继续对话。
    Resume {
        /// 会话 id（或唯一前缀）。`--last` 时省略；与 `--last` 同用时
        /// 这个位置留给提示词（dispatch 层换位）。
        thread_id: Option<String>,
        /// 恢复同目录最近一条会话。
        #[arg(long)]
        last: bool,
        /// 恢复后立即发送的提示词。
        prompt: Option<String>,
    },
    /// 复制一份会话历史，在新会话里继续（源会话不受影响）。
    Fork {
        /// 源会话 id（或唯一前缀）。
        thread_id: String,
        /// fork 后立即发送的提示词。
        prompt: Option<String>,
    },
    /// 列出当前目录的会话。
    Threads,
    /// 内部命令：TUI 独活时为单个项目运行的无头看板宿主。
    ///
    /// TUI 在 `/kanban start` 且桌面端不在线时自行拉起它。它不该出现在
    /// `--help` 里（用户没有理由手工调用），但必须有真子命令：宿主需要
    /// `config::load_lenient_with_binding` 拿到与 TUI 同源的运行期配置，而那
    /// 条链只认 `Cli`。
    #[command(hide = true)]
    KanbanHost {
        /// 要驱动的项目根目录。
        #[arg(long)]
        project: PathBuf,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum FlagsAction {
    /// 列出全部注册的开关及生效值。
    List,
    /// 打开或关闭一个开关。
    Set {
        name: String,
        /// `on` 或 `off`
        value: String,
    },
    /// 打印一个开关的最终生效值，以及它来自哪一层。
    Status { name: String },
}

#[derive(clap::Subcommand, Debug)]
pub enum PairAction {
    /// Mint a one-time pairing code and print it (default).
    Code {
        /// Relay URL to embed in the printed QR code (optional). When omitted,
        /// output is unchanged (text code only).
        #[arg(long)]
        relay: Option<String>,
    },
    /// List paired devices.
    List,
    /// Revoke a paired device by id (its token stops authenticating at once).
    Revoke {
        /// Device id, as shown by `pair list` (e.g. `dev-…`).
        device_id: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum ScheduleAction {
    /// Ask the configured model for a preview; persistence requires --confirm.
    Add {
        /// Natural-language recurrence and objective.
        request: String,
        /// Persist the validated preview through the local daemon.
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum AppServerAction {
    /// Attach stdin/stdout to the persistent Unix-socket app-server, starting it if needed.
    Attach {
        /// Socket path of the persistent instance (default:
        /// `<instance_home>/remote-app-server.sock`).
        ///
        /// The instance root (lock, meta, logs) is the socket's parent directory,
        /// matching where the app-server itself puts them.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Replace a healthy running instance instead of reusing it.
        #[arg(long)]
        replace: bool,
    },
    /// Gracefully stop the persistent Unix-socket app-server if running.
    Stop {
        /// Socket path of the persistent instance (default:
        /// `<instance_home>/remote-app-server.sock`).
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    Show {
        task_id: String,
    },
    Events {
        task_id: String,
        #[arg(long)]
        follow: bool,
    },
    Diff {
        task_id: String,
    },
    Mailbox {
        task_id: String,
    },
    Message {
        task_id: String,
        text: String,
        #[arg(long)]
        trigger: bool,
    },
    Pause {
        task_id: String,
    },
    Resume {
        task_id: String,
    },
    Cancel {
        task_id: String,
        #[arg(long)]
        recursive: bool,
        #[arg(long)]
        yes: bool,
        /// Single-use token returned by the preceding cancel preview.
        #[arg(long)]
        confirmation: Option<String>,
    },
    Retry {
        task_id: String,
    },
    Priority {
        task_id: String,
        level: String,
    },
    Budget {
        task_id: String,
        #[arg(long)]
        turns: Option<u32>,
        #[arg(long)]
        tokens: Option<u64>,
        #[arg(long)]
        deadline: Option<u64>,
    },
}

#[derive(clap::Subcommand, Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonAction {
    /// Start a detached local daemon process.
    Start,
    /// Report the daemon event high-water mark.
    Status,
    /// Request an orderly daemon stop.
    Stop,
    /// Internal long-running daemon worker.
    #[command(hide = true)]
    Serve,
}

/// 把 CLI 参数转换成共享 crate 的纯数据覆盖项。
///
/// 必须逐一映射所有字段:`ConfigOverrides` 里缺省(未提供)的项会回退到环境
/// 变量或默认值,漏映射会静默改变 CLI 行为。
impl From<&Cli> for yi_agent_runtime::config::ConfigOverrides {
    fn from(cli: &Cli) -> Self {
        Self {
            provider: cli.provider.clone(),
            api_url: cli.api_url.clone(),
            api_key: cli.api_key.clone(),
            model: cli.model.clone(),
            max_turns: cli.max_turns,
            workdir: cli.workdir.clone(),
            system_prompt: cli.system_prompt.clone(),
            append_system_prompt: cli.append_system_prompt.clone(),
            model_context_length: cli.model_context_length,
            compact_ratio: cli.compact_ratio,
            compact_user_budget_tokens: cli.compact_user_budget_tokens,
            compact_tool_budget_tokens: cli.compact_tool_budget_tokens,
            yolo: cli.yolo,
            skip_permissions: cli.skip_permissions,
            sandbox: cli.sandbox,
            sandbox_writable_roots: cli.sandbox_writable_roots.clone(),
            skills_catalog_budget: cli.skills_catalog_budget,
            max_history_images: cli.max_history_images,
            max_image_dimension: cli.max_image_dimension,
        }
    }
}

/// 解析全局 .env 路径:~/.yi-agent/.env
pub fn resolve_global_env_path() -> Option<PathBuf> {
    yi_agent_runtime::config::resolve_global_env_path()
}

/// Resolve the effective workdir without loading provider configuration.
///
/// Priority is CLI `--workdir`, non-empty `YI_AGENT_WORKDIR`, then the current directory.
pub fn resolve_workdir(cli: &Cli) -> Result<PathBuf> {
    yi_agent_runtime::config::resolve_workdir(&cli.into())
}

/// 从 CLI 参数 + 环境变量加载配置。
///
/// 优先级:CLI 参数 > 环境变量 > 默认值。实际语义由 runtime crate 实现。
///
/// 这是**唯一**的加载入口，且允许 API key 缺失（键为空串）。缺 key 不是加载
/// 错误：能否发起对话只由 `models::is_usable` 在 `resolve_effective` 之后回答。
/// 详见 `yi_agent_runtime::config::RuntimeConfig::load_lenient` 的文档。
///
/// 曾有一个严格版 `load`（缺 key 即 bail）。它和本函数对同一台机器给出相反
/// 结论，启动路径选错一个就把「模型只在 models.json」误报成启动失败。不要再
/// 引入第二个入口——那正是 2026-10-29 `provider turn admission failed: API key
/// required` 的成因。
pub fn load_lenient(cli: &Cli) -> Result<Config> {
    yi_agent_runtime::config::RuntimeConfig::load_lenient(&cli.into())
}

/// 与 [`load_lenient`] 同一份装配，但额外交出本进程的运行期设置绑定。
///
/// app-server 的三个生产入口都从这里取配置：把绑定一并交给 agent 工厂，
/// 保存的运行参数才会对**已存在**的会话生效。settings 路径必须在这里（cwd
/// 尚未漂移时）解析成稳定绝对路径，之后不再随工作目录变化。
pub fn load_lenient_with_binding(
    cli: &Cli,
) -> Result<(
    Config,
    yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding,
)> {
    yi_agent_runtime::config::RuntimeConfig::load_lenient_with_binding(
        &cli.into(),
        &yi_agent_runtime::settings::settings_path(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use yi_agent_runtime::config::ConfigOverrides;

    #[test]
    fn resume_last_with_positional_treats_it_as_prompt() {
        let cli = Cli::try_parse_from(["yi-agent", "resume", "--last", "修复这个 bug"]).unwrap();
        let Some(Command::Resume {
            thread_id,
            last,
            prompt,
        }) = cli.command
        else {
            panic!("应解析为 Resume");
        };
        assert!(last);
        // clap 会把第一个 positional 绑到 thread_id，但语义上它是提示词。
        // dispatch 层负责换位，这里钉住的是「clap 的绑定顺序」这个事实。
        assert_eq!(thread_id.as_deref(), Some("修复这个 bug"));
        assert_eq!(prompt, None);
    }

    #[test]
    fn resume_without_last_treats_positional_as_thread_id() {
        let cli = Cli::try_parse_from(["yi-agent", "resume", "thread-abc"]).unwrap();
        let Some(Command::Resume {
            thread_id,
            last,
            prompt,
        }) = cli.command
        else {
            panic!("应解析为 Resume");
        };
        assert!(!last);
        assert_eq!(thread_id.as_deref(), Some("thread-abc"));
        assert_eq!(prompt, None);
    }

    #[test]
    fn resume_accepts_id_then_prompt() {
        let cli = Cli::try_parse_from(["yi-agent", "resume", "thread-abc", "继续做"]).unwrap();
        let Some(Command::Resume {
            thread_id, prompt, ..
        }) = cli.command
        else {
            panic!("应解析为 Resume");
        };
        assert_eq!(thread_id.as_deref(), Some("thread-abc"));
        assert_eq!(prompt.as_deref(), Some("继续做"));
    }

    /// 测试用互斥锁:涉及环境变量的测试必须串行执行,避免并行干扰。
    ///
    /// `cargo nextest` 下每个测试独立进程，环境变量天然不共享，这把锁退化为
    /// 无害的空操作；`cargo test` 下它仍是必需的。两种运行器都必须保留。
    static ENV_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvVarGuard {
        original: BTreeMap<&'static str, Option<OsString>>,
    }

    impl EnvVarGuard {
        fn new(names: impl IntoIterator<Item = &'static str>) -> Self {
            let original = names
                .into_iter()
                .map(|name| (name, std::env::var_os(name)))
                .collect();
            Self { original }
        }

        fn remove(&mut self, name: &'static str) {
            self.original
                .entry(name)
                .or_insert_with(|| std::env::var_os(name));
            unsafe {
                std::env::remove_var(name);
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            for (name, value) in &self.original {
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }
    }

    #[test]
    fn env_var_guard_restores_host_value() {
        let _lock = ENV_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        unsafe {
            std::env::set_var("YI_AGENT_TEST_GUARD", "host-value");
        }

        {
            let mut env = EnvVarGuard::new(["YI_AGENT_TEST_GUARD"]);
            env.remove("YI_AGENT_TEST_GUARD");
            assert!(std::env::var("YI_AGENT_TEST_GUARD").is_err());
        }

        assert_eq!(
            std::env::var("YI_AGENT_TEST_GUARD").as_deref(),
            Ok("host-value")
        );
        unsafe {
            std::env::remove_var("YI_AGENT_TEST_GUARD");
        }
    }

    /// 所有覆盖项字段都必须从 clap 参数一一映射,漏映射会静默改变 CLI 行为。
    #[test]
    fn cli_adapter_maps_all_overrides() {
        let cli = Cli::parse_from([
            "yi-agent",
            "--provider",
            "openai",
            "--api-url",
            "https://example.com",
            "--api-key",
            "secret-key",
            "--model",
            "gpt-4o",
            "--max-turns",
            "7",
            "--workdir",
            "/tmp/adapter-workdir",
            "--system-prompt",
            "be terse",
            "--append-system-prompt",
            "extra rules",
            "--model-context-length",
            "123456",
            "--compact-ratio",
            "42",
            "--compact-user-budget-tokens",
            "3333",
            "--compact-tool-budget-tokens",
            "4444",
            "--yolo",
            "--sandbox",
            "read-only",
            "--sandbox-writable-root",
            "/tmp/one",
            "--sandbox-writable-root",
            "/tmp/two",
            "--dangerously-skip-permissions",
            "--skills-catalog-budget",
            "2048",
            "--max-history-images",
            "8",
            "--max-image-dimension",
            "1024",
        ]);

        let overrides: ConfigOverrides = (&cli).into();

        assert_eq!(overrides.provider.as_deref(), Some("openai"));
        assert_eq!(overrides.api_url.as_deref(), Some("https://example.com"));
        assert_eq!(overrides.api_key.as_deref(), Some("secret-key"));
        assert_eq!(overrides.model.as_deref(), Some("gpt-4o"));
        assert_eq!(overrides.max_turns, Some(7));
        assert_eq!(
            overrides.workdir,
            Some(PathBuf::from("/tmp/adapter-workdir"))
        );
        assert_eq!(overrides.system_prompt.as_deref(), Some("be terse"));
        assert_eq!(
            overrides.append_system_prompt.as_deref(),
            Some("extra rules")
        );
        assert_eq!(overrides.model_context_length, Some(123_456));
        assert_eq!(overrides.compact_ratio, Some(42));
        assert_eq!(overrides.compact_user_budget_tokens, Some(3_333));
        assert_eq!(overrides.compact_tool_budget_tokens, Some(4_444));
        assert!(overrides.yolo, "--yolo must set yolo");
        assert!(
            overrides.skip_permissions,
            "--dangerously-skip-permissions must set skip_permissions"
        );
        assert_eq!(
            overrides.sandbox,
            Some(yi_agent_tools::SandboxMode::ReadOnly)
        );
        assert_eq!(
            overrides.sandbox_writable_roots,
            vec![PathBuf::from("/tmp/one"), PathBuf::from("/tmp/two")]
        );
        assert_eq!(overrides.skills_catalog_budget, Some(2_048));
        assert_eq!(overrides.max_history_images, Some(8));
        assert_eq!(overrides.max_image_dimension, Some(1_024));
    }

    #[test]
    fn cli_parses_system_prompt_and_append_system_prompt_together() {
        let cli = Cli::parse_from([
            "yi-agent",
            "--system-prompt",
            "custom",
            "--append-system-prompt",
            "extra",
        ]);

        let overrides: ConfigOverrides = (&cli).into();
        assert_eq!(overrides.system_prompt.as_deref(), Some("custom"));
        assert_eq!(overrides.append_system_prompt.as_deref(), Some("extra"));
    }

    /// 所有 clap derive 标志与默认值的表驱动矩阵。
    ///
    /// 每个 case 用名字标识；失败信息会点名出错的 case。
    #[test]
    fn cli_flag_matrix() {
        fn case(name: &str, check: impl FnOnce() + std::panic::UnwindSafe) {
            let outcome = std::panic::catch_unwind(check);
            if let Err(payload) = outcome {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&'static str>().copied())
                    .unwrap_or("unknown panic");
                panic!("cli_flag_matrix case `{name}` failed: {message}");
            }
        }

        case("vision image limits accept in-range and bounds", || {
            use yi_agent_runtime::config::{
                MAX_HISTORY_IMAGES_MAX, MAX_HISTORY_IMAGES_MIN, MAX_IMAGE_DIMENSION_MAX,
                MAX_IMAGE_DIMENSION_MIN,
            };

            let cli = Cli::try_parse_from([
                "yi-agent",
                "--max-history-images",
                "8",
                "--max-image-dimension",
                "1024",
            ])
            .expect("in-range vision flags must parse");
            assert_eq!(cli.max_history_images, Some(8));
            assert_eq!(cli.max_image_dimension, Some(1_024));

            // 区间两端恰好可解析：闭区间语义由 clap 的 range 定义。
            let low = Cli::try_parse_from([
                "yi-agent",
                "--max-history-images",
                &MAX_HISTORY_IMAGES_MIN.to_string(),
                "--max-image-dimension",
                &MAX_IMAGE_DIMENSION_MIN.to_string(),
            ])
            .expect("lower bounds must be accepted");
            assert_eq!(low.max_history_images, Some(MAX_HISTORY_IMAGES_MIN));
            assert_eq!(low.max_image_dimension, Some(MAX_IMAGE_DIMENSION_MIN));

            let high = Cli::try_parse_from([
                "yi-agent",
                "--max-history-images",
                &MAX_HISTORY_IMAGES_MAX.to_string(),
                "--max-image-dimension",
                &MAX_IMAGE_DIMENSION_MAX.to_string(),
            ])
            .expect("upper bounds must be accepted");
            assert_eq!(high.max_history_images, Some(MAX_HISTORY_IMAGES_MAX));
            assert_eq!(high.max_image_dimension, Some(MAX_IMAGE_DIMENSION_MAX));
        });

        case("vision image limits reject out-of-range values", || {
            for args in [
                vec!["yi-agent", "--max-history-images", "0"],
                vec!["yi-agent", "--max-history-images", "1001"],
                vec!["yi-agent", "--max-image-dimension", "255"],
                vec!["yi-agent", "--max-image-dimension", "6001"],
            ] {
                assert!(
                    Cli::try_parse_from(args.clone()).is_err(),
                    "out-of-range value must be rejected: {args:?}"
                );
            }
        });

        case(
            "vision flag ranges and help text match documented values",
            || {
                use yi_agent_runtime::config::{
                    MAX_HISTORY_IMAGES_MAX, MAX_HISTORY_IMAGES_MIN, MAX_IMAGE_DIMENSION_MAX,
                    MAX_IMAGE_DIMENSION_MIN,
                };

                assert_eq!((MAX_HISTORY_IMAGES_MIN, MAX_HISTORY_IMAGES_MAX), (1, 1_000));
                assert_eq!(
                    (MAX_IMAGE_DIMENSION_MIN, MAX_IMAGE_DIMENSION_MAX),
                    (256, 6_000)
                );

                // 帮助文本必须写出区间与默认值（spec 4.4 的可见契约）。
                use clap::CommandFactory;
                let help = Cli::command()
                    .get_arguments()
                    .map(|arg| arg.get_help().map(|h| h.to_string()).unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    help.contains("(1-1000)"),
                    "help text missing history range: {help}"
                );
                assert!(
                    help.contains("(256-6000, default: 2048)"),
                    "help text missing dimension range/default: {help}"
                );
            },
        );

        case("adapter defaults have no overrides", || {
            let cli = Cli::parse_from(["yi-agent"]);

            let overrides: ConfigOverrides = (&cli).into();

            assert_eq!(overrides.provider, None);
            assert_eq!(overrides.api_url, None);
            assert_eq!(overrides.api_key, None);
            assert_eq!(overrides.model, None);
            assert_eq!(overrides.max_turns, None);
            assert_eq!(overrides.workdir, None);
            assert_eq!(overrides.system_prompt, None);
            assert_eq!(overrides.append_system_prompt, None);
            assert_eq!(overrides.model_context_length, None);
            assert_eq!(overrides.compact_ratio, None);
            assert_eq!(overrides.compact_user_budget_tokens, None);
            assert_eq!(overrides.compact_tool_budget_tokens, None);
            assert!(!overrides.yolo);
            assert!(!overrides.skip_permissions);
            assert_eq!(overrides.sandbox, None);
            assert!(overrides.sandbox_writable_roots.is_empty());
            assert_eq!(overrides.skills_catalog_budget, None);
            assert_eq!(overrides.max_history_images, None);
            assert_eq!(overrides.max_image_dimension, None);
        });

        case("web subcommand flags", || {
            let cli = Cli::parse_from(["yi-agent", "web", "--host", "0.0.0.0", "--port", "9999"]);
            match cli.command {
                Some(Command::Web {
                    host,
                    port,
                    dist,
                    open,
                }) => {
                    assert_eq!(host, "0.0.0.0");
                    assert_eq!(port, 9999);
                    assert!(dist.is_none());
                    assert!(!open);
                }
                other => panic!("expected Web command, got {:?}", other),
            }
        });

        case("web subcommand defaults", || {
            let cli = Cli::parse_from(["yi-agent", "web"]);
            match cli.command {
                Some(Command::Web {
                    host,
                    port,
                    dist,
                    open,
                }) => {
                    assert_eq!(host, "127.0.0.1");
                    assert_eq!(port, 7292);
                    assert!(dist.is_none());
                    assert!(!open);
                }
                other => panic!("expected Web command, got {:?}", other),
            }
        });

        case("app-server stdio listen", || {
            let cli = Cli::parse_from(["yi-agent", "app-server", "--listen", "stdio://"]);
            assert!(matches!(cli.command, Some(Command::AppServer { .. })));
        });

        case("app-server defaults to stdio", || {
            let cli = Cli::parse_from(["yi-agent", "app-server"]);
            match cli.command {
                Some(Command::AppServer {
                    listen,
                    relay,
                    action,
                }) => {
                    assert_eq!(listen, "stdio://");
                    assert!(relay.is_none(), "no relay unless asked for");
                    assert!(action.is_none(), "no subcommand by default");
                }
                other => panic!("expected AppServer command, got {other:?}"),
            }
        });

        case("app-server relay flag", || {
            // `--relay <url>` 是 `--listen relay://<url>` 的等价写法,二者都接受的字段。
            let cli = Cli::parse_from([
                "yi-agent",
                "app-server",
                "--relay",
                "wss://relay.example/connect?session=abc",
            ]);
            match cli.command {
                Some(Command::AppServer { relay, .. }) => {
                    assert_eq!(
                        relay.as_deref(),
                        Some("wss://relay.example/connect?session=abc")
                    );
                }
                other => panic!("expected AppServer command, got {other:?}"),
            }
        });

        case("run --subagents", || {
            let cli = Cli::parse_from(["yi-agent", "run", "--subagents", "delegate"]);
            let Some(Command::Run { subagents, .. }) = cli.command else {
                panic!("expected run command");
            };
            assert!(subagents);
        });

        case("run defaults subagents to false", || {
            let cli = Cli::parse_from(["yi-agent", "run", "ordinary"]);
            let Some(Command::Run { subagents, .. }) = cli.command else {
                panic!("expected run command");
            };
            assert!(!subagents);
        });

        case("run --naked", || {
            let cli = Cli::parse_from(["yi-agent", "run", "--naked", "hi"]);
            match cli.command {
                Some(Command::Run {
                    prompt,
                    json: _,
                    stdin: _,
                    naked,
                    subagents: _,
                    resume: _,
                }) => {
                    assert_eq!(prompt.as_deref(), Some("hi"));
                    assert!(naked, "naked flag should be true");
                }
                other => panic!("expected Run command, got {:?}", other),
            }
        });

        case("run defaults naked to false", || {
            let cli = Cli::parse_from(["yi-agent", "run", "hi"]);
            match cli.command {
                Some(Command::Run {
                    prompt,
                    json: _,
                    stdin: _,
                    naked,
                    subagents: _,
                    resume: _,
                }) => {
                    assert_eq!(prompt.as_deref(), Some("hi"));
                    assert!(!naked, "naked flag should default to false");
                }
                other => panic!("expected Run command, got {:?}", other),
            }
        });

        case("no subcommand yields no command", || {
            let cli = Cli::parse_from(["yi-agent", "--api-key", "test"]);
            assert!(cli.command.is_none());
        });

        case("daemon status and stop", || {
            for (argument, expected) in [
                ("start", DaemonAction::Start),
                ("status", DaemonAction::Status),
                ("stop", DaemonAction::Stop),
            ] {
                let cli = Cli::parse_from(["yi-agent", "daemon", argument]);
                assert!(
                    matches!(cli.command, Some(Command::Daemon { action }) if action == expected)
                );
            }
        });

        case("yolo flag", || {
            let cli = Cli::parse_from(["yi-agent", "--yolo", "--api-key", "test"]);
            assert!(cli.yolo);
            assert!(!cli.skip_permissions);
        });

        case("sandbox mode and writable roots", || {
            let cli = Cli::parse_from([
                "yi-agent",
                "--sandbox",
                "read-only",
                "--sandbox-writable-root",
                "/tmp/one",
                "--sandbox-writable-root",
                "/tmp/two",
                "--api-key",
                "test",
            ]);
            assert_eq!(cli.sandbox, Some(yi_agent_tools::SandboxMode::ReadOnly));
            assert_eq!(
                cli.sandbox_writable_roots,
                vec![PathBuf::from("/tmp/one"), PathBuf::from("/tmp/two")]
            );
        });

        case("dangerously-skip-permissions flag", || {
            let cli = Cli::parse_from([
                "yi-agent",
                "--dangerously-skip-permissions",
                "--api-key",
                "test",
            ]);
            assert!(!cli.yolo);
            assert!(cli.skip_permissions);
        });

        case("debug flag", || {
            let cli = Cli::parse_from(["yi-agent", "--debug", "--api-key", "test"]);
            assert!(cli.debug);
        });

        case("debug defaults false", || {
            let cli = Cli::parse_from(["yi-agent", "--api-key", "test"]);
            assert!(!cli.debug);
        });

        case("documented task controls and daemon controls parse", || {
            for argv in [
                vec!["yi-agent", "agents"],
                vec!["yi-agent", "agent", "show", "task"],
                vec!["yi-agent", "agent", "events", "task"],
                vec!["yi-agent", "agent", "mailbox", "task"],
                vec!["yi-agent", "agent", "diff", "task"],
                vec!["yi-agent", "agent", "cancel", "task"],
                vec!["yi-agent", "agent", "retry", "task"],
                vec!["yi-agent", "agent", "pause", "task"],
                vec!["yi-agent", "agent", "resume", "task"],
                vec!["yi-agent", "daemon", "status"],
                vec!["yi-agent", "daemon", "stop"],
            ] {
                assert!(Cli::try_parse_from(argv).is_ok());
            }
        });

        case("missing required task control arguments rejected", || {
            assert!(Cli::try_parse_from(["yi-agent", "agent", "cancel"]).is_err());
        });

        case("documented agent control grammar", || {
            let agents = Cli::parse_from(["yi-agent", "agents", "--all"]);
            assert!(matches!(
                agents.command,
                Some(Command::Agents { all: true, .. })
            ));

            let cancel = Cli::parse_from([
                "yi-agent",
                "agent",
                "cancel",
                "task-123",
                "--recursive",
                "--yes",
                "--confirmation",
                "preview-token",
            ]);
            assert!(matches!(
                cancel.command,
                Some(Command::Agent { action: AgentAction::Cancel { task_id, recursive: true, yes: true, confirmation: Some(confirmation) } })
                    if task_id == "task-123" && confirmation == "preview-token"
            ));
        });
    }

    // ---- `app-server` 的 `--listen unix://` 与 `attach` / `stop` 子命令 ----
    //
    // 这些用例各自是一个 `#[test]`（不塞进上面的 `cli_flag_matrix`）：名字都以
    // `app_server_` 开头，`-E 'test(app_server_)'` 这类过滤器才选得中。

    /// `--listen unix://<path>` 原样落进 `listen`（路径由 CLI 层解析，见 `parse_listen`）。
    #[test]
    fn app_server_listen_keeps_a_unix_socket_url_verbatim() {
        let cli = Cli::parse_from([
            "yi-agent",
            "app-server",
            "--listen",
            "unix:///tmp/test.sock",
        ]);
        match cli.command {
            Some(Command::AppServer {
                listen,
                relay,
                action,
            }) => {
                assert_eq!(listen, "unix:///tmp/test.sock");
                assert!(relay.is_none(), "no relay unless asked for");
                assert!(action.is_none(), "no subcommand = the listen/stdio form");
            }
            other => panic!("expected AppServer command, got {other:?}"),
        }
    }

    /// 无参数的 `attach`：默认 socket、不替换、且 `--listen` 仍是它的默认值。
    #[test]
    fn app_server_attach_defaults_to_no_socket_and_no_replace() {
        let cli = Cli::parse_from(["yi-agent", "app-server", "attach"]);
        match cli.command {
            Some(Command::AppServer {
                listen,
                relay,
                action,
            }) => {
                assert_eq!(listen, "stdio://");
                assert!(relay.is_none());
                match action {
                    Some(AppServerAction::Attach { socket, replace }) => {
                        assert!(socket.is_none(), "default socket unless asked for");
                        assert!(!replace, "replace is opt-in");
                    }
                    other => panic!("expected Attach action, got {other:?}"),
                }
            }
            other => panic!("expected AppServer command, got {other:?}"),
        }
    }

    /// `attach --replace --socket <path>`：两个可选参数都落到 Attach 上。
    #[test]
    fn app_server_attach_accepts_replace_and_socket() {
        let cli = Cli::parse_from([
            "yi-agent",
            "app-server",
            "attach",
            "--replace",
            "--socket",
            "/tmp/a.sock",
        ]);
        match cli.command {
            Some(Command::AppServer {
                action: Some(AppServerAction::Attach { socket, replace }),
                ..
            }) => {
                assert!(replace, "`--replace` must be honoured");
                assert_eq!(socket, Some(PathBuf::from("/tmp/a.sock")));
            }
            other => panic!("expected AppServer Attach command, got {other:?}"),
        }
    }

    /// `stop`：无参数默认；给了 `--socket` 就原样带上。
    #[test]
    fn app_server_stop_defaults_to_no_socket() {
        let cli = Cli::parse_from(["yi-agent", "app-server", "stop"]);
        match cli.command {
            Some(Command::AppServer {
                action: Some(AppServerAction::Stop { socket }),
                ..
            }) => assert!(socket.is_none(), "default socket unless asked for"),
            other => panic!("expected AppServer Stop command, got {other:?}"),
        }

        let cli = Cli::parse_from(["yi-agent", "app-server", "stop", "--socket", "/tmp/a.sock"]);
        match cli.command {
            Some(Command::AppServer {
                action: Some(AppServerAction::Stop { socket }),
                ..
            }) => assert_eq!(socket, Some(PathBuf::from("/tmp/a.sock"))),
            other => panic!("expected AppServer Stop command, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod kanban_host_cli_tests {
    use super::*;
    use clap::Parser;
    use std::path::Path;

    #[test]
    fn cli_parses_hidden_kanban_host_subcommand() {
        let cli = Cli::parse_from(["yi-agent", "kanban-host", "--project", "/tmp/demo"]);
        assert!(matches!(
            cli.command,
            Some(Command::KanbanHost { ref project }) if project == Path::new("/tmp/demo")
        ));
    }
}
