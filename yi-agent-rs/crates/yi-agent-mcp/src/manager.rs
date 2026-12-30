//! `McpManager`: owns configured servers, lazily connects, and dispatches calls.
//!
//! Connections are established on first `call_tool` and cached per server, so a
//! configured-but-unused server never spawns a child process. The master switch
//! and per-server switches are plain atomics, letting the UI toggle them from a
//! different task without locking.
//!
//! The connect handshake is bounded by `CONNECT_TIMEOUT` and each call by
//! `CALL_TIMEOUT`. Calls do not hold the per-server lock, so concurrent calls to
//! one server are not serialized; if a call fails at the transport layer the
//! connection is dropped and the call is retried once on a fresh connection.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde_json::Value;
use tokio::sync::Mutex;
use tracing::{info, warn};
use yi_agent_core::{Tool, ToolRegistry, ToolResult, ToolSource};

use crate::cache::{CacheLookup, CachedTool, McpCache, RETRY_AFTER_SECS, TTL_SECS};
use crate::config::{McpConfig, ServerConfig, Transport};
use crate::tool::McpTool;
#[cfg(windows)]
use crate::win_job;

/// Upper bound on a single remote tool call.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Upper bound on spawning a server and completing the MCP `initialize`
/// handshake. Bounds a server that starts but never finishes handshaking.
/// 当前 Unix 秒。整个 crate 只有这一处取真实时钟,其余全部接受 `now` 参数。
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Upper bound on the `tools/list` half of a cold cache probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// Upper bound on reaping a probed server's child process. A wedged `cancel()`
/// must not stall startup; if it fires we fall back to `RunningService`'s drop
/// path, which cancels the connection.
const REAP_TIMEOUT: Duration = Duration::from_secs(5);

/// A live client connection to one MCP server.
type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

/// A live connection together with the guard that owns its stdio child's
/// process group (Unix) or Job Object (Windows).
///
/// The guard lives exactly as long as the last handle to the connection, so
/// every teardown path — `shutdown()`, `reload()` dropping old entries, a
/// dead transport being discarded, or a cancelled handshake future — reaps any
/// grandchildren the child spawned.
struct Connection {
    client: Client,
    guard: StdioProcessGuard,
}

/// Owns the process-group / Job Object isolation of a spawned stdio MCP child.
///
/// On Unix the child leads its own process group (`pgid == child pid`); on
/// Windows it is assigned to a `KILL_ON_JOB_CLOSE` Job Object. Dropping the
/// guard (or calling [`Self::reap`]) force-kills the whole tree so
/// grandchildren spawned by `npx`/`uvx`/shell wrappers cannot outlive the
/// connection.
struct StdioProcessGuard {
    #[cfg(unix)]
    pgid: Option<u32>,
    #[cfg(windows)]
    job: Option<win_job::WinJob>,
}

impl StdioProcessGuard {
    /// A guard for transports with no child process (HTTP, test duplex seam).
    fn none() -> Self {
        Self {
            #[cfg(unix)]
            pgid: None,
            #[cfg(windows)]
            job: None,
        }
    }

    /// Records the just-spawned child's pid as its process group (Unix) or
    /// adopts it into a Job Object (Windows).
    fn from_pid(pid: Option<u32>) -> Self {
        #[cfg(unix)]
        {
            Self { pgid: pid }
        }
        #[cfg(windows)]
        {
            Self::adopt_windows(pid)
        }
    }

    /// Adopts a just-spawned suspended child into a Job Object and resumes it.
    ///
    /// Best effort, mirroring the supervisor's Job wrapper: if the job cannot
    /// be created or assigned, the child is resumed anyway (with a warning) so
    /// it runs without tree isolation. If that fallback resume also fails, the
    /// still-suspended child is terminated directly — leaving it suspended
    /// would wedge the subsequent `serve(transport)` handshake until
    /// `CONNECT_TIMEOUT`.
    #[cfg(windows)]
    fn adopt_windows(pid: Option<u32>) -> Self {
        let Some(pid) = pid else {
            return Self { job: None };
        };
        let job = match win_job::WinJob::new(true) {
            Ok(job) => job,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "could not create a Job Object for the MCP child; resuming it without one"
                );
                win_job::resume_or_terminate(pid, "job object creation failed");
                return Self { job: None };
            }
        };
        if let Err(error) = job.assign_pid(pid) {
            tracing::warn!(
                %error,
                "could not assign the MCP child to its Job Object; resuming it without one"
            );
            win_job::resume_or_terminate(pid, "job assignment failed");
            return Self { job: None };
        }
        if let Err(error) = win_job::resume_process_threads(pid) {
            tracing::warn!(%error, "could not resume the MCP child; terminating it");
            let _ = job.terminate(1);
        }
        Self { job: Some(job) }
    }

    /// Force-kills the whole process group / Job. Idempotent; also called from
    /// `Drop` so every teardown path reaps stragglers.
    fn reap(&self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // `kill(0, ..)` would signal our own process group and `-pgid`
            // must not overflow `pid_t`; neither is a valid child group leader.
            if let Ok(pgid) = libc::pid_t::try_from(pgid)
                && pgid > 0
            {
                // SAFETY: `-pgid` names the process group led by this session's
                // own child, created with `setpgid(0, 0)`; kill only sends a
                // signal.
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            let _ = job.terminate(1);
        }
    }
}

impl Drop for StdioProcessGuard {
    fn drop(&mut self) {
        self.reap();
    }
}

/// Put a stdio MCP child in its own process group (`setpgid(0, 0)`) and, on
/// Linux, arm `PR_SET_PDEATHSIG(SIGKILL)` so it dies with yi-agent even if the
/// parent crashes. The `getppid` check closes the fork→prctl race.
#[cfg(unix)]
fn configure_stdio_process_group(cmd: &mut tokio::process::Command) {
    #[cfg(target_os = "linux")]
    let parent_pid = unsafe { libc::getpid() };
    unsafe {
        cmd.pre_exec(move || {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    // The parent died between fork and prctl: do not linger.
                    libc::_exit(128 + libc::SIGKILL);
                }
            }
            Ok(())
        });
    }
}

/// One configured server: its config, switch state, advertised tools, and the
/// lazily-established connection. The `Arc` lets a call clone the client and
/// release the lock before awaiting the (long) network call; the lock is held
/// only to (re)connect and to swap the cached handle.
///
/// The client slot itself is shared (`Arc<Mutex<..>>`) because `reload()`
/// builds fresh `ServerEntry` values for every configured server: an unchanged
/// server carries its old slot over, so its live connection (and the
/// `StdioProcessGuard` owning the child's process group) survives the reload.
/// A changed or removed server leaves its old slot exclusive to the stale
/// entry, which `close_entry_client` then shuts down gracefully.
struct ServerEntry {
    config: ServerConfig,
    enabled: AtomicBool,
    tools: Vec<CachedTool>,
    client: Arc<Mutex<Option<Arc<Connection>>>>,
}

impl ServerEntry {
    fn new_client_slot() -> Arc<Mutex<Option<Arc<Connection>>>> {
        Arc::new(Mutex::new(None))
    }
}

/// 一次 reload 里单个 server 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerOutcome {
    pub name: String,
    /// 本次 reload 前不存在、现在存在。
    pub added: bool,
    /// 之前存在、现在被删除。
    pub removed: bool,
    /// 本次是否真的连上去探测过。
    pub probed: bool,
    /// 本轮因失败退避窗口而**没有**探测(区别于「配置未变,复用旧清单」)。
    pub skipped_backoff: bool,
    pub tool_count: usize,
    pub read_only_count: usize,
    /// 探测失败原因原文;`None` 表示成功(或未探测)。
    pub error: Option<String>,
}

/// 一次 reload 的汇总。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReloadReport {
    pub servers: Vec<ServerOutcome>,
}

impl ReloadReport {
    /// 本轮因失败退避窗口而跳过探测的 server 名。
    ///
    /// 手动 `reload` 时用来说明「为什么没刷新」:否则用户分不清「真没问题」
    /// 与「被退避挡住」。按名字排序,便于稳定展示。
    pub fn skipped_backoff_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .servers
            .iter()
            .filter(|s| s.skipped_backoff)
            .map(|s| s.name.as_str())
            .collect();
        names.sort_unstable();
        names
    }

    /// 全部 server 都没有探测错误。写盘成功与探测成功是两件事,由调用方分别呈现。
    pub fn all_ok(&self) -> bool {
        self.servers.iter().all(|s| s.error.is_none())
    }
}

/// Owns configured MCP servers and their connections.
pub struct McpManager {
    /// 配置快照。读路径 clone 出 `Arc` 后立即释放锁,**绝不跨 `.await` 持锁**
    /// (否则 future 不是 `Send`,`call_tool` 编不过)。
    servers: std::sync::RwLock<Arc<HashMap<String, Arc<ServerEntry>>>>,
    master_enabled: AtomicBool,
    /// 上一次 reload / 启动探测时读到的配置指纹;用于每轮开跑前的廉价变更检测。
    last_seen: std::sync::Mutex<Option<String>>,
}

impl McpManager {
    /// A manager with no servers and the master switch off.
    pub fn empty() -> Arc<Self> {
        Self::from_parts(HashMap::new(), false)
    }

    fn from_parts(servers: HashMap<String, Arc<ServerEntry>>, master: bool) -> Arc<Self> {
        Arc::new(Self {
            servers: std::sync::RwLock::new(Arc::new(servers)),
            master_enabled: AtomicBool::new(master),
            last_seen: std::sync::Mutex::new(None),
        })
    }

    /// 当前配置快照。clone 出 `Arc` 后立刻放开锁,调用方可以安全地 `.await`。
    fn snapshot(&self) -> Arc<HashMap<String, Arc<ServerEntry>>> {
        Arc::clone(&self.servers.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// 单个 server 的条目(先从快照 clone 出 `Arc`,不持锁)。
    fn entry(&self, server: &str) -> Option<Arc<ServerEntry>> {
        self.snapshot().get(server).cloned()
    }

    /// Build a manager from config, probing servers whose schema cache is
    /// missing or stale. Never fails on a single server: a probe failure is
    /// logged and that server's tool list is left empty.
    ///
    /// Successful probes are written back to the on-disk cache once, after the
    /// loop, so a partially-probed run does not leave the cache half-written.
    ///
    /// Servers are probed sequentially, so worst-case startup is
    /// `N * (CONNECT_TIMEOUT + PROBE_TIMEOUT + REAP_TIMEOUT)` (about `N * 55s`).
    /// Concurrent probing is a possible future improvement; it is intentionally
    /// not done here to keep startup simple and bounded.
    ///
    /// The returned `Result` only errors on runtime/setup failure, never on an
    /// individual server's probe.
    pub async fn load_and_probe(cfg: McpConfig, workdir: &Path) -> Result<Arc<Self>> {
        let mut cache = McpCache::load(workdir);
        let mut servers = HashMap::new();
        let mut cache_dirty = false;

        for (name, sc) in &cfg.mcp_servers {
            let now = now_unix();
            // 存量条目(无 probed_at)一次性迁移到 now:否则升级后第一条
            // needs_reload 会把它们全判成 Stale,同一轮集体重探(10 个 server
            // 串行就是 30~40 秒),看起来像「升级把软件搞坏了」。
            if cache.backfill_probed_at(name, now) {
                cache_dirty = true;
            }
            // 启动路径刻意**不**校验 TTL:过期条目照样直接用(决策 1)。
            // 但停用的 server 不该探——它根本不会注册成工具,探满 55s 纯浪费。
            let tools = match cache.cached_tools_ignoring_freshness(name, sc) {
                Some(t) => t.to_vec(),
                None if !cfg.enabled || !sc.enabled => Vec::new(),
                None => match probe_tools(sc).await {
                    Ok(probed) => {
                        cache.put(name, sc, probed.clone(), now);
                        cache_dirty = true;
                        probed
                    }
                    Err(e) => {
                        warn!(server = %name, error = %e, "MCP probe failed; server unavailable");
                        // 记下失败时刻:否则「只启动、不 reload」的 headless 场景下
                        // 退避永远不会开始计时,每轮都要重探一遍(最坏 55s)。
                        cache.note_failure(name, sc, now);
                        cache_dirty = true;
                        Vec::new()
                    }
                },
            };
            servers.insert(
                name.clone(),
                Arc::new(ServerEntry {
                    config: sc.clone(),
                    enabled: AtomicBool::new(sc.enabled),
                    tools,
                    client: ServerEntry::new_client_slot(),
                }),
            );
        }

        if cache_dirty && let Err(e) = cache.save(workdir) {
            warn!(error = %e, "failed to persist MCP cache");
        }

        let manager = Self::from_parts(servers, cfg.enabled);
        // 记下启动时的指纹:否则第一轮热重载检测会把它误判成「配置变了」,
        // 白跑一次 reload(还可能是 55s 的探测)。
        if let Some(fp) = manager.config_fingerprint(workdir) {
            *manager.last_seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(fp);
        }
        Ok(manager)
    }

    /// A server is effective only when both the master switch and its own
    /// switch are on.
    pub fn is_effective(&self, server: &str) -> bool {
        self.master_enabled.load(Ordering::Relaxed)
            && self
                .entry(server)
                .map(|e| e.enabled.load(Ordering::Relaxed))
                .unwrap_or(false)
    }

    /// 重读 `.yi-agent/mcp.json` 并同步内存快照。
    ///
    /// **只探测新增或配置变化过的 server**:配置没变的沿用旧工具清单,不重探
    /// (探测会 spawn 子进程,首次 `npx` 拉包最坏要 55s)。
    ///
    /// 单个 server 的探测失败**不会**被吞掉:原因原文写进 `ServerOutcome::error`,
    /// 由调用方回传给模型。写盘(cache)失败只 warn,不影响本次内存快照。
    pub async fn reload(&self, workdir: &Path, now: i64) -> ReloadReport {
        let cfg = match McpConfig::load(workdir) {
            Ok(Some(c)) => c,
            Ok(None) => McpConfig::default(),
            Err(e) => {
                return ReloadReport {
                    servers: vec![ServerOutcome {
                        name: "<config>".into(),
                        added: false,
                        removed: false,
                        probed: false,
                        skipped_backoff: false,
                        tool_count: 0,
                        read_only_count: 0,
                        error: Some(format!("{e:#}")),
                    }],
                };
            }
        };

        let old = self.snapshot();
        let mut cache = McpCache::load(workdir);
        let mut cache_dirty = false;
        let mut next: HashMap<String, Arc<ServerEntry>> = HashMap::new();
        let mut out = Vec::new();
        // Old entries replaced by a changed config or removed from `mcp.json`.
        // Their live connections must be closed explicitly (bounded by
        // `REAP_TIMEOUT`) so a replaced server's process tree does not outlive
        // the reload.
        let mut stale: Vec<(String, Arc<ServerEntry>)> = Vec::new();

        for (name, sc) in &cfg.mcp_servers {
            // 存量条目迁移:缺 probed_at 的填成 now(一次性,不探测)。
            if cache.backfill_probed_at(name, now) {
                cache_dirty = true;
            }

            let previous = old.get(name);
            let reusable = previous.filter(|e| e.config == *sc);
            if let Some(prev) = previous
                && prev.config != *sc
            {
                stale.push((name.clone(), Arc::clone(prev)));
            }
            let probe_allowed = cfg.enabled && sc.enabled;

            // 开关关闭:不探测、不写 failed_at,工具按「内存快照 → 磁盘缓存 → 空」回落。
            let (tools, probed, error, skipped_backoff) = if !probe_allowed {
                let t = match reusable {
                    Some(e) if !e.tools.is_empty() => e.tools.clone(),
                    _ => cache
                        .cached_tools_ignoring_freshness(name, sc)
                        .map(<[CachedTool]>::to_vec)
                        .unwrap_or_default(),
                };
                (t, false, None, false)
            } else {
                // 先把判定结果拷成 owned 值,再动 cache(否则 `Fresh` 借来的切片
                // 会与后面的 `cache.put` / `note_failure` 冲突)。
                let lookup = cache.lookup(name, sc, now, TTL_SECS, RETRY_AFTER_SECS);
                // `Fresh` 用**磁盘**清单(跨进程同步:进程 A 写的新清单,进程 B 必须
                // 读到)。这里不能要求 `reusable` 存在——内存里没有条目时同样该用磁盘。
                let fresh = match lookup {
                    CacheLookup::Fresh(disk) => Some(disk.to_vec()),
                    _ => None,
                };
                let backed_off = matches!(lookup, CacheLookup::BackedOff);

                if let Some(disk) = fresh {
                    (disk, false, None, false)
                } else if backed_off {
                    // `BackedOff`:刚失败过,不探测。数据源是**内存快照**(磁盘可能
                    // 因 save 失败而缺失或更旧),没有内存快照才退到磁盘旧清单。
                    let t = match &reusable {
                        Some(e) if !e.tools.is_empty() => e.tools.clone(),
                        _ => cache
                            .cached_tools_ignoring_freshness(name, sc)
                            .map(<[CachedTool]>::to_vec)
                            .unwrap_or_default(),
                    };
                    (t, false, None, true)
                } else {
                    match probe_tools(sc).await {
                        Ok(probed_tools) => {
                            cache.put(name, sc, probed_tools.clone(), now);
                            cache_dirty = true;
                            (probed_tools, true, None, false)
                        }
                        Err(e) => {
                            // 保留旧清单:内存快照优先(它才是 agent 当前在用的那批),
                            // 其次磁盘缓存。若反过来,磁盘缓存缺失时会把可用工具清成 0 个。
                            let fallback = match &reusable {
                                Some(entry) if !entry.tools.is_empty() => Some(entry.tools.clone()),
                                _ => cache
                                    .cached_tools_ignoring_freshness(name, sc)
                                    .map(<[CachedTool]>::to_vec),
                            };
                            // 记下失败时刻,让下一轮 reload 在退避窗口内跳过探测。
                            // 不写 probed_at:失败不能把「已过期」固化成「新鲜」。
                            cache.note_failure(name, sc, now);
                            cache_dirty = true;
                            (
                                fallback.unwrap_or_default(),
                                true,
                                Some(e.to_string()),
                                false,
                            )
                        }
                    }
                }
            };

            let read_only_count = tools.iter().filter(|t| t.read_only).count();
            out.push(ServerOutcome {
                name: name.clone(),
                added: previous.is_none(),
                removed: false,
                probed,
                skipped_backoff,
                tool_count: tools.len(),
                read_only_count,
                error,
            });

            let enabled = match previous {
                None => sc.enabled,
                Some(e) => {
                    let runtime = e.enabled.load(Ordering::Relaxed);
                    if e.config.enabled == sc.enabled {
                        runtime
                    } else {
                        sc.enabled
                    }
                }
            };
            // An unchanged server keeps its live connection across the reload:
            // the same slot is carried into the new entry, so a running call
            // (or the cached client) is not silently dropped — and a dropped
            // `Connection` would bypass `close_entry_client`'s graceful
            // `client.cancel()` and SIGKILL the stdio child immediately.
            let client = match reusable {
                Some(e) => Arc::clone(&e.client),
                None => ServerEntry::new_client_slot(),
            };
            next.insert(
                name.clone(),
                Arc::new(ServerEntry {
                    config: sc.clone(),
                    enabled: AtomicBool::new(enabled),
                    tools,
                    client,
                }),
            );
        }

        // 被删掉的 server:只报 removed,不写缓存(它已经不在配置里)。
        for (name, prev) in old.iter() {
            if !cfg.mcp_servers.contains_key(name) {
                stale.push((name.clone(), Arc::clone(prev)));
                out.push(ServerOutcome {
                    name: name.clone(),
                    added: false,
                    removed: true,
                    probed: false,
                    skipped_backoff: false,
                    tool_count: 0,
                    read_only_count: 0,
                    error: None,
                });
            }
        }

        if cache_dirty && let Err(e) = cache.save(workdir) {
            warn!(error = %e, "failed to persist MCP cache after reload");
        }
        self.master_enabled.store(cfg.enabled, Ordering::Relaxed);
        *self.servers.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
        // Close the replaced/removed servers' connections only after the swap:
        // a still-running call can keep a clone alive, and the swap guarantees
        // no new call can acquire the old entry.
        for (name, entry) in stale {
            close_entry_client(&name, &entry).await;
        }
        if let Some(fp) = self.config_fingerprint(workdir) {
            *self.last_seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(fp);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        ReloadReport { servers: out }
    }

    /// 读一次 `mcp.json`,同时拿到指纹与解析后的配置。
    ///
    /// 拆出来是为了让 [`needs_reload`](Self::needs_reload) 不必读两遍盘:
    /// 指纹比较与逐 server 判定用的是同一份解析结果。
    pub fn fingerprint_and_config(&self, workdir: &Path) -> Option<(String, McpConfig)> {
        let text = std::fs::read_to_string(crate::config::config_path(workdir)).ok()?;
        let cfg: McpConfig = serde_json::from_str(&text).ok()?;
        let fp = crate::cache::fingerprint_for_manager(&cfg);
        Some((fp, cfg))
    }

    /// 当前磁盘配置的指纹;文件缺失或坏 JSON 时返回 `None`(调用方据此决定是否 reload)。
    pub fn config_fingerprint(&self, workdir: &Path) -> Option<String> {
        self.fingerprint_and_config(workdir).map(|(fp, _)| fp)
    }

    /// 上一次 reload / 启动探测时读到的配置指纹。
    pub fn last_seen_fingerprint(&self) -> Option<String> {
        self.last_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 每轮开跑前:是否需要重新 `reload`。
    ///
    /// 判据必须与 [`reload`](Self::reload) 的短路逐条对齐——`reload` 不会做任何事
    /// 的 server,就不能成为触发条件,否则每轮空转(还可能每轮重建一次 agent)。
    pub fn needs_reload(&self, workdir: &Path, now: i64) -> bool {
        // 整个函数只读一次 mcp.json:解析结果同时用于指纹比较与逐 server 判定。
        let current = self.fingerprint_and_config(workdir);

        // 1. 指纹变了 ⇒ 一定重载(含「文件从有到无 / 从无到有」)
        let last = self.last_seen_fingerprint();
        let changed = match (&current, &last) {
            (None, None) => false,
            (Some((fp, _)), Some(prev)) => fp != prev,
            _ => true,
        };
        if changed {
            return true;
        }

        // 2. 配置没变,但某个 server 的条目已过期且允许重试 ⇒ 也要重载
        let Some((_, cfg)) = current else {
            return false;
        };
        // 总开关关闭 ⇒ reload 整段不探测,不能成为触发条件
        if !cfg.enabled {
            return false;
        }
        let cache = McpCache::load(workdir);
        cfg.mcp_servers.iter().any(|(name, sc)| {
            // 停用的 server 由 reload 短路、永不探测 ⇒ 不能触发 reload
            sc.enabled
                && matches!(
                    cache.lookup(name, sc, now, TTL_SECS, RETRY_AFTER_SECS),
                    CacheLookup::Stale
                )
        })
    }

    pub fn set_master(&self, on: bool) {
        self.master_enabled.store(on, Ordering::Relaxed);
    }

    pub fn master(&self) -> bool {
        self.master_enabled.load(Ordering::Relaxed)
    }

    /// Toggle a single server. Errors if the server is not configured.
    pub fn set_server(&self, server: &str, on: bool) -> Result<()> {
        let entry = self
            .entry(server)
            .ok_or_else(|| anyhow!("unknown MCP server: {server}"))?;
        entry.enabled.store(on, Ordering::Relaxed);
        Ok(())
    }

    /// Configured server names, sorted for stable display.
    pub fn server_names(&self) -> Vec<String> {
        let mut v: Vec<_> = self.snapshot().keys().cloned().collect();
        v.sort();
        v
    }

    /// `(server name, effective on/off)` for every configured server.
    pub fn status(&self) -> Vec<(String, bool)> {
        self.server_names()
            .into_iter()
            .map(|n| {
                let on = self.is_effective(&n);
                (n, on)
            })
            .collect()
    }

    /// All qualified tool names this manager could register, regardless of
    /// switch state. Used to unregister tools when a server is toggled.
    ///
    /// The server name is the config map key, matching `enabled_tools`, not the
    /// command (`npx`) which is only how the server is launched.
    pub fn all_tool_names(&self) -> Vec<String> {
        let snapshot = self.snapshot();
        snapshot
            .iter()
            .flat_map(|(name, e)| {
                e.tools
                    .iter()
                    .map(move |t| crate::naming::qualified_name(name, &t.name))
            })
            .collect()
    }

    /// Adapters for every tool on currently-effective servers.
    pub fn enabled_tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        let mut out: Vec<Arc<dyn Tool>> = Vec::new();
        let snapshot = self.snapshot();
        for (name, entry) in snapshot.iter() {
            if !self.is_effective(name) {
                continue;
            }
            for t in &entry.tools {
                let tool = McpTool::new(
                    name.clone(),
                    t.name.clone(),
                    t.description.clone().unwrap_or_default(),
                    t.input_schema.clone(),
                    t.read_only,
                    Arc::clone(self),
                );
                out.push(Arc::new(tool));
            }
        }
        out
    }

    /// `registry` 是否落后于当前内存快照(也就是「生效的 MCP 工具集合」)。
    ///
    /// `needs_reload` 只看「磁盘配置是否变过」,但那是一个**代理指标**,会被
    /// 「别处已经 reload 过」骗过:`mcp_reload` 工具在**本轮内**就调用了
    /// [`reload`](Self::reload),把 `last_seen` 指纹推进到最新值。下一轮开跑前
    /// `needs_reload` 因此返回 `false`,而 agent 手里的 `ToolRegistry` 还是旧的
    /// ——新工具明明已经在快照里,却永远注册不进去,只有等缓存过期(24h)或进程
    /// 重启才自愈。
    ///
    /// 这里直接比较「生效工具名集合」与 registry 里 `ToolSource::Mcp` 的名字,
    /// 不依赖任何指纹代理:无论快照是被这个工具、设置页还是另一个 thread 更新的,
    /// 只要 registry 与它不一致就返回 `true`。
    pub fn needs_registry_refresh(self: &Arc<Self>, registry: &ToolRegistry) -> bool {
        let expected: std::collections::BTreeSet<String> = self
            .enabled_tools()
            .iter()
            .map(|t| t.name().to_string())
            .collect();
        let actual: std::collections::BTreeSet<String> = registry
            .names()
            .into_iter()
            .filter(|name| {
                registry
                    .get(name)
                    .is_some_and(|t| matches!(t.metadata().source, ToolSource::Mcp { .. }))
            })
            .collect();
        expected != actual
    }

    /// Sync `registry` with the effective MCP tools: unregister every MCP tool
    /// present in *this* registry, then register the currently-effective ones.
    ///
    /// Idempotent. Call after changing the master/per-server switches so the next
    /// `Agent` rebuild exposes the new tool set.
    ///
    /// 要摘哪些名字**按 registry 自身的实际内容推导**（`ToolSource::Mcp`），
    /// 不能用 manager 上的全局记账集合：app-server 里每个 thread 各持一份
    /// registry、共用同一个 `McpManager`。全局集合一旦被先刷新的 thread
    /// drain 空，后刷新的 thread 就摘不掉自己那份旧工具——远端工具改名后它会
    /// 一直拿旧名调上游，收到 `-32603 upstream failed`。按 registry 内容推导
    /// 天然是 per-registry 的，多 thread 各自正确。
    pub fn refresh_registry(self: &Arc<Self>, registry: &mut ToolRegistry) {
        // 先摘、再装：`enabled_tools` 里若出现与旧名相同的工具，先装后摘会把它删掉。
        let stale: Vec<String> = registry
            .names()
            .into_iter()
            .filter(|name| {
                registry
                    .get(name)
                    .is_some_and(|t| matches!(t.metadata().source, ToolSource::Mcp { .. }))
            })
            .collect();
        for name in stale {
            registry.remove(&name);
        }
        for tool in self.enabled_tools() {
            registry.register(tool);
        }
    }

    /// Dispatch a tool call, connecting to the server on first use.
    ///
    /// Never returns `Err`: transport and protocol failures are reported as an
    /// error `ToolResult` so the model sees the failure and can react.
    ///
    /// A call does not hold the per-server lock, so calls to the same server
    /// run concurrently. If a call fails at the transport layer (the server
    /// died), the cached connection is dropped and the call is retried once on
    /// a fresh connection; a tool-level error or a call timeout is returned
    /// as-is without touching the connection.
    pub async fn call_tool(&self, server: &str, remote_name: &str, args: Value) -> ToolResult {
        let Some(entry) = self.entry(server) else {
            return ToolResult::error(format!("unknown MCP server: {server}"));
        };
        if !self.is_effective(server) {
            return ToolResult::error(format!("MCP server '{server}' is disabled"));
        }

        let client = match acquire_client(server, &entry).await {
            Ok(client) => client,
            Err(e) => return ToolResult::error(e.to_string()),
        };

        let params = rmcp::model::CallToolRequestParams::new(remote_name.to_string())
            .with_arguments(args.as_object().cloned().unwrap_or_default());

        match call_once(&client.client, params.clone()).await {
            CallOutcome::Result(result) => map_result(result),
            CallOutcome::Timeout => {
                ToolResult::error(format!("MCP call timed out after {CALL_TIMEOUT:?}"))
            }
            CallOutcome::Transport(e) => {
                // The connection may be dead: drop the cached handle so the
                // next call reconnects, then retry exactly once inline.
                tracing::debug!(server, error = %e, "MCP call failed; reconnecting once");
                drop_client_if_same(&entry, &client).await;
                let retry = match acquire_client(server, &entry).await {
                    Ok(client) => client,
                    Err(e) => return ToolResult::error(e.to_string()),
                };
                match call_once(&retry.client, params).await {
                    CallOutcome::Result(result) => map_result(result),
                    CallOutcome::Timeout => {
                        ToolResult::error(format!("MCP call timed out after {CALL_TIMEOUT:?}"))
                    }
                    CallOutcome::Transport(e) => {
                        drop_client_if_same(&entry, &retry).await;
                        ToolResult::error(format!("MCP call failed: {e} (after reconnect)"))
                    }
                }
            }
        }
    }

    /// Drop all live connections. Must be awaited inside a tokio runtime:
    /// dropping a child transport only kills the process on a running reactor.
    /// Each connection close is bounded by `REAP_TIMEOUT`; a wedged server falls
    /// back to the `RunningService` drop path.
    pub async fn shutdown(&self) {
        let snapshot = self.snapshot();
        for (name, entry) in snapshot.iter() {
            close_entry_client(name, entry).await;
        }
    }

    // ---- test helpers ----

    #[cfg(test)]
    pub(crate) fn new_for_test(master: bool) -> Self {
        Self {
            servers: std::sync::RwLock::new(Arc::new(HashMap::new())),
            master_enabled: AtomicBool::new(master),
            last_seen: std::sync::Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test() -> Arc<Self> {
        Arc::new(Self::new_for_test(false))
    }

    #[cfg(test)]
    pub(crate) fn insert_server_for_test(&mut self, name: &str, cfg: ServerConfig, on: bool) {
        let mut map = (**self.servers.get_mut().unwrap_or_else(|e| e.into_inner())).clone();
        map.entry(name.to_string()).or_insert_with(|| {
            Arc::new(ServerEntry {
                config: cfg,
                enabled: AtomicBool::new(on),
                tools: vec![],
                client: ServerEntry::new_client_slot(),
            })
        });
        *self.servers.get_mut().unwrap_or_else(|e| e.into_inner()) = Arc::new(map);
    }

    #[cfg(test)]
    pub(crate) fn insert_server_with_tools_for_test(
        &mut self,
        name: &str,
        cfg: ServerConfig,
        on: bool,
        tools: Vec<CachedTool>,
    ) {
        let mut map = (**self.servers.get_mut().unwrap_or_else(|e| e.into_inner())).clone();
        map.insert(
            name.to_string(),
            Arc::new(ServerEntry {
                config: cfg,
                enabled: AtomicBool::new(on),
                tools,
                client: ServerEntry::new_client_slot(),
            }),
        );
        *self.servers.get_mut().unwrap_or_else(|e| e.into_inner()) = Arc::new(map);
    }

    /// 模拟一次 reload 之后的新快照(测试用)。只暴露"清空"这一种动作,
    /// 免得把私有的 `ServerEntry` 泄进公开签名。
    #[cfg(test)]
    pub(crate) fn clear_servers_for_test(&self) {
        *self.servers.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(HashMap::new());
    }

    /// 替换某个 server 的工具清单(测试用),模拟远端工具改名后的 reload 结果。
    #[cfg(test)]
    pub(crate) fn replace_server_tools_for_test(&self, name: &str, tools: Vec<CachedTool>) {
        let mut map = (**self.servers.read().unwrap_or_else(|e| e.into_inner())).clone();
        if let Some(entry) = map.get(name) {
            map.insert(
                name.to_string(),
                Arc::new(ServerEntry {
                    config: entry.config.clone(),
                    enabled: AtomicBool::new(entry.enabled.load(Ordering::Relaxed)),
                    tools,
                    client: ServerEntry::new_client_slot(),
                }),
            );
        }
        *self.servers.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(map);
    }
}

/// Test seam: when set, `connect` serves this future instead of spawning a
/// stdio child, letting an in-process test drive the real protocol over a
/// duplex transport. Production builds compile it out.
#[cfg(test)]
pub(crate) type TestConnector = std::sync::Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Client>> + Send>>
        + Send
        + Sync,
>;

/// 进程级 seam。**只在 `cargo test` 下有意义**：nextest 每测试一个进程，
/// 进程级静态天然隔离，不必也争不到锁。保留它是为了让人仍能
/// `cargo test -p yi-agent-mcp --lib` 单跑。
#[cfg(test)]
pub(crate) static TEST_CONNECTOR: std::sync::Mutex<Option<TestConnector>> =
    std::sync::Mutex::new(None);

/// Clone the installed test connector, dropping the lock guard before the
/// caller awaits (a `std::sync::MutexGuard` is not `Send`).
#[cfg(test)]
fn test_connector() -> Option<TestConnector> {
    TEST_CONNECTOR.lock().unwrap().clone()
}

/// 按 `cfg.transport()` 分派到 stdio 子进程或 Streamable HTTP,完成 MCP 握手。
///
/// 两条路径都产出同一个 `Client`,因此懒连接/重连/超时/shutdown 逻辑无需分支。
async fn connect(cfg: &ServerConfig) -> Result<Connection> {
    #[cfg(test)]
    {
        if let Some(factory) = test_connector() {
            return Ok(Connection {
                client: factory().await?,
                guard: StdioProcessGuard::none(),
            });
        }
    }

    use rmcp::ServiceExt;

    match cfg.transport()? {
        Transport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            use rmcp::transport::TokioChildProcess;

            // Windows 上 `npx`/`uvx` 是 .cmd shim，直接 CreateProcess 找不到；
            // 先按 PATH + PATHEXT 解析，.cmd/.bat 再包一层 cmd.exe /E:ON /V:OFF /D /S /C。
            #[cfg(windows)]
            let (program, args) = {
                ensure_cmd_safe_input(&command, &args)?;
                // server 自己的 `env` 里覆盖的 PATH/PATHEXT 优先于进程环境变量。
                let (path_override, pathext_override) = windows_path_pathext_from_env(&env);
                let path_fallback = std::env::var_os("PATH");
                let pathext_fallback = std::env::var_os("PATHEXT");
                resolve_windows_stdio_command(
                    &command,
                    &args,
                    path_override.as_deref().or(path_fallback.as_deref()),
                    pathext_override.as_deref().or(pathext_fallback.as_deref()),
                )
            };
            #[cfg(not(windows))]
            let (program, args) = (command, args);

            let mut cmd = tokio::process::Command::new(&program);
            // Windows 上 `cmd.exe /E:ON /V:OFF /D /S /C "<line>"` 的命令行必须原样拼进
            // CreateProcess 的命令行：`Command::args` 会按 CommandLineToArgvW
            // 重新转义，把内嵌双引号写成 `\"`，cmd.exe 就再也认不出命令。
            #[cfg(windows)]
            {
                if let Some((prefix, line)) = cmd_shim_parts(&program, &args) {
                    cmd.args(prefix);
                    cmd.raw_arg(line);
                } else {
                    cmd.args(&args);
                }
            }
            #[cfg(not(windows))]
            cmd.args(&args);
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            for (k, v) in &env {
                cmd.env(k, v);
            }
            // Isolate the stdio child in its own process group (Unix) or Job
            // Object (Windows) before spawning, so grandchildren spawned by
            // `npx`/`uvx`/shell wrappers die with it.
            #[cfg(unix)]
            configure_stdio_process_group(&mut cmd);
            // GUI 子系统的进程不该弹控制台窗口；与其它 subprocess 站点同一标志位。
            // Windows 上额外 `CREATE_SUSPENDED`：先挂进 Job 再恢复主线程，确保
            // 它派生的任何子孙一出生就在 Job 内。
            #[cfg(windows)]
            cmd.creation_flags(
                yi_agent_paths::process_util::CREATE_NO_WINDOW | win_job::CREATE_SUSPENDED,
            );
            let transport = TokioChildProcess::new(cmd)?;
            // Capture the child pid **before** awaiting the handshake: if the
            // handshake hangs and the future is dropped (probe timeout), the
            // guard is dropped with it and reaps the whole group.
            let guard = StdioProcessGuard::from_pid(transport.id());
            let client = ().serve(transport).await?;
            Ok(Connection { client, guard })
        }
        Transport::Http { url, headers } => {
            use rmcp::transport::StreamableHttpClientTransport;
            use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

            let expanded = crate::config::expand_headers(&headers);
            let mut http_cfg = StreamableHttpClientTransportConfig::with_uri(url);
            if !expanded.is_empty() {
                let mut map = std::collections::HashMap::new();
                for (k, v) in &expanded {
                    let name = http::HeaderName::from_bytes(k.as_bytes())
                        .map_err(|e| anyhow!("invalid http header name {k:?}: {e}"))?;
                    let value = http::HeaderValue::from_str(v)
                        .map_err(|e| anyhow!("invalid http header value for {k:?}: {e}"))?;
                    map.insert(name, value);
                }
                http_cfg = http_cfg.custom_headers(map);
            }
            let transport = StreamableHttpClientTransport::from_config(http_cfg);
            Ok(Connection {
                client: ().serve(transport).await?,
                guard: StdioProcessGuard::none(),
            })
        }
    }
}

/// 按 `PATH` + `PATHEXT` 解析 Windows stdio 命令，并把 `.cmd`/`.bat` shim
/// 包进 `cmd.exe /E:ON /V:OFF /D /S /C`（强制命令扩展、关闭延迟展开）。
///
/// Windows 上 `npx`、`uvx` 这类 npm/pipx 入口是 `.cmd` 批处理，CreateProcess
/// 既不会补扩展名也不会执行批处理：不解析就会以「找不到文件」失败。规则：
/// - `PATH` 项先 `trim()` 再剥掉首尾成对双引号（`"C:\Program Files\nodejs"`）。
/// - 显式路径（含 `/` 或 `\`）：
///   - 已带已知 `PATHEXT` 扩展名（默认 `.COM;.EXE;.BAT;.CMD`）或 `.cmd`/`.bat`：
///     存在才用；`.cmd`/`.bat` 包 `cmd.exe`，其它（`.exe`…）原样返回。
///   - 否则按 `PATHEXT` 顺序探测 `<path><ext>`：`./node_modules/.bin/my-mcp`
///     旁边是 POSIX shim `my-mcp` 与 `my-mcp.cmd` 时解析到 `my-mcp.cmd` 并包
///     `cmd.exe`，而不是把 POSIX 脚本交给 CreateProcess。
/// - 含 `.` 的裸命令名（如 `foo.bar`）：只有已经以已知 `PATHEXT` 扩展名（或
///   `.cmd`/`.bat`）结尾时才跳过补扩展名；否则同样按 `PATHEXT` 探测
///   `foo.bar.exe` / `foo.bar.cmd` 等。显式写全的 `.cmd`/`.bat` 先在 `PATH`
///   里按大小写不敏感解析成完整路径（找不到就用原名），仍然包 `cmd.exe`。
/// - 裸命令名：按 `PATH` 顺序、每个目录内按 `PATHEXT` 顺序查找
///   （未设 `PATHEXT` 时用 Windows 默认 `.COM;.EXE;.BAT;.CMD`）。
/// - 命中的是 `.cmd`/`.bat` ⇒ `("cmd.exe", ["/E:ON", "/V:OFF", "/D", "/S", "/C", line])`，
///   `line` 整体再用一对引号包住（`/S /C` 会剥掉最外层引号），参数由
///   [`quote_cmd_arg`] 做 `cmd.exe` + `CommandLineToArgvW` 双层安全转义。
/// - 找不到 ⇒ 原样返回，让 OS 给出原本的错误，而不是伪造一个失败。
pub fn resolve_windows_stdio_command(
    command: &str,
    args: &[String],
    path_env: Option<&std::ffi::OsStr>,
    pathext_env: Option<&std::ffi::OsStr>,
) -> (String, Vec<String>) {
    let unchanged = || (command.to_string(), args.to_vec());
    let pathext = pathext_extensions(pathext_env);

    // 显式路径：已带可执行扩展名就直接按它；否则按 PATHEXT 探测兄弟文件
    // （例如 npm 在 POSIX `my-mcp` 旁边放的 `my-mcp.cmd`）。
    let looks_like_path = command.contains('/') || command.contains('\\');
    if looks_like_path {
        if has_known_pathext_extension(command, &pathext) {
            if !std::path::Path::new(command).exists() {
                return unchanged();
            }
            if is_cmd_or_bat(command) {
                return wrap_cmd_shim(command, args);
            }
            return unchanged();
        }
        for ext in &pathext {
            let candidate = format!("{command}{ext}");
            if let Some(full) = existing_file_case_insensitive(std::path::Path::new(&candidate)) {
                if is_cmd_or_bat(&candidate) {
                    return wrap_cmd_shim(&full, args);
                }
                return (full, args.to_vec());
            }
        }
        return unchanged();
    }

    let path_env = path_env
        .map(|v| v.to_string_lossy().into_owned())
        .or_else(|| std::env::var_os("PATH").map(|v| v.to_string_lossy().into_owned()))
        .unwrap_or_default();

    // 含 `.` 且扩展名已属于 PATHEXT：不再补 PATHEXT。安全例外是 `.cmd`/`.bat`：
    // 即使写全了扩展名，CreateProcess 也不能直接执行批处理，必须包
    // `cmd.exe /E:ON /V:OFF /D /S /C`。先在 PATH 里按大小写不敏感匹配解析成完整路径；
    // 解析不到就把原名交给 cmd.exe，由 shell 按自身的 PATH 再找一次。
    if command.contains('.') && has_known_pathext_extension(command, &pathext) {
        if is_cmd_or_bat(command) {
            let resolved = windows_path_dirs(&path_env)
                .find_map(|dir| {
                    let dir_path = std::path::Path::new(dir);
                    find_entry_case_insensitive(dir_path, command)
                        .map(|actual| dir_path.join(actual).to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| command.to_string());
            return wrap_cmd_shim(&resolved, args);
        }
        return unchanged();
    }

    // 裸命令名，或含 `.` 但扩展名不在 PATHEXT（如 `foo.bar`）：PATH 顺序为主、
    // PATHEXT 顺序为次，与 cmd 自身查找一致。
    for dir in windows_path_dirs(&path_env) {
        let dir_path = std::path::Path::new(dir);
        for ext in &pathext {
            let wanted = format!("{command}{ext}");
            if let Some(actual) = find_entry_case_insensitive(dir_path, &wanted) {
                let full = dir_path.join(&actual).to_string_lossy().into_owned();
                if is_cmd_or_bat(&actual) {
                    // 用完整路径调用 shim，避免依赖 cmd.exe 自身的 PATH 查找。
                    return wrap_cmd_shim(&full, args);
                }
                return (full, args.to_vec());
            }
        }
    }
    unchanged()
}

/// Windows 默认的 `PATHEXT`（未设或被清空时使用）。
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// 解析 `PATHEXT` 成扩展名列表；缺省/空白时回退 Windows 默认值。
fn pathext_extensions(pathext_env: Option<&std::ffi::OsStr>) -> Vec<String> {
    let raw = pathext_env
        .map(|v| v.to_string_lossy().into_owned())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_PATHEXT.to_string());
    raw.split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|e| {
            if e.starts_with('.') {
                e.to_string()
            } else {
                format!(".{e}")
            }
        })
        .collect()
}

/// 命令名是否已带某个已知可执行扩展名。`.cmd`/`.bat` 恒视为已知：批处理
/// 必须包 `cmd.exe`，不能因为用户自定义的 `PATHEXT` 少了 `.CMD` 就漏掉。
fn has_known_pathext_extension(name: &str, pathext: &[String]) -> bool {
    if is_cmd_or_bat(name) {
        return true;
    }
    let lower = name.to_lowercase();
    pathext
        .iter()
        .any(|ext| lower.ends_with(&ext.to_lowercase()))
}

/// 按 `;` 切分 `PATH`，每项 `trim()` 后剥掉首尾成对双引号。
///
/// Windows 允许 `PATH` 项写成 `"C:\Program Files\nodejs"`，不剥引号会把引号
/// 当成目录名的一部分，`read_dir` 必然失败。
fn windows_path_dirs(path_env: &str) -> impl Iterator<Item = &str> {
    path_env
        .split(';')
        .map(str::trim)
        .map(strip_surrounding_quotes)
        .filter(|d| !d.is_empty())
}

fn strip_surrounding_quotes(dir: &str) -> &str {
    let dir = dir.trim();
    match dir.strip_prefix('"') {
        Some(inner) => inner.strip_suffix('"').map(str::trim).unwrap_or(dir),
        None => dir,
    }
}

/// 候选路径若在磁盘上存在，返回其真实路径（文件名大小写不敏感匹配）。
fn existing_file_case_insensitive(candidate: &std::path::Path) -> Option<String> {
    if let Some(parent) = candidate.parent().filter(|p| !p.as_os_str().is_empty())
        && let Some(name) = candidate.file_name().and_then(|n| n.to_str())
        && let Some(actual) = find_entry_case_insensitive(parent, name)
    {
        return Some(parent.join(actual).to_string_lossy().into_owned());
    }
    if candidate.is_file() {
        return Some(candidate.to_string_lossy().into_owned());
    }
    None
}

/// 从 server 的 `env` 里按大小写不敏感取出 `PATH` / `PATHEXT` 覆盖值。
///
/// 配置里可能写成 `Path` / `pathext`（Windows 环境变量名大小写不敏感）；
/// `None` 表示未覆盖，调用方回退到进程环境变量。
// 生产路径只在 Windows 编译；测试在所有平台上验证这个纯函数。
#[cfg(any(windows, test))]
fn windows_path_pathext_from_env(
    env: &std::collections::BTreeMap<String, String>,
) -> (Option<std::ffi::OsString>, Option<std::ffi::OsString>) {
    let pick = |key: &str| {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| std::ffi::OsString::from(v.as_str()))
    };
    (pick("PATH"), pick("PATHEXT"))
}

/// 校验命令/参数不含会被 `cmd.exe` 当作命令分隔的控制字符。
///
/// `\r` / `\n` 会截断命令行并可能拼出第二条命令，`\0` 会被 CreateProcess
/// 截断；这些字符无法在 `cmd.exe /C` 命令行里安全表示，直接拒绝而不是交给
/// shell。`quote_cmd_arg` 里还有一层剥离兜底。
#[cfg(any(windows, test))]
fn ensure_cmd_safe_input(command: &str, args: &[String]) -> Result<()> {
    fn check(label: &str, value: &str) -> Result<()> {
        if value.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            return Err(anyhow!(
                "{label} contains a control character (CR/LF/NUL) that cmd.exe cannot quote safely"
            ));
        }
        Ok(())
    }
    check("stdio MCP command", command)?;
    for (i, arg) in args.iter().enumerate() {
        check(&format!("stdio MCP argument #{i}"), arg)?;
    }
    Ok(())
}

fn is_cmd_or_bat(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

/// 目录内按大小写不敏感方式找匹配文件名，返回磁盘上的真实文件名。
fn find_entry_case_insensitive(dir: &std::path::Path, wanted: &str) -> Option<String> {
    let wanted_lower = wanted.to_lowercase();
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.to_lowercase() == wanted_lower {
            return Some(name);
        }
    }
    None
}

/// 识别 [`wrap_cmd_shim`] 产出的 `/E:ON /V:OFF /D /S /C "<line>"` 参数形态，返回
/// `(前缀参数, 整条命令行)`。
///
/// 调用方（Windows 上的 [`connect`]）必须把前缀参数用 `arg()` 传入、把整条
/// 命令行用 `Command::raw_arg` 原样追加：`Command::args` 会按
/// `CommandLineToArgvW` 规则转义参数，内嵌双引号会被写成 `\"`，而
/// `cmd.exe /S /C` 只认原始文本——不这样做，每个 `.cmd`/`.bat` MCP server 都会
/// 在启动时失败。
///
/// 只认 `/E:ON /V:OFF /D /S /C` + 外层带引号的形态（即 `wrap_cmd_shim` 的产物）；配置里
/// 直接写 `cmd.exe` 加其它参数时保持普通 `args()` 语义。
// 生产路径只在 Windows 编译；测试在所有平台上验证这个纯函数。
#[cfg(any(windows, test))]
fn cmd_shim_parts<'a>(program: &str, args: &'a [String]) -> Option<(&'a [String], &'a str)> {
    if !program.eq_ignore_ascii_case("cmd.exe") || args.len() != 6 {
        return None;
    }
    if args[0] != "/E:ON"
        || args[1] != "/V:OFF"
        || args[2] != "/D"
        || args[3] != "/S"
        || args[4] != "/C"
    {
        return None;
    }
    let line = args[5].as_str();
    if line.len() < 2 || !line.starts_with('"') || !line.ends_with('"') {
        return None;
    }
    Some((&args[..5], line))
}

/// `.cmd`/`.bat` 包 `cmd.exe /E:ON /V:OFF /D /S /C <line>`。
///
/// `/E:ON` 强制启用命令扩展（`%cd:~,%` 的零长度子串展开依赖它，注册表/策略/AutoRun
/// 都可能把 `EnableExtensions` 关掉）；`/V:OFF` 强制关闭延迟展开，否则宿主 AutoRun
/// 里的 `/V:ON` 会让参数中的 `!VAR!` 被展开。Rust std 生成 `cmd.exe` 批处理命令行时
/// 同样固定带上 `/e:ON /v:OFF`。
///
/// 注意参数重建后交给 `.cmd`/`.bat`，批处理内部还会按 `;`/`,` 重新分词——这是
/// cmd 自身语义，这里只做 best-effort 转义。
fn wrap_cmd_shim(shim_path: &str, args: &[String]) -> (String, Vec<String>) {
    let mut parts: Vec<String> = Vec::with_capacity(args.len() + 1);
    parts.push(quote_cmd_arg(shim_path));
    parts.extend(args.iter().map(|a| quote_cmd_arg(a)));
    // `/S /C` 会剥掉最外层一对引号，因此整条命令再包一层。
    let line = format!("\"{}\"", parts.join(" "));
    (
        "cmd.exe".to_string(),
        vec![
            "/E:ON".to_string(),
            "/V:OFF".to_string(),
            "/D".to_string(),
            "/S".to_string(),
            "/C".to_string(),
            line,
        ],
    )
}

/// 单个参数转义，供 `cmd.exe /S /C` 命令行的参数段使用。
///
/// 必须同时满足两层解析器：
///
/// 1. `cmd.exe`：双引号内 `& | < > ( )` 是字面量，但 `%VAR%` 在第 1 阶段
///    **无论如何都会展开**（caret 属于第 2 阶段，`^%` 拦不住）。因此把每个 `%`
///    展开成 `%cd:~,%`——`cd` 是 cmd 内置动态变量，`:~,` 取零长度子串，展开为
///    空，同时打断 `%VAR%` 的配对。`"` 用 `""` 表示字面引号（cmd/CRT 共同
///    规则），整段参数始终落在双引号内，不依赖 caret。
/// 2. `CommandLineToArgvW`（目标进程）：`\`*n 紧跟 `"` 时反斜杠减半，所以
///    引号前的反斜杠要加倍，闭合引号前的尾随反斜杠也要加倍，否则
///    `C:\Program Files\my dir\` 会吃掉闭合引号并吞掉下一个参数。
///
/// `\r` / `\n` / `\0` 会截断/结束 `cmd.exe` 命令行，生产路径在
/// [`ensure_cmd_safe_input`] 里先返回错误；这里再剥离一层作为兜底，保证
/// 纯函数永远不会把这些字符交给 `cmd.exe`。
///
/// 只给「确定安全」的 ASCII 字符不引用（字母数字与 `#$*+-./:?@\_`），其余
/// 一律加引号——宁可多引，不可漏引。
fn quote_cmd_arg(arg: &str) -> String {
    let sanitized: String = arg
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
        .collect();
    let arg = sanitized.as_str();

    const UNQUOTED_SAFE: &str = r"#$*+-./:?@\_";
    let needs_quotes = arg.is_empty()
        || arg.ends_with('\\')
        || arg.chars().any(|c| {
            !c.is_ascii()
                || c.is_control()
                || (c.is_ascii() && !c.is_ascii_alphanumeric() && !UNQUOTED_SAFE.contains(c))
        });

    let mut out = String::with_capacity(arg.len() + 2);
    if needs_quotes {
        out.push('"');
    }
    let mut backslashes: usize = 0;
    for c in arg.chars() {
        match c {
            '\\' => {
                // 先原样输出，遇到 `"` 或结束时再补同样数量（共 2N）。
                out.push('\\');
                backslashes += 1;
            }
            '"' => {
                // `CommandLineToArgvW`：`\`*N 紧跟 `"` 时 N 减半（向下取整），
                // 所以先补 N 个凑成 2N；再用 `""` 在 cmd/CRT 规则下表示字面引号。
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push('"');
                out.push('"');
                backslashes = 0;
            }
            '%' => {
                // `%VAR%` 在 cmd 第 1 阶段展开，caret 拦不住；用零长度子串
                // `%cd:~,%` 打断变量配对（与 Rust std 的批处理参数转义同法）。
                // 单个 `%` 展开为 `%%cd:~,%`：cmd 先见 `%%` 留下字面量 `%`，
                // 余下的 `%cd:~,%` 取零长度子串展开为空，故字面 `%` 得以保留
                // （unit test `quote_cmd_arg_preserves_lone_percent` 断言）。
                out.push_str("%%cd:~,%");
                backslashes = 0;
            }
            _ => {
                out.push(c);
                backslashes = 0;
            }
        }
    }
    if needs_quotes {
        // 闭合引号前的尾随反斜杠加倍，避免吃掉闭合引号。
        for _ in 0..backslashes {
            out.push('\\');
        }
        out.push('"');
    }
    out
}

/// Close one entry's cached connection, bounded by `REAP_TIMEOUT`.
///
/// With no in-flight call holding a clone, the service loop is closed and the
/// stdio child's process group / Job reaped explicitly (the `StdioProcessGuard`
/// dropped on `Connection` drop). If a clone is still out, our handle is the
/// last-but-one and dropping it lets `RunningService::drop` close the loop
/// once that call finishes.
async fn close_entry_client(name: &str, entry: &ServerEntry) {
    let connection = entry.client.lock().await.take();
    let Some(connection) = connection else {
        return;
    };
    if let Ok(connection) = Arc::try_unwrap(connection) {
        let Connection { client, guard } = connection;
        // Bound the close so a wedged server cannot stall teardown; on elapse,
        // fall back to `RunningService`'s drop path, which cancels the
        // connection when the service loop is dropped.
        if tokio::time::timeout(REAP_TIMEOUT, client.cancel())
            .await
            .is_err()
        {
            tracing::debug!(server = name, "MCP close timed out; falling back to drop");
        }
        // Reap any grandchildren the stdio child left behind.
        drop(guard);
    }
    info!(server = name, "MCP server connection closed");
}

/// Connect once, list every tool, convert to cache entries, then disconnect.
///
/// The connect is bounded by `CONNECT_TIMEOUT` and the `tools/list` by
/// `PROBE_TIMEOUT`. A created client is always explicitly cancelled — on the
/// success path, the list-error path, and the list-timeout path — so the child
/// process is reaped deterministically instead of relying on `RunningService`'s
/// drop path (which spawns a kill task that can be cancelled when a temporary
/// probe runtime is torn down, orphaning the child).
async fn probe_tools(cfg: &ServerConfig) -> Result<Vec<CachedTool>> {
    let connection = match tokio::time::timeout(CONNECT_TIMEOUT, connect(cfg)).await {
        Ok(Ok(connection)) => connection,
        Ok(Err(e)) => return Err(e),
        // The `connect` future owns the `StdioProcessGuard`: on timeout it is
        // dropped, which force-kills the child's whole process group.
        Err(_) => return Err(anyhow!("MCP connect timed out after {CONNECT_TIMEOUT:?}")),
    };
    let Connection { client, guard } = connection;

    // Borrow the client for the listing, then release it so `cancel` can consume.
    let listed = tokio::time::timeout(PROBE_TIMEOUT, client.list_all_tools()).await;

    // Always attempt to reap the child, even if listing failed or timed out.
    // The guard drops right after this (success, error, or timeout) and sends
    // SIGKILL to the whole process group.
    let _ = tokio::time::timeout(REAP_TIMEOUT, client.cancel()).await;
    drop(guard);

    let tools = match listed {
        Ok(Ok(tools)) => tools,
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => return Err(anyhow!("MCP list tools timed out after {PROBE_TIMEOUT:?}")),
    };

    let mut out = Vec::new();
    for t in tools {
        let read_only = t
            .annotations
            .as_ref()
            .and_then(|a| a.read_only_hint)
            .unwrap_or(false);
        out.push(CachedTool {
            name: t.name.to_string(),
            description: t.description.as_ref().map(|d| d.to_string()),
            input_schema: t.schema_as_json_value(),
            read_only,
        });
    }
    Ok(out)
}

/// Return a live client for `server`, connecting (bounded by `CONNECT_TIMEOUT`)
/// if none is cached. The lock is held only across the connect and the clone,
/// never across a tool call.
async fn acquire_client(server: &str, entry: &ServerEntry) -> Result<Arc<Connection>> {
    let mut guard = entry.client.lock().await;
    if let Some(client) = guard.as_ref() {
        return Ok(Arc::clone(client));
    }
    let connection = match tokio::time::timeout(CONNECT_TIMEOUT, connect(&entry.config)).await {
        Ok(Ok(connection)) => connection,
        Ok(Err(e)) => return Err(anyhow!("connect to '{server}' failed: {e}")),
        // The `connect` future owns the guard on timeout; dropping it reaps.
        Err(_) => return Err(anyhow!("connect to '{server}' timed out")),
    };
    let client = Arc::new(connection);
    *guard = Some(Arc::clone(&client));
    info!(server, "connected to MCP server");
    Ok(client)
}

/// Clear the cached client only if it is still the exact `Arc` that failed, so
/// concurrent calls that fail together do not clobber a fresh connection.
async fn drop_client_if_same(entry: &ServerEntry, failed: &Arc<Connection>) {
    let mut guard = entry.client.lock().await;
    if guard
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, failed))
    {
        guard.take();
    }
}

/// Result of one `tools/call`: a tool result, a call timeout, or a transport
/// failure (which may mean the connection is dead).
enum CallOutcome {
    Result(rmcp::model::CallToolResult),
    Timeout,
    Transport(rmcp::ServiceError),
}

/// Issue one bounded `tools/call` on an already-resolved client.
async fn call_once(client: &Client, params: rmcp::model::CallToolRequestParams) -> CallOutcome {
    match tokio::time::timeout(CALL_TIMEOUT, client.call_tool(params)).await {
        Ok(Ok(result)) => CallOutcome::Result(result),
        Ok(Err(e)) => CallOutcome::Transport(e),
        Err(_) => CallOutcome::Timeout,
    }
}

/// Translate an MCP tool result into the core `ToolResult`, flattening
/// non-text/non-image blocks to their JSON form so nothing is silently lost.
fn map_result(result: rmcp::model::CallToolResult) -> ToolResult {
    use yi_agent_core::message::{ContentBlock, ImageSource};

    let is_error = result.is_error.unwrap_or(false);
    let mut blocks: Vec<ContentBlock> = Vec::new();
    for block in &result.content {
        match block {
            rmcp::model::ContentBlock::Text(t) => blocks.push(ContentBlock::Text(t.text.clone())),
            rmcp::model::ContentBlock::Image(img) => blocks.push(ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: img.mime_type.clone(),
                    data: img.data.clone(),
                },
                detail: Default::default(),
                path: None,
            }),
            other => blocks.push(ContentBlock::Text(
                serde_json::to_string(other).unwrap_or_else(|_| "<unrepresentable>".into()),
            )),
        }
    }
    if blocks.is_empty()
        && let Some(sc) = &result.structured_content
    {
        blocks.push(ContentBlock::Text(sc.to_string()));
    }
    if blocks.is_empty() {
        blocks.push(ContentBlock::Text(String::new()));
    }
    ToolResult {
        content: blocks,
        is_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::CachedTool;
    use crate::config::ServerKind;
    use yi_agent_core::ToolRegistry;

    fn cfg(cmd: &str) -> ServerConfig {
        ServerConfig {
            kind: ServerKind::Stdio,
            command: Some(cmd.into()),
            args: vec![],
            env: Default::default(),
            cwd: None,
            url: None,
            headers: Default::default(),
            enabled: true,
        }
    }

    /// A manager with master on and one server `fs` carrying a cached `read` tool.
    fn manager_with_fs_read() -> Arc<McpManager> {
        let mut m = McpManager::new_for_test(true);
        m.insert_server_with_tools_for_test(
            "fs",
            cfg("npx"),
            true,
            vec![CachedTool {
                name: "read".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
        );
        Arc::new(m)
    }

    /// A minimal non-MCP tool, used to prove `refresh_registry` leaves tools it
    /// does not own alone. The name is deliberately outside the `mcp__` set.
    struct LocalTool;

    #[async_trait::async_trait]
    impl Tool for LocalTool {
        fn name(&self) -> &str {
            "local_tool"
        }

        fn schema(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        fn description(&self) -> &str {
            "a local, non-MCP tool"
        }

        async fn call(&self, _args: Value) -> ToolResult {
            ToolResult::text("local")
        }
    }

    #[test]
    fn effective_state_combines_master_and_server() {
        let mut m = McpManager::new_for_test(true);
        m.insert_server_for_test("fs", cfg("npx"), true);
        assert!(m.is_effective("fs"));
        m.set_master(false);
        assert!(!m.is_effective("fs"));
    }

    #[test]
    fn enabled_tools_skip_disabled_servers() {
        let mut m = McpManager::new_for_test(true);
        m.insert_server_with_tools_for_test(
            "fs",
            cfg("npx"),
            true,
            vec![CachedTool {
                name: "read".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
        );
        let m = Arc::new(m);
        assert_eq!(m.enabled_tools().len(), 1);
        m.set_server("fs", false).unwrap();
        assert_eq!(m.enabled_tools().len(), 0);
    }

    /// 调用停用的 server 与不存在的 server 都返回 error 结果（不 panic）。
    #[test]
    fn call_on_disabled_or_unknown_server_returns_error_result() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let cases = [
            ("disabled server", "fs", "read", true),
            ("unknown server", "nope", "x", false),
        ];
        for (case, server, tool, insert_disabled) in cases {
            let mut m = McpManager::new_for_test(true);
            if insert_disabled {
                m.insert_server_with_tools_for_test("fs", cfg("npx"), false, vec![]);
            }
            let res = rt.block_on(m.call_tool(server, tool, serde_json::json!({})));
            assert!(res.is_error, "{case}: must return an error result");
        }
    }

    /// 配置没变时 `reload` 不得重新探测——探测会 spawn 子进程并可能耗时 55s。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    // `seam_guard()` 要持到 await 之后：这把锁保护的是进程级 `TEST_CONNECTOR`，
    // 中途放手别的 seam 测试会插进来换掉它。`#[tokio::test]` 是 current_thread
    // 单线程运行时（实测 `num_workers == 1`），没有第二个任务能竞争，故不会死锁。
    async fn reload_does_not_reprobe_an_unchanged_server() {
        let _serial = seam_guard();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"npx","args":["-y","pkg"]}}}"#,
        )
        .unwrap();

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        *TEST_CONNECTOR.lock().unwrap() = Some(Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err(anyhow!("counting connector: no real server")) })
        }));
        let _seam = SeamGuard;

        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();
        let after_load = calls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(after_load, 1, "startup must probe once (cache is cold)");

        let report = mgr.reload(dir.path(), now_unix()).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            after_load,
            "unchanged config must not re-probe"
        );
        assert!(
            report.servers.iter().all(|s| !s.probed),
            "report must say nothing was probed: {report:?}"
        );
    }

    /// 改了配置就必须重新探测,并把失败原文带上(不静默)。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    // `seam_guard()` 要持到 await 之后：这把锁保护的是进程级 `TEST_CONNECTOR`，
    // 中途放手别的 seam 测试会插进来换掉它。`#[tokio::test]` 是 current_thread
    // 单线程运行时（实测 `num_workers == 1`），没有第二个任务能竞争，故不会死锁。
    async fn reload_reprobes_a_changed_server_and_reports_the_error() {
        let _serial = seam_guard();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
        )
        .unwrap();

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        *TEST_CONNECTOR.lock().unwrap() = Some(Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err(anyhow!("boom")) })
        }));
        let _seam = SeamGuard;

        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 改 args ⇒ 指纹变化
        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"npx","args":["--new"]}}}"#,
        )
        .unwrap();
        let report = mgr.reload(dir.path(), now_unix()).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "must re-probe"
        );
        let fs = report.servers.iter().find(|s| s.name == "fs").unwrap();
        assert!(fs.probed);
        assert_eq!(fs.error.as_deref(), Some("boom"), "error must be surfaced");
    }

    /// 删除一个 server 后,它的工具名必须从 registry 消失。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    // 这些用例会走 `load_and_probe` → `connect`，而 `connect` 读进程级
    // `TEST_CONNECTOR`：不拿锁就会抢用别的 seam 测试装好的假 connector，把它的
    // 计数器加一（`after_load == 1` 断言失败），或反过来被清空后真去 spawn `npx`。
    // 锁要保住整个 await 区间；current_thread 单线程运行时不会死锁。
    async fn reload_removes_a_deleted_server() {
        let _serial = seam_guard();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
        )
        .unwrap();
        let mut cache = McpCache::default();
        let sc = ServerConfig {
            kind: crate::config::ServerKind::Stdio,
            command: Some("npx".into()),
            args: vec![],
            env: Default::default(),
            cwd: None,
            url: None,
            headers: Default::default(),
            enabled: true,
        };
        cache.put("fs", &sc, vec![], now_unix());
        cache.save(dir.path()).unwrap();

        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();
        let mut registry = ToolRegistry::new();
        mgr.refresh_registry(&mut registry);

        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{}}"#,
        )
        .unwrap();
        let report = mgr.reload(dir.path(), now_unix()).await;
        assert!(report.servers.iter().any(|s| s.name == "fs" && s.removed));
        mgr.refresh_registry(&mut registry);
        assert!(
            registry.names().iter().all(|n| !n.starts_with("mcp__fs__")),
            "deleted server's tools must be gone; got {:?}",
            registry.names()
        );
    }

    /// 每轮检查:磁盘没变就不该说"变了",否则每轮都会白跑一次 reload。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    // 这些用例会走 `load_and_probe` → `connect`，而 `connect` 读进程级
    // `TEST_CONNECTOR`：不拿锁就会抢用别的 seam 测试装好的假 connector，把它的
    // 计数器加一（`after_load == 1` 断言失败），或反过来被清空后真去 spawn `npx`。
    // 锁要保住整个 await 区间；current_thread 单线程运行时不会死锁。
    async fn config_changed_on_disk_is_false_when_nothing_changed() {
        let _serial = seam_guard();
        // 只测配置指纹，不关心工具探测：装一个立即失败的 connector，
        // 免得持锁期间真去 spawn `npx` 子进程。
        install_failing_connector();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
        )
        .unwrap();
        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();

        assert!(
            !mgr.needs_reload(dir.path(), now_unix()),
            "load_and_probe must record what it saw"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    // 这些用例会走 `load_and_probe` → `connect`，而 `connect` 读进程级
    // `TEST_CONNECTOR`：不拿锁就会抢用别的 seam 测试装好的假 connector，把它的
    // 计数器加一（`after_load == 1` 断言失败），或反过来被清空后真去 spawn `npx`。
    // 锁要保住整个 await 区间；current_thread 单线程运行时不会死锁。
    async fn config_changed_on_disk_detects_an_external_edit() {
        let _serial = seam_guard();
        // 只测配置指纹，不关心工具探测：装一个立即失败的 connector，
        // 免得持锁期间真去 spawn `npx` 子进程。
        install_failing_connector();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
        )
        .unwrap();
        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();
        assert!(!mgr.needs_reload(dir.path(), now_unix()));

        std::fs::write(
            dir.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"uvx"}}}"#,
        )
        .unwrap();
        assert!(
            mgr.needs_reload(dir.path(), now_unix()),
            "edit must be noticed"
        );

        // reload 之后同一次改动不该反复触发。
        mgr.reload(dir.path(), now_unix()).await;
        assert!(!mgr.needs_reload(dir.path(), now_unix()));
    }

    /// 配置从有到无:server 全被删掉,必须触发一次收尾 reload。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    // 这些用例会走 `load_and_probe` → `connect`，而 `connect` 读进程级
    // `TEST_CONNECTOR`：不拿锁就会抢用别的 seam 测试装好的假 connector，把它的
    // 计数器加一（`after_load == 1` 断言失败），或反过来被清空后真去 spawn `npx`。
    // 锁要保住整个 await 区间；current_thread 单线程运行时不会死锁。
    async fn config_changed_on_disk_is_true_when_the_file_disappears() {
        let _serial = seam_guard();
        // 只测配置指纹，不关心工具探测：装一个立即失败的 connector，
        // 免得持锁期间真去 spawn `npx` 子进程。
        install_failing_connector();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        let path = dir.path().join(".yi-agent/mcp.json");
        std::fs::write(&path, r#"{"mcpServers":{}}"#).unwrap();
        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();
        assert!(!mgr.needs_reload(dir.path(), now_unix()));

        std::fs::remove_file(&path).unwrap();
        assert!(mgr.needs_reload(dir.path(), now_unix()));
    }

    #[test]
    fn refresh_registry_registers_effective_tools() {
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        m.refresh_registry(&mut registry);
        assert!(
            registry.get("mcp__fs__read").is_some(),
            "effective tool must be registered; got {:?}",
            registry.names()
        );
    }

    /// 反向约束:TUI 的 `/mcp disable` 只改内存,磁盘上的 `enabled` 没变;
    /// 之后因为**别的**原因触发一次 reload,那个运行时开关不能被冲掉。
    #[tokio::test]
    // `seam_guard()` 要持到 await 之后：这把锁保护的是进程级 `TEST_CONNECTOR`，
    // 中途放手别的 seam 测试会插进来换掉它。`#[tokio::test]` 是 current_thread
    // 单线程运行时（实测 `num_workers == 1`），没有第二个任务能竞争，故不会死锁。
    #[allow(clippy::await_holding_lock)]
    async fn reload_keeps_an_in_memory_switch_when_disk_did_not_change() {
        // 整进程共享的连接接缝:冷缓存探测会读它,必须与其它 seam 测试串行。
        let _serial = seam_guard();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        let cfg_path = dir.path().join(".yi-agent/mcp.json");
        std::fs::write(&cfg_path, r#"{"mcpServers":{"fs":{"command":"npx"}}}"#).unwrap();

        let sc = cfg("npx");
        let mut cache = McpCache::default();
        cache.put("fs", &sc, vec![], now_unix());
        cache.save(dir.path()).unwrap();

        let loaded = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(loaded, dir.path())
            .await
            .unwrap();

        // 等价于 TUI 的 `/mcp disable`:只动内存。
        mgr.set_server("fs", false).unwrap();
        assert!(!mgr.is_effective("fs"));

        // 磁盘加一个无关的新 server,触发 reload(fs 自己的 enabled 没变)。
        // 新 server 也预置缓存,免得 reload 真的 spawn 一个 `uvx`。
        let other = ServerConfig {
            kind: crate::config::ServerKind::Stdio,
            command: Some("uvx".into()),
            ..cfg("uvx")
        };
        let mut cache = McpCache::load(dir.path());
        cache.put("other", &other, vec![], now_unix());
        cache.save(dir.path()).unwrap();
        std::fs::write(
            &cfg_path,
            r#"{"mcpServers":{"fs":{"command":"npx"},"other":{"command":"uvx"}}}"#,
        )
        .unwrap();
        mgr.reload(dir.path(), now_unix()).await;

        assert!(
            !mgr.is_effective("fs"),
            "an unrelated disk edit must not re-enable a server disabled at runtime"
        );
    }

    /// 磁盘上停用某个 server 后 reload,它必须真的不再生效。
    ///
    /// 回归:`reload` 曾用内存里的旧 `enabled` 覆盖磁盘值,于是设置页的
    /// `mcp/set`(只写盘)与 `mcp_reload disable`(只写盘)的效果会在下一次
    /// reload 时被悄悄撤销——用户看到"已停用",工具却照旧可用。
    #[tokio::test]
    // `seam_guard()` 要持到 await 之后：这把锁保护的是进程级 `TEST_CONNECTOR`，
    // 中途放手别的 seam 测试会插进来换掉它。`#[tokio::test]` 是 current_thread
    // 单线程运行时（实测 `num_workers == 1`），没有第二个任务能竞争，故不会死锁。
    #[allow(clippy::await_holding_lock)]
    async fn reload_honors_a_server_disabled_on_disk() {
        // 整进程共享的连接接缝:冷缓存探测会读它,必须与其它 seam 测试串行。
        let _serial = seam_guard();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        let cfg_path = dir.path().join(".yi-agent/mcp.json");
        std::fs::write(&cfg_path, r#"{"mcpServers":{"fs":{"command":"npx"}}}"#).unwrap();

        // 预置缓存,避免 reload 真的去 spawn `npx`。
        let sc = cfg("npx");
        let mut cache = McpCache::default();
        cache.put(
            "fs",
            &sc,
            vec![CachedTool {
                name: "read".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            now_unix(),
        );
        cache.save(dir.path()).unwrap();

        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();
        assert!(mgr.is_effective("fs"), "server starts out enabled");

        // 与 `mcp/set` / `mcp_reload disable` 一致:只改磁盘,不动内存。
        std::fs::write(
            &cfg_path,
            r#"{"mcpServers":{"fs":{"command":"npx","enabled":false}}}"#,
        )
        .unwrap();
        mgr.reload(dir.path(), now_unix()).await;

        assert!(
            !mgr.is_effective("fs"),
            "reload must honor enabled=false from disk, not the stale in-memory flag"
        );
        let mut registry = ToolRegistry::new();
        mgr.refresh_registry(&mut registry);
        assert!(
            registry.get("mcp__fs__read").is_none(),
            "a server disabled on disk must not keep its tools registered; got {:?}",
            registry.names()
        );
    }

    #[test]
    fn refresh_registry_removes_tools_of_servers_dropped_from_the_snapshot() {
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        m.refresh_registry(&mut registry);
        assert!(registry.get("mcp__fs__read").is_some());

        // 模拟 reload 把 fs 整条删掉:新快照里没有它。
        m.clear_servers_for_test();
        m.refresh_registry(&mut registry);

        assert!(
            registry.get("mcp__fs__read").is_none(),
            "tool of a removed server must be unregistered; got {:?}",
            registry.names()
        );
    }

    /// 每个 thread 各持一份 registry，但共用一个 manager（app-server 的
    /// 真实形态：`mcp` 是 `Arc`，`agent.tools()` 每 thread 一份）。远端工具
    /// 改名后，只有**先**刷新的那个 thread 摘掉了旧名；后刷新的 thread 因为
    /// `last_registered` 已被前一个 drain 空，旧名永远留在自己的 registry 里，
    /// 于是它继续用旧名调上游，拿到 `-32603`。
    #[test]
    fn refresh_registry_clears_stale_names_in_a_second_thread() {
        let mut m = McpManager::new_for_test(true);
        m.insert_server_with_tools_for_test(
            "gw",
            cfg("npx"),
            true,
            vec![CachedTool {
                name: "SearchPro".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: false,
            }],
        );
        let m = Arc::new(m);

        // 两个 thread 各自持有自己的 registry，都从旧名开始。
        let mut thread_a = ToolRegistry::new();
        let mut thread_b = ToolRegistry::new();
        m.refresh_registry(&mut thread_a);
        m.refresh_registry(&mut thread_b);
        assert!(thread_a.get("mcp__gw__SearchPro").is_some());
        assert!(thread_b.get("mcp__gw__SearchPro").is_some());

        // 远端把工具改名成 `tencent-websearch__SearchPro`，reload 后快照更新。
        m.replace_server_tools_for_test(
            "gw",
            vec![CachedTool {
                name: "tencent-websearch__SearchPro".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: false,
            }],
        );

        // thread A 先刷新：它摘掉旧名并装上新的。
        m.refresh_registry(&mut thread_a);
        assert!(thread_a.get("mcp__gw__SearchPro").is_none());
        assert!(
            thread_a
                .get("mcp__gw__tencent-websearch__SearchPro")
                .is_some()
        );

        // thread B 后刷新：也必须摘掉旧名，否则它会一直用旧名调上游。
        m.refresh_registry(&mut thread_b);
        assert!(
            thread_b.get("mcp__gw__SearchPro").is_none(),
            "a second thread must not keep the renamed tool's old name; got {:?}",
            thread_b.names()
        );
        assert!(
            thread_b
                .get("mcp__gw__tencent-websearch__SearchPro")
                .is_some()
        );
    }

    #[test]
    fn refresh_registry_drops_tools_when_server_disabled() {
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        m.refresh_registry(&mut registry);
        m.set_server("fs", false).unwrap();
        m.refresh_registry(&mut registry);
        assert!(
            registry.get("mcp__fs__read").is_none(),
            "tool must be dropped after the server is disabled; got {:?}",
            registry.names()
        );
    }

    #[test]
    fn refresh_registry_drops_tools_when_master_off() {
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        m.refresh_registry(&mut registry);
        m.set_master(false);
        m.refresh_registry(&mut registry);
        assert!(
            registry.get("mcp__fs__read").is_none(),
            "tool must be dropped after the master switch is off; got {:?}",
            registry.names()
        );
    }

    #[test]
    fn refresh_registry_is_idempotent() {
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        m.refresh_registry(&mut registry);
        m.refresh_registry(&mut registry);
        let occurrences = registry
            .names()
            .iter()
            .filter(|n| n.as_str() == "mcp__fs__read")
            .count();
        assert_eq!(
            occurrences,
            1,
            "double refresh must not duplicate the tool; got {:?}",
            registry.names()
        );
    }

    /// `refresh_registry` must only touch MCP tools: an unrelated tool already in
    /// the registry must survive a refresh (it is not in `all_tool_names`).
    #[test]
    fn refresh_registry_preserves_unrelated_tools() {
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(LocalTool));
        m.refresh_registry(&mut registry);
        assert!(
            registry.get("local_tool").is_some(),
            "unrelated tool must survive; got {:?}",
            registry.names()
        );
        assert!(
            registry.get("mcp__fs__read").is_some(),
            "effective MCP tool must be registered; got {:?}",
            registry.names()
        );
        // And a second refresh must not drop it either.
        m.refresh_registry(&mut registry);
        assert!(registry.get("local_tool").is_some());
    }

    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct EchoServer {
        calls: Arc<AtomicUsize>,
    }

    impl rmcp::ServerHandler for EchoServer {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            rmcp::model::ServerConfig::new(
                rmcp::model::ServerCapabilities::builder()
                    .enable_tools()
                    .build(),
            )
        }

        async fn list_tools(
            &self,
            _request: Option<rmcp::model::PaginatedRequestParams>,
            _context: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
            Ok(rmcp::model::ListToolsResult::with_all_items(vec![
                rmcp::model::Tool::new("echo", "Echoes its arguments", serde_json::Map::new()),
            ]))
        }

        async fn call_tool(
            &self,
            request: rmcp::model::CallToolRequestParams,
            _context: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(
                rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
                    format!("echo:{:?}", request.arguments),
                )])
                .into(),
            )
        }
    }

    /// Install a connector that serves `EchoServer` over a fresh duplex stream
    /// per call. `calls` deliberately counts `tools/call` invocations across
    /// BOTH the probe connection and the later call connection, so a silent
    /// reconnect (a third `tools/call`) would be caught by `assert_eq!(calls, 1)`.
    fn install_echo_connector(calls: Arc<AtomicUsize>) {
        use rmcp::ServiceExt;
        let factory: TestConnector = Arc::new(move || {
            let calls = Arc::clone(&calls);
            Box::pin(async move {
                let (client_io, server_io) = tokio::io::duplex(64 * 1024);
                tokio::spawn(async move {
                    if let Ok(running) = (EchoServer { calls }).serve(server_io).await {
                        let _ = running.waiting().await;
                    }
                });
                let client: Client = ().serve(client_io).await?;
                Ok(client)
            })
        });
        *TEST_CONNECTOR.lock().unwrap() = Some(factory);
    }

    /// 装一个「立即失败」的 connector：探测必然失败并落成空工具列表，
    /// 但不会 spawn 真实子进程，适合只关心配置行为的用例。
    fn install_failing_connector() {
        let factory: TestConnector = Arc::new(|| Box::pin(async { Err(anyhow!("no server")) }));
        *TEST_CONNECTOR.lock().unwrap() = Some(factory);
    }

    /// 装一个「计数型」失败 connector：每次**连接尝试**都 +1 再失败。
    ///
    /// 与 `install_echo_connector` 的区别:那个只在 `tools/call` 时计数,而
    /// **探测**走的是 `list_tools`。要断言「有没有去探测」必须数连接次数,
    /// 数 `call_tool` 永远是 0(踩过这个坑:变异测试打不掉)。
    fn install_counting_failing_connector(calls: Arc<AtomicUsize>) {
        let factory: TestConnector = Arc::new(move || {
            let calls = Arc::clone(&calls);
            Box::pin(async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(anyhow!("counting connector: no real server"))
            })
        });
        *TEST_CONNECTOR.lock().unwrap() = Some(factory);
    }

    /// `TEST_CONNECTOR` 是进程级全局量,并行测试会互相清空/覆盖。
    /// 所有用到这个缝的测试都先拿这把锁,保证同一时刻只有一个在跑。
    static SEAM_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 拿跨测试串行锁。
    ///
    /// 调用它的异步测试要带 `#[allow(clippy::await_holding_lock)]`——lint 在**调用点**
    /// 触发，加在这里不生效。那是有意为之：锁必须保住整个 await 区间。
    fn seam_guard() -> std::sync::MutexGuard<'static, ()> {
        SEAM_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Clears the process-global `TEST_CONNECTOR` on drop, including on panic,
    /// so a failed assertion cannot leak the seam into other tests.
    struct SeamGuard;
    impl Drop for SeamGuard {
        fn drop(&mut self) {
            *TEST_CONNECTOR.lock().unwrap() = None;
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    // `seam_guard()` 要持到 await 之后：这把锁保护的是进程级 `TEST_CONNECTOR`，
    // 中途放手别的 seam 测试会插进来换掉它。`#[tokio::test]` 是 current_thread
    // 单线程运行时（实测 `num_workers == 1`），没有第二个任务能竞争，故不会死锁。
    async fn probe_then_call_over_duplex() {
        let _serial = seam_guard();
        let _seam = SeamGuard;
        let calls = Arc::new(AtomicUsize::new(0));
        install_echo_connector(Arc::clone(&calls));

        let dir = tempfile::tempdir().unwrap();
        let sc = ServerConfig {
            kind: ServerKind::Stdio,
            command: Some("echo".into()),
            args: vec![],
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            enabled: true,
        };
        let mut servers = BTreeMap::new();
        servers.insert("s".to_string(), sc.clone());
        let cfg = McpConfig {
            enabled: true,
            mcp_servers: servers,
        };

        let mgr = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();

        // Probe listed the tool and persisted the schema cache, but issued no tools/call.
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "probe must not call any tool"
        );
        let cached = McpCache::load(dir.path());
        let hit = cached
            .cached_tools_ignoring_freshness("s", &sc)
            .expect("cache hit after probe");
        assert_eq!(hit.len(), 1, "probe should list exactly one tool");
        assert_eq!(hit[0].name, "echo");
        assert_eq!(mgr.enabled_tools().len(), 1);

        // First call connects lazily and round-trips the arguments.
        let res = mgr
            .call_tool("s", "echo", serde_json::json!({"x": 1}))
            .await;
        assert!(!res.is_error, "echo should succeed: {res:?}");
        match &res.content[0] {
            yi_agent_core::message::ContentBlock::Text(t) => {
                assert!(t.starts_with("echo:"), "unexpected text: {t}")
            }
            other => panic!("expected a text block, got {other:?}"),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "exactly one tools/call");

        // Toggling the server off removes its tools.
        mgr.set_server("s", false).unwrap();
        assert!(mgr.enabled_tools().is_empty());

        mgr.shutdown().await;
    }

    // ---- needs_reload ----

    fn write_mcp(dir: &std::path::Path, body: &str) {
        std::fs::create_dir_all(dir.join(".yi-agent")).unwrap();
        std::fs::write(dir.join(".yi-agent/mcp.json"), body).unwrap();
    }

    /// 建一个 manager,并把 `last_seen` 对齐到磁盘现状(模拟「刚 reload 过」)。
    async fn manager_in_sync(dir: &std::path::Path) -> Arc<McpManager> {
        let cfg = McpConfig::load(dir).unwrap().unwrap();
        McpManager::load_and_probe(cfg, dir).await.unwrap()
    }

    /// `needs_reload` 的状态矩阵：无变化 / 文件变化 / 缓存过期 / 缓存新鲜 /
    /// 过期但处于退避 / 停用 server 过期 / 总开关关闭。
    ///
    /// 每个 case 都先 `manager_in_sync`（`last_seen` 对齐磁盘现状），再施加该
    /// case 的差异，断言是否触发重载。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn needs_reload_state_matrix() {
        #[derive(Clone, Copy)]
        enum CachePrepare {
            None,
            Expired,
            Fresh,
            ExpiredBackedOff,
        }

        // (case, 磁盘 mcp.json, 缓存准备, 缓存条目的 enabled, 可选的改写 mcp.json, 期望)
        let cases = [
            (
                "nothing changed",
                r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
                CachePrepare::None,
                true,
                None,
                false,
            ),
            (
                "file changed",
                r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
                CachePrepare::None,
                true,
                Some(r#"{"mcpServers":{"fs":{"command":"uvx"}}}"#),
                true,
            ),
            (
                "cache entry expired",
                r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
                CachePrepare::Expired,
                true,
                None,
                true,
            ),
            (
                "cache is fresh",
                r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
                CachePrepare::Fresh,
                true,
                None,
                false,
            ),
            (
                "stale entry is backed off",
                r#"{"mcpServers":{"fs":{"command":"npx"}}}"#,
                CachePrepare::ExpiredBackedOff,
                true,
                None,
                false,
            ),
            (
                "disabled expired server",
                r#"{"mcpServers":{"fs":{"command":"npx","enabled":false}}}"#,
                CachePrepare::Expired,
                false,
                None,
                false,
            ),
            (
                "master off",
                r#"{"enabled":false,"mcpServers":{"fs":{"command":"npx"}}}"#,
                CachePrepare::Expired,
                true,
                None,
                false,
            ),
        ];
        for (case, config_json, cache_prepare, cache_enabled, rewrite_to, expected) in cases {
            let dir = tempfile::TempDir::new().unwrap();
            write_mcp(dir.path(), config_json);
            let _serial = seam_guard();
            let _seam = SeamGuard;
            install_failing_connector();
            let mgr = manager_in_sync(dir.path()).await;

            let now = now_unix();
            match cache_prepare {
                CachePrepare::None => {}
                CachePrepare::Expired => {
                    let mut cache = McpCache::load(dir.path());
                    let mut sc = cfg("npx");
                    sc.enabled = cache_enabled;
                    cache.put("fs", &sc, vec![], now - 25 * 3600);
                    cache.save(dir.path()).unwrap();
                }
                CachePrepare::Fresh => {
                    let mut cache = McpCache::load(dir.path());
                    let mut sc = cfg("npx");
                    sc.enabled = cache_enabled;
                    cache.put("fs", &sc, vec![], now - 23 * 3600);
                    cache.save(dir.path()).unwrap();
                }
                CachePrepare::ExpiredBackedOff => {
                    let mut cache = McpCache::load(dir.path());
                    let mut sc = cfg("npx");
                    sc.enabled = cache_enabled;
                    cache.put("fs", &sc, vec![], now - 25 * 3600);
                    cache.note_failure("fs", &sc, now - 60);
                    cache.save(dir.path()).unwrap();
                }
            }
            if let Some(body) = rewrite_to {
                write_mcp(dir.path(), body);
            }
            assert_eq!(mgr.needs_reload(dir.path(), now), expected, "{case}");
            mgr.shutdown().await;
        }
    }

    // ---- reload 分派 ----

    /// 是否真的「本轮内 reload 过之后,下一轮的 needs_reload 会漏掉它」——
    /// 这正是 bug 的现场。用真实文件与真实 reload 复现,而不是模拟中间态。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_tool_added_in_turn_is_missed_by_needs_reload_but_caught_by_registry_check() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_failing_connector();
        let mgr = manager_in_sync(dir.path()).await;

        // registry 是启动时那份:只有 fs 的工具(探测失败 ⇒ 0 个)。
        let mut registry = ToolRegistry::new();
        mgr.refresh_registry(&mut registry);
        assert!(!mgr.needs_registry_refresh(&registry));

        // 本轮 `mcp_reload` 写盘(新增 gh)并自己调 reload —— 与工具实现同序。
        write_mcp(
            dir.path(),
            r#"{"mcpServers":{"fs":{"command":"npx"},"gh":{"command":"uvx"}}}"#,
        );
        // 预置 gh 的缓存,让 reload 走 `Fresh` 拿到真实工具清单,而不是撞上
        // 失败探测(那会让两边都是空集,测不出差异)。这与 `mcp_reload add`
        // 之后通常命中探测缓存的情形同构。
        let mut cache = McpCache::load(dir.path());
        cache.put(
            "gh",
            &cfg("uvx"),
            vec![CachedTool {
                name: "create_issue".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: false,
            }],
            now_unix(),
        );
        cache.save(dir.path()).unwrap();
        mgr.reload(dir.path(), now_unix()).await;

        // 下一轮开跑前:磁盘指纹已经被本轮的 reload 推平了。
        assert!(
            !mgr.needs_reload(dir.path(), now_unix()),
            "this is the bug's precondition: the tool's own reload already advanced the fingerprint"
        );
        // 但快照与 registry 确实不一致 —— 新 server 的条目进了快照。
        assert!(
            mgr.needs_registry_refresh(&registry),
            "the registry must still be recognized as stale, or the new tools never appear"
        );

        mgr.refresh_registry(&mut registry);
        assert!(!mgr.needs_registry_refresh(&registry));
    }

    // ---- needs_registry_refresh ----
    //
    // 本组钉住的是**真实 bug**:`mcp_reload` 工具在轮内自己调了 `reload()`,
    // 于是下一轮开跑前 `needs_reload` 返回 false,driver 不再重建 registry,
    // 新工具永远进不了 `ToolRegistry`。只看磁盘指纹是会被自己骗过的代理指标。

    /// `needs_registry_refresh` 的判定矩阵：快照有新工具 / registry 留旧名 /
    /// server 被停用 / 非 MCP 工具不干扰 / 空快照。
    #[test]
    fn needs_registry_refresh_state_matrix() {
        // 快照里有新工具、registry 里没有 ⇒ 必须刷新；refresh 后相等。
        let m = manager_with_fs_read();
        let registry = ToolRegistry::new();
        assert!(
            m.needs_registry_refresh(&registry),
            "a registry missing the snapshot's tools must be reported stale"
        );
        let mut refreshed = registry.clone();
        m.refresh_registry(&mut refreshed);
        assert!(
            !m.needs_registry_refresh(&refreshed),
            "after refresh the registry matches the snapshot"
        );

        // 远端工具改名后，registry 里留着旧名 ⇒ 必须刷新。
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        m.refresh_registry(&mut registry);
        m.replace_server_tools_for_test(
            "fs",
            vec![CachedTool {
                name: "read_v2".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
        );
        assert!(
            m.needs_registry_refresh(&registry),
            "an old tool name must count as stale"
        );

        // 停用 server 后 registry 里残留它的工具 ⇒ 必须刷新。
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        m.refresh_registry(&mut registry);
        m.set_server("fs", false).unwrap();
        assert!(
            m.needs_registry_refresh(&registry),
            "tools of a now-disabled server must be reported stale"
        );

        // 非 MCP 工具不参与「落后」判定；refresh 后不再落后。
        let m = manager_with_fs_read();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(LocalTool));
        assert!(m.needs_registry_refresh(&registry));
        m.refresh_registry(&mut registry);
        assert!(
            !m.needs_registry_refresh(&registry),
            "an unrelated local tool must not be treated as a stale MCP tool"
        );

        // 空快照 + 只有非 MCP 工具 ⇒ 不必刷新。
        let empty = McpManager::empty();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(LocalTool));
        assert!(!empty.needs_registry_refresh(&registry));
    }

    /// 过期 + 探测失败 ⇒ 工具沿用、error 非空、failed_at 被写。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_failed_probe_falls_back_to_the_old_tool_list() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_failing_connector();
        let mgr = manager_in_sync(dir.path()).await;

        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put(
            "fs",
            &sc,
            vec![CachedTool {
                name: "old_tool".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            now - 25 * 3600,
        );
        cache.save(dir.path()).unwrap();

        let report = mgr.reload(dir.path(), now).await;
        let s = &report.servers[0];
        assert_eq!(s.tool_count, 1, "旧工具必须保留");
        assert!(s.error.is_some());
        assert!(s.probed);

        let after = McpCache::load(dir.path());
        assert!(
            matches!(
                after.lookup("fs", &sc, now + 1, TTL_SECS, RETRY_AFTER_SECS),
                CacheLookup::BackedOff
            ),
            "失败必须写 failed_at"
        );
    }

    /// 探测失败**不能**刷新 probed_at(否则「已过期」被固化成「新鲜」,24h 内不再重探)。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_failed_probe_does_not_make_the_entry_fresh() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_failing_connector();
        let mgr = manager_in_sync(dir.path()).await;

        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put("fs", &sc, vec![], now - 25 * 3600);
        cache.save(dir.path()).unwrap();
        let before = McpCache::load(dir.path())
            .lookup("fs", &sc, now, TTL_SECS, RETRY_AFTER_SECS)
            .is_settled();

        let _ = mgr.reload(dir.path(), now).await;

        let after = McpCache::load(dir.path());
        assert!(
            matches!(
                after.lookup("fs", &sc, now, TTL_SECS, RETRY_AFTER_SECS),
                CacheLookup::BackedOff
            ),
            "失败后必须处于退避状态(probed_at 未被刷新)"
        );
        assert!(!before, "前置条件:探测前必须不是 settled 状态");
    }

    /// 无缓存 + 探测失败 ⇒ 工具为空。
    ///
    /// 用空 manager:若先走 `manager_in_sync` 的启动探测,失败会被记成
    /// `failed_at`(启动路径也会写),紧接着的 reload 就命中退避而不探测了,
    /// 测不到「无缓存 + 探测失败」这条路径。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_failed_probe_with_no_cache_yields_no_tools() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_failing_connector();
        let mgr = Arc::new(McpManager::new_for_test(true));

        let now = now_unix();
        let report = mgr.reload(dir.path(), now).await;
        assert_eq!(report.servers[0].tool_count, 0);
        assert!(report.servers[0].error.is_some());
    }

    /// 内存有工具、磁盘缓存无条目、探测失败 ⇒ 工具数不变。
    ///
    /// 钉住「回退源是内存快照」:若改成只回退磁盘缓存,会变成 0 个。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_failed_probe_keeps_the_in_memory_tools_when_the_cache_file_is_gone() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);

        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_echo_connector(Arc::clone(&calls));
        let mgr = manager_in_sync(dir.path()).await;
        let before = mgr.enabled_tools().len();
        assert!(before > 0, "先要有内存工具");

        std::fs::remove_file(dir.path().join(".yi-agent/mcp-cache.json")).unwrap();
        install_failing_connector();

        let now = now_unix();
        let report = mgr.reload(dir.path(), now).await;
        assert_eq!(
            report.servers[0].tool_count, before,
            "内存快照必须保留 {before} 个工具,实际 {}",
            report.servers[0].tool_count
        );
    }

    /// 退避窗口内 reload 不探测。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn reload_skips_a_probe_within_the_backoff_window() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);

        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_counting_failing_connector(Arc::clone(&calls));
        let mgr = manager_in_sync(dir.path()).await;

        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put("fs", &sc, vec![], now - 25 * 3600);
        cache.note_failure("fs", &sc, now - 60);
        cache.save(dir.path()).unwrap();

        let report = mgr.reload(dir.path(), now).await;
        assert!(!report.servers[0].probed, "退避窗口内不应探测");
        assert!(report.servers[0].skipped_backoff, "应标记为因退避跳过");
    }

    /// 新鲜缓存用**磁盘清单**,不是内存快照(跨进程同步)。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn reload_uses_the_disk_list_not_the_memory_snapshot_when_fresh() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_failing_connector();
        let mgr = manager_in_sync(dir.path()).await;

        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put(
            "fs",
            &sc,
            vec![CachedTool {
                name: "disk_tool".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            now - 3600,
        );
        cache.save(dir.path()).unwrap();

        let report = mgr.reload(dir.path(), now).await;
        assert!(!report.servers[0].probed, "新鲜不应探测");
        assert_eq!(report.servers[0].tool_count, 1);
        let tools = mgr.enabled_tools();
        assert_eq!(tools[0].name(), "mcp__fs__disk_tool");
    }

    /// 本 bug 的直接回归测试:过期后探测拿到新工具名。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn reload_refreshes_a_renamed_tool_after_the_ttl() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_echo_connector(Arc::clone(&calls));
        let mgr = manager_in_sync(dir.path()).await;

        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put(
            "fs",
            &sc,
            vec![CachedTool {
                name: "old_name".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            now - 25 * 3600,
        );
        cache.save(dir.path()).unwrap();

        let report = mgr.reload(dir.path(), now).await;
        assert!(report.servers[0].probed, "过期后必须重探");
        let names: Vec<String> = mgr
            .enabled_tools()
            .iter()
            .map(|t| t.name().to_string())
            .collect();
        assert!(
            !names.iter().any(|n| n.ends_with("old_name")),
            "旧工具名必须被替换, 实际: {names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with("echo")),
            "必须换成新探测到的工具, 实际: {names:?}"
        );
    }

    /// 冷缓存探测成功后必须写入 probed_at,否则 TTL 永不开始计时。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn load_and_probe_records_probed_at_on_success() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_echo_connector(Arc::clone(&calls));

        let _mgr = manager_in_sync(dir.path()).await;
        let cache = McpCache::load(dir.path());
        assert!(
            matches!(
                cache.lookup("fs", &cfg("npx"), now_unix(), TTL_SECS, RETRY_AFTER_SECS),
                CacheLookup::Fresh(_)
            ),
            "成功后 probed_at 必须被写入"
        );
    }

    // ---- 停用 server 的两条路径 ----

    /// 停用的 server 即使缓存过期也不探测,工具沿用旧清单。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_disabled_server_is_never_probed_even_after_the_ttl() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(
            dir.path(),
            r#"{"mcpServers":{"fs":{"command":"npx","enabled":false}}}"#,
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_counting_failing_connector(Arc::clone(&calls));
        let mgr = manager_in_sync(dir.path()).await;

        let now = now_unix();
        let mut sc = cfg("npx");
        sc.enabled = false;
        let mut cache = McpCache::load(dir.path());
        cache.put(
            "fs",
            &sc,
            vec![CachedTool {
                name: "kept".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            now - 25 * 3600,
        );
        cache.save(dir.path()).unwrap();

        let before = calls.load(std::sync::atomic::Ordering::SeqCst);
        let report = mgr.reload(dir.path(), now).await;
        assert!(!report.servers[0].probed, "停用 server 不应探测");
        assert_eq!(report.servers[0].tool_count, 1, "旧清单必须保留");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), before);

        // failed_at 不该被写:没探测就没有失败
        let after = McpCache::load(dir.path());
        assert!(
            !matches!(
                after.lookup("fs", &sc, now, TTL_SECS, RETRY_AFTER_SECS),
                CacheLookup::BackedOff
            ),
            "未探测时不得写 failed_at"
        );
    }

    /// 启动路径刻意**不**校验 TTL:25h 前的缓存照样直接复用,不探测。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn load_and_probe_does_not_probe_an_expired_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);

        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put(
            "fs",
            &sc,
            vec![CachedTool {
                name: "old".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            now - 25 * 3600,
        );
        cache.save(dir.path()).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_counting_failing_connector(Arc::clone(&calls));

        let mgr = manager_in_sync(dir.path()).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "启动路径不应因 TTL 过期而探测"
        );
        assert_eq!(mgr.enabled_tools().len(), 1, "旧清单必须沿用");
    }

    /// 启动路径同样不探测停用的 server(与 reload 保持一致)。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn load_and_probe_does_not_probe_a_disabled_server() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(
            dir.path(),
            r#"{"mcpServers":{"fs":{"command":"npx","enabled":false}}}"#,
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_counting_failing_connector(Arc::clone(&calls));

        let _mgr = manager_in_sync(dir.path()).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "启动路径不应为停用 server 探测"
        );
    }

    /// 总开关关闭时,即使配置里有过期条目也不探测,且 failed_at 不被写。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn master_off_probes_nothing_even_when_stale() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(
            dir.path(),
            r#"{"enabled":false,"mcpServers":{"fs":{"command":"npx"}}}"#,
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_counting_failing_connector(Arc::clone(&calls));
        let mgr = manager_in_sync(dir.path()).await;

        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put(
            "fs",
            &sc,
            vec![CachedTool {
                name: "kept".into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            now - 25 * 3600,
        );
        cache.save(dir.path()).unwrap();

        let before = calls.load(std::sync::atomic::Ordering::SeqCst);
        let report = mgr.reload(dir.path(), now).await;
        assert!(!report.servers[0].probed);
        assert_eq!(report.servers[0].tool_count, 1, "旧清单必须保留");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), before);

        let after = McpCache::load(dir.path());
        assert!(
            !matches!(
                after.lookup("fs", &sc, now, TTL_SECS, RETRY_AFTER_SECS),
                CacheLookup::BackedOff
            ),
            "未探测时不得写 failed_at"
        );
    }

    /// 10 条存量条目迁移后,连续两轮 needs_reload 都为 false。
    ///
    /// 防「升级即卡 9 分钟」:若不迁移,10 条全部 Stale,第二轮仍会触发重探。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn migration_of_many_servers_probes_none_of_them() {
        let dir = tempfile::TempDir::new().unwrap();

        // 手写一份**没有 probed_at / failed_at** 的旧格式缓存(10 个 server)
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        let mut servers = serde_json::Map::new();
        for i in 0..10 {
            let sc = cfg("npx");
            servers.insert(
                format!("s{i}"),
                serde_json::json!({
                    "fingerprint": McpCache::fingerprint_for_test(&sc),
                    "tools": [{
                        "name": format!("tool{i}"),
                        "description": null,
                        "input_schema": {"type": "object"},
                        "read_only": true
                    }]
                }),
            );
        }
        std::fs::write(
            dir.path().join(".yi-agent/mcp-cache.json"),
            serde_json::to_string(&serde_json::json!({"servers": servers})).unwrap(),
        )
        .unwrap();

        // 配置里也有这 10 个 server
        let mut cfg_servers = serde_json::Map::new();
        for i in 0..10 {
            cfg_servers.insert(format!("s{i}"), serde_json::json!({"command": "npx"}));
        }
        write_mcp(
            dir.path(),
            &serde_json::to_string(&serde_json::json!({"mcpServers": cfg_servers})).unwrap(),
        );

        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_counting_failing_connector(Arc::clone(&calls));

        let mgr = manager_in_sync(dir.path()).await;

        // 关键断言一:只做过 `load_and_probe`(还没 reload)时,迁移就必须已经落盘
        // 且 `needs_reload` 为 false。否则升级后第一轮会因「10 条全 Stale」而集体
        // 重探——正是 load_and_probe 那处 backfill 的作用,reload 那处兜不住。
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "load_and_probe 不应探测存量条目"
        );
        assert!(
            !mgr.needs_reload(dir.path(), now_unix()),
            "load_and_probe 迁移后 needs_reload 必须为 false(否则升级即卡 30s+)"
        );

        // 关键断言二:再 reload 一轮也不探测(此时看的是 reload 那处 backfill)。
        let _ = mgr.reload(dir.path(), now_unix()).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "reload 一轮后仍不应有任何探测"
        );
        assert!(
            !mgr.needs_reload(dir.path(), now_unix()),
            "连续两轮后 needs_reload 必须为 false"
        );
    }

    // ---- 放大路径防线 ----

    /// 连续 10 轮 needs_reload + reload,坏 server 的探测次数必须是 1~2 次。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_permanently_dead_server_is_probed_once_per_backoff_window() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);

        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_counting_failing_connector(Arc::clone(&calls));

        // 先把过期缓存写好,**再**建 manager:否则启动探测失败会在
        // load_and_probe 里写下 failed_at,掩盖「reload 有没有记失败」这件事。
        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        cache.put("fs", &sc, vec![], now - 25 * 3600);
        cache.save(dir.path()).unwrap();

        let mgr = manager_in_sync(dir.path()).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "启动路径不该探测(缓存只看指纹)"
        );
        // 清掉 failed_at,把起点固定成「已过期、未退避」
        let mut cache = McpCache::load(dir.path());
        cache.put("fs", &sc, vec![], now - 25 * 3600);
        cache.save(dir.path()).unwrap();

        let mut probes = 0usize;
        for round in 0..10 {
            let t = now + round; // 10 秒内跑完 10 轮
            if mgr.needs_reload(dir.path(), t) {
                let report = mgr.reload(dir.path(), t).await;
                probes += report.servers.iter().filter(|s| s.probed).count();
            }
        }
        assert!(
            (1..=2).contains(&probes),
            "10 轮内应只探 1~2 次,实际 {probes} 次(退避失效会变成 10 次,每轮 55s)"
        );
        assert!(
            (1..=2).contains(&calls.load(std::sync::atomic::Ordering::SeqCst)),
            "连接尝试次数应与探测次数一致"
        );
    }

    /// 同一进程内先建立快照,把缓存时间戳改旧,再 reload ⇒ 必须重探。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn reload_reprobes_when_the_in_memory_snapshot_has_expired() {
        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(dir.path(), r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let calls = Arc::new(AtomicUsize::new(0));
        let _serial = seam_guard();
        let _seam = SeamGuard;
        install_echo_connector(Arc::clone(&calls));
        let mgr = manager_in_sync(dir.path()).await;
        let built = mgr.enabled_tools().len();
        assert!(built > 0);

        // 把磁盘缓存时间戳改到 25h 前(配置指纹不变)
        let now = now_unix();
        let sc = cfg("npx");
        let mut cache = McpCache::load(dir.path());
        let tools = cache
            .cached_tools_ignoring_freshness("fs", &sc)
            .expect("cache hit")
            .to_vec();
        cache.put("fs", &sc, tools, now - 25 * 3600);
        cache.save(dir.path()).unwrap();

        let report = mgr.reload(dir.path(), now).await;
        assert!(
            report.servers[0].probed,
            "内存快照过期后必须重探(否则永远拿不到新工具名)"
        );
    }

    /// An unchanged server's live connection must survive a `reload()`: the
    /// entry is rebuilt, but its client slot is carried over, so the next call
    /// reuses the connection instead of reconnecting (and dropping the old
    /// `Connection` would bypass `close_entry_client`'s graceful cancel).
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn reload_keeps_an_unchanged_servers_live_connection() {
        use rmcp::ServiceExt;

        let _serial = seam_guard();
        let _seam = SeamGuard;
        let connects = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let factory: TestConnector = Arc::new({
            let connects = Arc::clone(&connects);
            let calls = Arc::clone(&calls);
            move || {
                let connects = Arc::clone(&connects);
                let calls = Arc::clone(&calls);
                Box::pin(async move {
                    connects.fetch_add(1, Ordering::SeqCst);
                    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
                    tokio::spawn(async move {
                        if let Ok(running) = (EchoServer { calls }).serve(server_io).await {
                            let _ = running.waiting().await;
                        }
                    });
                    let client: Client = ().serve(client_io).await?;
                    Ok(client)
                })
            }
        });
        *TEST_CONNECTOR.lock().unwrap() = Some(factory);

        let dir = tempfile::TempDir::new().unwrap();
        write_mcp(
            dir.path(),
            r#"{"mcpServers":{"fs":{"command":"npx","args":["-y","pkg"]}}}"#,
        );
        let mgr = manager_in_sync(dir.path()).await;
        let after_load = connects.load(Ordering::SeqCst);
        assert_eq!(after_load, 1, "load probes once");

        let res = mgr.call_tool("fs", "echo", serde_json::json!({})).await;
        assert!(!res.is_error, "first call must connect: {res:?}");
        let after_call = connects.load(Ordering::SeqCst);
        assert_eq!(after_call, 2, "first call establishes one connection");

        let report = mgr.reload(dir.path(), now_unix()).await;
        assert!(
            report.servers.iter().all(|s| !s.probed),
            "unchanged reload must not probe: {report:?}"
        );
        assert_eq!(
            connects.load(Ordering::SeqCst),
            after_call,
            "reload must not open a new connection for an unchanged server"
        );

        let res = mgr.call_tool("fs", "echo", serde_json::json!({})).await;
        assert!(!res.is_error, "call after reload must succeed: {res:?}");
        assert_eq!(
            connects.load(Ordering::SeqCst),
            after_call,
            "call after reload must reuse the carried-over live connection"
        );

        mgr.shutdown().await;
    }

    // ---- process-group / Job isolation for stdio children ----

    #[cfg(unix)]
    const FAKE_STDIO_MCP_SERVER: &str = r#"
import json
import subprocess
import sys

pidfile = sys.argv[1]
grandchild = subprocess.Popen(
    ["sleep", "30"],
    stdin=subprocess.DEVNULL,
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
)
with open(pidfile, "w") as handle:
    handle.write(str(grandchild.pid))
    handle.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if request_id is None:
        continue
    if method == "initialize":
        result = {
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake", "version": "0.1"},
        }
    elif method == "tools/list":
        result = {"tools": []}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": "ok"}], "isError": False}
    else:
        result = None
    if result is None:
        response = {
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {"code": -32601, "message": "method not found"},
        }
    else:
        response = {"jsonrpc": "2.0", "id": request_id, "result": result}
    sys.stdout.write(json.dumps(response) + "\n")
    sys.stdout.flush()
"#;

    #[cfg(unix)]
    async fn wait_for_pid_file(path: &std::path::Path, timeout: Duration) -> Option<u32> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return Some(pid);
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(unix)]
    async fn wait_dead(pid: u32, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
            if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(unix)]
    fn kill_if_alive(pid: u32) {
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }

    /// Grandchildren spawned by a stdio MCP child must be reaped when a
    /// pending handshake is abandoned (the probe timeout path) and when the
    /// connection is shut down.
    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn stdio_shutdown_and_probe_timeout_reap_grandchildren() {
        let _serial = seam_guard();
        *TEST_CONNECTOR.lock().unwrap() = None;
        let _seam = SeamGuard;

        let dir = tempfile::tempdir().unwrap();

        // Phase 1: abandoning a pending handshake (what `probe_tools` does when
        // CONNECT_TIMEOUT elapses) must reap the whole process group,
        // including a background grandchild.
        let probe_pidfile = dir.path().join("probe-grandchild.pid");
        let script = format!(
            "sleep 30 >/dev/null 2>&1 & echo $! > '{}'; exec sleep 30",
            probe_pidfile.display()
        );
        let probe_cfg = ServerConfig {
            kind: ServerKind::Stdio,
            command: Some("sh".into()),
            args: vec!["-c".into(), script],
            env: std::collections::BTreeMap::new(),
            cwd: None,
            url: None,
            headers: std::collections::BTreeMap::new(),
            enabled: true,
        };
        let probe_task = {
            let probe_cfg = probe_cfg.clone();
            tokio::spawn(async move { probe_tools(&probe_cfg).await })
        };
        let probe_grandchild = wait_for_pid_file(&probe_pidfile, Duration::from_secs(5))
            .await
            .expect("the fake stdio server must start and write its grandchild pid");
        probe_task.abort();
        let _ = probe_task.await;
        let probe_dead = wait_dead(probe_grandchild, Duration::from_millis(500)).await;
        if !probe_dead {
            kill_if_alive(probe_grandchild);
        }
        assert!(
            probe_dead,
            "handshake timeout/abort must reap grandchild {probe_grandchild}"
        );

        // Phase 2: shutdown() must reap a live stdio server's grandchild.
        let server_script = dir.path().join("fake_mcp_server.py");
        std::fs::write(&server_script, FAKE_STDIO_MCP_SERVER).unwrap();
        let shutdown_pidfile = dir.path().join("shutdown-grandchild.pid");
        let shutdown_cfg = ServerConfig {
            kind: ServerKind::Stdio,
            command: Some("python3".into()),
            args: vec![
                server_script.to_string_lossy().into_owned(),
                shutdown_pidfile.to_string_lossy().into_owned(),
            ],
            env: std::collections::BTreeMap::new(),
            cwd: None,
            url: None,
            headers: std::collections::BTreeMap::new(),
            enabled: true,
        };
        let mut manager = McpManager::new_for_test(true);
        manager.insert_server_for_test("fake", shutdown_cfg, true);
        let manager = Arc::new(manager);
        let result = manager
            .call_tool("fake", "echo", serde_json::json!({}))
            .await;
        assert!(!result.is_error, "call_tool must succeed: {result:?}");
        let shutdown_grandchild = wait_for_pid_file(&shutdown_pidfile, Duration::from_secs(5))
            .await
            .expect("the fake stdio server must write its grandchild pid");
        manager.shutdown().await;
        let shutdown_dead = wait_dead(shutdown_grandchild, Duration::from_millis(500)).await;
        if !shutdown_dead {
            kill_if_alive(shutdown_grandchild);
        }
        assert!(
            shutdown_dead,
            "shutdown() must reap grandchild {shutdown_grandchild}"
        );
    }

    /// Reloading changed or removed servers must shut down their old live
    /// clients and reap any grandchildren in their process groups.
    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn reload_reaps_changed_and_removed_server_grandchildren() {
        let _serial = seam_guard();
        *TEST_CONNECTOR.lock().unwrap() = None;
        let _seam = SeamGuard;

        let dir = tempfile::tempdir().unwrap();
        let server_script = dir.path().join("fake_mcp_server.py");
        std::fs::write(&server_script, FAKE_STDIO_MCP_SERVER).unwrap();
        let a_pidfile = dir.path().join("a-grandchild.pid");
        let b_pidfile = dir.path().join("b-grandchild.pid");
        let server = |pidfile: &std::path::Path, enabled: bool| ServerConfig {
            kind: ServerKind::Stdio,
            command: Some("python3".into()),
            args: vec![
                server_script.to_string_lossy().into_owned(),
                pidfile.to_string_lossy().into_owned(),
            ],
            env: std::collections::BTreeMap::new(),
            cwd: None,
            url: None,
            headers: std::collections::BTreeMap::new(),
            enabled,
        };
        let sc_a = server(&a_pidfile, true);
        let sc_b = server(&b_pidfile, true);
        let write_config = |dir: &std::path::Path, a_enabled: bool, include_b: bool| {
            let script = server_script.to_string_lossy().into_owned();
            let mut servers = serde_json::Map::new();
            servers.insert(
                "a".into(),
                serde_json::json!({
                    "command": "python3",
                    "args": [script, a_pidfile.to_string_lossy()],
                    "enabled": a_enabled,
                }),
            );
            if include_b {
                servers.insert(
                    "b".into(),
                    serde_json::json!({
                        "command": "python3",
                        "args": [script, b_pidfile.to_string_lossy()],
                    }),
                );
            }
            let agent_dir = dir.join(".yi-agent");
            std::fs::create_dir_all(&agent_dir).unwrap();
            std::fs::write(
                agent_dir.join("mcp.json"),
                serde_json::json!({"mcpServers": servers}).to_string(),
            )
            .unwrap();
        };
        write_config(dir.path(), true, true);

        // Seed fresh cache entries so load_and_probe does not spawn anything.
        let mut cache = McpCache::load(dir.path());
        cache.put("a", &sc_a, vec![], now_unix());
        cache.put("b", &sc_b, vec![], now_unix());
        cache.save(dir.path()).unwrap();

        let cfg = McpConfig::load(dir.path()).unwrap().unwrap();
        let manager = McpManager::load_and_probe(cfg, dir.path()).await.unwrap();
        for server in ["a", "b"] {
            let result = manager
                .call_tool(server, "echo", serde_json::json!({}))
                .await;
            assert!(
                !result.is_error,
                "call_tool({server}) must succeed: {result:?}"
            );
        }
        let a_grandchild = wait_for_pid_file(&a_pidfile, Duration::from_secs(5))
            .await
            .expect("server a writes its grandchild pid");
        let b_grandchild = wait_for_pid_file(&b_pidfile, Duration::from_secs(5))
            .await
            .expect("server b writes its grandchild pid");

        // Change server a (enabled false => config differs, so no probe is
        // attempted) and remove server b.
        write_config(dir.path(), false, false);
        manager.reload(dir.path(), now_unix()).await;

        let a_dead = wait_dead(a_grandchild, Duration::from_millis(500)).await;
        if !a_dead {
            kill_if_alive(a_grandchild);
        }
        assert!(
            a_dead,
            "reload must reap changed server's grandchild {a_grandchild}"
        );
        let b_dead = wait_dead(b_grandchild, Duration::from_millis(500)).await;
        if !b_dead {
            kill_if_alive(b_grandchild);
        }
        assert!(
            b_dead,
            "reload must reap removed server's grandchild {b_grandchild}"
        );
    }
}

#[cfg(test)]
mod windows_command_tests {
    use super::*;
    use std::ffi::OsStr;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    /// 搭一个假的 Windows PATH 目录:真实创建 `npx.cmd` 让存在性检查通过。
    fn fake_path_dir(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            std::fs::write(dir.path().join(name), "@echo off\r\n").unwrap();
        }
        dir
    }

    #[test]
    fn resolve_bare_command_to_cmd_shim_via_path_pathext() {
        let dir = fake_path_dir(&["npx.cmd"]);
        let path_env = dir.path().as_os_str();
        let pathext = OsStr::new(".COM;.EXE;.BAT;.CMD");

        let (program, args) =
            resolve_windows_stdio_command("npx", &s(&["-y", "pkg"]), Some(path_env), Some(pathext));

        assert_eq!(program, "cmd.exe", "a .cmd shim must run through cmd.exe");
        assert_eq!(args[0], "/E:ON", "command extensions must be forced on");
        assert_eq!(args[1], "/V:OFF", "delayed expansion must be forced off");
        assert_eq!(args[2], "/D");
        assert_eq!(args[3], "/S");
        assert_eq!(args[4], "/C");
        let line = &args[5];
        assert!(
            line.contains("npx.cmd") && line.contains("-y") && line.contains("pkg"),
            "command line must carry the resolved shim and args, got: {line:?}"
        );
        assert_eq!(args.len(), 6, "/E:ON /V:OFF /D /S /C <one command string>");
    }

    #[test]
    fn resolve_explicit_cmd_path_keeps_its_directory_in_the_wrapped_command() {
        let dir = fake_path_dir(&["tool.cmd"]);
        let path = dir.path().join("tool.cmd");
        let path = path.to_string_lossy().into_owned();

        let (program, args) = resolve_windows_stdio_command(&path, &s(&["--flag"]), None, None);

        assert_eq!(program, "cmd.exe");
        let line = &args[5];
        assert!(
            line.contains("tool.cmd"),
            "resolved shim name must appear, got: {line:?}"
        );
        assert!(
            line.contains(&dir.path().to_string_lossy().to_string()),
            "explicit .cmd path must keep its directory so cmd.exe finds it even \
             when the directory is not on PATH, got: {line:?}"
        );
        assert!(line.contains("--flag"), "args must survive, got: {line:?}");
    }

    #[test]
    fn resolve_bare_command_prefers_exe_over_cmd_in_pathext_order() {
        let dir = fake_path_dir(&["npx.cmd", "npx.exe", "npx.bat"]);
        let (program, args) = resolve_windows_stdio_command(
            "npx",
            &[],
            Some(dir.path().as_os_str()),
            Some(OsStr::new(".EXE;.CMD")),
        );

        let expected = dir.path().join("npx.exe").to_string_lossy().into_owned();
        assert_eq!(
            program, expected,
            "no shell wrapper for a real .exe, and resolved directory must be preserved"
        );
        assert!(args.is_empty(), "got: {args:?}");
    }

    #[test]
    fn resolve_bare_command_keeps_resolved_dir_for_exe_and_com_across_path() {
        let dir1 = fake_path_dir(&["other.exe"]);
        let dir2 = fake_path_dir(&["Npx.EXE", "tool.com"]);
        let path_env = format!(
            "{};{}",
            dir1.path().to_string_lossy(),
            dir2.path().to_string_lossy()
        );

        let (program, args) = resolve_windows_stdio_command(
            "npx",
            &s(&["-y", "pkg"]),
            Some(OsStr::new(&path_env)),
            Some(OsStr::new(".COM;.EXE;.CMD")),
        );
        assert_eq!(
            program,
            dir2.path().join("Npx.EXE").to_string_lossy().into_owned()
        );
        assert_eq!(args, s(&["-y", "pkg"]));

        let (program, args) = resolve_windows_stdio_command(
            "tool",
            &s(&["--flag"]),
            Some(OsStr::new(&path_env)),
            Some(OsStr::new(".COM;.EXE;.CMD")),
        );
        assert_eq!(
            program,
            dir2.path().join("tool.com").to_string_lossy().into_owned()
        );
        assert_eq!(args, s(&["--flag"]));
    }

    #[test]
    fn resolve_bare_command_to_bat_is_also_wrapped() {
        let dir = fake_path_dir(&["tool.bat"]);
        let (program, args) = resolve_windows_stdio_command(
            "tool",
            &s(&["x"]),
            Some(dir.path().as_os_str()),
            Some(OsStr::new(".BAT")),
        );

        assert_eq!(program, "cmd.exe");
        assert_eq!(args[..3], ["/E:ON", "/V:OFF", "/D"]);
        assert!(args[5].contains("tool.bat"));
    }

    #[test]
    fn resolve_command_with_existent_exe_path_is_left_alone() {
        let dir = fake_path_dir(&["server.exe"]);
        let exe = dir.path().join("server.exe");
        let exe = exe.to_string_lossy().to_string();

        let (program, args) = resolve_windows_stdio_command(&exe, &s(&["--port", "1"]), None, None);

        assert_eq!(program, exe);
        assert_eq!(args, s(&["--port", "1"]));
    }

    #[test]
    fn resolve_unknown_command_is_returned_unchanged_for_the_os_to_report() {
        let (program, args) = resolve_windows_stdio_command(
            "definitely-not-installed-xyz",
            &s(&["a"]),
            Some(OsStr::new("/nonexistent/path/for/tests")),
            Some(OsStr::new(".CMD;.EXE")),
        );

        assert_eq!(program, "definitely-not-installed-xyz");
        assert_eq!(args, s(&["a"]));
    }

    #[test]
    fn resolve_command_with_dot_but_no_match_is_untouched() {
        // 有扩展名的命令不再尝试补 PATHEXT。
        let dir = fake_path_dir(&["npx.cmd"]);
        let (program, args) = resolve_windows_stdio_command(
            "npx.js",
            &[],
            Some(dir.path().as_os_str()),
            Some(OsStr::new(".CMD")),
        );
        assert_eq!(program, "npx.js");
        assert!(args.is_empty());
    }

    /// 显式写全扩展名的裸 `.cmd`/`.bat`（例如 `npx.cmd`）同样必须包
    /// `cmd.exe`：`command.contains('.')` 不能先于批处理判定短路。
    #[test]
    fn resolve_bare_cmd_with_extension_is_wrapped_and_resolved_via_path() {
        let dir = fake_path_dir(&["Npx.CMD"]);
        let (program, args) = resolve_windows_stdio_command(
            "npx.cmd",
            &s(&["-y", "pkg"]),
            Some(dir.path().as_os_str()),
            Some(OsStr::new(".CMD;.EXE")),
        );

        assert_eq!(program, "cmd.exe", "explicit .cmd name must wrap cmd.exe");
        assert_eq!(args[..3], ["/E:ON", "/V:OFF", "/D"]);
        let line = &args[5];
        assert!(
            line.contains(&dir.path().to_string_lossy().to_string()),
            "PATH-resolved full path must be used, got: {line:?}"
        );
        assert!(
            line.to_lowercase().contains("npx.cmd"),
            "matched file (case-insensitive) must appear, got: {line:?}"
        );
        assert!(line.contains("-y") && line.contains("pkg"), "got: {line:?}");
    }

    #[test]
    fn resolve_bare_bat_with_extension_is_wrapped() {
        let dir = fake_path_dir(&["tool.bat"]);
        let (program, args) = resolve_windows_stdio_command(
            "tool.bat",
            &s(&["x"]),
            Some(dir.path().as_os_str()),
            None,
        );

        assert_eq!(program, "cmd.exe");
        assert_eq!(args[..3], ["/E:ON", "/V:OFF", "/D"]);
        assert!(args[5].contains("tool.bat"), "got: {:?}", args[5]);
        assert!(args[5].starts_with('"') && args[5].ends_with('"'));
    }

    /// PATH 里找不到的 `npx.cmd` 仍包 `cmd.exe`（由 shell 再找一次），而不是
    /// 交给 CreateProcess 去报「不是可执行文件」。
    #[test]
    fn resolve_bare_cmd_missing_from_path_is_still_wrapped() {
        let (program, args) = resolve_windows_stdio_command(
            "npx.cmd",
            &s(&["-y", "pkg"]),
            Some(OsStr::new("/nonexistent/path/for/tests")),
            None,
        );
        assert_eq!(program, "cmd.exe");
        assert_eq!(args[..3], ["/E:ON", "/V:OFF", "/D"]);
        assert!(args[5].contains("npx.cmd"), "got: {:?}", args[5]);
    }

    #[test]
    fn resolve_non_batch_extensions_are_left_alone() {
        let dir = fake_path_dir(&["node.exe", "npx.js"]);
        let path_env = Some(dir.path().as_os_str());

        let (program, args) =
            resolve_windows_stdio_command("node.exe", &s(&["--version"]), path_env, None);
        assert_eq!(program, "node.exe");
        assert_eq!(args, s(&["--version"]));

        let (program, args) = resolve_windows_stdio_command("npx.js", &s(&["-y"]), path_env, None);
        assert_eq!(program, "npx.js");
        assert_eq!(args, s(&["-y"]));
    }

    /// `connect()` 必须把 `cmd.exe` 的命令行用 `raw_arg` 原样交给
    /// CreateProcess；`cmd_shim_parts` 是它识别 `wrap_cmd_shim` 产物的依据。
    #[test]
    fn cmd_shim_parts_splits_prefix_and_raw_command_line() {
        let dir = fake_path_dir(&["npx.cmd"]);
        let (program, args) = resolve_windows_stdio_command(
            "npx",
            &s(&["-y", "pkg"]),
            Some(dir.path().as_os_str()),
            Some(OsStr::new(".CMD")),
        );

        let (prefix, line) = cmd_shim_parts(&program, &args).expect("shim args must be recognised");
        assert_eq!(prefix, ["/E:ON", "/V:OFF", "/D", "/S", "/C"]);
        assert_eq!(
            line, args[5],
            "the raw arg is the whole quoted command line"
        );
        assert!(line.starts_with('"') && line.ends_with('"'));
    }

    #[test]
    fn cmd_shim_parts_ignores_non_shim_commands() {
        // 配置里手写的 cmd.exe /C <line>（无 /E:ON /V:OFF /D /S、无外层引号）保持普通 args 语义。
        let manual = s(&["/C", "echo hi"]);
        assert!(cmd_shim_parts("cmd.exe", &manual).is_none());

        // 非 cmd.exe 程序（即使参数碰巧同名）不识别。
        let shim = s(&["/E:ON", "/V:OFF", "/D", "/S", "/C", "\"tool.cmd --x\""]);
        assert!(cmd_shim_parts("node.exe", &shim).is_none());
        // 外层没有成对引号的命令串不是 wrap_cmd_shim 的产物。
        let bare = s(&["/E:ON", "/V:OFF", "/D", "/S", "/C", "tool.cmd --x"]);
        assert!(cmd_shim_parts("cmd.exe", &bare).is_none());
        // 缺少 /E:ON /V:OFF（如手写 /V:ON）不是 wrap_cmd_shim 的产物。
        let delayed = s(&["/E:ON", "/V:ON", "/D", "/S", "/C", "\"tool.cmd --x\""]);
        assert!(cmd_shim_parts("cmd.exe", &delayed).is_none());
    }

    #[test]
    fn cmd_wrapper_quotes_arguments_with_spaces_and_special_chars() {
        let dir = fake_path_dir(&["my tool.cmd"]);
        let (program, args) = resolve_windows_stdio_command(
            "my tool",
            &s(&["hello world", "a&b", "quote\"inside"]),
            Some(dir.path().as_os_str()),
            Some(OsStr::new(".CMD")),
        );

        assert_eq!(program, "cmd.exe");
        let line = &args[5];
        assert!(
            line.contains("\"hello world\""),
            "spaced arg must be quoted, got: {line:?}"
        );
        assert!(
            line.contains("a^&b") || line.contains("\"a&b\""),
            "cmd metacharacter must be neutralised, got: {line:?}"
        );
        assert!(
            !line.starts_with("/D") && line.starts_with('"'),
            "command string must be wrapped in one outer quote pair for /S /C, got: {line:?}"
        );
        assert!(line.ends_with('"'), "outer quote must close, got: {line:?}");
        let _ = args;
    }

    #[test]
    fn cmd_wrapper_uses_outer_quotes_around_the_whole_command() {
        let dir = fake_path_dir(&["npx.cmd"]);
        let (_, args) = resolve_windows_stdio_command(
            "npx",
            &s(&["-y", "@modelcontextprotocol/server-everything"]),
            Some(dir.path().as_os_str()),
            Some(OsStr::new(".CMD")),
        );
        let line = &args[5];
        // cmd.exe /S /C "..." 约定:整条命令用一对引号包住,cmd 会剥掉最外层一对。
        assert!(line.starts_with('"'), "got: {line:?}");
        assert!(line.ends_with('"'), "got: {line:?}");
    }

    #[test]
    fn pathext_falls_back_to_default_when_unset() {
        let dir = fake_path_dir(&["npx.cmd"]);
        let (program, _) =
            resolve_windows_stdio_command("npx", &[], Some(dir.path().as_os_str()), None);
        assert_eq!(program, "cmd.exe", "default PATHEXT must include .CMD");
    }

    #[test]
    fn path_falls_back_to_process_path_when_arg_is_none() {
        // 不启动进程,只是确认 None 不会 panic 并返回原命令。
        let (program, args) =
            resolve_windows_stdio_command("some-command-that-does-not-exist-xyz", &[], None, None);
        assert_eq!(program, "some-command-that-does-not-exist-xyz");
        assert!(args.is_empty());
    }

    #[test]
    fn resolve_windows_stdio_command_handles_extensionless_path_with_cmd_sibling() {
        let dir = tempfile::tempdir().unwrap();
        // 无扩展名的 POSIX shim 与 Windows 的 .cmd 兄弟并存：Windows 必须优先 .cmd。
        std::fs::write(dir.path().join("my-mcp"), "#!/bin/sh\n").unwrap();
        std::fs::write(dir.path().join("my-mcp.cmd"), "@echo off\r\n").unwrap();
        // `./my-mcp` 走的是同一条 `looks_like_path` 分支；用绝对路径避免改进程 cwd。
        let cmd = format!("{}/my-mcp", dir.path().display());

        let (program, args) = resolve_windows_stdio_command(
            &cmd,
            &s(&["--stdio"]),
            None,
            Some(OsStr::new(".CMD;.EXE")),
        );

        assert_eq!(
            program, "cmd.exe",
            "extensionless path must prefer the .cmd sibling and wrap cmd.exe"
        );
        assert_eq!(args[..3], ["/E:ON", "/V:OFF", "/D"]);
        let line = args[5].to_lowercase();
        assert!(
            line.contains("my-mcp.cmd"),
            "resolved shim must be my-mcp.cmd, got: {line:?}"
        );
        assert!(line.contains("--stdio"), "got: {line:?}");
    }

    #[test]
    fn resolve_windows_stdio_command_handles_dotted_name_and_quoted_path_and_env_override() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("foo.bar.cmd"), "@echo off\r\n").unwrap();
        let mut sc = ServerConfig {
            kind: crate::config::ServerKind::Stdio,
            command: Some("foo.bar".into()),
            args: vec![],
            env: Default::default(),
            cwd: None,
            url: None,
            headers: Default::default(),
            enabled: true,
        };
        // PATH 条目带引号（`"<dir>"`），且键名大小写与常规不同：都要被正确接受。
        sc.env
            .insert("Path".into(), format!("\"{}\"", dir.path().display()));
        sc.env.insert("pathext".into(), ".CMD;.EXE".into());

        let (path_env, pathext_env) = windows_path_pathext_from_env(&sc.env);
        let (program, args) = resolve_windows_stdio_command(
            "foo.bar",
            &s(&["--x"]),
            path_env.as_deref(),
            pathext_env.as_deref(),
        );

        assert_eq!(
            program, "cmd.exe",
            "foo.bar must probe foo.bar<ext> and wrap .cmd"
        );
        assert_eq!(args[..3], ["/E:ON", "/V:OFF", "/D"]);
        let line = args[5].to_lowercase();
        assert!(
            line.contains("foo.bar.cmd"),
            "dotted name must resolve foo.bar.cmd, got: {line:?}"
        );
        assert!(
            line.contains(&dir.path().to_string_lossy().to_lowercase()),
            "quoted PATH entry must be unquoted and used for lookup, got: {line:?}"
        );
    }

    // ---- quoting hardening: `cmd.exe` injection / argument corruption ----

    /// 按 cmd.exe 第 2 阶段的规则扫描一个 token：`"` 切换引号状态，反斜杠**不**转义引号。
    /// 返回第一个落在引号外的 cmd 元字符，没有则返回 `None`。
    fn cmd_metachar_outside_quotes(token: &str) -> Option<char> {
        let mut in_quotes = false;
        for c in token.chars() {
            if c == '"' {
                in_quotes = !in_quotes;
            } else if !in_quotes && matches!(c, '&' | '|' | '<' | '>' | '^' | '(' | ')' | '%' | '!')
            {
                return Some(c);
            }
        }
        None
    }

    /// 用 `CommandLineToArgvW`（MSVC CRT，2008 后规则）解析 token：即目标程序最终收到的 argv。
    fn crt_parse_args(token: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        let mut chars = token.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    let mut count = 1;
                    while chars.peek() == Some(&'\\') {
                        chars.next();
                        count += 1;
                    }
                    if chars.peek() == Some(&'"') {
                        for _ in 0..count / 2 {
                            cur.push('\\');
                        }
                        if count % 2 == 1 {
                            chars.next();
                            cur.push('"');
                        }
                    } else {
                        for _ in 0..count {
                            cur.push('\\');
                        }
                    }
                }
                '"' if in_quotes => match chars.peek() {
                    Some('"') => {
                        chars.next();
                        cur.push('"');
                    }
                    Some(_) => in_quotes = false,
                    None => break,
                },
                '"' => in_quotes = true,
                ' ' | '\t' if !in_quotes => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                    while matches!(chars.peek(), Some(' ') | Some('\t')) {
                        chars.next();
                    }
                }
                _ => cur.push(c),
            }
        }
        if !cur.is_empty() || in_quotes {
            out.push(cur);
        }
        out
    }

    /// cmd.exe 第 1 阶段 `%VAR%` 展开的模型（只建模证明 `%cd:~,%` 空操作所需的
    /// 那一小部分，不是完整 cmd 解析器）：
    /// `%` 后不是变量名首字符时是字面量；`%var%` 命中变量则展开；`:~,` 取零长度子串。
    fn cmd_expand_percent(input: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
        let chars: Vec<char> = input.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '%' {
                out.push(chars[i]);
                i += 1;
                continue;
            }
            match chars.get(i + 1) {
                // `%%`：前一个 `%` 是字面量，从第二个 `%` 起继续找变量名。
                Some('%') => {
                    out.push('%');
                    i += 1;
                }
                Some(next) if next.is_ascii_alphanumeric() || *next == '_' => {
                    let mut end = i + 2;
                    while end < chars.len() && chars[end] != '%' {
                        end += 1;
                    }
                    if end >= chars.len() {
                        out.push('%');
                        i += 1;
                        continue;
                    }
                    let spec: String = chars[i + 1..end].iter().collect();
                    match spec.split_once(':') {
                        None => match lookup(&spec) {
                            Some(v) => out.push_str(&v),
                            None => {
                                out.push('%');
                                out.push_str(&spec);
                                out.push('%');
                            }
                        },
                        Some((name, modifier)) if modifier.starts_with('~') => {
                            // `%var:~start,len%`：`:~,`（区间皆空）是零长度切片，展开为空。
                            if lookup(name).is_none() {
                                out.push('%');
                                out.push_str(&spec);
                                out.push('%');
                            }
                        }
                        Some(_) => {
                            out.push('%');
                            out.push_str(&spec);
                            out.push('%');
                        }
                    }
                    i = end + 1;
                }
                _ => {
                    out.push('%');
                    i += 1;
                }
            }
        }
        out
    }

    #[test]
    fn quote_cmd_arg_prevents_quote_breakout_and_metachar_injection() {
        let arg = r#"foo" & calc.exe & ""#;
        let quoted = quote_cmd_arg(arg);

        assert!(
            cmd_metachar_outside_quotes(&quoted).is_none(),
            "no cmd metacharacter may escape the quoted token, got: {quoted:?}"
        );
        assert_eq!(
            quoted.matches('"').count() % 2,
            0,
            "quotes must balance so cmd ends outside the quoted region, got: {quoted:?}"
        );
        assert_eq!(
            crt_parse_args(&quoted),
            vec![arg.to_string()],
            "the literal value must reach the target process intact, got: {quoted:?}"
        );
    }

    #[test]
    fn quote_cmd_arg_doubles_trailing_backslashes() {
        let arg = r"C:\Program Files\my dir\";
        let quoted = quote_cmd_arg(arg);

        assert!(
            quoted.starts_with('"'),
            "a path with spaces must be quoted, got: {quoted:?}"
        );
        assert!(
            quoted.ends_with(r#"\\""#),
            "a trailing backslash must be doubled before the closing quote, got: {quoted:?}"
        );
        assert_eq!(
            crt_parse_args(&quoted),
            vec![arg.to_string()],
            "the trailing backslash must not swallow the closing quote, got: {quoted:?}"
        );
    }

    #[test]
    fn quote_cmd_arg_neutralizes_percent_expansion() {
        let arg = "%PATH%";
        let escaped = quote_cmd_arg(arg);
        let lookup = |name: &str| match name {
            "PATH" => Some(r"C:\secret\path".to_string()),
            "cd" => Some(r"C:\work".to_string()),
            _ => None,
        };

        // 先证明未转义时 cmd.exe 真会展开：模拟器不是摆设。
        assert_eq!(cmd_expand_percent(arg, lookup), r"C:\secret\path");

        let expanded = cmd_expand_percent(&escaped, lookup);
        assert!(
            !expanded.contains(r"C:\secret\path"),
            "cmd.exe must not expand %PATH%, got: {expanded:?} (escaped: {escaped:?})"
        );
        assert_eq!(
            crt_parse_args(&expanded),
            vec![arg.to_string()],
            "the literal %PATH% must survive cmd.exe, got: {expanded:?} (escaped: {escaped:?})"
        );
    }

    #[test]
    fn quote_cmd_arg_preserves_lone_percent() {
        let arg = "50%";
        let lookup = |name: &str| match name {
            "cd" => Some(r"C:\work".to_string()),
            _ => None,
        };

        // 未转义的孤立 `%` 在 cmd 第 1 阶段是字面量：模拟器先证明这一点。
        assert_eq!(cmd_expand_percent(arg, lookup), arg);

        let escaped = quote_cmd_arg(arg);
        let expanded = cmd_expand_percent(&escaped, lookup);
        assert_eq!(
            crt_parse_args(&expanded),
            vec![arg.to_string()],
            "a lone % must survive cmd.exe, got: {expanded:?} (escaped: {escaped:?})"
        );
    }

    #[test]
    fn ensure_cmd_safe_input_rejects_control_characters() {
        assert!(ensure_cmd_safe_input("npx", &s(&["-y", "pkg"])).is_ok());
        assert!(ensure_cmd_safe_input("npx\r\ncalc", &[]).is_err());
        assert!(ensure_cmd_safe_input("npx", &s(&["a\nb"])).is_err());
        assert!(ensure_cmd_safe_input("npx", &s(&["a\0b"])).is_err());

        // `quote_cmd_arg` 是兜底：即使绕过前置校验也不会把控制字符交给 cmd.exe。
        for control in ["a\rb", "a\nb", "a\0b"] {
            let out = quote_cmd_arg(control);
            assert!(
                !out.chars().any(|c| matches!(c, '\r' | '\n' | '\0')),
                "control characters must be stripped, got: {out:?}"
            );
        }
    }
}

#[cfg(test)]
mod map_result_tests {
    use super::*;
    use rmcp::model::{CallToolResult, ContentBlock as McpContent};
    use yi_agent_core::message::{ContentBlock, ImageDetail, ImageSource};

    /// 内容块映射表：文本透传、图片转 base64 且 detail=High、其它块转 JSON
    /// 文本、工具层 `is_error` 透传。
    #[test]
    fn content_blocks_map_to_expected_tool_results() {
        let text = map_result(CallToolResult::success(vec![McpContent::text("hello")]));
        assert!(!text.is_error, "success must not be an error");
        assert_eq!(text.content, vec![ContentBlock::Text("hello".into())]);

        let image = map_result(CallToolResult::success(vec![McpContent::image(
            "ZGF0YQ==",
            "image/png",
        )]));
        assert_eq!(
            image.content,
            vec![ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "ZGF0YQ==".into(),
                },
                detail: ImageDetail::High,
                path: None,
            }],
            "image block must map to a base64 image with high detail"
        );

        let other = map_result(CallToolResult::success(vec![McpContent::embedded_text(
            "file:///x",
            "contents",
        )]));
        assert_eq!(
            other.content.len(),
            1,
            "non-text block maps to one text block"
        );
        match &other.content[0] {
            ContentBlock::Text(t) => {
                assert!(t.contains("resource"), "expected resource JSON, got {t}");
                assert!(t.contains("file:///x"), "expected uri JSON, got {t}");
            }
            block => panic!("expected a text block, got {block:?}"),
        }

        let error = map_result(CallToolResult::error(vec![McpContent::text("boom")]));
        assert!(error.is_error, "tool-level error flag must be preserved");
        assert_eq!(error.content, vec![ContentBlock::Text("boom".into())]);
    }

    /// 空内容兜底：有 `structuredContent` 时序列化成文本，否则给空文本块。
    #[test]
    fn empty_content_falls_back_to_structured_or_empty_text() {
        let structured: CallToolResult = serde_json::from_value(serde_json::json!({
            "content": [],
            "structuredContent": {"answer": 42}
        }))
        .unwrap();
        assert_eq!(
            map_result(structured).content,
            vec![ContentBlock::Text("{\"answer\":42}".into())],
            "structuredContent must serialize to text when content is empty"
        );

        let bare: CallToolResult =
            serde_json::from_value(serde_json::json!({"content": []})).unwrap();
        assert_eq!(
            map_result(bare).content,
            vec![ContentBlock::Text(String::new())],
            "empty content without structuredContent must yield one empty text block"
        );
    }
}
