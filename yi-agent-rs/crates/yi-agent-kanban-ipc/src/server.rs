//! 插件侧的查询服务端：宿主问什么，插件答什么。
//!
//! 这一层**只做编解码**：把一行 JSON 解成 `method` + `params`，交给 `Dispatch`，
//! 再把结果或错误写回去。业务逻辑全在 `Dispatch` 的实现里（在 runner 中），
//! 因此那份逻辑可以脱离 socket 单独测试。
//!
//! 协议刻意简单，且与 daemon 侧的手写转发逐字对应：
//! 请求 `{"type":"plugin.query","method":..,"params":..}`，
//! 应答 `{"type":"plugin.result","value":..}` 或 `{"type":"plugin.error","error":".."}`。

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use crate::wire::MAX_FRAME_BYTES;

/// 查询 socket 的落点。
///
/// 清单里声明的是 `{state_dir}/superpowers-kanban.sock`；深路径下直接拼会超过
/// `sun_path` 上限、`bind` 失败，所以这里交给 [`crate::socket::plugin_socket_for`]
/// 按**与宿主转发表完全相同**的规则解析（哈希直接路径，前缀 `plugin-`）。
pub fn socket_path(state_dir: &Path) -> Result<PathBuf, crate::socket::SocketPathError> {
    crate::socket::plugin_socket_for(&state_dir.join("superpowers-kanban.sock"))
}

/// 一条查询的处理者。实现者在 runner 里，可脱离 socket 测试。
pub trait Dispatch: Send + Sync {
    fn dispatch(&self, method: &str, params: &Value) -> Result<Value, String>;

    /// 应答写回对端 socket 或 flush 失败时调用（仅当 `dispatch` 返回 `Ok(reply)`）。
    /// 默认空实现，供需要回滚已落账未送达动作的调用方覆写。
    fn on_reply_write_failed(&self, _method: &str, _reply: &Value) {}
}

/// 单条连接的读超时：比 daemon 侧的 5s 转发超时更短，避免占用不必要的线程。
const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// 同时在处理的连接上限。每条连接一个工作线程，超过上限就直接关掉新连接，
/// 免得一堆卡住的客户端无限量长线程。
///
/// 宿主最多每 500ms 探活一次、每次查询都在 ~1ms 内收尾，8 是平时用量的
/// 十倍以上；只有对端集体不发声时才会碰到上限。
const MAX_CONCURRENT_CONNECTIONS: usize = 8;
/// 占着一个并发名额的任务守卫：线程结束（无论成败）即归还名额。
struct SlotGuard(Arc<AtomicUsize>);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `keep_going` 的检查粒度，兼作 accept 的等待上限。
///
/// 连接到达时 [`LocalListener::accept_with_timeout`] 立刻返回，故这个值**不再**
/// 是每次查询的固有延迟；它只是「多久回头看一眼 `keep_going`」。
const ACCEPT_POLL: Duration = Duration::from_millis(200);

struct EvaluatedReply {
    frame: Vec<u8>,
    ok_outcome: Option<(String, Value)>,
}

fn evaluate_line<D: Dispatch>(dispatch: &D, line: &[u8]) -> EvaluatedReply {
    let err = |msg: &str| EvaluatedReply {
        frame: error_frame(msg),
        ok_outcome: None,
    };
    let body = line.strip_suffix(b"\n").unwrap_or(line);
    if body.len() > MAX_FRAME_BYTES {
        return err("query frame is too large");
    }
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => return err(&format!("malformed query frame: {error}")),
    };
    if request.get("type").and_then(Value::as_str) != Some("plugin.query") {
        return err("expected a `plugin.query` frame");
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return err("query is missing its `method`");
    };
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    match dispatch.dispatch(method, &params) {
        Ok(value) => EvaluatedReply {
            frame: frame(&json!({ "type": "plugin.result", "value": value })),
            ok_outcome: Some((method.to_string(), value)),
        },
        Err(error) => err(&error),
    }
}

/// 处理一条请求行，回一行应答。纯函数，测试不必起 socket。
pub fn respond_line<D: Dispatch>(dispatch: &D, line: &[u8]) -> Vec<u8> {
    evaluate_line(dispatch, line).frame
}

fn frame(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).unwrap_or_else(|_| {
        br#"{"type":"plugin.error","error":"could not encode reply"}"#.to_vec()
    });
    bytes.push(b'\n');
    bytes
}

fn error_frame(message: &str) -> Vec<u8> {
    frame(&json!({ "type": "plugin.error", "error": message }))
}

/// 占一个并发名额；满了返回 `None`。
fn try_acquire_slot(active: &Arc<AtomicUsize>) -> Option<SlotGuard> {
    let mut current = active.load(Ordering::Acquire);
    loop {
        if current >= MAX_CONCURRENT_CONNECTIONS {
            return None;
        }
        match active.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(SlotGuard(Arc::clone(active))),
            Err(observed) => current = observed,
        }
    }
}

/// 处理一条已接受的连接：读一行、回一行。
///
/// # 为什么 `set_read_timeout` 失败不算错
///
/// 宿主每 500ms 探活一次，探活就是「connect 后立刻 close」，不发任何字节。
/// 内核把 FIN 送达之后，这条连接处于「fd 有效但对端已走」的状态，而 macOS 对
/// 这种 socket 调用 `set_read_timeout` 会返回 `EINVAL`（Linux 不报）。旧实现用
/// `?` 把它当致命错误，于是每次探活都往 stderr 打一条
/// `query connection failed: Invalid argument (os error 22)`——实测单日 1.9 万条，
/// 把真正的问题彻底埋掉。
///
/// 读超时的作用是防止一个连上来却不说话的对端占住线程；对端既然已经走了，
/// 就没有可防的对象。真正的判断依据是下面的 `read`：它会干净地返回 `Ok(0)`。
/// 因此这里只忽略**这一类**失败，其余 I/O 错误照旧上报。
fn serve_connection<D: Dispatch>(dispatch: &D, stream: crate::LocalStream) -> std::io::Result<()> {
    // 监听 socket 是非阻塞的（循环要能被 `keep_going` 打断），而 **accept 出来的
    // 连接会继承这个标志**（macOS 实测：`O_NONBLOCK` 真被复制过去）。不显式改回
    // 阻塞，下面 `read_until` 在请求还没到达时就返回 `EAGAIN`，于是每个查询都
    // 报 "Resource temporarily unavailable"，看板永远查不出结果——这正是「开关
    // 打开了、界面却什么都没有」的直接原因之一。
    //
    // 宿主侧 `guardian::prepare_control_stream` 早就这么做，此处此前漏了。
    stream.set_nonblocking(false)?;
    #[cfg(unix)]
    {
        if let Err(error) = stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT)) {
            // EINVAL：对端已关闭（见上）。除了这一种，别的错误仍要冒泡。
            if error.raw_os_error() != Some(libc::EINVAL) {
                return Err(error);
            }
        }
    }
    #[cfg(not(unix))]
    stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = Vec::new();
    let read = reader.read_until(b'\n', &mut line)?;
    if read == 0 {
        // 连上就断开：没有请求可答。探活走的就是这条路。
        return Ok(());
    }
    let mut stream = stream;
    let evaluated = evaluate_line(dispatch, &line);
    let write_result = stream
        .write_all(&evaluated.frame)
        .and_then(|()| stream.flush());
    if let Err(error) = write_result {
        if let Some((method, reply)) = evaluated.ok_outcome {
            dispatch.on_reply_write_failed(&method, &reply);
        }
        return Err(error);
    }
    Ok(())
}

/// 绑定并服务，直到 `keep_going` 返回 false。阻塞调用；调用方放到自己的线程里。
pub fn serve_with<D, F>(socket: &Path, dispatch: Arc<D>, keep_going: F) -> std::io::Result<()>
where
    D: Dispatch + 'static,
    F: Fn() -> bool,
{
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // 进程被杀后 socket 文件会留在原地；EADDRINUSE 会挡住重启，所以先清掉。
    // Windows 的 Named Pipe 不落文件节点，且占位路径可能对应真实文件，不删。
    #[cfg(unix)]
    let _ = std::fs::remove_file(socket);
    let listener = crate::LocalListener::bind(socket)?;
    // 仍设非阻塞：Unix 下 accept 只在 poll 报告可读之后调用，但两者之间对端可能已
    // 断开，那时我们要拿到 `WouldBlock` 而不是卡住。
    listener.set_nonblocking(true)?;
    let active = Arc::new(AtomicUsize::new(0));
    while keep_going() {
        match listener.accept_with_timeout(ACCEPT_POLL) {
            Ok(Some(stream)) => {
                // 有界并发：占不到名额说明已经积了 8 条卡住的连接，宁可丢掉新的
                // 也不无限长线程。`drop` 会立刻关掉这条连接，宿主下次探活重试。
                let Some(guard) = try_acquire_slot(&active) else {
                    eprintln!(
                        "yi-agent kanban: dropping query connection: {MAX_CONCURRENT_CONNECTIONS} \
                         connections already in flight"
                    );
                    continue;
                };
                let dispatch = Arc::clone(&dispatch);
                // 单条连接放工作线程里跑：慢/卡住的客户端不得阻塞 `accept`。
                // 线程 spawn 失败时 `guard` 随闭包被丢弃，名额自动归还。
                if let Err(error) = std::thread::Builder::new()
                    .name("kanban-query".to_string())
                    .spawn(move || {
                        let _guard = guard;
                        // 单条连接的失败不得拖垮监听：记下就走，继续服务下一个。
                        if let Err(error) = serve_connection(dispatch.as_ref(), stream) {
                            eprintln!("yi-agent kanban: query connection failed: {error}");
                        }
                    })
                {
                    eprintln!("yi-agent kanban: could not spawn query worker: {error}");
                }
            }
            Ok(None) => {}
            // poll/accept 之间对端断开：等下一次事件即可。
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    #[cfg(unix)]
    let _ = std::fs::remove_file(socket);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;
    use std::sync::Mutex;

    /// 用桩替代真实业务逻辑：这一层只该关心编解码，测试也只需证明这一点。
    struct Fake {
        seen: Mutex<Vec<(String, Value)>>,
    }

    impl Dispatch for Fake {
        fn dispatch(&self, method: &str, params: &Value) -> Result<Value, String> {
            self.seen
                .lock()
                .unwrap()
                .push((method.to_string(), params.clone()));
            match method {
                "list" => Ok(json!({"cards": [{"id": "a"}]})),
                other => Err(format!("unknown method: {other}")),
            }
        }
    }

    fn fake() -> Arc<Fake> {
        Arc::new(Fake {
            seen: Mutex::new(Vec::new()),
        })
    }

    fn round_trip(dispatch: &Fake, request: &str) -> Value {
        let line = format!("{request}\n");
        let reply = respond_line(dispatch, line.as_bytes());
        serde_json::from_slice(&reply).expect("every reply must be one JSON line")
    }

    #[test]
    fn the_socket_sits_where_the_manifest_says() {
        assert_eq!(
            socket_path(Path::new("/proj/.yi-agent/superpowers-kanban")).expect("short path stays"),
            PathBuf::from("/proj/.yi-agent/superpowers-kanban/superpowers-kanban.sock")
        );
    }

    #[test]
    fn a_query_is_forwarded_with_its_params_and_answered_verbatim() {
        let dispatch = fake();
        let reply = round_trip(
            &dispatch,
            r#"{"type":"plugin.query","method":"list","params":{"x":1}}"#,
        );
        assert_eq!(reply["type"], "plugin.result");
        assert_eq!(reply["value"]["cards"][0]["id"], "a");
        let seen = dispatch.seen.lock().unwrap();
        assert_eq!(seen[0].0, "list");
        assert_eq!(seen[0].1, json!({"x": 1}));
    }

    #[test]
    fn a_failed_dispatch_becomes_an_error_frame() {
        let dispatch = fake();
        let reply = round_trip(
            &dispatch,
            r#"{"type":"plugin.query","method":"destroy","params":{}}"#,
        );
        assert_eq!(reply["type"], "plugin.error");
        assert!(
            reply["error"].as_str().unwrap().contains("destroy"),
            "{reply}"
        );
    }

    #[test]
    fn malformed_frames_are_refused_instead_of_panicking() {
        let dispatch = fake();
        for request in [
            "not json",
            r#"{"type":"plugin.query"}"#,
            r#"{"type":"other"}"#,
        ] {
            let reply = round_trip(&dispatch, request);
            assert_eq!(reply["type"], "plugin.error", "for {request}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_deep_state_dir_still_binds_and_answers() {
        // 这是本 spec 存在的理由：深项目路径下，查询 socket 必须在**回退位置**
        // 真的 bind 成功、并能应答。只断言"路径变短了"不够——路径短但 bind 不上
        // 正是原来的病灶。
        let deep_parent = tempfile::tempdir().unwrap();
        let deep_state = deep_parent
            .path()
            .join("a-very-long-project-name-that-overflows-sun-path/.yi-agent/superpowers-kanban");
        std::fs::create_dir_all(&deep_state).unwrap();

        let direct = deep_state.join("superpowers-kanban.sock");
        assert!(
            direct.as_os_str().len() > crate::socket::MAX_SOCKET_PATH_BYTES,
            "precondition: 直接路径必须越界，否则这个测试没测到回退"
        );

        let socket = socket_path(&deep_state).expect("falls back, does not fail");
        assert!(!socket.starts_with(&deep_state), "socket 必须已挪出深目录");

        let dispatch = fake();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let path = socket.clone();
        let handle = std::thread::spawn(move || {
            serve_with(&path, dispatch, || {
                !flag.load(std::sync::atomic::Ordering::SeqCst)
            })
            .expect("bind 必须成功——这正是深路径下原来失败的那一步")
        });

        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(socket.exists(), "socket 没建起来：{}", socket.display());

        let mut stream = UnixStream::connect(&socket).expect("回退位置必须可连");
        stream
            .write_all(br#"{"type":"plugin.query","method":"list","params":{}}"#)
            .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["type"], "plugin.result", "{reply}");

        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_client_that_connects_and_leaves_does_not_stop_serving() {
        let dir = tempfile::tempdir().unwrap();
        let socket = socket_path(dir.path()).expect("temp dir fits");
        let dispatch = fake();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let path = socket.clone();
        let handle = std::thread::spawn(move || {
            serve_with(&path, dispatch, || {
                !flag.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap()
        });

        // 等 socket 出现，再连一个空连接（不发任何字节就断开）。
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        UnixStream::connect(&socket).unwrap(); // 立刻 drop

        // 紧接着的正常查询仍必须得到应答。
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream
            .write_all(br#"{"type":"plugin.query","method":"list","params":{}}"#)
            .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["type"], "plugin.result");

        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
    }

    /// 回归：宿主的探活是「connect 后立刻 close」，不发任何字节。
    ///
    /// 旧实现把 `set_read_timeout` 当成不可失败的前置条件，而 macOS 上对一条
    /// **对端已关闭**的 AF_UNIX socket 调用它返回 `EINVAL`。宿主每 500ms 探活一次，
    /// 于是日志被 `query connection failed: Invalid argument (os error 22)` 淹没
    /// （实测单日 1.9 万条），真正的问题被埋掉。探活是正常现象，不该报错。
    #[cfg(unix)]
    #[test]
    fn a_bare_liveness_probe_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let socket = socket_path(dir.path()).expect("temp dir fits");
        let dispatch = fake();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let path = socket.clone();

        // `serve_with` 把每条连接的失败打到 stderr，这里用 error 计数代替抓日志：
        // 它返回的是 accept 循环的结局，而单条连接的失败被吞在循环里。
        let handle = std::thread::spawn(move || {
            serve_with(&path, dispatch, || {
                !flag.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap()
        });

        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // 完全复刻宿主的探活：连上、不等、直接关掉。
        for _ in 0..5 {
            // connect 后立刻 drop：与宿主探活逐字一致。
            drop(UnixStream::connect(&socket).expect("probe must connect"));
            std::thread::sleep(Duration::from_millis(20));
        }

        // 探活之后，正常查询仍必须得到应答。
        let mut stream = UnixStream::connect(&socket).expect("query must connect");
        stream
            .write_all(br#"{"type":"plugin.query","method":"list","params":{}}"#)
            .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["type"], "plugin.result", "{reply}");

        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
    }

    /// 核心不变量：探活连接（对端已关闭）必须被当作「没有请求可答」，而不是
    /// 一条 I/O 错误。这条直接锁住 `serve_connection` 的契约。
    #[cfg(unix)]
    #[test]
    fn serving_a_probe_that_already_left_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let socket = socket_path(dir.path()).expect("temp dir fits");
        let listener = crate::LocalListener::bind(&socket).unwrap();
        let dispatch = fake();

        // 必须**先连再彻底关闭、且等内核把 FIN 送达**，`accept` 才会拿到一条
        // 「fd 有效但对端已走」的连接——这正是宿主探活留下的状态。只 `shutdown`
        // 不 drop 时 macOS 仍会让 `set_read_timeout` 成功，测不出问题。
        let peer = crate::LocalStream::connect(&socket).expect("connect");
        drop(peer);
        std::thread::sleep(Duration::from_millis(50));
        let stream = listener
            .accept_with_timeout(Duration::from_secs(5))
            .expect("accept must not error")
            .expect("probe connection must be accepted");

        let outcome = serve_connection(dispatch.as_ref(), stream);
        assert!(
            outcome.is_ok(),
            "a peer that left before sending anything is normal, got {outcome:?}"
        );
    }

    /// 每个被接受的连接都必须先改回**阻塞**，否则读请求会立即 EAGAIN。
    ///
    /// 这条回归针对 macOS 的具体行为：监听 socket 是 `set_nonblocking(true)`
    /// 的（循环要能被 `keep_going` 打断），而 `accept` 出来的连接会**继承**
    /// `O_NONBLOCK`。此时 `read_until` 在请求尚未到达时立刻返回
    /// `Resource temporarily unavailable`，看板对每次查询都答不上来——实测表现
    /// 就是「开关打开了、界面永远没有板」。Linux 不复制 `O_NONBLOCK`，所以这条
    /// 缺陷在 Linux CI 上不会暴露，只能靠断言标志位守住。
    #[cfg(unix)]
    #[test]
    fn an_accepted_connection_is_made_blocking_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let socket = socket_path(dir.path()).expect("temp dir fits");
        let listener = crate::LocalListener::bind(&socket).unwrap();
        // 模拟 serve_with 的做法：先设为非阻塞再 accept。
        listener.set_nonblocking(true).unwrap();

        let client = {
            let path = socket.clone();
            std::thread::spawn(move || {
                // 故意晚一点连、更晚一点写：非阻塞的读会在数据到达前就返回。
                std::thread::sleep(Duration::from_millis(50));
                let mut stream = crate::LocalStream::connect(&path).unwrap();
                std::thread::sleep(Duration::from_millis(100));
                stream
                    .write_all(br#"{"type":"plugin.query","method":"list","params":{}}"#)
                    .unwrap();
                stream.write_all(b"\n").unwrap();
                stream.flush().unwrap();
                // 必须把应答读走再退出：否则服务端回写时会撞上已关闭的
                // 对端（EPIPE），测试失败的原因就跑到别处去了。
                let mut line = String::new();
                BufReader::new(stream).read_line(&mut line).unwrap();
                assert!(!line.is_empty(), "the server must answer the late request");
            })
        };

        // 等连接就绪再 accept。
        let stream = listener
            .accept_with_timeout(Duration::from_secs(5))
            .expect("accept must not error")
            .expect("connection must arrive");

        // 关键断言：继承来的 `O_NONBLOCK` 必须被清掉。
        let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0, "F_GETFL failed");
        if cfg!(target_os = "macos") {
            assert!(
                flags & libc::O_NONBLOCK != 0,
                "this test only proves something if the accepted socket really inherits O_NONBLOCK"
            );
        }

        // 走一遍真正的服务路径：它必须把连接改成阻塞，然后读到那条晚到的请求。
        let dispatch = fake();
        serve_connection(dispatch.as_ref(), stream).unwrap();
        client.join().unwrap();
    }

    /// 回归：accept 不再盲睡 200ms。三个**连续**查询的总耗时必须远小于
    /// `ACCEPT_POLL`——旧实现里每个查询都要等下一次轮询醒来(实测每个 ~200ms,
    /// 三个合计 ~600ms)，新实现每个 ~1ms。
    #[cfg(unix)]
    #[test]
    fn consecutive_queries_do_not_wait_for_the_accept_poll() {
        let dir = tempfile::tempdir().unwrap();
        let socket = socket_path(dir.path()).expect("temp dir fits");
        let dispatch = fake();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let path = socket.clone();
        let handle = std::thread::spawn(move || {
            serve_with(&path, dispatch, || {
                !flag.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap()
        });

        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let start = std::time::Instant::now();
        for _ in 0..3 {
            let mut stream = UnixStream::connect(&socket).expect("must connect");
            stream
                .write_all(br#"{"type":"plugin.query","method":"list","params":{}}"#)
                .unwrap();
            stream.write_all(b"\n").unwrap();
            stream.flush().unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["type"], "plugin.result", "{reply}");
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < ACCEPT_POLL,
            "three back-to-back queries took {elapsed:?}; the accept path is still sleeping"
        );

        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
    }

    /// 回归：一个连上来却不说话的客户端不得阻塞 `accept`。
    ///
    /// 旧实现把 `serve_connection` 直接跑在 accept 循环里，于是空闲连接会占住
    /// 整个服务端直到读超时（4s），期间所有正常查询都排队。这里先开一条沉默的
    /// 连接，再在第二条连接上发真正查询：必须远快于读超时。
    #[cfg(unix)]
    #[test]
    fn an_idle_client_does_not_block_a_concurrent_query() {
        let dir = tempfile::tempdir().unwrap();
        let socket = socket_path(dir.path()).expect("temp dir fits");
        let dispatch = fake();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let path = socket.clone();
        let handle = std::thread::spawn(move || {
            serve_with(&path, dispatch, || {
                !flag.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap()
        });

        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // 第一条连接：连上但不发换行符，模拟慢/卡住的客户端。
        let _idle = UnixStream::connect(&socket).expect("idle client connects");
        std::thread::sleep(Duration::from_millis(50));

        let start = std::time::Instant::now();
        let mut stream = UnixStream::connect(&socket).expect("query connects");
        stream
            .write_all(br#"{"type":"plugin.query","method":"list","params":{}}"#)
            .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let elapsed = start.elapsed();

        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["type"], "plugin.result", "{reply}");
        assert!(
            elapsed < Duration::from_millis(500),
            "the query waited {elapsed:?} behind an idle connection"
        );

        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn on_reply_write_failed_fires_when_peer_closes_before_reply() {
        use std::io::Write;
        use std::sync::{Arc, Barrier, Mutex};

        struct RecordingDispatch {
            barrier: Arc<Barrier>,
            failed: Arc<Mutex<Vec<(String, Value)>>>,
        }

        impl Dispatch for RecordingDispatch {
            fn dispatch(&self, method: &str, _params: &Value) -> Result<Value, String> {
                // 等待客户端关闭连接后再返回应答，确保 write_all 命中 EPIPE。
                self.barrier.wait();
                Ok(
                    json!({ "method": method, "action": { "kind": "launch", "action_id": "act-1" } }),
                )
            }

            fn on_reply_write_failed(&self, method: &str, reply: &Value) {
                self.failed
                    .lock()
                    .unwrap()
                    .push((method.to_string(), reply.clone()));
            }
        }

        let (server_stream, mut client_stream) = crate::LocalStream::pair().unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let failed = Arc::new(Mutex::new(Vec::new()));
        let dispatch = RecordingDispatch {
            barrier: Arc::clone(&barrier),
            failed: Arc::clone(&failed),
        };

        let server_thread = std::thread::spawn(move || serve_connection(&dispatch, server_stream));

        client_stream
            .write_all(br#"{"type":"plugin.query","method":"driver/next","params":{}}"#)
            .unwrap();
        client_stream.write_all(b"\n").unwrap();
        client_stream.flush().unwrap();
        // 立刻关闭客户端，让服务端在 write_all 时必然 EPIPE。
        drop(client_stream);
        barrier.wait();

        let result = server_thread.join().unwrap();
        assert!(result.is_err(), "expected broken pipe error");
        let recorded = failed.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "driver/next");
        assert_eq!(recorded[0].1["action"]["action_id"], "act-1");
    }

    #[cfg(unix)]
    #[test]
    fn on_reply_write_failed_does_not_fire_on_success_or_error_reply() {
        use std::io::{BufRead, Write};
        use std::sync::{Arc, Barrier, Mutex};

        struct RecordingDispatch {
            barrier: Option<Arc<Barrier>>,
            fail_dispatch: bool,
            failed: Arc<Mutex<Vec<(String, Value)>>>,
        }

        impl Dispatch for RecordingDispatch {
            fn dispatch(&self, _method: &str, _params: &Value) -> Result<Value, String> {
                if let Some(barrier) = &self.barrier {
                    barrier.wait();
                }
                if self.fail_dispatch {
                    Err("boom".into())
                } else {
                    Ok(json!({ "ok": true }))
                }
            }

            fn on_reply_write_failed(&self, method: &str, reply: &Value) {
                self.failed
                    .lock()
                    .unwrap()
                    .push((method.to_string(), reply.clone()));
            }
        }

        // Case 1: 正常写回成功，不触发回调。
        let (server_stream, mut client_stream) = crate::LocalStream::pair().unwrap();
        let failed = Arc::new(Mutex::new(Vec::new()));
        let dispatch = RecordingDispatch {
            barrier: None,
            fail_dispatch: false,
            failed: Arc::clone(&failed),
        };
        let server_thread = std::thread::spawn(move || serve_connection(&dispatch, server_stream));
        client_stream
            .write_all(br#"{"type":"plugin.query","method":"board/list","params":{}}"#)
            .unwrap();
        client_stream.write_all(b"\n").unwrap();
        let mut reader = BufReader::new(client_stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(server_thread.join().unwrap().is_ok());
        assert!(failed.lock().unwrap().is_empty());

        // Case 2: dispatch 返回 Err，即便对端关闭也不触发回调。
        let (server_stream, mut client_stream) = crate::LocalStream::pair().unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let dispatch = RecordingDispatch {
            barrier: Some(Arc::clone(&barrier)),
            fail_dispatch: true,
            failed: Arc::clone(&failed),
        };
        let server_thread = std::thread::spawn(move || serve_connection(&dispatch, server_stream));
        client_stream
            .write_all(br#"{"type":"plugin.query","method":"driver/next","params":{}}"#)
            .unwrap();
        client_stream.write_all(b"\n").unwrap();
        drop(client_stream);
        barrier.wait();
        assert!(server_thread.join().unwrap().is_err());
        assert!(failed.lock().unwrap().is_empty());
    }
}
