//! `GET /auth/callback` 的本地一次性监听（spec §4.2.2）。
//!
//! 只在登录期间存在：收到匹配 `state` 的回调、超时（180s）或被取消后立刻退出，
//! 端口随之还给系统。监听失败（例如端口被 Codex CLI 占用）由调用方降级为
//! 「手动粘贴回调链接」，本模块只负责报告绑定结果。

use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

/// 产品默认的回调端口（redirect URI 里写死的那个）。
pub const DEFAULT_CALLBACK_PORT: u16 = 1455;

/// 回调路径。
pub const CALLBACK_PATH: &str = "/auth/callback";

/// 等待回调的总时长：超过就放弃并释放端口。
pub const CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);

/// 读一条连接请求头的上限与超时：别让一个开着连接不发数据的客户端拖住监听。
const MAX_REQUEST_HEAD_BYTES: usize = 16 * 1024;
const REQUEST_HEAD_TIMEOUT: Duration = Duration::from_secs(5);

/// 绑定成功、尚未开始接客的回调监听。
///
/// 端口是本结构体的真实端口：传 `0` 时由内核分配，测试因此永远不会抢 1455。
pub struct BoundCallbackListener {
    listener: TcpListener,
    port: u16,
}

/// 一次等待的结局。
pub enum CallbackOutcome {
    /// 收到 `state` 匹配的 `GET /auth/callback?code=...&state=...`。
    Code { code: String },
    /// 等待超时。
    TimedOut,
    /// 取消通道触发（或被丢弃）。
    Cancelled,
    /// 监听本身出错（例如 accept 失败）。
    Failed(String),
}

impl std::fmt::Debug for CallbackOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code { .. } => f.write_str("Code { code: \"<redacted>\" }"),
            Self::TimedOut => f.write_str("TimedOut"),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Failed(message) => write!(f, "Failed({message})"),
        }
    }
}

/// 绑定 `127.0.0.1:<port>`；`port == 0` 表示让内核分配临时端口。
pub async fn bind_callback_listener(port: u16) -> std::io::Result<BoundCallbackListener> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let assigned = listener.local_addr()?.port();
    Ok(BoundCallbackListener {
        listener,
        port: assigned,
    })
}

impl BoundCallbackListener {
    /// 实际监听的端口。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 这个监听应当被写进 `redirect_uri` 的地址。
    pub fn redirect_uri(&self) -> String {
        format!("http://localhost:{}{CALLBACK_PATH}", self.port)
    }

    /// 等一个回调，然后释放端口返回。
    ///
    /// - `state` 与 `expected_state` 不一致、缺 `code`、路径不是回调路径的请求都会
    ///   被回一个小 HTML 拒绝页，然后**继续等**（用户可能先点了旧链接）；
    /// - 取消通道触发（发送端 `send` 或被 drop）与超时都会立刻退出。
    pub async fn serve_one(
        self,
        expected_state: &str,
        mut cancel: oneshot::Receiver<()>,
        timeout: Duration,
    ) -> CallbackOutcome {
        let deadline = tokio::time::Instant::now() + timeout;

        loop {
            tokio::select! {
                _ = &mut cancel => return CallbackOutcome::Cancelled,
                _ = tokio::time::sleep_until(deadline) => return CallbackOutcome::TimedOut,
                accepted = self.listener.accept() => {
                    let stream = match accepted {
                        Ok((stream, _)) => stream,
                        Err(error) => return CallbackOutcome::Failed(error.to_string()),
                    };
                    // 处理连接期间同样受总超时与取消约束：慢客户端不能拖住监听。
                    let mut handle = Box::pin(handle_connection(stream, expected_state));
                    tokio::select! {
                        _ = &mut cancel => return CallbackOutcome::Cancelled,
                        _ = tokio::time::sleep_until(deadline) => return CallbackOutcome::TimedOut,
                        outcome = &mut handle => {
                            if let ConnectionOutcome::Code(code) = outcome {
                                return CallbackOutcome::Code { code };
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 一条连接的处置结果。
enum ConnectionOutcome {
    /// 回调合法，已回 200。
    Code(String),
    /// 已回 404/400/405，继续等下一个请求。
    Rejected,
}

/// 处理一条连接：读请求头 → 校验路径与参数 → 回 HTML。
async fn handle_connection(mut stream: TcpStream, expected_state: &str) -> ConnectionOutcome {
    let head = match read_request_head(&mut stream).await {
        Some(head) => head,
        None => {
            let _ = write_response(&mut stream, "400 Bad Request", ERROR_HTML).await;
            return ConnectionOutcome::Rejected;
        }
    };

    let request_line = head.lines().next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();

    if !method.eq_ignore_ascii_case("GET") {
        let _ = write_response(&mut stream, "405 Method Not Allowed", ERROR_HTML).await;
        return ConnectionOutcome::Rejected;
    }

    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };
    if path != CALLBACK_PATH {
        let _ = write_response(&mut stream, "404 Not Found", ERROR_HTML).await;
        return ConnectionOutcome::Rejected;
    }

    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "code" if code.is_none() => code = non_empty(&value),
            "state" if state.is_none() => state = non_empty(&value),
            _ => {}
        }
    }

    let state_matches = state.as_deref() == Some(expected_state);
    match code {
        Some(code) if state_matches => {
            let _ = write_response(&mut stream, "200 OK", SUCCESS_HTML).await;
            let _ = stream.shutdown().await;
            ConnectionOutcome::Code(code)
        }
        _ => {
            // 不回显任何参数：URL 里带着授权码。
            let _ = write_response(&mut stream, "400 Bad Request", ERROR_HTML).await;
            ConnectionOutcome::Rejected
        }
    }
}

/// 读一条连接上直到空行为止的请求头。
async fn read_request_head(stream: &mut TcpStream) -> Option<String> {
    let read = async {
        let mut buffer = Vec::with_capacity(1024);
        loop {
            if buffer.len() >= MAX_REQUEST_HEAD_BYTES {
                break;
            }
            let mut chunk = [0u8; 1024];
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    buffer.extend_from_slice(&chunk[..n]);
                    if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => return None,
            }
        }
        Some(String::from_utf8_lossy(&buffer).into_owned())
    };

    tokio::time::timeout(REQUEST_HEAD_TIMEOUT, read)
        .await
        .ok()?
}

/// 写一个自包含的 HTML 响应（无外部资源）。
async fn write_response(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 成功页：用户看到的是「可以关掉这个标签页了」。
const SUCCESS_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>yi-agent 登录成功</title>
<style>
body{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;background:#0b0d12;color:#e7e9ee}
main{max-width:440px;padding:32px;text-align:center}
h1{font-size:18px;margin:0 0 12px;font-weight:600}
p{font-size:14px;line-height:1.7;color:#a9b1c2;margin:0}
</style>
</head>
<body>
<main>
<h1>登录成功，请关闭此页面</h1>
<p>ChatGPT 账号已连接到 yi-agent。你现在可以关闭这个标签页，回到设置页面继续。</p>
</main>
</body>
</html>
"#;

/// 失败页：只说明「这个链接不能用」，绝不展示回调参数。
const ERROR_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>yi-agent 登录链接无效</title>
<style>
body{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;background:#0b0d12;color:#e7e9ee}
main{max-width:440px;padding:32px;text-align:center}
h1{font-size:18px;margin:0 0 12px;font-weight:600}
p{font-size:14px;line-height:1.7;color:#a9b1c2;margin:0}
</style>
</head>
<body>
<main>
<h1>登录链接无效</h1>
<p>这个回调链接已经失效或不属于本次登录。请回到 yi-agent 重新点击「登录」，或重新粘贴完整的回调链接。</p>
</main>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// 用裸 TCP 发一个最小 HTTP/1.1 GET：回调用例只需要看状态行与响应体。
    async fn send_raw(port: u16, target: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request =
            format!("GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn bind_reports_the_assigned_ephemeral_port() {
        let bound = bind_callback_listener(0).await.unwrap();
        assert_ne!(bound.port(), 0);
        assert_ne!(
            bound.port(),
            DEFAULT_CALLBACK_PORT,
            "tests must never bind the product port"
        );
        assert_eq!(
            bound.redirect_uri(),
            format!("http://localhost:{}/auth/callback", bound.port())
        );
        assert_eq!(CALLBACK_PATH, "/auth/callback");
    }

    #[tokio::test]
    async fn serves_a_matching_callback_and_returns_the_code() {
        let bound = bind_callback_listener(0).await.unwrap();
        let port = bound.port();
        // 发送端必须活到用例结束：drop 即等于取消。
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(bound.serve_one("state_1", cancel_rx, CALLBACK_TIMEOUT));

        let response = send_raw(port, "/auth/callback?code=code_123&state=state_1").await;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("text/html"), "{response}");
        assert!(
            response.contains("</html>"),
            "success page must be a self-contained HTML page: {response}"
        );
        assert!(
            !response.contains("code_123"),
            "success page must never echo the authorization code: {response}"
        );

        let outcome = server.await.unwrap();
        match outcome {
            CallbackOutcome::Code { code } => assert_eq!(code, "code_123"),
            other => panic!("expected Code, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_a_state_mismatch_and_keeps_listening() {
        let bound = bind_callback_listener(0).await.unwrap();
        let port = bound.port();
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(bound.serve_one("state_1", cancel_rx, CALLBACK_TIMEOUT));

        let wrong = send_raw(port, "/auth/callback?code=code_evil&state=other").await;
        assert!(wrong.starts_with("HTTP/1.1 400"), "{wrong}");
        assert!(!wrong.contains("code_evil"), "{wrong}");

        // state 不匹配只是拒绝那一次请求，真正的回调随后仍能被接住。
        let good = send_raw(port, "/auth/callback?code=code_ok&state=state_1").await;
        assert!(good.starts_with("HTTP/1.1 200"), "{good}");

        match server.await.unwrap() {
            CallbackOutcome::Code { code } => assert_eq!(code, "code_ok"),
            other => panic!("expected Code, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_code_and_foreign_paths_do_not_stop_the_listener() {
        let bound = bind_callback_listener(0).await.unwrap();
        let port = bound.port();
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(bound.serve_one("state_1", cancel_rx, CALLBACK_TIMEOUT));

        let no_code = send_raw(port, "/auth/callback?state=state_1").await;
        assert!(no_code.starts_with("HTTP/1.1 400"), "{no_code}");

        let no_state = send_raw(port, "/auth/callback?code=code_1").await;
        assert!(no_state.starts_with("HTTP/1.1 400"), "{no_state}");

        let favicon = send_raw(port, "/favicon.ico").await;
        assert!(favicon.starts_with("HTTP/1.1 404"), "{favicon}");

        let good = send_raw(port, "/auth/callback?code=code_ok&state=state_1").await;
        assert!(good.starts_with("HTTP/1.1 200"), "{good}");

        match server.await.unwrap() {
            CallbackOutcome::Code { code } => assert_eq!(code, "code_ok"),
            other => panic!("expected Code, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cancel_signal_ends_the_listener_and_releases_the_port() {
        let bound = bind_callback_listener(0).await.unwrap();
        let port = bound.port();
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(bound.serve_one("state_1", cancel_rx, CALLBACK_TIMEOUT));

        cancel_tx.send(()).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, CallbackOutcome::Cancelled), "{outcome:?}");
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "the port must be free once the listener is cancelled"
        );
    }

    #[tokio::test]
    async fn dropping_the_cancel_sender_also_ends_the_listener() {
        let bound = bind_callback_listener(0).await.unwrap();
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(bound.serve_one("state_1", cancel_rx, CALLBACK_TIMEOUT));

        drop(cancel_tx);
        let outcome = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, CallbackOutcome::Cancelled), "{outcome:?}");
    }

    #[tokio::test]
    async fn listener_times_out_when_nobody_calls_back() {
        let bound = bind_callback_listener(0).await.unwrap();
        let port = bound.port();
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            bound.serve_one("state_1", cancel_rx, Duration::from_millis(50)),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, CallbackOutcome::TimedOut), "{outcome:?}");
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "a timed-out listener must release its port"
        );
    }

    #[tokio::test]
    async fn a_slow_client_cannot_swallow_the_timeout() {
        let bound = bind_callback_listener(0).await.unwrap();
        let port = bound.port();
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let server =
            tokio::spawn(bound.serve_one("state_1", cancel_rx, Duration::from_millis(120)));

        // 连上却不发请求头：监听任务仍必须按时退出。
        let _silent = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, CallbackOutcome::TimedOut), "{outcome:?}");
    }

    #[test]
    fn outcome_and_listener_debug_redacts_the_code() {
        let outcome = CallbackOutcome::Code {
            code: "code_secret".into(),
        };
        let rendered = format!("{outcome:?}");
        assert!(
            !rendered.contains("code_secret"),
            "authorization code leaked: {rendered}"
        );
    }
}
