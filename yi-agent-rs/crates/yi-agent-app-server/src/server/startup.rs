//! 生产启动期的一次性工作与运行期装配（`run` / `serve_stdio_with_relay` / `serve_ws` 共用）。
//!
//! **硬不变量**：本模块只允许由生产入口调用，绝不进入测试接缝
//! （`serve_stdio` / `serve_scoped` / `serve_ws_body`）。`run_production_startup`
//! 里的 `spawn_resident_watch_loop` 会以 `current_exe()` 拉起真实 daemon——写进
//! 测试接缝会让 libtest 二进制递归地把自己当 daemon 跑起来。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use crate::server::RuntimeAttachments;
use crate::server::runtime_binding::production_factory_with_binding;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;

/// 会话 agent 工厂的统一类型：`serve()` 的 `build_agent` 参数。
pub(crate) type AgentFactory = Box<
    dyn Fn(
            Option<yi_agent_core::Session>,
            &Path,
            crate::thread_store::ThreadMode,
            &crate::server::SessionAssembleContext,
        ) -> anyhow::Result<crate::server::BuiltAgent>
        + Send
        + Sync,
>;

/// 启动期一次性工作与运行期装配的产物。
pub(crate) struct ProductionRuntime {
    pub(crate) attachments: RuntimeAttachments,
    pub(crate) factory: AgentFactory,
}

/// 统一的启动期一次性工作：四条生产入口（`run`、`serve_stdio_with_relay`、
/// `serve_ws` 与 `yi-agent web` 经 `serve_ws`）都只调这一份，保证不会漏掉任何一条。
///
/// 四项都是幂等的：
/// 1. 存量 `.env` 模型键 → 清单（一次性、幂等）；
/// 2. 旧常驻登记表 → 通用常驻登记（一次性、幂等；失败只 warn）；
/// 3. 清理历史后台值守 LaunchAgent（一次性、幂等；非阻塞；失败只 warn）；
/// 4. 会话期常驻自愈循环（每 ~30s 确保登记项目都有活着的 daemon）。
pub(crate) fn run_production_startup(resident_dir: &Path) {
    crate::server::migrate_legacy_model_keys_on_startup();
    crate::server::migrate_legacy_resident_requests_on_startup(resident_dir);
    crate::server::cleanup_legacy_watchman_on_startup();
    crate::server::spawn_resident_watch_loop(resident_dir.to_path_buf());
}

/// 生产路径的 `RuntimeAttachments` 装配：主题句柄、三个设置闸门（在
/// [`build_production_runtime`] 内加载）、信箱与功能开关。
///
/// `ws` 的测试注入工厂（`serve_ws_with_permission_agent`）也复用这一份，避免
/// 「生产装配」与「测试装配」各写一份而漂移。
pub(crate) fn production_attachments(
    theme: crate::theme_tool::ThemeHandle,
    binding: Option<RuntimeSettingsBinding>,
    resident_dir: PathBuf,
) -> RuntimeAttachments {
    RuntimeAttachments {
        runtimes: Arc::new(StdMutex::new(HashMap::new())),
        thread_roots: Arc::new(StdMutex::new(HashMap::new())),
        models_path: yi_agent_runtime::models::models_path(),
        websearch_path: yi_agent_tools::websearch_path(),
        settings_path: yi_agent_runtime::settings::settings_path(),
        // 本进程的绑定:内嵌项目 daemon 的 worker 工厂据此跟随保存。
        live_settings: binding,
        // 开关。生产构造点共用同一个入口，避免各写一份「怎么算」。
        lead_gate: crate::feature_gates::flag_gate(crate::feature_gates::LEAD_AGENT_FLAG),
        peer_inbox: crate::peer_messaging::PeerInbox::new(),
        peer_gate: crate::feature_gates::always_on(),
        // 中继由 `serve()` 按主循环的 `hub` 自建（进程内唯一一份）。
        peer_relay: None,
        persistent_gate: crate::feature_gates::flag_gate(
            crate::feature_gates::PERSISTENT_MODE_FLAG,
        ),
        auto_resume_gate: crate::feature_gates::always_on(),
        side_gate: crate::feature_gates::always_on(),
        kanban_gate: crate::feature_gates::always_on(),
        // ChatGPT 订阅 OAuth 仍是实验开关：每次调用重读 flags.json + 构建硬闸
        // （默认关）。开着的用户每请求现读，关掉即生效。
        chatgpt_subscription_oauth_gate: crate::feature_gates::flag_gate(
            crate::feature_gates::CHATGPT_SUBSCRIPTION_OAUTH_FLAG,
        ),
        // 凭证落在 `<instance_home>/chatgpt-oauth.json`；进程内按实例目录共享
        // 同一份管理器，因此与推理侧共用同一把刷新锁。
        chatgpt_token_manager: yi_agent_runtime::chatgpt_oauth::shared_token_manager(
            &crate::server::instance_home_dir(),
        ),
        // 引导读写的全局文件。生产 = 真实的 `~/.yi-agent`;测试由 harness
        // 注入隔离 tempdir。HOME 缺失回退空路径,与 `resident_dir` 同一策略。
        onboarding_preferences_path: crate::server::instance_home_dir().join("preferences.json"),
        resident_dir,
        skills_home: crate::server::skills_home_dir(),
        live_side_parents: None,
        side_bridge: None,
        theme,
        // 进程一条组长信箱,由 `serve` 的主循环消费。
        lead_inbox: crate::lead::LeadInbox::new(),
        lead_action_inbox: crate::lead::LeadActionInbox::new(),
        kanban_wake_override: None,
    }
}

/// 统一的生产运行期装配：初始化 `ThemeHandle`、加载三个运行期设置闸门
/// （`inference_telemetry` / `live_preview` / `ces_demo`）、创建 `CatalogWatcher`、
/// 构造 `RuntimeAttachments` 与 `production_factory_with_binding`。
///
/// `binding` 同时交给附件（内嵌项目 daemon 的 worker 工厂）与主工厂（本进程
/// 会话创建），`None` 与历史静态装配逐字一致。
pub(crate) fn build_production_runtime(
    cfg: &RuntimeConfig,
    binding: Option<RuntimeSettingsBinding>,
    resident_dir: PathBuf,
) -> ProductionRuntime {
    // 主题句柄:`ui/settings/read|write` 与每个 thread 的 `set_theme` 工具共用。
    // 工厂闭包 `'static`,拿不到主循环里的 `theme`;先克隆一份专供工厂。
    let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
    let theme_for_factory = theme.clone();
    crate::translate::set_inference_telemetry_enabled(
        crate::settings_store::load_inference_telemetry_enabled(&cfg.workdir),
    );
    crate::feature_gates::set_live_preview_enabled(crate::settings_store::load_live_stage_enabled(
        &cfg.workdir,
    ));
    crate::feature_gates::set_ces_demo_enabled(crate::settings_store::load_ces_demo_enabled(
        &cfg.workdir,
    ));
    // 清单按指纹跟随 `models.json`:运行期改条目,新建 thread 立刻用上新值。
    let catalog =
        yi_agent_runtime::models::CatalogWatcher::new(yi_agent_runtime::models::models_path());
    let attachments = production_attachments(theme, binding.clone(), resident_dir);
    let factory: AgentFactory = Box::new(production_factory_with_binding(
        cfg.clone(),
        theme_for_factory,
        catalog,
        binding,
    ));
    ProductionRuntime {
        attachments,
        factory,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_attachments_enables_peer_messaging_by_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let theme = crate::theme_tool::ThemeHandle::new(dir.path().to_path_buf());
        let attachments = production_attachments(theme, None, dir.path().to_path_buf());
        assert!(
            crate::feature_gates::is_enabled(Some(&attachments.peer_gate)),
            "session messaging is a default-on formal feature in production"
        );
    }

    #[test]
    fn production_attachments_enables_auto_resume_by_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let theme = crate::theme_tool::ThemeHandle::new(dir.path().to_path_buf());
        let attachments = production_attachments(theme, None, dir.path().to_path_buf());
        assert!(
            crate::feature_gates::is_enabled(Some(&attachments.auto_resume_gate)),
            "auto_resume_on_restart is a default-on formal feature in production"
        );
    }
}
