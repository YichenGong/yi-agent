use super::*;

/// 组长私有的记忆工具只给组长:普通会话一个都看不到。
///
/// 负臂是本测试的重点。只断言「组长看得到」会漏掉最危险的接法——把判定写成
/// 「有 meta 就是组长」或干脆无条件注册;那样组长那条断言照样绿,而每个普通
/// 会话都悄悄拿到了写项目账本的权限。故这里同时钉:
/// ① 落过盘但 `role: None` 的会话看不到;② 从未落过盘的会话也看不到;
/// ③ 负臂会话的工具集非空(`ask_lead` 还在),证明「看不到」不是 registry 整体空掉。
///
/// 判定只看落盘的 `ThreadMeta.role`(唯一权威):测试里的正臂就走生产的
/// `ensure_lead_meta` 造 meta,不手搓一个「像组长」的形状。
#[test]
fn only_the_lead_sees_the_memory_tools() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    // `build_runtime_tooling` 取的是 `root.handle()?.workspace_root`,而工具的
    // `project_root` 取 `cfg.workdir`(= thread cwd)。本测试里 thread cwd 就是
    // 仓库顶层,故二者重合(这也是把 store 根绑错也照样绿的原因——分歧情形由
    // `a_lead_in_a_repo_subdirectory_sees_the_memory_tools` 覆盖)。
    // 注意形态:workspace_root 是 cwd 的 **canonical** 形态(macOS 上
    // `/var` → `/private/var`),与项目根是同一个目录,不是另一个路径。
    let project_root = repo.path().canonicalize().expect("repo path canonicalizes");
    assert_eq!(
        attached.workspace_root, project_root,
        "the thread's workspace root must be the project root"
    );
    // 两种拼写必须指向同一份 store:生产里 thread 的 cwd 走的是
    // `resolve_thread_cwd` 的**非 canonical**(显式 cwd 才 canonicalize),
    // 而 workspace_root 是 canonical 的。若二者不是同一个目录,下面「用
    // cfg.workdir 建 store、也用 cfg.workdir 建 meta」就会各写各的,
    // 判定便永远读不到 role——本断言先把这个前提钉死。
    assert_eq!(
        std::fs::canonicalize(cfg.workdir.as_path()).expect("workdir canonicalizes"),
        attached.workspace_root,
        "cfg.workdir and the attached workspace root must be the same directory"
    );

    // 组装 store 时用生产那种拼写(`cfg.workdir`,即 `cwd`,非 canonical),
    // 装配里读 role 的 store 现在也取 `cfg.workdir`,两侧同源。而
    // `workspace_root` 是 canonical 形态,故上面那条断言仍把「两种拼写指向
    // 同一个物理目录」钉死:若二者不是同一目录,本测试会读不到自己写的
    // meta,「组长看到工具」的断言就永远不会绿。
    let store = crate::thread_store::ThreadStore::new(&cfg.workdir);
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: "thread-plain".to_string(),
            cwd: cfg.workdir.to_string_lossy().to_string(),
            model: "test-model".to_string(),
            created_at: 1,
            updated_at: 1,
            title: Some("组长".to_string()), // 标题写着「组长」也不许算组长
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            role: None,
            tag: None,
            extra_roots: Vec::new(),
        })
        .expect("a plain meta must persist");
    // 正臂走生产的组长落盘路径,而不是手搓一个 role 字段。
    let (lead, _created) = crate::lead::ensure_lead_meta(&store, &project_root).expect("lead meta");
    assert_eq!(
        lead.role.as_deref(),
        Some(crate::thread_store::LEAD_ROLE),
        "the production lead path must persist the role"
    );

    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    let build = |thread_id: &str| {
        build_runtime_tooling(
            &cfg,
            &root,
            thread_id,
            yi_agent_core::autonomy::YoloSwitch::new(false),
            test_theme(),
            &crate::server::SessionAssembleContext::default(),
            "proj-test".to_string(),
            crate::lead::LeadInbox::new(),
            crate::lead::LeadActionInbox::new(),
            &crate::test_support::empty_workspace_index(),
            // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
            // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
            Some(&crate::feature_gates::constant(true)),
            Vec::new(),
            crate::peer_messaging::PeerInbox::new(),
            None,
            None,
            None, /* peer_relay: 这些夹具不接桌面端中继 */
        )
        .expect("tooling")
    };

    let lead_names = build(&lead.thread_id).registry.names();
    assert!(
        lead_names.contains(&"lead_remember".to_string()),
        "the lead must see lead_remember, got {lead_names:?}"
    );
    assert!(
        lead_names.contains(&"lead_recall".to_string()),
        "the lead must see lead_recall, got {lead_names:?}"
    );

    // 负臂:落过盘的普通会话,以及从未落过盘的会话。
    for plain in ["thread-plain", "thread-never-persisted"] {
        let names = build(plain).registry.names();
        assert!(
            !names.contains(&"lead_remember".to_string()),
            "{plain} is not the lead and must not see lead_remember, got {names:?}"
        );
        assert!(
            !names.contains(&"lead_recall".to_string()),
            "{plain} is not the lead and must not see lead_recall, got {names:?}"
        );
        // 非空 witnesses:「看不到」必须是真的缺席,而不是整个 registry 空掉。
        assert!(
            names.contains(&"ask_lead".to_string()),
            "{plain} still gets the shared tools, got {names:?}"
        );
    }

    // `project_root` 绑定必须是真的项目根:跑一次工具,账本要落在
    // `<项目根>/.yi-agent/lead_memory/memory.md`。名字对了但路径绑错
    // (例如绑到 `.yi-agent/threads/..`)会在这里露出来。
    let lead_tooling = build(&lead.thread_id);
    let remember = lead_tooling
        .registry
        .get("lead_remember")
        .expect("the lead's registry must hold lead_remember");
    let block_on = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let out = block_on.block_on(remember.call(serde_json::json!({ "text": "项目根绑定检查" })));
    assert!(!out.is_error, "lead_remember must succeed: {out:?}");
    assert!(
        crate::lead_memory::memory_path(&project_root).exists(),
        "the ledger must land under the project root, not somewhere else"
    );
}

#[test]
fn only_the_lead_sees_the_view_tools() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let project_root = repo.path().canonicalize().expect("repo path canonicalizes");

    let store = crate::thread_store::ThreadStore::new(&cfg.workdir);
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: "thread-plain".to_string(),
            cwd: cfg.workdir.to_string_lossy().to_string(),
            model: "test-model".to_string(),
            created_at: 1,
            updated_at: 1,
            title: Some("组长".to_string()), // 标题写着「组长」也不许算组长
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            preserve_thinking: true,
            content_epoch: 0,
            last_item_id: None,
            role: None,
            tag: None,
            avatar: None,
            extra_roots: Vec::new(),
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        })
        .expect("a plain meta must persist");
    // 正臂走生产的组长落盘路径,而不是手搓一个 role 字段。
    let (lead, _created) = crate::lead::ensure_lead_meta(&store, &project_root).expect("lead meta");

    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    let build = |thread_id: &str| {
        build_runtime_tooling(
            &cfg,
            &root,
            thread_id,
            yi_agent_core::autonomy::YoloSwitch::new(false),
            test_theme(),
            &crate::server::SessionAssembleContext::default(),
            "proj-test".to_string(),
            crate::lead::LeadInbox::new(),
            crate::lead::LeadActionInbox::new(),
            &crate::test_support::empty_workspace_index(),
            // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
            // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
            Some(&crate::feature_gates::constant(true)),
            Vec::new(),
            crate::peer_messaging::PeerInbox::new(),
            None,
            None,
            None, /* peer_relay: 这些夹具不接桌面端中继 */
        )
        .expect("tooling")
    };

    let lead_names = build(&lead.thread_id).registry.names();
    assert!(
        lead_names.contains(&"lead_list_threads".to_string()),
        "the lead must see lead_list_threads, got {lead_names:?}"
    );
    assert!(
        lead_names.contains(&"lead_read_thread".to_string()),
        "the lead must see lead_read_thread, got {lead_names:?}"
    );

    // 负臂:落过盘的普通会话,以及从未落过盘的会话。
    for plain in ["thread-plain", "thread-never-persisted"] {
        let names = build(plain).registry.names();
        assert!(
            !names.contains(&"lead_list_threads".to_string()),
            "{plain} is not the lead and must not see lead_list_threads, got {names:?}"
        );
        assert!(
            !names.contains(&"lead_read_thread".to_string()),
            "{plain} is not the lead and must not see lead_read_thread, got {names:?}"
        );
        // 非空 witnesses:「看不到」必须是真的缺席,而不是整个 registry 空掉。
        assert!(
            names.contains(&"ask_lead".to_string()),
            "{plain} still gets the shared tools, got {names:?}"
        );
    }
}

/// 组长的 cwd 落在 git 仓库的**子目录**时,两个记忆工具仍然必须可见。
///
/// 这是上一条测试抓不到的那一格:那里 thread cwd 就是仓库顶层,「读 role 的
/// store 根」与「meta 的落盘处」恰好重合,于是把 store 根绑错成 git toplevel
/// 也照样绿。生产里两者**会**分叉:`attach_project_runtime` 回传的
/// `workspace_root` 是 daemon 的 `git rev-parse --show-toplevel`(root 以
/// `ChildWriteMode::ReadOnly` 就地运行,位置取 `repository_root`),而组长 meta
/// 写在 `<cwd>/.yi-agent/threads`。按 toplevel 去找子目录里的组长,`load` 回
/// `Ok(None)`,真组长便静默丢掉两个工具。
#[test]
fn a_lead_in_a_repo_subdirectory_sees_the_memory_tools() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let subdir = repo.path().join("sub");
    std::fs::create_dir_all(&subdir).expect("the subdirectory must exist");
    // 进程 workdir 仍是仓库顶层(生产的 `cfg.workdir` 是进程级 workdir),
    // 而**本会话的 cwd** 是子目录——分叉就发生在这里。
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    // 这两条断言是本测试有效性的前提:attach 回来的 `workspace_root` 是 git
    // **顶层**,与会话 cwd(子目录)不是同一个目录。若它们不成立,本测试只是又
    // 踩了一遍「两条路径重合」的情形,对「读错 store」毫无分辨力。
    let toplevel = repo.path().canonicalize().expect("repo path canonicalizes");
    assert_eq!(
        attached.workspace_root, toplevel,
        "the attached workspace root must be the git toplevel"
    );
    assert_ne!(
        std::fs::canonicalize(&subdir).expect("the subdirectory canonicalizes"),
        attached.workspace_root,
        "the thread cwd must diverge from the attached workspace root"
    );

    // 组长 meta 落在**子目录**的 store 里,走生产的落盘路径,而不是手搓字段。
    let cwd_store = crate::thread_store::ThreadStore::new(&subdir);
    let (lead, _created) = crate::lead::ensure_lead_meta(&cwd_store, &subdir).expect("lead meta");
    assert_eq!(
        lead.cwd,
        subdir.to_string_lossy().to_string(),
        "the lead's cwd must be the subdirectory, not the toplevel"
    );
    // 分歧路径的见证:按 toplevel 去找,**读不到**这个组长(修复前的读法)。
    // 这条一旦为真,下面的「工具可见」就不可能是靠 toplevel store 侥幸凑出来的。
    assert!(
        !crate::lead_memory::is_lead_thread(
            &crate::thread_store::ThreadStore::new(&toplevel),
            &lead.thread_id
        ),
        "the toplevel store must not hold this lead, otherwise this test would not \
         exercise the divergent path"
    );

    // 与 `attach_delegation` 同形:先把 thread cfg 的 workdir 设成 thread cwd,
    // 再装配。这正是生产里 `cfg.workdir` 与会话 cwd 同源的那一步。
    let mut thread_cfg = cfg.clone();
    thread_cfg.workdir = subdir.clone();
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());
    let tooling = build_runtime_tooling(
        &thread_cfg,
        &root,
        &lead.thread_id,
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-test".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");
    let names = tooling.registry.names();
    assert!(
        names.contains(&"lead_remember".to_string()),
        "a lead whose cwd is a repo subdirectory must still see lead_remember, got {names:?}"
    );
    assert!(
        names.contains(&"lead_recall".to_string()),
        "a lead whose cwd is a repo subdirectory must still see lead_recall, got {names:?}"
    );

    // 账本必须与组长的 meta 落在**同一个** `.yi-agent` 下(即子目录),而不是
    // toplevel:把 `project_root` 留在 toplevel,会让两个不同 project_key 的组长
    // (`<repo>` 与 `<repo>/sub`)共用一份 `lead_memory/memory.md` —— 跨项目串味。
    let remember = tooling
        .registry
        .get("lead_remember")
        .expect("the lead's registry must hold lead_remember");
    let block_on = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let out = block_on.block_on(remember.call(serde_json::json!({ "text": "子目录组长" })));
    assert!(!out.is_error, "lead_remember must succeed: {out:?}");
    assert!(
        crate::lead_memory::memory_path(&subdir).exists(),
        "the ledger must land in the subdirectory's .yi-agent, next to the lead's meta"
    );
    assert!(
        !crate::lead_memory::memory_path(&toplevel).exists(),
        "the ledger must not land at the toplevel: that key belongs to another project"
    );
}

/// `None`（装配方漏传）必须等价于关——失败关闭。
#[test]
fn a_missing_flag_value_registers_no_lead_tools() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let names = tooling_names_for(
        repo.path(),
        runtime.path(),
        "thread-plain",
        repo.path().join(".yi-agent").display().to_string(),
        None,
    );
    assert!(
        !names.iter().any(|n| n.contains("lead")),
        "a missing flag must fail closed: {names:?}"
    );
}

/// 组长开关关掉时，`thread/lead` 必须是「方法不存在」，而不是「存在但拒绝」。
///
/// 前端据此只需看 `build/info` + `flags/list`，不必再判断权限；把错误码换成
/// 「拒绝」会让前端多一条永远走不到的权限分支。
#[tokio::test]
async fn thread_lead_is_method_not_found_when_the_flag_is_off() {
    let mut h = Harness::with_lead_flag(false).await;
    initialize(&mut h).await;
    let response = rpc(&mut h, 2, "thread/lead", json!({})).await;
    assert_eq!(
        response["error"]["code"],
        json!(-32601),
        "a disabled lead must look non-existent, not forbidden: {response}"
    );
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("thread/lead"),
        "the error must name the method so the client can recognize it: {response}"
    );
    h.shutdown().await;
}

/// 开关关掉时**先判开关、后校参数**：传错参数也必须是 `-32601`。
///
/// 顺序反了的话，关掉开关时调用方会收到 `invalid_params`，看起来像自己写错了
/// 参数，而不是「这个能力不存在」。
#[tokio::test]
async fn thread_lead_reports_not_found_before_validating_params_when_off() {
    let mut h = Harness::with_lead_flag(false).await;
    initialize(&mut h).await;
    let response = rpc(&mut h, 2, "thread/lead", json!({ "cwd": 12345 })).await;
    assert_eq!(
        response["error"]["code"],
        json!(-32601),
        "the gate must run before param validation: {response}"
    );
    h.shutdown().await;
}

/// 开关打开时 `thread/lead` 仍然照常工作（门禁没有把它一起挡掉）。
#[tokio::test]
async fn thread_lead_still_works_when_the_flag_is_on() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let response = rpc(
        &mut h,
        2,
        "thread/lead",
        json!({ "cwd": dir.path().display().to_string() }),
    )
    .await;
    assert!(
        response["result"]["thread_id"].is_string(),
        "with the flag on, thread/lead must answer as before: {response}"
    );
    h.shutdown().await;
}

/// 开关关掉时，`thread/listAll` 绝不能**往磁盘上**种组长。
///
/// 这是最容易漏的一条：响应里不带组长条目很容易做到（过滤即可），但
/// `scan_workspace_metas` 会在列举空项目时顺手 `ensure_lead_meta`。副作用一旦
/// 落盘，关掉开关也删不掉，用户会看到一个个空的"组长"冒出来。故这里断言的是
/// **磁盘**，不是响应。
///
/// 直接测纯函数而不走 `thread/listAll`：索引在 `serve` 内部，测试无法注入
/// 一个"空项目"；而种不种组长恰好是这个函数唯一的分支。
#[test]
fn list_all_does_not_seed_a_lead_when_the_flag_is_off() {
    let dir = tempfile::TempDir::new().unwrap();
    let dirs = vec![dir.path().display().to_string()];

    let _ = crate::rpc::thread::scan_workspace_metas_for_test(&dirs, false);
    assert!(
        !has_lead_meta(dir.path()),
        "a disabled flag must not write a lead meta to disk"
    );

    // 正向对照：同一个目录、同一个函数，只把开关打开就必须种出来。
    // 没有这一半的话，上面那条在"函数根本不种组长"时也会通过。
    let _ = crate::rpc::thread::scan_workspace_metas_for_test(&dirs, true);
    assert!(
        has_lead_meta(dir.path()),
        "with the flag on, an empty project must still get its lead"
    );
}

/// `thread/lead` 必须幂等:同一 cwd 反复调用只造一个组长,第二次 `created=false`。
#[tokio::test(flavor = "multi_thread")]
async fn thread_lead_is_idempotent_per_project() {
    let (mut h, _dir) = isolated_lead_harness().await;
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h, 1).await;

    let first = rpc(&mut h, 2, "thread/lead", serde_json::json!({})).await;
    let first_id = first["result"]["thread_id"]
        .as_str()
        .expect("thread/lead must answer with a thread_id")
        .to_string();
    assert_eq!(first["result"]["created"], serde_json::json!(true));

    let second = rpc(&mut h, 3, "thread/lead", serde_json::json!({})).await;
    assert_eq!(second["result"]["thread_id"].as_str().unwrap(), first_id);
    assert_eq!(second["result"]["created"], serde_json::json!(false));

    // 落盘上只有一个组长 meta——「至多一个组长」是落盘事实,不只是返回值口径。
    let leads: Vec<String> = crate::thread_store::ThreadStore::new(_dir.path())
        .list()
        .unwrap()
        .into_iter()
        .filter(|m| m.role.as_deref() == Some(crate::thread_store::LEAD_ROLE))
        .map(|m| m.thread_id)
        .collect();
    assert_eq!(leads, vec![first_id], "exactly one lead meta on disk");

    h.shutdown().await;
}

/// 组长必须出现在 `thread/listAll` 的目录分组里,否则侧栏点不进去。
#[tokio::test(flavor = "multi_thread")]
async fn the_lead_appears_in_list_all() {
    let (mut h, dir) = isolated_lead_harness().await;
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h, 1).await;
    let lead = rpc(&mut h, 2, "thread/lead", serde_json::json!({})).await;
    let lead_id = lead["result"]["thread_id"].as_str().unwrap().to_string();
    // `listAll` 只列举全局目录索引里的目录:把隔离 workdir 加进去,等于
    // 「用户打开过这个项目」。不加的话它根本不在 `groups` 里,与懒创建无关。
    add_workspace(&mut h, 3, &dir.path().to_string_lossy()).await;

    let all = list_all(&mut h).await;
    let found = all["result"]["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|g| g["threads"].as_array().cloned().unwrap_or_default())
        .any(|t| t["thread_id"].as_str() == Some(lead_id.as_str()));
    assert!(found, "lead thread must be listed: {all}");

    h.shutdown().await;
}

/// 投递到组长信箱的消息必须转成组长 thread 的一次输入;组长尚未被打开时
/// 也必须能被拉起(driver 按需建)。
#[tokio::test(flavor = "multi_thread")]
async fn a_delivered_message_reaches_the_lead_thread() {
    let (mut h, _dir) = isolated_lead_harness().await;
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h, 1).await;
    let lead = rpc(&mut h, 2, "thread/lead", serde_json::json!({})).await;
    let lead_id = lead["result"]["thread_id"].as_str().unwrap().to_string();

    // 测试专用入口直接投递,避免依赖真实模型。
    Harness::deliver_lead_message_ok_for_test(&h, _dir.path(), "thread-sender-1", "需要你裁决 X")
        .await;

    // 组长 thread 的**已落盘 item**里必须出现那条消息(以用户消息形式注入)。
    // 断言直接钉在**主存储**上:`ThreadStore::load` 在崩溃残留时也会采纳
    // checkpoint,只看 `load` 的结果无法区分「已 append」与「只写了
    // partial」,而本任务要求的正是那条 append。迁移后主存储是 SQLite,
    // 所以判据改成读库里的 items。
    let appending_store = crate::thread_store::ThreadStore::new(_dir.path());
    let deadline = std::time::Instant::now() + EVENT_WAIT;
    loop {
        let appended = appending_store
            .persisted_item_jsons_for_test(&lead_id)
            .map(|items| {
                items
                    .iter()
                    .any(|it| it.to_string().contains("需要你裁决 X"))
            })
            .unwrap_or(false);
        // `_dir` 持有隔离 workdir;它就在本测试的栈上,直接复用它。
        let store = crate::thread_store::ThreadStore::new(_dir.path());
        let loaded = store.load(&lead_id).ok().flatten().is_some_and(|loaded| {
            loaded.messages.iter().any(|m| {
                m.content.iter().any(|b| match b {
                    yi_agent_core::ContentBlock::Text(t) => t.contains("需要你裁决 X"),
                    _ => false,
                })
            })
        });
        if appended && loaded {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!(
                "the delivered message never reached the lead thread (appended={appended}, loaded={loaded})"
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // 组长被拉起时,`start_thread_core` 不得把它落盘的 `role` 抹掉。
    let meta = crate::thread_store::ThreadStore::new(_dir.path())
        .load(&lead_id)
        .unwrap()
        .expect("the lead thread must have been persisted")
        .meta;
    assert_eq!(
        meta.role.as_deref(),
        Some(crate::thread_store::LEAD_ROLE),
        "the lead's role must survive being opened"
    );

    h.shutdown().await;
}

/// 冷启动投递必须带回组长既有对话的历史。
///
/// 「冷启动」= 组长 thread 不在本进程的 `threads` 里(进程重启,或它的 driver
/// 已随 `prompt_rx` 关闭而收尾),而磁盘上的 `.jsonl` 仍记着此前投递过的每一轮。
/// 修复前该路径拿**空会话**拉起组长:同一条 thread 经 `thread/resume` 打开有
/// 记忆、经投递冷启却失忆,两条入口语义分裂(规格决策 9:组长就是一个 thread,
/// 该有普通 thread 的对话连续性)。
///
/// 用两个共享同一 workdir 的 harness 复刻重启:第一个里真的投递一轮(于是
/// `.jsonl` 由生产路径写出),关掉它(driver 随之消失),第二个用同一目录再投
/// 一轮,断言模型这轮看到的是「历史 + 本次」而非只有本次。
#[tokio::test(flavor = "multi_thread")]
async fn a_cold_lead_delivery_restores_the_persisted_history() {
    const FIRST: &str = "需要你裁决 X";
    const SECOND: &str = "还有一件事要你裁决 Y";
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();

    // ---- 第一次投递:真走生产路径,让 `.jsonl` 得到一轮由投递产生的历史 ----
    let seen_1 = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
    let mut h1 = {
        let mut cfg = test_config();
        cfg.workdir = workdir.clone();
        Harness::with_config_and_lead(
            cfg,
            recording_agent_factory(Arc::clone(&seen_1)),
            PERMISSION_TIMEOUT,
            true,
        )
        .await
    };
    h1.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h1, 1).await;
    let lead = rpc(&mut h1, 2, "thread/lead", json!({})).await;
    let lead_id = lead["result"]["thread_id"].as_str().unwrap().to_string();
    Harness::deliver_lead_message_ok_for_test(&h1, &workdir, "thread-sender-1", FIRST).await;
    wait_for_lead_turn_to_settle(&workdir, &lead_id, &[FIRST]).await;
    // 新建的组长没有历史:这一轮只带本次投递这一条 user 消息。
    assert_eq!(
        *seen_1.lock().unwrap(),
        vec![1],
        "a brand-new lead has nothing to restore: the first turn must carry only its own message"
    );
    // 关掉:serve 主循环结束 → `threads` 被 drop → `prompt_tx` 关闭 →
    // 组长的 driver 读到 `prompt_rx` 关闭后收尾退出。这正是「重启后该 thread
    // 不在内存」的复刻,也是本 finding 描述的冷启动入口。
    h1.shutdown().await;

    // ---- 第二次投递:同一 workdir,历史在盘上,而内存里没有该 thread ----
    let seen_2 = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
    let mut h2 = {
        let mut cfg = test_config();
        cfg.workdir = workdir.clone();
        Harness::with_config_and_lead(
            cfg,
            recording_agent_factory(Arc::clone(&seen_2)),
            PERMISSION_TIMEOUT,
            true,
        )
        .await
    };
    h2.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h2, 1).await;
    let again = rpc(&mut h2, 2, "thread/lead", json!({})).await;
    assert_eq!(
        again["result"]["thread_id"].as_str().unwrap(),
        lead_id,
        "one project keeps one lead thread across a restart"
    );
    Harness::deliver_lead_message_ok_for_test(&h2, &workdir, "thread-sender-2", SECOND).await;
    // 等**本次**投递收尾(历史是否被恢复不在本等待里判:那是下面的断言,
    // 让失败信息直指「历史丢了」而非一句超时)。
    wait_for_lead_turn_to_settle(&workdir, &lead_id, &[SECOND]).await;

    // 本轮落盘的消息 = 恢复后的完整会话:先前的提问与回复都在,再加本次。
    // 修复前这里是 [user(SECOND), assistant],`FIRST` 已丢——断言会失败。
    let loaded = crate::thread_store::ThreadStore::new(&workdir)
        .load(&lead_id)
        .unwrap()
        .expect("the lead thread must be persisted");
    assert!(
        transcript_contains(&loaded.messages, &[FIRST]),
        "the cold-start turn must persist the restored history, not just this \
         message: {:?}",
        loaded.messages
    );
    assert!(
        transcript_contains(&loaded.messages, &[SECOND]),
        "the cold-start turn must also persist its own message: {:?}",
        loaded.messages
    );
    // 模型这一轮看到的是「历史(2)+ 本次(1)」,不是只有本次(1)。
    assert_eq!(
        *seen_2.lock().unwrap(),
        vec![3],
        "the cold-start turn must send the restored history to the model"
    );

    h2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_rename_does_not_change_lead_title() {
    let parent = tempfile::TempDir::new().unwrap();
    let project = parent.path().join("my-app");
    std::fs::create_dir_all(&project).unwrap();
    let mut cfg = test_config();
    cfg.workdir = project.clone();
    let mut h =
        Harness::with_config_and_lead(cfg, build_test_agent, PERMISSION_TIMEOUT, true).await;
    initialize(&mut h).await;

    let lead = rpc(&mut h, 2, "thread/lead", json!({})).await;
    let thread_id = lead["result"]["thread_id"].as_str().unwrap().to_string();
    let renamed = rpc(
        &mut h,
        3,
        "thread/rename",
        json!({ "threadId": thread_id, "title": "manual override" }),
    )
    .await;
    assert!(
        renamed.get("error").is_none(),
        "rename response stays compatible: {renamed}"
    );

    let loaded = crate::thread_store::ThreadStore::new(&project)
        .load(&thread_id)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.meta.title.as_deref(), Some("my-app 组长"));
    h.shutdown().await;
}

/// 组长会话即便标题为空也不生成标题（`is_lead_meta` 这条分支本身的判据）。
///
/// 真机出现过 9 例「幽灵组长」（`ask_lead` 懒创建、未命名）。若只用「标题已存在」
/// 来挡，这类会话会被误当成首轮而改名；这条用例把 `role:"lead"` 单独钉住。
#[tokio::test(flavor = "multi_thread")]
async fn a_lead_thread_never_calls_the_title_model_even_without_a_title() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let tid = "thread-ghost-lead";
    {
        let store = crate::thread_store::ThreadStore::new(dir.path());
        store
            .create(&crate::thread_store::ThreadMeta {
                thread_id: tid.into(),
                cwd: dir.path().to_string_lossy().into(),
                model: "m".into(),
                created_at: 0,
                updated_at: 0,
                title: None,
                permission_mode: crate::thread_store::ThreadMode::Normal,
                pin_seq: None,
                driver_project: None,
                driver_ref: None,
                model_ref: None,
                reasoning_effort: None,
                tag: None,
                avatar: None,
                preserve_thinking: true,
                content_epoch: 0,
                last_item_id: None,
                last_read_at: 0,
                last_completed_at: 0,
                last_input_at: 0,
                forked_from: None,
                sandbox_baseline: None,
                extra_roots: Vec::new(),
                role: Some(crate::thread_store::LEAD_ROLE.into()),
            })
            .unwrap();
    }

    let title_calls = Arc::new(AtomicUsize::new(0));
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(CountingTitleProvider {
        title_calls: Arc::clone(&title_calls),
    });
    let mut h = Harness::with_config(
        cfg,
        move |session, cwd, mode, ctx| {
            build_test_agent_with_provider(provider.clone(), session, cwd, mode, ctx)
        },
        PERMISSION_TIMEOUT,
    );
    initialize(&mut h).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"thread/resume","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let resumed = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(2)))
        .await;
    assert!(
        resumed.get("error").is_none(),
        "resume must succeed: {resumed}"
    );

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{{"threadId":"{tid}","input":[{{"type":"text","text":"登录页报错了"}}]}}}}"#
    ))
    .await;
    let _ = read_until_method(&mut h, "turn/completed").await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        title_calls.load(Ordering::SeqCst),
        0,
        "lead threads must never be auto-renamed"
    );
    // `touch` 对组长直接跳过，连兜底标题都不写。
    let loaded = crate::thread_store::ThreadStore::new(dir.path())
        .load(tid)
        .ok()
        .flatten()
        .expect("meta must survive");
    assert_eq!(loaded.meta.title, None, "lead meta must stay untitled");
    h.shutdown().await;
}

/// `role` 必须在列表条目上暴露;普通会话不得带该 key(旧客户端字节兼容)。
#[tokio::test(flavor = "multi_thread")]
async fn list_all_exposes_the_lead_role_only_for_the_lead() {
    let (mut h, _dir) = isolated_lead_harness().await;
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    let _ = read_response(&mut h, 1).await;
    let start = start_thread(&mut h).await;
    let lead = rpc(&mut h, 5, "thread/lead", serde_json::json!({})).await;
    let lead_id = lead["result"]["thread_id"].as_str().unwrap().to_string();

    let all = list_all(&mut h).await;
    // 朴素收集:`.leak()` 会永久泄漏内存,只为借出一个 `&Value`;克隆更清楚。
    let entries: Vec<serde_json::Value> = all["result"]["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|g| g["threads"].as_array().cloned().unwrap_or_default())
        .collect();

    let lead_entry = entries
        .iter()
        .find(|t| t["thread_id"].as_str() == Some(lead_id.as_str()))
        .expect("lead entry");
    assert_eq!(lead_entry["role"], serde_json::json!("lead"));

    let plain_entry = entries
        .iter()
        .find(|t| t["thread_id"].as_str() == Some(start.as_str()))
        .expect("plain entry");
    assert!(
        plain_entry.get("role").is_none(),
        "a plain thread must not carry a role key: {plain_entry}"
    );

    h.shutdown().await;
}

/// 看板卡片会话所在的 worktree **不是项目**,`thread/lead` 不得为它种组长。
///
/// 这正是真机上的幽灵组长来源:卡片会话的 cwd 是 `<项目>/.worktrees/kanban/<slug>`,
/// 它调 `ask_lead` → 主循环 `resolve_lead_target` → 这条 RPC 的同一个
/// `ensure_lead_meta`,于是 worktree 里凭空多出一个 `role:"lead"`,侧栏里那个
/// worktree 就变成一个带组长的顶层项目组。真机数据里已有 9 例。
#[tokio::test(flavor = "multi_thread")]
async fn thread_lead_refuses_to_create_a_lead_in_a_card_worktree() {
    let dir = tempfile::TempDir::new().unwrap();
    let project = git_project(&dir.path().join("proj"));
    let wt = git_kanban_worktree(&project, "card-1");

    // 开关打开：这条用例钉的是「卡片 worktree 不种组长」，关掉开关时
    // 它会被上一步的 -32601 提前挡掉，测不到目标逻辑。
    let mut h = Harness::with_lead_flag(true).await;
    initialize(&mut h).await;

    let v = rpc(
        &mut h,
        5,
        "thread/lead",
        serde_json::json!({ "cwd": wt.to_string_lossy() }),
    )
    .await;
    assert!(
        v.get("error").is_some(),
        "a card worktree has no project to lead; the call must be refused: {v}"
    );
    assert!(
        crate::thread_store::ThreadStore::new(&wt)
            .find_lead()
            .unwrap()
            .is_none(),
        "nothing may be persisted inside the card worktree"
    );

    // 项目根照旧:拒绝的是路径,不是功能。
    let ok = rpc(
        &mut h,
        6,
        "thread/lead",
        serde_json::json!({ "cwd": project.to_string_lossy() }),
    )
    .await;
    assert!(
        ok["result"]["thread_id"].as_str().is_some(),
        "a real project still gets its lead: {ok}"
    );

    h.shutdown().await;
}

/// `listAll` 不得给「只含卡片会话的 worktree」懒创建组长,也不得把 worktree 里
/// 的假组长当作组长暴露出去。
///
/// 两条懒创建/暴露路径都必须与 `find_lead` 同口径,否则 worktree 会在侧栏里
/// 顶层成组、并多出一条「组长」行——正是用户报的现象。
#[tokio::test(flavor = "multi_thread")]
async fn list_all_never_treats_a_card_worktree_as_a_project_with_a_lead() {
    let dir = tempfile::TempDir::new().unwrap();
    let project = git_project(&dir.path().join("proj"));
    let wt = git_kanban_worktree(&project, "card-1");
    let p = project.to_string_lossy().to_string();
    let w = wt.to_string_lossy().to_string();
    write_meta(&wt, "t-card", "看板 · card-1", Some(&p), Some("card-1"));
    // 复刻真机落盘状态:worktree 里还躺着一个幽灵组长(`role:"lead"`,
    // `driver_project: None`)。它必须既不顶层成组、也不暴露为组长。
    write_lead_meta(&wt, "t-phantom-lead");

    let mut h = Harness::new();
    initialize(&mut h).await;
    // worktree 进索引 = 卡片会话落盘后的样子;项目根也进索引。
    add_workspace(&mut h, 11, &w).await;
    add_workspace(&mut h, 12, &p).await;

    let all = list_all(&mut h).await;
    let groups = all["result"]["groups"].as_array().unwrap();
    assert!(
        !groups.iter().any(|g| g["workspace"] == w.as_str()),
        "the card worktree must not become a top-level group: {all}"
    );

    let entries: Vec<serde_json::Value> = groups
        .iter()
        .flat_map(|g| g["threads"].as_array().cloned().unwrap_or_default())
        .collect();
    // 只有**卡片 worktree 里**的条目不许被暴露为组长:项目根自己那个组长
    // (listAll 为它懒创建,合法)照旧带 `role:"lead"`。
    assert!(
        !entries.iter().any(|t| {
            t["role"] == serde_json::json!("lead") && t["cwd"] == serde_json::json!(w)
        }),
        "the card worktree must not expose a lead row: {all}"
    );
    assert!(
        !entries
            .iter()
            .any(|t| t["thread_id"] == serde_json::json!("t-phantom-lead")),
        "the phantom lead is not a project's session and must not be listed: {all}"
    );

    // 修复的正面判据:卡片会话**必须**折进它所属的项目组(靠 meta 里的
    // `driver_project`)。少了这一步,它自己的 worktree 组又被上面抑制——两头
    // 落空,会话在侧栏彻底不可见(这正是用户报的现象)。
    let project_group = groups
        .iter()
        .find(|g| g["workspace"] == p.as_str())
        .unwrap_or_else(|| panic!("the project root must be a group: {all}"));
    assert!(
        project_group["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["thread_id"] == serde_json::json!("t-card")),
        "the card session must fold into its project group, not vanish: {all}"
    );

    h.shutdown().await;
}

/// 卡片会话（项目键落在 `.worktrees/kanban/` 下）不该拿到 `ask_lead`:它没有组长,
/// 注册了只会投进空邮箱,并在主循环里造一个假组长。判定由装配期传入的项目键决定。
#[test]
fn a_card_session_does_not_get_ask_lead() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    // 一个真实的卡片会话项目键:<worktree>/.yi-agent。
    let card_key = repo
        .path()
        .join(".worktrees/kanban/card-1")
        .join(".yi-agent")
        .display()
        .to_string();
    let names = build_runtime_tooling(
        &cfg,
        &root,
        "thread-card",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        card_key,
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling")
    .registry
    .names();
    assert!(
        !names.contains(&"ask_lead".to_string()),
        "a card session has no lead to ask, got {names:?}"
    );

    // 普通会话照旧有 `ask_lead`:排除的是卡片会话,不是功能。
    let names = build_runtime_tooling(
        &cfg,
        &root,
        "thread-plain",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        repo.path().join(".yi-agent").display().to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling")
    .registry
    .names();
    assert!(
        names.contains(&"ask_lead".to_string()),
        "a plain session keeps ask_lead, got {names:?}"
    );
}

/// 合并轮会话（项目键落在 `.worktrees/kanban-merge/` 下）同样不该拿到 `ask_lead`。
///
/// 合并轮把 base 检出到 `<项目>/.worktrees/kanban-merge/<slug>`（仅当 base 未被
/// 任何 worktree 检出时），独立合并卡的新会话就起在那里——与卡片会话同属「看板
/// 产生的会话」，那个目录同样不是一个项目。判定若只认 `.worktrees/kanban`，
/// 合并轮会话就会被注册 `ask_lead`，重蹈卡片会话的覆辙（投空邮箱 + 在主循环里给
/// `kanban-merge` 造一个假组长）。
#[test]
fn a_merge_round_session_does_not_get_ask_lead() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    // 一个真实的合并轮会话项目键:<kanban-merge worktree>/.yi-agent。
    let merge_key = repo
        .path()
        .join(".worktrees/kanban-merge/main")
        .join(".yi-agent")
        .display()
        .to_string();
    let names = build_runtime_tooling(
        &cfg,
        &root,
        "thread-merge",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        merge_key,
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling")
    .registry
    .names();
    assert!(
        !names.contains(&"ask_lead".to_string()),
        "a merge round session has no lead to ask, got {names:?}"
    );
}

/// 组长**不该**拿到 `ask_lead`:它自己就是那个收件人,投递等于自问自答。
///
/// 根因:装配期只排除了卡片 worktree(见上一条测试),而组长的项目键就是它自己
/// 的 cwd/项目根,于是它也被注册了 `ask_lead`。组长调它时,主循环的
/// `resolve_lead_target(project_key)` 反查出来的正是**它自己**(`find_lead` 返回
/// 该组长),消息便投回本 thread —— 一个自环:单向模式下每一轮都往自己信箱里塞
/// 一条 `[来自会话 <自己>]`,阻塞模式下则登记一个只有自己才能回填的 request_id,
/// 一路上无人应答、只能等满 120s 超时。正常实现里组长要影响自己直接写就行,不
/// 需要、也不该有这个工具。
///
/// 判定复用**唯一权威** `lead_memory::is_lead_thread`(读落盘的 `ThreadMeta.role`),
/// 与同函数内 lead_memory 的注册同源;不靠标题/cwd/名字猜。
#[test]
fn the_lead_does_not_get_ask_lead() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();
    let project_root = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    // 正臂的组长走生产的落盘路径(`ensure_lead_meta`),不手搓一个「像组长」的形状。
    let store = crate::thread_store::ThreadStore::new(&project_root);
    let (lead, _created) = crate::lead::ensure_lead_meta(&store, &project_root).expect("lead meta");
    assert_eq!(
        lead.role.as_deref(),
        Some(crate::thread_store::LEAD_ROLE),
        "the production lead path must persist the role"
    );

    let build = |thread_id: &str| {
        build_runtime_tooling(
            &cfg,
            &root,
            thread_id,
            yi_agent_core::autonomy::YoloSwitch::new(false),
            test_theme(),
            &crate::server::SessionAssembleContext::default(),
            project_root.join(".yi-agent").display().to_string(),
            crate::lead::LeadInbox::new(),
            crate::lead::LeadActionInbox::new(),
            &crate::test_support::empty_workspace_index(),
            // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
            // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
            Some(&crate::feature_gates::constant(true)),
            Vec::new(),
            crate::peer_messaging::PeerInbox::new(),
            None,
            None,
            None, /* peer_relay: 这些夹具不接桌面端中继 */
        )
        .expect("tooling")
    };

    let lead_names = build(&lead.thread_id).registry.names();
    assert!(
        !lead_names.contains(&"ask_lead".to_string()),
        "the lead is its own recipient and must not ask itself, got {lead_names:?}"
    );
    // 非空 witness:「看不到」必须是真的缺席,而不是整个 registry 空掉——组长
    // 照旧拿得到自己该有的东西(委派工具与账本)。
    assert!(
        lead_names.contains(&"spawn_agent".to_string()),
        "the lead still gets the shared tools, got {lead_names:?}"
    );
    assert!(
        lead_names.contains(&"lead_remember".to_string()),
        "the lead still gets its ledger, got {lead_names:?}"
    );

    // 负臂:落过盘的普通会话照旧有 `ask_lead`——排除的是组长,不是功能。
    let plain = crate::thread_store::ThreadMeta {
        thread_id: "thread-plain".to_string(),
        cwd: project_root.display().to_string(),
        model: String::new(),
        created_at: 1,
        updated_at: 1,
        title: Some("普通会话".to_string()),
        permission_mode: crate::thread_store::ThreadMode::Normal,
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        preserve_thinking: true,
        avatar: None,
        extra_roots: Vec::new(),
        role: None,
        content_epoch: 0,
        last_item_id: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
        sandbox_baseline: None,
    };
    store.create(&plain).expect("a plain meta must persist");
    let plain_names = build("thread-plain").registry.names();
    assert!(
        plain_names.contains(&"ask_lead".to_string()),
        "a plain session keeps ask_lead, got {plain_names:?}"
    );
}

/// 组长开关是**每请求现读**的：同一条连接上拨动它，立即反映到 `thread/lead`。
///
/// 这条钉的是本次改造的全部意义（spec §4.5）。只断言「关掉时是 -32601、打开时
/// 正常」是不够的——那种用例在装配快照 `bool` 的实现下同样会绿，因为测试恰好
/// 在构造 harness 时就定了值。必须**同一台宿主、同一条连接**先关后开，才能把
/// 「装配时算一次」和「每请求现读」区分开。
#[tokio::test]
async fn thread_lead_follows_a_live_flag_flip() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();

    // 用例自己持有载体：flip 与闭包读的是同一个 `AtomicBool`。
    let switch = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&switch);
    let gate: crate::feature_gates::FeatureGate =
        Arc::new(move || observed.load(Ordering::Relaxed));
    let mut h = Harness::with_cfg_and_lead_gate(cfg, gate).await;
    initialize(&mut h).await;

    // 关：方法不存在，而不是「存在但拒绝」。
    let off = rpc(&mut h, 2, "thread/lead", json!({})).await;
    assert_eq!(
        off["error"]["code"],
        json!(-32601),
        "an off gate must look non-existent: {off}"
    );

    // 开：同一台宿主、同一条连接，无需重连或重启。
    switch.store(true, Ordering::Relaxed);
    let on = rpc(
        &mut h,
        3,
        "thread/lead",
        json!({ "cwd": dir.path().display().to_string() }),
    )
    .await;
    assert!(
        on["result"]["thread_id"].is_string(),
        "a flipped-on gate must take effect without a restart: {on}"
    );

    // 再关：能力必须再次消失，证明它是每请求现读而非「一旦打开就记住」。
    switch.store(false, Ordering::Relaxed);
    let off_again = rpc(&mut h, 4, "thread/lead", json!({})).await;
    assert_eq!(
        off_again["error"]["code"],
        json!(-32601),
        "turning the gate back off must be visible immediately: {off_again}"
    );

    h.shutdown().await;
}

/// `thread/listAll` 必须为**任何**缺组长的项目懒建组长，而不只是空项目。
///
/// 收紧到「一个会话都没有」时，一个有普通会话的项目永远拿不到组长入口——用户
/// 看不到它，也就永远不会打开它。这里用真实的 `thread/listAll`（而不是纯函数）
/// 走完整条路径：索引 → 扫描 → 落盘 → 同一响应里可见。
///
/// 门控必须是**会翻转**的闭包：`constant(true)` 的实现即使把 `seed_lead` 读成
/// 常量也照样绿，那正好掩盖「关掉开关仍写盘」的回归。
#[tokio::test(flavor = "multi_thread")]
async fn list_all_seeds_lead_for_non_empty_project_when_flag_on() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::TempDir::new().unwrap();
    let project = git_project(&dir.path().join("proj"));
    let project_str = project.to_string_lossy().to_string();
    // 一个普通会话，没有组长。这正是旧条件下永远种不出组长的形状。
    write_meta(&project, "t-plain", "普通会话", None, None);
    assert!(!has_lead_meta(&project), "precondition: no lead yet");

    let switch = Arc::new(AtomicBool::new(true));
    let observed = Arc::clone(&switch);
    let gate: crate::feature_gates::FeatureGate =
        Arc::new(move || observed.load(Ordering::Relaxed));
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.sandbox = yi_agent_tools::SandboxMode::WorkspaceWrite;
    cfg.sandbox_promotable = false;
    let mut h = Harness::with_cfg_and_lead_gate(cfg, gate).await;
    initialize(&mut h).await;
    add_workspace(&mut h, 11, &project_str).await;

    // 开关开着：懒建发生，且新组长就在**本次**响应里。
    let all = list_all(&mut h).await;
    let entries: Vec<serde_json::Value> = all["result"]["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|g| g["threads"].as_array().cloned().unwrap_or_default())
        .collect();
    let lead_entry = entries
        .iter()
        .find(|t| t["role"] == serde_json::json!("lead"))
        .unwrap_or_else(|| panic!("a non-empty project must get its lead: {all}"));
    let lead_id = lead_entry["thread_id"]
        .as_str()
        .expect("lead id")
        .to_string();

    // 落盘事实：基线非空，且正是本次配置的默认值。没有它，组长下次激活会被
    // 当成「历史无证据」退回只读。
    let stored = crate::thread_store::ThreadStore::new(&project)
        .load(&lead_id)
        .expect("load")
        .expect("the lead meta must be on disk")
        .meta;
    let baseline = stored
        .sandbox_baseline
        .expect("a lazily seeded lead must carry a sandbox baseline");
    assert_eq!(
        baseline.mode,
        yi_agent_tools::SandboxMode::WorkspaceWrite,
        "the seeded baseline must be the host default, not read-only"
    );

    // 关掉开关：磁盘上不许多出第二个组长，也不许改写现有那个的来源路径。
    switch.store(false, Ordering::Relaxed);
    let before = crate::thread_store::ThreadStore::new(&project)
        .list()
        .expect("list")
        .len();
    let off = list_all(&mut h).await;
    assert!(
        off["result"]["groups"].is_array(),
        "listAll must answer: {off}"
    );
    let after = crate::thread_store::ThreadStore::new(&project)
        .list()
        .expect("list")
        .len();
    assert_eq!(
        before, after,
        "a disabled gate must not write anything to disk"
    );

    h.shutdown().await;
}

/// 有历史但无基线的**存量组长**，激活时必须采纳当前默认基线，而不是只读。
///
/// 这是升级安装的真实形状：组长在基线机制之前就被懒建出来，`.jsonl` 里还有
/// 之前的对话。若按普通会话的「有历史 + 无记录 ⇒ 只读」处理，组长每次重启都会
/// 静默变得不能干活。
#[test]
fn lead_resume_without_saved_baseline_adopts_default_not_readonly() {
    let configured = crate::session_sandbox::SandboxBaseline::from_parts(
        yi_agent_tools::SandboxMode::WorkspaceWrite,
        false,
    );

    // 普通会话：同样的输入（有历史、无记录）仍是保守的只读回退。这一臂是负向
    // 对照——没有它，把 `is_lead` 写成恒真也能让上面的断言通过。
    let plain = crate::session_sandbox::resolve_activation_baseline_for_role(
        None, None, None, configured, true, false,
    );
    assert_eq!(
        plain.baseline,
        crate::session_sandbox::SandboxBaseline::from_parts(
            yi_agent_tools::SandboxMode::ReadOnly,
            false
        ),
        "a plain conversation with unrecorded history must stay read-only"
    );

    // 组长：采纳默认值，并被标记为需要落盘（此后不再反复询问）。
    let lead = crate::session_sandbox::resolve_activation_baseline_for_role(
        None, None, None, configured, true, true,
    );
    assert_eq!(
        lead.baseline, configured,
        "a lead without a saved baseline must adopt today's default"
    );
    assert!(
        lead.should_persist(),
        "the adopted baseline must be written back so it never re-resolves"
    );

    // 组长**有**记录时照常遵守记录：异常不得覆盖事实。
    let saved = crate::session_sandbox::SandboxBaseline::from_parts(
        yi_agent_tools::SandboxMode::ReadOnly,
        false,
    );
    let recorded = crate::session_sandbox::resolve_activation_baseline_for_role(
        Some(saved),
        None,
        None,
        configured,
        true,
        true,
    );
    assert_eq!(
        recorded.baseline, saved,
        "a recorded lead baseline must never be widened by the role exception"
    );
}

/// 组长角色提示词只在 `is_lead` 时进入 prompt，且落在**最后**。
///
/// 两段断言缺一不可：只断言「包含」会让一个坏实现（往用户段之前拼）通过；只断言
/// 「位置」又会漏掉「普通会话也拿到了」。位置这条尤其重要——spec §4.3 要求它在
/// 默认提示词、用户 prompt、项目指令之后。
#[test]
fn lead_session_receives_lead_system_prompt_only_when_enabled() {
    let project = tempfile::TempDir::new().unwrap();
    std::fs::write(project.path().join("AGENTS.md"), "PROJECT-RULES").expect("agents");

    let mut cfg = crate::test_support::test_config();
    cfg.workdir = project.path().to_path_buf();
    cfg.system_prompt = Some("USER-SEGMENT".into());

    // 普通会话：没有任何组长字样。
    // `build_system_prompt` 只读 `cfg`（`role_prompt`）——`is_lead` 的参数
    // 只决定工厂是否写入 `role_prompt`，不再经线程局部槽位。
    let plain = yi_agent_runtime::bootstrap::build_system_prompt(&cfg);
    assert!(
        !plain.contains("常驻组长"),
        "a normal session must not receive the lead charter"
    );

    // 组长：带角色段，且角色段在所有既有块之后。
    let mut lead_cfg = cfg.clone();
    lead_cfg.role_prompt = Some(crate::lead::LEAD_SYSTEM_PROMPT.to_string());
    let lead = yi_agent_runtime::bootstrap::build_system_prompt(&lead_cfg);
    assert!(
        lead.contains("常驻组长"),
        "a lead session must receive the lead charter"
    );
    let user_at = lead.find("USER-SEGMENT").expect("user segment present");
    let project_at = lead.find("PROJECT-RULES").expect("project rules present");
    let role_at = lead
        .find(crate::lead::LEAD_SYSTEM_PROMPT)
        .expect("role segment present");
    assert!(
        user_at < project_at && project_at < role_at,
        "order must be user -> project -> role, got user={user_at} project={project_at} role={role_at}"
    );
    // 角色段是**末尾**：它之后不应再有 AGENTS.md 或环境块。
    assert_eq!(
        lead.rfind("Project instructions (AGENTS.md):")
            .map(|at| at < role_at),
        Some(true),
        "the role segment must come after the project instructions block"
    );
}

/// 组长会话经 `thread/resume` 恢复时，`ctx.is_lead` 必须同时受
/// `is_lead_meta` 与 `lead_gate` 实时状态门控：开关开时注入角色提示词，
/// 开关关时即使恢复的是既有组长，也不得把 `LEAD_SYSTEM_PROMPT` 注入到工厂。
#[tokio::test]
async fn lead_resume_injects_lead_prompt_only_when_gate_is_enabled() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = tempfile::TempDir::new().unwrap();
    let project = tmp.path().join("proj");
    std::fs::create_dir_all(&project).expect("project dir");
    let store = crate::thread_store::ThreadStore::new(&project);
    let (lead_meta, _) = crate::lead::ensure_lead_meta(&store, &project).expect("seed lead");

    // 两次 resume（一次开关开、一次开关关）分别起独立 harness，用工厂捕获
    // `ctx.is_lead` —— 这就是 `production_factory_with_binding` 决定是否写入
    // `thread_cfg.role_prompt` 的唯一判据。
    for expected in [true, false] {
        let seen = Arc::new(AtomicBool::new(!expected));
        let seen_in_factory = Arc::clone(&seen);
        let mut cfg = test_config();
        cfg.workdir = project.clone();
        let mut h = Harness::with_config_and_lead(
            cfg,
            move |session, cwd, mode, ctx| {
                seen_in_factory.store(ctx.is_lead, Ordering::SeqCst);
                build_test_agent(session, cwd, mode, ctx)
            },
            PERMISSION_TIMEOUT,
            expected,
        )
        .await;
        initialize(&mut h).await;
        add_workspace(&mut h, 10, &project.display().to_string()).await;
        h.send(&format!(
            r#"{{"jsonrpc":"2.0","id":11,"method":"thread/resume","params":{{"threadId":"{}"}}}}"#,
            lead_meta.thread_id
        ))
        .await;
        let resumed = h
            .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(11)))
            .await;
        assert!(
            resumed["result"].is_object(),
            "resuming the lead must succeed when gate={expected}: {resumed}"
        );
        assert_eq!(
            seen.load(Ordering::SeqCst),
            expected,
            "thread/resume must pass is_lead={expected} to build_agent when lead_gate={expected}"
        );
        h.shutdown().await;
    }
}

/// 主循环消费 `lead_rx` 时同样受 `lead_gate` 实时门控：开关运行期关闭后，
/// 即使旧普通会话再往 `LeadInbox` 投递留言，主循环也不得再懒建组长或启动投递。
#[tokio::test]
async fn lead_inbox_delivery_is_dropped_when_gate_flips_off() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = tempfile::TempDir::new().unwrap();
    let project = tmp.path().join("proj");
    std::fs::create_dir_all(&project).expect("project dir");

    let switch = Arc::new(AtomicBool::new(false));
    let gate_flag = Arc::clone(&switch);
    let gate: crate::feature_gates::FeatureGate =
        Arc::new(move || gate_flag.load(Ordering::Relaxed));

    let mut cfg = test_config();
    cfg.workdir = project.clone();
    let mut h = Harness::with_cfg_and_lead_gate(cfg, gate).await;
    initialize(&mut h).await;

    let project_key = project.join(".yi-agent").display().to_string();
    let rejected = h
        .lead_inbox
        .deliver_with_receipt(
            project_key,
            "thread-sender".to_string(),
            "开关关闭后不应送达".to_string(),
            crate::lead::LEAD_ACTION_TIMEOUT,
        )
        .await;
    assert!(
        rejected.is_err(),
        "gate-off delivery must be rejected with a receipt, got {rejected:?}"
    );
    let store = crate::thread_store::ThreadStore::new(&project);
    assert!(
        store.find_lead().expect("find_lead").is_none(),
        "disabled lead_gate must prevent lead_rx from lazily seeding or delivering to a lead"
    );

    h.shutdown().await;
}

// ---- R2: 组长编排动作（Tasks 5-8）----

/// 驱动一次组长动作：把请求投进宿主那份动作信箱，并等主循环回执。
///
/// 走**真实**的主循环路径（`select!` 分支 → 处理 → 回包），不直接调用处理函数：
/// 这些测试要钉的正是「工具投递 → 主循环串行执行」这条链路本身。
async fn run_lead_action(
    h: &Harness,
    project: &std::path::Path,
    kind: crate::lead::LeadActionKind,
) -> Result<String, String> {
    let project_key = crate::thread_store::ThreadStore::new(project).project_key();
    h.lead_action_inbox
        .send_and_wait_with_timeout(
            project_key,
            "thread-lead-self".to_string(),
            kind,
            EVENT_WAIT,
        )
        .await
}

/// 会话是否还带着运行态。
///
/// `thread/list` 只报 `status`，冷会话也报 `Idle`，无法区分「已释放」与
/// 「本来就没开」。真正的判据是 `prepare_turn_core` 的错误码：只有从 `threads`
/// 摘掉之后，`turn/start` 才会以 `-32011 unknown thread` 拒绝；仍在表里但正在
/// 跑一轮则以 `-32012 turn already in progress` 拒绝——那也是「还活着」。
async fn thread_is_loaded(h: &mut Harness, thread_id: &str) -> bool {
    let v = rpc(
        h,
        9_002,
        "turn/start",
        serde_json::json!({"threadId": thread_id, "input": [{"type": "text", "text": "probe"}]}),
    )
    .await;
    v.get("error")
        .and_then(|e| e.get("code"))
        .and_then(serde_json::Value::as_i64)
        != Some(-32011)
}

/// 造一份同项目的普通会话 meta 并落盘，返回它的 `thread_id`。
fn plant_plain_thread(project: &std::path::Path, thread_id: &str, title: &str) -> String {
    let store = crate::thread_store::ThreadStore::new(project);
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: thread_id.to_string(),
            cwd: project.display().to_string(),
            model: crate::test_support::TEST_MODEL.to_string(),
            created_at: 1,
            updated_at: 1,
            title: Some(title.to_string()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        })
        .expect("planting a plain thread meta");
    thread_id.to_string()
}

/// Task 5：`lead_create_thread` 建普通会话、落标题、广播 `thread/listChanged`。
#[tokio::test(flavor = "multi_thread")]
async fn lead_create_thread_creates_normal_thread_and_broadcasts_list_changed() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;

    let reply = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CreateThread {
            title: Some("排查构建".into()),
            initial_message: None,
            role: None,
        },
    )
    .await
    .expect("create thread must succeed");
    let payload: serde_json::Value = serde_json::from_str(&reply).expect("reply is JSON");
    let thread_id = payload["thread_id"].as_str().expect("thread_id in reply");
    assert_eq!(payload["title"], "排查构建", "reply must echo the title");

    let meta = crate::thread_store::ThreadStore::new(dir.path())
        .read_meta(thread_id)
        .expect("read meta")
        .expect("the created thread must exist on disk");
    assert!(meta.role.is_none(), "the created thread must not be a lead");
    assert!(
        meta.driver_project.is_none(),
        "the created thread must not be a kanban card"
    );
    assert_eq!(meta.title.as_deref(), Some("排查构建"));

    read_notification(&mut h, "thread/listChanged").await;
    h.shutdown().await;
}

/// Task 5：带 `initial_message` 时以 `[来自项目组长] ` 前缀起一轮，并把熔断计数记为 1。
#[tokio::test(flavor = "multi_thread")]
async fn lead_create_thread_with_initial_message_starts_turn_with_prefix() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;

    let reply = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CreateThread {
            title: Some("构建排查".into()),
            initial_message: Some("请检查 cargo test".into()),
            role: None,
        },
    )
    .await
    .expect("create thread with a message must succeed");
    let payload: serde_json::Value = serde_json::from_str(&reply).expect("reply is JSON");
    let thread_id = payload["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();

    wait_for_lead_turn_to_settle(
        dir.path(),
        &thread_id,
        &["[来自项目组长] 请检查 cargo test"],
    )
    .await;
    // 建会话时给的首条消息同样算一次「组长→会话」投递；这一点由 Task 8 的
    // `lead_create_thread_initial_message_counts_toward_circuit_breaker` 用
    // `lead_send_message` 观测，此处只钉投递本身已生效。
    assert!(
        thread_is_loaded(&mut h, &thread_id).await,
        "the created thread must be running after its first message"
    );

    h.shutdown().await;
}

/// Task 6：关闭**正在跑一轮**的会话会中断它、释放运行态，广播
/// `thread/status/updated { Idle }`，但**保留**磁盘 meta 与历史。
///
/// 必须让那一轮真的卡在 provider 里（mock provider 秒回，关闭时早就 Idle 了，
/// 也就没有 Idle 帧可断言）。
#[tokio::test(flavor = "multi_thread")]
async fn lead_close_thread_releases_runtime_and_preserves_history() {
    let dir = tempfile::TempDir::new().unwrap();
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: std::sync::atomic::AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut h = Harness::with_config_and_lead(
        {
            let mut cfg = test_config();
            cfg.workdir = dir.path().to_path_buf();
            cfg
        },
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        true,
    )
    .await;
    initialize(&mut h).await;
    let tid = rpc(&mut h, 2, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = rpc(
        &mut h,
        3,
        "turn/start",
        serde_json::json!({"threadId": tid, "input": [{"type": "text", "text": "hi"}]}),
    )
    .await;
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the hanging turn must reach the provider");
    assert!(
        thread_is_loaded(&mut h, &tid).await,
        "the thread must be open before closing"
    );

    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CloseThread {
            thread_id: tid.clone(),
        },
    )
    .await
    .expect("closing an open same-project thread must succeed");

    // 先收 Idle 帧再探活：探活会 `turn/start`，而 `read_matching` 会丢弃不匹配
    // 且无 `id` 的通知帧——先探的话这一帧就被它吃掉了。
    let idle = read_notification(&mut h, "thread/status/updated").await;
    assert_eq!(idle["params"]["thread_id"], tid.as_str());
    assert_eq!(idle["params"]["status"], "idle");
    assert!(
        !thread_is_loaded(&mut h, &tid).await,
        "closing must release the runtime"
    );
    assert!(
        crate::thread_store::ThreadStore::new(dir.path())
            .read_meta(&tid)
            .unwrap()
            .is_some(),
        "closing must keep the meta on disk"
    );
    h.shutdown().await;
}

/// Task 6：对未加载进内存的普通会话关闭是幂等成功。
#[tokio::test(flavor = "multi_thread")]
async fn lead_close_thread_is_idempotent_on_cold_thread() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let tid = plant_plain_thread(dir.path(), "thread-cold", "冷会话");
    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CloseThread {
            thread_id: tid.clone(),
        },
    )
    .await
    .expect("closing a cold thread is an idempotent success");
    assert!(
        crate::thread_store::ThreadStore::new(dir.path())
            .read_meta(&tid)
            .unwrap()
            .is_some()
    );
    h.shutdown().await;
}

/// Task 6：组长自身与看板卡片都不是合法目标。
#[tokio::test(flavor = "multi_thread")]
async fn lead_close_thread_rejects_lead_self_and_kanban_card() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let lead = rpc(&mut h, 2, "thread/lead", serde_json::json!({})).await;
    let lead_id = lead["result"]["thread_id"].as_str().unwrap().to_string();
    let err = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CloseThread {
            thread_id: lead_id.clone(),
        },
    )
    .await
    .expect_err("the lead itself is not a valid close target");
    assert!(err.contains("组长"), "got {err}");

    let store = crate::thread_store::ThreadStore::new(dir.path());
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: "thread-card".into(),
            cwd: dir.path().display().to_string(),
            model: String::new(),
            created_at: 1,
            updated_at: 1,
            title: Some("卡片".into()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: Some(dir.path().display().to_string()),
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        })
        .unwrap();
    let err = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CloseThread {
            thread_id: "thread-card".into(),
        },
    )
    .await
    .expect_err("a kanban card is not a valid close target");
    assert!(err.contains("看板卡片"), "got {err}");
    h.shutdown().await;
}

/// Task 7：删除普通会话移除 meta、广播 `thread/listChanged`、清理熔断计数。
#[tokio::test(flavor = "multi_thread")]
async fn lead_delete_thread_removes_meta_and_broadcasts_list_changed() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let tid = plant_plain_thread(dir.path(), "thread-doomed", "待删");
    // 先把计数喂到触顶，删除后再投递必须能成功（计数已被清理）。
    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 1).unwrap();
    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第一条".into(),
        },
    )
    .await
    .expect("the first send fills the budget");
    let tripped = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第二条".into(),
        },
    )
    .await
    .expect_err("the second send trips the breaker");
    assert!(tripped.contains("连续自动交互上限"), "got {tripped}");

    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::DeleteThread {
            thread_id: tid.clone(),
        },
    )
    .await
    .expect("deleting a same-project thread must succeed");

    assert!(
        !crate::thread_store::ThreadStore::new(dir.path()).exists(&tid),
        "the deleted thread must be gone from disk"
    );
    read_notification(&mut h, "thread/listChanged").await;

    // 计数已被清理：重新种回**同一个 thread_id**，此时若计数还在（上限 1），
    // 第一条就会立刻触顶。投递成功才证明 delete 真的重置了该线程的计数。
    // （不能沿用上面的「删完再投递」——`validated_target` 在熔断检查之前，
    // 已删会话会先以「不存在」失败，那样断言对是否重置毫无区分力。）
    plant_plain_thread(dir.path(), &tid, "同名重建");
    let after_replant = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "重置后的第一条".into(),
        },
    )
    .await;
    assert!(
        after_replant.is_ok(),
        "the breaker count must be reset by delete; got {after_replant:?}"
    );
    let tripped_again = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "重置后的第二条".into(),
        },
    )
    .await
    .expect_err("limit 1 still applies to the rebuilt thread");
    assert!(
        tripped_again.contains("连续自动交互上限"),
        "got {tripped_again}"
    );
    h.shutdown().await;
}

/// Task 7：组长自身、看板卡片、跨项目会话都拒绝，且不删任何文件。
#[tokio::test(flavor = "multi_thread")]
async fn lead_delete_thread_rejects_lead_self_kanban_and_other_project() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let lead = rpc(&mut h, 2, "thread/lead", serde_json::json!({})).await;
    let lead_id = lead["result"]["thread_id"].as_str().unwrap().to_string();
    let store = crate::thread_store::ThreadStore::new(dir.path());
    let err = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::DeleteThread {
            thread_id: lead_id.clone(),
        },
    )
    .await
    .expect_err("the lead itself cannot be deleted through the tool");
    assert!(err.contains("组长"), "got {err}");
    assert!(store.exists(&lead_id), "the lead must still exist");

    // 跨项目：另一个目录里的普通会话。
    let other = tempfile::TempDir::new().unwrap();
    let other_tid = plant_plain_thread(other.path(), "thread-other", "别处");
    let err = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::DeleteThread {
            thread_id: other_tid.clone(),
        },
    )
    .await
    .expect_err("a thread from another project cannot be deleted");
    assert!(err.contains("不属于当前项目"), "got {err}");
    assert!(
        crate::thread_store::ThreadStore::new(other.path()).exists(&other_tid),
        "the other project's thread must be untouched"
    );
    h.shutdown().await;
}

/// Task 8：冷会话收到消息后被唤醒，既有历史保留，新消息带前缀。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_wakes_cold_thread_and_preserves_history() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    // 先经正常路径建一个会话并跑一轮，留下历史，再从 threads 里关闭它（等价冷会话）。
    let tid = rpc(&mut h, 2, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = rpc(
        &mut h,
        3,
        "turn/start",
        serde_json::json!({"threadId": tid, "input": [{"type": "text", "text": "旧的一轮"}]}),
    )
    .await;
    wait_for_lead_turn_to_settle(dir.path(), &tid, &["旧的一轮"]).await;
    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CloseThread {
            thread_id: tid.clone(),
        },
    )
    .await
    .expect("close to force the cold path");
    read_notification(&mut h, "thread/status/updated").await;
    assert!(!thread_is_loaded(&mut h, &tid).await);

    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "冷启动补一句".into(),
        },
    )
    .await
    .expect("sending to a cold thread must wake it");

    wait_for_lead_turn_to_settle(
        dir.path(),
        &tid,
        &["旧的一轮", "[来自项目组长] 冷启动补一句"],
    )
    .await;
    assert!(
        thread_is_loaded(&mut h, &tid).await,
        "the cold thread must be running again"
    );
    h.shutdown().await;
}

/// Task 8：热会话收到消息走热路径，成功投递并落盘。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_delivers_to_hot_thread() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let tid = rpc(&mut h, 2, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "热路径一句话".into(),
        },
    )
    .await
    .expect("sending to a hot thread must succeed");
    wait_for_lead_turn_to_settle(dir.path(), &tid, &["[来自项目组长] 热路径一句话"]).await;
    h.shutdown().await;
}

/// Task 8 / spec §3.4：运行中连发超过 `INTERJECTION_IN_FLIGHT_CAP` 条时明确报错，
/// 绝不静默丢弃，且**失败的投递不增加熔断计数**。
///
/// 容量从 8 改为 16：热运行中的 `lead_send_message` 不再走 `prompt_tx`（容量 8），
/// 而是像用户插话一样进 `interject_tx`，其上限对齐 `core::Inbox::CAPACITY = 16`。
///
/// 「不增熔断计数」用**熔断上限设成 17** 来钉：16 次成功把计数推到 16，第 17 次
/// 撞队列上限（16，留一格给熔断检查通过）。若这次失败被误记了一次，计数就成了
/// 17 ≥ 上限 17，于是第 18 次会先被熔断拦下、报「连续自动交互上限」；反之它仍是
/// 队列已满。两条错误串截然不同，断言因此不会靠巧合变绿。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_returns_error_when_queue_full() {
    const CAP: usize = crate::session::INTERJECTION_IN_FLIGHT_CAP;
    let dir = tempfile::TempDir::new().unwrap();
    // 让目标会话的一轮卡在 provider 里（driver 不读 prompt_rx / interject_rx），
    // 随后用 `lead_send_message` 填满在途上限；下一条必须明确报「队列已满」。
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: std::sync::atomic::AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut h = Harness::with_config_and_lead(
        {
            let mut cfg = test_config();
            cfg.workdir = dir.path().to_path_buf();
            cfg
        },
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        true,
    )
    .await;
    initialize(&mut h).await;
    let tid = rpc(&mut h, 2, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = rpc(
        &mut h,
        3,
        "turn/start",
        serde_json::json!({"threadId": tid, "input": [{"type": "text", "text": "hang"}]}),
    )
    .await;
    // 等第一轮真的进入 provider（此后 driver 不再消费 prompt_rx / interject_rx）。
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the hanging turn must reach the provider");
    // 熔断上限设在「刚好比在途上限多一格」：成功的 CAP 次把计数推到 CAP，
    // 失败的那次必须仍落在熔断线之下（见上方注释的判别逻辑）。
    crate::settings_store::save_lead_max_auto_exchanges(
        dir.path(),
        u32::try_from(CAP + 1).expect("cap fits in u32"),
    )
    .unwrap();
    for _ in 0..CAP {
        run_lead_action(
            &h,
            dir.path(),
            crate::lead::LeadActionKind::SendMessage {
                thread_id: tid.clone(),
                message: "塞满了".into(),
            },
        )
        .await
        .expect("the first `cap` deliveries fit the in-flight budget");
    }
    let err = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第 cap+1 条".into(),
        },
    )
    .await
    .expect_err("a full in-flight budget must be an explicit error");
    assert!(err.contains("队列已满"), "got {err}");
    // 再发一条：只有「上一次失败没有记账」时它才会继续报队列已满。
    let err_again = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第 cap+2 条".into(),
        },
    )
    .await
    .expect_err("still full");
    assert!(
        err_again.contains("队列已满"),
        "a refused delivery must not consume the circuit-breaker budget: {err_again}"
    );
    assert!(
        !err_again.contains("连续自动交互上限"),
        "a refused delivery must not increment the breaker: {err_again}"
    );
    provider.release.notify_one();
    h.shutdown().await;
}

/// spec §3.1 热空闲象限：目标普通会话已在内存中且空闲时，`lead_send_message`
/// 必须**统一走 `prepare_turn_core` + 宣告开场三件套**，而不是无帧地把 prompt
/// 塞进 `prompt_tx`（旧行为让桌面端要等落盘才看到这轮已经被开启）。
///
/// 断言四件事：
/// 1. 立刻广播 `turn/started`，其 `turn_id` 与随后开启项的 `user-<turn_id>` 同源；
/// 2. 立刻广播 `thread/status/updated(running)`；
/// 3. 立刻广播 `item/started` + `item/completed` 的 `userMessage`，正文带
///    `[来自项目组长]` 前缀；
/// 4. `active_turn_id` 已被真实占位——占位期间对同会话 `turn/start` 必须以
///    `-32012 turn already in progress` 拒绝（而不是起出第二轮）。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_hot_idle_announces_turn_and_opening_user_item() {
    const MESSAGE: &str = "热空闲补一句";
    const PREFIXED: &str = "[来自项目组长] 热空闲补一句";
    let dir = tempfile::TempDir::new().unwrap();
    // 门控 provider：首轮停在 provider 调用上，使占位窗口足够稳定地可观测。
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: std::sync::atomic::AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut h = Harness::with_config_and_lead(
        {
            let mut cfg = test_config();
            cfg.workdir = dir.path().to_path_buf();
            cfg
        },
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        true,
    )
    .await;
    initialize(&mut h).await;
    // `thread/start` 建出的会话在内存里且空闲（`active_turn_id == None`）——这正是
    // 热空闲象限，旧实现会绕过 `prepare_turn_core` 直接 `prompt_tx.try_send`。
    let tid = rpc(&mut h, 2, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 50).unwrap();

    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: MESSAGE.into(),
        },
    )
    .await
    .expect("hot-idle send must succeed");

    // 帧序与 `start_turn_core` 同款：turn/started → Running → 开启项。
    let started = read_notification(&mut h, "turn/started").await;
    assert_eq!(started["params"]["thread_id"], tid);
    let turn_id = started["params"]["turn_id"]
        .as_str()
        .expect("turn/started must carry turn_id")
        .to_string();

    let running = read_notification(&mut h, "thread/status/updated").await;
    assert_eq!(running["params"]["thread_id"], tid);
    assert_eq!(running["params"]["status"], "running");

    let opening_started = read_notification(&mut h, "item/started").await;
    assert_eq!(opening_started["params"]["thread_id"], tid);
    assert_eq!(opening_started["params"]["item"]["type"], "userMessage");
    assert_eq!(
        opening_started["params"]["item"]["id"],
        format!("user-{turn_id}"),
        "the opening item id must be derived from the announced turn"
    );
    assert_eq!(opening_started["params"]["item"]["text"], PREFIXED);

    let opening_completed = read_notification(&mut h, "item/completed").await;
    assert_eq!(opening_completed["params"]["item"]["type"], "userMessage");
    assert_eq!(
        opening_completed["params"]["item"]["id"],
        format!("user-{turn_id}")
    );
    assert_eq!(opening_completed["params"]["item"]["text"], PREFIXED);

    // 占位判据：此刻 `active_turn_id` 必须是 `Some(turn_id)`，故 `turn/start`
    // 只能以 -32012 拒绝，绝不会再起一轮。
    let probe = rpc(
        &mut h,
        9_002,
        "turn/start",
        serde_json::json!({"threadId": tid, "input": [{"type": "text", "text": "probe"}]}),
    )
    .await;
    assert_eq!(
        probe
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(serde_json::Value::as_i64),
        Some(-32012),
        "the hot-idle delivery must have occupied active_turn_id: {probe}"
    );

    provider.release.notify_one();
    wait_for_lead_turn_to_settle(dir.path(), &tid, &[PREFIXED]).await;
    h.shutdown().await;
}

/// spec §3.1 热运行中象限：目标普通会话正在运行中时，`lead_send_message` 必须
/// 立刻广播 `turn/interjectionQueued`（并入**当前这一轮**，不开新轮），并像用户
/// 插话一样在同一轮内被模型吸收。
///
/// 本用例需要 `run_thread_driver` 侧的插话收口（计数归还 + 本轮内折叠），
/// 由计划 Task 4 落地；它是「热运行中确实被同一轮吸收」的回归护栏。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_hot_running_interjects_and_broadcasts_queued() {
    const MESSAGE: &str = "运行中补一条";
    const PREFIXED: &str = "[来自项目组长] 运行中补一条";
    let dir = tempfile::TempDir::new().unwrap();
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: std::sync::atomic::AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut h = Harness::with_config_and_lead(
        {
            let mut cfg = test_config();
            cfg.workdir = dir.path().to_path_buf();
            cfg
        },
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        true,
    )
    .await;
    initialize(&mut h).await;
    let tid = rpc(&mut h, 2, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let running_turn = rpc(
        &mut h,
        3,
        "turn/start",
        serde_json::json!({"threadId": tid, "input": [{"type": "text", "text": "自己先忙"}]}),
    )
    .await;
    let running_turn_id = running_turn["result"]["turn_id"]
        .as_str()
        .expect("the first turn must be announced")
        .to_string();
    // 第一轮已进入 provider 调用、尚未返回：此刻 `active_turn_id.is_some()`。
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the running turn must reach the provider");
    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 50).unwrap();

    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: MESSAGE.into(),
        },
    )
    .await
    .expect("a hot-running send must be accepted as a mid-turn interjection");

    // 第一轮尚未结束前就必须看到 `turn/interjectionQueued`，且指向**正在跑的那一轮**。
    let queued = read_notification(&mut h, "turn/interjectionQueued").await;
    assert_eq!(queued["params"]["thread_id"], tid);
    assert_eq!(
        queued["params"]["turn_id"], running_turn_id,
        "the queued frame must name the turn it is folded into: {queued}"
    );
    assert_eq!(queued["params"]["text"], PREFIXED);
    assert!(
        queued["params"]["interjection_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the queued frame must carry its interjection id: {queued}"
    );

    // 放行第一轮：插话必须在**同一轮**内被吸收，绝不开新轮。
    provider.release.notify_one();
    let mut completed: Option<serde_json::Value> = None;
    let mut restarted = 0usize;
    let mut folded_item: Option<serde_json::Value> = None;
    let mut returned: Vec<serde_json::Value> = Vec::new();
    for _ in 0..200 {
        let v = h.read_value().await;
        match v.get("method").and_then(|m| m.as_str()) {
            Some("turn/started") => restarted += 1,
            Some("item/completed") => {
                let item = &v["params"]["item"];
                if item["type"] == "userInterjection" {
                    folded_item = Some(item.clone());
                }
            }
            Some("turn/interjectionsReturned") => returned.push(v.clone()),
            Some("turn/completed") => {
                completed = Some(v);
                break;
            }
            _ => {}
        }
    }
    let completed = completed.expect("the running turn must finish");
    assert_eq!(
        completed["params"]["status"], "completed",
        "the running turn must absorb the interjection, not fail: {completed}"
    );
    assert_eq!(
        completed["params"]["turn_id"], running_turn_id,
        "the interjection must be folded into the turn that was already running"
    );
    assert_eq!(
        restarted, 0,
        "a hot-running interjection must never announce a new turn"
    );
    assert!(
        returned.is_empty(),
        "a lead interjection must not be handed back to the client: {returned:?}"
    );
    let folded = folded_item.expect("the folded interjection must surface as a userInterjection");
    assert!(
        folded["text"].as_str().is_some_and(|t| t.contains(MESSAGE)),
        "the folded item must carry the lead's message: {folded}"
    );
    // 同一轮的下一次模型调用必须看得见这条插话（折叠进上下文，而不是重放成新 prompt）。
    let later = provider
        .later_messages
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let saw_it = later.iter().any(|messages| {
        messages.iter().any(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, yi_agent_core::ContentBlock::Text(t) if t.contains(MESSAGE)))
        })
    });
    assert!(
        saw_it,
        "the folded message must reach the model within the same turn: {later:?}"
    );
    h.shutdown().await;
}

/// 经由主循环 `lead_rx` 真投递一条 `ask_lead`:等回执,返回结果。
///
/// 与 `run_lead_action` 同一手法,但走的是**另一条**通道(`LeadInbox`),因此
/// 熔断表与组长的实际入队是真实路径,而不是测试自造的占位。
async fn ask_lead_via_inbox(
    h: &Harness,
    project: &std::path::Path,
    from_thread_id: &str,
    text: &str,
) -> Result<(), String> {
    h.lead_inbox
        .deliver_with_receipt(
            crate::thread_store::ThreadStore::new(project).project_key(),
            from_thread_id.to_string(),
            text.to_string(),
            EVENT_WAIT,
        )
        .await
}

/// 走生产 RPC 路径给某个会话发一轮用户输入(即 `turn/start`),等它的响应。
///
/// 响应本身是否成功不在本 helper 判定——调用方只关心它是否**被接受**(拿到
/// 不是 `-32011`/`-32012` 的错误就算)与「重置钩子有没有跑」。
///
/// `-32012 turn already in progress` 要**等它结束再重发**:调用前刚由
/// `lead_send_message` / `ask_lead` 拉起的那一轮是异步的,投递返回时它可能
/// 还在运行(本 helper 之前直接断言「必须被接受」,CI 并发时偶发红:实测
/// v0.1.28 的 main pipeline `ci-push` 在 0.625s 处报
/// `turn already in progress: thread-plain-a`,单跑 3 次全过)。被 `-32012`
/// 拒绝的 `turn/start` 没有副作用(没起轮、没跑重置钩子),所以隔 25ms
/// 重试直到接受是正确的等待方式。
async fn user_turn_start(h: &mut Harness, thread_id: &str, text: &str) {
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    loop {
        let v = rpc(
            h,
            9_100,
            "turn/start",
            serde_json::json!({
                "threadId": thread_id,
                "input": [{"type": "text", "text": text}]
            }),
        )
        .await;
        let Some(error) = v.get("error") else {
            return;
        };
        let code = error.get("code").and_then(serde_json::Value::as_i64);
        if code == Some(-32012) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            continue;
        }
        assert!(
            code != Some(-32011) && code != Some(-32012),
            "a user turn on {thread_id} must be accepted, got {v}"
        );
        return;
    }
}

/// Task 9：`ask_lead` 与 `lead_send_message` 共用一张熔断表;用户对该普通会话
/// 发一轮 `turn/start` 后只清它自己那一条,于是 `ask_lead` 又能送达。
#[tokio::test(flavor = "multi_thread")]
async fn ask_lead_returns_error_on_circuit_breaker_and_resets_on_user_turn_start() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    // 目标普通会话要先落盘:重置钩子按落盘 meta 判定角色。
    let tid = plant_plain_thread(dir.path(), "thread-plain-a", "普通会话");
    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 2).unwrap();

    // 第 1 次:组长侧的 `lead_send_message`。
    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第一条".into(),
        },
    )
    .await
    .expect("the first exchange is within the budget");
    // 第 2 次:会话侧的 `ask_lead`(真走主循环 `lead_rx`)。
    ask_lead_via_inbox(&h, dir.path(), &tid, "回一条")
        .await
        .expect("the second exchange is within the budget");
    // 第 3 次:双向联防触顶。
    let tripped = ask_lead_via_inbox(&h, dir.path(), &tid, "第三条")
        .await
        .expect_err("the third exchange trips the shared breaker");
    assert!(
        tripped.contains("连续自动交互上限（2 次）"),
        "got {tripped}"
    );

    // 用户回到这个普通会话:只清它自己那一条。
    user_turn_start(&mut h, &tid, "我回来了").await;

    ask_lead_via_inbox(&h, dir.path(), &tid, "重置后再投")
        .await
        .expect("a user turn on the plain thread must reset its own budget");
    h.shutdown().await;
}

/// Task 9：用户对**组长**发一轮,清空整个项目的计数。
#[tokio::test(flavor = "multi_thread")]
async fn user_turn_start_on_lead_resets_all_threads_in_project() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    // 组长 meta 先落盘,再让它真正跑过一轮——重置钩子要读到 Lead driver 已在
    // `threads` 里,`turn/start` 才会走「用户对组长发一轮」的路径而不是冷启动。
    let lead = rpc(&mut h, 2, "thread/lead", serde_json::json!({})).await;
    let lead_id = lead["result"]["thread_id"]
        .as_str()
        .expect("thread/lead must answer with a thread_id")
        .to_string();
    // 一次投递把组长拉起(冷启动建 driver + 跑完一轮)。
    Harness::deliver_lead_message_ok_for_test(&h, dir.path(), "thread-warmup", "热身").await;
    wait_for_lead_turn_to_settle(dir.path(), &lead_id, &["热身"]).await;

    // A、B 两个普通会话都触顶。
    let a = plant_plain_thread(dir.path(), "thread-plain-a", "会话 A");
    let b = plant_plain_thread(dir.path(), "thread-plain-b", "会话 B");
    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 1).unwrap();
    for tid in [&a, &b] {
        run_lead_action(
            &h,
            dir.path(),
            crate::lead::LeadActionKind::SendMessage {
                thread_id: tid.clone(),
                message: "预算内".into(),
            },
        )
        .await
        .expect("the first send fills the budget");
        let tripped = run_lead_action(
            &h,
            dir.path(),
            crate::lead::LeadActionKind::SendMessage {
                thread_id: tid.clone(),
                message: "越界".into(),
            },
        )
        .await
        .expect_err("the second send trips the breaker");
        assert!(tripped.contains("连续自动交互上限"), "got {tripped}");
    }

    // 用户回到组长:一次清空整个项目的计数。
    user_turn_start(&mut h, &lead_id, "统一恢复").await;

    for tid in [&a, &b] {
        let again = run_lead_action(
            &h,
            dir.path(),
            crate::lead::LeadActionKind::SendMessage {
                thread_id: tid.clone(),
                message: "组长重置后".into(),
            },
        )
        .await;
        // 必须是真正的成功：`|| !err.contains(...)` 会把投递失败也算成「已重置」,
        // 那样这条断言对重置钩子毫无区分力。
        assert!(
            again.is_ok(),
            "a user turn on the lead must reset the whole project; got {again:?}"
        );
    }
    h.shutdown().await;
}

/// Task 9：组长 `prompt_tx` 满时 `ask_lead` 返回明确错误,而不是静默成功。
#[tokio::test(flavor = "multi_thread")]
async fn ask_lead_returns_error_when_lead_queue_full() {
    let dir = tempfile::TempDir::new().unwrap();
    // 组长的 provider 卡在第一次调用里 → 组长 driver 不再消费 `prompt_rx` →
    // 它的容量 8 队列被填满。此后 `ask_lead` 必须拿到明确的「队列已满」。
    let provider = Arc::new(GatedToolProvider {
        conversation_calls: std::sync::atomic::AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        later_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let mut h = Harness::with_config_and_lead(
        {
            let mut cfg = test_config();
            cfg.workdir = dir.path().to_path_buf();
            cfg
        },
        gated_lead_factory(Arc::clone(&provider)),
        PERMISSION_TIMEOUT,
        true,
    )
    .await;
    initialize(&mut h).await;
    let lead = rpc(&mut h, 2, "thread/lead", serde_json::json!({})).await;
    let _lead_id = lead["result"]["thread_id"]
        .as_str()
        .expect("thread/lead must answer with a thread_id")
        .to_string();
    // 首次投递把组长拉起并卡在 provider:此后 driver 不再读 prompt_rx。
    // 上界是 50;填 8 槽队列必须高于它,否则第 7 条就撞熔断而不是撞队列。
    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 50).unwrap();
    Harness::deliver_lead_message_ok_for_test(&h, dir.path(), "thread-warmup", "占住").await;
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the lead turn must reach the provider");
    let sender = plant_plain_thread(dir.path(), "thread-plain-q", "投递方");
    // 填满组长的 8 槽队列(填满的那次仍会成功入队)。
    for _ in 0..8 {
        ask_lead_via_inbox(&h, dir.path(), &sender, "填满")
            .await
            .expect("the first eight deliveries fit the lead queue");
    }
    let err = ask_lead_via_inbox(&h, dir.path(), &sender, "第九条")
        .await
        .expect_err("a full lead queue must surface as an explicit error");
    assert!(err.contains("队列已满"), "got {err}");
    provider.release.notify_one();
    h.shutdown().await;
}

/// Task 8：达到配置上限后第 3 次投递触顶。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_trips_circuit_breaker_at_configured_limit() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let tid = rpc(&mut h, 2, "thread/start", serde_json::json!({})).await["result"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    crate::settings_store::save_lead_max_auto_exchanges(dir.path(), 2).unwrap();
    for _ in 0..2 {
        run_lead_action(
            &h,
            dir.path(),
            crate::lead::LeadActionKind::SendMessage {
                thread_id: tid.clone(),
                message: "预算内".into(),
            },
        )
        .await
        .expect("two sends are within the limit");
    }
    let err = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第三次".into(),
        },
    )
    .await
    .expect_err("the third send trips the breaker");
    assert!(err.contains("连续自动交互上限（2 次）"), "got {err}");
    h.shutdown().await;
}

/// `lead_send_message` 的熔断上限必须从**宿主 workdir**读,而不是项目根。
///
/// 真机上两者从不重合:sidecar 的 `cfg.workdir` 是实例家目录(`~`),
/// `ui/settings/write` 把上限写在那儿;而动作的目标项目的根是任意 repo 目录。
/// 修复前这里读项目根,于是组长→会话方向永远停在默认 6,`ask_lead` 却照配置走——
/// 「双向」熔断实际是单向的。
///
/// 本用例**故意让两个路径分叉**:宿主 `cfg.workdir` 用一个临时目录,项目是另一个
/// 临时目录。若实现退回读项目根,读到的就是项目侧那份 3,第 2 次投递不再触顶,
/// 于是这条断言会红。项目侧特意写成**另一个合法值**而不是留空:读错路径时会读到
/// 3,读不到文件时会回落默认 6——两个都不是宿主侧的 1,所以断言不会靠巧合变绿。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_reads_limit_from_host_workdir_not_project_root() {
    // 宿主 workdir 与项目根是两个互不相干的目录,这正是生产里的常态。
    let (mut h, host) = isolated_lead_harness().await;
    let project = tempfile::TempDir::new().unwrap();
    let project = project
        .path()
        .canonicalize()
        .expect("project path canonicalizes");
    assert_ne!(
        host.path().canonicalize().expect("host path canonicalizes"),
        project,
        "the host workdir and the project root must diverge for this test to bite"
    );
    initialize(&mut h).await;

    // 目标会话落在**项目**的 store 里(动作按 project_key 定位)。
    let tid = plant_plain_thread(&project, "thread-plain-host", "普通会话");

    // 宿主侧:上限 1。项目侧:另一个合法值 3——用来证明读的是宿主那份。
    crate::settings_store::save_lead_max_auto_exchanges(host.path(), 1).unwrap();
    crate::settings_store::save_lead_max_auto_exchanges(&project, 3).unwrap();

    // 第 1 次在宿主上限(1)之内。
    run_lead_action(
        &h,
        &project,
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第一条".into(),
        },
    )
    .await
    .expect("the first send is within the host-workdir limit");

    // 第 2 次:只有宿主那份(1)会触顶;若误读项目根(3)则仍会放行。
    let err = run_lead_action(
        &h,
        &project,
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "第二条".into(),
        },
    )
    .await
    .expect_err("the second send must trip the host-workdir limit of 1");
    assert!(
        err.contains("连续自动交互上限（1 次）"),
        "the limit must come from the host workdir, got {err}"
    );
    h.shutdown().await;
}

/// `lead_create_thread` 带 `initial_message` 时同样必须向客户端广播
/// `turn/started`、`thread/status/updated(running)` 和首条 `userMessage` 气泡，
/// 否则界面在首轮跑完前看不到组长发出的第一条消息。
#[tokio::test(flavor = "multi_thread")]
async fn lead_create_thread_with_initial_message_announces_turn_and_opening_user_item() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;

    let reply = run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::CreateThread {
            title: Some("实时气泡".into()),
            initial_message: Some("先看测试".into()),
            role: None,
        },
    )
    .await
    .expect("create thread with initial_message must succeed");
    let payload: serde_json::Value = serde_json::from_str(&reply).expect("reply is JSON");
    let thread_id = payload["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();

    let started = read_notification(&mut h, "turn/started").await;
    assert_eq!(started["params"]["thread_id"], thread_id);
    let turn_id = started["params"]["turn_id"]
        .as_str()
        .expect("turn_id")
        .to_string();

    let opening = read_notification(&mut h, "item/started").await;
    assert_eq!(opening["params"]["thread_id"], thread_id);
    assert_eq!(opening["params"]["item"]["type"], "userMessage");
    assert_eq!(opening["params"]["item"]["id"], format!("user-{turn_id}"));
    assert_eq!(opening["params"]["item"]["text"], "[来自项目组长] 先看测试");

    wait_for_lead_turn_to_settle(dir.path(), &thread_id, &["[来自项目组长] 先看测试"]).await;
    h.shutdown().await;
}

/// `lead_send_message` 冷唤醒普通会话时同样必须广播 `turn/started` 与首条
/// `userMessage` 气泡，保证桌面端实时看到 `[来自项目组长]` 投递而非等落盘。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_cold_wake_announces_turn_and_opening_user_item() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;
    let tid = plant_plain_thread(dir.path(), "thread-cold-announce", "冷唤醒通知");

    run_lead_action(
        &h,
        dir.path(),
        crate::lead::LeadActionKind::SendMessage {
            thread_id: tid.clone(),
            message: "醒来干活".into(),
        },
    )
    .await
    .expect("cold send must succeed");

    let started = read_notification(&mut h, "turn/started").await;
    assert_eq!(started["params"]["thread_id"], tid);
    let turn_id = started["params"]["turn_id"]
        .as_str()
        .expect("turn_id")
        .to_string();

    let opening = read_notification(&mut h, "item/started").await;
    assert_eq!(opening["params"]["thread_id"], tid);
    assert_eq!(opening["params"]["item"]["type"], "userMessage");
    assert_eq!(opening["params"]["item"]["id"], format!("user-{turn_id}"));
    assert_eq!(opening["params"]["item"]["text"], "[来自项目组长] 醒来干活");

    wait_for_lead_turn_to_settle(dir.path(), &tid, &["[来自项目组长] 醒来干活"]).await;
    h.shutdown().await;
}

// ---- lead_create_thread: 权限/模型继承与角色路由（spec 2026-12-03）----

/// 驱动一次组长动作，但显式指定发起方组长 id。
///
/// 与 [`run_lead_action`] 同一投递通道，只是把 `from_lead_thread_id` 交给真正的
/// 组长，而不是占位串 `thread-lead-self`：主循环据此读取组长的内存权限与盘上
/// meta。既有 [`run_lead_action`] 保持不动，没有组长的用例继续用它。
async fn run_lead_action_from(
    h: &Harness,
    project: &std::path::Path,
    from_lead_thread_id: &str,
    kind: crate::lead::LeadActionKind,
) -> Result<String, String> {
    let project_key = crate::thread_store::ThreadStore::new(project).project_key();
    h.lead_action_inbox
        .send_and_wait_with_timeout(
            project_key,
            from_lead_thread_id.to_string(),
            kind,
            EVENT_WAIT,
        )
        .await
}

/// 在内存里构造一份"真实清单"（`models` / `default_model` / `subagent_model` /
/// `subagent_role_models`）交给调用方；写盘到工厂与 serve-loop 两条路径由
/// [`catalog_lead_harness`] 负责。
fn role_catalog(
    default_model: &str,
    subagent_model: Option<&str>,
    role_models: &[(yi_agent_core::subagent::task::SubagentRole, &str, &str)],
) -> yi_agent_runtime::models::ModelCatalog {
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
    let mut models = vec![
        ModelEntry {
            name: "LeadModel".to_string(),
            provider: ModelProvider::Openai,
            api_url: "http://127.0.0.1:9/v1".to_string(),
            model: "m-lead".to_string(),
            api_key: "k".to_string(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        },
        ModelEntry {
            name: "DefaultModel".to_string(),
            provider: ModelProvider::Openai,
            api_url: "http://127.0.0.1:9/v1".to_string(),
            model: "m-default".to_string(),
            api_key: "k".to_string(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        },
    ];
    if subagent_model.is_some() {
        models.push(ModelEntry {
            name: "CheapSub".to_string(),
            provider: ModelProvider::Openai,
            api_url: "http://127.0.0.1:9/v1".to_string(),
            model: "m-cheap".to_string(),
            api_key: "k".to_string(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        });
    }
    for (_, name, model) in role_models {
        if models.iter().any(|m| m.name == *name) {
            continue;
        }
        models.push(ModelEntry {
            name: (*name).to_string(),
            provider: ModelProvider::Openai,
            api_url: "http://127.0.0.1:9/v1".to_string(),
            model: (*model).to_string(),
            api_key: "k".to_string(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        });
    }
    ModelCatalog {
        models,
        default_model: Some(default_model.to_string()),
        subagent_model: subagent_model.map(str::to_string),
        subagent_role_models: role_models
            .iter()
            .map(|(role, name, _)| (*role, (*name).to_string()))
            .collect(),
    }
}

/// 构造一份带真实清单的 harness：工厂与 serve-loop 两个读者都指向同一份清单。
///
/// 关键手法同 `model_settings.rs`：先建自己的 `dir/models.json` 给工厂的
/// `CatalogWatcher`，再用 `Harness::with_config_and_lead` 起宿主，最后把同一份
/// 清单写进 `h._models_dir/models.json`（serve-loop 的 `models_path` 只在构造时
/// 才诞生，无法提前指过去）。两处内容一致，故 `create_thread` 的模型解析与
/// 建出 agent 的生效模型来自同一份配置。
async fn catalog_lead_harness(
    catalog: &yi_agent_runtime::models::ModelCatalog,
) -> (Harness, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    yi_agent_runtime::models::save_catalog_to(&models_path, catalog).unwrap();

    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.provider = "openai".to_string();
    cfg.api_key = "k".to_string();

    let watcher = yi_agent_runtime::models::CatalogWatcher::new(models_path.clone());
    let factory = production_factory(cfg.clone(), test_theme(), Arc::clone(&watcher));
    let h = Harness::with_config_and_lead(cfg, factory, PERMISSION_TIMEOUT, true).await;
    // serve-loop 的清单路径与工厂不同，构造后补写同一份内容。
    yi_agent_runtime::models::save_catalog_to(&h._models_dir.path().join("models.json"), catalog)
        .unwrap();
    (h, dir)
}

/// 权限模式严格快照继承：组长 `Normal` 建出的会话是 `Normal`，切到 `Yolo` 后
/// 新建的是 `Yolo`，且**旧会话不受影响**（快照语义）。
#[tokio::test(flavor = "multi_thread")]
async fn lead_create_thread_inherits_lead_permission_mode_normal_and_yolo() {
    let (mut h, dir) = isolated_lead_harness().await;
    initialize(&mut h).await;

    // 组长落盘并经 resume 进入内存（内存权限开关最权威）。
    let lead = rpc(&mut h, 2, "thread/lead", json!({})).await;
    let lead_id = lead["result"]["thread_id"]
        .as_str()
        .expect("thread/lead must answer with a thread_id")
        .to_string();
    let resumed = rpc(
        &mut h,
        3,
        "thread/resume",
        json!({ "threadId": lead_id.clone() }),
    )
    .await;
    assert!(
        resumed.get("error").is_none(),
        "resume must succeed: {resumed}"
    );

    // 组长默认 Normal → 新会话 Normal。
    let reply_normal = run_lead_action_from(
        &h,
        dir.path(),
        &lead_id,
        crate::lead::LeadActionKind::CreateThread {
            title: Some("normal 继承".into()),
            initial_message: None,
            role: None,
        },
    )
    .await
    .expect("create thread while lead is Normal must succeed");
    let payload_normal: serde_json::Value =
        serde_json::from_str(&reply_normal).expect("reply is JSON");
    assert_eq!(
        payload_normal["permission_mode"], "normal",
        "reply must report inherited Normal: {payload_normal}"
    );
    let normal_id = payload_normal["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();
    let store = crate::thread_store::ThreadStore::new(dir.path());
    assert_eq!(
        store
            .read_meta(&normal_id)
            .unwrap()
            .unwrap()
            .permission_mode,
        crate::thread_store::ThreadMode::Normal,
        "a Normal lead must create a Normal thread"
    );

    // 把组长切到 yolo（运行期开关 + 落盘）。
    let switched = rpc(
        &mut h,
        4,
        "thread/setPermissionMode",
        json!({ "threadId": lead_id.clone(), "mode": "yolo" }),
    )
    .await;
    assert!(
        switched.get("error").is_none(),
        "switch must succeed: {switched}"
    );

    // 组长 Yolo → 新会话 Yolo。
    let reply_yolo = run_lead_action_from(
        &h,
        dir.path(),
        &lead_id,
        crate::lead::LeadActionKind::CreateThread {
            title: Some("yolo 继承".into()),
            initial_message: None,
            role: None,
        },
    )
    .await
    .expect("create thread while lead is Yolo must succeed");
    let payload_yolo: serde_json::Value = serde_json::from_str(&reply_yolo).expect("reply is JSON");
    assert_eq!(
        payload_yolo["permission_mode"], "yolo",
        "reply must report inherited Yolo: {payload_yolo}"
    );
    let yolo_id = payload_yolo["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();
    assert_eq!(
        store.read_meta(&yolo_id).unwrap().unwrap().permission_mode,
        crate::thread_store::ThreadMode::Yolo,
        "a Yolo lead must create a Yolo thread"
    );

    // 快照语义：先建的会话不因组长后来切换而改变。
    assert_eq!(
        store
            .read_meta(&normal_id)
            .unwrap()
            .unwrap()
            .permission_mode,
        crate::thread_store::ThreadMode::Normal,
        "switching the lead must not mutate an already-created thread"
    );

    h.shutdown().await;
}

/// 模型与推理参数继承：不传 role 时新会话沿用组长的 `model_ref`、生效 model、
/// `reasoning_effort` 与 `preserve_thinking`。
#[tokio::test(flavor = "multi_thread")]
async fn lead_create_thread_inherits_lead_model_and_reasoning_settings() {
    let catalog = role_catalog("DefaultModel", None, &[]);
    let (mut h, dir) = catalog_lead_harness(&catalog).await;
    initialize(&mut h).await;

    let lead = rpc(&mut h, 2, "thread/lead", json!({})).await;
    let lead_id = lead["result"]["thread_id"]
        .as_str()
        .expect("thread/lead must answer with a thread_id")
        .to_string();
    let store = crate::thread_store::ThreadStore::new(dir.path());
    store.set_model_ref(&lead_id, Some("LeadModel")).unwrap();
    store.set_reasoning_effort(&lead_id, Some("high")).unwrap();
    store.set_preserve_thinking(&lead_id, false).unwrap();

    let reply = run_lead_action_from(
        &h,
        dir.path(),
        &lead_id,
        crate::lead::LeadActionKind::CreateThread {
            title: Some("模型继承".into()),
            initial_message: None,
            role: None,
        },
    )
    .await
    .expect("create thread inheriting the lead model must succeed");
    let payload: serde_json::Value = serde_json::from_str(&reply).expect("reply is JSON");
    let thread_id = payload["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();
    assert_eq!(payload["model"], "m-lead", "reply model: {payload}");
    assert_eq!(
        payload["model_ref"], "LeadModel",
        "reply model_ref: {payload}"
    );

    let meta = store.read_meta(&thread_id).unwrap().unwrap();
    assert_eq!(meta.model_ref.as_deref(), Some("LeadModel"));
    assert_eq!(meta.model, "m-lead");
    assert_eq!(meta.reasoning_effort.as_deref(), Some("high"));
    assert!(
        !meta.preserve_thinking,
        "inherited preserve_thinking must be false"
    );

    h.shutdown().await;
}

/// 角色路由与回落：命中 `subagent_role_models[role]` 且条目有效时用该模型并清空
/// 推理覆盖；未配置角色回落组长模型，**绝不**落入 `subagent_model`。
#[tokio::test(flavor = "multi_thread")]
async fn lead_create_thread_routes_by_role_and_falls_back_to_lead_skipping_subagent_model() {
    use yi_agent_core::subagent::task::SubagentRole;
    let catalog = role_catalog(
        "DefaultModel",
        Some("CheapSub"),
        &[(SubagentRole::Coding, "CoderModel", "m-coder")],
    );
    let (mut h, dir) = catalog_lead_harness(&catalog).await;
    initialize(&mut h).await;

    let lead = rpc(&mut h, 2, "thread/lead", json!({})).await;
    let lead_id = lead["result"]["thread_id"]
        .as_str()
        .expect("thread/lead must answer with a thread_id")
        .to_string();
    let store = crate::thread_store::ThreadStore::new(dir.path());
    store.set_model_ref(&lead_id, Some("LeadModel")).unwrap();
    store.set_reasoning_effort(&lead_id, Some("high")).unwrap();
    store.set_preserve_thinking(&lead_id, false).unwrap();

    // role = Coding：命中 CoderModel，清空推理覆盖、preserve_thinking 复位 true。
    let reply = run_lead_action_from(
        &h,
        dir.path(),
        &lead_id,
        crate::lead::LeadActionKind::CreateThread {
            title: Some("角色路由".into()),
            initial_message: None,
            role: Some(SubagentRole::Coding),
        },
    )
    .await
    .expect("role-routed create must succeed");
    let payload: serde_json::Value = serde_json::from_str(&reply).expect("reply is JSON");
    assert_eq!(payload["model"], "m-coder", "reply model: {payload}");
    assert_eq!(
        payload["model_ref"], "CoderModel",
        "reply model_ref: {payload}"
    );
    let routed_id = payload["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();
    let routed = store.read_meta(&routed_id).unwrap().unwrap();
    assert_eq!(routed.model_ref.as_deref(), Some("CoderModel"));
    assert_eq!(routed.model, "m-coder");
    assert_eq!(
        routed.reasoning_effort, None,
        "role routing must drop the lead effort"
    );
    assert!(
        routed.preserve_thinking,
        "role routing must reset preserve_thinking to true"
    );

    // role = Explore（未配置）：回落组长模型，而不是 CheapSub（subagent_model）。
    let reply = run_lead_action_from(
        &h,
        dir.path(),
        &lead_id,
        crate::lead::LeadActionKind::CreateThread {
            title: Some("角色回落".into()),
            initial_message: None,
            role: Some(SubagentRole::Explore),
        },
    )
    .await
    .expect("unconfigured role must fall back, not fail");
    let payload: serde_json::Value = serde_json::from_str(&reply).expect("reply is JSON");
    assert_eq!(
        payload["model"], "m-lead",
        "fallback must be the lead model: {payload}"
    );
    assert_eq!(
        payload["model_ref"], "LeadModel",
        "fallback model_ref: {payload}"
    );
    let fallback_id = payload["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();
    let fallback = store.read_meta(&fallback_id).unwrap().unwrap();
    assert_eq!(fallback.model_ref.as_deref(), Some("LeadModel"));
    assert_eq!(fallback.model, "m-lead");
    assert_eq!(fallback.reasoning_effort.as_deref(), Some("high"));
    assert!(!fallback.preserve_thinking);
    assert_ne!(
        fallback.model, "m-cheap",
        "an unconfigured role must never fall into subagent_model"
    );

    h.shutdown().await;
}

// ===================== Task 4: 竞态降级 + 计数精确归还 =====================
//
// 这两条用例**不经过主循环**去断言「新开一轮」——主循环的 `FallbackPrompt`
// → `deliver_prompt_to_thread` 合并路径由热空闲用例与 launcher 的既有覆盖
// 保障。这里要钉的是 driver 侧的契约：消息没被消费时不能静默丢失，必须以
// `TurnEvent::FallbackPrompt` 交出，并且 `in_flight_interjections` 一定归零。
// 直接驱动 `run_thread_driver` 是唯一能精确观察计数器的方式（主循环的
// `threads` 表是局部量，测试拿不到）。

/// 第一轮阻塞在 `call_stream` 中（可被 `turn/interrupt` 取消），第二轮立即
/// 返回。用来复现「组长插话投递后、被消费前，本轮恰被取消」的竞态。
struct CancelFirstTurnProvider {
    calls: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl yi_agent_core::Provider for CancelFirstTurnProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::{ProviderEvent as E, StopReason};
        // 标题请求不是对话轮，不参与编号，否则首轮会错位。
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(futures::stream::iter(vec![
                E::TextDelta("t".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            // 第一轮：停在这里直到被放行或被取消（`select!` 的另一臂是 cancel）。
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(futures::stream::iter(vec![
            E::TextDelta("ok".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed())
    }
}

fn cancel_first_turn_factory(
    provider: Arc<CancelFirstTurnProvider>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &std::path::Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    let provider: Arc<dyn yi_agent_core::Provider> = provider;
    move |session, cwd, mode, ctx| {
        build_test_agent_with_provider(Arc::clone(&provider), session, cwd, mode, ctx)
    }
}

/// 一个用于 driver 级用例的线程装配结果：driver 句柄 + 投递端 + 计数器。
struct RaceDriver {
    prompt_tx: tokio::sync::mpsc::Sender<TurnPrompt>,
    interrupt_tx: tokio::sync::mpsc::Sender<String>,
    interject_tx: tokio::sync::mpsc::Sender<InterjectionRequest>,
    in_flight: Arc<AtomicUsize>,
    turn_rx: tokio::sync::mpsc::Receiver<TurnEvent>,
    client_r: BufReader<tokio::io::DuplexStream>,
    handle: tokio::task::JoinHandle<()>,
    _store_dir: tempfile::TempDir,
}

fn spawn_race_driver<F>(build: F) -> RaceDriver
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
    let (prompt_tx, prompt_rx) = tokio::sync::mpsc::channel::<TurnPrompt>(8);
    let (interrupt_tx, interrupt_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (interject_tx, interject_rx) = tokio::sync::mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, turn_rx) = tokio::sync::mpsc::channel::<TurnEvent>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(crate::thread_store::ThreadStore::new(store_dir.path()));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let (_session_tx, session_rx) = tokio::sync::mpsc::channel::<SessionCommand>(8);
    let built = build(
        None,
        std::path::Path::new("/tmp"),
        crate::thread_store::ThreadMode::Normal,
        &crate::server::SessionAssembleContext::default(),
    )
    .unwrap();
    let handle = tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: "thread-race".into(),
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::clone(&in_flight),
            session_rx,
            turn_tx,
            decision_tx: None,
            subagent_rx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        },
        services: DriverServices {
            hub,
            client,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permission_timeout: Duration::from_secs(60),
            approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
            perm_seq: Arc::new(AtomicU64::new(1)),
            catalog: None,
            store,
            status: ThreadSession::new_status(),
            mcp: None,
            mcp_workdir: std::env::temp_dir(),
            side_source: None,
            reattacher: None,
            context_inspector: crate::session::empty_context_inspector(),
            active_ledger: None,
            extra_session_env: Vec::new(),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            title_model_source: None,
        },
        runtime: DriverRuntime {
            agent: built.agent,
            provider: built.provider,
            config: built.config,
        },
    }));

    RaceDriver {
        prompt_tx,
        interrupt_tx,
        interject_tx,
        in_flight,
        turn_rx,
        client_r: BufReader::new(client_r),
        handle,
        _store_dir: store_dir,
    }
}

fn race_turn_prompt(turn_id: &str) -> TurnPrompt {
    TurnPrompt {
        turn_id: turn_id.into(),
        prompt: "work".into(),
        activate: None,
        attachments: Vec::new(),
        image_blocks: Vec::new(),
        image_refs: Vec::new(),
        display_text: "work".into(),
        links: Vec::new(),
        quotes: Vec::new(),
        started_at: None,
        started_instant: None,
        recovery: None,
    }
}

/// 读到本轮的 `turn/completed`，返回其 status。
async fn race_read_completed(client_r: &mut BufReader<tokio::io::DuplexStream>) -> String {
    for _ in 0..200 {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for a driver frame")
            .unwrap();
        if n == 0 {
            panic!("driver closed the writer before turn/completed");
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            return v["params"]["status"]
                .as_str()
                .unwrap_or_default()
                .to_string();
        }
    }
    panic!("the driver never emitted turn/completed");
}

/// 竞态点 B/C：一轮运行中投递的组长插话，在被消费前本轮被取消——driver 必须
/// 以 `TurnEvent::FallbackPrompt` 把文本交回（而不是静默丢弃或退回草稿框），
/// 并归还计数。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_interjection_falls_back_to_new_turn_on_cancel() {
    let provider = Arc::new(CancelFirstTurnProvider {
        calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let mut d = spawn_race_driver(cancel_first_turn_factory(Arc::clone(&provider)));

    // 第一轮开跑，等它进入 provider（此时 driver 内层 `select!` 已就绪接收插话）。
    d.prompt_tx.send(race_turn_prompt("turn-1")).await.unwrap();
    tokio::time::timeout(EVENT_WAIT, provider.entered.notified())
        .await
        .expect("the first turn must reach the provider");

    // 组长投递：计数先 +1（模拟 launcher 的预占），再投一条受计数、要求降级的插话。
    assert!(crate::session::try_reserve_in_flight(
        &d.in_flight,
        crate::session::INTERJECTION_IN_FLIGHT_CAP
    ));
    d.interject_tx
        .send(InterjectionRequest {
            turn_id: "turn-1".into(),
            interjection_id: "lead-ij-1".into(),
            text: "[来自项目组长] 别停".into(),
            display_text: "[来自项目组长] 别停".into(),
            links: Vec::new(),
            fallback_to_new_turn: true,
            counted: true,
        })
        .await
        .unwrap();

    // 让 driver 先吸收这条插话进 inbox，再取消本轮，确保是「已收下但未消费」。
    tokio::time::sleep(Duration::from_millis(100)).await;
    d.interrupt_tx.try_send("turn-1".into()).unwrap();

    let status = race_read_completed(&mut d.client_r).await;
    assert_eq!(status, "interrupted", "the first turn must be cancelled");

    // 取消后：driver 必须发 FallbackPrompt（不是 Finished 之外的静默丢帧）。
    let mut fallback = None;
    for _ in 0..20 {
        match tokio::time::timeout(EVENT_WAIT, d.turn_rx.recv()).await {
            Ok(Some(TurnEvent::FallbackPrompt { thread_id, text })) => {
                fallback = Some((thread_id, text));
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => break,
        }
    }
    let (thread_id, text) =
        fallback.expect("an unconsumed lead interjection must become a FallbackPrompt");
    assert_eq!(thread_id, "thread-race");
    assert_eq!(text, "[来自项目组长] 别停");

    assert_eq!(
        d.in_flight.load(Ordering::SeqCst),
        0,
        "the in-flight counter must be returned once the interjection falls back"
    );

    drop(d.prompt_tx);
    drop(d.interrupt_tx);
    drop(d.interject_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, d.handle).await;
}

/// 竞态点 A：投递瞬间原轮刚好结束、driver 已回到空闲 `select!`。此时到达的
/// 组长插话必须降级为新开一轮（`TurnEvent::FallbackPrompt`），且计数归零、
/// 绝不发 `turn/interjectionsReturned`。
#[tokio::test(flavor = "multi_thread")]
async fn lead_send_message_interjection_falls_back_when_arriving_at_idle_boundary() {
    let provider = Arc::new(CancelFirstTurnProvider {
        calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let mut d = spawn_race_driver(cancel_first_turn_factory(Arc::clone(&provider)));

    // 不启动任何一轮：driver 停在空闲 `select!`。直接投一条「指向已消失 turn」
    // 的受计数降级插话，模拟 TOCTOU 竞态。
    assert!(crate::session::try_reserve_in_flight(
        &d.in_flight,
        crate::session::INTERJECTION_IN_FLIGHT_CAP
    ));
    d.interject_tx
        .send(InterjectionRequest {
            turn_id: "stale-turn".into(),
            interjection_id: "lead-ij-idle".into(),
            text: "[来自项目组长] 空闲到达".into(),
            display_text: "[来自项目组长] 空闲到达".into(),
            links: Vec::new(),
            fallback_to_new_turn: true,
            counted: true,
        })
        .await
        .unwrap();

    let fallback = tokio::time::timeout(EVENT_WAIT, d.turn_rx.recv())
        .await
        .expect("the idle driver must answer with a TurnEvent")
        .expect("the driver must stay alive");
    match fallback {
        TurnEvent::FallbackPrompt { thread_id, text } => {
            assert_eq!(thread_id, "thread-race");
            assert_eq!(text, "[来自项目组长] 空闲到达");
        }
        TurnEvent::Finished { thread_id, turn_id } => panic!(
            "an idle-boundary lead interjection must fall back, got Finished {{ {thread_id}, {turn_id} }}"
        ),
    }

    assert_eq!(
        d.in_flight.load(Ordering::SeqCst),
        0,
        "the idle-release path must return the reserved slot"
    );

    drop(d.prompt_tx);
    drop(d.interrupt_tx);
    drop(d.interject_tx);
    let _ = tokio::time::timeout(EVENT_WAIT, d.handle).await;
}
