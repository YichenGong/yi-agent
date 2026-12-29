#![cfg(unix)]

//! Regression: `SIGINT` / `SIGTERM` must make `yi-agent app-server --listen
//! stdio://` exit cleanly and reap the process groups its sessions manage.
//!
//! Before the fix, the default disposition terminated the process immediately:
//! the main transport loop never ran its teardown path, so session-managed
//! processes (and the bash tool's process group) were reparented to init and
//! kept running.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn yi_agent_bin() -> PathBuf {
    option_env!("CARGO_BIN_EXE_yi-agent")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/debug/yi-agent"))
}

/// Serve one OpenAI-compatible SSE completion per request: the first emits a
/// `bash` tool call, every later one (a tool result is in the transcript)
/// finishes the turn. Mirrors `headless_signal_reap.rs`.
fn spawn_mock_gateway(listener: TcpListener, probe_cmd: &str) -> std::thread::JoinHandle<()> {
    let cmd = probe_cmd.to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = vec![0u8; 65536];
            let n = stream.read(&mut buf).unwrap_or(0);
            let body = String::from_utf8_lossy(&buf[..n]).to_string();
            let request_line = body.lines().next().unwrap_or("");
            if request_line.contains("/responses") {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let saw_tool_result =
                body.contains("\"role\":\"tool\"") || body.contains("\"role\": \"tool\"");
            let frames = if saw_tool_result {
                vec![
                    r#"{"choices":[{"delta":{"content":"done"}}]}"#.to_string(),
                    r#"{"choices":[{"finish_reason":"stop","delta":{}}]}"#.to_string(),
                ]
            } else {
                let args = serde_json::json!({ "command": cmd, "timeout": 600 }).to_string();
                vec![
                    r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"bash","arguments":""}}]}}]}"#
                        .to_string(),
                    format!(
                        r#"{{"choices":[{{"delta":{{"tool_calls":[{{"index":0,"function":{{"arguments":{}}}}}]}}}}]}}"#,
                        serde_json::to_string(&args).unwrap()
                    ),
                    r#"{"choices":[{"finish_reason":"tool_calls","delta":{}}]}"#.to_string(),
                ]
            };
            let mut out = String::from(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for f in frames {
                out.push_str(&format!("data: {f}\n\n"));
            }
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    })
}

/// Owns the app-server child so it is killed and waited on even when an
/// assertion unwinds.
struct ChildGuard(Child);

impl ChildGuard {
    fn reap(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.reap();
    }
}

fn live_group_members(pgid: i32) -> Vec<i32> {
    let out = Command::new("ps")
        .args(["-o", "pid=,stat=,pgid=", "-ax"])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let pid: i32 = it.next()?.parse().ok()?;
            let stat = it.next()?;
            let pg: i32 = it.next()?.parse().ok()?;
            (pg == pgid && !stat.starts_with('Z')).then_some(pid)
        })
        .collect()
}

/// Send one JSON-RPC request on stdin and read frames until its matching
/// response arrives (notifications with no `id` are skipped).
fn rpc(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut BufReader<std::process::ChildStdout>,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    writeln!(stdin, "{request}").expect("write request");
    stdin.flush().expect("flush request");
    loop {
        let mut line = String::new();
        let read = stdout.read_line(&mut line).expect("read response");
        assert!(read > 0, "app-server closed before answering `{method}`");
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if value.get("id") == Some(&serde_json::json!(id)) {
            return value;
        }
    }
}

fn signal_and_expect_clean_exit(signal: i32) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let port = listener.local_addr().expect("local addr").port();
    let pid_dir = tempfile::tempdir().expect("tempdir for pid file");
    let pid_file = pid_dir
        .path()
        .join(format!("app-server-signal-tool-{signal}.pid"));
    let cmd = format!("echo $$ > {}; sleep 60", pid_file.display());
    let _gateway = spawn_mock_gateway(listener, &cmd);

    let workdir = tempfile::tempdir().expect("workdir");
    let home = tempfile::tempdir().expect("home");
    let child = Command::new(yi_agent_bin())
        .args(["--yolo", "--provider", "openai"])
        .arg("--api-url")
        .arg(format!("http://127.0.0.1:{port}"))
        .args(["--api-key", "test-key", "--model", "gpt-4o"])
        .arg("--workdir")
        .arg(workdir.path())
        .args(["app-server", "--listen", "stdio://"])
        .env("YI_AGENT_HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn yi-agent app-server");
    let mut child = ChildGuard(child);
    let mut stdin = child.0.stdin.take().expect("app-server stdin");
    let mut stdout = BufReader::new(child.0.stdout.take().expect("app-server stdout"));

    let init = rpc(
        &mut stdin,
        &mut stdout,
        1,
        "initialize",
        serde_json::json!({}),
    );
    assert!(init.get("error").is_none(), "initialize failed: {init}");

    let cwd = std::fs::canonicalize(workdir.path()).expect("canonicalize workdir");
    let started = rpc(
        &mut stdin,
        &mut stdout,
        2,
        "thread/start",
        serde_json::json!({ "cwd": cwd, "permissionMode": "yolo" }),
    );
    assert!(
        started.get("error").is_none(),
        "thread/start failed: {started}"
    );
    let thread_id = started["result"]["thread_id"]
        .as_str()
        .expect("thread/start must return thread_id")
        .to_string();

    let turn = rpc(
        &mut stdin,
        &mut stdout,
        3,
        "turn/start",
        serde_json::json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": "go" }],
        }),
    );
    assert!(turn.get("error").is_none(), "turn/start failed: {turn}");

    let deadline = Instant::now() + Duration::from_secs(30);
    let pgid = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(pgid) = raw.trim().parse::<i32>()
        {
            break pgid;
        }
        assert!(
            Instant::now() < deadline,
            "the bash tool never started (no pid file)"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        !live_group_members(pgid).is_empty(),
        "precondition: the probe command must actually be running"
    );

    unsafe { libc::kill(child.0.id() as i32, signal) };

    // The graceful path breaks the transport loop and runs teardown, which
    // cancels the active turn and shuts the session's ProcessManager down.
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("try_wait app-server") {
            break status;
        }
        if Instant::now() >= deadline {
            let survivors = live_group_members(pgid);
            child.reap();
            for pid in &survivors {
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
            panic!("signal {signal} did not make app-server exit within 20s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let survivors = live_group_members(pgid);
    for pid in &survivors {
        unsafe { libc::kill(*pid, libc::SIGKILL) };
    }
    assert_eq!(
        status.code(),
        Some(0),
        "signal {signal} must exit the app-server cleanly (status {status:?})"
    );
    assert!(
        survivors.is_empty(),
        "signal {signal} left the bash tool's process group (pgid {pgid}) alive: {survivors:?}"
    );
}

#[test]
fn sigint_cleanly_exits_app_server_and_reaps_children() {
    signal_and_expect_clean_exit(libc::SIGINT);
}

#[test]
fn sigterm_cleanly_exits_app_server_and_reaps_children() {
    signal_and_expect_clean_exit(libc::SIGTERM);
}
