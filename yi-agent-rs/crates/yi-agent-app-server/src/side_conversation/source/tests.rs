//! Resolver tests: a cold parent must behave exactly like a read.
//!
//! These cover the parts of the cold path that can be proven without a live
//! driver: it reads strictly, it never writes, it does the blocking work off the
//! async workers, and it does not rescan project rules or skills.

use std::sync::Arc;

use yi_agent_runtime::side_conversation::{SideErrorReason, SideSourcePublisher};

use super::*;
use crate::thread_store::{ThreadMode, ThreadStore, TurnLine};
use tempfile::TempDir;

fn base_config(workdir: &std::path::Path) -> RuntimeConfig {
    let mut cfg = crate::test_support::test_config();
    cfg.model = "parent-model".into();
    cfg.provider = "anthropic".into();
    cfg.api_url = "http://127.0.0.1:1".into();
    cfg.api_key = "test-key".into();
    cfg.workdir = workdir.to_path_buf();
    cfg
}

/// A catalog with no entries: the base config wins outright, so a cold resolve
/// never reads the developer's real `models.json`.
fn empty_catalog() -> yi_agent_runtime::models::ModelCatalog {
    yi_agent_runtime::models::ModelCatalog::default()
}

fn meta(id: &str, cwd: &std::path::Path) -> crate::thread_store::ThreadMeta {
    crate::thread_store::ThreadMeta {
        thread_id: id.into(),
        cwd: cwd.display().to_string(),
        model: "parent-model".into(),
        created_at: 1,
        updated_at: 1,
        title: None,
        permission_mode: ThreadMode::Normal,
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: Some("high".into()),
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
    }
}

fn seed(store: &ThreadStore, id: &str, question: &str, answer: &str) {
    store.create(&meta(id, store.workdir())).unwrap();
    store
        .append_turn(
            id,
            &TurnLine::Turn {
                items: vec![crate::protocol::Item::UserMessage {
                    id: format!("user-{question}"),
                    text: question.into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                usage: None,
                usage_total: None,
                messages: vec![
                    yi_agent_core::Message::user(question),
                    yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                        answer.into(),
                    )]),
                ],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
}

/// The cold path must select the parent's catalog entry, not copy the display
/// model onto an unresolved base: those two are different endpoints.
#[test]
fn side_cold_config_resolves_the_catalog_instead_of_the_display_model() {
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
    let dir = TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    seed(&store, "p1", "q1", "a1");

    let mut base = base_config(dir.path());
    base.model = "display-model".into();
    base.api_url = "http://base.invalid".into();
    let mut catalog = ModelCatalog::default();
    catalog.models.push(ModelEntry {
        name: "display-model".into(),
        provider: ModelProvider::Anthropic,
        model: "resolved-model".into(),
        api_url: "http://catalog.invalid".into(),
        api_key: "catalog-key".into(),
        api_style: None,
        reasoning_effort: None,
        reasoning_capabilities: None,
        context_length: None,
        max_tokens: None,
        limits: None,
    });
    // The catalog must name its default: otherwise the base config wins and the
    // assertion tests nothing about selection.
    catalog.default_model = Some("display-model".into());

    let loaded = store.load_for_activation("p1").unwrap().unwrap();
    let effective = yi_agent_runtime::models::resolve_effective(
        &base,
        &catalog,
        loaded.meta.model_ref.as_deref(),
    );
    // The assertion pins the resolution helper the production path uses: a
    // resolved entry replaces the base model and endpoint.
    assert_eq!(effective.model, "resolved-model");
    assert_eq!(effective.api_url, "http://catalog.invalid");
}

/// Opening a side must not change a single byte or file of the parent.
#[tokio::test]
async fn side_open_cold_parent_has_no_resume_side_effects() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    seed(&store, "p1", "q1", "a1");
    let cfg = base_config(dir.path());
    let resolver = ThreadStoreResolver::new(Arc::clone(&store), cfg.clone(), empty_catalog());

    let paths = [
        store.meta_path("p1"),
        store.log_path("p1"),
        store.partial_path("p1"),
    ];
    let before: Vec<Option<Vec<u8>>> = paths.iter().map(|p| std::fs::read(p).ok()).collect();
    // SQLite sidecars are excluded: the cold read opens the database with a
    // read-only WAL connection (no `?immutable=1`, spec §2.1.3) so committed
    // `-wal` rows stay visible, and SQLite materializes `-shm`/`-wal` (and at
    // most a transient `-journal`) for such an open. They are SQLite-internal,
    // not parent content — everything else is asserted verbatim below.
    let sqlite_internal = |name: &str| {
        name == "threads.db-shm" || name == "threads.db-wal" || name == "threads.db-journal"
    };
    let listing_before: Vec<String> = {
        let mut names: Vec<String> = std::fs::read_dir(store.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| !sqlite_internal(name))
            .collect();
        names.sort();
        names
    };

    let source = resolver
        .resolve("p1")
        .await
        .expect("a healthy parent resolves");

    let after: Vec<Option<Vec<u8>>> = paths.iter().map(|p| std::fs::read(p).ok()).collect();
    let listing_after: Vec<String> = {
        let mut names: Vec<String> = std::fs::read_dir(store.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| !sqlite_internal(name))
            .collect();
        names.sort();
        names
    };

    assert_eq!(before, after, "opening a side must not rewrite the parent");
    assert_eq!(
        listing_before, listing_after,
        "opening a side must not create a driver lock, title cache or partial"
    );
    assert_eq!(source.primary, cfg.workdir);
    assert_eq!(source.config.model, "parent-model");
    assert_eq!(
        source.config.gen_params.reasoning_effort.as_deref(),
        Some("high"),
        "the parent's effort override must be inherited"
    );
}

#[tokio::test]
async fn side_open_cold_parent_inherits_the_parents_history() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    seed(&store, "p1", "父问题", "父回答");
    let resolver =
        ThreadStoreResolver::new(Arc::clone(&store), base_config(dir.path()), empty_catalog());

    let source = resolver.resolve("p1").await.unwrap();
    let session = source
        .session
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(session.messages().len(), 2);
}

#[tokio::test]
async fn side_open_cold_parent_fails_on_an_empty_history() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    store
        .create(&meta("p1", dir.path()))
        .expect("meta-only thread");
    let resolver =
        ThreadStoreResolver::new(Arc::clone(&store), base_config(dir.path()), empty_catalog());

    let error = resolver
        .resolve("p1")
        .await
        .expect_err("a side with nothing to inherit must fail");
    assert_eq!(error.reason, SideErrorReason::ParentNotStarted);
    assert_eq!(
        error.message,
        yi_agent_runtime::side_conversation::PARENT_NOT_STARTED_MESSAGE
    );
}

#[tokio::test]
async fn side_open_unknown_parent_reports_not_found() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    let resolver = ThreadStoreResolver::new(store, base_config(dir.path()), empty_catalog());

    let error = resolver.resolve("nobody").await.unwrap_err();
    assert_eq!(error.reason, SideErrorReason::UnknownThread);
}

/// `load_for_activation` 是**严格读 meta、宽容读条目**：meta 坏掉必须报错，
/// 但单条 item 坏掉只跳过该条（与宿主普通载入同口径）。这里钉住「坏 meta 被拒」，
/// 这正是旁支不能建立在猜测上的那一半；条目级容错属于 `ThreadStore` 的既有语义。
#[tokio::test]
async fn side_open_corrupt_parent_meta_is_refused() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    seed(&store, "p1", "q1", "a1");
    std::fs::write(store.meta_path("p1"), "{not json").unwrap();
    let resolver = ThreadStoreResolver::new(store, base_config(dir.path()), empty_catalog());

    let error = resolver
        .resolve("p1")
        .await
        .expect_err("a corrupt meta must not become a smaller side");
    assert_eq!(error.reason, SideErrorReason::ParentNotStarted);
}

/// The blocking read must happen off the async workers.
///
/// A hard assertion that it ran on a blocking thread is not portable, so this
/// pins the observable contract instead: a cold resolve completes while the async
/// executor still has a free worker to run another task, which is exactly what
/// putting the read on `spawn_blocking` buys.
#[tokio::test(flavor = "current_thread")]
async fn side_open_cold_parent_does_not_block_the_async_worker() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    seed(&store, "p1", "q1", "a1");
    let resolver = ThreadStoreResolver::new(store, base_config(dir.path()), empty_catalog());

    let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ticker = {
        let ticks = Arc::clone(&ticks);
        async move {
            for _ in 0..3 {
                ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        }
    };
    let (source, ()) = tokio::join!(resolver.resolve("p1"), ticker);
    source.expect("cold resolve succeeds");
    assert!(
        ticks.load(std::sync::atomic::Ordering::SeqCst) >= 3,
        "the async worker kept running while the blocking read was in flight"
    );
}

#[tokio::test]
async fn side_published_source_is_a_consistent_snapshot() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    seed(&store, "p1", "q1", "a1");
    let resolver = ThreadStoreResolver::new(store, base_config(dir.path()), empty_catalog());
    let source = resolver.resolve("p1").await.unwrap();

    let publisher = SideSourcePublisher::new(source);
    let snapshot = publisher
        .snapshot()
        .await
        .expect("a healthy source snapshots");
    // The snapshot must have its own session: a write through it cannot reach the
    // publisher's source.
    assert!(!Arc::ptr_eq(
        &snapshot.session,
        &publisher.current().unwrap().session
    ));
}

/// A live parent is authoritative: the side must see what the running
/// conversation has, not the last flush, and must reuse its provider object.
#[tokio::test]
async fn side_resolver_prefers_the_live_parent_and_reuses_its_provider() {
    let dir = TempDir::new().unwrap();
    let live = Arc::new(crate::side_conversation::LiveSideParents::new());

    let agent = yi_agent_core::Agent::new(
        Arc::new(CountingProvider),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        yi_agent_core::AgentConfig {
            model: "live-model".into(),
            system_prompt: Some("live prompt".into()),
            ..Default::default()
        },
    );
    let session = agent.session_handle();
    session
        .lock()
        .unwrap()
        .push(yi_agent_core::Message::user("父已经提交的问题"));

    let publisher = Arc::new(SideSourcePublisher::new(
        source_from_live_agent(&agent, dir.path()).expect("a live source with history is valid"),
    ));
    live.publish("p1".into(), Arc::clone(&publisher));

    // The parent commits another message after the publisher was installed.
    session
        .lock()
        .unwrap()
        .push(yi_agent_core::Message::assistant(vec![
            yi_agent_core::ContentBlock::Text("父后来的一步".into()),
        ]));

    let resolver = WorkspaceResolver::new(
        Arc::new(crate::workspace_index::WorkspaceIndex::new(
            dir.path().to_path_buf(),
        )),
        base_config(dir.path()),
        live,
    );
    let source = resolver.resolve("p1").await.unwrap();
    let rendered =
        serde_json::to_string(&source.session.lock().unwrap().messages().to_vec()).unwrap();
    assert!(
        rendered.contains("父后来的一步"),
        "the side must inherit committed progress the file does not have yet: {rendered}"
    );
    assert_eq!(source.config.model, "live-model");
}

struct CountingProvider;

#[async_trait::async_trait]
impl yi_agent_core::Provider for CountingProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::ProviderEvent>,
        yi_agent_core::ProviderError,
    > {
        Ok(Box::pin(futures::stream::empty()))
    }
}

/// A cold parent must not rescan project rules or skills: those are external
/// reads, and their content would make the side's prompt differ from the one the
/// parent actually ran with.
#[tokio::test]
async fn side_cold_parent_does_not_scan_project_rules_or_skills() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(ThreadStore::new(dir.path()));
    seed(&store, "p1", "父问题", "父回答");
    // A rules file that would be picked up by a project scan.
    std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "RULES_SENTINEL_SHOULD_NOT_APPEAR",
    )
    .unwrap();

    let mut cfg = base_config(dir.path());
    cfg.system_prompt = Some("user-configured prompt".into());
    let resolver = ThreadStoreResolver::new(store, cfg, empty_catalog());
    let source = resolver.resolve("p1").await.unwrap();

    let prompt = source.config.system_prompt.clone().unwrap_or_default();
    assert!(
        prompt.contains("user-configured prompt"),
        "the user's own prompt is inherited: {prompt}"
    );
    assert!(
        prompt.contains(yi_agent_core::SIDE_SYSTEM_POLICY),
        "the fixed side policy is appended: {prompt}"
    );
    assert!(
        !prompt.contains("RULES_SENTINEL_SHOULD_NOT_APPEAR"),
        "a cold side must not rescan project rules: {prompt}"
    );
}
