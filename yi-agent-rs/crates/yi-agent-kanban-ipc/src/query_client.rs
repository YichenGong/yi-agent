//! 向受管子进程的**查询 socket** 发一行 JSON、读一行应答。
//!
//! 这是通用能力，不含任何具体插件名：调用方给出 socket 路径与请求体，本模块
//! 负责连接、发帧、带超时读回、解析成一个 [`Value`]。
//!
//! 协议形状（与 `contracts/fixtures/driver-protocol.json` 及插件侧
//! `respond_line` 逐字对应）：
//!
//! ```text
//! 请求 {"type":"plugin.query","method":"<method>","params":<any>}\n
//! 成功 {"type":"plugin.result","value":<any>}\n
//! 失败 {"type":"plugin.error","error":"<reason>"}\n
//! ```
//!
//! **为什么放在本 crate**：插件通道的 socket 规则（[`crate::socket::plugin_socket_for`]）
//! 已经在这里，客户端与它同处才能保证「算出的路径」与「连过去的路径」是同一套
//! 规则。`yi-agent-supervisors` 只做重导出（`yi_agent_supervisors::query_client`），
//! 既有的宿主/TUI 调用方无需改动。本模块不出现任何插件名，保持通用。

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use yi_agent_store::deadline::Deadline;
use yi_agent_store::ipc::transport::LocalStream;

/// 单次查询的超时。
///
/// **刻意比插件侧的服务端读超时（4s）短，且短于一次 tick 的间隔预算。**
/// 这个客户端是同步的，而它被调用的位置在宿主主循环的 `tokio::select!` 里
/// （`driver_tick` 内联跑，不与 RPC 分支并发）。同步阻塞会把整个循环连同
/// RPC 一起卡住，所以这里必须短：一次卡顿 3 秒已经能被用户感知，再长就是
/// 「桌面端假死」。
///
/// 超时**是安全**的：调用方（`driver_step`）把查询失败当作「本拍不推进」，
/// 待回报的 `results` 原样保留到下一拍重发，不会丢动作、也不会误判成
/// 「插件说没事可做」。宁可下一拍重试，也不要为了一次快一点的应答而冻住界面。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);

/// 一帧的上限。与插件侧 `MAX_FRAME_BYTES`（1 MiB）同值：
/// 超过它说明对面不是这套协议（或已损坏），不能无限读。
pub const MAX_FRAME_BYTES: usize = yi_agent_plugin_wire::MAX_FRAME_BYTES;

/// 查询失败的原因。刻意分成几类：调用方要能把"连不上"与"连上了但拒绝"
/// 写进不同的日志——把它们压成一句话会让排障时看不出断在哪一环。
#[derive(Debug)]
pub enum QueryError {
    /// 连不上 socket（进程没起、socket 没 bind、权限）。带路径便于排障。
    ///
    /// `kind` 保留连接失败的 [`std::io::ErrorKind`]（非 `IpcError::Io` 时归为
    /// [`std::io::ErrorKind::Other`]），供 [`QueryError::is_not_listening`] 判定
    /// 「确定没有 daemon 在听」。
    Connect {
        path: String,
        error: String,
        kind: std::io::ErrorKind,
    },
    /// 连上了但写请求或读应答失败（对端提前关闭、超时）。
    Io(String),
    /// 应答不是一行合法 JSON，或不是约定的信封形状。
    Protocol(String),
    /// 对端明确回了 `plugin.error`。
    Refused(String),
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueryError::Connect { path, error, .. } => {
                write!(f, "cannot connect to the query socket at {path}: {error}")
            }
            QueryError::Io(message) => write!(f, "query I/O failed: {message}"),
            QueryError::Protocol(message) => write!(f, "query reply is not usable: {message}"),
            QueryError::Refused(message) => write!(f, "the peer refused the query: {message}"),
        }
    }
}

impl std::error::Error for QueryError {}

impl QueryError {
    /// 这次失败是否**确定**没有 daemon 在听（socket 不存在或被拒绝连接）。
    ///
    /// 只认 [`std::io::ErrorKind::NotFound`] 与
    /// [`std::io::ErrorKind::ConnectionRefused`] 两种连接错误：它们是「拿不到
    /// 连接」的唯一证据。`Io`（连上了却没说清）、`Protocol`（回帧坏了）与
    /// `Refused`（对端明确拒绝）都**不**算——那时「有没有执行」不可知，调用方
    /// 不能静默改走离线路径。
    pub fn is_not_listening(&self) -> bool {
        matches!(
            self,
            QueryError::Connect { kind, .. }
                if matches!(
                    kind,
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                )
        )
    }
}

/// 向 `socket` 发一条查询并读回应答的 `value`。
///
/// `timeout` 同时作用于连接、写与读——读超时是最要紧的那个：一个 bind 了但
/// 不处理的进程会让调用方永远挂在这里，而调用方是宿主主循环的 tick。
pub fn query(
    socket: &Path,
    method: &str,
    params: &Value,
    timeout: Duration,
) -> Result<Value, QueryError> {
    let deadline = Deadline::after(timeout);
    let mut stream = LocalStream::connect_with_deadline(socket, &deadline).map_err(|error| {
        let kind = match &error {
            yi_agent_store::ipc::IpcError::Io(io_error) => io_error.kind(),
            _ => std::io::ErrorKind::Other,
        };
        QueryError::Connect {
            path: socket.display().to_string(),
            error: error.to_string(),
            kind,
        }
    })?;
    // `connect_with_deadline` leaves the stream non-blocking (it polls for
    // readiness itself); the query path relies on blocking reads + a timeout.
    stream
        .set_nonblocking(false)
        .map_err(|error| QueryError::Io(format!("cannot switch to blocking I/O: {error}")))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| QueryError::Io(format!("cannot set read timeout: {error}")))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| QueryError::Io(format!("cannot set write timeout: {error}")))?;

    let bytes = yi_agent_plugin_wire::encode_request(method, params.clone())
        .map_err(|error| QueryError::Protocol(format!("cannot encode the request: {error}")))?;

    stream
        .write_all(&bytes)
        .map_err(|error| QueryError::Io(format!("cannot write the request: {error}")))?;

    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    // `read_until` 会把超时报成 io error，正是我们要的那条路径。
    let read = reader
        .read_until(b'\n', &mut line)
        .map_err(|error| QueryError::Io(format!("cannot read the reply: {error}")))?;
    if read == 0 {
        // 对端接受了连接却什么都没回就关了：与"连不上"要分开报。
        return Err(QueryError::Io(
            "the peer closed the connection without replying".to_string(),
        ));
    }
    if line.len() > MAX_FRAME_BYTES {
        return Err(QueryError::Protocol(format!(
            "reply frame is {} bytes, over the {MAX_FRAME_BYTES}-byte limit",
            line.len()
        )));
    }

    // 长度与信封形状的判断都交给 `yi_agent_plugin_wire`（与插件侧同一份实现）。
    match yi_agent_plugin_wire::decode_reply(&line) {
        Ok(yi_agent_plugin_wire::PluginQueryReply::Result { value }) => Ok(value),
        Ok(yi_agent_plugin_wire::PluginQueryReply::Error { error }) => {
            Err(QueryError::Refused(error))
        }
        Err(error) => Err(QueryError::Protocol(format!(
            "reply is not usable: {error}"
        ))),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::os::unix::net::UnixListener;

    /// 起一个只处理一条连接的假对端，返回 socket 路径。
    fn serve_once(dir: &Path, reply: Option<Value>) -> std::path::PathBuf {
        let socket = dir.join("q.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let reply = reply.map(|value| {
            let mut bytes = serde_json::to_vec(&value).unwrap();
            bytes.push(b'\n');
            bytes
        });
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                if let Some(bytes) = reply {
                    let mut stream = stream;
                    let _ = stream.write_all(&bytes);
                }
            }
        });
        socket
    }

    #[test]
    fn a_result_reply_yields_its_value() {
        let dir = tempfile::tempdir().unwrap();
        let socket = serve_once(
            dir.path(),
            Some(serde_json::json!({"type": "plugin.result", "value": {"action": null}})),
        );
        let value = query(
            &socket,
            "driver/next",
            &serde_json::json!({}),
            DEFAULT_TIMEOUT,
        )
        .unwrap();
        assert_eq!(value, serde_json::json!({"action": null}));
    }

    #[test]
    fn an_error_reply_is_a_refusal_not_an_empty_answer() {
        // 这条是本次接线的核心安全属性：对端说"我拒绝/我失败"不能被压成
        // 「无事可做」，否则调用方会安静地停摆。
        let dir = tempfile::tempdir().unwrap();
        let socket = serve_once(
            dir.path(),
            Some(serde_json::json!({"type": "plugin.error", "error": "no such method"})),
        );
        let error = query(
            &socket,
            "driver/next",
            &serde_json::json!({}),
            DEFAULT_TIMEOUT,
        )
        .unwrap_err();
        assert!(
            matches!(error, QueryError::Refused(ref message) if message.contains("no such method"))
        );
    }

    #[test]
    fn a_missing_socket_reports_the_path_it_tried() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("absent.sock");
        let error = query(
            &socket,
            "driver/next",
            &serde_json::json!({}),
            DEFAULT_TIMEOUT,
        )
        .unwrap_err();
        match error {
            QueryError::Connect { path, .. } => assert!(path.contains("absent.sock")),
            other => panic!("expected Connect, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_reply_is_distinguished_from_a_connection_failure() {
        // 连上了却什么都不回：既不是"拒绝"也不是"无事可做"，必须单独报。
        let dir = tempfile::tempdir().unwrap();
        let socket = serve_once(dir.path(), None);
        let error = query(
            &socket,
            "driver/next",
            &serde_json::json!({}),
            DEFAULT_TIMEOUT,
        )
        .unwrap_err();
        assert!(
            matches!(error, QueryError::Io(ref message) if message.contains("without replying"))
        );
    }

    #[test]
    fn a_wrong_envelope_is_a_protocol_error() {
        let dir = tempfile::tempdir().unwrap();
        let socket = serve_once(dir.path(), Some(serde_json::json!({"hello": "world"})));
        let error = query(
            &socket,
            "driver/next",
            &serde_json::json!({}),
            DEFAULT_TIMEOUT,
        )
        .unwrap_err();
        assert!(matches!(error, QueryError::Protocol(_)));
    }

    #[test]
    fn a_missing_socket_is_not_listening_but_other_failures_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("absent.sock");
        let missing = query(
            &socket,
            "driver/next",
            &serde_json::json!({}),
            DEFAULT_TIMEOUT,
        )
        .unwrap_err();
        assert!(
            missing.is_not_listening(),
            "a missing socket is the one proof nobody is listening: {missing:?}"
        );

        for error in [
            QueryError::Io("peer closed".to_string()),
            QueryError::Protocol("bad frame".to_string()),
            QueryError::Refused("no such method".to_string()),
            QueryError::Connect {
                path: "/tmp/x.sock".to_string(),
                error: "permission denied".to_string(),
                kind: std::io::ErrorKind::PermissionDenied,
            },
        ] {
            assert!(
                !error.is_not_listening(),
                "only NotFound/ConnectionRefused mean nobody is listening: {error:?}"
            );
        }

        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::ConnectionRefused,
        ] {
            let error = QueryError::Connect {
                path: "/tmp/x.sock".to_string(),
                error: "connect failed".to_string(),
                kind,
            };
            assert!(
                error.is_not_listening(),
                "{kind:?} must count as not listening"
            );
        }
    }
}
