use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use yi_agent_core::{ContentBlock, Message};

#[cfg(unix)]
use super::lock::classify_flock_error;
use super::*;
use crate::protocol::Item;
use tempfile::TempDir;

fn store() -> (TempDir, ThreadStore) {
    let dir = TempDir::new().unwrap();
    let s = ThreadStore::new(dir.path());
    (dir, s)
}

fn meta(id: &str) -> ThreadMeta {
    ThreadMeta {
        thread_id: id.into(),
        cwd: "/tmp".into(),
        model: "m".into(),
        created_at: 1,
        updated_at: 1,
        title: None,
        permission_mode: ThreadMode::Normal,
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
    }
}

fn turn(items: Vec<Item>, messages: Vec<Message>) -> TurnLine {
    TurnLine::Turn {
        items,
        usage: None,
        usage_total: None,
        messages,
        turn_id: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    }
}

// -----------------------------------------------------------------
// 严格恢复（`restore_for_driver`）：驱动侧恢复原会话的唯一入口。
// 每一条都断言「失败时不改写文件」，因为静默损坏比报错更难查。
// -----------------------------------------------------------------

fn restore_user_item(id: &str, text: &str) -> Item {
    Item::UserMessage {
        id: id.into(),
        text: text.into(),
        attachments: Vec::new(),
        images: Vec::new(),
        links: Vec::new(),
        quotes: Vec::new(),
    }
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn dir_meta(id: &str, cwd: &Path) -> ThreadMeta {
    let mut meta = meta(id);
    meta.cwd = cwd.to_string_lossy().into_owned();
    meta
}

fn write_meta(s: &ThreadStore, m: &ThreadMeta) {
    write_file(
        &s.meta_path(&m.thread_id),
        serde_json::to_vec(m).unwrap().as_slice(),
    );
}

/// 该 thread 在 SQLite 里的原始内容快照(`item_json` 行 + `thread_context`
/// 四列),供「某操作不得改动历史」这类断言逐字比较。
fn db_snapshot(s: &ThreadStore, id: &str) -> (Vec<String>, Option<String>) {
    let conn = rusqlite::Connection::open(s.root.join("threads.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT item_json FROM thread_items WHERE thread_id = ?1 ORDER BY seq ASC")
        .unwrap();
    let items: Vec<String> = stmt
        .query_map(rusqlite::params![id], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let ctx: Option<String> = conn
        .query_row(
            "SELECT messages_json || '|' || COALESCE(usage_json, '') || '|' || totals_json
                 FROM thread_context WHERE thread_id = ?1",
            rusqlite::params![id],
            |r| r.get::<_, String>(0),
        )
        .ok();
    (items, ctx)
}

#[test]
fn driver_restore_rejects_a_corrupt_log_without_rewriting_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    std::fs::create_dir_all(store.root()).unwrap();
    let bad = b"not-json\n";
    std::fs::write(store.log_path("thread-1"), bad).unwrap();
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
    assert_eq!(std::fs::read(store.log_path("thread-1")).unwrap(), bad);
}

#[test]
fn driver_restore_rejects_a_corrupt_log_even_when_meta_is_good() {
    // 关键：meta 合法，坏的是日志。若没有这条，上面那条可能只因「缺 meta」
    // 就通过，等于没测到坏日志。
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    let bad = b"{\"type\":\"turn\",\"items\":[]}\nnot-json\n";
    write_file(&store.log_path("thread-1"), bad);
    let error = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(std::fs::read(store.log_path("thread-1")).unwrap(), bad);
}

#[test]
fn driver_restore_returns_none_when_nothing_was_ever_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    assert!(
        store
            .restore_for_driver("thread-1", dir.path())
            .unwrap()
            .is_none()
    );
}

#[test]
fn driver_restore_accepts_a_legitimately_empty_log() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    write_file(&store.log_path("thread-1"), b"");
    let loaded = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap()
        .expect("empty log with meta is a legitimate fresh session");
    assert!(loaded.items.is_empty());
    assert!(!loaded.pending_turn);
}

#[test]
fn driver_restore_round_trips_items_messages_and_meta() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    store
        .append_turn(
            "thread-1",
            &turn(
                vec![restore_user_item("user-turn-1", "hi")],
                vec![Message::user("hi")],
            ),
        )
        .unwrap();
    let loaded = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap()
        .unwrap();
    assert_eq!(loaded.meta.thread_id, "thread-1");
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.messages, vec![Message::user("hi")]);
}

#[test]
fn driver_restore_rejects_a_missing_meta() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_file(
        &store.log_path("thread-1"),
        br#"{"type":"turn","items":[],"messages":[]}
"#,
    );
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
}

#[test]
fn driver_restore_rejects_a_corrupt_meta() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_file(&store.meta_path("thread-1"), b"{");
    write_file(&store.log_path("thread-1"), b"");
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
}

#[test]
fn driver_restore_rejects_a_meta_for_a_different_thread() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-2", dir.path()));
    write_file(&store.log_path("thread-1"), b"");
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
}

#[test]
fn driver_restore_rejects_a_cwd_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    write_meta(&store, &dir_meta("thread-1", &other));
    write_file(&store.log_path("thread-1"), b"");
    let error = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn driver_restore_rejects_meta_only_sessions() {
    // 用户 `/clear` 之后的冷会话正是这个形状：身份还在、历史没了。
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
}

#[test]
fn driver_restore_rejects_items_without_restorable_messages() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    // 有 item、没有 messages：旧记录丢了上下文。
    store
        .append_turn(
            "thread-1",
            &turn(vec![restore_user_item("user-1", "hi")], vec![]),
        )
        .unwrap();
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
}

#[test]
fn restore_for_driver_does_not_mutate_disk_when_partial_has_items_without_messages() {
    // partial 自身不合法（有 items 却没有 messages）时，严格恢复必须在改盘之前
    // 就拒绝：不能先把 partial 升格进库、删掉 checkpoint，再回头报错。
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    store
        .write_partial(
            "thread-1",
            &PartialTurn {
                turn_id: "t1".into(),
                items: vec![restore_user_item("user-t1", "hi")],
                messages: Vec::new(),
                usage: None,
                usage_total: None,
                started_at: Some(1_000),
            },
        )
        .unwrap();
    let partial_path = store.partial_path("thread-1");
    let before = std::fs::read(&partial_path).unwrap();

    let err = store
        .restore_for_driver("thread-1", dir.path())
        .expect_err("items without messages must fail strict restore");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(
        partial_path.exists(),
        "the checkpoint must survive a rejected restore"
    );
    assert_eq!(
        std::fs::read(&partial_path).expect("partial must remain untouched on error"),
        before
    );
    assert!(
        !store.db().has_thread_data("thread-1").unwrap(),
        "failed restore must not promote partial into sqlite"
    );
}

#[test]
fn driver_restore_accepts_a_valid_partial_only_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    write_file(&store.log_path("thread-1"), b"");
    store
        .write_partial(
            "thread-1",
            &PartialTurn {
                turn_id: "t1".into(),
                items: vec![restore_user_item("user-t1", "hi")],
                messages: vec![Message::user("hi")],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    let loaded = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap()
        .unwrap();
    assert!(loaded.pending_turn, "recovered turn must be flagged");
    assert_eq!(loaded.messages, vec![Message::user("hi")]);
    // 升格后主日志里有了这一轮，partial 已清。
    assert!(!store.partial_path("thread-1").exists());
    let reloaded = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap()
        .unwrap();
    assert!(!reloaded.pending_turn, "second read must not re-append");
    // 升格把这一轮写进 SQLite(不再是 `.jsonl`);两次严格读看到的 items 数一致。
    let count = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap()
        .unwrap()
        .items
        .len();
    assert_eq!(count, 1, "promotion must be idempotent");
}

#[test]
fn driver_restore_rejects_a_corrupt_partial_even_with_a_good_log() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    store
        .append_turn(
            "thread-1",
            &turn(
                vec![restore_user_item("user-1", "hi")],
                vec![Message::user("hi")],
            ),
        )
        .unwrap();
    let bad = b"{ not json";
    write_file(&store.partial_path("thread-1"), bad);
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
    assert_eq!(std::fs::read(store.partial_path("thread-1")).unwrap(), bad);
}

#[test]
fn driver_restore_does_not_deliver_when_promotion_cannot_clear_the_partial() {
    // 让 clear 失败：把 partial 路径换成目录。此时 append 已成功但清不掉
    // checkpoint，必须报错（调用方不得投递新轮）。
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    write_file(&store.log_path("thread-1"), b"");
    let partial = store.partial_path("thread-1");
    std::fs::create_dir_all(&partial).unwrap();
    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
}

#[test]
#[cfg(unix)]
fn driver_restore_does_not_duplicate_the_append_when_only_the_clear_failed() {
    // 计划要求的那条精确路径：**append 成功、clear 失败**。用 immutable 位让
    // 删除失败（与「partial 是目录」不同，那种在 append 之前就失败了）。
    // 关键断言是重试幂等：第二次读必须认出「这轮已进主日志」，不再 append。
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    write_file(&store.log_path("thread-1"), b"");
    store
        .write_partial(
            "thread-1",
            &PartialTurn {
                turn_id: "t1".into(),
                items: vec![restore_user_item("user-t1", "hi")],
                messages: vec![Message::user("hi")],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    let partial = store.partial_path("thread-1");
    let c = std::ffi::CString::new(partial.to_str().unwrap()).unwrap();
    assert_eq!(
        unsafe { libc::chflags(c.as_ptr(), libc::UF_IMMUTABLE) },
        0,
        "the test needs the partial to resist deletion"
    );

    let error = store
        .restore_for_driver("thread-1", dir.path())
        .expect_err("a clear that cannot happen must be an error");
    assert!(
        partial.exists(),
        "the checkpoint must survive a failed clear: {error}"
    );
    // append 确实发生了：库里现在有整整一轮(partial 卡住的是投递,不是落盘)。
    assert_eq!(
        store.db().read_all_items("thread-1").unwrap().items.len(),
        1,
        "the turn must have been promoted before the clear failed"
    );

    // 放开不可变位后重试：判据命中「已收尾」⇒ 只清 partial，绝不重复 append。
    assert_eq!(
        unsafe { libc::chflags(c.as_ptr(), 0) },
        0,
        "the test must restore the partial"
    );
    let reloaded = store
        .restore_for_driver("thread-1", dir.path())
        .unwrap()
        .unwrap();
    assert!(
        !partial.exists(),
        "the retry must finally clear the checkpoint"
    );
    assert_eq!(
        store.db().read_all_items("thread-1").unwrap().items.len(),
        1,
        "a retry must never append the same turn twice"
    );
    // 第一次读采纳了真实内容（pending_turn 标记它曾是未收尾轮）。
    assert!(reloaded.messages.iter().any(|m| m == &Message::user("hi")));
}

#[test]
fn driver_restore_leaves_the_partial_when_the_append_fails() {
    // append 失败（主日志路径是个目录）时，partial 是这一轮唯一的副本，
    // 必须原样留着：既不清、也不报成功。
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    write_meta(&store, &dir_meta("thread-1", dir.path()));
    std::fs::create_dir_all(store.log_path("thread-1")).unwrap();
    store
        .write_partial(
            "thread-1",
            &PartialTurn {
                turn_id: "t1".into(),
                items: vec![restore_user_item("user-t1", "hi")],
                messages: vec![Message::user("hi")],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();
    let before = std::fs::read(store.partial_path("thread-1")).unwrap();

    assert!(store.restore_for_driver("thread-1", dir.path()).is_err());
    assert_eq!(
        std::fs::read(store.partial_path("thread-1")).unwrap(),
        before,
        "a failed append must not consume the only copy of the turn"
    );
}

#[test]
fn create_then_load_round_trips_meta() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let loaded = s.load("thread-a").unwrap().expect("thread must exist");
    assert_eq!(loaded.meta.thread_id, "thread-a");
    assert_eq!(loaded.meta.cwd, "/tmp");
    assert!(loaded.items.is_empty());
    assert!(loaded.messages.is_empty());
}

#[test]
fn append_turn_then_load_returns_items_and_messages() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let items = vec![Item::UserMessage {
        id: "user-turn-1".into(),
        text: "hi".into(),
        attachments: Vec::new(),
        images: Vec::new(),
        links: Vec::new(),
        quotes: Vec::new(),
    }];
    let messages = vec![Message::user("hi")];
    s.append_turn("thread-a", &turn(items, messages.clone()))
        .unwrap();

    let loaded = s.load("thread-a").unwrap().unwrap();
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.messages, messages);
}

#[test]
fn truncate_drops_the_log_but_keeps_the_thread_identity() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::UserMessage {
                id: "user-turn-1".into(),
                text: "hi".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            }],
            vec![Message::user("hi")],
        ),
    )
    .unwrap();

    let existed = s.truncate("thread-a").unwrap();
    assert!(existed, "truncate must report the thread existed");
    // 身份仍在（meta 保留 → list 仍能列出该 thread）。
    assert!(s.exists("thread-a"), "meta must survive truncate");
    assert_eq!(s.list().unwrap().len(), 1, "thread must stay listed");
    // 但对话内容已清空。
    let loaded = s.load("thread-a").unwrap().expect("thread must load");
    assert!(loaded.messages.is_empty(), "messages must be dropped");
    assert!(loaded.items.is_empty(), "items must be dropped");
}

#[test]
fn truncate_rejects_an_invalid_id() {
    let (_d, s) = store();
    let err = s.truncate("../escape").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

/// 未知 thread id 的负向语义：读/改/删类调用是安全的「没找到」，不是错误。
/// 一张表钉住全部 8 个入口，避免某个入口悄悄改成报错。
#[test]
fn unknown_thread_id_is_a_safe_not_found_across_the_store_api() {
    type Probe = fn(&ThreadStore) -> bool;
    let probes: [(&str, Probe); 8] = [
        ("load", |s| s.load("nope").unwrap().is_none()),
        ("rename", |s| !s.rename("nope", "x").unwrap()),
        ("set_title_if_unchanged", |s| {
            !s.set_title_if_unchanged("nope", "x", "y").unwrap()
        }),
        ("set_permission_mode", |s| {
            !s.set_permission_mode("nope", ThreadMode::Yolo).unwrap()
        }),
        ("set_pin_seq", |s| !s.set_pin_seq("nope", Some(1)).unwrap()),
        ("set_tag", |s| !s.set_tag("nope", Some("red")).unwrap()),
        ("mark_read", |s| s.mark_read("nope").unwrap().is_none()),
        ("bump_content_epoch", |s| {
            !s.bump_content_epoch("nope").unwrap()
        }),
    ];
    for (name, probe) in probes {
        let (_d, s) = store();
        assert!(
            probe(&s),
            "{name} must report a safe not-found for an unknown thread"
        );
    }
}

#[test]
fn load_concatenates_items_across_turns_and_keeps_last_messages() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::UserMessage {
                id: "user-turn-1".into(),
                text: "one".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            }],
            vec![Message::user("one")],
        ),
    )
    .unwrap();
    let last_messages = vec![
        Message::user("one"),
        Message::assistant(vec![ContentBlock::Text("two".into())]),
    ];
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::UserMessage {
                id: "user-turn-2".into(),
                text: "two".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            }],
            last_messages.clone(),
        ),
    )
    .unwrap();

    let loaded = s.load("thread-a").unwrap().unwrap();
    assert_eq!(loaded.items.len(), 2, "items must be concatenated");
    assert_eq!(loaded.messages, last_messages, "last record's messages win");
}

#[test]
fn rejects_ids_that_escape_the_store_root() {
    let (_d, s) = store();
    let long = "a".repeat(129);
    for bad in ["../evil", "a/b", "..", "", "a\\b", long.as_str()] {
        assert!(s.load(bad).is_err(), "load must reject escaping id {bad:?}");
        assert!(
            s.append_turn(bad, &turn(vec![], vec![])).is_err(),
            "append_turn must reject escaping id {bad:?}"
        );
        let bad_meta = ThreadMeta {
            thread_id: bad.into(),
            role: None,
            ..meta("placeholder")
        };
        assert!(
            s.create(&bad_meta).is_err(),
            "create must reject escaping id {bad:?}"
        );
    }
    // A valid id still works end to end.
    s.create(&meta("thread-a")).unwrap();
    assert!(s.load("thread-a").unwrap().is_some());
}

#[test]
fn load_log_read_error_is_not_fatal() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    // Put a directory where the log file is expected so read_to_string fails
    // with a non-NotFound error (IsADirectory).
    std::fs::create_dir(s.log_path("thread-a")).unwrap();

    let loaded = s
        .load("thread-a")
        .expect("read error must be logged, not propagated")
        .expect("meta exists, so thread must load");
    assert!(loaded.items.is_empty(), "unreadable log yields no items");
    assert_eq!(loaded.meta.thread_id, "thread-a");
}

#[test]
fn list_returns_meta_sorted_by_updated_at_desc() {
    let (_d, s) = store();
    for (id, updated) in [("thread-old", 10), ("thread-new", 30), ("thread-mid", 20)] {
        let mut m = meta(id);
        m.updated_at = updated;
        s.create(&m).unwrap();
    }
    let ids: Vec<String> = s.list().unwrap().into_iter().map(|m| m.thread_id).collect();
    assert_eq!(ids, vec!["thread-new", "thread-mid", "thread-old"]);
}

/// 核心判据：排序键是「用户最后一次输入」，不是 `updated_at`。
///
/// 构造：A 的 `updated_at` 更晚（模型刚跑完），但用户更早跟它说话；
/// B 的 `updated_at` 更早，但用户刚刚跟它说话。用户视角 B 应该排前面。
/// 回退 `list()` 的 `sort_key()`（改回比 `updated_at`）即红。
#[test]
fn list_orders_by_last_input_at_not_updated_at() {
    let (_d, s) = store();

    let mut a = meta("thread-a");
    a.updated_at = 9_000;
    a.last_input_at = 1_000;
    s.create(&a).unwrap();

    let mut b = meta("thread-b");
    b.updated_at = 5_000;
    b.last_input_at = 8_000;
    s.create(&b).unwrap();

    let ids: Vec<String> = s.list().unwrap().into_iter().map(|m| m.thread_id).collect();
    assert_eq!(
        ids,
        vec!["thread-b", "thread-a"],
        "the thread the user spoke to most recently must come first"
    );
}

/// 旧 meta（无 `last_input_at`）必须回落到 `updated_at`，升级不得重排。
///
/// 两条都是 0；如果实现改成直接比 `last_input_at`，两者会退化成按
/// `thread_id` 排序，`thread-new`（updated_at 更大）就不再排第一 —— 即红。
#[test]
fn list_falls_back_to_updated_at_for_legacy_meta() {
    let (_d, s) = store();
    for (id, updated) in [("thread-old", 10), ("thread-new", 30)] {
        let mut m = meta(id);
        m.updated_at = updated;
        m.last_input_at = 0;
        s.create(&m).unwrap();
    }
    let ids: Vec<String> = s.list().unwrap().into_iter().map(|m| m.thread_id).collect();
    assert_eq!(
        ids,
        vec!["thread-new", "thread-old"],
        "legacy meta must keep the updated_at order"
    );
}

#[test]
fn mark_input_is_monotonic_and_no_op_for_unknown_id() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();

    let first = s.mark_input("thread-a").unwrap().expect("known thread");
    assert!(first > 0, "an input stamp must be a real timestamp");

    // 把盘上的值回拨到更早，再标记一次：必须取 max，不得倒退。
    s.update_meta("thread-a", |m| m.last_input_at = first - 1_000)
        .unwrap();
    let second = s.mark_input("thread-a").unwrap().expect("known thread");
    assert!(
        second >= first,
        "last_input_at must never move backwards: {second} < {first}"
    );

    // 未知 id：`Ok(None)`，且不得凭空造出 meta 文件。
    assert!(s.mark_input("thread-missing").unwrap().is_none());
    assert!(
        !s.meta_path("thread-missing").exists(),
        "marking an unknown thread must not create a meta file"
    );
}

#[test]
fn sort_key_prefers_last_input_when_present() {
    let mut m = meta("thread-a");
    m.updated_at = 20;
    m.last_input_at = 10;
    assert_eq!(m.sort_key(), 10, "an input stamp outranks updated_at");

    m.last_input_at = 0;
    assert_eq!(
        m.sort_key(),
        20,
        "legacy meta (no input stamp) falls back to updated_at"
    );
}

#[test]
fn list_on_missing_root_is_empty() {
    let dir = TempDir::new().unwrap();
    let s = ThreadStore::new(&dir.path().join("does-not-exist"));
    assert!(s.list().unwrap().is_empty());
}

#[test]
fn read_meta_returns_the_meta_without_parsing_the_log() {
    let (_dir, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.set_model("thread-a", Some("Session Only"), "deepseek-x")
        .unwrap();
    s.set_permission_mode("thread-a", ThreadMode::Yolo).unwrap();

    let read = s.read_meta("thread-a").unwrap().expect("meta must exist");
    assert_eq!(read.model_ref.as_deref(), Some("Session Only"));
    assert_eq!(read.model, "deepseek-x");
    assert_eq!(read.permission_mode, ThreadMode::Yolo);

    assert!(s.read_meta("thread-missing").unwrap().is_none());
    assert!(
        s.read_meta("../escape").is_err(),
        "invalid ids must not touch the fs"
    );
}

#[test]
fn set_lead_title_does_not_change_a_regular_thread() {
    let (_dir, s) = store();
    let mut regular = meta("thread-regular-title");
    regular.title = Some("regular title".into());
    s.create(&regular).unwrap();

    assert!(
        !s.set_lead_title("thread-regular-title", "forced lead title")
            .unwrap()
    );
    assert_eq!(
        s.load("thread-regular-title")
            .unwrap()
            .unwrap()
            .meta
            .title
            .as_deref(),
        Some("regular title")
    );
}

#[test]
fn lead_title_write_entry_points_preserve_the_project_title() {
    let (dir, s) = store();
    let basename = dir.path().file_name().unwrap().to_str().unwrap();
    let title = format!("{basename} 组长");
    let mut lead = meta("thread-lead-title");
    lead.cwd = dir.path().display().to_string();
    lead.title = Some(title.clone());
    lead.role = Some(LEAD_ROLE.to_string());
    s.create(&lead).unwrap();

    assert!(!s.touch("thread-lead-title", Some("prompt")).unwrap());
    // The expected value deliberately matches the stored lead title: the role guard,
    // not just the ordinary CAS mismatch, must prevent the LLM title write.
    assert!(
        !s.set_title_if_unchanged("thread-lead-title", &title, "LLM title")
            .unwrap()
    );
    assert!(s.rename("thread-lead-title", "manual title").unwrap());
    assert_eq!(
        s.load("thread-lead-title")
            .unwrap()
            .unwrap()
            .meta
            .title
            .as_deref(),
        Some(title.as_str())
    );
}

#[test]
fn lead_touch_does_not_fill_an_empty_title_from_the_prompt() {
    let (dir, s) = store();
    let mut lead = meta("thread-lead-empty-title");
    lead.cwd = dir.path().display().to_string();
    lead.role = Some(LEAD_ROLE.to_string());
    s.create(&lead).unwrap();

    assert!(!s.touch("thread-lead-empty-title", Some("prompt")).unwrap());
    assert_eq!(
        s.load("thread-lead-empty-title")
            .unwrap()
            .unwrap()
            .meta
            .title,
        None
    );
}

#[test]
fn rename_updates_only_meta() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn("thread-a", &turn(vec![], vec![Message::user("hi")]))
        .unwrap();
    let before = db_snapshot(&s, "thread-a");

    assert!(s.rename("thread-a", "new title").unwrap());
    assert_eq!(
        s.load("thread-a").unwrap().unwrap().meta.title.as_deref(),
        Some("new title")
    );
    assert_eq!(
        db_snapshot(&s, "thread-a"),
        before,
        "rename must not touch the transcript"
    );
}

#[test]
fn set_title_if_unchanged_replaces_on_match() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.touch("thread-a", Some("placeholder")).unwrap();
    let replaced = s
        .set_title_if_unchanged("thread-a", "placeholder", "智能标题")
        .unwrap();
    assert!(replaced);
    let m = s.load("thread-a").unwrap().unwrap().meta;
    assert_eq!(m.title.as_deref(), Some("智能标题"));
    // 覆盖也是一次标题变更：必须刷新 updated_at，与相邻的 touch 测试同标准。
    assert!(m.updated_at > 1, "updated_at must be bumped on replace");
}

#[test]
fn set_title_if_unchanged_yields_to_concurrent_rename() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.touch("thread-a", Some("placeholder")).unwrap();
    // 用户抢先改名：当前标题不再是 expected，CAS 必须放弃覆盖。
    s.rename("thread-a", "user title").unwrap();
    let replaced = s
        .set_title_if_unchanged("thread-a", "placeholder", "智能标题")
        .unwrap();
    assert!(!replaced);
    assert_eq!(
        s.load("thread-a").unwrap().unwrap().meta.title.as_deref(),
        Some("user title")
    );
}

#[test]
fn touch_sets_title_only_when_absent_and_bumps_updated_at() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let wrote = s.touch("thread-a", Some("  first   message  ")).unwrap();
    assert!(wrote, "first touch must report that it wrote a title");
    let m = s.load("thread-a").unwrap().unwrap().meta;
    assert_eq!(m.title.as_deref(), Some("first message"));
    assert!(m.updated_at > 1, "updated_at must be bumped");

    let wrote_again = s.touch("thread-a", Some("ignored")).unwrap();
    assert!(!wrote_again, "an existing title must not be overwritten");
    assert_eq!(
        s.load("thread-a").unwrap().unwrap().meta.title.as_deref(),
        Some("first message"),
        "an existing title must not be overwritten"
    );
}

#[test]
fn delete_removes_both_files_and_is_repeatable() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn("thread-a", &turn(vec![], vec![])).unwrap();

    assert!(s.delete("thread-a").unwrap());
    assert!(!s.meta_path("thread-a").exists());
    assert!(!s.log_path("thread-a").exists());
    assert!(!s.delete("thread-a").unwrap());
}

#[test]
fn exists_true_if_either_file_present() {
    let (_d, s) = store();
    assert!(!s.exists("thread-a"), "neither file: must not exist");

    // log-only (append_turn creates the log but no meta)
    s.append_turn("thread-a", &turn(vec![], vec![])).unwrap();
    assert!(s.exists("thread-a"), "log-only must count as existing");

    // meta present too
    s.create(&meta("thread-a")).unwrap();
    assert!(s.exists("thread-a"), "meta+log must exist");
}

#[test]
fn rename_touch_delete_reject_invalid_ids() {
    let (_d, s) = store();
    for bad in ["../evil", "a/b", "", "a\\b"] {
        assert!(s.rename(bad, "x").is_err(), "rename must reject {bad:?}");
        assert!(s.touch(bad, None).is_err(), "touch must reject {bad:?}");
        assert!(s.delete(bad).is_err(), "delete must reject {bad:?}");
        assert!(!s.exists(bad), "exists must be false for {bad:?}");
    }
}

#[test]
fn touch_unknown_id_is_silent_noop() {
    let (_d, s) = store();
    assert!(
        !s.touch("nope", Some("x"))
            .expect("unknown id must not error")
    );
}

#[test]
fn rename_corrupt_meta_returns_false() {
    let (_d, s) = store();
    std::fs::create_dir_all(&s.root).unwrap();
    std::fs::write(s.meta_path("thread-a"), b"{ not json").unwrap();
    assert!(!s.rename("thread-a", "x").unwrap());
}

#[test]
fn list_tie_break_is_deterministic_by_id() {
    let (_d, s) = store();
    for id in ["thread-c", "thread-a", "thread-b"] {
        let mut m = meta(id);
        m.updated_at = 5;
        s.create(&m).unwrap();
    }
    let ids: Vec<String> = s.list().unwrap().into_iter().map(|m| m.thread_id).collect();
    assert_eq!(ids, vec!["thread-a", "thread-b", "thread-c"]);
}

#[test]
fn touch_after_delete_does_not_resurrect_meta() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    assert!(s.delete("thread-a").unwrap());

    s.touch("thread-a", Some("ghost"))
        .expect("touch on a deleted thread must not error");
    assert!(
        !s.meta_path("thread-a").exists(),
        "touch must not recreate a deleted thread"
    );
    assert!(!s.exists("thread-a"));
}

/// 旧 `.jsonl` 里的坏行在**迁移**时被跳过(记 stderr),不是致命错误。
///
/// 写盘已改为 SQLite,`load` 不再逐行读 `.jsonl`;容错点只剩懒迁移里的
/// [`ThreadStore::read_log`]。这里构造一份「好行 + 坏行 + 好行」的旧日志,
/// 让首次 `load` 触发迁移,钉住坏行既不中断迁移、也不丢后续好行。
#[test]
fn load_skips_corrupt_log_lines() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let good1 = serde_json::to_string(&turn(
        vec![Item::UserMessage {
            id: "u1".into(),
            text: "ok".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![Message::user("ok")],
    ))
    .unwrap();
    let good2 = serde_json::to_string(&turn(
        vec![Item::UserMessage {
            id: "u2".into(),
            text: "still here".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![Message::user("still here")],
    ))
    .unwrap();
    // 模拟崩溃截断:中间夹一行非法 JSON。
    write_file(
        &s.log_path("thread-a"),
        format!("{good1}\n{{ not json\n{good2}\n").as_bytes(),
    );

    let loaded = s.load("thread-a").unwrap().unwrap();
    assert_eq!(
        loaded.items.len(),
        2,
        "corrupt line must be skipped, not fatal"
    );
    assert_eq!(loaded.messages, vec![Message::user("still here")]);
}

#[test]
fn load_rebuilds_meta_when_missing() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn("thread-a", &turn(vec![], vec![Message::user("recover me")]))
        .unwrap();
    std::fs::remove_file(s.meta_path("thread-a")).unwrap();

    let loaded = s.load("thread-a").unwrap().expect("log still present");
    assert_eq!(loaded.meta.title.as_deref(), Some("recover me"));
    assert_eq!(loaded.meta.thread_id, "thread-a");
    // rebuild_meta 留空 cwd/model,由上层兜底——锁住该契约。
    assert_eq!(loaded.meta.cwd, "");
    assert_eq!(loaded.meta.model, "");
}

#[test]
fn load_rebuilds_meta_when_corrupt() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn("thread-a", &turn(vec![], vec![Message::user("recover me")]))
        .unwrap();
    std::fs::write(s.meta_path("thread-a"), "{ not json").unwrap();

    let loaded = s.load("thread-a").unwrap().expect("log still present");
    assert_eq!(loaded.meta.title.as_deref(), Some("recover me"));
    assert_eq!(loaded.meta.thread_id, "thread-a");
}

/// 旧 `.jsonl` 的最后一行只写了一半(崩溃截断)时,迁移照样完成好行。
#[test]
fn load_tolerates_truncated_final_line() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let good = serde_json::to_string(&turn(
        vec![Item::UserMessage {
            id: "u1".into(),
            text: "ok".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }],
        vec![Message::user("ok")],
    ))
    .unwrap();
    // 模拟崩溃:最后一行只写了一半,没有换行。
    let mut text = good;
    text.push('\n');
    text.push_str("{\"type\":\"turn\",\"items\":[");
    write_file(&s.log_path("thread-a"), text.as_bytes());

    let loaded = s.load("thread-a").unwrap().unwrap();
    assert_eq!(
        loaded.items.len(),
        1,
        "truncated final line must be skipped, not fatal"
    );
    assert_eq!(loaded.messages, vec![Message::user("ok")]);
}

#[test]
fn list_skips_orphan_and_corrupt_meta() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    // 孤立 .jsonl(无 meta)不应出现在 list 里。
    s.append_turn("thread-orphan", &turn(vec![], vec![]))
        .unwrap();
    // 损坏 meta 也不应出现。
    std::fs::write(s.meta_path("thread-bad"), "{ not json").unwrap();

    let ids: Vec<String> = s.list().unwrap().into_iter().map(|m| m.thread_id).collect();
    assert_eq!(ids, vec!["thread-a"]);
}

/// 旧格式（无 cache 字段）与缺字段的 `TryUsage` / `TurnLine` 都必须能读，缺失按 0 / None 回退；
/// 序列化时 `prompt_total_tokens` 有值落盘、无值省略；cache 字段往返不丢。
#[test]
fn turn_usage_serde_defaults_and_round_trips() {
    // 1) 旧格式:没有 cache 字段的 usage 行仍须能加载,缺失字段按 0。
    let line =
        r#"{"type":"turn","items":[],"usage":{"model":"m","input_tokens":7,"output_tokens":2}}"#;
    let parsed: TurnLine = serde_json::from_str(line).unwrap();
    let TurnLine::Turn { usage, .. } = parsed;
    let u = usage.unwrap();
    assert_eq!(u.input_tokens, 7);
    assert_eq!(u.output_tokens, 2);
    assert_eq!(u.cache_creation_input_tokens, 0);
    assert_eq!(u.cache_read_input_tokens, 0);

    // 2) 旧日志没有该字段：必须能读，且为 None（读侧回退 input_tokens）。
    let json = r#"{"model":"m","input_tokens":10,"output_tokens":2}"#;
    let u: TurnUsage = serde_json::from_str(json).unwrap();
    assert_eq!(u.prompt_total_tokens, None);
    assert_eq!(u.input_tokens, 10);

    // 3) 有值时落盘并在往返后保留。
    let u = TurnUsage {
        model: "m".into(),
        input_tokens: 10,
        output_tokens: 2,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 900,
        prompt_total_tokens: Some(910),
    };
    let json = serde_json::to_string(&u).unwrap();
    assert!(json.contains("\"prompt_total_tokens\":910"));
    let back: TurnUsage = serde_json::from_str(&json).unwrap();
    assert_eq!(back.prompt_total_tokens, Some(910));

    // 4) 无值时省略该键。
    let u = TurnUsage {
        model: "m".into(),
        input_tokens: 10,
        output_tokens: 2,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: None,
    };
    let json = serde_json::to_string(&u).unwrap();
    assert!(!json.contains("prompt_total_tokens"));

    // 5) cache 字段往返不丢。
    let u = TurnUsage {
        model: "m".into(),
        input_tokens: 1,
        output_tokens: 2,
        cache_creation_input_tokens: 30,
        cache_read_input_tokens: 40,
        prompt_total_tokens: None,
    };
    let s = serde_json::to_string(&u).unwrap();
    let back: TurnUsage = serde_json::from_str(&s).unwrap();
    assert_eq!(back.cache_creation_input_tokens, 30);
    assert_eq!(back.cache_read_input_tokens, 40);
}

#[test]
fn totals_aggregation_semantics() {
    // 1) 两轮都带 `usage_total`：按 `usage_total` 求和；`usage` 仍是最后一轮快照。
    let (_dir, s) = store();
    s.create(&meta("t1")).unwrap();
    let with_totals = |totals: u32, last: u32| TurnLine::Turn {
        items: Vec::new(),
        usage: Some(TurnUsage {
            model: "m".into(),
            input_tokens: last,
            output_tokens: 1,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        }),
        usage_total: Some(TurnUsage {
            model: "m".into(),
            input_tokens: totals,
            output_tokens: 2,
            cache_creation_input_tokens: 3,
            cache_read_input_tokens: 4,
            prompt_total_tokens: None,
        }),
        messages: Vec::new(),
        turn_id: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    };
    s.append_turn("t1", &with_totals(100, 50)).unwrap();
    s.append_turn("t1", &with_totals(200, 60)).unwrap();
    let loaded = s.load("t1").unwrap().unwrap();
    assert_eq!(loaded.totals.input_tokens, 300);
    assert_eq!(loaded.totals.output_tokens, 4);
    assert_eq!(loaded.totals.cache_creation_input_tokens, 6);
    assert_eq!(loaded.totals.cache_read_input_tokens, 8);
    // `usage` 语义不变：仍是最后一轮的最后一次快照。
    assert_eq!(loaded.usage.unwrap().input_tokens, 60);

    // 2) 老日志没有 `usage_total`：只能拿该行的 `usage` 近似。
    let (dir, s) = store();
    s.create(&meta("t2")).unwrap();
    let line = r#"{"type":"turn","items":[],"usage":{"model":"m","input_tokens":7,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0},"messages":[]}"#;
    std::fs::write(
        dir.path().join(".yi-agent/threads/t2.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();
    let loaded = s.load("t2").unwrap().unwrap();
    assert_eq!(loaded.totals.input_tokens, 7);
    assert_eq!(loaded.totals.output_tokens, 2);

    // 3) 无 usage 的行不参与合计。
    let (_dir, s) = store();
    s.create(&meta("t3")).unwrap();
    s.append_turn(
        "t3",
        &TurnLine::Turn {
            items: Vec::new(),
            usage: None,
            usage_total: None,
            messages: Vec::new(),
            turn_id: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        },
    )
    .unwrap();
    let loaded = s.load("t3").unwrap().unwrap();
    assert!(loaded.totals.is_empty());
}

/// 旧 meta 缺字段时的兼容默认值（`permission_mode` → Normal、driver 字段 → None）
/// 与 `permission_mode` 的序列化往返。
#[test]
fn thread_meta_serde_defaults_and_round_trips() {
    // permission_mode 缺省回 Normal，且 Yolo 往返保留。
    let v: ThreadMeta = serde_json::from_str(
        r#"{"thread_id":"t","cwd":"/x","model":"m","created_at":0,"updated_at":0,"title":null}"#,
    )
    .unwrap();
    assert_eq!(v.permission_mode, ThreadMode::Normal); // 旧 meta 兼容
    let mut m = v;
    m.permission_mode = ThreadMode::Yolo;
    let s = serde_json::to_string(&m).unwrap();
    assert!(s.contains("\"permission_mode\":\"yolo\""));
    let back: ThreadMeta = serde_json::from_str(&s).unwrap();
    assert_eq!(back.permission_mode, ThreadMode::Yolo);

    // 旧 meta 缺 driver 字段必须回 None。
    let json =
        r#"{"thread_id":"t1","cwd":"/w","model":"m","created_at":1,"updated_at":2,"title":null}"#;
    let meta: ThreadMeta = serde_json::from_str(json).unwrap();
    assert_eq!(meta.driver_project, None, "旧 meta 缺字段必须回 None");
    assert_eq!(meta.driver_ref, None);
}

#[test]
fn set_permission_mode_persists() {
    let (_d, s) = store();
    let m = meta("thread-1");
    s.create(&m).unwrap();
    assert!(s.set_permission_mode("thread-1", ThreadMode::Yolo).unwrap());
    let loaded = s.load("thread-1").unwrap().unwrap();
    assert_eq!(loaded.meta.permission_mode, ThreadMode::Yolo);
}

#[test]
fn set_permission_mode_rejects_invalid_ids() {
    let (_d, s) = store();
    for bad in ["../evil", "a/b", "", "a\\b"] {
        assert!(
            s.set_permission_mode(bad, ThreadMode::Yolo).is_err(),
            "set_permission_mode must reject {bad:?}"
        );
    }
}

#[test]
fn new_meta_is_not_pinned() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    assert_eq!(s.load("thread-a").unwrap().unwrap().meta.pin_seq, None);
}

#[test]
fn set_and_clear_pin_seq_and_tag_preserve_updated_at() {
    #[derive(Clone, Copy)]
    enum Field {
        PinSeq,
        Tag,
    }
    for field in [Field::PinSeq, Field::Tag] {
        match field {
            Field::PinSeq => {
                // 置顶：设置值且不刷新 updated_at，随后 None 清掉。
                let (_d, s) = store();
                let mut m = meta("thread-a");
                m.updated_at = 7;
                s.create(&m).unwrap();
                assert!(s.set_pin_seq("thread-a", Some(42)).unwrap());
                let got = s.load("thread-a").unwrap().unwrap().meta;
                assert_eq!(got.pin_seq, Some(42));
                assert_eq!(got.updated_at, 7, "置顶不得刷新 updated_at");

                let (_d, s) = store();
                s.create(&meta("thread-a")).unwrap();
                s.set_pin_seq("thread-a", Some(1)).unwrap();
                assert!(s.set_pin_seq("thread-a", None).unwrap());
                assert_eq!(s.load("thread-a").unwrap().unwrap().meta.pin_seq, None);
            }
            Field::Tag => {
                // 打标签：设置值且不刷新 updated_at，随后 None 清掉。
                let (_d, s) = store();
                let mut m = meta("thread-a");
                m.updated_at = 7;
                s.create(&m).unwrap();
                assert!(s.set_tag("thread-a", Some("red")).unwrap());
                let got = s.load("thread-a").unwrap().unwrap().meta;
                assert_eq!(got.tag.as_deref(), Some("red"));
                assert_eq!(got.updated_at, 7, "打标签不得刷新 updated_at");

                let (_d, s) = store();
                s.create(&meta("thread-a")).unwrap();
                s.set_tag("thread-a", Some("blue")).unwrap();
                assert!(s.set_tag("thread-a", None).unwrap());
                assert_eq!(s.load("thread-a").unwrap().unwrap().meta.tag, None);
            }
        }
    }
}

#[test]
fn normalize_avatar_accepts_single_emoji_and_rejects_the_rest() {
    // 合法：单个 emoji / ZWJ 组合 / 普通单字符；trim 后非空即可。
    for ok in ["🦊", "🧭", "👨‍💻", "A", " 🦊 "] {
        let got = normalize_avatar(Some(ok)).unwrap();
        assert!(got.is_some(), "{ok:?} 应被接受");
    }
    assert_eq!(
        normalize_avatar(Some(" 🦊 ")).unwrap().as_deref(),
        Some("🦊"),
        "必须取 trim 后的值"
    );

    // 恢复默认：None 或 trim 后为空。
    for empty in [None, Some(""), Some("   "), Some("\t")] {
        assert_eq!(normalize_avatar(empty).unwrap(), None, "{empty:?} 应清空");
    }

    // 非法：两个字形簇、普通多字长句、控制字符、超出 16 字节。
    for bad in [
        "🦊🐶",
        "hello",
        "a\nb",
        "a\rb",
        "a\tb",
        "a\u{7}b",
        "👨‍👩‍👧‍👦",                // 家庭 ZWJ：25 字节，超上限
        "abcdefghijklmnopq", // 17 字节
    ] {
        assert!(normalize_avatar(Some(bad)).is_err(), "{bad:?} 必须被拒绝");
    }
}

#[test]
fn set_avatar_persists_clears_and_validates() {
    let (_d, s) = store();
    let mut m = meta("thread-a");
    m.updated_at = 7;
    s.create(&m).unwrap();

    // 合法写入后 read_meta 读回；不刷新 updated_at（与 set_tag 同理）。
    assert!(s.set_avatar("thread-a", Some("🦊")).unwrap());
    let got = s.read_meta("thread-a").unwrap().unwrap();
    assert_eq!(got.avatar.as_deref(), Some("🦊"));
    assert_eq!(got.updated_at, 7, "换头像不得刷新 updated_at");

    // 传 None 清空。
    assert!(s.set_avatar("thread-a", None).unwrap());
    assert_eq!(
        s.read_meta("thread-a").unwrap().unwrap().avatar,
        None,
        "None 必须清空头像"
    );

    // 不存在的 thread 返回 Ok(false)。
    assert!(!s.set_avatar("nope", Some("🦊")).unwrap());
}

#[test]
fn legacy_meta_without_new_fields_deserializes_to_defaults() {
    // 严格解析：直接对 **类型** `ThreadMeta` 断言，**绕过** `load()`。
    //
    // 为什么不能只靠下方的盘上往返断言：`load()` 反序列化失败时会回落
    // `rebuild_meta`，而后者硬编码 `tag: None`。任何使 `from_str::<ThreadMeta>`
    // 失败的变化都会让 `load()` 悄悄改走兜底路径，「读回 tag == None」照旧成立
    // —— 该断言对反序列化回归完全失明。已用探针证实：把必填的 `model` 挖掉后，
    // 严格解析报错，而 `load(...).meta.tag` 仍为 `None`。
    //
    // 这份 JSON 省略**全部** `#[serde(default)]` 字段，即最严苛的「旧 meta」形状。
    // 同一份 JSON 同时钉住 tag / last_read_at / last_completed_at / model_ref /
    // extra_roots / content_epoch / last_item_id 诸字段的零迁移默认值。
    let legacy_json =
        r#"{"thread_id":"t","cwd":"/w","model":"m","created_at":1,"updated_at":2,"title":null}"#;
    let legacy: ThreadMeta = serde_json::from_str(legacy_json)
        .expect("旧 meta（缺所有后加字段）必须能被 ThreadMeta 直接反序列化");
    // tag / last_read_at / last_completed_at：缺字段回 None / 0，且不得凭空造出未读。
    assert_eq!(legacy.tag, None, "旧 meta 缺 tag 字段必须回 None（零迁移）");
    assert_eq!(
        legacy.last_read_at, 0,
        "missing last_read_at must read as 0"
    );
    assert_eq!(
        legacy.last_completed_at, 0,
        "missing last_completed_at must read as 0"
    );
    assert!(
        !legacy.is_unread(),
        "a legacy thread must not sprout an unread dot"
    );

    // 对照断言：下面两个字段**没有** serde 对 `Option` 的隐式兜底，其
    // `#[serde(default)]` 是真能失败的 ——
    //   * `permission_mode: ThreadMode`（非 `Option`）：摘掉属性后上面这句
    //     `from_str` 直接报 `missing field permission_mode`；
    //   * `preserve_thinking: bool` 用了 `default = "default_true"`：删掉属性会
    //     静默变 `false`，本断言随即可失败。
    // 已实证：摘掉 `permission_mode` 的 `#[serde(default)]` 后本测试失败；而 `tag`
    // 那条（`Option`）断言不会失败 —— serde derive 的 `missing_field` 对缺字段的
    // `Option<T>` 直接给 `None`（serde-1.0.229 `src/private/de.rs`）。
    assert_eq!(
        legacy.permission_mode,
        ThreadMode::Normal,
        "旧 meta 缺 permission_mode 必须回 Normal（零迁移）"
    );
    assert!(
        legacy.preserve_thinking,
        "旧 meta 缺 preserve_thinking 必须回 true（零迁移）"
    );

    // 同一份旧 meta 也没有 `model_ref` / `extra_roots`：缺字段必须读成 None /
    // 空集（= 单根会话，与关联能力上线前逐字节等价的运行语义）。
    assert_eq!(legacy.model_ref, None);
    assert!(legacy.extra_roots.is_empty());

    // 同样缺失的最老 meta 形状还缺 content_epoch / last_item_id：这条路径**不会**
    // 回退到 `rebuild_meta`，因此只有 `#[serde(default)]` 在位时才能通过。
    assert_eq!(
        legacy.content_epoch, 0,
        "missing content_epoch must read as 0"
    );
    assert_eq!(
        legacy.last_item_id, None,
        "missing last_item_id must read as None"
    );
    assert_eq!(legacy.thread_id, "t", "other fields must survive");

    // 互补属性（保留）：同一份旧 JSON 落盘后经 `load()` 读回仍为 None。
    let (_d, s) = store();
    std::fs::create_dir_all(&s.root).unwrap();
    // 旧格式：没有 tag 字段。
    let legacy = r#"{"thread_id":"thread-a","cwd":"/tmp","model":"m",
            "created_at":1,"updated_at":1,"title":null,"permission_mode":"normal"}"#;
    std::fs::write(s.meta_path("thread-a"), legacy).unwrap();
    assert_eq!(s.load("thread-a").unwrap().unwrap().meta.tag, None);
}

#[test]
fn is_valid_tag_accepts_the_six_ids_only() {
    for id in TAG_IDS {
        assert!(is_valid_tag(id), "{id} 必须是合法标签");
    }
    assert!(!is_valid_tag("gray"), "不含灰色");
    assert!(!is_valid_tag("RED"), "大小写敏感");
    assert!(!is_valid_tag(""));
}

#[test]
fn legacy_meta_on_disk_loads_with_defaults() {
    /// Each row: a legacy on-disk meta JSON written verbatim under its own thread
    /// id, then read back through the row's load path and checked for the
    /// preserved "zero-migration" defaults (and, where relevant, that `cwd` did
    /// not fall back to `rebuild_meta`).
    #[derive(Clone, Copy)]
    enum LoadPath {
        Load,
        LoadForActivation,
    }
    #[derive(Clone, Copy)]
    enum Expect {
        PinSeqNone,
        ForkedFromNoneWithCwd,
        BaselineNoneWithCwd,
        ThreadIdOld,
    }
    struct Case {
        id: &'static str,
        json: &'static str,
        load: LoadPath,
        expect: Expect,
    }
    let cases = [
        Case {
            id: "thread-a",
            // 旧格式：没有 pin_seq 字段。
            json: r#"{"thread_id":"thread-a","cwd":"/tmp","model":"m",
            "created_at":1,"updated_at":1,"title":null,"permission_mode":"normal"}"#,
            load: LoadPath::Load,
            expect: Expect::PinSeqNone,
        },
        Case {
            id: "thread-nofork",
            // 既有 meta 文件全都没有 forked_from。缺 #[serde(default)] 时反序列化
            // 会失败，load 走 rebuild_meta 兜底并把 cwd 冲成空串——这里同时断言 cwd。
            json: r#"{"thread_id":"thread-nofork","cwd":"/tmp/keep-me","model":"m","created_at":1,
                "updated_at":1,"title":null,"permission_mode":"normal"}"#,
            load: LoadPath::Load,
            expect: Expect::ForkedFromNoneWithCwd,
        },
        Case {
            id: "thread-legacy-baseline",
            // A meta written before baselines existed must read as "no record", not as
            // a parse failure: those conversations are still openable, and activation
            // decides what floor to give them.
            json: r#"{"thread_id":"thread-legacy-baseline","cwd":"/tmp/keep-me","model":"m",
                "created_at":1,"updated_at":1,"title":null,"permission_mode":"normal"}"#,
            load: LoadPath::LoadForActivation,
            expect: Expect::BaselineNoneWithCwd,
        },
        Case {
            id: "thread-old",
            // `anchor_sha` 字段已从 `ThreadMeta` 删除，但盘上旧 meta 仍带着它。
            // 必须零迁移、不报错地读进来（`ThreadMeta` 没有 `deny_unknown_fields`）。
            json: r#"{"thread_id":"thread-old","cwd":"/tmp","model":"m","created_at":1,"updated_at":1,
                "title":null,"permission_mode":"normal","pin_seq":null,"board_project":null,
                "card_id":null,"model_ref":null,"reasoning_effort":null,"tag":null,
                "preserve_thinking":true,"extra_roots":[],"role":null,
                "anchor_sha":"deadbeef"}"#,
            load: LoadPath::Load,
            expect: Expect::ThreadIdOld,
        },
    ];
    for case in cases {
        let (_d, s) = store();
        std::fs::create_dir_all(&s.root).unwrap();
        std::fs::write(s.meta_path(case.id), case.json).unwrap();
        let loaded = match case.load {
            LoadPath::Load => s.load(case.id).unwrap().expect("meta must parse"),
            LoadPath::LoadForActivation => s
                .load_for_activation(case.id)
                .unwrap()
                .expect("legacy meta must still be readable"),
        };
        match case.expect {
            Expect::PinSeqNone => assert_eq!(loaded.meta.pin_seq, None, "{}", case.id),
            Expect::ForkedFromNoneWithCwd => {
                assert_eq!(loaded.meta.forked_from, None, "{}", case.id);
                assert_eq!(
                    loaded.meta.cwd, "/tmp/keep-me",
                    "{}: cwd 被冲成空串说明反序列化失败了，走了 rebuild_meta 兜底",
                    case.id
                );
            }
            Expect::BaselineNoneWithCwd => {
                assert_eq!(loaded.meta.sandbox_baseline, None, "{}", case.id);
                assert_eq!(
                    loaded.meta.cwd, "/tmp/keep-me",
                    "{}: cwd reset to empty means the meta failed to parse and was rebuilt",
                    case.id
                );
            }
            Expect::ThreadIdOld => assert_eq!(loaded.meta.thread_id, "thread-old", "{}", case.id),
        }
    }
}

#[test]
fn assign_pin_seqs_reproduces_requested_order_top_to_bottom() {
    let mut cur = HashMap::new();
    cur.insert("a".to_string(), Some(10));
    cur.insert("b".to_string(), Some(20));
    cur.insert("c".to_string(), Some(30));
    // 请求顺序：c, a, b（从顶到底）。
    let order = vec!["c".to_string(), "a".to_string(), "b".to_string()];
    let out = assign_pin_seqs(&order, &cur);
    // 还原顺序：按 seq 降序读出 id，应等于 order。
    let mut pairs: Vec<(&String, i64)> = out.iter().map(|(i, s)| (i, *s)).collect();
    pairs.sort_by_key(|x| std::cmp::Reverse(x.1));
    let got: Vec<&String> = pairs.iter().map(|(i, _)| *i).collect();
    assert_eq!(
        got,
        vec![&"c".to_string(), &"a".to_string(), &"b".to_string()]
    );
    // 互异。
    let mut seqs: Vec<i64> = out.iter().map(|(_, s)| *s).collect();
    seqs.sort_unstable();
    seqs.dedup();
    assert_eq!(seqs.len(), 3, "不得产生重复 seq");
}

#[test]
fn assign_pin_seqs_pads_none_values_and_stays_unique() {
    let order = vec!["a".to_string(), "b".to_string()];
    let mut cur = HashMap::new();
    cur.insert("a".to_string(), None); // 异常态：声称置顶但无 seq
    cur.insert("b".to_string(), Some(5));
    let out = assign_pin_seqs(&order, &cur);
    let mut seqs: Vec<i64> = out.iter().map(|(_, s)| *s).collect();
    seqs.sort_unstable();
    seqs.dedup();
    assert_eq!(seqs.len(), 2, "补号后仍须互异");
    // a 在最顶 → 其 seq 更大。
    let a = out.iter().find(|(i, _)| i == "a").unwrap().1;
    let b = out.iter().find(|(i, _)| i == "b").unwrap().1;
    assert!(a > b);
}

#[test]
fn assign_pin_seqs_is_idempotent() {
    let order = vec!["x".to_string(), "y".to_string()];
    let mut cur = HashMap::new();
    cur.insert("x".to_string(), Some(100));
    cur.insert("y".to_string(), Some(50));
    let first = assign_pin_seqs(&order, &cur);
    let cur2: HashMap<String, Option<i64>> =
        first.iter().map(|(i, s)| (i.clone(), Some(*s))).collect();
    let second = assign_pin_seqs(&order, &cur2);
    let mut a: Vec<i64> = first.iter().map(|(_, s)| *s).collect();
    let mut b: Vec<i64> = second.iter().map(|(_, s)| *s).collect();
    a.sort_unstable();
    b.sort_unstable();
    assert_eq!(a, b, "以当前顺序再算一次应稳定");
}

#[test]
fn fork_copies_items_and_messages() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let mut meta = sample_meta("thread-src");
    meta.title = Some("原始标题".into());
    store.create(&meta).unwrap();

    let messages = vec![yi_agent_core::Message {
        role: yi_agent_core::Role::User,
        content: vec![yi_agent_core::ContentBlock::Text("hi".into())],
    }];
    store
        .append_turn(
            "thread-src",
            &TurnLine::Turn {
                items: vec![crate::protocol::Item::UserMessage {
                    id: "u1".into(),
                    text: "hi".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                usage: None,
                usage_total: None,
                messages: messages.clone(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    let new_id = store.fork_thread("thread-src", "thread-forked").unwrap();
    assert_eq!(new_id, "thread-forked");

    let loaded = store.load("thread-forked").unwrap().unwrap();
    assert_eq!(loaded.items.len(), 1, "items 必须复制过去");
    assert_eq!(loaded.messages.len(), 1, "messages 必须复制过去");
    assert_eq!(loaded.meta.forked_from.as_deref(), Some("thread-src"));
    assert_eq!(
        loaded.meta.title.as_deref(),
        Some("原始标题 (fork)"),
        "标题要标出 fork 来源，否则列表里两条一模一样"
    );
}

/// 源标题本身已是 30 字上限时，直接拼 ` (fork)` 会被 `title_from` 再截一次，
/// 后缀整个丢掉——副本和原会话在侧栏里一模一样。
#[test]
fn fork_keeps_the_marker_when_the_source_title_is_at_the_limit() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let mut meta = sample_meta("thread-long-title");
    meta.title = Some("一二三四五六七八九十一二三四五六七八九十一二三四五六七八九十".into());
    store.create(&meta).unwrap();
    store
        .append_turn(
            "thread-long-title",
            &TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store
        .fork_thread("thread-long-title", "thread-long-forked")
        .unwrap();
    let title = store
        .load("thread-long-forked")
        .unwrap()
        .unwrap()
        .meta
        .title
        .unwrap();

    assert!(
        title.ends_with(" (fork)"),
        "fork 标记必须保留，否则侧栏里两条一模一样: {title}"
    );
    assert!(
        title.chars().count() <= 30,
        "标题仍要遵守 30 字上限: {title}"
    );
}

/// 老会话可能根本没有标题（meta 里 `title` 是 None）。此时不能直接报 None，
/// 否则副本和原件都显示 `(untitled)`，同样分不出谁是谁。
#[test]
fn fork_falls_back_to_the_first_user_message_for_an_untitled_source() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let store_meta = sample_meta("thread-untitled");
    store.create(&store_meta).unwrap();
    store
        .append_turn(
            "thread-untitled",
            &TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages: vec![yi_agent_core::Message {
                    role: yi_agent_core::Role::User,
                    content: vec![yi_agent_core::ContentBlock::Text("帮我改仓库".into())],
                }],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store
        .fork_thread("thread-untitled", "thread-untitled-forked")
        .unwrap();
    let title = store
        .load("thread-untitled-forked")
        .unwrap()
        .unwrap()
        .meta
        .title
        .expect("无标题时也要从首条用户消息派生一个");

    assert_eq!(title, "帮我改仓库 (fork)");
}

#[test]
fn fork_clears_fields_that_would_break_the_desktop() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let mut meta = sample_meta("thread-src2");
    meta.last_item_id = Some("stale-item".into());
    meta.last_read_at = 1_700_000_000_000;
    meta.last_completed_at = 1_700_000_000_000;
    meta.role = Some(LEAD_ROLE.to_string());
    meta.content_epoch = 7;
    store.create(&meta).unwrap();
    store
        .append_turn(
            "thread-src2",
            &TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store.fork_thread("thread-src2", "thread-forked2").unwrap();
    let loaded = store.load("thread-forked2").unwrap().unwrap();

    assert_eq!(
        loaded.meta.last_item_id, None,
        "继承 last_item_id 会让桌面端锚点校验直接拒绝 fork 会话的首轮"
    );
    assert_eq!(loaded.meta.last_read_at, 0, "新会话必须是未读");
    assert_eq!(loaded.meta.last_completed_at, 0, "新会话从未完成过");
    assert_eq!(
        loaded.meta.role, None,
        "不能继承 lead，否则一个项目两个组长"
    );
    assert_eq!(loaded.meta.content_epoch, 0, "新会话的内容世代从头算");
}

#[test]
fn fork_does_not_touch_the_source_thread() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-src3")).unwrap();
    store
        .append_turn(
            "thread-src3",
            &TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    let before = db_snapshot(&store, "thread-src3");

    store.fork_thread("thread-src3", "thread-forked3").unwrap();

    // `fork_thread` 只读源会话:源行一字不动,fork 的写入只落在副本上。
    assert_eq!(
        db_snapshot(&store, "thread-src3"),
        before,
        "fork 是只读操作，不能改源会话的历史"
    );
    assert!(
        store.exists("thread-forked3"),
        "the copy must have been created"
    );
}

#[test]
fn fork_carries_usage_totals() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-src4")).unwrap();
    store
        .append_turn(
            "thread-src4",
            &TurnLine::Turn {
                items: Vec::new(),
                usage: Some(TurnUsage {
                    model: "m".into(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                    prompt_total_tokens: None,
                }),
                usage_total: Some(TurnUsage {
                    model: "m".into(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                    prompt_total_tokens: None,
                }),
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store.fork_thread("thread-src4", "thread-forked4").unwrap();
    let loaded = store.load("thread-forked4").unwrap().unwrap();
    assert_eq!(
        loaded.totals.input_tokens, 100,
        "累计用量必须跟着过去，否则面板归零"
    );
    assert!(
        loaded.usage.is_some(),
        "usage 必须是 Some——rpc/thread.rs:662 的 if let Some(u) 会挡掉 None 的整个通知"
    );
}

/// `thread/delete` 会把 `.yi-agent/attachments/<tid>/` 整个删掉。fork 若不
/// 把附件搬过去，用户「试完分支、删掉旧那条」之后副本里的图片全变空白。
#[test]
fn fork_copies_the_attachment_directory_and_rewrites_paths() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let mut meta = sample_meta("thread-with-files");
    meta.cwd = dir.path().display().to_string();
    store.create(&meta).unwrap();

    let src_dir = dir.path().join(".yi-agent/attachments/thread-with-files");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(src_dir.join("deadbeef-a.png"), b"png-bytes").unwrap();
    // 分片上传的暂存区：未 commit 的半成品，不该跟着副本走。
    std::fs::create_dir_all(src_dir.join(".tmp")).unwrap();
    std::fs::write(src_dir.join(".tmp/upload-1"), b"partial").unwrap();

    let doc = crate::protocol::Attachment {
        name: "a.png".into(),
        path: ".yi-agent/attachments/thread-with-files/deadbeef-a.png".into(),
        mime: Some("image/png".into()),
        size: 9,
    };
    let image = crate::protocol::ImageRef {
        path: ".yi-agent/attachments/thread-with-files/deadbeef-a.png".into(),
        media_type: "image/png".into(),
        size: 9,
        detail: None,
    };
    store
        .append_turn(
            "thread-with-files",
            &TurnLine::Turn {
                items: vec![crate::protocol::Item::UserMessage {
                    id: "u1".into(),
                    text: "看这张图".into(),
                    attachments: vec![doc],
                    images: vec![image],
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                usage: None,
                usage_total: None,
                messages: vec![yi_agent_core::Message {
                    role: yi_agent_core::Role::User,
                    content: vec![yi_agent_core::ContentBlock::Image {
                        source: yi_agent_core::ImageSource::Url("x".into()),
                        detail: Default::default(),
                        path: Some(".yi-agent/attachments/thread-with-files/deadbeef-a.png".into()),
                    }],
                }],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store
        .fork_thread("thread-with-files", "thread-files-forked")
        .unwrap();

    let dst_dir = dir.path().join(".yi-agent/attachments/thread-files-forked");
    assert!(
        dst_dir.join("deadbeef-a.png").is_file(),
        "附件本体必须复制过去"
    );
    assert!(
        !dst_dir.join(".tmp").exists(),
        "分片上传的暂存区不该跟着副本走"
    );
    assert!(
        src_dir.join("deadbeef-a.png").is_file(),
        "源附件必须原样保留"
    );

    let loaded = store.load("thread-files-forked").unwrap().unwrap();
    let want = ".yi-agent/attachments/thread-files-forked/deadbeef-a.png";
    match &loaded.items[0] {
        crate::protocol::Item::UserMessage {
            attachments,
            images,
            ..
        } => {
            assert_eq!(attachments[0].path, want, "文档路径要指到新目录");
            assert_eq!(images[0].path, want, "图片引用同样要改");
        }
        other => panic!("unexpected item: {other:?}"),
    }
    match &loaded.messages[0].content[0] {
        yi_agent_core::ContentBlock::Image { path, .. } => {
            assert_eq!(path.as_deref(), Some(want), "转录里的图片路径也要改");
        }
        other => panic!("unexpected block: {other:?}"),
    }
}

/// 前缀比较必须按**整段目录名**，不能用 starts_with 直接拼：`thread-a` 是
/// `thread-ab` 的前缀，误伤会把另一个会话的引用改到自己头上。
#[test]
fn fork_does_not_rewrite_paths_that_merely_share_the_id_prefix() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let mut meta = sample_meta("thread-a");
    meta.cwd = dir.path().display().to_string();
    store.create(&meta).unwrap();

    let foreign = ".yi-agent/attachments/thread-ab/beef-b.png".to_string();
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![crate::protocol::Item::UserMessage {
                    id: "u1".into(),
                    text: "x".into(),
                    attachments: vec![crate::protocol::Attachment {
                        name: "b.png".into(),
                        path: foreign.clone(),
                        mime: None,
                        size: 1,
                    }],
                    images: Vec::new(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store.fork_thread("thread-a", "thread-a-forked").unwrap();
    let loaded = store.load("thread-a-forked").unwrap().unwrap();
    match &loaded.items[0] {
        crate::protocol::Item::UserMessage { attachments, .. } => {
            assert_eq!(
                attachments[0].path, foreign,
                "只共享前缀的别的会话路径不能被改写"
            );
        }
        other => panic!("unexpected item: {other:?}"),
    }
}

/// 源没有附件目录时不该凭空建一个空目录。
/// `ToolCall.images` 与 `UserInterjection` 也要走重写：漏掉任一条，
/// 副本里那些图片就会指回源会话的目录，源会话被删后变成空白。
#[test]
fn fork_rewrites_tool_call_and_interjection_image_paths() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let mut meta = sample_meta("thread-mixed");
    meta.cwd = dir.path().display().to_string();
    store.create(&meta).unwrap();

    let old = ".yi-agent/attachments/thread-mixed/x.png".to_string();
    let want = ".yi-agent/attachments/thread-mixed-forked/x.png".to_string();
    let img = || crate::protocol::ImageRef {
        path: old.clone(),
        media_type: "image/png".into(),
        size: 1,
        detail: None,
    };
    store
        .append_turn(
            "thread-mixed",
            &TurnLine::Turn {
                items: vec![
                    crate::protocol::Item::ToolCall {
                        id: "c1".into(),
                        call_id: "c1".into(),
                        name: "read_image".into(),
                        input: serde_json::json!({}),
                        status: crate::protocol::ToolStatus::Completed,
                        result: None,
                        images: vec![img()],
                        truncated: false,
                        generating_tokens: None,
                    },
                    crate::protocol::Item::UserInterjection {
                        id: "u2".into(),
                        text: "再看这张".into(),
                        attachments: vec![crate::protocol::Attachment {
                            name: "x.png".into(),
                            path: old.clone(),
                            mime: None,
                            size: 1,
                        }],
                        images: vec![img()],
                        links: Vec::new(),
                        quotes: Vec::new(),
                    },
                ],
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store
        .fork_thread("thread-mixed", "thread-mixed-forked")
        .unwrap();
    let loaded = store.load("thread-mixed-forked").unwrap().unwrap();

    match &loaded.items[0] {
        crate::protocol::Item::ToolCall { images, .. } => {
            assert_eq!(images[0].path, want, "ToolCall.images 必须重写");
        }
        other => panic!("unexpected item: {other:?}"),
    }
    match &loaded.items[1] {
        crate::protocol::Item::UserInterjection {
            attachments,
            images,
            ..
        } => {
            assert_eq!(attachments[0].path, want, "插话的附件也要重写");
            assert_eq!(images[0].path, want, "插话的图片也要重写");
        }
        other => panic!("unexpected item: {other:?}"),
    }
}

#[test]
fn fork_creates_no_attachment_dir_when_the_source_has_none() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let mut meta = sample_meta("thread-no-files");
    meta.cwd = dir.path().display().to_string();
    store.create(&meta).unwrap();
    store
        .append_turn(
            "thread-no-files",
            &TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    store
        .fork_thread("thread-no-files", "thread-no-files-forked")
        .unwrap();

    assert!(
        !dir.path()
            .join(".yi-agent/attachments/thread-no-files-forked")
            .exists(),
        "没有附件就不该建空目录"
    );
}

#[test]
fn fork_rejects_an_unknown_source() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let err = store.fork_thread("thread-nope", "thread-new").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

/// A corrupt source must not be laundered into a clean-looking copy. With a
/// tolerant read the meta would be rebuilt and the copy would claim "no
/// baseline", which activation would then have to treat as unknown history.
#[test]
fn fork_refuses_a_corrupt_source_meta() {
    let (_dir, s) = store();
    std::fs::create_dir_all(&s.root).unwrap();
    std::fs::write(
        s.meta_path("thread-corrupt-src"),
        r#"{"thread_id":"thread-corrupt-src","cwd":"/tmp","model":"m",
                "created_at":1,"updated_at":1,"title":null,"permission_mode":"normal",
                "sandbox_baseline":{"mode":"not-a-mode","promotable":false}}"#,
    )
    .unwrap();
    let error = s
        .fork_thread("thread-corrupt-src", "thread-corrupt-copy")
        .expect_err("a corrupt source must not be forked");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(
        !s.meta_path("thread-corrupt-copy").exists(),
        "a refused fork must not leave a half-created conversation behind"
    );
}

fn sample_meta(id: &str) -> ThreadMeta {
    ThreadMeta {
        thread_id: id.to_string(),
        cwd: "/tmp".into(),
        model: "m".into(),
        created_at: 1,
        updated_at: 1,
        title: None,
        permission_mode: ThreadMode::Normal,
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
    }
}

fn user_item(id: &str, text: &str) -> crate::protocol::Item {
    crate::protocol::Item::UserMessage {
        id: id.into(),
        text: text.into(),
        attachments: Vec::new(),
        images: Vec::new(),
        links: Vec::new(),
        quotes: Vec::new(),
    }
}

#[test]
fn load_without_partial_is_unchanged() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-t1", "hi")],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    let loaded = store.load("thread-a").unwrap().unwrap();
    assert_eq!(loaded.items.len(), 1);
    assert!(!loaded.pending_turn, "no partial file ⇒ nothing pending");
}

/// `Item::Thinking` 走既有 item 机制落盘/回放：append → load 后逐字等价，
/// 且磁盘上的 JSONL **不含**任何凭证（signature / encrypted_content）。
#[test]
fn thinking_item_round_trips_and_stays_credential_free() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    let thinking = crate::protocol::Item::Thinking {
        id: "item-turn1-2".into(),
        text: "cot summary".into(),
        redacted: false,
    };
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-t1", "hi"), thinking.clone()],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    let loaded = store.load("thread-a").unwrap().unwrap();
    assert_eq!(
        loaded.items.last(),
        Some(&thinking),
        "thinking item must replay verbatim after append + load"
    );

    // 落盘不得出现凭证字段：展示条目只带明文与 redacted 位。
    // 读回 SQLite 里那一行 `item_json`(迁后只剩 `threads.db` 一处权威副本)。
    let (rows, _) = db_snapshot(&store, "thread-a");
    let stored = rows.join("\n");
    assert!(stored.contains("\"type\":\"thinking\""), "got: {stored}");
    assert!(
        !stored.contains("signature") && !stored.contains("encrypted_content"),
        "persisted thinking item must never carry a credential: {stored}"
    );
}

#[test]
fn load_merges_an_uncommitted_partial_turn() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-t1", "first")],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    // 崩溃残留：下一轮只写了 partial，主 jsonl 里没有它的首个 item。
    store
        .write_partial(
            "thread-a",
            &PartialTurn {
                turn_id: "turn-t2".into(),
                items: vec![
                    user_item("user-turn-t2", "second"),
                    crate::protocol::Item::AgentMessage {
                        id: "item-turn-t2-1".into(),
                        text: "partial answer".into(),
                    },
                ],
                messages: vec![],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    let loaded = store.load("thread-a").unwrap().unwrap();
    let ids: Vec<String> = loaded
        .items
        .iter()
        .map(|i| crate::protocol::item_id(i).unwrap().to_string())
        .collect();
    assert_eq!(ids, vec!["user-t1", "user-turn-t2", "item-turn-t2-1"]);
    assert!(loaded.pending_turn, "uncommitted partial ⇒ pending_turn");
}

#[test]
fn load_ignores_a_partial_whose_turn_is_already_committed() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    // 收尾成功（提问已进 jsonl），但 delete partial 失败。
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-turn-t2", "second")],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    store
        .write_partial(
            "thread-a",
            &PartialTurn {
                turn_id: "turn-t2".into(),
                items: vec![user_item("user-turn-t2", "second")],
                messages: vec![],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    let loaded = store.load("thread-a").unwrap().unwrap();
    assert_eq!(
        loaded.items.len(),
        1,
        "must not duplicate the committed turn"
    );
    assert!(!loaded.pending_turn);
}

#[test]
fn promote_partial_appends_the_recovered_turn_and_clears_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-t1", "first")],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    store
        .write_partial(
            "thread-a",
            &PartialTurn {
                turn_id: "turn-t2".into(),
                items: vec![
                    user_item("user-turn-t2", "second"),
                    crate::protocol::Item::AgentMessage {
                        id: "item-turn-t2-1".into(),
                        text: "half".into(),
                    },
                ],
                messages: vec![yi_agent_core::Message::user("carried")],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    // 采纳：追加成主 jsonl 的一轮，并清掉 partial。
    assert!(store.promote_partial("thread-a").unwrap());
    assert!(
        !dir.path()
            .join(".yi-agent/threads/thread-a.partial.json")
            .exists()
    );

    // 冷 load：崩溃轮的内容在、只一份、上下文仍是崩溃轮的。
    let loaded = store.load("thread-a").unwrap().unwrap();
    let ids: Vec<String> = loaded
        .items
        .iter()
        .map(|i| crate::protocol::item_id(i).unwrap().to_string())
        .collect();
    assert_eq!(ids, vec!["user-t1", "user-turn-t2", "item-turn-t2-1"]);
    assert!(!loaded.pending_turn);
    assert_eq!(
        loaded.messages,
        vec![yi_agent_core::Message::user("carried")]
    );

    // 幂等：partial 已清，再 promote 是 no-op，绝不重复 append。
    assert!(!store.promote_partial("thread-a").unwrap());
    assert_eq!(
        store.load("thread-a").unwrap().unwrap().items.len(),
        3,
        "must not double-append"
    );
}

#[test]
fn promote_partial_clears_without_appending_when_already_committed() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    // 收尾成功（提问已进 jsonl），但 delete partial 失败。
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-turn-t2", "second")],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    store
        .write_partial(
            "thread-a",
            &PartialTurn {
                turn_id: "turn-t2".into(),
                items: vec![user_item("user-turn-t2", "second")],
                messages: vec![],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    // 判据与 load 一致：首 item id 已在 jsonl ⇒ 不重复 append，只清残留。
    assert!(!store.promote_partial("thread-a").unwrap());
    assert!(
        !dir.path()
            .join(".yi-agent/threads/thread-a.partial.json")
            .exists()
    );
    assert_eq!(
        store.load("thread-a").unwrap().unwrap().items.len(),
        1,
        "must not duplicate the committed turn"
    );
}

#[test]
fn promote_partial_without_a_partial_is_a_noop() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    assert!(!store.promote_partial("thread-a").unwrap());
}

#[test]
fn load_ignores_a_corrupt_partial() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-t1", "hi")],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    let threads = dir.path().join(".yi-agent/threads");
    std::fs::write(threads.join("thread-a.partial.json"), b"{ not json").unwrap();

    let loaded = store.load("thread-a").unwrap().unwrap();
    assert_eq!(loaded.items.len(), 1, "corrupt partial must be ignored");
    assert!(!loaded.pending_turn);
}

#[test]
fn has_pending_turn_tracks_partial_checkpoint_lifecycle() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();

    // 无 partial：false。
    assert!(!store.has_pending_turn("thread-a"));

    // 写入非空 checkpoint：true。
    let partial = PartialTurn {
        turn_id: "turn-1".into(),
        items: vec![Item::AgentMessage {
            id: "item-1".into(),
            text: "half".into(),
        }],
        ..Default::default()
    };
    store.write_partial("thread-a", &partial).unwrap();
    assert!(store.has_pending_turn("thread-a"));

    // clear_partial 后：false。
    store.clear_partial("thread-a").unwrap();
    assert!(!store.has_pending_turn("thread-a"));

    // 重新写入再 promote_partial：采纳并清掉后 false。
    store.write_partial("thread-a", &partial).unwrap();
    assert!(store.has_pending_turn("thread-a"));
    assert!(store.promote_partial("thread-a").unwrap());
    assert!(!store.has_pending_turn("thread-a"));

    // 空文件不算 pending。
    std::fs::write(
        dir.path().join(".yi-agent/threads/thread-a.partial.json"),
        b"",
    )
    .unwrap();
    assert!(!store.has_pending_turn("thread-a"));

    // 未知 id：false（不 panic）。
    assert!(!store.has_pending_turn("no-such-thread"));
}

/// 三种清理入口（clear/delete/truncate）都必须顺带删掉 partial checkpoint 文件；
/// clear 还要幂等（重复清理仍成功）。
#[test]
fn cleanup_operations_remove_the_partial_checkpoint() {
    let partial_path = |dir: &TempDir| dir.path().join(".yi-agent/threads/thread-a.partial.json");

    // clear_partial：删文件且幂等。
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    store
        .write_partial("thread-a", &PartialTurn::default())
        .unwrap();
    store.clear_partial("thread-a").unwrap();
    assert!(
        !partial_path(&dir).exists(),
        "clear_partial must remove the partial"
    );
    // 幂等：再删一次仍成功。
    store.clear_partial("thread-a").unwrap();
    assert!(!partial_path(&dir).exists());

    // delete：删除 thread 时一并删 partial。
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    store
        .write_partial("thread-a", &PartialTurn::default())
        .unwrap();
    assert!(store.delete("thread-a").unwrap());
    assert!(
        !partial_path(&dir).exists(),
        "delete must remove the partial"
    );

    // truncate：截断日志时一并删 partial。
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-a")).unwrap();
    store
        .append_turn(
            "thread-a",
            &TurnLine::Turn {
                items: vec![user_item("user-t1", "hi")],
                usage: None,
                usage_total: None,
                messages: vec![],
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();
    store
        .write_partial("thread-a", &PartialTurn::default())
        .unwrap();
    store.truncate("thread-a").unwrap();
    assert!(
        !partial_path(&dir).exists(),
        "truncate must remove the partial"
    );
}

#[test]
fn driver_fields_round_trip() {
    let meta = ThreadMeta {
        thread_id: "t1".into(),
        cwd: "/w".into(),
        model: "m".into(),
        created_at: 1,
        updated_at: 2,
        title: None,
        permission_mode: ThreadMode::Normal,
        pin_seq: None,
        driver_project: Some("/proj".into()),
        driver_ref: Some("c1".into()),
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
    };
    let text = serde_json::to_string(&meta).unwrap();
    let back: ThreadMeta = serde_json::from_str(&text).unwrap();
    assert_eq!(back.driver_project.as_deref(), Some("/proj"));
    assert_eq!(back.driver_ref.as_deref(), Some("c1"));
}

/// 字段名通用化是**零迁移**的:磁盘上按旧键(`board_project`/`card_id`)写的 meta
/// 仍必须读进新字段——否则升级后所有既有驱动会话都会失去归属,侧栏归组与
/// worktree 判定一并退化。`#[serde(alias = …)]` 是这条保证的唯一实现。
#[test]
fn legacy_meta_written_with_the_old_keys_loads_into_the_new_fields() {
    let json = r#"{"thread_id":"t1","cwd":"/w","model":"m","created_at":1,
            "updated_at":2,"title":null,"board_project":"/proj","card_id":"c1"}"#;
    let meta: ThreadMeta = serde_json::from_str(json).unwrap();
    assert_eq!(
        meta.driver_project.as_deref(),
        Some("/proj"),
        "旧键 board_project 必须读进 driver_project"
    );
    assert_eq!(
        meta.driver_ref.as_deref(),
        Some("c1"),
        "旧键 card_id 必须读进 driver_ref"
    );
}

/// 新键是**唯一**的写出形态:不再双写旧键(单一名字,不留两种盘上表示)。
#[test]
fn the_new_keys_are_the_only_ones_written() {
    let meta = ThreadMeta {
        thread_id: "t1".into(),
        cwd: "/w".into(),
        model: "m".into(),
        created_at: 1,
        updated_at: 2,
        title: None,
        permission_mode: ThreadMode::Normal,
        pin_seq: None,
        driver_project: Some("/proj".into()),
        driver_ref: Some("c1".into()),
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
    };
    let value: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&meta).unwrap()).unwrap();
    assert_eq!(value["driver_project"], "/proj");
    assert_eq!(value["driver_ref"], "c1");
    assert!(
        value.get("board_project").is_none() && value.get("card_id").is_none(),
        "旧键不得再被写出(alias 只用于读): {value}"
    );
}

/// `extra_roots` 落盘后必须原样读回，且**不**写进旧 meta 时也当空集——
/// 后者即「旧库零迁移」。
#[test]
fn extra_roots_round_trip_and_legacy_meta_defaults_empty() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let meta = ThreadMeta {
        extra_roots: vec!["/w/linked-b".into(), "/w/linked-c".into()],
        ..sample_meta("t-roots")
    };
    store.create(&meta).unwrap();
    let loaded = store.load("t-roots").unwrap().unwrap();
    assert_eq!(
        loaded.meta.extra_roots,
        vec!["/w/linked-b".to_string(), "/w/linked-c".to_string()]
    );

    // 旧形状的 meta（无该字段）读成空集。
    let mut value = serde_json::to_value(sample_meta("t-legacy")).unwrap();
    value.as_object_mut().unwrap().remove("extra_roots");
    let back: ThreadMeta = serde_json::from_value(value).unwrap();
    assert!(back.extra_roots.is_empty());
}

#[test]
fn set_model_ref_round_trips() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    let now = now_millis();
    let meta = ThreadMeta {
        thread_id: "t".into(),
        cwd: "/w".into(),
        model: "m".into(),
        created_at: now,
        updated_at: now,
        title: None,
        permission_mode: ThreadMode::Normal,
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
    };
    store.create(&meta).unwrap();
    store.set_model_ref("t", Some("B")).unwrap();
    let loaded = store.load("t").unwrap().unwrap();
    assert_eq!(loaded.meta.model_ref.as_deref(), Some("B"));
    store.set_model_ref("t", None).unwrap();
    let loaded = store.load("t").unwrap().unwrap();
    assert_eq!(loaded.meta.model_ref, None);
}

/// 旧 meta 缺 `reasoning_effort` 字段 → `None`(零迁移);设值往返;
/// 清覆盖回 `None`。与 `set_model_ref_round_trips` 同款:走真实 `create`
/// + `set_reasoning_effort` + `load` 的读-改-写路径。
#[test]
fn reasoning_effort_round_trips_and_legacy_defaults_none() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    // 旧 meta 无该字段(逐字模拟今天的盘上 JSON):反序列化必须给 `None`。
    let json =
        r#"{"thread_id":"t","cwd":"/w","model":"m","created_at":1,"updated_at":2,"title":null}"#;
    let legacy: ThreadMeta = serde_json::from_str(json).unwrap();
    assert_eq!(legacy.reasoning_effort, None, "旧 meta 缺字段必须回 None");

    store.create(&meta("t")).unwrap();
    assert_eq!(
        store.load("t").unwrap().unwrap().meta.reasoning_effort,
        None
    );
    store.set_reasoning_effort("t", Some("high")).unwrap();
    let loaded = store.load("t").unwrap().unwrap();
    assert_eq!(loaded.meta.reasoning_effort.as_deref(), Some("high"));
    store.set_reasoning_effort("t", None).unwrap();
    let loaded = store.load("t").unwrap().unwrap();
    assert_eq!(loaded.meta.reasoning_effort, None);
}

/// 未知 id 必须回 `Err(NotFound)`,与 `set_model` 同一错误语义(调用方据此
/// 映射 `unknown_thread`),而不是静默成功。
#[test]
fn set_reasoning_effort_on_an_unknown_thread_is_not_found() {
    let (_d, s) = store();
    let err = s
        .set_reasoning_effort("ghost", Some("high"))
        .expect_err("an unknown thread must not be silently accepted");
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

/// `preserve_thinking` 的零迁移契约(spec §4.1):旧 meta 缺该字段时必须回
/// `true`(保留),而不是 `bool` 的 `serde(default)` = `false`。
#[test]
fn preserve_thinking_defaults_true_and_legacy_meta_migrates() {
    // 逐字模拟今天的盘上 JSON:没有 preserve_thinking 字段 ⇒ 必须回 true。
    // 必填字段(thread_id/cwd/model/created_at/updated_at/title)照实给全,
    // 只**故意**省掉 preserve_thinking。
    let legacy: ThreadMeta = serde_json::from_str(
        r#"{"thread_id":"t","cwd":"/w","model":"m","created_at":1,"updated_at":2,"title":null}"#,
    )
    .unwrap();
    assert!(
        legacy.preserve_thinking,
        "旧 meta 缺字段必须回 true(零迁移:老会话按「保留」解释)"
    );
}

/// `set_preserve_thinking` + `load` 的真实往返:true/false 都必须落盘并可读回。
#[test]
fn preserve_thinking_round_trips_through_set_and_load() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&meta("t")).unwrap();
    // 新建的 meta 默认保留。
    assert!(
        store.load("t").unwrap().unwrap().meta.preserve_thinking,
        "新建 meta 必须默认保留思考"
    );

    store.set_preserve_thinking("t", false).unwrap();
    assert!(
        !store.load("t").unwrap().unwrap().meta.preserve_thinking,
        "关闭开关必须落盘为 false"
    );

    store.set_preserve_thinking("t", true).unwrap();
    assert!(
        store.load("t").unwrap().unwrap().meta.preserve_thinking,
        "重新开启必须落盘为 true"
    );
}

/// 未知 id 与 `set_reasoning_effort` 同一错误语义:回 `Err(NotFound)`,调用方
/// 据此映射 `unknown_thread`,而不是静默成功。
#[test]
fn set_preserve_thinking_on_an_unknown_thread_is_not_found() {
    let (_d, s) = store();
    let err = s
        .set_preserve_thinking("ghost", false)
        .expect_err("an unknown thread must not be silently accepted");
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

/// 组长标记必须能在落盘后读回,且旧 meta(无 `role`)读取为 `None`。
#[test]
fn role_round_trips_and_legacy_meta_reads_as_none() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());

    let lead = ThreadMeta {
        thread_id: "thread-lead-1".into(),
        cwd: dir.path().display().to_string(),
        model: "m".into(),
        created_at: 1,
        updated_at: 1,
        title: None,
        permission_mode: ThreadMode::Normal,
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        avatar: None,
        preserve_thinking: true,
        extra_roots: Vec::new(),
        role: Some(LEAD_ROLE.to_string()),
        content_epoch: 0,
        last_item_id: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
        sandbox_baseline: None,
    };
    store.create(&lead).unwrap();
    store
        .append_turn(
            "thread-lead-1",
            &TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages: Vec::new(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
        .unwrap();

    let found = store.find_lead().unwrap().expect("lead must be found");
    assert_eq!(found.thread_id, "thread-lead-1");
    assert_eq!(found.role.as_deref(), Some(LEAD_ROLE));

    // 旧 meta:手工写一份不含 `role` 的 JSON,必须读成 None 且不被 find_lead 选中。
    let raw = serde_json::json!({
        "thread_id": "thread-old-1",
        "cwd": dir.path().display().to_string(),
        "model": "m",
        "created_at": 2,
        "updated_at": 2,
        "title": null,
        "permission_mode": "normal",
        "pin_seq": null,
        "driver_project": null,
        "driver_ref": null,
        "model_ref": null,
        "reasoning_effort": null,
        "preserve_thinking": true
    });
    std::fs::write(
        dir.path().join(".yi-agent/threads/thread-old-1.meta.json"),
        serde_json::to_vec_pretty(&raw).unwrap(),
    )
    .unwrap();
    let loaded = store.load("thread-old-1").unwrap().unwrap();
    assert_eq!(
        loaded.meta.role, None,
        "legacy meta must read as a plain thread"
    );
    // 组长仍只有那一个。
    assert_eq!(
        store.find_lead().unwrap().unwrap().thread_id,
        "thread-lead-1"
    );
}

/// 多个组长并存(理论上的异常态)时 `find_lead` 必须稳定返回最早创建的那个,
/// 使懒创建幂等:并发两次调用不会在第二次又造一个新组长。
#[test]
fn find_lead_is_stable_when_more_than_one_exists() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    for (id, created) in [("thread-lead-b", 20i64), ("thread-lead-a", 10i64)] {
        store
            .create(&ThreadMeta {
                thread_id: id.into(),
                cwd: dir.path().display().to_string(),
                model: "m".into(),
                created_at: created,
                updated_at: created,
                title: None,
                permission_mode: ThreadMode::Normal,
                pin_seq: None,
                driver_project: None,
                driver_ref: None,
                model_ref: None,
                reasoning_effort: None,
                tag: None,
                avatar: None,
                preserve_thinking: true,
                extra_roots: Vec::new(),
                role: Some(LEAD_ROLE.to_string()),
                content_epoch: 0,
                last_item_id: None,
                last_read_at: 0,
                last_completed_at: 0,
                last_input_at: 0,
                forked_from: None,
                sandbox_baseline: None,
            })
            .unwrap();
        store
            .append_turn(
                id,
                &TurnLine::Turn {
                    items: Vec::new(),
                    usage: None,
                    usage_total: None,
                    messages: Vec::new(),
                    turn_id: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                },
            )
            .unwrap();
    }
    assert_eq!(
        store.find_lead().unwrap().unwrap().thread_id,
        "thread-lead-a"
    );
    assert_eq!(
        store.find_lead().unwrap().unwrap().thread_id,
        "thread-lead-a"
    );
}

/// 项目键必须是 `<cwd>/.yi-agent` 的 canonical 路径:同一 cwd 的两种写法
/// (含符号链接)必须得到同一个键,否则会造出两个组长。
#[test]
fn project_key_is_canonical_and_stable() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    let store = ThreadStore::new(&real);
    assert_eq!(
        store.project_key(),
        real.join(".yi-agent").display().to_string()
    );
    assert_eq!(store.project_key(), store.project_key());
}

/// 插件 worktree 不是「项目」:它里面**没有**组长。
///
/// 一条落在那里的 `role:"lead"` meta 是假组长(真机数据里已有 9 例:
/// 卡片会话 `ask_lead` → `resolve_lead_target` 在 worktree 里懒创建)。
/// `find_lead` 必须无视它,否则该 worktree 会在侧栏里变成一个带组长的
/// 顶层项目组。
///
/// 路径判据本身住在 [`crate::driver_worktree`](它自己的单测覆盖各条路径),
/// 这里只钉「`is_lead_meta` 确实用了那个判据」。
#[test]
fn a_kanban_worktree_never_hosts_a_lead() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join(".worktrees/kanban/card-1");
    std::fs::create_dir_all(&worktree).unwrap();
    let store = ThreadStore::new(&worktree);
    let mut phantom = meta("thread-lead-phantom");
    phantom.cwd = worktree.display().to_string();
    phantom.role = Some(LEAD_ROLE.to_string());
    store.create(&phantom).unwrap();

    assert!(
        store.find_lead().unwrap().is_none(),
        "a card worktree has no lead, even when a lead meta sits there"
    );

    // 同一个 role 落在普通项目目录里仍被认成组长:排除的是**路径**,不是 role。
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let project_store = ThreadStore::new(&project);
    let mut real = meta("thread-lead-real");
    real.cwd = project.display().to_string();
    real.role = Some(LEAD_ROLE.to_string());
    project_store.create(&real).unwrap();
    assert_eq!(
        project_store.find_lead().unwrap().unwrap().thread_id,
        "thread-lead-real"
    );
}

/// 未读由两个时间戳派生：`last_completed_at > last_read_at`。
///
/// 这条测试钉住判定式本身：新建的会话两个水位都是 0 ⇒ 不未读（旧数据零迁移
/// 的结果）；只写完成时间 ⇒ 未读；已读推进到完成之后 ⇒ 不再未读。
#[test]
fn unread_is_derived_from_the_two_watermarks() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let fresh = s.load("thread-a").unwrap().unwrap().meta;
    assert_eq!(fresh.last_read_at, 0, "a new thread has never been read");
    assert_eq!(fresh.last_completed_at, 0);
    assert!(
        !fresh.is_unread(),
        "0/0 must read as read: old metas predate the field and must not sprout dots"
    );

    let completed = s
        .mark_turn_completed("thread-a", now_millis())
        .unwrap()
        .expect("thread exists");
    assert!(completed > 0);
    let done = s.load("thread-a").unwrap().unwrap().meta;
    assert!(done.last_completed_at > 0);
    assert!(
        done.is_unread(),
        "a completion after the read mark is unread"
    );

    let (read_at, completed_at) = s.mark_read("thread-a").unwrap().expect("thread exists");
    assert_eq!(
        completed_at, done.last_completed_at,
        "both watermarks come back together"
    );
    let after = s.load("thread-a").unwrap().unwrap().meta;
    assert_eq!(after.last_read_at, read_at);
    assert!(!after.is_unread(), "reading clears the dot");
}

/// 已读水位单调：重复标记不倒退，也不刷新 `updated_at`。
#[test]
fn mark_read_is_monotonic_and_does_not_touch_updated_at() {
    let (_d, s) = store();
    let mut m = meta("thread-a");
    m.updated_at = 7;
    s.create(&m).unwrap();

    let (first, _) = s.mark_read("thread-a").unwrap().expect("thread exists");
    assert!(first > 0);
    // 打已读是用户视图标记而非会话活动：不得把该行顶到列表最上方。
    assert_eq!(
        s.load("thread-a").unwrap().unwrap().meta.updated_at,
        7,
        "marking read must not refresh updated_at"
    );

    // 第二次标记：`now` 可能相等或更大，但绝不能更小。
    let (second, _) = s.mark_read("thread-a").unwrap().expect("thread exists");
    assert!(
        second >= first,
        "the read watermark must never go backwards"
    );

    // 时钟被拨回时也取 max：直接写一个更小的值验证同一个不变量。
    s.set_last_read_at_for_test("thread-a", 1).unwrap();
    let (back, _) = s.mark_read("thread-a").unwrap().expect("thread exists");
    assert!(
        back >= second,
        "a clock rollback must not rewind the watermark"
    );
}

/// 水位没推进时**不写盘**：重复点开同一个会话不该白改一次 meta 的 mtime。
///
/// 判据用 mtime 而不是内容：内容在两种写法下都一样，区别只在于有没有真的
/// 走一次「序列化 + 原子 rename」。盯着 meta 的 watcher 正是靠 mtime 判断
/// 「要不要重读」，所以无谓的写会变成无谓的重读。
#[test]
fn marking_read_without_advancing_writes_nothing() {
    let (d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let path = d.path().join(".yi-agent/threads/thread-a.meta.json");

    let (first, _) = s.mark_read("thread-a").unwrap().expect("thread exists");
    assert!(first > 0);
    let after_first = std::fs::metadata(&path).unwrap().modified().unwrap();

    // 把水位钉到「很远的将来」，再标记一次：`max(旧值, now)` 仍是旧值。
    s.set_last_read_at_for_test("thread-a", first + 10_000_000)
        .unwrap();
    let pinned = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert!(pinned >= after_first);

    let (again, _) = s.mark_read("thread-a").unwrap().expect("thread exists");
    assert_eq!(again, first + 10_000_000, "the watermark must not move");
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        pinned,
        "a no-op read mark must not rewrite the meta file"
    );
}

/// 同一个完成时刻记两次只写一次盘（失败路径与常规收尾可能都走到这里）。
#[test]
fn recording_the_same_completion_twice_writes_once() {
    let (d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let path = d.path().join(".yi-agent/threads/thread-a.meta.json");

    let at = now_millis();
    let first = s
        .mark_turn_completed("thread-a", at)
        .unwrap()
        .expect("thread exists");
    assert_eq!(first, at);
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();

    let second = s
        .mark_turn_completed("thread-a", at)
        .unwrap()
        .expect("thread exists");
    assert_eq!(second, at, "the completion time must not move");
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        written,
        "recording the same completion twice must not rewrite the meta file"
    );

    // 更早的时间同样不推进（时钟回拨 / 乱序收尾）。
    let third = s
        .mark_turn_completed("thread-a", at - 1000)
        .unwrap()
        .expect("thread exists");
    assert_eq!(third, at, "the completion watermark only moves forward");
}

#[test]
fn bump_content_epoch_increments_without_touching_updated_at() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let before = s.load("thread-a").unwrap().unwrap().meta;

    assert!(
        s.bump_content_epoch("thread-a").unwrap(),
        "an existing thread must bump"
    );
    let after = s.load("thread-a").unwrap().unwrap().meta;
    assert_eq!(after.content_epoch, before.content_epoch + 1);
    // 世代变更属内容维护，不是会话活动：不得改变按 updated_at 的列表顺序。
    assert_eq!(
        after.updated_at, before.updated_at,
        "bump must not touch updated_at"
    );

    assert!(s.bump_content_epoch("thread-a").unwrap());
    assert_eq!(
        s.load("thread-a").unwrap().unwrap().meta.content_epoch,
        2,
        "each bump advances by exactly one"
    );
}

#[test]
fn contains_item_id_matches_only_ids_present_in_the_log() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::AgentMessage {
                id: "a-1".into(),
                text: "hi".into(),
            }],
            vec![],
        ),
    )
    .unwrap();

    assert!(s.contains_item_id("thread-a", "a-1").unwrap());
    assert!(!s.contains_item_id("thread-a", "a-2").unwrap());
    // 清空日志后锚点即失效——这正是 `thread/clear` 后的形状。
    s.truncate("thread-a").unwrap();
    assert!(!s.contains_item_id("thread-a", "a-1").unwrap());
}

#[test]
fn contains_item_id_on_an_unknown_thread_is_false_not_an_error() {
    // 未知会话（没有日志文件）⇒ 不匹配，而不是把整个握手带崩。这条是 C 判据
    // （`turn/start` 的锚点校验）与握手裁决的**唯一权威入口**，必须钉住：
    // `read_log` 在文件不存在时返回空 items ⇒ `false`（fail-closed，宁可让
    // 客户端多补一次，也不同意为锚点仍在）。
    let (_d, s) = store();
    assert!(!s.contains_item_id("never-created", "a-1").unwrap());
}

#[test]
fn contains_item_id_does_not_false_positive_on_body_text() {
    // 轻量扫描先做子串预筛再精确校验。正文里出现别的 item id **字符串**
    // 时若只靠子串就判命中，客户端会被骗成「锚点仍在」而漏掉一次全量。
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::UserMessage {
                id: "msg-1".into(),
                text: "mentioning item-999 in text".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            }],
            vec![],
        ),
    )
    .unwrap();

    assert!(s.contains_item_id("thread-a", "msg-1").unwrap());
    assert!(
        !s.contains_item_id("thread-a", "item-999").unwrap(),
        "an id-shaped substring in a message body is not an item id"
    );
}

#[test]
fn contains_item_id_skips_corrupt_lines_and_finds_partial() {
    // 两条判据：坏行(旧 `.jsonl`)在迁移时只是被跳过、不中断扫描；未提交的
    // `.partial.json` 里的 item 仍算「在」（崩溃恢复后锚点不该被判缺失）。
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    let good1 = serde_json::to_string(&turn(
        vec![Item::AgentMessage {
            id: "a-1".into(),
            text: "hi".into(),
        }],
        vec![],
    ))
    .unwrap();
    let good2 = serde_json::to_string(&turn(
        vec![Item::AgentMessage {
            id: "a-2".into(),
            text: "after the corrupt line".into(),
        }],
        vec![],
    ))
    .unwrap();
    write_file(
        &s.log_path("thread-a"),
        format!("{good1}\n{{ not json\n{good2}\n").as_bytes(),
    );
    s.write_partial(
        "thread-a",
        &PartialTurn {
            turn_id: "turn-pending".into(),
            items: vec![Item::AgentMessage {
                id: "p-1".into(),
                text: "pending".into(),
            }],
            ..Default::default()
        },
    )
    .unwrap();

    assert!(s.contains_item_id("thread-a", "a-1").unwrap());
    assert!(
        s.contains_item_id("thread-a", "a-2").unwrap(),
        "a corrupt line must not abort the scan"
    );
    assert!(
        s.contains_item_id("thread-a", "p-1").unwrap(),
        "an uncommitted partial must still count as present"
    );
    assert!(!s.contains_item_id("thread-a", "nope").unwrap());
}

#[test]
fn contains_item_id_reports_a_partial_only_anchor_as_present() {
    // 钉住「相对旧实现的刻意放宽」这一条后果，而不是只钉它没崩。
    //
    // 旧实现（39da3943 的 `read_log` 版本）只扫主 `.jsonl`，partial 里的 id
    // 一律判「缺失」。新实现查 partial 后判「在」，于是**只存在于未提交
    // partial** 的锚点由「缺失」变为「在」。`rpc/turn.rs` 的 `contextAnchor`
    // 网关正是 `contains_item_id` 的第二个调用方，所以这里的变化直接等于
    // 「未提交 partial 里的锚点不再报 stale_context」。
    //
    // 主日志刻意非空（与锚点无关），证明命中确实来自 partial 而非空日志兜底。
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::AgentMessage {
                id: "committed-1".into(),
                text: "already on the main log".into(),
            }],
            vec![],
        ),
    )
    .unwrap();
    s.write_partial(
        "thread-a",
        &PartialTurn {
            turn_id: "turn-crashed".into(),
            items: vec![Item::AgentMessage {
                id: "partial-only".into(),
                text: "never committed".into(),
            }],
            ..Default::default()
        },
    )
    .unwrap();

    // 主日志里的照常命中。
    assert!(s.contains_item_id("thread-a", "committed-1").unwrap());
    // 只存在于未提交 partial 的也算「在」——这是本用例要钉的语义放宽。
    assert!(
        s.contains_item_id("thread-a", "partial-only").unwrap(),
        "an anchor living only in an uncommitted partial counts as present \
             (deliberate widening; drives turn/start contextAnchor acceptance)"
    );
    // 两边都没有的仍然是「缺失」，别把放宽误扩成「什么都算在」。
    assert!(!s.contains_item_id("thread-a", "nowhere").unwrap());
}

// ---- `read_item`：`thread/readItem` 的存储入口 ---------------------
// 四条路径都要钉住，因为它们映射成**三个不同的线上错误码**：
// 命中 ⇒ Ok(Found)、会话不存在 ⇒ unknown_thread、会话在但 item 不在 ⇒
// 参数错误。任何一个走岔都会让手机端在「展开被截断的 toolCall」时看到
// 误导性的提示。

#[test]
fn read_item_finds_a_committed_item_in_sqlite() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::AgentMessage {
                id: "a-1".into(),
                text: "hello".into(),
            }],
            vec![],
        ),
    )
    .unwrap();

    match s.read_item("thread-a", "a-1").unwrap() {
        ReadItemLookup::Found(Item::AgentMessage { id, text, .. }) => {
            assert_eq!(id, "a-1");
            assert_eq!(text, "hello");
        }
        other => panic!("expected Found(agentMessage), got {other:?}"),
    }
}

#[test]
fn read_item_finds_an_item_that_only_lives_in_the_uncommitted_partial() {
    // 正在跑的回合里 toolCall 还没落库。若 `read_item` 只查 SQLite，手机端
    // 展开这条被截断的卡片就会拿到 NotFound——而它明明就在屏幕上。
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::AgentMessage {
                id: "committed-1".into(),
                text: "already on disk".into(),
            }],
            vec![],
        ),
    )
    .unwrap();
    s.write_partial(
        "thread-a",
        &PartialTurn {
            turn_id: "turn-pending".into(),
            items: vec![Item::ToolCall {
                id: "p-tool".into(),
                call_id: "c1".into(),
                name: "bash".into(),
                input: serde_json::json!({ "command": "ls" }),
                status: crate::protocol::ToolStatus::Running,
                result: None,
                images: Vec::new(),
                truncated: false,
                generating_tokens: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();

    match s.read_item("thread-a", "p-tool").unwrap() {
        ReadItemLookup::Found(Item::ToolCall { id, name, .. }) => {
            assert_eq!(id, "p-tool");
            assert_eq!(name, "bash");
        }
        other => panic!("expected Found(toolCall) from the partial, got {other:?}"),
    }
}

#[test]
fn read_item_reports_a_known_thread_with_a_missing_item_as_not_found() {
    // 「会话在、item 不在」必须与「会话不在」区分开：前者是参数错误，
    // 后者是 unknown_thread。合并成一种会让删掉的 item 看起来像整个会话没了。
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::AgentMessage {
                id: "a-1".into(),
                text: "hi".into(),
            }],
            vec![],
        ),
    )
    .unwrap();

    assert!(matches!(
        s.read_item("thread-a", "nope").unwrap(),
        ReadItemLookup::NotFound
    ));
}

#[test]
fn read_item_reports_an_unknown_thread_as_unknown_thread() {
    let (_d, s) = store();
    assert!(matches!(
        s.read_item("never-created", "a-1").unwrap(),
        ReadItemLookup::UnknownThread
    ));
}

#[test]
fn read_item_rejects_a_malformed_thread_id() {
    let (_d, s) = store();
    assert!(s.read_item("bad/id", "a-1").is_err());
}

#[test]
fn read_item_returns_the_untruncated_payload() {
    // 这条是整条链路的**目的**所在：列表里被截断的 50 KB `content` 必须
    // 能从 `read_item` 原样取回，否则「按需拉全文」等于没实现。
    let big = "内".repeat(20_000);
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![Item::ToolCall {
                id: "t-1".into(),
                call_id: "c1".into(),
                name: "write".into(),
                input: serde_json::json!({ "path": "a.txt", "content": big }),
                status: crate::protocol::ToolStatus::Completed,
                result: None,
                images: Vec::new(),
                truncated: false,
                generating_tokens: None,
            }],
            vec![],
        ),
    )
    .unwrap();

    match s.read_item("thread-a", "t-1").unwrap() {
        ReadItemLookup::Found(Item::ToolCall {
            input, truncated, ..
        }) => {
            assert_eq!(
                input["content"].as_str().unwrap().chars().count(),
                20_000,
                "the full payload must come back byte-for-byte"
            );
            assert!(!truncated);
        }
        other => panic!("expected Found(toolCall), got {other:?}"),
    }
}

#[test]
fn contains_item_id_rejects_a_malformed_id() {
    // 非法 id（含路径分隔符）是**调用方 bug**，不是"不匹配"：必须 Err，
    // 否则会静默把一次畸形请求当成"锚点不存在"而误判失效。
    let (_d, s) = store();
    assert!(s.contains_item_id("bad/id", "a-1").is_err());
}

#[test]
fn set_last_item_id_records_and_clears_the_cursor() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.set_last_item_id("thread-a", Some("i-9")).unwrap();
    assert_eq!(
        s.load("thread-a")
            .unwrap()
            .unwrap()
            .meta
            .last_item_id
            .as_deref(),
        Some("i-9")
    );
    s.set_last_item_id("thread-a", None).unwrap();
    assert_eq!(s.load("thread-a").unwrap().unwrap().meta.last_item_id, None);
}

/// The user's requirement: after a crash, everything produced must still be
/// visible. A checkpoint written mid-turn must survive `load` intact and be
/// promotable into the authoritative log.
///
/// This pins existing behaviour; it does not ask for any change. It exists so
/// a future "optimisation" cannot silently thin the checkpoint.
#[test]
fn a_crash_mid_turn_loses_none_of_the_completed_items() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-crash")).unwrap();

    // A turn in progress: the opening prompt plus N completed items.
    // Built inline like the existing partial tests do — there is no
    // `assistant_item` helper in this module.
    let mut items = vec![user_item("user-turn-x", "do the thing")];
    for i in 0..50 {
        items.push(crate::protocol::Item::AgentMessage {
            id: format!("item-turn-x-{i}"),
            text: format!("step {i}"),
        });
    }
    store
        .write_partial(
            "thread-crash",
            &PartialTurn {
                turn_id: "turn-x".into(),
                items: items.clone(),
                messages: Vec::new(),
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    // Crash here: nothing else is written. Resume must see everything.
    let loaded = store.load("thread-crash").unwrap().unwrap();
    assert!(loaded.pending_turn, "an uncommitted turn must be reported");
    assert_eq!(
        loaded.items.len(),
        items.len(),
        "a crash must not lose completed items"
    );

    // And promoting it must make the content authoritative, not drop it.
    assert!(store.promote_partial("thread-crash").unwrap());
    let after = store.load("thread-crash").unwrap().unwrap();
    assert!(!after.pending_turn);
    assert_eq!(after.items.len(), items.len());
}

/// The driver checkpoints the opening prompt before the model is even called
/// (`server.rs` "turn 开始就把提问落进 checkpoint"). A crash immediately
/// after that must still show the question the user typed.
#[test]
fn the_opening_prompt_survives_an_immediate_crash() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = ThreadStore::new(dir.path());
    store.create(&sample_meta("thread-early")).unwrap();

    store
        .write_partial(
            "thread-early",
            &PartialTurn {
                turn_id: "turn-e".into(),
                items: vec![user_item("user-turn-e", "did you save me?")],
                messages: Vec::new(),
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();

    let loaded = store.load("thread-early").unwrap().unwrap();
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(
        crate::protocol::item_id(&loaded.items[0]),
        Some("user-turn-e"),
        "the opening prompt must be recoverable"
    );
}

#[test]
fn thread_lock_is_reacquirable_after_drop() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    {
        let _g = acquire_thread_lock(root, "thread-reacq").unwrap();
    }
    // drop 之后必须能重新拿到：进程内表要清干净，否则同一进程内
    // 「关掉再打开同一会话」会永远返回同一个旧 Arc（且内核锁状态不明）。
    let again = acquire_thread_lock(root, "thread-reacq").unwrap();
    assert!(Arc::strong_count(&again) >= 1);
}

/// 非 Busy 的 flock 失败（这里用真实 EBADF）必须是 `Io`，**不能**打印后
/// 放行——放行意味着两个进程同时写同一份历史。走到这条路径需要真正的 flock
/// 失败，而不是文件 open 失败。
#[test]
#[cfg(unix)]
fn a_real_flock_failure_classifies_as_io_not_busy() {
    // 从无效 fd 上真跑一次 flock，拿到内核给的 EBADF。
    let bad_fd: std::os::unix::io::RawFd = -1;
    assert_ne!(
        unsafe { libc::flock(bad_fd, libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let error = std::io::Error::last_os_error();
    assert_eq!(error.raw_os_error(), Some(libc::EBADF));

    match classify_flock_error(error, "thread-ebadf", Path::new("/tmp/x.lock")) {
        ThreadLockError::Io(io) => {
            assert!(
                io.to_string().contains("flock failed"),
                "故障必须带上说明: {io}"
            );
        }
        other => panic!("真故障必须报 Io，实际: {other:?}"),
    }
}

/// EWOULDBLOCK 走同一分类函数时必须变成 Busy（而不是 Io）。
#[test]
#[cfg(unix)]
fn a_would_block_flock_failure_classifies_as_busy() {
    let error = std::io::Error::from_raw_os_error(libc::EWOULDBLOCK);
    match classify_flock_error(error, "thread-busy", Path::new("/tmp/x.lock")) {
        ThreadLockError::Busy(busy) => assert_eq!(busy.thread_id, "thread-busy"),
        other => panic!("被占用必须报 Busy，实际: {other:?}"),
    }
}

#[test]
fn thread_lock_reports_io_failure_not_busy() {
    // `.yi-agent` 被一个普通文件占住时，锁文件建不出来。这**不是**
    // 「会话被占用」——若报成 Busy，用户会去找一个并不存在的另一个实例。
    let dir = TempDir::new().unwrap();
    let workdir = dir.path();
    std::fs::write(workdir.join(".yi-agent"), b"not a directory").unwrap();
    let root = workdir.join(".yi-agent").join("threads");

    match acquire_thread_lock(&root, "thread-io-fail") {
        Err(ThreadLockError::Io(_)) => {}
        Err(other) => panic!("IO 故障必须报 Io，实际: {other:?}"),
        Ok(_) => panic!("建不出锁文件时必须失败，而不是静默放行"),
    }
}

/// Absent (compatible history) and present-but-null (a claim that cannot be
/// honored) must not collapse into the same answer.
#[test]
fn a_present_but_null_baseline_is_refused_at_activation() {
    let (_dir, s) = store();
    std::fs::create_dir_all(&s.root).unwrap();
    std::fs::write(
        s.meta_path("thread-null-baseline"),
        r#"{"thread_id":"thread-null-baseline","cwd":"/tmp","model":"m",
                "created_at":1,"updated_at":1,"title":null,"permission_mode":"normal",
                "sandbox_baseline":null}"#,
    )
    .unwrap();
    let error = s
        .load_for_activation("thread-null-baseline")
        .expect_err("an explicit null baseline must not activate");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    // The tolerant read still works: listing must never hide a thread.
    assert!(s.load("thread-null-baseline").unwrap().is_some());
}

#[test]
fn an_unknown_baseline_mode_is_refused_at_activation() {
    let (_dir, s) = store();
    std::fs::create_dir_all(&s.root).unwrap();
    std::fs::write(
        s.meta_path("thread-bad-mode"),
        r#"{"thread_id":"thread-bad-mode","cwd":"/tmp","model":"m",
                "created_at":1,"updated_at":1,"title":null,"permission_mode":"normal",
                "sandbox_baseline":{"mode":"god-mode","promotable":true}}"#,
    )
    .unwrap();
    let error = s
        .load_for_activation("thread-bad-mode")
        .expect_err("an unknown sandbox mode must not activate");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn a_wrongly_shaped_baseline_is_refused_at_activation() {
    let (_dir, s) = store();
    std::fs::create_dir_all(&s.root).unwrap();
    std::fs::write(
        s.meta_path("thread-bad-shape"),
        r#"{"thread_id":"thread-bad-shape","cwd":"/tmp","model":"m",
                "created_at":1,"updated_at":1,"title":null,"permission_mode":"normal",
                "sandbox_baseline":{"mode":"workspace-write","promotable":"yes"}}"#,
    )
    .unwrap();
    assert!(
        s.load_for_activation("thread-bad-shape").is_err(),
        "a string where a bool belongs is corruption, not history"
    );
}

#[test]
fn a_read_only_baseline_is_persisted_with_promotion_off() {
    let (_dir, s) = store();
    let mut meta = sample_meta("thread-ro");
    meta.sandbox_baseline = Some(
        crate::session_sandbox::SandboxBaseline::new("read-only", true)
            .expect("read-only is a valid mode"),
    );
    s.create(&meta).unwrap();
    let loaded = s.load_for_activation("thread-ro").unwrap().unwrap();
    let baseline = loaded
        .meta
        .sandbox_baseline
        .expect("baseline must round-trip");
    assert!(!baseline.promotable, "read-only can never be promotable");
}

#[test]
fn a_baseline_round_trips_through_disk() {
    let (_dir, s) = store();
    let mut meta = sample_meta("thread-baseline-roundtrip");
    meta.sandbox_baseline =
        Some(crate::session_sandbox::SandboxBaseline::new("workspace-write", true).unwrap());
    s.create(&meta).unwrap();
    let raw = std::fs::read_to_string(s.meta_path("thread-baseline-roundtrip")).unwrap();
    assert!(
        raw.contains("\"sandbox_baseline\""),
        "the baseline must actually be written, not dropped by serde"
    );
    let loaded = s
        .load_for_activation("thread-baseline-roundtrip")
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded.meta.sandbox_baseline, meta.sandbox_baseline,
        "the record read back must be the record written"
    );
}

/// An unrecorded baseline carries forward on fork: the copied history ran
/// under the source's sandbox, so the copy must not be widened.
#[test]
fn a_fork_inherits_the_source_baseline() {
    let (_dir, s) = store();
    let mut meta = sample_meta("thread-src");
    meta.sandbox_baseline =
        Some(crate::session_sandbox::SandboxBaseline::new("read-only", false).unwrap());
    s.create(&meta).unwrap();
    s.fork_thread("thread-src", "thread-copy").unwrap();
    let forked = s.load("thread-copy").unwrap().expect("forked thread");
    assert_eq!(
        forked.meta.sandbox_baseline, meta.sandbox_baseline,
        "a fork must not adopt today's default instead of the source's sandbox"
    );
}

// --- 跨进程会话写锁（Task 1）---

#[test]
fn thread_lock_is_idempotent_within_a_process() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let a = acquire_thread_lock(root, "thread-lock-idem").unwrap();
    let b = acquire_thread_lock(root, "thread-lock-idem").unwrap();
    // 同一进程内必须拿到同一个 Arc，否则 flock 按描述符加锁会自欺欺人
    assert!(Arc::ptr_eq(&a, &b));
}

#[test]
fn thread_lock_file_survives_release() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    {
        let _g = acquire_thread_lock(root, "thread-lock-keep").unwrap();
    }
    assert!(
        thread_lock_path(root, "thread-lock-keep").exists(),
        "锁文件不能被删除：删了会让已持有旧 inode 的进程与新建同名文件的进程都以为持锁"
    );
}

#[test]
fn thread_lock_rejects_a_second_process() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let _held = acquire_thread_lock(root, "thread-lock-proc").unwrap();

    // 子进程尝试拿同一把锁：必须失败
    let exe = std::env::current_exe().unwrap();
    let output = std::process::Command::new(exe)
        .args([
            "--exact",
            "thread_store::tests::child_tries_thread_lock",
            "--nocapture",
            "--ignored",
        ])
        .env("YI_LOCK_ROOT", root)
        .env("YI_LOCK_THREAD", "thread-lock-proc")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("LOCK_BUSY"),
        "子进程应报告 LOCK_BUSY，实际: {stderr}"
    );
}

// -----------------------------------------------------------------
// SQLite 后端：懒迁移 + `read_items_page`
// -----------------------------------------------------------------

/// 造一行旧版 `.jsonl`（2 个 turn + 1 条损坏行），模拟存量会话。
fn write_legacy_log(s: &ThreadStore, id: &str) -> String {
    let turn1 = serde_json::json!({
        "type": "turn",
        "items": [{"type": "agentMessage", "id": "legacy-1", "text": "one"}],
        "messages": [{"role": "User", "content": [{"Text": "ctx-one"}]}],
    });
    let turn2 = serde_json::json!({
        "type": "turn",
        "items": [
            {"type": "agentMessage", "id": "legacy-2", "text": "two"},
            {"type": "agentMessage", "id": "legacy-3", "text": "three"},
        ],
        "messages": [{"role": "User", "content": [{"Text": "ctx-two"}]}],
    });
    let text = format!("{turn1}\n{{ not json\n{turn2}\n");
    // Sanity: the fixture must actually parse as two turns, else the test
    // would "pass" on an empty migration.
    for line in text.lines().filter(|l| l.contains("\"type\":\"turn\"")) {
        serde_json::from_str::<TurnLine>(line).expect("fixture turn lines must parse");
    }
    write_file(&s.log_path(id), text.as_bytes());
    text
}

#[test]
fn lazy_migration_moves_legacy_jsonl_to_sqlite_and_renames() {
    let dir = tempfile::TempDir::new().unwrap();
    let s = ThreadStore::new(dir.path());
    s.create(&sample_meta("legacy")).unwrap();
    let original = write_legacy_log(&s, "legacy");
    assert!(s.log_path("legacy").exists());

    // 第一次读取触发迁移。
    let page = s
        .read_items_page(
            "legacy",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(2),
            },
        )
        .unwrap()
        .expect("legacy thread must be found (migration is not a delete)");

    let ids: Vec<&str> = page
        .items
        .iter()
        .map(|it| crate::protocol::item_id(it).unwrap())
        .collect();
    assert_eq!(ids, vec!["legacy-2", "legacy-3"], "latest 2 items");
    assert!(page.has_older, "one item is older than the window");
    assert_eq!(page.oldest_item_id.as_deref(), Some("legacy-2"));
    assert_eq!(page.total_count, 3, "the corrupt line contributes nothing");

    // 旧日志已改名成 `.migrated`，且内容逐字节不变（可事后排查）。
    assert!(!s.log_path("legacy").exists(), "legacy log must be renamed");
    let migrated = s.migrated_log_path("legacy");
    assert!(migrated.exists());
    assert_eq!(
        std::fs::read_to_string(&migrated).unwrap(),
        original,
        "the migrated file must be byte-identical to the original"
    );

    // `load` 看到全部 items，但上下文只留最新一份 turn 的 messages。
    let loaded = s.load("legacy").unwrap().unwrap();
    assert_eq!(loaded.items.len(), 3);
    assert_eq!(
        crate::protocol::item_id(&loaded.items[0]),
        Some("legacy-1"),
        "load returns full history in display order"
    );
    assert_eq!(loaded.messages, vec![Message::user("ctx-two")]);

    assert!(s.contains_item_id("legacy", "legacy-1").unwrap());
    assert!(!s.contains_item_id("legacy", "not-a-real-item").unwrap());
}

#[test]
fn read_items_page_merges_uncommitted_partial_and_respects_limit() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    for i in 0..5 {
        s.append_turn(
            "thread-a",
            &turn(vec![user_item(&format!("item-{i}"), "x")], vec![]),
        )
        .unwrap();
    }
    s.write_partial(
        "thread-a",
        &PartialTurn {
            turn_id: "turn-p".into(),
            items: vec![user_item("partial-0", "p0"), user_item("partial-1", "p1")],
            ..Default::default()
        },
    )
    .unwrap();

    let page = s
        .read_items_page(
            "thread-a",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(3),
            },
        )
        .unwrap()
        .unwrap();
    let ids: Vec<&str> = page
        .items
        .iter()
        .map(|it| crate::protocol::item_id(it).unwrap())
        .collect();
    assert_eq!(ids, vec!["item-4", "partial-0", "partial-1"]);
    assert!(page.has_older);
    assert_eq!(page.total_count, 7, "5 committed + 2 uncommitted");
    assert_eq!(page.oldest_item_id.as_deref(), Some("item-4"));
}

#[test]
fn read_items_page_before_partial_anchor_bridges_into_sqlite() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    for i in 0..5 {
        s.append_turn(
            "thread-a",
            &turn(vec![user_item(&format!("item-{i}"), "x")], vec![]),
        )
        .unwrap();
    }
    s.write_partial(
        "thread-a",
        &PartialTurn {
            turn_id: "turn-p".into(),
            items: vec![user_item("partial-0", "p0"), user_item("partial-1", "p1")],
            ..Default::default()
        },
    )
    .unwrap();

    // 锚点在 partial 里：`partial[..1]` 只有 1 条，不足 3 条，向库里补 2 条更旧的。
    let page = s
        .read_items_page(
            "thread-a",
            &ReadItemsQuery {
                after: None,
                before: Some("partial-1".into()),
                limit: Some(3),
            },
        )
        .unwrap()
        .unwrap();
    let ids: Vec<&str> = page
        .items
        .iter()
        .map(|it| crate::protocol::item_id(it).unwrap())
        .collect();
    assert_eq!(ids, vec!["item-3", "item-4", "partial-0"]);
    assert!(page.has_older, "item-0..2 are still older than this page");

    // 边界 1：把库里全部 5 条与 partial-0 一次性取完（limit = 6）时，
    // 不能再报 has_older = true（旧实现写成 `prepended > 0 || ...` 会误报）。
    let all_before = s
        .read_items_page(
            "thread-a",
            &ReadItemsQuery {
                after: None,
                before: Some("partial-1".into()),
                limit: Some(6),
            },
        )
        .unwrap()
        .unwrap();
    let all_ids: Vec<&str> = all_before
        .items
        .iter()
        .map(|it| crate::protocol::item_id(it).unwrap())
        .collect();
    assert_eq!(
        all_ids,
        vec![
            "item-0",
            "item-1",
            "item-2",
            "item-3",
            "item-4",
            "partial-0"
        ]
    );
    assert!(
        !all_before.has_older,
        "every older item was returned; has_older must be false"
    );
}

#[test]
fn read_items_page_before_partial_anchor_truncates_when_partial_prefix_exceeds_limit() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.write_partial(
        "thread-a",
        &PartialTurn {
            turn_id: "turn-p".into(),
            items: vec![
                user_item("p0", "0"),
                user_item("p1", "1"),
                user_item("p2", "2"),
                user_item("p3", "3"),
            ],
            ..Default::default()
        },
    )
    .unwrap();

    // partial[..3] 有 3 条，limit = 2：只返回最接近锚点的 2 条，并如实报告 has_older = true。
    let page = s
        .read_items_page(
            "thread-a",
            &ReadItemsQuery {
                after: None,
                before: Some("p3".into()),
                limit: Some(2),
            },
        )
        .unwrap()
        .unwrap();
    let ids: Vec<&str> = page
        .items
        .iter()
        .map(|it| crate::protocol::item_id(it).unwrap())
        .collect();
    assert_eq!(ids, vec!["p1", "p2"]);
    assert!(page.has_older, "p0 is older than this page");

    // limit = 3 且 DB 为空：刚好取完 partial[..3]，has_older 必须为 false。
    let exact = s
        .read_items_page(
            "thread-a",
            &ReadItemsQuery {
                after: None,
                before: Some("p3".into()),
                limit: Some(3),
            },
        )
        .unwrap()
        .unwrap();
    let exact_ids: Vec<&str> = exact
        .items
        .iter()
        .map(|it| crate::protocol::item_id(it).unwrap())
        .collect();
    assert_eq!(exact_ids, vec!["p0", "p1", "p2"]);
    assert!(!exact.has_older);
}

#[test]
fn read_items_page_missing_after_anchor_with_limit_matches_tail_semantics() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn("thread-a", &turn(vec![user_item("db-0", "0")], vec![]))
        .unwrap();
    s.write_partial(
        "thread-a",
        &PartialTurn {
            turn_id: "turn-p".into(),
            items: vec![user_item("p0", "0"), user_item("p1", "1")],
            ..Default::default()
        },
    )
    .unwrap();

    // after 锚点缺失，且 limit <= partial.len()：窗口全落在 partial 里，db-0 使 has_older = true。
    let page = s
        .read_items_page(
            "thread-a",
            &ReadItemsQuery {
                after: Some("missing".into()),
                before: None,
                limit: Some(2),
            },
        )
        .unwrap()
        .unwrap();
    let ids: Vec<&str> = page
        .items
        .iter()
        .map(|it| crate::protocol::item_id(it).unwrap())
        .collect();
    assert_eq!(ids, vec!["p0", "p1"]);
    assert!(page.has_older, "db-0 is older than the 2-item tail");
    assert_eq!(page.total_count, 3);
}

#[test]
fn restore_for_driver_works_after_sqlite_migration() {
    let dir = tempfile::TempDir::new().unwrap();
    let s = ThreadStore::new(dir.path());
    s.create(&dir_meta("thread-a", dir.path())).unwrap();
    s.append_turn(
        "thread-a",
        &turn(
            vec![restore_user_item("u1", "hi")],
            vec![Message::user("hi")],
        ),
    )
    .unwrap();

    let loaded = s
        .restore_for_driver("thread-a", dir.path())
        .unwrap()
        .expect("a migrated thread must still be restorable");
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.messages, vec![Message::user("hi")]);
    assert!(!loaded.pending_turn);

    // `/clear` 之后只剩 meta：严格恢复必须拒绝（失忆续跑更危险）。
    assert!(s.truncate("thread-a").unwrap());
    let error = s.restore_for_driver("thread-a", dir.path()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

/// `read_items_page` 的整条路径**绝不**触碰 `messages_json`。
///
/// 直接写一行非法的 `messages_json`（不是合法的 `Vec<Message>`）：若读取
/// 路径反序列化了它，就会报错或返回空；能正常返回 items 就证明没读。
#[test]
fn read_items_page_never_deserializes_messages_json() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();
    s.append_turn(
        "thread-a",
        &turn(vec![user_item("item-0", "hi")], vec![Message::user("hi")]),
    )
    .unwrap();
    // 破坏上下文列，但保留 items。
    {
        let conn = rusqlite::Connection::open(s.root.join("threads.db")).unwrap();
        conn.execute(
            "UPDATE thread_context SET messages_json = 'this is not json' WHERE thread_id = ?1",
            rusqlite::params!["thread-a"],
        )
        .unwrap();
    }

    let page = s
        .read_items_page("thread-a", &ReadItemsQuery::default())
        .unwrap()
        .unwrap();
    assert_eq!(
        page.items.len(),
        1,
        "items must be served without parsing messages_json"
    );
}

#[test]
fn truncate_on_a_migrated_thread_leaves_an_empty_page() {
    let dir = tempfile::TempDir::new().unwrap();
    let s = ThreadStore::new(dir.path());
    s.create(&dir_meta("thread-a", dir.path())).unwrap();
    s.append_turn(
        "thread-a",
        &turn(vec![user_item("item-0", "hi")], vec![Message::user("hi")]),
    )
    .unwrap();
    // 先读一次，确保已迁移进 SQLite。
    assert_eq!(
        s.read_items_page("thread-a", &ReadItemsQuery::default())
            .unwrap()
            .unwrap()
            .items
            .len(),
        1
    );

    assert!(s.truncate("thread-a").unwrap());
    let page = s
        .read_items_page("thread-a", &ReadItemsQuery::default())
        .unwrap()
        .expect("the thread identity (meta) survives truncate");
    assert!(page.items.is_empty(), "a cleared thread has no items");
    assert_eq!(page.total_count, 0);
    assert!(!page.has_older);
    // 严格恢复同样拒绝这份 meta-only 残留。
    assert!(s.restore_for_driver("thread-a", dir.path()).is_err());
}

#[test]
fn delete_then_recreate_migrates_again() {
    let dir = tempfile::TempDir::new().unwrap();
    let s = ThreadStore::new(dir.path());
    s.create(&dir_meta("thread-a", dir.path())).unwrap();
    s.append_turn(
        "thread-a",
        &turn(vec![user_item("old-1", "hi")], vec![Message::user("hi")]),
    )
    .unwrap();
    // 触发迁移并记入 `migrated_checked`。
    assert!(s.contains_item_id("thread-a", "old-1").unwrap());
    assert!(s.delete("thread-a").unwrap());

    // 同 id 重建：必须重新迁移新的 `.jsonl`（`migrated_checked` 已驱逐）。
    s.create(&dir_meta("thread-a", dir.path())).unwrap();
    write_file(
            &s.log_path("thread-a"),
            b"{\"type\":\"turn\",\"items\":[{\"type\":\"agentMessage\",\"id\":\"fresh-1\",\"text\":\"new\"}],\"messages\":[{\"role\":\"User\",\"content\":[{\"Text\":\"ctx\"}]}]}\n",
        );
    assert!(
        s.contains_item_id("thread-a", "fresh-1").unwrap(),
        "a re-created thread must be migrated again, not skipped forever"
    );
    assert!(!s.log_path("thread-a").exists(), "the new log was migrated");
    assert!(s.migrated_log_path("thread-a").exists());
}

/// 由 `thread_lock_rejects_a_second_process` 以子进程方式调用。
#[test]
#[ignore]
fn child_tries_thread_lock() {
    let root = std::path::PathBuf::from(std::env::var("YI_LOCK_ROOT").unwrap());
    let id = std::env::var("YI_LOCK_THREAD").unwrap();
    match acquire_thread_lock(&root, &id) {
        Ok(_) => eprintln!("LOCK_ACQUIRED_UNEXPECTEDLY"),
        Err(e) => eprintln!("LOCK_BUSY {e}"),
    }
}

/// 删除会话时快照必须一起消失（spec §3.10）。
///
/// 只删会话文件而把 `<storage_root>/preview-snapshots/<id>` 留在磁盘上，会让
/// 同 id 新建的会话带着上一份 manifest 开局（旧基线与旧步号），而内存缓存里的
/// 旧 `Arc` 还会继续被 RPC 与 driver 复用。
#[test]
fn purge_preview_store_removes_cache_and_snapshot_dir() {
    let workdir = tempfile::TempDir::new().unwrap();
    let storage = tempfile::TempDir::new().unwrap();
    let s =
        ThreadStore::new(workdir.path()).with_preview_gate(crate::feature_gates::constant(true));

    // 先记一步，让 `<storage>/preview-snapshots/<id>` 真正落盘。
    std::fs::write(workdir.path().join("a.txt"), "v0").unwrap();
    let snapshot = s.preview_store("thread-purge", storage.path());
    snapshot
        .capture_baseline_if_needed(Path::new("a.txt"))
        .unwrap();
    std::fs::write(workdir.path().join("a.txt"), "v1").unwrap();
    snapshot
        .record_step(
            Some("turn-1".into()),
            &[std::path::PathBuf::from("a.txt")],
            "更新 a.txt".into(),
        )
        .unwrap();

    let snapshot_dir = storage
        .path()
        .join("preview-snapshots")
        .join("thread-purge");
    assert!(
        snapshot_dir.is_dir(),
        "recording a step must create the snapshot directory: {}",
        snapshot_dir.display()
    );

    s.purge_preview_store("thread-purge", storage.path());

    assert!(
        !snapshot_dir.exists(),
        "purge must remove the on-disk snapshot directory: {}",
        snapshot_dir.display()
    );
    let fresh = s.preview_store("thread-purge", storage.path());
    assert!(
        !Arc::ptr_eq(&snapshot, &fresh),
        "purge must drop the cached store so a re-created thread starts clean"
    );
}

// -----------------------------------------------------------------
// 每回合耗时（`thread_turn_timings` 表 + `TurnLine` / `PartialTurn` 扩展）
// -----------------------------------------------------------------

/// 带完整 timing 的 `TurnLine::Turn`。
fn timed_turn(
    items: Vec<Item>,
    turn_id: &str,
    started_at: i64,
    completed_at: i64,
    duration_ms: u64,
) -> TurnLine {
    TurnLine::Turn {
        items,
        usage: None,
        usage_total: None,
        messages: Vec::new(),
        turn_id: Some(turn_id.into()),
        started_at: Some(started_at),
        completed_at: Some(completed_at),
        duration_ms: Some(duration_ms),
    }
}

fn timing(
    turn_id: &str,
    started_at: i64,
    completed_at: Option<i64>,
    duration_ms: Option<u64>,
) -> TurnTimingRecord {
    TurnTimingRecord {
        turn_id: turn_id.into(),
        started_at,
        completed_at,
        duration_ms,
    }
}

#[test]
fn append_turn_persists_and_reads_turn_timings() {
    let (_d, s) = store();
    s.create(&meta("thread-timing")).unwrap();
    s.append_turn(
        "thread-timing",
        &timed_turn(vec![user_item("item-0", "q0")], "turn-0", 1_000, 1_250, 250),
    )
    .unwrap();
    s.append_turn(
        "thread-timing",
        &timed_turn(vec![user_item("item-1", "q1")], "turn-1", 2_000, 2_400, 400),
    )
    .unwrap();

    let expected = vec![
        timing("turn-0", 1_000, Some(1_250), Some(250)),
        timing("turn-1", 2_000, Some(2_400), Some(400)),
    ];

    let page = s
        .read_items_page(
            "thread-timing",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(10),
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(page.turn_timings, expected);

    let loaded = s.load("thread-timing").unwrap().unwrap();
    assert_eq!(loaded.turn_timings, expected);

    // 直接读库：按 `started_at ASC` 返回。
    assert_eq!(s.turn_timings_for_test("thread-timing").unwrap(), expected);
}

#[test]
fn partial_turn_started_at_is_exposed_in_read_items_page() {
    let (_d, s) = store();
    s.create(&meta("thread-partial")).unwrap();
    s.append_turn(
        "thread-partial",
        &timed_turn(vec![user_item("item-0", "q0")], "turn-0", 1_000, 1_250, 250),
    )
    .unwrap();
    let mut partial = PartialTurn {
        turn_id: "turn-live".into(),
        items: vec![user_item("partial-0", "live")],
        started_at: Some(9_000),
        ..Default::default()
    };
    partial.messages = Vec::new();
    s.write_partial("thread-partial", &partial).unwrap();

    let page = s
        .read_items_page(
            "thread-partial",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(10),
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        page.turn_timings,
        vec![
            timing("turn-0", 1_000, Some(1_250), Some(250)),
            // 未落库的进行中轮次：只暴露 turn_id + started_at。
            timing("turn-live", 9_000, None, None),
        ]
    );
}

#[test]
fn legacy_turn_line_and_partial_without_timing_fields_deserialize() {
    // 旧版 JSON：完全不含 turn_id / started_at / completed_at / duration_ms。
    let legacy_line = r#"{"type":"turn","items":[{"type":"agentMessage","id":"old-1","text":"hi"}],"messages":[]}"#;
    let TurnLine::Turn {
        turn_id,
        started_at,
        completed_at,
        duration_ms,
        ..
    } = serde_json::from_str::<TurnLine>(legacy_line).unwrap();
    assert_eq!(turn_id, None);
    assert_eq!(started_at, None);
    assert_eq!(completed_at, None);
    assert_eq!(duration_ms, None);

    let legacy_partial = r#"{"turn_id":"turn-old","items":[]}"#;
    let partial: PartialTurn = serde_json::from_str(legacy_partial).unwrap();
    assert_eq!(partial.started_at, None);

    // 同理：`read_items_page` 对旧数据的会话返回空 `turn_timings`。
    let (_d, s) = store();
    s.create(&meta("thread-legacy")).unwrap();
    s.append_turn(
        "thread-legacy",
        &turn(vec![user_item("item-0", "q")], Vec::new()),
    )
    .unwrap();
    let page = s
        .read_items_page(
            "thread-legacy",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(10),
            },
        )
        .unwrap()
        .unwrap();
    assert!(page.turn_timings.is_empty());
}

#[test]
fn delete_and_fork_thread_maintain_turn_timings() {
    let (_d, s) = store();
    s.create(&meta("thread-src")).unwrap();
    s.append_turn(
        "thread-src",
        &timed_turn(vec![user_item("item-0", "q0")], "turn-0", 1_000, 1_250, 250),
    )
    .unwrap();
    s.append_turn(
        "thread-src",
        &timed_turn(vec![user_item("item-1", "q1")], "turn-1", 2_000, 2_400, 400),
    )
    .unwrap();

    // fork：新 id 下保留同样的历史 turn_timings，源 session 不受影响。
    s.fork_thread("thread-src", "thread-forked").unwrap();
    let copied = s
        .read_items_page(
            "thread-forked",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(10),
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        copied.turn_timings,
        vec![
            timing("turn-0", 1_000, Some(1_250), Some(250)),
            timing("turn-1", 2_000, Some(2_400), Some(400)),
        ]
    );
    assert_eq!(
        s.turn_timings_for_test("thread-src").unwrap().len(),
        2,
        "fork must not disturb the source session's timings"
    );

    // delete：清理该会话的 timing 行。
    assert!(s.delete("thread-src").unwrap());
    assert!(s.turn_timings_for_test("thread-src").unwrap().is_empty());
    // 另一会话的 timing 不受影响。
    assert_eq!(s.turn_timings_for_test("thread-forked").unwrap().len(), 2);
}

/// 老库（本特性之前创建、没有 `thread_turn_timings` 表）读到空 timing，不报错。
#[test]
fn legacy_db_without_turn_timings_table_reads_empty_timings() {
    let (_d, s) = store();
    s.create(&meta("thread-old-db")).unwrap();
    // 直接用旧 schema 建库并写入一条 item，模拟升级前已有的 `threads.db`。
    std::fs::create_dir_all(s.root()).unwrap();
    let conn = rusqlite::Connection::open(s.root().join("threads.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE thread_items (
             thread_id TEXT NOT NULL,
             seq INTEGER NOT NULL,
             item_id TEXT,
             item_json TEXT NOT NULL,
             PRIMARY KEY (thread_id, seq)
         );
         CREATE TABLE thread_context (
             thread_id TEXT PRIMARY KEY,
             messages_json TEXT NOT NULL,
             usage_json TEXT,
             totals_json TEXT NOT NULL
         );",
    )
    .unwrap();
    let item = serde_json::to_string(&user_item("item-0", "old")).unwrap();
    conn.execute(
        "INSERT INTO thread_items (thread_id, seq, item_id, item_json) VALUES (?1, 1, ?2, ?3)",
        rusqlite::params!["thread-old-db", "item-0", item],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO thread_context (thread_id, messages_json, usage_json, totals_json)
         VALUES (?1, '[]', NULL, '{}')",
        rusqlite::params!["thread-old-db"],
    )
    .unwrap();
    drop(conn);

    let page = s
        .read_items_page(
            "thread-old-db",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(10),
            },
        )
        .unwrap()
        .unwrap();
    assert!(page.turn_timings.is_empty());
    let loaded = s.load("thread-old-db").unwrap().unwrap();
    assert!(loaded.turn_timings.is_empty());
}

/// 不全的计时（缺 `completed_at` 或 `duration_ms`）不落 `thread_turn_timings`
/// 行：该表三列 `NOT NULL`，半份计时只留在 `TurnLine` 里。
#[test]
fn partial_timing_fields_do_not_insert_a_timings_row() {
    let (_d, s) = store();
    s.create(&meta("thread-half")).unwrap();
    s.append_turn(
        "thread-half",
        &TurnLine::Turn {
            items: vec![user_item("item-0", "q")],
            usage: None,
            usage_total: None,
            messages: Vec::new(),
            turn_id: Some("turn-half".into()),
            started_at: Some(1_000),
            completed_at: None,
            duration_ms: None,
        },
    )
    .unwrap();
    assert!(s.turn_timings_for_test("thread-half").unwrap().is_empty());

    // 无 turn_id 也不落库。
    s.append_turn(
        "thread-half",
        &TurnLine::Turn {
            items: vec![user_item("item-1", "q")],
            usage: None,
            usage_total: None,
            messages: Vec::new(),
            turn_id: None,
            started_at: Some(1_000),
            completed_at: Some(1_100),
            duration_ms: Some(100),
        },
    )
    .unwrap();
    assert!(s.turn_timings_for_test("thread-half").unwrap().is_empty());

    let page = s
        .read_items_page(
            "thread-half",
            &ReadItemsQuery {
                after: None,
                before: None,
                limit: Some(10),
            },
        )
        .unwrap()
        .unwrap();
    assert!(page.turn_timings.is_empty());
}

// -----------------------------------------------------------------
// Task 4: `meta_exists`（纯 stat）与 `record_turn_finished`（合并回合收尾写入）
// -----------------------------------------------------------------

/// `meta_exists` 只做一次 stat：对新 id 返回 false，且绝不创建空的 `threads.db`。
#[test]
fn meta_exists_does_not_open_or_create_sqlite() {
    let (_d, s) = store();
    assert!(!s.meta_exists("new-id"), "a brand-new id has no meta");
    assert!(
        !s.root().join("threads.db").exists(),
        "meta_exists must never create an empty threads.db"
    );

    // 有 meta 时返回 true，仍然不碰 SQLite。
    s.create(&meta("thread-a")).unwrap();
    assert!(s.meta_exists("thread-a"));
    assert!(
        !s.root().join("threads.db").exists(),
        "meta_exists on an existing meta must not touch SQLite either"
    );

    // 非法 id 永远不命中（不越界去 stat 别的文件）。
    assert!(!s.meta_exists("../evil"));
}

/// 回合收尾的三段 meta 变更（`last_item_id`、`title` + `updated_at`、`last_completed_at`）
/// 一次全部落盘；再次调用遵守既有不变量（标题不覆盖、完成时间单调、已删会话不复活）。
#[test]
fn record_turn_finished_merges_last_item_touch_and_completion_in_one_write() {
    let (_d, s) = store();
    let mut m = meta("thread-a");
    m.updated_at = 1;
    s.create(&m).unwrap();

    let completed = now_millis().max(10);
    let res = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                last_item_id: Some("i-1"),
                title_hint: Some("  first   prompt  "),
                completed_at: Some(completed),
            },
        )
        .unwrap();
    assert!(res.title_written, "first finish must fill the absent title");
    assert_eq!(res.completed_at_advanced, Some(completed));

    let after = s.read_meta("thread-a").unwrap().unwrap();
    assert_eq!(
        after.last_item_id.as_deref(),
        Some("i-1"),
        "last_item_id must land in the same write"
    );
    assert_eq!(after.title.as_deref(), Some("first prompt"));
    assert!(after.updated_at > 1, "updated_at must be bumped");
    assert_eq!(after.last_completed_at, completed);

    // 二次调用：已有标题不被覆盖、较小 completed_at 不回退，但 last_item_id 仍前进。
    let res2 = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                last_item_id: Some("i-2"),
                title_hint: Some("ignored title"),
                completed_at: Some(completed - 1),
            },
        )
        .unwrap();
    assert!(
        !res2.title_written,
        "an existing title must not be overwritten"
    );
    assert_eq!(
        res2.completed_at_advanced, None,
        "a smaller completion time must not move last_completed_at backwards"
    );
    let after2 = s.read_meta("thread-a").unwrap().unwrap();
    assert_eq!(after2.title.as_deref(), Some("first prompt"));
    assert_eq!(after2.last_completed_at, completed);
    assert_eq!(after2.last_item_id.as_deref(), Some("i-2"));

    // 已删除会话：静默 no-op，绝不复活 `.meta.json`。
    assert!(s.delete("thread-a").unwrap());
    assert!(!s.meta_path("thread-a").exists());
    let res3 = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                last_item_id: Some("ghost"),
                title_hint: Some("ghost"),
                completed_at: Some(completed + 1000),
            },
        )
        .unwrap();
    assert_eq!(res3, TurnFinishMetaResult::default());
    assert!(
        !s.meta_path("thread-a").exists(),
        "record_turn_finished must not resurrect a deleted thread"
    );
}

/// 组长 meta 的标题永远不由 prompt 兜底填充；`updated_at` 与完成时间仍照常维护。
#[test]
fn record_turn_finished_never_writes_title_for_lead_meta() {
    let (dir, s) = store();
    let mut lead = meta("thread-lead");
    lead.cwd = dir.path().display().to_string();
    lead.role = Some(LEAD_ROLE.to_string());
    s.create(&lead).unwrap();

    let res = s
        .record_turn_finished(
            "thread-lead",
            TurnFinishMeta {
                last_item_id: Some("i-1"),
                title_hint: Some("prompt"),
                completed_at: Some(42),
            },
        )
        .unwrap();
    assert!(!res.title_written);
    let after = s.read_meta("thread-lead").unwrap().unwrap();
    assert_eq!(
        after.title, None,
        "a lead meta must stay without a prompt title"
    );
    assert!(after.updated_at > 1, "updated_at is still refreshed");
    assert_eq!(after.last_completed_at, 42);
}

/// 空/纯空白 `title_hint` 不写标题，但仍算一次会话活跃（刷新 `updated_at`）。
#[test]
fn record_turn_finished_ignores_blank_title_hint_but_still_touches() {
    let (_d, s) = store();
    let mut m = meta("thread-a");
    m.updated_at = 1;
    s.create(&m).unwrap();

    let res = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                last_item_id: None,
                title_hint: Some("   \n\t "),
                completed_at: None,
            },
        )
        .unwrap();
    assert!(!res.title_written);
    let after = s.read_meta("thread-a").unwrap().unwrap();
    assert_eq!(after.title, None, "a blank prompt must not create a title");
    assert!(
        after.updated_at > 1,
        "a blank prompt still counts as activity"
    );
}

/// 三个字段分别传 `None` 时各自不触碰既有值；全 `None` 是一次纯 no-op。
#[test]
fn record_turn_finished_none_fields_leave_existing_values_untouched() {
    let (_d, s) = store();
    let mut m = meta("thread-a");
    m.last_item_id = Some("i-1".into());
    m.last_completed_at = 500;
    m.title = Some("kept".into());
    m.updated_at = 7;
    s.create(&m).unwrap();

    let res = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                last_item_id: None,
                title_hint: None,
                completed_at: None,
            },
        )
        .unwrap();
    assert_eq!(res, TurnFinishMetaResult::default());
    let after = s.read_meta("thread-a").unwrap().unwrap();
    assert_eq!(after.last_item_id.as_deref(), Some("i-1"));
    assert_eq!(after.last_completed_at, 500);
    assert_eq!(after.title.as_deref(), Some("kept"));
    assert_eq!(after.updated_at, 7, "a no-op must not touch updated_at");
}

/// 无事可做（`dirty == false`）时**不写盘**：不得白改 meta 的 mtime。
#[test]
fn record_turn_finished_with_nothing_dirty_does_not_rewrite_meta() {
    let (d, s) = store();
    let mut m = meta("thread-a");
    m.last_item_id = Some("i-1".into());
    m.last_completed_at = 500;
    s.create(&m).unwrap();
    let path = d.path().join(".yi-agent/threads/thread-a.meta.json");
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();

    let res = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                // 与既有值相同
                last_item_id: Some("i-1"),
                title_hint: None,
                // 与既有值相等：不推进
                completed_at: Some(500),
            },
        )
        .unwrap();
    assert_eq!(res, TurnFinishMetaResult::default());
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        stamp,
        "a no-op turn finish must not rewrite the meta file"
    );
}

/// 未知 id 静默返回 default，且不得创建 `.meta.json`。
#[test]
fn record_turn_finished_unknown_id_is_silent_noop() {
    let (_d, s) = store();
    let res = s
        .record_turn_finished(
            "nope",
            TurnFinishMeta {
                last_item_id: Some("i-1"),
                title_hint: Some("x"),
                completed_at: Some(1),
            },
        )
        .unwrap();
    assert_eq!(res, TurnFinishMetaResult::default());
    assert!(!s.meta_path("nope").exists());
}

/// 合并写入的直接判据：三段都有变更时只发生**一次**原子写；无事可做时零次。
#[test]
fn record_turn_finished_performs_exactly_one_atomic_write() {
    let (_d, s) = store();
    s.create(&meta("thread-a")).unwrap();

    let before = super::meta::meta_writes_for_test();
    let res = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                last_item_id: Some("i-1"),
                title_hint: Some("hello world"),
                completed_at: Some(1234),
            },
        )
        .unwrap();
    let after = super::meta::meta_writes_for_test();
    assert!(res.title_written);
    assert_eq!(
        after - before,
        1,
        "the three merged meta changes must land in exactly one write"
    );

    // 完全相同的参数再调一次：三个字段都已是最新值 ⇒ 零写。
    let res2 = s
        .record_turn_finished(
            "thread-a",
            TurnFinishMeta {
                last_item_id: Some("i-1"),
                title_hint: None,
                completed_at: Some(1234),
            },
        )
        .unwrap();
    assert_eq!(res2, TurnFinishMetaResult::default());
    assert_eq!(
        super::meta::meta_writes_for_test() - after,
        0,
        "a no-op turn finish must perform zero writes"
    );
}

// -----------------------------------------------------------------
// `scan_transcript_readonly`：组长只读视野的唯一入口（零磁盘副作用）。
// 三条分支：空目录/仅 meta（无 DB）、未迁移 legacy `.jsonl`、已迁移 SQLite。
// -----------------------------------------------------------------

/// 断言 `threads.db` 及其 WAL/SHM 伴随文件都不存在。
fn assert_no_db_files(root: &Path, context: &str) {
    for name in ["threads.db", "threads.db-wal", "threads.db-shm"] {
        let path = root.join(name);
        assert!(
            !path.exists(),
            "{context}: read-only scan must not create {}",
            path.display()
        );
    }
}

fn log_line(items: Vec<Item>) -> String {
    serde_json::to_string(&turn(items, vec![])).unwrap()
}

fn agent_item(id: &str, text: &str) -> Item {
    Item::AgentMessage {
        id: id.into(),
        text: text.into(),
    }
}

#[test]
fn scan_transcript_readonly_on_an_empty_dir_creates_no_database_files() {
    let dir = tempfile::tempdir().unwrap();
    let s = ThreadStore::new(dir.path());

    // 空目录（连 root 都还没有）：不存在的 thread 不应被凭空「发现」。
    assert!(s.scan_transcript_readonly("thread-1", 5).unwrap().is_none());
    assert_no_db_files(s.root(), "empty dir, missing thread");

    // 建好 root 再扫一次：依然什么都不建。
    std::fs::create_dir_all(s.root()).unwrap();
    assert!(s.scan_transcript_readonly("thread-1", 5).unwrap().is_none());
    assert_no_db_files(s.root(), "empty dir, existing root");

    // 只有 `.meta.json`（无 `.jsonl`、无 DB）的极老空会话：`exists` 命中 meta，
    // 返回空扫描而不是 `None`，但仍然不创建 DB。
    write_meta(&s, &meta("thread-1"));
    let scan = s
        .scan_transcript_readonly("thread-1", 5)
        .unwrap()
        .expect("meta-only thread must be known");
    assert_eq!(scan.total_items, 0);
    assert!(scan.last_agent_text.is_none());
    assert!(scan.tail_items.is_empty());
    assert_no_db_files(s.root(), "meta-only thread");
}

#[test]
fn scan_transcript_readonly_streams_a_legacy_log_without_migrating_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = ThreadStore::new(dir.path());
    std::fs::create_dir_all(s.root()).unwrap();

    let lines = [
        log_line(vec![
            restore_user_item("u-1", "question"),
            agent_item("a-1", "answer one"),
        ]),
        log_line(vec![
            restore_user_item("u-2", "follow up"),
            agent_item("a-2", "   "),
            agent_item("a-3", "answer three"),
        ]),
    ];
    let log_bytes = format!("{}\n", lines.join("\n"));
    write_file(&s.log_path("thread-1"), log_bytes.as_bytes());

    let scan = s
        .scan_transcript_readonly("thread-1", 2)
        .unwrap()
        .expect("legacy thread must be known");
    assert_eq!(scan.total_items, 5);
    assert_eq!(scan.last_agent_text.as_deref(), Some("answer three"));
    let tail_ids: Vec<Option<&str>> = scan
        .tail_items
        .iter()
        .map(crate::protocol::item_id)
        .collect();
    assert_eq!(tail_ids, vec![Some("a-2"), Some("a-3")]);

    // 绝不做 `.jsonl -> SQLite` 懒迁移：源文件原样保留，改名目标与 DB 都不出现。
    assert_eq!(
        std::fs::read(s.log_path("thread-1")).unwrap(),
        log_bytes.as_bytes()
    );
    assert!(
        !s.migrated_log_path("thread-1").exists(),
        "read-only scan must not rename the legacy log"
    );
    assert_no_db_files(s.root(), "legacy log scan");

    // keep_tail = 0 只算计数与最后结论，不留窗口。
    let bare = s.scan_transcript_readonly("thread-1", 0).unwrap().unwrap();
    assert_eq!(bare.total_items, 5);
    assert_eq!(bare.last_agent_text.as_deref(), Some("answer three"));
    assert!(bare.tail_items.is_empty());
    assert_no_db_files(s.root(), "legacy log scan with keep_tail = 0");
}

#[test]
fn scan_transcript_readonly_matches_the_raw_db_scan_on_a_migrated_store() {
    let dir = tempfile::tempdir().unwrap();
    let s = ThreadStore::new(dir.path());
    s.create(&meta("thread-1")).unwrap();
    s.append_turn(
        "thread-1",
        &turn(
            vec![
                restore_user_item("u-1", "hello"),
                agent_item("a-1", "first reply"),
            ],
            vec![],
        ),
    )
    .unwrap();
    s.append_turn(
        "thread-1",
        &turn(
            vec![
                restore_user_item("u-2", "again"),
                agent_item("a-2", "last reply"),
            ],
            vec![],
        ),
    )
    .unwrap();

    let db_path = s.root().join("threads.db");
    assert!(db_path.exists(), "append_turn must have created threads.db");

    // 原路径：`db::open_read_only` + `db::scan`。
    let conn = super::db::open_read_only(&db_path)
        .unwrap()
        .expect("migrated DB must open read-only");
    let raw = super::db::scan(&conn, "thread-1", 3).unwrap();

    let via_store = s
        .scan_transcript_readonly("thread-1", 3)
        .unwrap()
        .expect("migrated thread must be known");

    assert_eq!(via_store.total_items, raw.total_items);
    assert_eq!(via_store.total_items, 4);
    assert_eq!(via_store.last_agent_text, raw.last_agent_text);
    assert_eq!(via_store.last_agent_text.as_deref(), Some("last reply"));
    assert_eq!(via_store.tail_items, raw.tail_items);
    assert_eq!(via_store.tail_items.len(), 3);
}

/// 断言 `threads.db` 已存在但没有任何 WAL/SHM 伴随文件（干净关闭的库）。
fn assert_no_wal_sidecars(root: &Path, context: &str) {
    for name in ["threads.db-wal", "threads.db-shm"] {
        let path = root.join(name);
        assert!(
            !path.exists(),
            "{context}: read-only scan must not create {}",
            path.display()
        );
    }
}

#[test]
fn scan_transcript_readonly_of_an_unknown_thread_on_a_closed_db_creates_no_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let s = ThreadStore::new(dir.path());
    s.create(&meta("thread-1")).unwrap();
    s.append_turn(
        "thread-1",
        &turn(
            vec![
                restore_user_item("u-1", "hello"),
                agent_item("a-1", "first reply"),
            ],
            vec![],
        ),
    )
    .unwrap();

    // `append_turn` 的写连接已关闭：`threads.db` 存在且 WAL 已 checkpoint 掉。
    assert!(s.root().join("threads.db").exists());
    assert_no_wal_sidecars(s.root(), "cleanly closed db before scan");

    // 不存在的 thread id 对着一个真实干净的 `threads.db` 扫描：必须 `Ok(None)`，
    // 且不得以 live 模式打开库而重新造出 `-wal`/`-shm`。
    assert!(
        s.scan_transcript_readonly("no-such-thread", 5)
            .unwrap()
            .is_none()
    );
    assert_no_wal_sidecars(s.root(), "unknown thread id");

    // 已存在的 thread 仍然正常可读（只读路径未被破坏）。
    let scan = s
        .scan_transcript_readonly("thread-1", 2)
        .unwrap()
        .expect("existing thread must be known");
    assert_eq!(scan.total_items, 2);
    assert_eq!(scan.last_agent_text.as_deref(), Some("first reply"));
    assert_no_wal_sidecars(s.root(), "known thread id");
}

#[test]
fn scan_transcript_readonly_finds_a_db_only_thread_without_meta() {
    let dir = tempfile::tempdir().unwrap();
    let s = ThreadStore::new(dir.path());
    s.create(&meta("thread-1")).unwrap();
    s.append_turn(
        "thread-1",
        &turn(
            vec![
                restore_user_item("u-1", "hello"),
                agent_item("a-1", "first reply"),
            ],
            vec![],
        ),
    )
    .unwrap();
    // 极老会话的形态：SQLite 里有行，但 `.meta.json` 已不在。
    std::fs::remove_file(s.meta_path("thread-1")).unwrap();
    assert!(!s.meta_exists("thread-1"));
    assert_no_wal_sidecars(s.root(), "cleanly closed db before scan");

    let scan = s
        .scan_transcript_readonly("thread-1", 2)
        .unwrap()
        .expect("a thread with rows in the db must be known");
    assert_eq!(scan.total_items, 2);
    assert_eq!(scan.last_agent_text.as_deref(), Some("first reply"));
    assert_eq!(scan.tail_items.len(), 2);
    assert_no_wal_sidecars(s.root(), "db-only thread");
}
