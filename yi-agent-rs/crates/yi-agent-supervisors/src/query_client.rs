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
//! **为什么放在本 crate**：socket 路径的解析（`query_socket_path` /
//! `resolve_plugin_socket`）已经在这里，客户端与它同处才能保证「算出的路径」
//! 与「连过去的路径」是同一套规则。本模块不出现任何插件名，因此不违反
//! `supervisor` 里那条「生产代码不含插件名」的守门测试。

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
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// 查询失败的原因。刻意分成几类：调用方要能把"连不上"与"连上了但拒绝"
/// 写进不同的日志——把它们压成一句话会让排障时看不出断在哪一环。
#[derive(Debug)]
pub enum QueryError {
    /// 连不上 socket（进程没起、socket 没 bind、权限）。带路径便于排障。
    Connect { path: String, error: String },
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
            QueryError::Connect { path, error } => {
                write!(f, "cannot connect to the query socket at {path}: {error}")
            }
            QueryError::Io(message) => write!(f, "query I/O failed: {message}"),
            QueryError::Protocol(message) => write!(f, "query reply is not usable: {message}"),
            QueryError::Refused(message) => write!(f, "the peer refused the query: {message}"),
        }
    }
}

impl std::error::Error for QueryError {}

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
        QueryError::Connect {
            path: socket.display().to_string(),
            error: error.to_string(),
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

    let request = serde_json::json!({
        "type": "plugin.query",
        "method": method,
        "params": params,
    });
    let mut bytes = serde_json::to_vec(&request)
        .map_err(|error| QueryError::Protocol(format!("cannot encode the request: {error}")))?;
    bytes.push(b'\n');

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

    let body = line.strip_suffix(b"\n").unwrap_or(&line);
    let reply: Value = serde_json::from_slice(body)
        .map_err(|error| QueryError::Protocol(format!("reply is not JSON: {error}")))?;

    match reply.get("type").and_then(Value::as_str) {
        Some("plugin.result") => Ok(reply.get("value").cloned().unwrap_or(Value::Null)),
        Some("plugin.error") => Err(QueryError::Refused(
            reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("<no reason given>")
                .to_string(),
        )),
        Some(other) => Err(QueryError::Protocol(format!(
            "expected `plugin.result` or `plugin.error`, got `{other}`"
        ))),
        None => Err(QueryError::Protocol(
            "reply has no `type` field".to_string(),
        )),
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
}
