use std::path::{Path, PathBuf};
use std::time::Duration;

use yi_agent_store::deadline::Deadline;
use yi_agent_store::ipc::{self, IpcError};

/// 探活的生产预算：连接、写、读共享这一个截止时间（spec §7 A11）。
///
/// 这个值就是生产缺省，**不要**为了测试把它调小——进程测试要更短的窗口时用
/// [`BoardDaemon::with_probe_timeout`] 显式传毫秒预算（CLI 的 `--probe-timeout-ms`
/// 隐藏开关）。
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct BoardDaemon {
    socket: PathBuf,
    probe_timeout: Duration,
}

impl BoardDaemon {
    pub fn new(socket: PathBuf) -> Self {
        Self::with_probe_timeout(socket, DEFAULT_PROBE_TIMEOUT)
    }

    /// 显式指定探活预算的构造入口。
    ///
    /// 只该被测试路径使用（隐藏的 `--probe-timeout-ms`），生产一律走
    /// [`BoardDaemon::new`] 的 [`DEFAULT_PROBE_TIMEOUT`]。
    pub fn with_probe_timeout(socket: PathBuf, probe_timeout: Duration) -> Self {
        Self {
            socket,
            probe_timeout,
        }
    }

    /// 探测 daemon 是否还在应答，保留**失败的具体原因**。
    ///
    /// 返回值只表达「存活 / 失败」，但失败时调用方必须能打印 errno 级原因：
    /// 之前的 `bool` 把不可达、协议不符、超时压成同一句「daemon is gone」，
    /// 现场无法区分是 daemon 真没了还是插件探错了地址。
    ///
    /// 走宿主业务协议的唯一探活入口 [`yi_agent_store::ipc::send_status_until`]：
    /// 它返回原始 `IpcResponse`，业务 `IpcResponse::Error` 也仍是 `Ok(..)`——
    /// daemon 答了话就说明它还活着；只有传输错误、超时、坏帧或信封身份不匹配
    /// 才返回 `Err`。
    ///
    /// 预算缺省 [`DEFAULT_PROBE_TIMEOUT`]（2 秒）：连接、写、读共享这一个
    /// 截止时间（spec §7 A11）。
    pub fn probe(&self) -> Result<(), IpcError> {
        ipc::send_status_until(&self.socket, &Deadline::after(self.probe_timeout))
            .map(|_response| ())
    }

    /// 探测用的实际地址，供诊断行原样打印。
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

/// 生产缺省的钉住测试：平台无关（不依赖 unix socket），所以在 `tests` 模块之外。
#[cfg(test)]
mod default_timeout_tests {
    use super::*;

    /// 生产缺省必须是 2 秒。测试提速只允许走隐藏开关，谁也不能把它调小。
    #[test]
    fn default_probe_timeout_is_two_seconds() {
        assert_eq!(DEFAULT_PROBE_TIMEOUT, Duration::from_secs(2));
    }

    /// `new` 用生产缺省，只有 `with_probe_timeout` 才带自定义预算。
    #[test]
    fn new_uses_the_default_and_with_probe_timeout_overrides_it() {
        let default = BoardDaemon::new(PathBuf::from("/tmp/x.sock"));
        assert_eq!(default.probe_timeout, DEFAULT_PROBE_TIMEOUT);
        let tuned = BoardDaemon::with_probe_timeout(
            PathBuf::from("/tmp/x.sock"),
            Duration::from_millis(250),
        );
        assert_eq!(tuned.probe_timeout, Duration::from_millis(250));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};
    use yi_agent_store::ipc::{
        IpcErrorCode, IpcRequest, IpcResponse, PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope,
    };

    fn short_root(prefix: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .expect("short temp root")
    }

    /// 业务错误也是合法应答：daemon 答了话就说明它还活着。
    #[test]
    fn probe_preserves_error_and_accepts_business_error() {
        let root = short_root("kr-probe");
        let socket = root.path().join("s.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();

        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        let mut line = String::new();
                        BufReader::new(stream.try_clone().unwrap())
                            .read_line(&mut line)
                            .unwrap();
                        let request: RequestEnvelope =
                            serde_json::from_str(line.trim()).expect("request is JSON");
                        assert!(
                            matches!(request.command, IpcRequest::Status),
                            "the probe must send Status"
                        );
                        let reply = ResponseEnvelope {
                            protocol_version: PROTOCOL_VERSION,
                            request_id: request.request_id,
                            event_id: None,
                            event: None,
                            result: IpcResponse::Error {
                                code: IpcErrorCode::Internal,
                                message: None,
                            },
                        };
                        let mut bytes = serde_json::to_vec(&reply).unwrap();
                        bytes.push(b'\n');
                        stream.write_all(&bytes).unwrap();
                        stream.flush().unwrap();
                        return;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept failed: {error}"),
                }
            }
        });

        let daemon = BoardDaemon::new(socket.clone());
        assert_eq!(
            daemon.socket(),
            socket.as_path(),
            "socket() is the probed address"
        );
        daemon
            .probe()
            .expect("a business error still proves the daemon is alive");
        server.join().expect("bounded accept thread");
    }

    #[test]
    fn probe_reports_the_underlying_connection_error() {
        let root = short_root("kr-missing");
        let daemon = BoardDaemon::new(root.path().join("absent.sock"));
        let error = daemon.probe().expect_err("no listener must fail");
        match error {
            IpcError::Io(error) => assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::TimedOut
                ),
                "unexpected errno: {error:?}"
            ),
            other => panic!("expected the concrete io error, got {other:?}"),
        }
    }
}
