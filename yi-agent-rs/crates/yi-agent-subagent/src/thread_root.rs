//! One conversation's own application root on a shared project daemon.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use yi_agent_store::ipc::{IpcRequest, IpcResponse, send_request};

use crate::AttachedRoot;
use crate::binding::{RuntimeBinding, RuntimeHandle, is_liveness_error, is_stale_root_response};

/// 身份层失败时对模型说的话。
///
/// 不可重放的请求（发消息、spawn）遇到陈旧 root 时，重放会产生真实的第二次副作用，
/// 所以只做「丢弃缓存 + 修好运行时」，然后把下一步交给调用方。这句话必须说清
/// 「已经修好了、再来一次就行」，否则模型会以为这个能力坏了。
/// 传输层含糊失败时对模型说的话。
///
/// 修好运行时之后才走到这里，所以"再来一次"是真的可用；重点是先让调用方**检查**
/// 上一次到底有没有发生，而不是闭着眼睛重放一个有副作用的请求。
pub(crate) fn ambiguous_delivery_hint() -> &'static str {
    "the runtime connection was replaced, but this request is not safe to replay: \
     it may already have been applied before the response was lost. The conversation \
     root has been re-attached; check whether the change happened before retrying."
}

/// 这是否一个"请求根本没写出去"的失败。
///
/// `connect` 在写任何字节之前就失败了，所以服务端不可能已经执行它。与之相对的
/// `TimedOut` / `UnexpectedEof` / `TruncatedFrame` 都发生在写入之后：应答丢了，
/// 副作用可能已经发生，那才是真正含糊的情形。
fn never_left_the_client(error: &yi_agent_store::ipc::IpcError) -> bool {
    use yi_agent_store::ipc::IpcError;
    match error {
        // Only the errors a `connect` on a unix socket can produce before the request
        // is written. `ConnectionReset` / `ConnectionAborted` look similar but may
        // happen *during* a write that already reached the peer, so they stay on the
        // ambiguous side. `TimedOut` / `WouldBlock` / `UnexpectedEof` are read-side by
        // construction: the request was written, so its outcome is unknown.
        IpcError::Io(io) => matches!(
            io.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::NotConnected
        ),
        _ => false,
    }
}

/// [`never_left_the_client`] for tests that only need this classification.
///
/// Exposed rather than duplicated so the "a timeout is ambiguous" rule is
/// asserted against the real predicate: if a read deadline ever starts counting
/// as "never delivered", a single-shot write would be resent after a repair.
#[doc(hidden)]
pub fn never_left_the_client_for_test(error: &yi_agent_store::ipc::IpcError) -> bool {
    never_left_the_client(error)
}

/// 一条请求能否在身份层失败后被重发。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryPolicy {
    /// 请求本身幂等（只读查询，或在 daemon 侧按稳定键幂等）：可以安全重发。
    Idempotent,
    /// 请求会改变 daemon 状态（发消息、spawn、fork 上传）：绝不重发，
    /// 只修好运行时并把决定权交回调用方。
    SingleShot,
}

/// The stable attach key for one conversation's root.
///
/// The project key cannot be used: two conversations in one directory must get
/// two roots, or they share one `MAX_DIRECT_CHILDREN` budget. The thread id is
/// stable across retries and across a daemon restart, so re-attaching the same
/// conversation adopts its own root instead of minting a new one.
pub fn application_root_key(thread_id: &str) -> String {
    format!("thread:{thread_id}")
}

/// 一次 root 授权操作的稳定 id。
///
/// 由会话自己派生，而不是进程级的 `app-server:{pid}`：同一个 id 落到两个会话上，
/// guardian 会把第二次请求当成第一次的重试，两个会话于是争用同一个 root。会话 id
/// 在重试与重连之间不变，所以一次授权丢了再问一次仍解析到同一个 root。
pub fn managed_bind_operation_id(thread_id: &str) -> String {
    format!("managed-root:{thread_id}")
}

/// What a conversation asks the guardian to authorize.
///
/// One constructor, because the two halves of a managed start must agree on it *exactly*:
/// the frontend authorizes before it builds its root, and the root later resolves that
/// same authority. The daemon keys a reservation by root id and refuses a second intent
/// under the same `operation_id` that differs in any field. An authorization that named
/// the bare thread key while the root named `thread:<id>` therefore reserved one operation
/// twice with two different intents, and every managed `run` died with
/// `the daemon refused the install: OperationConflict` -- then reported it as
/// *this session has no brokered authority*.
pub fn root_bind_intent(
    thread_id: &str,
    workspace: PathBuf,
    extra_roots: Vec<PathBuf>,
) -> yi_agent_lifecycle::foreground::RootBindIntent {
    yi_agent_lifecycle::foreground::RootBindIntent {
        // Stable per conversation: a retried authorization resolves to the same
        // root instead of minting a second one.
        operation_id: managed_bind_operation_id(thread_id),
        thread_key: application_root_key(thread_id),
        workspace,
        extra_roots,
        previous_root_capability: None,
    }
}

/// Why a conversation's root could not be attached.
///
/// The two arms exist because they demand different responses: a managed admission
/// failure means the *deployment* did not authorize this conversation, and retrying it
/// unchanged cannot help; a daemon failure is the ordinary "the runtime said no" that
/// the caller already knows how to report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootAttachError {
    /// Managed admission failed before any attach was attempted.
    Managed(crate::managed_binding::ManagedAdmissionError),
    /// The daemon (or the transport to it) refused or could not answer.
    Daemon(String),
}

impl std::fmt::Display for RootAttachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Managed(error) => write!(f, "{error}"),
            Self::Daemon(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for RootAttachError {}

/// Whether an `AttachApplicationRoot` reply is the daemon's "this capability is
/// unknown to the current authorization ledger" refusal.
///
/// Matches both the current `Internal` wire code and `AuthorityDenied` (in case a
/// future daemon tightens the code) so a stale cached capability is revoked and
/// re-brokered cleanly.
fn is_unrecognized_root_capability_response(response: &IpcResponse) -> bool {
    matches!(
        response,
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::Internal
                | yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            message: Some(msg),
        } if msg.contains("no root authorization matches this capability")
    )
}

/// One conversation's own root on a shared project runtime.
///
/// The `RuntimeBinding` is shared (one daemon per project, self-healing); this
/// type owns only the root triple, so two conversations in one directory have
/// two independent root tasks and two independent child budgets.
pub struct ThreadRoot {
    binding: Arc<RuntimeBinding>,
    thread_id: String,
    project_dir: PathBuf,
    /// The shell-granted authority for this conversation, on a managed runtime.
    ///
    /// `None` is the embedded/TUI shape: there is no shell and no guardian broker, so
    /// the attach presents its own stable key and the daemon treats it as unmanaged.
    /// On a managed runtime the key it presents *is* a capability, so this must be the
    /// only source of it -- a path lookup here is what used to hand one project's
    /// capability to every conversation in it.
    managed: Option<Arc<crate::managed_binding::ManagedContext>>,
    /// This conversation's linked roots (the primary root excluded). Fixed when
    /// the root is created and re-sent verbatim on every re-attach.
    extra_roots: Vec<PathBuf>,
    /// The cached root triple together with the runtime generation it was minted
    /// against. The generation and the triple are stored as one value so the two
    /// can never be read apart: a root is only ever paired with the runtime that
    /// created it.
    cached: Mutex<Option<CachedRoot>>,
}

/// A conversation root plus the runtime generation that minted it.
struct CachedRoot {
    generation: u64,
    root: AttachedRoot,
}

/// Whether a cached root still belongs to the runtime the binding is currently
/// handing out.
///
/// A replacement daemon sweeps the previous daemon's roots away, so once the
/// binding installs a new runtime (`generation` moves on) any root minted
/// against the old one is dead and must be re-attached. Kept as a free function
/// so the rule is testable without a live daemon.
fn cached_root_is_live(cached_generation: u64, live_generation: u64) -> bool {
    cached_generation == live_generation
}

impl ThreadRoot {
    pub fn new(
        binding: Arc<RuntimeBinding>,
        thread_id: impl Into<String>,
        project_dir: PathBuf,
        extra_roots: Vec<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            binding,
            thread_id: thread_id.into(),
            project_dir,
            extra_roots,
            managed: None,
            cached: Mutex::new(None),
        })
    }

    /// The same conversation root, on a managed runtime that brokers authority.
    ///
    /// Separate constructor rather than an optional argument on [`Self::new`]: an
    /// embedded caller must not be able to half-configure a managed root, and a
    /// managed caller must not forget to. The two deployments fail differently and the
    /// type says which one is in play.
    pub fn managed(
        binding: Arc<RuntimeBinding>,
        thread_id: impl Into<String>,
        project_dir: PathBuf,
        extra_roots: Vec<PathBuf>,
        context: Arc<crate::managed_binding::ManagedContext>,
    ) -> Arc<Self> {
        Arc::new(Self {
            binding,
            thread_id: thread_id.into(),
            project_dir,
            extra_roots,
            managed: Some(context),
            cached: Mutex::new(None),
        })
    }

    /// The same conversation root, already attached under brokered authority.
    ///
    /// A managed frontend authorizes and attaches *before* it builds its tools, so the
    /// root it hands them already exists. Going through [`Self::attach_typed`] again
    /// would be a second attach for one conversation; filling the cache is what makes
    /// the tools adopt what the start already proved.
    ///
    /// `generation` comes from the binding the caller attached through, so the cached
    /// root is paired with the runtime that minted it. A later repair moves the
    /// generation on and the cache expires exactly like any other.
    pub fn managed_attached(
        binding: Arc<RuntimeBinding>,
        thread_id: impl Into<String>,
        project_dir: PathBuf,
        extra_roots: Vec<PathBuf>,
        context: Arc<crate::managed_binding::ManagedContext>,
        root: AttachedRoot,
        generation: u64,
    ) -> Arc<Self> {
        let thread_root = Arc::new(Self {
            binding,
            thread_id: thread_id.into(),
            project_dir,
            extra_roots,
            managed: Some(context),
            cached: Mutex::new(None),
        });
        *thread_root.lock_cached() = Some(CachedRoot { generation, root });
        thread_root
    }

    /// Whether this conversation attaches through shell-granted authority.
    pub fn is_managed(&self) -> bool {
        self.managed.is_some()
    }

    /// Wraps a root that already exists on a fixed runtime, without attaching.
    ///
    /// The TUI and the daemon's own workers own their daemon for the life of the
    /// process and were handed an already-attached root; they must not re-attach
    /// through the wire. The fixed binding reports generation 0 forever, so the
    /// root stays live and no repair is ever attempted.
    pub fn from_handle(binding: Arc<RuntimeBinding>, root: AttachedRoot) -> Arc<Self> {
        // The root's own session id is the only key available here, and for a
        // single-root host it is also the right one: nothing will attach a second
        // container for this process. A host that *does* know its conversation key
        // must use [`Self::adopt`] instead.
        let thread_id = root.session_id.clone();
        Self::adopt(binding, root, thread_id)
    }

    /// Wraps an already-attached root as *this conversation's* root.
    ///
    /// Separate from [`Self::from_handle`] because the two ids are not the same
    /// thing: `AttachedRoot::session_id` is the daemon's root session, which is
    /// minted fresh on every attach, while a conversation's application-root key
    /// is `thread:<thread_id>` -- stable across restarts and retries. Adopting
    /// with the session id would make this conversation's root a *second* task:
    /// the root the host attached (keyed by the thread) plus one derived from the
    /// session, so which task a later write names would depend on the path it
    /// took.
    ///
    /// A host that keys its application root by the conversation passes that key
    /// here, which is what makes the attached root and the conversation one task.
    pub fn adopt(
        binding: Arc<RuntimeBinding>,
        root: AttachedRoot,
        thread_id: impl Into<String>,
    ) -> Arc<Self> {
        let thread_id = thread_id.into();
        let project_dir = root.workspace.path.clone();
        // The TUI and the daemon's own workers are single-root by design: they
        // were handed one already-attached root, and there is no second root to
        // re-send.
        let thread_root = Self::new(binding, thread_id, project_dir, Vec::new());
        *thread_root.lock_cached() = Some(CachedRoot {
            generation: 0,
            root,
        });
        thread_root
    }

    fn lock_cached(&self) -> std::sync::MutexGuard<'_, Option<CachedRoot>> {
        self.cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The cached root if it still belongs to the live runtime, else `None`.
    ///
    /// Dropping a stale root here -- and never returning it -- is what keeps the
    /// `handle()` invariant: a root is only ever paired with the daemon that
    /// minted it.
    fn live_cached_root(&self, live_generation: u64) -> Option<AttachedRoot> {
        let mut cached = self.lock_cached();
        match cached.as_ref() {
            Some(entry) if cached_root_is_live(entry.generation, live_generation) => {
                Some(entry.root.clone())
            }
            Some(_) => {
                *cached = None;
                None
            }
            None => None,
        }
    }

    /// Attaches (or adopts) this conversation's root on the shared daemon.
    ///
    /// Idempotent: the stable key means a second call adopts the root the first
    /// one created, including after a daemon restart.
    pub fn attach(&self) -> Result<(), String> {
        self.attach_typed().map_err(|error| error.to_string())
    }

    /// [`Self::attach`] without flattening the two kinds of failure.
    ///
    /// Managed callers use this so "the shell never authorized this conversation"
    /// stays distinguishable from "the daemon refused the attach": only the first
    /// means the managed path itself is unusable.
    pub fn attach_typed(&self) -> Result<(), RootAttachError> {
        // Resolve the runtime first, then check the cache against exactly that
        // runtime: the check and the mint must agree on which daemon mints the
        // root, or a repair between the two would leave a root pointed at a
        // daemon that does not know it.
        let generation = self.binding.generation();
        if self.live_cached_root(generation).is_some() {
            return Ok(());
        }
        // The binding repairs and retries once on a liveness failure, so a daemon
        // that died while a root was cached is recovered instead of surfacing a
        // raw transport error. The generation comes back together with the answer,
        // naming the runtime that actually served this mint -- never a later one a
        // concurrent repair may have installed in the meantime.
        // On a managed runtime, a cached root capability can go stale when the
        // daemon is replaced/restarted (or its authorization ledger resets) while
        // `RootAuthorityStore` still holds the previous generation's entry. The
        // daemon answers `IpcResponse::Error { code: Internal, message: Some("no root authorization matches this capability") }`.
        // When that happens on a managed root, revoke the stale cached entry for
        // this thread and re-broker *once* so the conversation recovers transparently
        // instead of failing the turn with a raw daemon error.
        let mut rebrokered = false;
        let (response, generation, authorized_root) = loop {
            let (attach_key, authorized_root) = match self.managed.as_ref() {
                None => (application_root_key(&self.thread_id), None),
                Some(context) => {
                    let intent = self.bind_intent();
                    // A failure here is terminal for this attach. Returning a legacy key
                    // instead would be an unattributed attach on a managed daemon, which
                    // the daemon refuses anyway -- and it would refuse it later, with a
                    // message that does not name the real cause.
                    let entry = context
                        .resolve(&application_root_key(&self.thread_id), &intent)
                        .map_err(RootAttachError::Managed)?;
                    let authorized = entry.key.root_id.clone();
                    (entry.capability.expose().to_string(), Some(authorized))
                }
            };
            let (response, generation) = self
                .binding
                .send_with_generation(|_handle| IpcRequest::AttachApplicationRoot {
                    idempotency_key: attach_key.clone(),
                    workspace: self.project_dir.clone(),
                    // Re-sent on every attach, including a reconnect after a
                    // daemon replacement: the daemon records them on creation
                    // and restores them on adoption, so the session's root set
                    // cannot be lost by a retry.
                    extra_roots: self
                        .extra_roots
                        .iter()
                        .map(|path| path.to_string_lossy().to_string())
                        .collect(),
                    // A conversation root authenticates by its key -- the brokered
                    // capability -- so it names no client: the binding the daemon
                    // resolves already says whose root this is.
                    client_run_id: None,
                })
                .map_err(RootAttachError::Daemon)?;
            if let Some(context) = self.managed.as_ref()
                && is_unrecognized_root_capability_response(&response)
            {
                // Drop the stale/rejected entry either way so a later turn never
                // keeps presenting a capability the daemon already refused.
                context.revoke_thread(&application_root_key(&self.thread_id));
                if !rebrokered {
                    tracing::info!(
                        thread_id = %self.thread_id,
                        "daemon rejected cached root capability; revoking and re-brokering once"
                    );
                    rebrokered = true;
                    continue;
                }
            }
            break (response, generation, authorized_root);
        };
        let IpcResponse::ApplicationRootAttached {
            session_id,
            root_task_id,
            message_capability,
            workspace,
        } = response
        else {
            return Err(RootAttachError::Daemon(format!(
                "daemon rejected the conversation root: {response:?}"
            )));
        };
        // The daemon names the root it actually attached. On a managed runtime that
        // must be the root the shell authorized: a different id would mean the
        // capability resolved to a binding issued for something else, and caching it
        // would let this conversation act under an authority nobody granted it.
        if let Some(authorized) = authorized_root
            && root_task_id != authorized
        {
            // Forget the entry rather than keep it: it names a root the daemon will
            // never report, so every later attempt would fail the same way.
            if let Some(context) = self.managed.as_ref() {
                // By conversation, not by a hand-built key: the key has five fields and
                // a partial one matches nothing, which would leave the stale entry in
                // place and make every retry fail identically.
                context.revoke_thread(&application_root_key(&self.thread_id));
            }
            return Err(RootAttachError::Managed(
                crate::managed_binding::ManagedAdmissionError::ActualRootMismatch {
                    authorized,
                    actual: root_task_id,
                },
            ));
        }
        *self.lock_cached() = Some(CachedRoot {
            generation,
            root: AttachedRoot {
                session_id,
                task_id: root_task_id,
                capability: message_capability,
                workspace,
            },
        });
        Ok(())
    }

    /// The handle a delegation call should act as: the shared socket plus this
    /// conversation's own root triple.
    pub fn handle(&self) -> Result<RuntimeHandle, String> {
        // attach() mints or repairs the root against the live runtime, so the
        // root it leaves cached belongs to the live generation.
        self.attach()?;
        // Read the socket and the generation from one snapshot: if a repair lands
        // after this, the generation moves and the cache is invalidated, so the
        // next call re-attaches rather than serving a root this socket never knew.
        let (shared, generation) = self.binding.current_with_generation();
        let root = self
            .live_cached_root(generation)
            .ok_or_else(|| "the conversation root is not attached".to_string())?;
        Ok(RuntimeHandle {
            socket_path: shared.socket_path,
            workspace_root: shared.workspace_root,
            session_id: root.session_id,
            task_id: root.task_id,
            capability: root.capability,
        })
    }

    /// 这个会话根所属的项目目录。
    ///
    /// 回收空闲项目的 runtime 时要用它把挂在同一项目下的会话根按项目归类：
    /// 只摘 `runtimes` 表条目是不够的——`ThreadRoot` 自己也握着
    /// `Arc<RuntimeBinding>`，不摘掉这些引用，daemon 与监督线程根本不会停。
    pub fn project_dir(&self) -> &Path {
        &self.project_dir
    }

    /// What this conversation asks the guardian to authorize.
    ///
    /// The stable thread key is what the daemon reserves the root id against, and the
    /// workspace/extra_roots are the exact set this conversation will attach with. The
    /// guardian compares them with the attach, so a disagreement here would be caught
    /// at the daemon rather than silently binding one conversation's intent to
    /// another's root.
    fn bind_intent(&self) -> yi_agent_lifecycle::foreground::RootBindIntent {
        root_bind_intent(
            &self.thread_id,
            self.project_dir.clone(),
            self.extra_roots.clone(),
        )
    }

    /// This conversation's root task id, once attached.
    /// Where this conversation's runtime lives, when the binding knows.
    ///
    /// A host resolves the guardian through this. `None` is the honest answer for a
    /// binding that never learned a directory -- the TUI used to be that, which is why
    /// `RuntimeBinding::fixed_in` exists.
    pub fn runtime_directory(&self) -> Option<PathBuf> {
        self.binding.runtime_dir()
    }

    /// The conversation this root belongs to.
    ///
    /// Public because a host needs it to key per-conversation bookkeeping (the
    /// foreground driver's authorization cache, for one) without reaching into the
    /// struct's fields.
    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub fn root_task_id(&self) -> Option<String> {
        let generation = self.binding.generation();
        self.live_cached_root(generation).map(|root| root.task_id)
    }

    /// 以本会话 root 的身份发送一条请求；运行时失效时自愈一次并按 `policy` 决定
    /// 是否重发。
    ///
    /// 这是委派工具通往 wire 的唯一入口。`handle()` 只解析句柄、不处理失效，
    /// 七个工具过去各自 `handle()` + 裸 `send_request`，结果是**没人**处理失效。
    ///
    /// 三条分支：
    /// 1. 传输层失败（`is_liveness_error`）：`Idempotent` 修好运行时后重发一次；
    ///    `SingleShot` **只修连接，不重发**。`is_liveness_error` 也覆盖
    ///    `TimedOut` 和 `UnexpectedEof`：服务端可能已经执行完，只是应答没回来。
    ///    对 spawn/发消息这类请求，重发的代价是真实的第二次副作用。唯一例外是
    ///    "请求根本没写出去"（[`never_left_the_client`]），那种情形重发是安全的。
    /// 2. 身份层失败（`is_stale_root_response`）：daemon **明确拒绝**了这次请求
    ///    （root 属于旧 generation / 没有授权），也就是证明它没有执行。丢弃缓存
    ///    root、修好运行时后**一律重发一次**，`Idempotent` 与 `SingleShot` 相同：
    ///    拒绝是应答而不是丢失，重发不可能造成第二次副作用。这正是 `spawn_agent`
    ///    在 daemon 重启后还能继续工作的关键。
    /// 3. 其余：原样返回，绝不重试。
    pub(crate) fn send_as_root<F>(
        &self,
        policy: RetryPolicy,
        build: F,
    ) -> Result<IpcResponse, String>
    where
        F: Fn(&RuntimeHandle) -> IpcRequest,
    {
        let handle = self.handle()?;
        match send_request(&handle.socket_path, build(&handle)) {
            Ok(response) if is_stale_root_response(&response) => {
                // 先丢弃归属旧 runtime 的 root：无论接下来能否修好运行时，
                // 这个 root 都已经不能再用。
                *self.lock_cached() = None;
                // 修不好（fixed binding 没有 repair plan，或 repair 本身失败）时
                // **不能**把内部错误抛给模型：关于这次调用的事实是原始业务应答。
                if let Err(error) = self.binding.repair() {
                    tracing::debug!(%error, "could not repair the runtime for a stale root");
                    return Ok(response);
                }
                // 缓存已被清空，`handle()` 会先 `attach()` 再取句柄：重挂到
                // 修好后的 runtime 上。这里只重发一次，没有递归。
                let handle = self.handle()?;
                send_request(&handle.socket_path, build(&handle)).map_err(|e| e.to_string())
            }
            Ok(response) => Ok(response),
            Err(error) if is_liveness_error(&error) => {
                // **不能**直接 `handle()`：缓存 root 仍属于当前 generation，
                // `attach()` 会短路返回 Ok，重发于是又打向同一个死 socket——这正是
                // 要修的那个 bug。必须先 `repair()`（它推进 generation，使缓存失效），
                // 再重挂。
                if let Err(repair_error) = self.binding.repair() {
                    // fixed binding 无从 repair（TUI / daemon worker 的情形）。
                    // 这里返回**原始传输错误**，不要把内部措辞泄漏给模型；
                    // 跳过重发也不可能成功，发了只是多一次失败。
                    tracing::debug!(%repair_error, "could not repair a dead runtime");
                    return Err(error.to_string());
                }
                if policy == RetryPolicy::SingleShot && !never_left_the_client(&error) {
                    // 连接已修好，但这次请求的**结果未知**：服务端可能已执行而应答
                    // 丢失。自动重发会让 spawn/发消息发生第二次。
                    //
                    // 例外是"连都没连上"：`connect` 失败意味着一个字节都没写出去，
                    // 结果不可能是"未知"，重发是安全的。把它一并当成含糊失败会让
                    // "终端被关掉"这种最常见的失效形态变成永远无法自愈。
                    return Err(ambiguous_delivery_hint().to_string());
                }
                let handle = self.handle()?;
                send_request(&handle.socket_path, build(&handle)).map_err(|e| e.to_string())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    /// [`Self::send_as_root`] for integration tests.
    ///
    /// The production callers are the seven tools in `lib.rs`, which are the wrong
    /// layer for a test that only needs "what does this transport failure turn into
    /// under this policy". Exposing the seam rather than re-implementing the branch
    /// keeps the test honest: if the policy stops being consulted, this fails.
    #[doc(hidden)]
    pub fn send_as_root_for_test<F>(
        &self,
        policy: RetryPolicy,
        build: F,
    ) -> Result<IpcResponse, String>
    where
        F: Fn(&RuntimeHandle) -> IpcRequest,
    {
        self.send_as_root(policy, build)
    }

    /// Activates this conversation's root with its first objective. Idempotent
    /// at the daemon, so a re-run after a repair is safe.
    pub fn activate(&self, objective: &str) -> Result<(), String> {
        match self.send_as_root(RetryPolicy::Idempotent, |handle| {
            IpcRequest::ActivateApplicationRoot {
                session_id: handle.session_id.clone(),
                root_task_id: handle.task_id.clone(),
                capability: handle.capability.clone(),
                objective: objective.to_owned(),
            }
        }) {
            Ok(IpcResponse::ApplicationRootActivated) => Ok(()),
            Ok(other) => Err(format!(
                "daemon rejected the conversation activation: {other:?}"
            )),
            Err(error) => Err(error),
        }
    }

    /// Detaches this conversation's root. Best effort: a failure is a trace
    /// line, never an error that masks why the conversation is winding down.
    ///
    /// **不 attach、不 repair。** 过去的实现先 `handle()`（内部会 `attach()` →
    /// `binding.send`，失效即 repair），于是在 runtime 已退休时会冷启动一个
    /// daemon，并幂等地把本该删掉的 root 重建出来——「回收空闲项目」被这一步
    /// 直接抵消（见 `docs/bug-list.md` 的「监督线程只增不减」）。
    ///
    /// 缓存里没有属于当届 runtime 的 root 时，daemon 侧要么不认识它、要么整个
    /// runtime 都没了：这两种情况都没有东西可 detach。
    pub fn detach(&self) {
        let Some(root) = self.live_cached_root(self.binding.generation()) else {
            *self.lock_cached() = None;
            return;
        };
        let Ok(handle) = self.binding.current() else {
            return;
        };
        if let Err(error) = send_request(
            &handle.socket_path,
            IpcRequest::DetachApplicationRoot {
                session_id: root.session_id.clone(),
                root_task_id: root.task_id.clone(),
                capability: root.capability.clone(),
            },
        ) {
            tracing::warn!(%error, "could not detach the conversation root");
        }
        *self.lock_cached() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::RuntimeBinding;
    use yi_agent_core::subagent::task::WorkspaceLeaseId;
    use yi_agent_core::subagent::worker::WorkerWorkspace;

    fn fixed_binding() -> Arc<RuntimeBinding> {
        RuntimeBinding::fixed(RuntimeHandle {
            socket_path: PathBuf::from("/nonexistent/never-listening.sock"),
            workspace_root: PathBuf::from("/tmp/workspace"),
            session_id: "shared-session".into(),
            task_id: "shared-root".into(),
            capability: "shared-cap".into(),
        })
    }

    fn root(session: &str, task: &str) -> AttachedRoot {
        AttachedRoot {
            session_id: session.into(),
            task_id: task.into(),
            capability: "cap".into(),
            workspace: WorkerWorkspace {
                lease_id: WorkspaceLeaseId::new(),
                repository_root: PathBuf::from("/tmp/repo"),
                path: PathBuf::from("/tmp/repo"),
                branch: String::new(),
                parent_branch: String::new(),
                base_commit: String::new(),
            },
        }
    }

    #[test]
    fn a_cached_root_is_live_only_within_its_own_generation() {
        assert!(cached_root_is_live(0, 0));
        assert!(cached_root_is_live(3, 3));
        assert!(
            !cached_root_is_live(0, 1),
            "a repair that installed a new runtime must invalidate the old root"
        );
        assert!(!cached_root_is_live(2, 1));
    }

    #[test]
    fn a_repaired_runtime_drops_the_root_minted_before_it() {
        let root_handle = ThreadRoot::new(
            fixed_binding(),
            "thread-a",
            PathBuf::from("/tmp/p"),
            Vec::new(),
        );
        *root_handle.lock_cached() = Some(CachedRoot {
            generation: 0,
            root: root("session-before", "root-before"),
        });

        // Still the generation that minted it: the cached root survives.
        let live = root_handle
            .live_cached_root(0)
            .expect("the root belongs to generation 0");
        assert_eq!(live.task_id, "root-before");

        // A repair moved the binding to generation 1: the old root is gone and
        // must not be handed out again.
        assert!(
            root_handle.live_cached_root(1).is_none(),
            "a root minted before the repair must not be served"
        );
        assert!(
            root_handle.lock_cached().is_none(),
            "the stale root must be dropped, not merely skipped"
        );
    }

    #[test]
    fn attach_is_a_no_op_while_a_live_root_is_cached() {
        // The binding points at a socket nothing listens on, so any real IPC
        // would fail. A live cached root must short-circuit before touching it.
        let thread_root = ThreadRoot::new(
            fixed_binding(),
            "thread-a",
            PathBuf::from("/tmp/p"),
            Vec::new(),
        );
        *thread_root.lock_cached() = Some(CachedRoot {
            generation: 0,
            root: root("s", "adopted-root"),
        });
        assert!(
            thread_root.attach().is_ok(),
            "attach must adopt the live cached root without a round trip"
        );
        assert_eq!(thread_root.root_task_id().as_deref(), Some("adopted-root"));
    }

    /// A managed conversation with no authority installed and no broker fails as a
    /// *managed admission* error. It must not fall back to the legacy stable key:
    /// that would be an unattributed attach on a daemon that refuses them, and the
    /// caller would see a daemon rejection instead of the real cause.
    #[test]
    fn a_managed_root_without_authority_fails_as_managed_admission() {
        let mut store = crate::managed_binding::RootAuthorityStore::new();
        store
            .bind_epoch("epoch-1")
            .expect("the handshake fixed an epoch");
        let context = Arc::new(crate::managed_binding::ManagedContext::new(
            Arc::new(Mutex::new(store)),
            "/tmp/project/.yi-agent/runtime",
            "app-run-1",
        ));
        let thread_root = ThreadRoot::managed(
            fixed_binding(),
            "thread-a",
            PathBuf::from("/tmp/project"),
            Vec::new(),
            context,
        );
        assert!(thread_root.is_managed());
        match thread_root.attach_typed() {
            Err(RootAttachError::Managed(
                crate::managed_binding::ManagedAdmissionError::NoBroker,
            )) => {}
            other => panic!("expected a typed managed admission failure, got {other:?}"),
        }
        assert!(
            thread_root.lock_cached().is_none(),
            "a refused attach must not cache a root"
        );
    }

    /// Before the bootstrap fixed an epoch, nothing the shell sent can be trusted, so
    /// a managed attach refuses even when a broker is attached.
    #[test]
    fn a_managed_root_before_the_epoch_fails_closed() {
        let context = Arc::new(crate::managed_binding::ManagedContext::new(
            Arc::new(Mutex::new(crate::managed_binding::RootAuthorityStore::new())),
            "/tmp/project/.yi-agent/runtime",
            "app-run-1",
        ));
        let thread_root = ThreadRoot::managed(
            fixed_binding(),
            "thread-a",
            PathBuf::from("/tmp/project"),
            Vec::new(),
            context,
        );
        match thread_root.attach_typed() {
            Err(RootAttachError::Managed(
                crate::managed_binding::ManagedAdmissionError::NoBootstrapEpoch,
            )) => {}
            other => panic!("expected NoBootstrapEpoch, got {other:?}"),
        }
    }

    /// Each conversation asks under its own operation id. A shared process-wide id
    /// would make the guardian treat the second conversation as a retry of the first.
    #[test]
    fn managed_operation_ids_are_per_conversation() {
        assert_eq!(
            managed_bind_operation_id("thread-a"),
            "managed-root:thread-a"
        );
        assert_ne!(
            managed_bind_operation_id("thread-a"),
            managed_bind_operation_id("thread-b")
        );
        assert_ne!(
            managed_bind_operation_id("thread-a"),
            application_root_key("thread-a"),
            "the reservation key and the attach key answer different questions"
        );
    }

    #[test]
    fn a_conversation_key_is_stable_and_distinct_per_thread() {
        assert_eq!(application_root_key("thread-a"), "thread:thread-a");
        assert_eq!(application_root_key("thread-b"), "thread:thread-b");
        assert_eq!(
            application_root_key("thread-a"),
            application_root_key("thread-a"),
            "the same conversation must key the same root on every attempt"
        );
        assert_ne!(
            application_root_key("thread-a"),
            application_root_key("thread-b"),
            "two conversations must not share one root"
        );
    }

    /// The authorization and the attach must describe the *same* intent.
    ///
    /// The daemon reserves per root id and refuses a second intent under one
    /// `operation_id` that differs in any field (`OperationConflict`). A managed start
    /// that authorized the bare thread key while the root later resolved `thread:<id>`
    /// therefore reserved one operation twice with two intents, and the turn died as
    /// *this session has no brokered authority*. The two sides now share one
    /// constructor, so the agreement is a property of the code rather than of two
    /// call sites staying in step.
    #[test]
    fn the_authorized_intent_is_the_one_the_root_attaches_with() {
        let workspace = PathBuf::from("/tmp/project");
        let extras = vec![PathBuf::from("/tmp/extra")];
        let intent = root_bind_intent("run:1:abc", workspace.clone(), extras.clone());
        assert_eq!(intent.operation_id, managed_bind_operation_id("run:1:abc"));
        assert_eq!(
            intent.thread_key,
            application_root_key("run:1:abc"),
            "the reservation is keyed by the conversation key, not the bare thread id"
        );
        assert_eq!(intent.workspace, workspace);
        assert_eq!(intent.extra_roots, extras);
        assert_eq!(intent.previous_root_capability, None);
    }
    /// Minimal fake daemon over a Unix socket that answers `AttachApplicationRoot`
    /// requests with a scripted sequence of responses, recording every
    /// `idempotency_key` presented.
    fn spawn_scripted_attach_daemon(
        socket_path: &std::path::Path,
        responses: Vec<IpcResponse>,
    ) -> (
        std::thread::JoinHandle<Vec<String>>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = UnixListener::bind(socket_path).expect("bind fake daemon socket");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_thread = Arc::clone(&calls);
        let handle = std::thread::spawn(move || {
            let mut seen_keys = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().expect("accept attach connection");
                let mut line = String::new();
                BufReader::new(&stream)
                    .read_line(&mut line)
                    .expect("read IPC request");
                let envelope: serde_json::Value =
                    serde_json::from_str(line.trim()).expect("parse IPC request envelope");
                let request_id = envelope["request_id"]
                    .as_str()
                    .expect("request_id in envelope")
                    .to_string();
                let protocol_version = envelope["protocol_version"]
                    .as_u64()
                    .expect("protocol_version in envelope");
                let request: IpcRequest =
                    serde_json::from_value(envelope["command"].clone()).expect("parse IPC request");
                if let IpcRequest::AttachApplicationRoot {
                    idempotency_key, ..
                } = request
                {
                    seen_keys.push(idempotency_key);
                }
                calls_for_thread.fetch_add(1, Ordering::SeqCst);
                let reply = serde_json::json!({
                    "protocol_version": protocol_version,
                    "request_id": request_id,
                    "result": response,
                });
                writeln!(stream, "{reply}").expect("write IPC response");
                stream.flush().expect("flush IPC response");
            }
            seen_keys
        });
        (handle, calls)
    }

    struct ScriptedBroker {
        entries:
            Mutex<std::collections::VecDeque<yi_agent_lifecycle::production::RootAuthorityEntry>>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl ScriptedBroker {
        fn new(entries: Vec<yi_agent_lifecycle::production::RootAuthorityEntry>) -> Self {
            Self {
                entries: Mutex::new(entries.into()),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl crate::managed_binding::ManagedRootAuthority for ScriptedBroker {
        fn authorize(
            &self,
            _intent: &yi_agent_lifecycle::production::RootIntentRequest,
            _deadline: yi_agent_lifecycle::deadline::Deadline,
        ) -> Result<yi_agent_lifecycle::production::RootAuthorityEntry, String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.entries
                .lock()
                .expect("broker lock")
                .pop_front()
                .ok_or_else(|| "no more scripted authorizations".to_string())
        }
    }

    fn attached_response(root_id: &str) -> IpcResponse {
        IpcResponse::ApplicationRootAttached {
            session_id: "session-new".into(),
            root_task_id: root_id.into(),
            message_capability: "msg-cap-new".into(),
            workspace: WorkerWorkspace {
                lease_id: WorkspaceLeaseId::new(),
                repository_root: PathBuf::from("/tmp/project"),
                path: PathBuf::from("/tmp/project"),
                branch: String::new(),
                parent_branch: String::new(),
                base_commit: String::new(),
            },
        }
    }

    fn authority_entry(
        generation: &str,
        thread_id: &str,
        root_id: &str,
        cap: &str,
    ) -> yi_agent_lifecycle::production::RootAuthorityEntry {
        yi_agent_lifecycle::production::RootAuthorityEntry {
            key: yi_agent_lifecycle::production::RootAuthorityKey {
                scope_key: "/tmp/project/.yi-agent/runtime".into(),
                generation: generation.into(),
                client_run_id: "app-run-1".into(),
                thread_key: application_root_key(thread_id),
                root_id: root_id.into(),
            },
            capability: yi_agent_lifecycle::foreground::SecretCapability::new(cap),
        }
    }

    /// Regression test: when the daemon restarts/replaces and rejects a cached
    /// capability with `no root authorization matches this capability`, `attach_typed`
    /// must revoke the stale cached entry, broker a fresh capability once, and
    /// succeed against the new daemon.
    #[test]
    fn managed_attach_rebrokers_once_when_daemon_rejects_stale_capability() {
        let dir = tempfile::Builder::new()
            .prefix("stale-cap")
            .tempdir_in("/tmp")
            .expect("temp dir");
        let socket_path = dir.path().join("daemon.sock");
        let (daemon_handle, _calls) = spawn_scripted_attach_daemon(
            &socket_path,
            vec![
                IpcResponse::Error {
                    code: yi_agent_store::ipc::IpcErrorCode::Internal,
                    message: Some("no root authorization matches this capability".into()),
                },
                attached_response("root-gen-2"),
            ],
        );

        let mut store = crate::managed_binding::RootAuthorityStore::new();
        store.bind_epoch("epoch-1").expect("bind epoch");
        store
            .install_entry(authority_entry(
                "gen-1",
                "thread-a",
                "root-gen-1",
                "cap-stale",
            ))
            .expect("seed stale entry");

        let broker = Arc::new(ScriptedBroker::new(vec![authority_entry(
            "gen-2",
            "thread-a",
            "root-gen-2",
            "cap-fresh",
        )]));
        let context = Arc::new(
            crate::managed_binding::ManagedContext::new(
                Arc::new(Mutex::new(store)),
                "/tmp/project/.yi-agent/runtime",
                "app-run-1",
            )
            .with_broker(broker.clone()),
        );
        let binding = RuntimeBinding::fixed(RuntimeHandle {
            socket_path,
            workspace_root: PathBuf::from("/tmp/project"),
            session_id: "shared-session".into(),
            task_id: "shared-root".into(),
            capability: "shared-cap".into(),
        });
        let thread_root = ThreadRoot::managed(
            binding,
            "thread-a",
            PathBuf::from("/tmp/project"),
            Vec::new(),
            context,
        );

        thread_root
            .attach_typed()
            .expect("stale capability must be revoked and re-brokered once");
        assert_eq!(thread_root.root_task_id().as_deref(), Some("root-gen-2"));
        assert_eq!(broker.calls(), 1, "broker must be invoked exactly once");
        let seen_keys = daemon_handle.join().expect("daemon thread joined");
        assert_eq!(
            seen_keys,
            vec!["cap-stale".to_string(), "cap-fresh".to_string()]
        );
    }

    /// Safety bound: if the daemon also rejects the freshly brokered capability,
    /// `attach_typed` must stop after a single retry (no infinite retry loop) and
    /// drop the rejected entry so a future explicit retry starts clean.
    #[test]
    fn managed_attach_stops_after_one_rebroker_when_rejection_persists() {
        let dir = tempfile::Builder::new()
            .prefix("stale-cap-stop")
            .tempdir_in("/tmp")
            .expect("temp dir");
        let socket_path = dir.path().join("daemon.sock");
        let (daemon_handle, _calls) = spawn_scripted_attach_daemon(
            &socket_path,
            vec![
                IpcResponse::Error {
                    code: yi_agent_store::ipc::IpcErrorCode::Internal,
                    message: Some("no root authorization matches this capability".into()),
                },
                IpcResponse::Error {
                    code: yi_agent_store::ipc::IpcErrorCode::Internal,
                    message: Some("no root authorization matches this capability".into()),
                },
            ],
        );

        let mut store = crate::managed_binding::RootAuthorityStore::new();
        store.bind_epoch("epoch-1").expect("bind epoch");
        store
            .install_entry(authority_entry(
                "gen-1",
                "thread-a",
                "root-gen-1",
                "cap-stale",
            ))
            .expect("seed stale entry");

        let broker = Arc::new(ScriptedBroker::new(vec![
            authority_entry("gen-2", "thread-a", "root-gen-2", "cap-second"),
            authority_entry("gen-3", "thread-a", "root-gen-3", "cap-never-used"),
        ]));
        let context = Arc::new(
            crate::managed_binding::ManagedContext::new(
                Arc::new(Mutex::new(store)),
                "/tmp/project/.yi-agent/runtime",
                "app-run-1",
            )
            .with_broker(broker.clone()),
        );
        let binding = RuntimeBinding::fixed(RuntimeHandle {
            socket_path,
            workspace_root: PathBuf::from("/tmp/project"),
            session_id: "shared-session".into(),
            task_id: "shared-root".into(),
            capability: "shared-cap".into(),
        });
        let thread_root = ThreadRoot::managed(
            binding,
            "thread-a",
            PathBuf::from("/tmp/project"),
            Vec::new(),
            Arc::clone(&context),
        );

        let err = thread_root
            .attach_typed()
            .expect_err("persistent rejection must fail after one retry");
        assert!(
            err.to_string()
                .contains("no root authorization matches this capability"),
            "unexpected error: {err}"
        );
        assert_eq!(broker.calls(), 1, "must retry at most once");
        assert!(
            context
                .resolve_existing(&application_root_key("thread-a"))
                .is_none(),
            "rejected capability must not remain cached"
        );
        let seen_keys = daemon_handle.join().expect("daemon thread joined");
        assert_eq!(
            seen_keys,
            vec!["cap-stale".to_string(), "cap-second".to_string()]
        );
    }
}
