use super::*;

/// 一个能应答一条 `plugin.query` 的假看板，外加它收到的请求。
///
/// 用真实 `UnixListener` 而不是打桩 `query_client`：这里要守的是**两层名字的
/// 拼接点**——JSON-RPC 的 `kanban/mergeRequest` 到底被翻译成哪个看板方法名、
/// 参数被包成什么形状。打桩会把这段翻译整个跳过去，测到的只是「函数被调了」。
struct FakeBoard {
    /// 收到的第一行请求，等 `join` 之后才能读。
    request: std::sync::Arc<std::sync::Mutex<String>>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl FakeBoard {
    /// 在一个临时项目里写下看板清单，并在清单声明的 socket 上起假看板。
    fn serve(project: &Path, reply: &'static [u8]) -> Self {
        Self::serve_with_reply(project, reply.to_vec())
    }

    /// 同上，但应答在运行期才拼好（`kanban/cancelCard` 的 `thread_id` 必须先
    /// 由 `thread/start` 得到，再嵌进看板应答）。
    fn serve_with_reply(project: &Path, reply: Vec<u8>) -> Self {
        let socket = write_manifest_with_socket(project);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let request = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen = std::sync::Arc::clone(&request);
        let server = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let (mut stream, _) = listener.accept().expect("the RPC must reach the board");
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            *seen.lock().unwrap_or_else(|p| p.into_inner()) = line;
            stream.write_all(&reply).unwrap();
            stream.write_all(b"\n").unwrap();
        });
        Self {
            request,
            server: Some(server),
        }
    }

    /// 等假看板收完工，取出它收到的请求首个 JSON 帧。
    fn received(mut self) -> serde_json::Value {
        self.server
            .take()
            .expect("join is called once")
            .join()
            .expect("the fake board must not panic");
        let text = self
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        serde_json::from_str(text.trim())
            .unwrap_or_else(|error| panic!("the board got invalid JSON ({error}): {text}"))
    }
}

/// 写下看板清单，并返回清单声明的 socket 路径。
///
/// socket 路径必须经清单解析：`{state_dir}` 展开后可能超过 `sun_path` 的 103
/// 字节上限，此时两侧都会改写成 `$TMPDIR/plugin-<sha256[..16]>.sock`。自己拼
/// `<state_dir>/*.sock` 在 macOS 上必然谈崩。
///
/// `command`/`args` 沿用**改造前**的形状（独立二进制 + `["run"]`）：这里的
/// 测试只为假看板绑一个 socket、验 RPC 转发，从不拉起进程，`command` 指哪
/// 无所谓；保留旧形状即等于一份真实 legacy 夹具。
fn write_manifest_with_socket(project: &Path) -> PathBuf {
    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(project);
    let manifests = layout.manifests_dir();
    std::fs::create_dir_all(&manifests).unwrap();
    let state_dir = layout.state_dir("superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    let document = serde_json::json!({
        "name": "superpowers-kanban",
        "command": "/nonexistent/superpowers-kanban",
        "args": ["run"],
        "switch_key": "superpowers_kanban",
        "query_socket": "{state_dir}/superpowers-kanban.sock",
    });
    let encoded = serde_json::to_string_pretty(&document).unwrap();
    std::fs::write(manifests.join("superpowers-kanban.json"), &encoded).unwrap();
    let socket = yi_agent_supervisors::manifest::SupervisorManifest::parse(&encoded)
        .expect("our own manifest parses")
        .query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
        .expect("the manifest declares a socket")
        .expect("a short enough socket path");
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    socket
}

/// 起一个 `Control` 客户端，并把 `project` 登记进它的工作区索引。
///
/// 登记必须走 RPC（`workspace/add`）而不是直接改 `WorkspaceIndex`：`mergeRequest`
/// 的门禁读的是 `state.workspaces.list()`，也就是宿主**自己**维护的那份索引。
async fn control_harness_with_project(project: &Path, switch_on: bool) -> Harness {
    let mut h = Harness::with_scope_and_kanban(Scope::Control, switch_on).await;
    initialize(&mut h).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "workspace/add",
            "params": { "path": project },
        })
        .to_string(),
    )
    .await;
    let added = read_response(&mut h, 2).await;
    assert!(
        added.get("error").is_none(),
        "workspace/add failed: {added}"
    );
    h
}

/// `Observe` 不能改卡：三个写方法都必须回 `insufficient_scope`（-32014）。
///
/// 门禁放在方法名分派之后、参数解析之前，所以这条用例连 `project` 都不传：拒绝
/// 的理由必须是权限，而不是「参数不对」。
#[tokio::test(flavor = "multi_thread")]
async fn observe_scope_cannot_merge_or_cancel() {
    let mut h = Harness::with_scope(Scope::Observe).await;
    initialize(&mut h).await;

    for (id, method) in [
        (2u64, "kanban/mergeRequest"),
        (3, "kanban/mergeCancel"),
        (4, "kanban/resumeStale"),
    ] {
        h.send(
            &serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {} })
                .to_string(),
        )
        .await;
        let v = read_response(&mut h, id).await;
        assert_eq!(
            v["error"]["code"], -32014,
            "`{method}` must be refused for scope Observe: {v}"
        );
        assert!(
            v.get("result").is_none(),
            "a refused write must not carry a result: {v}"
        );
    }
    h.shutdown().await;
}

/// 未登记的 `project` 必须在连 socket 之前就被拒：`invalid_params`（-32602）。
///
/// 两个方法各测一遍。这条挡的是「拼错的路径」：如果放行，宿主会去那个不存在
/// 的目录里找清单、再连一个不存在的 socket，用户看到的是「看板服务未运行」——
/// 完全指不到真正的问题（项目名打错了）。所以断言的不只是「报错」，而是
/// **报错码是参数类**，且文案点名了那个项目。
///
/// 第二个项目在同一份 harness 里登记后再问：错误码不再是 -32602（此时它确实
/// 已登记，拒绝来自「该项目尚未启用看板」）。这一步是为了证明前一半的拒绝真的
/// 由「登记与否」触发，而不是被别的门禁顺带挡住。
#[tokio::test(flavor = "multi_thread")]
async fn control_scope_rejects_an_unregistered_project() {
    let mut h = Harness::with_scope_and_kanban(Scope::Control, true).await;
    initialize(&mut h).await;

    // `workspace/add` 存的是 canonical 路径，门禁是逐字比较——所以请求里也必须
    // 用 canonical 路径（桌面拿到的就是 `workspace/list` 里那一份）。
    let unknown_dir = tempfile::tempdir().unwrap();
    let unknown = unknown_dir.path().canonicalize().unwrap();
    for (id, method) in [
        (2u64, "kanban/mergeRequest"),
        (3, "kanban/mergeCancel"),
        (20, "kanban/resumeStale"),
    ] {
        h.send(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": { "project": unknown, "cardId": "c1" },
            })
            .to_string(),
        )
        .await;
        let v = read_response(&mut h, id).await;
        assert_eq!(
            v["error"]["code"], -32602,
            "an unregistered project must be invalid_params for `{method}`: {v}"
        );
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("未知项目"),
            "the error must name the unknown project after `{method}`: {v}"
        );
    }

    let known_dir = tempfile::tempdir().unwrap();
    let known = known_dir.path().canonicalize().unwrap();
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "workspace/add",
            "params": { "path": known },
        })
        .to_string(),
    )
    .await;
    let added = read_response(&mut h, 4).await;
    assert!(
        added.get("error").is_none(),
        "workspace/add failed: {added}"
    );
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "kanban/mergeRequest",
            "params": { "project": known, "cardId": "c1" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 5).await;
    assert_ne!(
        v["error"]["code"], -32602,
        "a registered project must not be refused by the workspace gate: {v}"
    );
    let message = v["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("尚未启用看板"),
        "the refusal must now come from the missing board: {v}"
    );

    h.shutdown().await;
}

/// 完整的 RPC 分派：`kanban/mergeRequest` 必须把 `merge_request` 送到看板。
///
/// 断言四件事，每一件单独坏了都会让用户的「合并」按钮失效：
/// 1. 帧的 `method` 是看板侧的 `merge_request`（不是 RPC 名）；
/// 2. 参数只有 `card_id`，值是用户点的那张卡；
/// 3. 应答原样回到调用方（宿主不解释、不改写）；
/// 4. 走的是**清单声明的那个 socket**——`FakeBoard` 只 bind 那一个。
#[tokio::test(flavor = "multi_thread")]
async fn merge_request_forwards_merge_request_and_relays_the_answer() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"status":"queued","position":1}}"#,
    );

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/mergeRequest",
            "params": { "project": project_dir, "cardId": "card-7" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;

    let frame = board.received();
    assert_eq!(
        frame["method"], "merge_request",
        "the RPC name must be translated to the board's method: {frame}"
    );
    assert_eq!(
        frame["params"],
        serde_json::json!({ "card_id": "card-7" }),
        "the board must receive exactly the card id, under the board's own key: {frame}"
    );
    assert_eq!(
        frame["type"], "plugin.query",
        "unexpected frame shape: {frame}"
    );

    assert!(v.get("error").is_none(), "the merge must succeed: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "status": "queued", "position": 1 }),
        "the board's answer must be relayed verbatim: {v}"
    );
    h.shutdown().await;
}

/// 同上，`kanban/mergeCancel` → `merge_cancel`。
///
/// 分开测是因为两个方法名是两条独立的映射：写错一条只会让**那一个**按钮表现
/// 为「未知方法」，另一条仍然正常。
#[tokio::test(flavor = "multi_thread")]
async fn merge_cancel_forwards_merge_cancel_and_relays_the_answer() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"status":"cancelled"}}"#,
    );

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/mergeCancel",
            "params": { "project": project_dir, "cardId": "card-9" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;

    let frame = board.received();
    assert_eq!(
        frame["method"], "merge_cancel",
        "the RPC name must be translated to the board's method: {frame}"
    );
    assert_eq!(
        frame["params"],
        serde_json::json!({ "card_id": "card-9" }),
        "the board must receive exactly the card id, under the board's own key: {frame}"
    );

    assert!(v.get("error").is_none(), "the cancel must succeed: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "status": "cancelled" }),
        "the board's answer must be relayed verbatim: {v}"
    );
    h.shutdown().await;
}

/// 同上，`kanban/mergePrioritize` → `merge_prioritize`。
///
/// 与 `merge_cancel` 分开测，因为它是第三条独立的映射：写错只会让「插队（优先
/// 合并）」这一个动作表现为「未知方法」。
#[tokio::test(flavor = "multi_thread")]
async fn merge_prioritize_forwards_merge_prioritize_and_relays_the_answer() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"status":"prioritized","position":0}}"#,
    );

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/mergePrioritize",
            "params": { "project": project_dir, "cardId": "card-11" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;

    let frame = board.received();
    assert_eq!(
        frame["method"], "merge_prioritize",
        "the RPC name must be translated to the board's method: {frame}"
    );
    assert_eq!(
        frame["params"],
        serde_json::json!({ "card_id": "card-11" }),
        "the board must receive exactly the card id, under the board's own key: {frame}"
    );

    assert!(v.get("error").is_none(), "the prioritize must succeed: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "status": "prioritized", "position": 0 }),
        "the board's answer must be relayed verbatim: {v}"
    );
    h.shutdown().await;
}

/// 完整的 RPC 分派：`kanban/resumeStale` 必须把 `resume_stale` 送到看板。
///
/// 断言四件事，每一件单独坏了都会让「恢复并继续」按钮失效：
/// 1. 帧的 `method` 是看板侧的 `resume_stale`（不是 RPC 名）；
/// 2. 参数只有 `card_id`，值是用户点的那张卡；
/// 3. 应答原样回到调用方（宿主不解释、不改写）；
/// 4. 走的是**清单声明的那个 socket**——`FakeBoard` 只 bind 那一个。
#[tokio::test(flavor = "multi_thread")]
async fn kanban_resume_stale_relays_resume_stale_over_socket() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"status":"queued"}}"#,
    );

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/resumeStale",
            "params": { "project": project_dir, "cardId": "card-3" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;

    let frame = board.received();
    assert_eq!(
        frame["method"], "resume_stale",
        "the RPC name must be translated to the board's method: {frame}"
    );
    assert_eq!(
        frame["params"],
        serde_json::json!({ "card_id": "card-3" }),
        "the board must receive exactly the card id, under the board's own key: {frame}"
    );
    assert_eq!(
        frame["type"], "plugin.query",
        "unexpected frame shape: {frame}"
    );

    assert!(v.get("error").is_none(), "the resume must succeed: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "status": "queued" }),
        "the board's answer must be relayed verbatim: {v}"
    );
    h.shutdown().await;
}

/// 完整的 RPC 分派：`kanban/mergeRecover` 必须把 `merge_recover` 送到看板，
/// 且带上 `target_state`（有就给、没有就整条不写）。
///
/// 「没有就整条不写」是这条用例的重点：看板要靠 **字段缺失** 区分「调用方没给
/// 结论」（卡仍 Running 时必须拒绝）与「给了个空值」。若这里写成 `null`，
/// 那张仍在跑的卡就会被当成「人已经决定过了」。
#[tokio::test(flavor = "multi_thread")]
async fn merge_recover_forwards_merge_recover_with_and_without_a_target_state() {
    // 有 targetState：原样送 `target_state`。
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"status":"recovered","card_id":"card-1","action_id":"act-1","card_state":"done"}}"#,
    );
    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/mergeRecover",
            "params": {
                "project": project_dir,
                "cardId": "card-1",
                "actionId": "act-1",
                "targetState": "done",
            },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;
    let frame = board.received();
    assert_eq!(
        frame["method"], "merge_recover",
        "the RPC name must be translated to the board's method: {frame}"
    );
    assert_eq!(
        frame["params"],
        serde_json::json!({
            "card_id": "card-1",
            "action_id": "act-1",
            "target_state": "done",
        }),
        "the board must receive snake_case params: {frame}"
    );
    assert!(v.get("error").is_none(), "the recovery must succeed: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({
            "status": "recovered",
            "card_id": "card-1",
            "action_id": "act-1",
            "card_state": "done",
        }),
        "the board's answer must be relayed verbatim: {v}"
    );
    h.shutdown().await;

    // 无 targetState：`target_state` 必须完全不出现。
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"status":"recovered","card_id":"card-2","action_id":"act-2","card_state":null}}"#,
    );
    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/mergeRecover",
            "params": { "project": project_dir, "cardId": "card-2", "actionId": "act-2" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;
    let frame = board.received();
    assert_eq!(
        frame["params"],
        serde_json::json!({ "card_id": "card-2", "action_id": "act-2" }),
        "an absent targetState must not be forwarded as null: {frame}"
    );
    let params = frame["params"].as_object().expect("params is an object");
    assert!(
        !params.contains_key("target_state"),
        "an absent targetState must leave the key out entirely: {frame}"
    );
    assert!(v.get("error").is_none(), "the recovery must succeed: {v}");
    h.shutdown().await;
}

/// `kanban/mergeRecover` 的参数与项目门禁：缺一项、给了非法 `targetState`、
/// 或项目没登记，都必须在**碰 socket 之前**拒绝。
///
/// 不做「先连上再让看板报错」：一个写操作不该为一次注定被拒的调用去探测进程。
#[tokio::test(flavor = "multi_thread")]
async fn merge_recover_refuses_bad_params_and_unknown_projects_before_connecting() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let socket = write_manifest_with_socket(&project_dir);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut h = control_harness_with_project(&project_dir, true).await;
    let cases = [
        (
            10u64,
            serde_json::json!({ "cardId": "c1", "actionId": "a1" }),
            "`project` is required",
        ),
        (
            11,
            serde_json::json!({ "project": project_dir, "actionId": "a1" }),
            "`cardId` is required",
        ),
        (
            12,
            serde_json::json!({ "project": project_dir, "cardId": "c1" }),
            "`actionId` is required",
        ),
        (
            13,
            serde_json::json!({ "project": project_dir, "cardId": "   ", "actionId": "a1" }),
            "`cardId` is required",
        ),
    ];
    for (id, params, expected) in cases {
        h.send(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "kanban/mergeRecover",
                "params": params,
            })
            .to_string(),
        )
        .await;
        let v = read_response(&mut h, id).await;
        assert_eq!(
            v["error"]["code"], -32602,
            "missing fields must be invalid_params (id {id}): {v}"
        );
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(expected),
            "the error must explain what is missing (id {id}): {v}"
        );
    }

    // 非法 targetState：只接受 done / needs_you。
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "kanban/mergeRecover",
            "params": {
                "project": project_dir, "cardId": "c1", "actionId": "a1",
                "targetState": "awaiting_merge",
            },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 20).await;
    assert_eq!(v["error"]["code"], -32602, "{v}");
    let message = v["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("done") && message.contains("needs_you"),
        "the error must name both valid targets: {v}"
    );

    // 未登记项目：拒绝，且错误里点名它。
    let unknown_dir = tempfile::tempdir().unwrap();
    let unknown = unknown_dir.path().canonicalize().unwrap();
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "kanban/mergeRecover",
            "params": { "project": unknown, "cardId": "c1", "actionId": "a1" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 21).await;
    assert_eq!(v["error"]["code"], -32602, "{v}");
    let message = v["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("未知项目"), "{v}");

    // 以上每一步都必须在连 socket 之前被拒。
    assert!(
        listener.accept().is_err(),
        "a rejected request must never touch the board socket"
    );

    h.shutdown().await;
}

/// 开关关着时这两个方法必须直接拒绝，**根本不连 socket**。
///
/// 用非阻塞 `accept` 证明没有连接挂上来：一次「不该发生的写操作」连探测都不该
/// 有——它会把一次可能卡 3 秒的同步读写放进按钮的响应路径。所以这里不用
/// `FakeBoard`（它会 accept 一条连接），而是自己 bind 一个只观察的 socket。
#[tokio::test(flavor = "multi_thread")]
async fn merge_is_refused_without_touching_the_socket_when_the_switch_is_off() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let socket = write_manifest_with_socket(&project_dir);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut h = control_harness_with_project(&project_dir, false).await;
    for (id, method) in [
        (3u64, "kanban/mergeRequest"),
        (4, "kanban/mergeCancel"),
        (5, "kanban/resumeStale"),
    ] {
        h.send(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": { "project": project_dir, "cardId": "card-1" },
            })
            .to_string(),
        )
        .await;
        let v = read_response(&mut h, id).await;
        assert_eq!(
            v["error"]["code"], -32603,
            "a disabled switch must refuse `{method}`: {v}"
        );
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("开关已关闭"),
            "the error must say the switch is off for `{method}`: {v}"
        );
    }
    assert!(
        listener.accept().is_err(),
        "a disabled switch must not touch the socket"
    );
    h.shutdown().await;
}

/// 开关是**每请求现读**的，不是装配时的快照：同一条连接上先关后开即可证明。
/// 这条挡的是一类很容易犯的错——把开关在装配时算成一个 `bool` 传下来，于是用户
/// 在设置里拨完之后必须重启 sidecar。用户看不到「为什么我开了还是不生效」。
#[tokio::test(flavor = "multi_thread")]
async fn the_switch_is_read_per_request() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let socket = write_manifest_with_socket(&project_dir);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut h = control_harness_with_project(&project_dir, false).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/mergeRequest",
            "params": { "project": project_dir, "cardId": "card-1" },
        })
        .to_string(),
    )
    .await;
    let refused = read_response(&mut h, 3).await;
    assert_eq!(
        refused["error"]["code"], -32603,
        "the switch starts off in this harness: {refused}"
    );

    // 拨开，**不**重建连接。
    h.kanban_switch
        .store(true, std::sync::atomic::Ordering::SeqCst);
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "kanban/mergeRequest",
            "params": { "project": project_dir, "cardId": "card-1" },
        })
        .to_string(),
    )
    .await;
    let after = read_response(&mut h, 4).await;
    let message = after["error"]["message"].as_str().unwrap_or_default();
    assert!(
        !message.contains("开关已关闭"),
        "the gate must be re-read per request, not snapshotted at assembly: {after}"
    );
    h.shutdown().await;
}

/// 看板转正的核心交付：**release 构建、不注入开发闸门**时，`kanban/add` 与
/// `kanban/remove` 必须真的被分派，而不是回 `method_not_found`。
///
/// 这条钉住 task 4 之前的门控：那两个臂当时都以
/// `yi_agent_flags::build_kind() != "dev"` 拒绝并回 `method_not_found`（-32601，
/// 在参数校验**之前**）。lib 测试从不注入 build info，`build_kind()` 恒为
/// `"release"`——门控若被误加回来，任何走生产判定的 RPC 用例都会看见 -32601。
///
/// 判别式刻意选「缺 `project` 就回 -32602」而不是真的装一个项目：两臂的
/// `project` 校验排在旧门控的位置之后，而它会回答 -32602 这一点正是「越过了
/// 构建闸门」的证据；再往下一句就是 `workspaces.list()` 与
/// `resolve_kanban_binary()`，走到那里会真的去装配/起 daemon（实测 `setsid`
/// 留下游离进程）。所以本用例到 -32602 为止：证明方法存在、越过了闸门，零副作用。
#[tokio::test(flavor = "multi_thread")]
async fn kanban_add_and_remove_dispatch_past_the_build_gate_in_a_release_build() {
    // 不注入 `kanban_gate`：走生产判定。也不注入 build info：`build_kind()`
    // 仍是 `"release"`，正是这条用例要压的构建。
    let mut h = Harness::with_scope(Scope::Control).await;
    initialize(&mut h).await;

    for (id, method) in [(2u64, "kanban/add"), (3, "kanban/remove")] {
        h.send(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                // 空参数：门控之后的第一道校验就是缺 `project`，因此本用例
                // 永远走不到「真的装配/移除看板」那一步。
                "params": {},
            })
            .to_string(),
        )
        .await;
        let v = read_response(&mut h, id).await;
        let error = v
            .get("error")
            .unwrap_or_else(|| panic!("`{method}` must answer a params error, got {v}"));
        assert_ne!(
            error["code"], -32601,
            "`{method}` must not be behind a dev-only build gate any more: {v}"
        );
        assert_eq!(
            error["code"], -32602,
            "`{method}` must reach its own parameter check (invalid_params) in a \
             release build, not refuse on a gate: {v}"
        );
        let message = error["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("`project` is required"),
            "`{method}` must reach the project-required check, got: {v}"
        );
    }
    h.shutdown().await;
}

// ---------------------------------------------------------------------------
// `kanban/setDeps`：卡片依赖的透传。
//
// 宿主不判断依赖合不合法（成环、自依赖、卡片是否还 queued），那些都在看板侧；
// 这里要钉住的是**接线**：权限门禁、参数形状、已登记项目校验，以及最终送到
// 看板 socket 上的「方法名 + 参数形状」。
// ---------------------------------------------------------------------------

/// `Observe` 不能改依赖：必须回 `insufficient_scope`（-32014）。
///
/// 门禁在参数解析之前，所以这里连 `project` 都不传——拒绝理由必须是权限，
/// 而不是「参数不对」。
#[tokio::test(flavor = "multi_thread")]
async fn observe_scope_cannot_set_dependencies() {
    let mut h = Harness::with_scope(Scope::Observe).await;
    initialize(&mut h).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "kanban/setDeps", "params": {},
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["error"]["code"], -32014,
        "`kanban/setDeps` must be refused for scope Observe: {v}"
    );
    assert!(
        v.get("result").is_none(),
        "a refused write must not carry a result: {v}"
    );
    h.shutdown().await;
}

/// 参数形状错误与未登记项目都必须在连 socket 之前被拒（-32602）。
///
/// 用只观察的 socket 证明「一个字节都没发出去」：拒绝的写操作不该为一次注定
/// 失败的调用去探测进程。
#[tokio::test(flavor = "multi_thread")]
async fn set_deps_refuses_bad_params_and_unknown_projects_before_connecting() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let socket = write_manifest_with_socket(&project_dir);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut h = control_harness_with_project(&project_dir, true).await;
    let cases = [
        (
            10u64,
            serde_json::json!({ "card_id": "c1", "depends_on": [] }),
            "`project` is required",
        ),
        (
            11,
            serde_json::json!({ "project": project_dir, "depends_on": [] }),
            "`card_id` is required",
        ),
        (
            12,
            serde_json::json!({ "project": project_dir, "card_id": "   ", "depends_on": [] }),
            "`card_id` is required",
        ),
        (
            13,
            serde_json::json!({ "project": project_dir, "card_id": "c1" }),
            "depends_on",
        ),
        (
            14,
            serde_json::json!({
                "project": project_dir, "card_id": "c1", "depends_on": "a",
            }),
            "depends_on",
        ),
        (
            15,
            serde_json::json!({
                "project": project_dir, "card_id": "c1", "depends_on": ["a", 2],
            }),
            "depends_on",
        ),
    ];
    for (id, params, expected) in cases {
        h.send(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "kanban/setDeps", "params": params,
            })
            .to_string(),
        )
        .await;
        let v = read_response(&mut h, id).await;
        assert_eq!(
            v["error"]["code"], -32602,
            "malformed params must be invalid_params (id {id}): {v}"
        );
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(expected),
            "the error must explain what is wrong (id {id}): {v}"
        );
    }

    // 未登记项目：拒绝，且错误里点名它。
    let unknown_dir = tempfile::tempdir().unwrap();
    let unknown = unknown_dir.path().canonicalize().unwrap();
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 21, "method": "kanban/setDeps",
            "params": { "project": unknown, "card_id": "c1", "depends_on": [] },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 21).await;
    assert_eq!(v["error"]["code"], -32602, "{v}");
    let message = v["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("未知项目"), "{v}");

    assert!(
        listener.accept().is_err(),
        "a rejected request must never touch the board socket"
    );
    h.shutdown().await;
}

/// 完整的 RPC 分派：`kanban/setDeps` 必须把 `card.deps` 送到看板，参数键是
/// 看板自己的 `id`（不是 `card_id`），应答原样回去。
///
/// 这条是整个任务的接线点：方法名翻译错了，桌面端「添加前置依赖」永远报
/// 未知方法；参数键写错了，看板侧只会说缺 `id`。
#[tokio::test(flavor = "multi_thread")]
async fn set_deps_forwards_card_deps_and_relays_the_answer() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"id":"card-7","depends_on":["card-1","card-2"]}}"#,
    );

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/setDeps",
            "params": {
                "project": project_dir,
                "card_id": "card-7",
                "depends_on": ["card-1", "card-2"],
            },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;

    let frame = board.received();
    assert_eq!(
        frame["method"], "card.deps",
        "the RPC name must be translated to the board's method: {frame}"
    );
    assert_eq!(
        frame["params"],
        serde_json::json!({ "id": "card-7", "depends_on": ["card-1", "card-2"] }),
        "the board must receive `id` (not `card_id`) plus the whole list: {frame}"
    );
    assert_eq!(
        frame["type"], "plugin.query",
        "unexpected frame shape: {frame}"
    );

    assert!(v.get("error").is_none(), "setting deps must succeed: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "id": "card-7", "depends_on": ["card-1", "card-2"] }),
        "the board's answer must be relayed verbatim: {v}"
    );
    h.shutdown().await;
}

/// 空列表是合法的「清空依赖」，必须照样转发，不能被当成缺参数。
#[tokio::test(flavor = "multi_thread")]
async fn set_deps_forwards_an_empty_list_as_clear() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"id":"card-7","depends_on":[]}}"#,
    );

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/setDeps",
            "params": { "project": project_dir, "card_id": "card-7", "depends_on": [] },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;

    let frame = board.received();
    assert_eq!(
        frame["params"],
        serde_json::json!({ "id": "card-7", "depends_on": [] }),
        "an empty list means `clear`, not `missing`: {frame}"
    );
    assert!(v.get("error").is_none(), "{v}");
    h.shutdown().await;
}

// ---------------------------------------------------------------------------
// `kanban/cancelCard`：取消卡片并尽力中止关联执行会话。
//
// 宿主做两件事：把 `cancel_card` 转发给看板（拿回 `{status, thread_id}`），
// 若卡片已 `cancelled` 且带 `thread_id`，再尽力中断该会话的活跃 turn。
// 中断侧的任何失败都不得把已落盘的取消变成 RPC 错误。
// ---------------------------------------------------------------------------

/// `Observe` 不能取消卡片：`insufficient_scope`（-32014），且不传参数——
/// 拒绝理由必须是权限而不是参数。
#[tokio::test(flavor = "multi_thread")]
async fn observe_scope_cannot_cancel_a_card() {
    let mut h = Harness::with_scope(Scope::Observe).await;
    initialize(&mut h).await;

    h.send(
        &serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "kanban/cancelCard", "params": {} })
            .to_string(),
    )
    .await;
    let v = read_response(&mut h, 2).await;
    assert_eq!(
        v["error"]["code"], -32014,
        "`kanban/cancelCard` must be refused for scope Observe: {v}"
    );
    assert!(
        v.get("result").is_none(),
        "a refused write must not carry a result: {v}"
    );
    h.shutdown().await;
}

/// 未登记项目与坏参数都在连 socket 之前被拒（-32602）。
#[tokio::test(flavor = "multi_thread")]
async fn cancel_card_refuses_bad_params_and_unknown_projects_before_connecting() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let socket = write_manifest_with_socket(&project_dir);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut h = control_harness_with_project(&project_dir, true).await;
    for (id, params, expected) in [
        (
            10u64,
            serde_json::json!({ "cardId": "c1" }),
            "`project` is required",
        ),
        (
            11,
            serde_json::json!({ "project": project_dir }),
            "`cardId` is required",
        ),
    ] {
        h.send(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "kanban/cancelCard", "params": params,
            })
            .to_string(),
        )
        .await;
        let v = read_response(&mut h, id).await;
        assert_eq!(v["error"]["code"], -32602, "id {id}: {v}");
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(expected), "id {id}: {v}");
    }

    let unknown_dir = tempfile::tempdir().unwrap();
    let unknown = unknown_dir.path().canonicalize().unwrap();
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 21, "method": "kanban/cancelCard",
            "params": { "project": unknown, "cardId": "c1" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 21).await;
    assert_eq!(v["error"]["code"], -32602, "{v}");
    let message = v["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("未知项目"), "{v}");

    assert!(
        listener.accept().is_err(),
        "a rejected request must never touch the board socket"
    );
    h.shutdown().await;
}

/// 看板回 `cancelled` + `thread_id: null`：原样转成
/// `{status: "cancelled", sessionInterrupted: false}`，并证明转发的方法名与
/// 参数键是看板侧的 `cancel_card` / `card_id`。
#[tokio::test(flavor = "multi_thread")]
async fn cancel_card_forwards_and_reports_no_session_when_thread_id_is_null() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let board = FakeBoard::serve(
        &project_dir,
        br#"{"type":"plugin.result","value":{"status":"cancelled","thread_id":null}}"#,
    );

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/cancelCard",
            "params": { "project": project_dir, "cardId": "card-7" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;

    let frame = board.received();
    assert_eq!(
        frame["method"], "cancel_card",
        "the RPC name must be translated to the board's method: {frame}"
    );
    assert_eq!(
        frame["params"],
        serde_json::json!({ "card_id": "card-7" }),
        "the board must receive exactly the card id under its own key: {frame}"
    );
    assert!(v.get("error").is_none(), "cancel must succeed: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "status": "cancelled", "sessionInterrupted": false }),
        "no thread means nothing was interrupted: {v}"
    );
    h.shutdown().await;
}

/// 看板回 `denied`：原样透传（含 `reason`），绝不改写、也不动任何会话。
#[tokio::test(flavor = "multi_thread")]
async fn cancel_card_relays_denied_verbatim() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let reply = serde_json::json!({
        "type": "plugin.result",
        "value": { "status": "denied", "reason": "卡片正在合并，不能取消" },
    })
    .to_string();
    let board = FakeBoard::serve_with_reply(&project_dir, reply.into_bytes());

    let mut h = control_harness_with_project(&project_dir, true).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/cancelCard",
            "params": { "project": project_dir, "cardId": "card-7" },
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 3).await;
    let _ = board.received();

    assert!(v.get("error").is_none(), "{v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "status": "denied", "reason": "卡片正在合并，不能取消" }),
        "a denied answer must be relayed verbatim: {v}"
    );
    h.shutdown().await;
}

/// 有活跃会话时：看板回 `cancelled` + 该会话的 thread_id，RPC 在**返回之前**
/// 已把中断送进 driver 通道，应答带 `sessionInterrupted: true`。
///
/// 端到端压住三点：`thread_id` 真的被拿来查内存会话表、`active_turn_id` 真的
/// 被投进 `interrupt_tx`、以及「中断发生在应答之前」（不是 fire-and-forget）。
/// provider 永远挂起，所以活跃 turn 在被中断前不会自己结束。
#[tokio::test(flavor = "multi_thread")]
async fn cancel_card_interrupts_the_active_session_attached_to_the_card() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();

    // 先起 harness、建好项目里的 thread，拿到真实 thread_id；再看板才能回它。
    let mut h = control_harness_with_project(&project_dir, true).await;
    let tid = rpc(&mut h, 20, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .expect("thread/start must return a thread_id")
        .to_string();

    h.send(
        &format!(
            r#"{{"jsonrpc":"2.0","id":21,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"hi"}}]}}}}"#
        ),
    )
    .await;
    // 等 `turn/started`：它只在 `active_turn_id` 占位之后才发。
    let started = h
        .read_matching(256, |v| {
            v.get("method").and_then(|m| m.as_str()) == Some("turn/started")
        })
        .await;
    assert_eq!(started["params"]["thread_id"], tid);

    let reply = serde_json::json!({
        "type": "plugin.result",
        "value": { "status": "cancelled", "thread_id": tid },
    });
    let board = FakeBoard::serve_with_reply(&project_dir, reply.to_string().into_bytes());

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "kanban/cancelCard",
            "params": { "project": project_dir, "cardId": "card-7" },
        })
        .to_string(),
    )
    .await;
    // 用 `read_matching_keep` 而不是 `read_response`：handler 先 `try_send` 投
    // 中断、再写 id 22 的应答，所以 `turn/completed` 可能先到；`read_response`
    // 会把先到的通知丢掉，后面就永远等不到它。
    let v = h
        .read_matching_keep(256, |v| v.get("id") == Some(&serde_json::json!(22)))
        .await;
    let _ = board.received();

    assert!(v.get("error").is_none(), "{v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "status": "cancelled", "sessionInterrupted": true }),
        "an active turn must be reported as interrupted: {v}"
    );

    // 中断确实送到 driver：该轮以 `interrupted` 收尾。
    let completed = read_notification(&mut h, "turn/completed").await;
    assert_eq!(
        completed["params"]["status"], "interrupted",
        "the active turn must have been interrupted by the cancel RPC: {completed}"
    );

    // 消掉挂起的 turn/start 应答（id 21），让 harness 干净收尾。
    let _ = read_response(&mut h, 21).await;
    h.shutdown().await;
}

/// `kanban/add` 必须把项目写进 `resident-daemons.json`，否则宿主驱动循环
/// （以 `resident::list` 为唯一轮询源）永远不会向它发 `driver/next`，卡片
/// 永久卡在 `queued`。`kanban/remove` 必须对称释放这条登记。
///
/// 走真实 RPC 臂：装配（`install_project`）、常驻登记、释放全在同一条路径上。
/// Harness 注入的是「唤醒即报错」钩子，因此不 spawn 任何进程；`kanban/add`
/// 仍应返回 `ok: true`（装配与登记已成，唤醒失败只记 warn）。
#[tokio::test(flavor = "multi_thread")]
async fn kanban_add_registers_resident_and_kanban_remove_releases_it() {
    let project = tempfile::tempdir().unwrap();
    let project_dir = project.path().canonicalize().unwrap();
    let project_str = project_dir.to_string_lossy().to_string();

    let mut h = control_harness_with_project(&project_dir, true).await;

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "kanban/add",
            "params": { "project": project_str },
        })
        .to_string(),
    )
    .await;
    let added = read_response(&mut h, 2).await;
    assert!(
        added.get("error").is_none(),
        "kanban/add must succeed: {added}"
    );
    assert_eq!(added["result"], serde_json::json!({ "ok": true }));

    let key = crate::rpc::kanban::resident_key(&project_dir);
    let entries = yi_agent_store::resident::entries(h.resident_dir.path());
    let entry = entries
        .iter()
        .find(|entry| entry.project == key)
        .unwrap_or_else(|| {
            panic!("kanban/add must register the project in resident-daemons.json, got {entries:?}")
        });
    assert!(
        entry
            .required_by
            .iter()
            .any(|req| req == crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER),
        "required_by must contain `superpowers-kanban`: {entry:?}"
    );

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "kanban/remove",
            "params": { "project": project_str },
        })
        .to_string(),
    )
    .await;
    let removed = read_response(&mut h, 3).await;
    assert!(
        removed.get("error").is_none(),
        "kanban/remove must succeed: {removed}"
    );
    assert_eq!(removed["result"], serde_json::json!({ "ok": true }));
    assert!(
        !yi_agent_store::resident::list(h.resident_dir.path()).contains(&key),
        "kanban/remove must release the resident registration"
    );

    h.shutdown().await;
}
