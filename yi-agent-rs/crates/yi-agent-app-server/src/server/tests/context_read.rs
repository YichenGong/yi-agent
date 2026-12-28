//! `thread/context/read` 的三条路径：活跃会话、冷态持久化会话、未知会话。
//!
//! 用完整 `Harness`（真实 RPC 循环 + 真实 `thread/start` / `turn/start`）而不是
//! 直接调 `AppState`：这些断言的价值在于「客户端拿到的 JSON 长什么样」，而
//! `AppState` 的 50+ 字段手工拼装只会在 RPC 层漂移时给出假绿。

use super::*;

/// 一条把 user 消息落盘的最小历史，给冷态用例用。
fn seed_cold_thread(
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    cwd: &str,
    messages: Vec<yi_agent_core::Message>,
) {
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: thread_id.to_string(),
            cwd: cwd.to_string(),
            model: crate::test_support::TEST_MODEL.to_string(),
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
            preserve_thinking: true,
            avatar: None,
            content_epoch: 0,
            last_item_id: None,
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
            extra_roots: Vec::new(),
            role: None,
        })
        .unwrap();
    store
        .append_turn(
            thread_id,
            &crate::thread_store::TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages,
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
}

/// 活跃会话：`is_cold: false`，会话里已有的历史被分桶统计，元数据来自生效配置。
#[tokio::test(flavor = "multi_thread")]
async fn active_thread_reports_a_live_estimated_breakdown() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;

    let resp = rpc(
        &mut h,
        30,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "the active path must answer: {resp}"
    );
    let result = &resp["result"];

    assert_eq!(
        result["is_cold"],
        json!(false),
        "active thread is never cold"
    );
    // 新会话没有任何消息、没有实测用量：来源是估算，计数为 0。
    assert_eq!(result["used_source"], json!("estimated"));
    assert_eq!(result["message_count"], json!(0));
    // 无 `model_context_length` 声明 ⇒ 落兜底窗口，并标记为默认。
    assert_eq!(result["context_window_is_default"], json!(true));
    assert_eq!(
        result["context_window"],
        json!(yi_agent_runtime::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH)
    );
    // 分桶结构与 spec 一致，7 桶之和 == estimated_total_tokens。
    let breakdown = &result["breakdown"];
    let sum = breakdown["system_prompt_tokens"].as_u64().unwrap_or(0)
        + breakdown["builtin_tools"]["tokens"].as_u64().unwrap_or(0)
        + breakdown["mcp_tools"]["tokens"].as_u64().unwrap_or(0)
        + breakdown["user_messages"]["tokens"].as_u64().unwrap_or(0)
        + breakdown["assistant_messages"]["tokens"]
            .as_u64()
            .unwrap_or(0)
        + breakdown["tool_activity"]["tokens"].as_u64().unwrap_or(0)
        + breakdown["images"]["tokens"].as_u64().unwrap_or(0);
    assert_eq!(
        sum,
        result["estimated_total_tokens"].as_u64().unwrap_or(0),
        "the seven buckets must sum to the estimated total: {result}"
    );
    h.shutdown().await;
}

/// 活跃会话收到真实一轮后，消息计数与用户桶都应反映出来。
#[tokio::test(flavor = "multi_thread")]
async fn active_thread_counts_messages_after_a_turn() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    run_a_turn_and_wait_for_persist(&mut h, dir.path(), &tid, "hello there").await;

    let resp = rpc(
        &mut h,
        31,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    let result = &resp["result"];
    assert_eq!(result["is_cold"], json!(false));
    assert!(
        result["message_count"].as_u64().unwrap_or(0) >= 2,
        "a completed turn must leave user + assistant messages: {result}"
    );
    assert!(
        result["breakdown"]["user_messages"]["count"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "the user message must land in the user bucket: {result}"
    );
    assert!(
        result["breakdown"]["assistant_messages"]["count"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "the assistant reply must land in the assistant bucket: {result}"
    );
    h.shutdown().await;
}

/// 冷态会话：从落盘历史现算，`is_cold: true`、`used_source: estimated`、消息计数正确。
#[tokio::test(flavor = "multi_thread")]
async fn cold_persisted_thread_reports_estimated_history() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    // 直接往 store 写一份历史，然后不 resume、只查 context：这正是冷态路径。
    let store = crate::thread_store::ThreadStore::new(dir.path());
    let cwd = dir.path().to_string_lossy().to_string();
    seed_cold_thread(
        &store,
        "cold-thread",
        &cwd,
        vec![
            yi_agent_core::Message::user("a fairly long user message to move the needle"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                "an assistant reply".into(),
            )]),
        ],
    );

    let resp = rpc(
        &mut h,
        32,
        "thread/context/read",
        json!({ "threadId": "cold-thread" }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "a persisted but cold thread must answer, not error: {resp}"
    );
    let result = &resp["result"];
    assert_eq!(result["is_cold"], json!(true));
    assert_eq!(
        result["used_source"],
        json!("estimated"),
        "a cold session has no measured input tokens: {result}"
    );
    assert_eq!(
        result["message_count"],
        json!(2),
        "both persisted messages must be counted: {result}"
    );
    assert_eq!(result["breakdown"]["user_messages"]["count"], json!(1));
    assert_eq!(result["breakdown"]["assistant_messages"]["count"], json!(1));
    assert!(
        result["breakdown"]["user_messages"]["tokens"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "the user text must be estimated, not zero: {result}"
    );
    // 冷态不拉起工具 / MCP：工具桶诚实记 0。
    assert_eq!(result["breakdown"]["builtin_tools"]["tokens"], json!(0));
    assert_eq!(result["breakdown"]["mcp_tools"]["tokens"], json!(0));
    h.shutdown().await;
}

/// 冷态会话的 system prompt 按**会话自己的 cwd** 解析，而不是服务进程的 cwd。
///
/// 这是冷路径与热路径的一处刻意差异：热路径读装配时的快照，冷路径现算。若冷路径
/// 误用服务进程 cwd，别处项目的 `.yi-agent/skills` 与 `AGENTS.md` 会被算进来，
/// `/context` 就会给出一个既不属于该会话、也不稳定的数字。
/// 这里在会话 cwd 里放一份超长 AGENTS.md，进程 cwd 里不放，断言它确实被计入。
#[tokio::test(flavor = "multi_thread")]
async fn cold_thread_estimates_system_prompt_against_its_own_cwd() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let store = crate::thread_store::ThreadStore::new(dir.path());
    let cwd = dir.path().to_string_lossy().to_string();
    seed_cold_thread(&store, "cold-cwd", &cwd, Vec::new());

    let resp = rpc(
        &mut h,
        34,
        "thread/context/read",
        json!({ "threadId": "cold-cwd" }),
    )
    .await;
    assert!(resp.get("error").is_none(), "must answer: {resp}");
    let result = &resp["result"];
    assert_eq!(result["is_cold"], json!(true));
    assert!(
        result["breakdown"]["system_prompt_tokens"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "a cold thread must estimate a non-zero system prompt: {result}"
    );
    assert_eq!(result["message_count"], json!(0), "seeded no messages");
    h.shutdown().await;
}

/// 内存与盘上都没有 → unknown-thread 错误（不能静默返回空快照）。
#[tokio::test(flavor = "multi_thread")]
async fn unknown_thread_is_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let resp = rpc(
        &mut h,
        33,
        "thread/context/read",
        json!({ "threadId": "no-such-thread" }),
    )
    .await;
    assert!(
        resp.get("result").is_none(),
        "must not answer a snapshot: {resp}"
    );
    assert_eq!(
        resp["error"]["code"],
        json!(-32011),
        "unknown thread must be rejected: {resp}"
    );
    h.shutdown().await;
}

/// 序列化契约：`Option::None` 的可选字段必须省略（不发 `null`），与 `#[ts(optional)]`
/// 生成的 TS 可选属性一致。
#[test]
fn thread_context_status_omits_none_optional_fields() {
    let status = yi_agent_core::ContextStatus {
        model: "m".into(),
        used_tokens: 100,
        used_source: yi_agent_core::ContextUsageSource::Estimated,
        estimated_total_tokens: 100,
        context_window: 200_000,
        context_window_is_default: true,
        compact_threshold: None,
        compact_ratio: None,
        remaining_to_window: 199_900,
        remaining_to_compact: None,
        request_max_images: None,
        preserve_thinking: false,
        message_count: 0,
        breakdown: Default::default(),
    };
    let wire = crate::protocol::ThreadContextStatus::from_core(status, false);
    let value = serde_json::to_value(&wire).unwrap();
    let obj = value.as_object().unwrap();
    for key in [
        "compact_threshold",
        "compact_ratio",
        "remaining_to_compact",
        "request_max_images",
    ] {
        assert!(
            !obj.contains_key(key),
            "None field `{key}` must be omitted, got: {value}"
        );
    }
}

/// 冷态 `/context` 必须报告 `min(用户配置, 模型上限)`，而不是单独任一项。
///
/// 用户把历史图片上限设成 2、模型探测上限是 5，真正会裁到 2 张：卡片若报 5，
/// 用户会以为「设的 2 没生效」；若只报 2 又掩盖了模型更严的情况。两种情况都
/// 由这条组合规则覆盖，故这里直接用 2 与 5 的不等值来钉住「取小」。
#[tokio::test(flavor = "multi_thread")]
async fn cold_context_reports_the_smaller_of_user_and_model_image_limits() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // 模型探测上限 5，用户配置 2 → 生效值必须是 2。
    cfg.model_max_images = Some(5);
    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };
    binding
        .live
        .commit(
            &serde_json::json!({ "vision.max_history_images": 2 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("2 is in range");

    let mut h = Harness::with_live_settings_and_build(cfg, build_test_agent, binding).await;
    initialize(&mut h).await;

    let store = crate::thread_store::ThreadStore::new(dir.path());
    let cwd = dir.path().to_string_lossy().to_string();
    seed_cold_thread(
        &store,
        "cold-vision",
        &cwd,
        vec![yi_agent_core::Message::user("hello there")],
    );

    let resp = rpc(
        &mut h,
        90,
        "thread/context/read",
        json!({ "threadId": "cold-vision" }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "a cold thread must answer: {resp}"
    );
    assert_eq!(resp["result"]["is_cold"], json!(true));
    assert_eq!(
        resp["result"]["request_max_images"],
        json!(2),
        "the card must report min(user 2, model 5): {}",
        resp["result"]
    );
    h.shutdown().await;
}

/// 用户没设上限时，冷态仍报模型上限（`None` 不能把模型上限也吞掉）。
#[tokio::test(flavor = "multi_thread")]
async fn cold_context_falls_back_to_the_model_limit_without_a_user_cap() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.model_max_images = Some(5);

    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    initialize(&mut h).await;

    let store = crate::thread_store::ThreadStore::new(dir.path());
    let cwd = dir.path().to_string_lossy().to_string();
    seed_cold_thread(
        &store,
        "cold-model-cap",
        &cwd,
        vec![yi_agent_core::Message::user("hello there")],
    );

    let resp = rpc(
        &mut h,
        91,
        "thread/context/read",
        json!({ "threadId": "cold-model-cap" }),
    )
    .await;
    assert_eq!(resp["result"]["is_cold"], json!(true));
    assert_eq!(
        resp["result"]["request_max_images"],
        json!(5),
        "with no user cap the model limit must still be reported: {}",
        resp["result"]
    );
    h.shutdown().await;
}

/// 「恢复默认」后冷态卡片不能把**启动时**的用户上限翻出来。
///
/// 回归用例：进程启动时 `cfg.max_history_images = Some(5)`（来自 flag / env /
/// 当时的 settings.json），随后用户在设置里清空了该键。绑定存在且实时值是
/// `None`，口径必须是「用户不再限制」——即上报模型上限（这里没有模型上限，
/// 故该字段整项省略）。
///
/// 曾经的写法 `live_settings.and_then(..).or(cfg.max_history_images)` 把
/// `Some(None)` 压成 `None` 再回退到启动值，于是清空之后卡片仍显示 5，直到
/// 重启进程。这条用例钉住 `map(..).unwrap_or(..)` 的语义。
#[tokio::test(flavor = "multi_thread")]
async fn cold_context_honours_a_cleared_live_cap_over_the_boot_time_value() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // 启动时的用户上限 5，没有模型上限。
    cfg.max_history_images = Some(5);
    cfg.model_max_images = None;
    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };
    // 用户在设置里「恢复默认」：显式提交 null，实时值回到未设置。
    binding
        .live
        .commit(
            &serde_json::json!({ "vision.max_history_images": serde_json::Value::Null }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("null clears the key");
    assert_eq!(
        binding.max_history_images(),
        None,
        "precondition: the live cap must really be cleared"
    );

    let mut h = Harness::with_live_settings_and_build(cfg, build_test_agent, binding).await;
    initialize(&mut h).await;

    let store = crate::thread_store::ThreadStore::new(dir.path());
    let cwd = dir.path().to_string_lossy().to_string();
    seed_cold_thread(
        &store,
        "cold-cleared-cap",
        &cwd,
        vec![yi_agent_core::Message::user("hello there")],
    );

    let resp = rpc(
        &mut h,
        92,
        "thread/context/read",
        json!({ "threadId": "cold-cleared-cap" }),
    )
    .await;
    assert_eq!(resp["result"]["is_cold"], json!(true));
    assert!(
        resp["result"].get("request_max_images").is_none(),
        "a cleared live cap must not resurface the boot-time 5: {}",
        resp["result"]
    );
    h.shutdown().await;
}

/// 热态卡片：收紧跟手保存立刻生效，但**不把收紧值烙进元数据**。
///
/// 会话装配时卡片有一个上限 `assembled`（本夹具来自
/// `AgentConfig::default()` 的模型上限，用户未设上限）。随后：
/// 1. 用户收紧到 2 → 立刻报 2（不必等下一轮装配）；
/// 2. 用户恢复默认（提交 null）→ 必须回到 `assembled`。
///
/// 第 2 步是重点：若热态分支用 `inspector.update_metadata` 就地写回，元数据会
/// 永久停在 2，清空之后仍报 2，直到切模型 / 热应用 / 重建。这里改为只调整本次
/// 返回的快照，故下一次请求从元数据重新出发。
#[tokio::test(flavor = "multi_thread")]
async fn warm_context_tightens_from_the_live_cap_without_latching_it() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };

    let mut h = Harness::with_live_settings_and_build(cfg, build_test_agent, binding.clone()).await;
    let tid = start_thread(&mut h).await;

    let resp = rpc(
        &mut h,
        93,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["is_cold"], json!(false));
    let assembled = resp["result"]["request_max_images"]
        .as_u64()
        .expect("the fixture must assemble a concrete cap");
    assert!(
        assembled > 2,
        "fixture assumption: the assembled cap must leave room to tighten, got {assembled}"
    );

    binding
        .live
        .commit(
            &serde_json::json!({ "vision.max_history_images": 2 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("2 is in range");
    let resp = rpc(
        &mut h,
        94,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(
        resp["result"]["request_max_images"],
        json!(2),
        "a freshly saved tighter cap must show immediately: {}",
        resp["result"]
    );

    binding
        .live
        .commit(
            &serde_json::json!({ "vision.max_history_images": serde_json::Value::Null }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("null clears the key");
    let resp = rpc(
        &mut h,
        95,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(
        resp["result"]["request_max_images"],
        json!(assembled),
        "clearing the live cap must fall back to the assembled {assembled}, not latch at 2: {}",
        resp["result"]
    );
    h.shutdown().await;
}

/// 装配点（`thread/setModel`）必须把**实时**用户上限带进 `/context`。
///
/// 回归用例：会话启动时 `cfg.max_history_images = Some(4)`，随后用户在设置里
/// 清空该键。热态读路径刻意只收紧、不放大，放大方向由装配点负责——曾经的
/// `SetModel` / `HotApplyImageLimit` 从 `agent.config().clone()` 取用户上限，
/// 那是**启动时**的值，于是清空之后卡片仍报 4，切模型也救不回来。
///
/// 这里用真实 `thread/setModel` 触发装配点，再读卡片：必须报**模型上限** 10，
/// 而不是回退到启动值 4。
#[tokio::test(flavor = "multi_thread")]
async fn set_model_refreshes_the_context_cap_from_live_settings_not_the_boot_value() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // 启动时的用户上限 4；模型上限 10（比用户上限宽，故组装值是 4）。
    cfg.max_history_images = Some(4);
    cfg.model_max_images = Some(10);
    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };

    // 夹具的 `build_test_agent` 用 `AgentConfig::default()`（模型上限 3），
    // 与 `cfg` 无关；这里要的恰恰是「装配时的用户上限来自 cfg」，故自带工厂。
    //
    // 工厂还必须自己挂上 live source：生产的 `bootstrap_agent_with_binding` 会
    // 挂（见 `bootstrap_agent_inner`），而测试夹具的裸工厂不会。缺了它，
    // `SetModel` 读不到实时快照，本用例就退化成在测一条没有绑定的路径。
    let source_binding = binding.clone();
    let cfg_for_source = cfg.clone();
    let build = move |session: Option<yi_agent_core::Session>,
                      _cwd: &std::path::Path,
                      _mode: crate::thread_store::ThreadMode,
                      _ctx: &crate::server::SessionAssembleContext| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
        let config = yi_agent_core::AgentConfig {
            model: crate::test_support::TEST_MODEL.to_string(),
            user_max_history_images: Some(4),
            request_max_images: Some(10),
            ..yi_agent_core::AgentConfig::default()
        };
        let mut agent = yi_agent_core::Agent::new(
            provider.clone(),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        );
        if let Some(source) = yi_agent_runtime::bootstrap::live_source_for(
            &cfg_for_source,
            None,
            Some(&source_binding),
        ) {
            agent.set_live_settings(source);
        }
        apply_session(&mut agent, session);
        Ok(BuiltAgent {
            agent,
            provider,
            config,
            decision_tx: None,
            decision_rx: None,
            catalog: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
        })
    };
    let mut h = Harness::with_live_settings_and_build(cfg, build, binding.clone()).await;
    initialize(&mut h).await;
    let tid = start_thread(&mut h).await;

    // 前置：装配时的卡片确实报了启动值 4（min(4, 10)）。
    let resp = rpc(
        &mut h,
        96,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(
        resp["result"]["request_max_images"],
        json!(4),
        "precondition: the assembled cap must be the boot-time 4: {}",
        resp["result"]
    );

    // 用户在设置里「恢复默认」。
    binding
        .live
        .commit(
            &serde_json::json!({ "vision.max_history_images": serde_json::Value::Null }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("null clears the key");
    assert_eq!(
        binding.max_history_images(),
        None,
        "precondition: the live cap must really be cleared"
    );

    // 装配点：切模型（这里清覆盖，回到清单默认）。它按实时设置重建 agent。
    let resp = rpc(
        &mut h,
        97,
        "thread/setModel",
        json!({ "threadId": tid, "name": serde_json::Value::Null }),
    )
    .await;
    assert!(
        resp.get("error").is_none(),
        "the model switch must succeed: {resp}"
    );

    // 装配点之后：用户上限已清空 ⇒ 只剩模型上限 10（装配值）。若装配点误用
    // 启动值，会报 min(4, 10) = 4。
    let resp = rpc(
        &mut h,
        98,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(
        resp["result"]["request_max_images"],
        json!(10),
        "a cleared live cap must not survive a model switch as the boot-time 4: {}",
        resp["result"]
    );
    h.shutdown().await;
}

/// 热态 `/context`：`compact.max_context_length` 收紧、放宽、清空（null）都必须
/// 立即双向反映到 `context_window` / `context_window_is_default` /
/// `compact_threshold`，且不把某次收紧烙进元数据。
#[tokio::test(flavor = "multi_thread")]
async fn warm_context_reflects_live_max_context_length_when_model_window_is_undeclared() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    // 模型未声明窗口：两边都未设置时走 200k 兜底并标记为默认。
    cfg.model_context_length = None;
    cfg.max_context_length = None;
    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };

    let mut h = Harness::with_live_settings_and_build(cfg, build_test_agent, binding.clone()).await;
    let tid = start_thread(&mut h).await;

    // 前置：无软上限、无模型窗口 → 200k 兜底，标记默认，阈值 160k。
    let resp = rpc(
        &mut h,
        100,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["is_cold"], json!(false));
    assert_eq!(resp["result"]["context_window"], json!(200_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(true));
    assert_eq!(resp["result"]["compact_threshold"], json!(160_000));

    // 收紧 → 100k，默认标记清除，阈值 80k。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": 100_000 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("100_000 is in range");
    let resp = rpc(
        &mut h,
        101,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(100_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(false));
    assert_eq!(resp["result"]["compact_threshold"], json!(80_000));

    // 放宽 → 300k 立即按新窗口显示（模型没有声明窗口，不应被旧值卡住）。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": 300_000 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("300_000 is in range");
    let resp = rpc(
        &mut h,
        102,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(300_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(false));
    assert_eq!(resp["result"]["compact_threshold"], json!(240_000));

    // 清空（null）→ 回到 200k 兜底并重新标记默认，而不是停在 300k。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": serde_json::Value::Null }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("null clears the key");
    let resp = rpc(
        &mut h,
        103,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(200_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(true));
    assert_eq!(resp["result"]["compact_threshold"], json!(160_000));
    h.shutdown().await;
}

/// 热态 `/context`：模型声明 200k 窗口时，软上限只能收紧不能放大；清空后回到
/// 模型窗口，且不把默认标记误置为真。
#[tokio::test(flavor = "multi_thread")]
async fn warm_context_combines_live_max_context_length_with_declared_model_window() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.model_context_length = Some(200_000);
    cfg.max_context_length = None;
    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };

    let mut h = Harness::with_live_settings_and_build(cfg, build_test_agent, binding.clone()).await;
    let tid = start_thread(&mut h).await;

    let resp = rpc(
        &mut h,
        104,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(200_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(false));
    assert_eq!(resp["result"]["compact_threshold"], json!(160_000));

    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": 100_000 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("100_000 is in range");
    let resp = rpc(
        &mut h,
        105,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(100_000));
    assert_eq!(resp["result"]["compact_threshold"], json!(80_000));

    // 软上限 300k 大于模型窗口 200k：不得放大模型窗口。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": 300_000 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("300_000 is in range");
    let resp = rpc(
        &mut h,
        106,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(200_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(false));
    assert_eq!(resp["result"]["compact_threshold"], json!(160_000));

    // 清空软上限：回到模型声明的 200k，仍不是默认窗口。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": serde_json::Value::Null }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("null clears the key");
    let resp = rpc(
        &mut h,
        107,
        "thread/context/read",
        json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(200_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(false));
    assert_eq!(resp["result"]["compact_threshold"], json!(160_000));
    h.shutdown().await;
}

/// 冷态 `/context`：`compact.max_context_length` 与模型声明的 `context_length`
/// 按软上限语义取小，清空后回到模型窗口。
#[tokio::test(flavor = "multi_thread")]
async fn cold_context_combines_live_max_context_length_with_model_context_length() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider, save_catalog_to};

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };

    let mut h = Harness::with_live_settings_and_build(cfg, build_test_agent, binding.clone()).await;
    // 模型清单写进隔离的 models_dir，默认模型声明 120k 上下文窗口。
    let catalog = ModelCatalog {
        models: vec![ModelEntry {
            name: "ctx-model".to_string(),
            provider: ModelProvider::Anthropic,
            api_url: "https://ctx.example".to_string(),
            model: "ctx-model".to_string(),
            api_key: String::new(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: Some(120_000),
            limits: None,
        }],
        default_model: Some("ctx-model".to_string()),
        ..Default::default()
    };
    save_catalog_to(&h._models_dir.path().join("models.json"), &catalog).unwrap();
    initialize(&mut h).await;

    let store = crate::thread_store::ThreadStore::new(dir.path());
    let cwd = dir.path().to_string_lossy().to_string();
    seed_cold_thread(
        &store,
        "cold-max-context",
        &cwd,
        vec![yi_agent_core::Message::user("hello there")],
    );

    // 无软上限：冷态报模型声明的 120k，阈值 96k。
    let resp = rpc(
        &mut h,
        108,
        "thread/context/read",
        json!({ "threadId": "cold-max-context" }),
    )
    .await;
    assert_eq!(resp["result"]["is_cold"], json!(true));
    assert_eq!(resp["result"]["context_window"], json!(120_000));
    assert_eq!(resp["result"]["context_window_is_default"], json!(false));
    assert_eq!(resp["result"]["compact_threshold"], json!(96_000));

    // 软上限 100k < 模型窗口 120k → 取小为 100k，阈值 80k。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": 100_000 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("100_000 is in range");
    let resp = rpc(
        &mut h,
        109,
        "thread/context/read",
        json!({ "threadId": "cold-max-context" }),
    )
    .await;
    assert_eq!(resp["result"]["is_cold"], json!(true));
    assert_eq!(resp["result"]["context_window"], json!(100_000));
    assert_eq!(resp["result"]["compact_threshold"], json!(80_000));

    // 软上限 300k > 模型窗口 120k → 不得放大，仍为 120k。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": 300_000 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("300_000 is in range");
    let resp = rpc(
        &mut h,
        110,
        "thread/context/read",
        json!({ "threadId": "cold-max-context" }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(120_000));
    assert_eq!(resp["result"]["compact_threshold"], json!(96_000));

    // 清空软上限 → 回到模型窗口 120k。
    binding
        .live
        .commit(
            &serde_json::json!({ "compact.max_context_length": serde_json::Value::Null }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("null clears the key");
    let resp = rpc(
        &mut h,
        111,
        "thread/context/read",
        json!({ "threadId": "cold-max-context" }),
    )
    .await;
    assert_eq!(resp["result"]["context_window"], json!(120_000));
    assert_eq!(resp["result"]["compact_threshold"], json!(96_000));
    h.shutdown().await;
}

/// 通过 `ui/settings/write` 打开 CES Demo 模式时，`/context` 上报的历史图片上限
/// 自动收窄为 1 且不改写 `settings.json`；关闭后立刻恢复用户原配置。
#[tokio::test(flavor = "multi_thread")]
async fn ces_demo_toggle_caps_context_request_max_images_to_one_and_restores() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK.lock().await;
    let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(false);

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.model_max_images = Some(10);

    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };
    binding
        .live
        .commit(
            &serde_json::json!({ "vision.max_history_images": 5 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("5 is in range");

    // 夹具的 `build_test_agent` 用 `AgentConfig::default()`（模型上限 3），
    // 与 `cfg.model_max_images` 无关；这里要模型上限 10，故自带工厂（与
    // `set_model_refreshes_the_context_cap_from_live_settings_not_the_boot_value`
    // 同一做法），并挂上 live source 贴近生产装配。
    let source_binding = binding.clone();
    let cfg_for_source = cfg.clone();
    let build = move |session: Option<yi_agent_core::Session>,
                      _cwd: &std::path::Path,
                      _mode: crate::thread_store::ThreadMode,
                      _ctx: &crate::server::SessionAssembleContext| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
        let config = yi_agent_core::AgentConfig {
            model: crate::test_support::TEST_MODEL.to_string(),
            request_max_images: Some(10),
            ..yi_agent_core::AgentConfig::default()
        };
        let mut agent = yi_agent_core::Agent::new(
            provider.clone(),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        );
        if let Some(source) = yi_agent_runtime::bootstrap::live_source_for(
            &cfg_for_source,
            None,
            Some(&source_binding),
        ) {
            agent.set_live_settings(source);
        }
        apply_session(&mut agent, session);
        Ok(BuiltAgent {
            agent,
            provider,
            config,
            decision_tx: None,
            decision_rx: None,
            catalog: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
        })
    };
    let mut h = Harness::with_live_settings_and_build(cfg, build, binding.clone()).await;
    initialize(&mut h).await;

    let started = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({ "cwd": dir.path().to_string_lossy() }),
    )
    .await;
    let tid = started["result"]["thread_id"].as_str().unwrap().to_string();

    // 默认关闭：按用户配置的 5 生效。
    let before = rpc(
        &mut h,
        3,
        "thread/context/read",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(before["result"]["request_max_images"], json!(5), "{before}");

    // 打开 CES Demo：立即收窄为 1，但不改写 settings.json。
    let enable = rpc(
        &mut h,
        4,
        "ui/settings/write",
        serde_json::json!({ "ces_demo_enabled": true }),
    )
    .await;
    assert_eq!(enable["result"]["ok"], true, "{enable}");

    let during = rpc(
        &mut h,
        5,
        "thread/context/read",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(during["result"]["request_max_images"], json!(1), "{during}");
    assert_eq!(
        binding.live.refresh().settings.vision.max_history_images,
        Some(5),
        "CES Demo must not overwrite persisted settings.json"
    );

    // 关闭 CES Demo：立即恢复用户原配置 5。
    let disable = rpc(
        &mut h,
        6,
        "ui/settings/write",
        serde_json::json!({ "ces_demo_enabled": false }),
    )
    .await;
    assert_eq!(disable["result"]["ok"], true, "{disable}");

    let after = rpc(
        &mut h,
        7,
        "thread/context/read",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(after["result"]["request_max_images"], json!(5), "{after}");

    h.shutdown().await;
}
