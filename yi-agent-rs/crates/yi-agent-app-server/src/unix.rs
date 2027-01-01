//! 远端常驻 `app-server` 的 Unix Domain Socket 传输层（`--listen unix://<path>`）。
//!
//! 与 stdio / ws 共用**一套**主循环（thread 会话、审批表都在其中）:每条接入的
//! UDS 连接按行（NDJSON）收发 JSON-RPC 帧,共享同一个 `Broadcaster`,并以
//! `Scope::Admin` 登记(唯一准入凭据是 socket 文件的 `0600` 权限 + 用户私有的
//! `0700` 实例目录,等价于 SSH 身份,故不再引入配对 token)。
//!
//! 与 ws 的关键差异(远端常驻语义,见 spec §3.1):
//! 1. `serve()` 传入的 `stdio_eof` 为 `None` 且 hub 里没有 `ClientId::local()`,
//!    因此 0 客户端时主循环、定时 tick 与在途 turn 全都继续运行;
//! 2. 审批策略为 [`ApprovalDisconnectPolicy::PersistUntilResolved`]:断连不中止
//!    在途审批、也不触发 5 分钟自动拒绝,客户端重连后经 `initialize` 重放;
//! 3. 进程级独占 `flock`（`remote-app-server.lock`）保证同一实例根最多一个常驻
//!    实例;退出时清理 `remote-app-server.sock` 与 `remote-app-server.meta.json`。

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};

use crate::broadcast::{Broadcaster, ClientId};
use crate::pairing::PairingState;
use crate::protocol::Scope;
use crate::server::{
    AgentFactory, ApprovalDisconnectPolicy, BuiltAgent, ClientInitialized, ClientScopes,
    PERMISSION_TIMEOUT, RuntimeAttachments, pump_stdout, read_lines, serve,
};
use crate::workspace_index::WorkspaceIndex;
use yi_agent_runtime::config::RuntimeConfig;

/// [`serve_unix`] 的配置：运行期设置绑定。
///
/// 与 [`crate::ws::WsServerConfig`] 同形（默认值 = 历史静态装配），便于 CLI 两条
/// 生产入口用同一种方式传 `binding`。
#[derive(Default)]
pub struct UnixServerConfig {
    /// 进程级运行期设置绑定；`None` 走静态装配（测试接缝默认）。
    pub binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
}

/// 远端常驻 `app-server` 的元数据（原子落盘到 `remote-app-server.meta.json`）。
///
/// `attach` / `stop` 与桌面端的旧版本清理脚本都读它：`pid` 用于发 `SIGTERM`，
/// `version` 用于判断是否需要平滑替换，`socket_path` 用于定位 UDS，`started_at`
/// 是 Unix 纪元秒（仅诊断用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServerMeta {
    pub pid: u32,
    pub version: String,
    pub socket_path: String,
    pub started_at: i64,
}

/// 常驻实例的独占锁文件：`<instance_home>/remote-app-server.lock`。
pub fn remote_server_lock_path(instance_home: &Path) -> PathBuf {
    instance_home.join("remote-app-server.lock")
}

/// 常驻实例的元数据文件：`<instance_home>/remote-app-server.meta.json`。
pub fn remote_server_meta_path(instance_home: &Path) -> PathBuf {
    instance_home.join("remote-app-server.meta.json")
}

/// 默认的 UDS 路径：`<instance_home>/remote-app-server.sock`。
pub fn default_remote_socket_path(instance_home: &Path) -> PathBuf {
    instance_home.join("remote-app-server.sock")
}

/// 用一个 UDS 路径跑常驻传输（生产入口）。
///
/// 与 `serve_ws` 同构:启动期一次性工作（[`crate::server::run_production_startup`]）
/// **只**放在这里,不放进测试接缝 [`serve_unix_body`]——后者跑在 libtest 二进制里,
/// 真起常驻循环会让每个测试递归地把自己当 daemon 拉起来。
///
/// 返回时保证:socket 文件与 meta 文件已清理、实例锁已释放（见 [`serve_unix_core`]
/// 的 `UnixArtifacts` / `FileLock` 守卫）。
pub async fn serve_unix(
    socket_path: PathBuf,
    cfg: RuntimeConfig,
    workspaces: Arc<WorkspaceIndex>,
    config: UnixServerConfig,
) -> anyhow::Result<()> {
    let resident_dir = yi_agent_store::resident::default_dir().unwrap_or_default();
    crate::server::run_production_startup(&resident_dir);
    serve_unix_body(socket_path, cfg, workspaces, config).await
}

/// [`serve_unix`] 去掉启动期工作的本体:可被测试直接调用（测试入参是隔离
/// tempdir,不该迁移真实 `$HOME` 的登记表,更不该拉起真实 daemon）。
///
/// 运行期装配走统一的 [`crate::server::build_production_runtime`]（主题、3 个
/// 设置闸门、`CatalogWatcher`、`RuntimeAttachments`、`production_factory_with_binding`）。
pub(crate) async fn serve_unix_body(
    socket_path: PathBuf,
    cfg: RuntimeConfig,
    workspaces: Arc<WorkspaceIndex>,
    config: UnixServerConfig,
) -> anyhow::Result<()> {
    let resident_dir = yi_agent_store::resident::default_dir().unwrap_or_default();
    let runtime = crate::server::build_production_runtime(&cfg, config.binding, resident_dir);
    serve_unix_core(
        socket_path,
        cfg,
        workspaces,
        runtime.attachments,
        runtime.factory,
    )
    .await
}

/// [`serve_unix_body`] 的可注入 agent 工厂版本:测试用 mock provider（如审批 E2E）。
///
/// 与 [`crate::ws::serve_ws_inner`] 同形:附件仍用统一生产装配
/// [`crate::server::production_attachments`],避免测试装配与生产装配漂移。
#[allow(dead_code)] // Test seam; production goes through `serve_unix`/`serve_unix_body`.
pub(crate) async fn serve_unix_inner<F>(
    socket_path: PathBuf,
    cfg: RuntimeConfig,
    workspaces: Arc<WorkspaceIndex>,
    theme: crate::theme_tool::ThemeHandle,
    live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    build_agent: F,
) -> anyhow::Result<()>
where
    F: Fn(
            Option<yi_agent_core::Session>,
            &std::path::Path,
            crate::thread_store::ThreadMode,
            &crate::server::SessionAssembleContext,
        ) -> anyhow::Result<BuiltAgent>
        + Send
        + Sync
        + 'static,
{
    let resident_dir = yi_agent_store::resident::default_dir().unwrap_or_default();
    let attachments = crate::server::production_attachments(theme, live_settings, resident_dir);
    serve_unix_core(
        socket_path,
        cfg,
        workspaces,
        attachments,
        Box::new(build_agent),
    )
    .await
}

/// 生产入口与测试接缝共用的本体:锁 + 绑定 + 元数据落盘,然后把共享主循环交给
/// `serve()`,并在 UDS accept 循环里接入一个个客户端。
async fn serve_unix_core(
    socket_path: PathBuf,
    cfg: RuntimeConfig,
    workspaces: Arc<WorkspaceIndex>,
    attachments: RuntimeAttachments,
    build_agent: AgentFactory,
) -> anyhow::Result<()> {
    // 实例根 = socket 所在目录（生产即 `<instance_home>`）。锁与元数据都与 socket
    // 同目录,故 `attach` / `stop` 用同一个 `instance_home` 推出的路径必然一致。
    let instance_home = instance_home_for_socket(&socket_path);

    // 1. 私有实例目录（0700）。**必须**在拿锁之前: `flock::try_lock` 内部的
    //    `open_lock_file` 会 `create_dir_all(parent)`,先拿锁就会按 umask(通常
    //    0755)建出目录,使 `ensure_private_instance_dir` 里「只收紧自己新建的目录」
    //    的判断失效,`0700` 永远不会落地。反过来对活着的实例是安全的:目录已存在,
    //    本函数是纯粹的 no-op。
    ensure_private_instance_dir(&instance_home)?;

    // 2. 独占实例锁:拿不到说明已有活着的常驻实例。**先**拿锁再碰 socket/meta,
    //    被拒绝的第二个实例因此不会破坏活着的那个（它的 socket 仍然可连）。
    let lock_path = remote_server_lock_path(&instance_home);
    let _lock = match yi_agent_paths::flock::try_lock(&lock_path)
        .map_err(|e| anyhow::anyhow!("failed to lock {}: {e}", lock_path.display()))?
    {
        yi_agent_paths::flock::TryLockOutcome::Acquired(lock) => lock,
        yi_agent_paths::flock::TryLockOutcome::Contended => {
            anyhow::bail!("remote app-server is already running");
        }
    };

    // 3. 干净的 socket 路径 + 绑定 + `0600`。
    // 残留的旧 socket 会挡住 `bind`（EADDRINUSE）。此刻我们持有实例锁,原来的
    // 持有者要么已退出、要么被 `kill -9`,所以删它是安全的。
    if socket_path.exists() {
        std::fs::remove_file(&socket_path).map_err(|e| {
            anyhow::anyhow!(
                "failed to remove stale socket {}: {e}",
                socket_path.display()
            )
        })?;
    }
    let listener = tokio::net::UnixListener::bind(&socket_path).map_err(|e| {
        anyhow::anyhow!("failed to bind unix socket {}: {e}", socket_path.display())
    })?;
    // 绑定后立刻收紧权限:UDS 的唯一准入凭据就是文件权限（同用户可连 = Admin）。
    // `bind` 到 `chmod` 之间理论上有一个极短窗口（文件先按 umask 建出来）,这是标准库
    // `bind` API 的固有限制;实例目录本身是 `0700`,窗口内也只有本用户可达。
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| anyhow::anyhow!("failed to chmod socket {}: {e}", socket_path.display()))?;

    // 4. 元数据原子落盘（`attach` / `stop` / 旧版本清理脚本读它）。
    let meta_path = remote_server_meta_path(&instance_home);
    let meta = RemoteServerMeta {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        socket_path: socket_path.display().to_string(),
        started_at: unix_now_secs(),
    };
    write_meta_atomic(&meta_path, &meta)?;

    // 从这里起,任何离开路径（干净退出、`?` 早返、任务被 abort）都清掉 socket 与
    // meta:悬空的 socket 会挡住下一次 bind,悬空的 meta 会让 `attach` 以为还活着。
    let _artifacts = UnixArtifacts {
        socket_path: socket_path.clone(),
        meta_path,
    };

    // 5. 共享状态,与 ws 同型:同一个扇出中心、同一条入站 channel、同一对状态表。
    let hub = Arc::new(Broadcaster::new());
    let (inbound_tx, inbound_rx) = mpsc::channel::<(ClientId, anyhow::Result<String>)>(64);
    // 每连接一次的 scope 登记:UDS 准入即 Admin（见 `spawn_unix_connection`）。
    let client_scopes: ClientScopes = Arc::new(Mutex::new(HashMap::new()));
    // 每连接的 `initialize` 状态:断连时随 scope 一起摘键,避免表只增不减。
    let client_initialized: ClientInitialized = Arc::new(Mutex::new(HashMap::new()));
    // 进程级设备表（与桌面 stdio / ws 同一份 `~/.yi-agent/devices.json`）。UDS 传输
    // 本身不配对,但主循环的 `pair/*`、`device/*` RPC 需要这张表。
    let pairing = Arc::new(PairingState::new(crate::device_store::DeviceStore::new(
        crate::device_store::default_path(),
    )));

    // 6. 主循环。`stdio_eof = None` 且 hub 里没有 `ClientId::local()`,故
    //    `local_required == false`:0 客户端时本循环、定时 tick 与在途 turn 全都
    //    继续运行（spec §3.1「无客户端存活」）。审批策略为 `PersistUntilResolved`:
    //    断连不中止审批、不自动拒绝,重连后经 `initialize` 重放（§4）。
    let serve_hub = Arc::clone(&hub);
    let serve_scopes = Arc::clone(&client_scopes);
    let serve_initialized = Arc::clone(&client_initialized);
    let mut serve_task = tokio::spawn(async move {
        serve(
            inbound_rx,
            serve_hub,
            cfg,
            PERMISSION_TIMEOUT,
            ApprovalDisconnectPolicy::PersistUntilResolved,
            workspaces,
            pairing,
            attachments,
            build_agent,
            serve_scopes,
            serve_initialized,
            // 无 stdio 读端,故无 EOF 观察者:客户端全走光也不退出。
            None,
            // UDS 传输不挂 ws 前端,故无局域网端口可通告。
            None,
        )
        .await
    });
    // tokio 的 `JoinHandle` 在 drop 时**不会**取消任务:外层任务被 abort 时不加守卫,
    // 这个共享主循环会在后台空转,继续持有实例锁。
    let _serve_abort = AbortOnDrop(serve_task.abort_handle());

    // 7. accept 循环。`inbound_tx` 由本任务长期持有:0 客户端时入站 channel 仍然是
    //    开的,主循环的 `recv()` 不会返回 `None`,常驻进程因此不会因「客户端全断开」
    //    而退出。
    let accept_hub = Arc::clone(&hub);
    let accept_scopes = Arc::clone(&client_scopes);
    let accept_initialized = Arc::clone(&client_initialized);
    let accept_task = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _addr)) => {
                    spawn_unix_connection(
                        stream,
                        Arc::clone(&accept_hub),
                        inbound_tx.clone(),
                        Arc::clone(&accept_scopes),
                        Arc::clone(&accept_initialized),
                    );
                }
                Err(e) => {
                    // accept 失败（EMFILE / ECONNABORTED 等）不得掀翻常驻进程:记一笔,
                    // 短暂退避后继续听,避免 fd 耗尽时空转。
                    tracing::warn!("app-server unix accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    });
    let _accept_abort = AbortOnDrop(accept_task.abort_handle());

    // 主任务在此等共享主循环结束:仅在收到 SIGTERM/SIGINT（`serve()` 内部处理）
    // 或主循环自身出错时返回,随后走守卫清理 socket / meta 并释放实例锁。
    let outcome = match (&mut serve_task).await {
        Ok(result) => result,
        Err(join_err) => Err(anyhow::anyhow!(
            "app-server serve loop task failed: {join_err}"
        )),
    };
    // 显式停 accept:否则它还会继续接新连接（并在主循环已消失后往旧 channel 灌帧）。
    accept_task.abort();
    outcome
}

/// 一条接入的 UDS 连接的生命周期:登记客户端与 scope → 出口泵转发帧 → 入站帧
/// 喂主循环 → 断连时**只**摘自己。
///
/// 与 ws 的 `handle_ws` 同构,少掉 HTTP/WS 升级与设备 token 认证两层（UDS 的准入
/// 凭据是 `0600` socket 文件权限本身）。
fn spawn_unix_connection(
    stream: tokio::net::UnixStream,
    hub: Arc<Broadcaster>,
    inbound_tx: mpsc::Sender<(ClientId, anyhow::Result<String>)>,
    client_scopes: ClientScopes,
    client_initialized: ClientInitialized,
) {
    let id = ClientId::unix(uuid::Uuid::new_v4());
    let (read_half, write_half) = stream.into_split();
    tokio::spawn(async move {
        // 注册顺序有讲究:先登记 hub,再写 scope,最后才起读循环——否则第一帧可能
        // 在 scope 落表之前抵达主循环,命中 fail-closed 的 `Observe`。
        let outbound = hub.register(id.clone());
        // UDS 授予 `Scope::Admin`:权限等价于桌面 `stdio`（spec §1.3）,不引入配对
        // token。
        client_scopes.lock().await.insert(id.clone(), Scope::Admin);

        // 出口泵:把该连接的出站帧按行写回 UDS;写失败(对端已消失)时它会自己
        // `hub.unregister`,读循环随之在下一轮看到 `!is_connected` 而收尾。
        let pump_hub = Arc::clone(&hub);
        let pump_id = id.clone();
        let pump = tokio::spawn(async move {
            pump_stdout(outbound, write_half, pump_hub, pump_id).await;
        });

        // 入站:复用 stdio 的按行读（`MessageReader` 自带 `MAX_FRAME_BYTES` 上限）。
        // `eof_tx = None`——本连接的 EOF 只摘自己,**绝不**通知主循环退出。
        read_lines(read_half, id.clone(), inbound_tx, None, Arc::clone(&hub)).await;

        // 收尾:把该 `ClientId` 从所有共享表里摘干净。共享入站 channel 与主循环
        // 一概不动（spec §3.1「绝不关闭共享 inbound channel,绝不退出主循环」）。
        hub.unregister(&id);
        client_scopes.lock().await.remove(&id);
        client_initialized.lock().await.remove(&id);
        pump.abort();
    });
}

/// socket 所在目录,即实例根（生产 = `<instance_home>`）。
fn instance_home_for_socket(socket_path: &Path) -> PathBuf {
    match socket_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// 确保实例目录存在且为 `0700`。
///
/// **调用顺序是契约的一部分**:必须在 `flock::try_lock` **之前**调用。`try_lock`
/// 内部的 `open_lock_file` 会替调用方 `create_dir_all(parent)`(按进程 umask,通常
/// `0755`),先拿锁就会让本函数的 `existed` 判断恒为真、`0700` 永不落地（spec §2.1）。
///
/// **只**在目录是本函数新建的时候收紧权限:已存在的目录（`/tmp` 这类共享目录,或
/// 用户已经建好的 `~/.yi-agent`）不归本进程管,去 chmod 它会把一个共享目录改成
/// `0700`——那是破坏而不是加固。
fn ensure_private_instance_dir(dir: &Path) -> anyhow::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let existed = dir.exists();
    std::fs::create_dir_all(dir)
        .map_err(|e| anyhow::anyhow!("failed to create {}: {e}", dir.display()))?;
    if !existed {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| anyhow::anyhow!("failed to chmod {}: {e}", dir.display()))?;
    }
    Ok(())
}

/// 原子落盘 [`RemoteServerMeta`]（临时文件 + `rename`）。
///
/// 直接 `write` 目标文件会让并发的 `attach` 读到半截 JSON;`rename` 是原子的,
/// 读者要么看到旧内容、要么看到新内容。
fn write_meta_atomic(meta_path: &Path, meta: &RemoteServerMeta) -> anyhow::Result<()> {
    let tmp = meta_path.with_extension(format!("tmp-{}", std::process::id()));
    let mut body = serde_json::to_string_pretty(meta)?;
    body.push('\n');
    std::fs::write(&tmp, body)
        .map_err(|e| anyhow::anyhow!("failed to write {}: {e}", tmp.display()))?;
    yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, meta_path)
        .map_err(|e| anyhow::anyhow!("failed to publish {}: {e}", meta_path.display()))?;
    Ok(())
}

/// 当前 Unix 纪元秒（`started_at`）。
fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `Drop` 即清理 socket 与 meta 文件。
///
/// 绑到本函数栈上,于是每一条离开路径（干净退出、`?` 早返、任务被 abort）都会
/// 清掉它们——悬空的 socket 会挡住下一次 `bind`,悬空的 meta 会让 `attach` 误判
/// 「常驻实例还活着」。
struct UnixArtifacts {
    socket_path: PathBuf,
    meta_path: PathBuf,
}

impl Drop for UnixArtifacts {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(&self.meta_path);
    }
}

/// `Drop` 即 [`tokio::task::AbortHandle::abort`]:把 spawn 出去的任务绑到持有者的
/// 生命周期上（同 [`crate::ws::AbortOnDrop`]）。
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::test_support::{EVENT_WAIT, test_config};
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    // `EVENT_WAIT` 是「必然到来的正面事件」的上限；负等待/轮询间隔用短窗口。
    const POLL_INTERVAL: Duration = Duration::from_millis(10);

    /// 轮询等待一个本地判据成立（不用固定 sleep）。
    async fn wait_until(mut cond: impl FnMut() -> bool, what: &str) {
        let deadline = Instant::now() + EVENT_WAIT;
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// 轮询等待 UDS 可连：accept 循环真正就绪的判据。
    async fn wait_until_connectable(socket_path: &Path) {
        let deadline = Instant::now() + EVENT_WAIT;
        loop {
            if tokio::net::UnixStream::connect(socket_path).await.is_ok() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "socket {socket_path:?} never became connectable"
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// 一条 UDS 客户端：按行收发 JSON-RPC 帧。
    struct UnixClient {
        reader: BufReader<tokio::net::unix::OwnedReadHalf>,
        writer: tokio::net::unix::OwnedWriteHalf,
    }

    impl UnixClient {
        async fn connect(socket_path: &Path) -> Self {
            let stream =
                tokio::time::timeout(EVENT_WAIT, tokio::net::UnixStream::connect(socket_path))
                    .await
                    .expect("UDS connect timed out")
                    .expect("UDS connect failed");
            let (read_half, write_half) = stream.into_split();
            Self {
                reader: BufReader::new(read_half),
                writer: write_half,
            }
        }

        async fn send(&mut self, value: Value) {
            let mut line = value.to_string();
            line.push('\n');
            self.writer
                .write_all(line.as_bytes())
                .await
                .expect("write frame");
            self.writer.flush().await.expect("flush frame");
        }

        async fn recv(&mut self) -> Value {
            let mut line = String::new();
            let n = tokio::time::timeout(EVENT_WAIT, self.reader.read_line(&mut line))
                .await
                .expect("timed out waiting for a server frame")
                .expect("read error");
            assert!(
                n > 0,
                "the server closed the connection before the expected frame"
            );
            serde_json::from_str(&line).expect("the server sent invalid JSON")
        }

        /// 读到**指定请求 id** 的响应为止，途中的通知帧一律跳过。
        async fn recv_response(&mut self, id: u64) -> Value {
            loop {
                let v = self.recv().await;
                if v.get("id") == Some(&json!(id)) {
                    return v;
                }
            }
        }

        /// 读到指定 method 的通知帧。
        async fn recv_until_method(&mut self, method: &str) -> Value {
            loop {
                let v = self.recv().await;
                if v.get("method").and_then(Value::as_str) == Some(method) {
                    return v;
                }
            }
        }

        async fn initialize(&mut self) {
            self.send(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {},
            }))
            .await;
            let response = self.recv_response(1).await;
            assert!(
                response.get("error").is_none(),
                "initialize must succeed over a UDS connection: {response}"
            );
        }

        /// 断言这条 UDS 连接拿到的是 `Scope::Admin`。
        ///
        /// 用 `process/kill`（`ADMIN_METHODS` 之一）而不带参数：Admin 门禁放行后
        /// 落到 handler 的 `invalid_params`（`-32602`），未放行则是
        /// `insufficient_scope`（`-32014`）。这条判据零磁盘副作用——不像
        /// `pair/create` / `device/revoke` 会写设备表。
        async fn assert_admin_scope(&mut self) {
            self.send(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "process/kill",
                "params": {},
            }))
            .await;
            let response = self.recv_response(2).await;
            assert_eq!(
                response["error"]["code"],
                json!(-32602),
                "an Admin-gated RPC must reach its handler (not be refused by the scope gate): {response}"
            );
        }
    }

    /// 起一个 UDS 常驻 server（走生产装配的测试接缝 `serve_unix_body`，只在隔离
    /// tempdir 里落 socket / lock / meta，绝不碰用户真实的 `~/.yi-agent`）。
    fn spawn_unix_body(
        instance_home: &Path,
    ) -> (PathBuf, tokio::task::JoinHandle<anyhow::Result<()>>) {
        let socket_path = default_remote_socket_path(instance_home);
        let mut cfg = test_config();
        cfg.workdir = instance_home.to_path_buf();
        let workspaces = Arc::new(WorkspaceIndex::new(instance_home.join("workspaces.json")));
        let handle = tokio::spawn(serve_unix_body(
            socket_path.clone(),
            cfg,
            workspaces,
            UnixServerConfig::default(),
        ));
        (socket_path, handle)
    }

    /// socket 权限必须是 `0600`、meta 含当前 pid 与版本、lock 被独占持有
    /// （同实例根二次启动必须直接失败且不得破坏活着的 socket）。
    #[tokio::test(flavor = "multi_thread")]
    async fn unix_socket_has_0600_permissions_and_writes_meta_and_lock() {
        let dir = tempfile::TempDir::new().unwrap();
        // 用**尚不存在**的子目录当实例根:目录得由 `ensure_private_instance_dir`
        // 自己建出来,`0700` 才会落地（若拿锁在前,`flock` 会先按 umask 建出 0755 的
        // 目录,这里的断言就会失败——见该函数的调用顺序契约）。
        let home = dir.path().join("instance");
        assert!(!home.exists(), "the instance home must start out absent");
        let (socket_path, handle) = spawn_unix_body(&home);

        let meta_path = remote_server_meta_path(&home);
        wait_until(
            || socket_path.exists() && meta_path.exists(),
            "the socket and meta file to appear",
        )
        .await;

        let home_mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            home_mode, 0o700,
            "a freshly created instance home must be owner-only (0700), got {home_mode:o}"
        );

        let mode = std::fs::metadata(&socket_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "the UDS socket must be owner-only (0600), got {mode:o}"
        );

        let meta: RemoteServerMeta =
            serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
        assert_eq!(meta.pid, std::process::id(), "meta must carry our pid");
        assert_eq!(
            meta.version,
            env!("CARGO_PKG_VERSION"),
            "meta must carry the running version"
        );
        assert_eq!(meta.socket_path, socket_path.display().to_string());
        assert!(meta.started_at > 0, "started_at must be a real epoch stamp");

        // 独占锁:同一实例根的第二个常驻实例必须立刻失败。
        let lock_path = remote_server_lock_path(&home);
        assert!(
            yi_agent_paths::flock::is_exclusive_held(&lock_path).unwrap(),
            "the remote app-server lock must be exclusively held"
        );
        let mut cfg = test_config();
        cfg.workdir = home.to_path_buf();
        let second = serve_unix_body(
            socket_path.clone(),
            cfg,
            Arc::new(WorkspaceIndex::new(home.join("workspaces.json"))),
            UnixServerConfig::default(),
        )
        .await;
        let err = second.expect_err("a second instance must not start while the lock is held");
        assert!(
            err.to_string().contains("already running"),
            "unexpected error for a contended instance root: {err}"
        );
        assert!(
            socket_path.exists(),
            "a refused second start must not remove the live socket"
        );

        handle.abort();
        let _ = handle.await;
        drop(dir);
    }

    /// 客户端全断开后主循环必须继续活着,新客户端能重新握手；关停信号后优雅退出
    /// 并清掉 socket 与 meta 文件。
    #[tokio::test(flavor = "multi_thread")]
    async fn unix_server_survives_all_clients_disconnecting_and_reattaches() {
        // 先把本进程自己的 SIGTERM 监听登记上:下面要给自己发 `SIGTERM`,若没有
        // 任何 tokio 信号监听在册,默认处置会直接带走整个测试进程。
        let _term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();

        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let (socket_path, handle) = spawn_unix_body(home);
        wait_until_connectable(&socket_path).await;

        // 客户端 1:握手并证明拿到 Admin 权限（UDS 无配对 token 即 Admin）。
        let mut first = UnixClient::connect(&socket_path).await;
        first.initialize().await;
        first.assert_admin_scope().await;

        // 断开客户端 1:此刻 hub 里一个客户端都没有。
        drop(first);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !handle.is_finished(),
            "the shared main loop must survive with zero clients"
        );

        // 客户端 2:连同一个 UDS 并重新握手成功。
        let mut second = UnixClient::connect(&socket_path).await;
        second.initialize().await;

        // 关停信号（SIGTERM）→ 常驻进程优雅退出。
        //
        // 重复发送是为了消除时序依赖:tokio 的信号监听在 `serve()` 主循环首轮
        // `select!` 才注册,早发的信号不会被它看见(本进程自己的监听已在上方登记,
        // 故不会杀进程)。一旦注册完成,下一次 SIGTERM 必然被送达。
        let pid = std::process::id() as i32;
        let deadline = Instant::now() + EVENT_WAIT;
        while !handle.is_finished() {
            assert!(
                Instant::now() < deadline,
                "the server must exit after SIGTERM"
            );
            unsafe { libc::kill(pid, libc::SIGTERM) };
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        handle
            .await
            .expect("the server task must not panic")
            .expect("a SIGTERM shutdown must be a clean exit");

        assert!(
            !socket_path.exists(),
            "a graceful exit must remove the socket file"
        );
        assert!(
            !remote_server_meta_path(home).exists(),
            "a graceful exit must remove the meta file"
        );
        assert!(
            !yi_agent_paths::flock::is_exclusive_held(&remote_server_lock_path(home)).unwrap(),
            "a graceful exit must release the instance lock"
        );
        drop(dir);
    }

    /// 0 客户端期间的挂起审批:客户端 1 断开后 turn 不中断,客户端 2 重连握手即收到
    /// 重放的 `item/toolCall/requestApproval`,回复 `Allow` 后 turn 正常完成。
    #[tokio::test(flavor = "multi_thread")]
    async fn unix_server_keeps_in_flight_approval_across_client_reconnect() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let socket_path = default_remote_socket_path(home);
        let mut cfg = test_config();
        cfg.workdir = home.to_path_buf();
        let workspaces = Arc::new(WorkspaceIndex::new(home.join("workspaces.json")));
        let handle = tokio::spawn(crate::server::tests::serve_unix_with_permission_agent(
            socket_path.clone(),
            cfg,
            workspaces,
        ));
        wait_until_connectable(&socket_path).await;

        // 客户端 1:起一个会触发 bash 审批的 turn，随即断开（不等弹窗）。
        let mut first = UnixClient::connect(&socket_path).await;
        first.initialize().await;
        first
            .send(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "thread/start",
                "params": {},
            }))
            .await;
        let thread_id = first.recv_response(2).await["result"]["thread_id"]
            .as_str()
            .expect("thread/start must report a thread id")
            .to_string();
        first
            .send(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "turn/start",
                "params": {
                    "threadId": thread_id,
                    "input": [{ "type": "text", "text": "hi" }],
                },
            }))
            .await;
        // 等审批真的发出来再断开:此刻回合已经停在 `AwaitingApproval`。不等就走人
        // 会踩到主循环的早退守卫（已注销客户端的排队帧一律丢弃）,那测的是守卫而不是
        // 「挂起审批跨重连存活」。
        let pending_approval = first
            .recv_until_method("item/toolCall/requestApproval")
            .await;
        // 客户端 1 断开：**不**作答（这正是"0 客户端挂起审批"）。
        drop(first);

        // 客户端 2:重连并握手 → 收到重放的未决审批请求。
        let mut second = UnixClient::connect(&socket_path).await;
        second.initialize().await;
        let approval = second
            .recv_until_method("item/toolCall/requestApproval")
            .await;
        let perm_id = approval["id"]
            .as_str()
            .expect("the approval request id must be a string")
            .to_string();
        assert_eq!(
            approval, pending_approval,
            "the replayed approval frame must be the same request the first client saw"
        );

        // 回复 Allow → 广播 approvalResolved 且 turn 正常完成。
        second
            .send(json!({
                "jsonrpc": "2.0",
                "id": perm_id,
                "result": { "decision": "allow_once" },
            }))
            .await;
        let resolved = second
            .recv_until_method("item/toolCall/approvalResolved")
            .await;
        assert_eq!(resolved["params"]["perm_id"], perm_id.as_str());
        let completed = second.recv_until_method("turn/completed").await;
        assert_eq!(
            completed["params"]["thread_id"],
            thread_id.as_str(),
            "the turn must complete after the replayed approval: {completed}"
        );

        handle.abort();
        let _ = handle.await;
        drop(dir);
    }
}
