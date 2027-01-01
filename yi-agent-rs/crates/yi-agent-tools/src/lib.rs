//! yi-agent-tools: built-in tool implementations.
//!
//! 包含文件系统操作(Read/Write/Edit/Glob/Grep)、Shell 命令执行。
//! 通过实现 `yi-agent-core` 的 `Tool` trait 接入 agent。

mod context;
mod error;
pub(crate) mod fs;
mod process;
pub mod process_group;
mod sandbox;
pub mod shell;
mod skill_tool;
pub mod sleep;
mod web;

pub mod image_downscale;
pub mod image_prep;
pub mod worktree;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use yi_agent_core::ToolRegistry;

pub use context::ToolsContext;
pub use error::ToolsError;
pub use fs::path_util;
pub use fs::view_image::ImageMaxDimResolver;
pub use fs::{EditTool, GlobTool, GrepTool, ReadDocumentTool, ReadTool, ViewImageTool, WriteTool};
pub use process::{
    MAX_READ_WAIT_SEC, ManagedProcessSnapshot, OnExitPolicy, ProcessEvent, ProcessKillTool,
    ProcessListTool, ProcessManager, ProcessReadResult, ProcessReadTool, ProcessSelector,
    ProcessStartOptions, ProcessStartResult, ProcessStartTool, ProcessStatus,
};
pub use sandbox::{SandboxController, SandboxMode, SandboxPolicy};
pub use shell::BashTool;
pub use shell::blocklist;
pub use skill_tool::SkillTool;
pub use web::config::{
    EngineConfig, Freshness, WebSearchConfig, load_websearch_config, load_websearch_config_from,
    websearch_path,
};
pub use web::{
    BochaSearchProvider, SearchResult, UnconfiguredProvider, WebFetchTool, WebSearchProvider,
    WebSearchTool,
};

/// Register the persistent-mode `sleep` tool bound to a session controller.
///
/// The tool is always registered; exposure to the model is filtered by
/// `yi-agent-core` (`SLEEP_TOOL_NAME` is only sent while persistent mode is
/// enabled) and a disabled-mode call is rejected by the tool itself.
pub fn register_sleep_tool(
    registry: &mut ToolRegistry,
    controller: yi_agent_core::PersistentModeController,
) {
    registry.register(Arc::new(sleep::SleepTool::new(controller)));
}

/// Register managed background process tools with a shared process manager.
pub fn register_process_tools(registry: &mut ToolRegistry, manager: Arc<ProcessManager>) {
    registry.register(Arc::new(ProcessStartTool::new(manager.clone())));
    registry.register(Arc::new(ProcessListTool::new(manager.clone())));
    registry.register(Arc::new(ProcessReadTool::new(manager.clone())));
    registry.register(Arc::new(ProcessKillTool::new(manager)));
}

/// Register all builtin tools into the given registry.
///
/// `root` constrains FS tool operations and shell writes to the given directory.
///
/// Web tools:
/// - WebFetchTool is always registered.
/// - WebSearchTool 按 `~/.yi-agent/websearch.json` 决定，详见
///   [`register_web_search_from`]。
pub fn register_builtin_tools(registry: &mut ToolRegistry, root: PathBuf) {
    register_builtin_tools_with_sandbox(
        registry,
        vec![root],
        SandboxMode::WorkspaceWrite,
        Vec::new(),
    );
}

/// Register builtin tools with an explicit shell sandbox policy.
///
/// `roots` 是本次会话的 **FS 根集**（`roots[0]` = 主根）：`read`/`write`/`edit`/
/// `glob`/`grep` 的逃逸检查与相对路径解析都以整集为准（关联根里的文件与主根同等
/// 可达）。
///
/// `sandbox_writable_roots` 是 **shell 沙箱**的额外可写根，与 `roots` 刻意分开：
/// worker 路径会把 git 内部目录放进去，那些目录必须能让 `bash` 写，却**不能**因此
/// 变成 FS 工具的写根。
pub fn register_builtin_tools_with_sandbox(
    registry: &mut ToolRegistry,
    roots: Vec<PathBuf>,
    sandbox_mode: SandboxMode,
    sandbox_writable_roots: Vec<PathBuf>,
) {
    let controller = SandboxController::new(
        yi_agent_core::autonomy::YoloSwitch::new(false),
        sandbox_mode,
        false,
    );
    register_builtin_tools_with_controller(registry, roots, controller, sandbox_writable_roots);
}

/// Register builtin tools sharing one externally-owned sandbox controller.
///
/// The same controller instance backs both the shell tool and any process
/// manager built alongside it, so a live YOLO switch flips every execution
/// path at once instead of drifting between independent policies.
pub fn register_builtin_tools_with_controller(
    registry: &mut ToolRegistry,
    roots: Vec<PathBuf>,
    controller: SandboxController,
    sandbox_writable_roots: Vec<PathBuf>,
) {
    register_builtin_tools_with_controller_and_env(
        registry,
        roots,
        controller,
        sandbox_writable_roots,
        Vec::new(),
    );
}

/// 同 [`register_builtin_tools_with_controller`]，但把 `session_env` 交给
/// `ToolsContext`，由 `BashTool` 注入 shell 子进程（如当前会话的 thread id）。
pub fn register_builtin_tools_with_controller_and_env(
    registry: &mut ToolRegistry,
    roots: Vec<PathBuf>,
    controller: SandboxController,
    sandbox_writable_roots: Vec<PathBuf>,
    session_env: Vec<(String, String)>,
) {
    register_builtin_tools_with_controller_env_and_image_dim(
        registry,
        roots,
        controller,
        sandbox_writable_roots,
        session_env,
        None,
    );
}

/// 默认只读根：仅用户技能目录（`yi_agent_paths::skills_dir()`），
/// **不**放行 `~/.yi-agent` 下的兄弟文件（`models.json` 等）。
fn default_read_only_roots() -> Vec<PathBuf> {
    yi_agent_paths::skills_dir().into_iter().collect()
}

/// 同 [`register_builtin_tools_with_controller_and_env`]，但可为 `view_image`
/// 注入「当前生效最大长边」的读取回调（`vision.max_image_dimension` 热生效）。
///
/// `None` 表示使用默认上限（`image_prep::DEFAULT_MAX_IMAGE_DIMENSION`）。
///
/// 只读根固定注入 [`default_read_only_roots`]（用户技能目录）；生产代码统一
/// 经此入口注册，从而都获得该默认只读根。
pub fn register_builtin_tools_with_controller_env_and_image_dim(
    registry: &mut ToolRegistry,
    roots: Vec<PathBuf>,
    controller: SandboxController,
    sandbox_writable_roots: Vec<PathBuf>,
    session_env: Vec<(String, String)>,
    image_max_dim: Option<ImageMaxDimResolver>,
) {
    register_builtin_tools_with_process_manager(
        registry,
        roots,
        controller,
        sandbox_writable_roots,
        session_env,
        image_max_dim,
        None,
    );
}

/// 同 [`register_builtin_tools_with_controller_env_and_image_dim`]，但可为 `bash`
/// 注入一个共享的 [`ProcessManager`]。
///
/// 注入后 `bash` 在前台等待预算耗尽时不再杀掉仍在跑的命令，而是把它移交给该
/// manager 托管（转后台并返回 `process_id`）；`None` 保持原行为（超时即终止）。
/// 生产路径传入的必须是**与 `register_process_tools` 及
/// `ToolSetup.process_manager` 相同的那个 `Arc`**，否则 `process_*` 工具看不到
/// `bash` 移交过来的进程。
pub fn register_builtin_tools_with_process_manager(
    registry: &mut ToolRegistry,
    roots: Vec<PathBuf>,
    controller: SandboxController,
    sandbox_writable_roots: Vec<PathBuf>,
    session_env: Vec<(String, String)>,
    image_max_dim: Option<ImageMaxDimResolver>,
    process_manager: Option<Arc<ProcessManager>>,
) {
    register_builtin_tools_with_options(
        registry,
        roots,
        default_read_only_roots(),
        controller,
        sandbox_writable_roots,
        session_env,
        image_max_dim,
        process_manager,
    );
}

/// [`register_builtin_tools_with_controller_env_and_image_dim`] 的底层实现：
/// 显式接受 `read_only_roots`（只进读工具的根集，绝不进写工具或 shell 沙箱），
/// 以及可选的共享 `process_manager`（注入 `bash` 用于自动转后台）。
// 8 个参数是各公开注册入口逐一透传的结果；打包成结构体只是把同一个参数表换个
// 写法，反而让每个调用点都要多写一层构造。仓内同类底层装配函数同样如此处理。
#[allow(clippy::too_many_arguments)]
fn register_builtin_tools_with_options(
    registry: &mut ToolRegistry,
    roots: Vec<PathBuf>,
    read_only_roots: Vec<PathBuf>,
    controller: SandboxController,
    sandbox_writable_roots: Vec<PathBuf>,
    session_env: Vec<(String, String)>,
    image_max_dim: Option<ImageMaxDimResolver>,
    process_manager: Option<Arc<ProcessManager>>,
) {
    // FS 读写根集 = 整集（关联根也进工具层）；`read_only_roots`（如 skills 目录）
    // 只供读工具使用，写/编辑工具严格限定在 `roots`；shell 沙箱的主根仍取
    // `ctx.root()`（主根），额外可写根只认调用方给的沙箱汇总项。
    let ctx = Arc::new(
        ToolsContext::with_roots_and_env(roots, session_env).with_read_only_roots(read_only_roots),
    );
    let sandbox = SandboxPolicy::with_controller(ctx.root(), sandbox_writable_roots, controller);
    // A read-only session has no write/edit tool surface, in addition to the
    // process-level file-write denial enforced for shell commands.
    registry.register(Arc::new(ReadTool::new(ctx.clone())));
    // Image viewing is read-only, so it stays available in read-only sessions.
    registry.register(Arc::new(match image_max_dim {
        Some(resolver) => ViewImageTool::with_max_dimension_resolver(ctx.clone(), resolver),
        None => ViewImageTool::new(ctx.clone()),
    }));
    // Document reading is read-only, so it stays available in read-only sessions too.
    registry.register(Arc::new(ReadDocumentTool::new(ctx.clone())));
    if sandbox.allows_writes() {
        registry.register(Arc::new(WriteTool::new(ctx.clone())));
        registry.register(Arc::new(EditTool::new(ctx.clone())));
    }
    registry.register(Arc::new(GlobTool::new(ctx.clone())));
    registry.register(Arc::new(GrepTool::new(ctx.clone())));
    let mut bash = BashTool::with_sandbox(ctx, sandbox);
    if let Some(manager) = process_manager {
        bash = bash.with_process_manager(manager);
    }
    registry.register(Arc::new(bash));

    // Web tools
    registry.register(Arc::new(WebFetchTool::new()));
    register_web_search_from(registry, &websearch_path());
}

/// 按配置注册网页搜索工具。
///
/// - 启动时 `enabled == false`：用户明确关掉了，不注册。
/// - 启动时 `enabled == true`（含首次无文件或尚未配 key）：注册热读配置的
///   `WebSearchTool::from_config_path`，每次调用实时读取 `websearch.json`，
///   在设置页保存 API Key 后当前会话立即生效。
pub fn register_web_search_from(registry: &mut ToolRegistry, path: &Path) {
    let cfg = web::config::load_websearch_config_from(path);
    if !cfg.enabled {
        return;
    }
    registry.register(Arc::new(WebSearchTool::from_config_path(
        path.to_path_buf(),
    )));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 注册入口按**根集**收参：主根之外的关联根同样进 FS 工具层（Task 3 的
    /// `ToolsContext::with_roots`），而 shell 沙箱的额外可写根另走一个参数。
    #[test]
    fn builtin_registration_accepts_a_root_set() {
        let primary = tempfile::TempDir::new().unwrap();
        let secondary = tempfile::TempDir::new().unwrap();
        let mut registry = yi_agent_core::ToolRegistry::new();
        register_builtin_tools_with_sandbox(
            &mut registry,
            vec![primary.path().to_path_buf(), secondary.path().to_path_buf()],
            SandboxMode::WorkspaceWrite,
            vec![secondary.path().to_path_buf()],
        );
        let names: Vec<String> = registry.schemas().into_iter().map(|s| s.name).collect();
        assert!(names.contains(&"write".to_string()));
    }

    #[tokio::test]
    async fn the_env_carrying_registration_reaches_the_bash_tool() {
        let tmp = tempfile::TempDir::new().unwrap();
        let switch = yi_agent_core::autonomy::YoloSwitch::new(false);
        let controller = SandboxController::new(switch, SandboxMode::WorkspaceWrite, false);
        let mut registry = yi_agent_core::ToolRegistry::new();
        register_builtin_tools_with_controller_and_env(
            &mut registry,
            vec![tmp.path().to_path_buf()],
            controller,
            Vec::new(),
            vec![("YI_AGENT_THREAD_ID".to_string(), "thread-abc".to_string())],
        );
        // 真实调用一次，证明 env 确实随注册入口一路到达 shell 子进程——
        // 只断言「bash 被注册」证明不了本函数承诺的那件事。
        let bash = registry.get("bash").expect("bash is registered");
        let result = bash
            .call(serde_json::json!({ "command": "echo $YI_AGENT_THREAD_ID" }))
            .await;
        assert!(!result.is_error, "bash failed: {:?}", result.content);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("thread-abc"), "env must reach the child: {s}");
        } else {
            panic!("expected text block");
        }
    }

    /// `register_builtin_tools_with_process_manager` 注入的同一个
    /// `Arc<ProcessManager>` 必须真的到达 `bash`：前台等待预算到期后不杀进程，
    /// 而是把它移交给 manager 托管，返回 `process_id` 并留下一条活跃记录。
    #[tokio::test]
    async fn builtin_registration_with_process_manager_enables_bash_auto_background() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pm = ProcessManager::new(tmp.path().to_path_buf());
        let controller = SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            SandboxMode::WorkspaceWrite,
            false,
        );
        let mut registry = yi_agent_core::ToolRegistry::new();
        register_builtin_tools_with_process_manager(
            &mut registry,
            vec![tmp.path().to_path_buf()],
            controller,
            Vec::new(),
            Vec::new(),
            None,
            Some(Arc::clone(&pm)),
        );

        let bash = registry.get("bash").expect("bash is registered");
        let result = bash
            .call(serde_json::json!({ "command": "sleep 3", "timeout": 1 }))
            .await;
        // Snapshot before shutting down: shutdown reaps the very process the
        // assertion is about.
        let listed = pm.list();
        // Always shut the manager down, even if an assertion below fails, so an
        // adopted `sleep 3` can never outlive this test.
        let shutdown = pm.shutdown().await;

        let text = match &result.content[0] {
            yi_agent_core::ContentBlock::Text(s) => s.clone(),
            other => panic!("expected text block, got {other:?}"),
        };
        assert!(!result.is_error, "bash must not fail: {text}");
        assert!(
            text.contains("process_id:"),
            "handoff must report a process_id: {text}"
        );
        assert_eq!(
            listed.len(),
            1,
            "adopted process must be registered: {listed:?}"
        );
        assert_eq!(
            listed[0].status,
            ProcessStatus::Running,
            "adopted process must still be running: {listed:?}"
        );
        assert!(shutdown.is_ok(), "shutdown failed: {shutdown:?}");
    }

    /// 关掉开关就不该注册任何搜索工具。
    #[test]
    fn a_disabled_config_registers_no_search_tool() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = dir.path().join("websearch.json");
        std::fs::write(&cfg, r#"{"enabled":false}"#).unwrap();
        let mut registry = yi_agent_core::ToolRegistry::new();
        register_web_search_from(&mut registry, &cfg);
        assert!(registry.get("web_search").is_none());
    }

    /// 开着但没有 key：仍注册，调用时回明确原因（而不是工具消失）。
    #[tokio::test]
    async fn enabled_without_a_key_registers_a_tool_that_explains_itself() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = dir.path().join("websearch.json");
        std::fs::write(
            &cfg,
            r#"{"enabled":true,"engines":{"bocha":{"api_key":""}}}"#,
        )
        .unwrap();
        // 保证测试不受本机真实环境变量影响。
        unsafe { std::env::remove_var("BOCHA_API_KEY") };

        let mut registry = yi_agent_core::ToolRegistry::new();
        register_web_search_from(&mut registry, &cfg);
        let tool = registry
            .get("web_search")
            .expect("must still be registered");
        let out = tool.call(serde_json::json!({"query": "x"})).await;
        assert!(out.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &out.content[0] {
            assert!(s.contains("not configured"), "got: {s}");
        } else {
            panic!("expected text block");
        }
    }

    /// 配了 key 就注册真实 provider（用不可达端点，断言错误来自 HTTP 而非
    /// 「未配置」——证明走的是 Bocha 通道）。
    #[tokio::test]
    async fn a_configured_key_registers_the_bocha_provider() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = dir.path().join("websearch.json");
        std::fs::write(
            &cfg,
            r#"{"enabled":true,"engines":{"bocha":{"api_key":"k","base_url":"http://127.0.0.1:1","count":9}}}"#,
        )
        .unwrap();
        let mut registry = yi_agent_core::ToolRegistry::new();
        register_web_search_from(&mut registry, &cfg);
        let tool = registry.get("web_search").expect("registered");
        let out = tool.call(serde_json::json!({"query": "x"})).await;
        assert!(out.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &out.content[0] {
            assert!(!s.contains("not configured"), "should have hit HTTP: {s}");
        } else {
            panic!("expected text block");
        }
    }

    /// 先在未配置 key 时注册工具，再落盘写入 key：同一个已注册工具实例必须立刻生效，
    /// 无需重新装配会话。
    #[tokio::test]
    async fn registered_web_search_tool_hot_reloads_after_saving_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = dir.path().join("websearch.json");
        std::fs::write(
            &cfg,
            r#"{"enabled":true,"engines":{"bocha":{"api_key":""}}}"#,
        )
        .unwrap();

        let mut registry = yi_agent_core::ToolRegistry::new();
        register_web_search_from(&mut registry, &cfg);
        let tool = registry.get("web_search").expect("registered");

        // 首次调用尚未配置 key。
        let before = tool.call(serde_json::json!({"query": "x"})).await;
        assert!(before.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &before.content[0] {
            assert!(s.contains("not configured"), "got: {s}");
        } else {
            panic!("expected text block");
        }

        // 落盘写入 key 与不可达端点；复用同一个 tool 应直接命中 HTTP 层而非「未配置」。
        std::fs::write(
            &cfg,
            r#"{"enabled":true,"engines":{"bocha":{"api_key":"k","base_url":"http://127.0.0.1:1","count":9}}}"#,
        )
        .unwrap();
        let after = tool.call(serde_json::json!({"query": "x"})).await;
        assert!(after.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &after.content[0] {
            assert!(
                !s.contains("not configured"),
                "should hot-reload and hit HTTP: {s}"
            );
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn builtin_registration_allows_reading_default_skills_dir_only() {
        let workspace = tempfile::TempDir::new().unwrap();
        let fake_instance = tempfile::TempDir::new().unwrap();
        let skills = fake_instance.path().join("skills");
        std::fs::create_dir_all(skills.join("demo")).unwrap();
        let skill_ref = skills.join("demo/reference.md");
        std::fs::write(&skill_ref, "skill reference content\n").unwrap();
        let sibling_secret = fake_instance.path().join("models.json");
        std::fs::write(&sibling_secret, r#"{"api_key":"secret"}"#).unwrap();

        let mut registry = yi_agent_core::ToolRegistry::new();
        let controller = SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            SandboxMode::WorkspaceWrite,
            false,
        );
        register_builtin_tools_with_options(
            &mut registry,
            vec![workspace.path().to_path_buf()],
            vec![skills.clone()],
            controller,
            Vec::new(),
            Vec::new(),
            None,
            None,
        );

        let read = registry.get("read").expect("read registered");
        let ok_res = read
            .call(serde_json::json!({ "path": skill_ref.to_string_lossy() }))
            .await;
        assert!(
            !ok_res.is_error,
            "reading skills_dir must succeed: {:?}",
            ok_res.content
        );

        let secret_res = read
            .call(serde_json::json!({ "path": sibling_secret.to_string_lossy() }))
            .await;
        assert!(secret_res.is_error, "sibling models.json must be rejected");

        let write = registry.get("write").expect("write registered");
        let write_res = write
            .call(serde_json::json!({
                "path": skills.join("demo/hack.md").to_string_lossy(),
                "content": "nope"
            }))
            .await;
        assert!(
            write_res.is_error,
            "writing inside skills_dir must be rejected"
        );
    }

    /// Restores `YI_AGENT_SKILLS_DIR` even when an assertion fails.
    struct SkillsDirEnvGuard {
        previous: Option<std::ffi::OsString>,
    }

    impl Drop for SkillsDirEnvGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var("YI_AGENT_SKILLS_DIR", value) },
                None => unsafe { std::env::remove_var("YI_AGENT_SKILLS_DIR") },
            }
        }
    }

    /// 真实生产注入路径：`register_builtin_tools_with_sandbox` →
    /// `default_read_only_roots()` → `yi_agent_paths::skills_dir()`。
    /// 只覆盖 `YI_AGENT_SKILLS_DIR`（不碰 `YI_AGENT_HOME`，以免改到
    /// `websearch_path()`），把伪 skills 目录放到临时目录里验证。
    #[tokio::test]
    async fn default_registration_injects_skills_dir_as_read_only_root() {
        let workspace = tempfile::TempDir::new().unwrap();
        let instance = tempfile::TempDir::new().unwrap();
        let skills = instance.path().join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let skill_ref = skills.join("ref.md");
        std::fs::write(&skill_ref, "skill reference content\n").unwrap();
        let sibling_secret = instance.path().join("models.json");
        std::fs::write(&sibling_secret, r#"{"api_key":"secret"}"#).unwrap();

        let _guard = SkillsDirEnvGuard {
            previous: std::env::var_os("YI_AGENT_SKILLS_DIR"),
        };
        unsafe { std::env::set_var("YI_AGENT_SKILLS_DIR", &skills) };

        let mut registry = yi_agent_core::ToolRegistry::new();
        register_builtin_tools_with_sandbox(
            &mut registry,
            vec![workspace.path().to_path_buf()],
            SandboxMode::WorkspaceWrite,
            Vec::new(),
        );

        let read = registry.get("read").expect("read registered");
        let ok_res = read
            .call(serde_json::json!({ "path": skill_ref.to_string_lossy() }))
            .await;
        assert!(
            !ok_res.is_error,
            "reading skills_dir must succeed: {:?}",
            ok_res.content
        );

        let secret_res = read
            .call(serde_json::json!({ "path": sibling_secret.to_string_lossy() }))
            .await;
        assert!(secret_res.is_error, "sibling models.json must be rejected");

        let write = registry.get("write").expect("write registered");
        let write_res = write
            .call(serde_json::json!({
                "path": skills.join("hack.md").to_string_lossy(),
                "content": "nope"
            }))
            .await;
        assert!(
            write_res.is_error,
            "writing inside skills_dir must be rejected"
        );
    }
}
