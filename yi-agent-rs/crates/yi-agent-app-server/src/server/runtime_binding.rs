//! 运行期绑定与进程级路径解析。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 1）。函数体未改，只把可见性
//! 收紧到 `pub(crate)`，并由 `server.rs` 统一 re-export 回 `crate::server::X`，
//! 使 `rpc/*` 与 `server/tests/*` 的既有路径继续解析。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use yi_agent_runtime::config::RuntimeConfig;

// 这些项仍定义在 `server.rs`（或后续搬到别的 server 子模块后由其 re-export），
// 一律走 `crate::server::` 路径引用，避免 `super::` 在后续搬移中静默改变含义。
use crate::server::{
    BuiltAgent, SessionAssembleContext, rebuild_thread_agent_with_theme, skills_home_from,
};

/// 生产环境的 `$HOME`。未设置时回退空路径——与 `resident_dir` 同一策略：宁可让
/// 路径解析落进一个无人读取的目录，也不要因为环境缺失让整个服务起不来。
pub(crate) fn home_dir() -> PathBuf {
    yi_agent_paths::os_home().unwrap_or_default()
}
/// 实例状态根。preferences、skills 等随实例走。
pub(crate) fn instance_home_dir() -> PathBuf {
    let home = yi_agent_paths::os_home();
    skills_home_from(
        std::env::var_os("YI_AGENT_HOME").as_deref(),
        home.as_deref().map(Path::as_os_str),
    )
}
/// `skill/*` 需要一个「home 形状」的目录（它自己会拼 `.yi-agent/skills`）。
/// 传实例状态根的父目录，结果与 `paths::skills_dir()` 一致。
pub(crate) fn skills_home_dir() -> PathBuf {
    yi_agent_store::paths::instance_root().unwrap_or_default()
}
/// The key that identifies one project directory across this process.
///
/// Runtime attach and every later lookup must agree on this value, so it is
/// computed in exactly one place. A path that exists canonicalizes whole, which
/// resolves symlinks and, on macOS, `/tmp` -> `/private/tmp`. A path that does
/// not exist yet still has to key the *same* before and after it is created, so
/// the deepest existing ancestor is canonicalized and the remaining components
/// are appended unchanged. Without that second half an absent directory keys as
/// its literal spelling while the same directory keys as its canonical path once
/// it exists -- two keys for one project, which makes delegation silently
/// disappear (attach stores one key, the lookup misses it) whenever the two
/// spellings differ.
pub(crate) fn project_key(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    loop {
        let Some(parent) = cursor.parent() else {
            return path.to_path_buf();
        };
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canonical) = std::fs::canonicalize(parent) {
            let mut key = canonical;
            for part in suffix.iter().rev() {
                key.push(part);
            }
            return key;
        }
        cursor = parent;
    }
}
/// 生产环境的 agent 工厂:按 thread 的 cwd 覆盖 workdir 与 yolo 后引导一个 agent。
///
/// `catalog` 在进程启动时经 `load_catalog()` 读入一次并共享;每次调用再按本次会话
/// 上下文中的 `model_ref`([`SessionAssembleContext`])解析 provider/api_url/
/// api_key/model 四个字段,使**整条会话**跑在清单条目的 url/key/model 上,而非
/// 全局 `cfg`(解析不中则原样回退 `cfg`)。
#[allow(dead_code)] // The static facade: tests and binding-less callers still use it.
pub(crate) fn production_factory(
    cfg: RuntimeConfig,
    theme: crate::theme_tool::ThemeHandle,
    catalog: Arc<yi_agent_runtime::models::CatalogWatcher>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &Path,
    crate::thread_store::ThreadMode,
    &SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    production_factory_with_binding(cfg, theme, catalog, None)
}

/// [`production_factory`]，但把进程级运行期设置绑定交给每个会话。
///
/// 绑定里只有共享的设置源与初始装配冻结的固定来源；设置键不含模型或凭据，
/// 因此本工厂按会话派生 `thread_cfg`（cwd / yolo / 关联根 / 模型条目）之后仍
/// 可以把同一个绑定克隆给每个会话，而不必逐会话重新 capture。
pub(crate) fn production_factory_with_binding(
    cfg: RuntimeConfig,
    theme: crate::theme_tool::ThemeHandle,
    catalog: Arc<yi_agent_runtime::models::CatalogWatcher>,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &Path,
    crate::thread_store::ThreadMode,
    &SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    move |session, cwd, mode, ctx| {
        let mut thread_cfg = cfg.clone();
        thread_cfg.workdir = cwd.to_path_buf();
        thread_cfg.yolo = mode == crate::thread_store::ThreadMode::Yolo;
        // 本会话的关联根（逐调用传入，不共享）。空 = 单根会话，与改动前一致。
        // **不得**把根集留在共享 `cfg` 里：本工厂按项目目录构建、被同目录多个会话
        // 共享，那样会让 A 会话的关联根泄漏给同目录的其它会话。
        thread_cfg.sandbox_writable_roots = ctx.extra_roots.clone();
        // 组长会话带角色提示词。它必须落在 `RuntimeConfig` 上（而不是事后往
        // `system_prompt` 追加）：live 设置源会用快照里的 `system_prompt` 整体
        // 覆盖静态值，只有进 composer 的 prompt 身份才能挺过第一次刷新。
        if ctx.is_lead {
            thread_cfg.role_prompt = Some(crate::lead::LEAD_SYSTEM_PROMPT.to_string());
        }
        let model_ref = ctx.model_ref.clone();
        // 取「当前」清单:运行期新增/修改的条目立刻可见(原先持启动快照)。
        let catalog = catalog.current();
        // 按本次会话解析 provider/api_url/api_key/model;不中则原样回退 cfg。
        let mut thread_cfg = yi_agent_runtime::models::resolve_effective(
            &thread_cfg,
            &catalog,
            model_ref.as_deref(),
        );
        // 会话 effort 覆盖（若有）优先于条目默认：`resolve_effective` 已带出条目
        // 的 `reasoning_effort`，仅当槽位**确有覆盖**（`Some(tier)`）时才覆盖它。
        // 槽位为 `None` 时一律保留条目默认 —— 这同时覆盖「新会话无覆盖」与「显式
        // 清除覆盖」：清除 = 回落条目默认（解析链第 2 级），而非不发该字段。二者
        // 必须一致，否则同一个 meta 在「活线程清除」（provider 自补条目档）与
        // 「resume 重建」两条路径上会有两种线上行为。
        if let Some(effort) = ctx.reasoning_effort.clone() {
            thread_cfg.reasoning_effort = Some(effort);
        }
        // Each session gets its own clone of the process-wide binding: the
        // shared source is the same `Arc`, so one save is visible to every live
        // thread, while the frozen source table is read-only and cheap to clone.
        //
        // `ctx.defer_tool_setup` 只应在**有绑定**时走延迟工具装配：延迟出口
        // (`bootstrap_agent_with_binding_deferred_tools`) 是带绑定变体，且生产宿主
        // 只有进程级绑定存在时才承诺随后会 `attach_delegation_async` 换上真实工具集。
        // 无绑定而置了 defer 时安全回退到普通 bootstrap（完整工具集，绝不空表）。
        let built = match (&binding, ctx.defer_tool_setup) {
            (Some(binding), true) => {
                yi_agent_runtime::bootstrap::bootstrap_agent_with_binding_deferred_tools(
                    &thread_cfg,
                    yi_agent_runtime::bootstrap::PermissionMode::Interactive,
                    binding.clone(),
                )?
            }
            (Some(binding), false) => yi_agent_runtime::bootstrap::bootstrap_agent_with_binding(
                &thread_cfg,
                yi_agent_runtime::bootstrap::PermissionMode::Interactive,
                binding.clone(),
            )?,
            (None, _) => yi_agent_runtime::bootstrap::bootstrap_agent(
                &thread_cfg,
                yi_agent_runtime::bootstrap::PermissionMode::Interactive,
            )?,
        };
        // 主题工具必须进每个 thread 的工具集;委派随后可能用
        // `wrap_for_delegation` 换掉 registry,那条路径([`build_runtime_tooling`])
        // 同样注册。`Agent::new` 会顺带清掉权限检查器,故重建后必须重新装上
        // (见 [`rebuild_thread_agent_with_theme`],否则非 git 目录会退化成不弹审批)。
        Ok(rebuild_thread_agent_with_theme(
            built,
            session,
            theme.clone(),
            ctx,
        ))
    }
}
