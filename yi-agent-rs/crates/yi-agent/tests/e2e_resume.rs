//! 端到端：落盘 → resume → 再 resume。
//!
//! TUI 是全屏应用、无法自动化，`run --resume` 是这条链路唯一的可测载体。
//!
//! 这里用一个最小的 TCP 服务器冒充 Anthropic 的 `/v1/messages`，返回固定的
//! SSE 文本。不引入 wiremock：本 crate 的 dev-dependencies 里没有它，而这条
//! 链路只需要「回一句固定的话」，用手写几十行比加一个依赖更划算。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

/// 起一个只会回固定 SSE 的服务器，返回它的 base URL。
///
/// 用固定端口递增而不是让内核分配：`yi-agent` 是子进程，通过环境变量拿地址，
/// 拿不到内核分配的端口号就得再做一次进程间通信。
fn start_fake_anthropic() -> String {
    start_fake_anthropic_with_bodies(Arc::new(Mutex::new(Vec::new())))
}

/// 同 [`start_fake_anthropic`]，但把每个请求的 body 记进共享槽位。
///
/// 请求体里的顶层 `model` 是唯一能证明「恢复的会话模型真的发出去了」的证据：
/// meta 只记录过去，而 `resolve_effective` 的回落同样会改写 meta 之外的路径。
fn start_fake_anthropic_with_bodies(bodies: Arc<Mutex<Vec<String>>>) -> String {
    static NEXT_PORT: AtomicU16 = AtomicU16::new(47_100);
    for _ in 0..50 {
        let port = NEXT_PORT.fetch_add(1, Ordering::SeqCst);
        let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
            continue;
        };
        let bodies = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let bodies = Arc::clone(&bodies);
                std::thread::spawn(move || {
                    // 读完请求头与 body：不回完就读会让客户端看到 reset。
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut content_length = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() || line == "\r\n" || line == "\n" {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                    if content_length > 0 {
                        let mut body = vec![0u8; content_length];
                        let _ = reader.read_exact(&mut body);
                        if let Ok(text) = std::str::from_utf8(&body) {
                            bodies.lock().unwrap().push(text.to_string());
                        }
                    }

                    let body = "event: message_start\ndata: {\"type\":\"message_start\"}\n\n\
                        event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                        event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"好的\"}}\n\n\
                        event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                        event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":7,\"output_tokens\":2}}\n\n\
                        event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                });
            }
        });
        return format!("http://127.0.0.1:{port}");
    }
    panic!("找不到可用端口");
}

fn run_in(dir: &Path, api_url: &str, args: &[&str]) -> std::process::Output {
    run_with_env(dir, api_url, args, &[])
}

/// 同 [`run_in`]，额外控制是否注入模型参数。
///
/// 注入了模型（`YI_AGENT_MODEL` 等）时 `model_injected` 为真，按契约它会压过
/// 会话保存的 `model_ref`——那是**用户当次显式选择优先**，不是缺陷。要验证
/// 「resume 恢复会话模型」，必须跑在没有注入、只靠 `models.json` 的真实形态下。
fn run_with_env(
    dir: &Path,
    api_url: &str,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_yi-agent"));
    cmd.args(args)
        .current_dir(dir)
        // 隔离实例根：否则会读到开发机 ~/.yi-agent 里的真实配置与 relay。
        .env("YI_AGENT_HOME", dir.join("home"))
        .env("YI_AGENT_PROVIDER", "anthropic")
        .env("YI_AGENT_MODEL", "claude-test")
        .env("MODEL_API_URL", api_url)
        .env("MODEL_API_KEY", "sk-test");
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd.output().expect("run yi-agent")
}

/// 运行时不带任何模型注入的变体：模型的来源只可能是 `models.json`。
fn run_catalog_only(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_yi-agent"));
    cmd.args(args)
        .current_dir(dir)
        .env("YI_AGENT_HOME", dir.join("home"))
        // 显式清空：父进程可能带着这些变量，残留一个就会把测试变成「注入压过
        // 会话覆盖」的分支，从而测不到恢复逻辑。
        .env("YI_AGENT_PROVIDER", "")
        .env("YI_AGENT_MODEL", "")
        .env("MODEL_API_URL", "")
        .env("MODEL_API_KEY", "");
    cmd.output().expect("run yi-agent")
}

fn threads_dir(dir: &Path) -> PathBuf {
    dir.join(".yi-agent").join("threads")
}

/// 找出目录里唯一的 thread id。
fn only_thread_id(dir: &Path) -> String {
    let mut ids: Vec<String> = std::fs::read_dir(threads_dir(dir))
        .expect("threads dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.strip_suffix(".meta.json").map(str::to_string)
        })
        .collect();
    ids.sort();
    assert_eq!(ids.len(), 1, "应恰好一个会话，实际 {ids:?}");
    ids.remove(0)
}

/// 该会话已落盘多少轮。
///
/// 迁移后历史在 SQLite 里、`.jsonl` 已改名走，所以不能再数日志行。判据改成
/// 「库里有多少条用户消息」：每轮恰好产出一条 `userMessage`，与旧实现一行一个
/// `Turn` 一一对应，因此断言里的 1 / 2 / 3 含义不变。
fn turn_count(dir: &Path, id: &str) -> usize {
    let store = yi_agent_app_server::thread_store::ThreadStore::new(dir);
    store
        .persisted_item_jsons_for_test(id)
        .expect("the thread's items must be readable from SQLite")
        .iter()
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("userMessage"))
        .count()
}

/// 首轮落盘 → resume 追加 → 再 resume 追加。
///
/// 这条用例同时覆盖三件事：新会话会建 meta（否则 `--last`/`resume` 找不到）、
/// resume 会把历史种进 session（否则第二轮不会带着第一轮的内容）、每次退出
/// 都追加而不是覆盖。
#[test]
fn run_resume_restores_history_and_appends() {
    let dir = tempfile::TempDir::new().unwrap();
    let api = start_fake_anthropic();

    let first = run_in(dir.path(), &api, &["run", "你好"]);
    assert!(
        first.status.success(),
        "首轮失败: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let id = only_thread_id(dir.path());
    assert_eq!(turn_count(dir.path(), &id), 1, "首轮必须落盘");

    let second = run_in(dir.path(), &api, &["run", "--resume", &id, "继续"]);
    assert!(
        second.status.success(),
        "resume 失败: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(turn_count(dir.path(), &id), 2, "第二轮必须追加进同一份日志");

    // 前缀匹配：uuid 太长，实际使用中几乎都是打前缀。
    let prefix = &id[..9];
    let third = run_in(dir.path(), &api, &["run", "--resume", prefix, "再来"]);
    assert!(
        third.status.success(),
        "前缀 resume 失败: {}",
        String::from_utf8_lossy(&third.stderr)
    );
    assert_eq!(turn_count(dir.path(), &id), 3, "前缀也必须解析到同一个会话");

    // 锁文件在首次建会话时就该存在。
    assert!(threads_dir(dir.path()).join(format!("{id}.lock")).exists());
}

/// resume 后的请求必须带上历史：`messages` 里应该出现前几轮的内容。
#[test]
fn resumed_session_carries_the_previous_turns() {
    let dir = tempfile::TempDir::new().unwrap();
    let api = start_fake_anthropic();

    assert!(
        run_in(dir.path(), &api, &["run", "第一个问题"])
            .status
            .success()
    );
    let id = only_thread_id(dir.path());
    assert!(
        run_in(dir.path(), &api, &["run", "--resume", &id, "第二个问题"])
            .status
            .success()
    );

    // 迁移后 `.jsonl` 不再被写：改为从 SQLite 读库里的 item 与最新 messages 快照。
    let store = yi_agent_app_server::thread_store::ThreadStore::new(dir.path());
    let (items, messages) = store
        .persisted_full_for_test(&id)
        .expect("the thread's history must be readable from SQLite");
    let user_texts: Vec<&str> = items
        .iter()
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("userMessage"))
        .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
        .collect();
    assert_eq!(
        user_texts.len(),
        2,
        "两轮各留下一条用户消息: {user_texts:?}"
    );
    // 第二轮的 messages 快照必须包含第一轮的内容——这就是 resume 真的把历史
    // 种进 session 了，而不是开了个新会话。
    let snapshot = serde_json::to_string(&messages).expect("messages serialize");
    assert!(
        snapshot.contains("第一个问题"),
        "第二轮落盘的 messages 里应带着第一轮的历史"
    );
    assert!(snapshot.contains("第二个问题"));
}

/// 不存在的会话必须报错退出，而不是静默开一个新的。
#[test]
fn resume_of_missing_thread_fails_loudly() {
    let dir = tempfile::TempDir::new().unwrap();
    let api = start_fake_anthropic();
    let out = run_in(
        dir.path(),
        &api,
        &["run", "--resume", "thread-doesnotexist", "x"],
    );
    assert!(!out.status.success(), "不存在的会话必须报错退出");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("找不到会话"),
        "错误信息要能指导用户，实际: {stderr}"
    );
}

/// 两个会话存在时，歧义前缀必须报错并列出候选，而不是随便挑一个。
#[test]
fn ambiguous_prefix_is_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let api = start_fake_anthropic();
    assert!(run_in(dir.path(), &api, &["run", "a"]).status.success());
    assert!(run_in(dir.path(), &api, &["run", "b"]).status.success());

    // 两个 uuid 共享的前缀长度不确定，直接取两者公共前缀再减去末尾字符，
    // 保证它一定同时命中两个。公共前缀通常一个字符都不共享，此时跳过。
    let ids: Vec<String> = std::fs::read_dir(threads_dir(dir.path()))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.file_name()
                .to_string_lossy()
                .strip_suffix(".meta.json")
                .map(str::to_string)
        })
        .collect();
    assert_eq!(ids.len(), 2);
    let common: String = ids[0]
        .chars()
        .zip(ids[1].chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a)
        .collect();
    // 至少 `thread-` 这段是共享的（7 个字符）。
    assert!(common.len() >= 7, "两个 id 至少共享 thread- 前缀");
    let ambiguous = &common[..common.len() - 1];

    let out = run_in(dir.path(), &api, &["run", "--resume", ambiguous, "x"]);
    // 减一个字符后仍同时命中两条 → 必须是歧义；若恰好只剩一条就跳过断言。
    if ids.iter().filter(|i| i.starts_with(ambiguous)).count() > 1 {
        assert!(!out.status.success(), "歧义前缀必须失败");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("歧义"), "应提示前缀有歧义，实际: {stderr}");
    }
}

/// `run --resume` 必须恢复会话里保存的模型，而不是静默回落到清单默认。
///
/// 交互式 `resume` 早就恢复了 `meta.model_ref`；headless 入口原先只调
/// `resolve_effective(None)` 并读裸 `load_seed`，于是同一会话在两个入口下换了
/// 模型——自动化续跑会悄悄改变成本与回答风格，且没有任何提示。
///
/// 用「无注入、只有 `models.json`」的形态跑：注入会按契约压过会话覆盖，那是
/// 用户当次显式选择优先，测不到恢复。判据看**真正发出的请求体**顶层 `model`，
/// 因为 meta 是历史记录，回落同样能改写它。
#[test]
fn run_resume_restores_the_sessions_saved_model() {
    let dir = tempfile::TempDir::new().unwrap();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let api = start_fake_anthropic_with_bodies(Arc::clone(&bodies));

    // 清单里放两个模型：默认 `DefaultModel`，另有一个 `SavedModel` 作会话覆盖。
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join(".yi-agent")).unwrap();
    std::fs::write(
        home.join(".yi-agent").join("models.json"),
        serde_json::json!({
            "default_model": "DefaultModel",
            "models": [
                {
                    "name": "DefaultModel",
                    "provider": "anthropic",
                    "api_url": api,
                    "model": "default-model",
                    "api_key": "sk-test"
                },
                {
                    "name": "SavedModel",
                    "provider": "anthropic",
                    "api_url": api,
                    "model": "saved-model",
                    "api_key": "sk-test"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    assert!(
        run_catalog_only(dir.path(), &["run", "第一轮"])
            .status
            .success(),
        "首轮必须成功"
    );
    let id = only_thread_id(dir.path());

    // 模拟用户在 TUI 里 `/model SavedModel`：只写会话覆盖，不动消息。
    let store = yi_agent_app_server::thread_store::ThreadStore::new(dir.path());
    store
        .set_model(&id, Some("SavedModel"), "saved-model")
        .unwrap();

    // 只看第二轮之后的请求：首轮当然用的是清单默认。
    let before = bodies.lock().unwrap().len();
    assert!(
        run_catalog_only(dir.path(), &["run", "--resume", &id, "第二轮"])
            .status
            .success(),
        "resume 必须成功"
    );

    let meta = store.load(&id).unwrap().expect("thread still exists").meta;
    assert_eq!(
        meta.model_ref.as_deref(),
        Some("SavedModel"),
        "恢复后仍应保留会话覆盖"
    );

    let resumed: Vec<String> = bodies.lock().unwrap()[before..].to_vec();
    assert!(
        resumed.iter().any(|body| body.contains("\"saved-model\"")),
        "resume 必须把会话保存的模型 `saved-model` 发给 provider，实际请求体: {resumed:?}"
    );
    assert!(
        !resumed
            .iter()
            .any(|body| body.contains("\"default-model\"")),
        "resume 不得回落到清单默认 `default-model`，实际请求体: {resumed:?}"
    );
}
