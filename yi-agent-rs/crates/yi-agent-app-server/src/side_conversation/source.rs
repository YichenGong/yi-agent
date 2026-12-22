//! 宿主侧的父来源解析：把「父 thread id」变成一个旁支可运行的
//! [`EffectiveSideSource`]。
//!
//! 两条路径，各自的硬约束完全不同：
//!
//! - **活跃父**（该 thread 正由本进程驱动）：只用内存里已经发布的那份来源。它的
//!   session 就是运行中 agent 的**同一个 `Arc`**，所以拷贝出来的是真正正在用的
//!   历史，而不是回读磁盘得到的近似值。
//! - **冷父**（没有 driver）：严格只读地解码持久状态（`ThreadStore`），用与普通
//!   装配同一套**无副作用**配置解析算出「若此刻正常启动会用什么配置」，整个读盘
//!   放进 `spawn_blocking`——它是同步 IO，在 Tokio worker 上跑会堵住运行时。
//!
//! 冷读这条路径最容易犯错的地方是「顺手做点本可以做的事」：`resume` 一下、修一下
//! `partial`、抢一下 writer lock、生成个标题。任何一件都会让「打开旁支」这个纯读
//! 动作改变父会话的磁盘状态，甚至在父正被别的进程写时把它卡住。所以这里**一律
//! 不做**，且用测试钉住。

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use yi_agent_core::{Agent, Session};
use yi_agent_runtime::bootstrap::{build_agent_config, build_provider, resolve_side_config};
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_runtime::side_conversation::{
    EffectiveSideSource, SideError, SideErrorReason, SideResult,
};

use crate::thread_store::ThreadStore;

/// 解析一个父 thread 的旁支来源。
///
/// 返回 `BoxFuture` 而不是 `async fn`：trait 对象里要能 await，且必须是 `Send`。
/// `'a` 只绑住 `parent`，实现方可以把 `self` 里的东西 `clone` 进 future——这正是
/// 活跃路径需要的（它要克隆 provider / session 的 `Arc`）。
pub trait SideParentResolver: Send + Sync {
    fn resolve<'a>(&'a self, parent: &'a str) -> BoxFuture<'a, SideResult<EffectiveSideSource>>;
}

/// A resolver that owns everything it needs and is `Clone`.
///
/// `SideManager::open` takes `resolve` by value (a concrete future), and the RPC
/// layer needs to hand one in from a spawned task. This newtype lets the bridge
/// keep one factory behind an `Arc` and still satisfy that signature.
#[derive(Clone)]
pub struct ParentResolver {
    inner: Arc<dyn SideParentResolver>,
}

impl ParentResolver {
    pub fn new(resolver: Arc<dyn SideParentResolver>) -> Self {
        Self { inner: resolver }
    }

    /// Resolve `parent` into a runnable side source.
    pub async fn resolve(&self, parent: &str) -> SideResult<EffectiveSideSource> {
        self.inner.resolve(parent).await
    }
}

/// 生产工厂：持有解析所需的全部依赖，**不**借用任何 `BuildAgent`。
///
/// 这一点是必须的：`BuildAgent<'a>` 借用了装配期的栈上配置，一旦被移进 spawn 的
/// task 就成了悬空引用。工厂只有拥有所有权的数据，才能被 `Arc` 起来跨 task 共享。
pub struct SideResolverFactory {
    /// 各项目按需装载的 runtime（模型目录、项目索引都从这里来）。
    pub runtime_dir: PathBuf,
    pub models_path: PathBuf,
}

impl SideResolverFactory {
    pub fn new(runtime_dir: impl Into<PathBuf>, models_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime_dir: runtime_dir.into(),
            models_path: models_path.into(),
        }
    }
}

/// 生产端的父来源解析:按 threadId 在工作区索引里定位它的 store,再严格冷读。
///
/// 活跃父优先:`LiveSideParents` 里若有发布器,直接取它的快照,不读盘。
pub struct WorkspaceResolver {
    workspaces: Arc<crate::workspace_index::WorkspaceIndex>,
    base: RuntimeConfig,
    /// Parents this process drives. Consulted first, so a side inherits the
    /// **running** history and provider rather than the last file flush.
    live: Arc<super::live_parents::LiveSideParents>,
}

impl WorkspaceResolver {
    pub fn new(
        workspaces: Arc<crate::workspace_index::WorkspaceIndex>,
        base: RuntimeConfig,
        live: Arc<super::live_parents::LiveSideParents>,
    ) -> Self {
        Self {
            workspaces,
            base,
            live,
        }
    }
}

impl SideParentResolver for WorkspaceResolver {
    fn resolve<'a>(&'a self, parent: &'a str) -> BoxFuture<'a, SideResult<EffectiveSideSource>> {
        Box::pin(async move {
            // A live parent is authoritative. Falling back to the cold path here
            // would hand the side a stale transcript (and a rebuilt provider) while
            // the real parent keeps running, which is the failure this branch
            // exists to prevent. If the live source is unusable, its error is the
            // honest answer: do not silently read the disk instead.
            if let Some(publisher) = self.live.get(parent) {
                return publisher.snapshot().await;
            }
            let store = crate::server::store_for(&self.workspaces, &self.base, parent);
            // Read the user's catalog once per resolve: it is the file the parent's
            // own start used, so a side selects the same entry. Tests construct
            // `ThreadStoreResolver` directly with an injected catalog instead, which
            // keeps them off the real `models.json`.
            ThreadStoreResolver::new(
                store,
                self.base.clone(),
                yi_agent_runtime::models::load_catalog(),
            )
            .resolve(parent)
            .await
        })
    }
}

/// 冷父的生成器：给定 store + 基础配置，严格读并解析。
///
/// `load_for_activation` 是**严格**读取：meta 存在却读不出来是错误，而不是被
/// 静默按日志重建。旁支是一个「要跑模型」的决定，不能建立在猜测上。
pub struct ThreadStoreResolver {
    store: Arc<ThreadStore>,
    base: RuntimeConfig,
    /// Injected so tests never read the developer's real `models.json`.
    catalog: yi_agent_runtime::models::ModelCatalog,
}

impl ThreadStoreResolver {
    pub fn new(
        store: Arc<ThreadStore>,
        base: RuntimeConfig,
        catalog: yi_agent_runtime::models::ModelCatalog,
    ) -> Self {
        Self {
            store,
            base,
            catalog,
        }
    }
}

impl SideParentResolver for ThreadStoreResolver {
    fn resolve<'a>(&'a self, parent: &'a str) -> BoxFuture<'a, SideResult<EffectiveSideSource>> {
        Box::pin(async move {
            let store = Arc::clone(&self.store);
            let parent_owned = parent.to_string();
            // 同步 SQLite 读盘不能跑在 Tokio worker 上：一份大历史足以把整个运行时
            // 的调度拖住（旧 `side_cold` 就这样干过）。`spawn_blocking` 把它挪到
            // 阻塞池；join 失败说明阻塞池被取消，当作「父不可用」。
            let loaded =
                tokio::task::spawn_blocking(move || store.load_for_activation(&parent_owned))
                    .await
                    .map_err(|error| {
                        SideError::new(
                            SideErrorReason::ParentNotStarted,
                            format!("无法读取父会话 {parent}：{error}"),
                        )
                    })?;
            let loaded = match loaded {
                Ok(Some(loaded)) => loaded,
                Ok(None) => {
                    return Err(SideError::new(
                        SideErrorReason::UnknownThread,
                        format!("找不到父会话 {parent}"),
                    ));
                }
                Err(error) => {
                    return Err(SideError::new(
                        SideErrorReason::ParentNotStarted,
                        format!("无法读取父会话 {parent}：{error}"),
                    ));
                }
            };
            cold_source_from_loaded(loaded, &self.base, &self.catalog, parent)
        })
    }
}

/// 从 `ThreadStore::load_for_activation` 的结果装配出来源。
///
/// 会做的：解析父的有效模型配置（不扫项目规则/skills）、构造独立的 session、
/// 装配 side 专属 system prompt。
/// 绝不会做的：调用 `resume`、登记 driver、`promote_partial`、写任何文件、连 MCP。
pub fn cold_source_from_loaded(
    loaded: crate::thread_store::LoadedThread,
    base: &RuntimeConfig,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    parent: &str,
) -> SideResult<EffectiveSideSource> {
    if loaded.messages.is_empty() {
        return Err(SideError::new(
            SideErrorReason::ParentNotStarted,
            yi_agent_runtime::side_conversation::PARENT_NOT_STARTED_MESSAGE,
        ));
    }

    // 预算检查必须在复制之前：一份 200 MiB 的历史本来就装不进旁支，先测量再决定
    // 要不要复制，比复制完再报错便宜得多。
    yi_agent_core::measure_messages(
        &loaded.messages,
        &yi_agent_core::ManagedRunLimits::side_defaults(),
    )
    .map_err(|error| {
        SideError::new(
            SideErrorReason::SnapshotTooLarge,
            format!("父会话历史超出旁支预算：{error}"),
        )
    })?;

    let cwd = PathBuf::from(&loaded.meta.cwd);
    // Match production_factory: the catalog display name selects a complete
    // provider configuration. meta.model is only the last displayed wire model;
    // copying it onto the unresolved base can send a side to the wrong endpoint.
    let effective = yi_agent_runtime::models::resolve_effective(
        base,
        catalog,
        loaded.meta.model_ref.as_deref(),
    );
    let config = resolve_side_config(
        &effective,
        &cwd,
        None,
        loaded.meta.reasoning_effort.as_deref(),
        loaded.meta.preserve_thinking,
    )
    .map_err(|error| {
        SideError::new(
            SideErrorReason::ParentNotStarted,
            format!("无法解析父会话配置 {parent}：{error}"),
        )
    })?;
    // 关联根在 runtime 配置里就是 `sandbox_writable_roots`（工具层与权限层共用
    // 同一份）。不带上它，父能读的目录在旁支里会忽然不存在。
    let mut config = config;
    config.sandbox_writable_roots = loaded.meta.extra_roots.iter().map(PathBuf::from).collect();

    assemble_cold_source(loaded.messages, config)
}

/// 从冷读快照装配出来源（已解析好配置的那一半）。
///
/// 保留这个入口是为了让测试可以在不依赖真实 `ThreadStore` 的情况下直接钉住
/// 「装配出的来源长什么样」。
pub fn assemble_cold_source(
    messages: Vec<yi_agent_core::Message>,
    config: RuntimeConfig,
) -> SideResult<EffectiveSideSource> {
    let provider = build_provider(&config).map_err(|error| {
        SideError::new(
            SideErrorReason::ParentNotStarted,
            format!("无法按父会话配置构建 provider：{error}"),
        )
    })?;

    // A cold parent has no rendered prompt to reuse, and re-rendering one here
    // would rescan project rules and skills — an external read the side must not
    // perform, and a source of drift between "what a side sees" and "what the
    // parent saw". Use only the user-configured prompt, then append the fixed side
    // policy: that is the whole of what a cold side may inherit.
    let side_config = yi_agent_core::side_agent_config(&build_agent_config(
        &config,
        config.system_prompt.clone(),
    ));

    let primary = config.workdir.clone();
    let session = Arc::new(std::sync::Mutex::new(Session::from_messages(messages)));

    Ok(EffectiveSideSource {
        session,
        provider,
        config: side_config,
        primary,
        revision: 1,
        generation: 1,
        provider_gate: None,
        // A cold parent has no running agent, so there is no published cache to
        // freeze. The assembled `for_side` config above is already the exact
        // prompt a side should inherit; nothing may rescan project rules later.
        effective_config: None,
    })
}

/// 从运行中的 agent 抽一份来源（活跃父路径）。
///
/// Everything comes from [`Agent::snapshot_bindings`]: the **same** session `Arc`
/// the parent is writing to, the **same** provider object, the parent's
/// admission gate, and the cache of the configuration the provider actually
/// received. Nothing is rebuilt from `RuntimeConfig` here — rebuilding would
/// produce a second provider with its own credentials and would silently rescan
/// project rules, which is exactly what a frozen snapshot must not do.
pub fn source_from_live_agent(
    agent: &Agent,
    primary: impl Into<PathBuf>,
) -> SideResult<EffectiveSideSource> {
    let bindings = agent.snapshot_bindings();
    // Clone under the lock and measure outside: `measure_messages` serialises
    // every message, and holding the parent's session lock for that would stall
    // its next turn. The returned source still shares `bindings.session` so
    // commits during an in-flight turn remain visible to `/side`.
    let history = {
        let guard = bindings
            .session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.messages().to_vec()
    };
    yi_agent_core::measure_messages(&history, &yi_agent_core::ManagedRunLimits::side_defaults())
        .map_err(|error| {
            SideError::new(
                SideErrorReason::SnapshotTooLarge,
                format!("父会话历史超出旁支预算：{error}"),
            )
        })?;
    // Note: an *empty* history is published, not rejected. A live parent is
    // authoritative even when it has nothing yet: falling through to the cold
    // path would read the file copy instead, which can be older than what the
    // running conversation already holds. `SideSourcePublisher::snapshot` is
    // what reports `parent_not_started`, so the error a side sees is the same
    // either way — it just cannot be a stale success.

    // `config` here is a starting value only: `snapshot()` replaces it with the
    // cached effective config before handing the source to a runner.
    let config = bindings
        .effective_config
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();

    Ok(EffectiveSideSource {
        session: bindings.session,
        provider: bindings.provider,
        config,
        primary: primary.into(),
        revision: 1,
        generation: 1,
        provider_gate: bindings.provider_gate,
        effective_config: Some(bindings.effective_config),
    })
}

#[cfg(test)]
mod tests;
