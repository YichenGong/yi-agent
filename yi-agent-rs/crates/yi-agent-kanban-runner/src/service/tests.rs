use super::*;
use chrono::TimeZone;
use std::path::PathBuf;

fn at() -> chrono::DateTime<chrono::Local> {
    chrono::Local
        .with_ymd_and_hms(2026, 10, 1, 12, 0, 0)
        .single()
        .unwrap()
}

/// 建一个真实的最小 git 仓库，作为 project_root 与 worktree 的来源。
///
/// 一并提交 `.gitignore`（忽略 `.yi-agent/`、`.worktrees/`），与真实项目一致：
/// 看板的状态目录就落在项目根下的 `.yi-agent/`，若不忽略，主检出会被插件
/// 自己的运行时状态弄「脏」。合并用的 base worktree 就是这棵主检出
/// （`merge::prepare` 在它已被检出时复用，不再新开一棵），故这棵树的干净是
/// 「git 事实可信」的前提——测试 fixture 必须复刻生产项目的这一布置。
///
/// （曾经的合并前置校验 `merge::is_dirty` 已随「合并在会话里执行」退役，
/// 见 `merge.rs` 测试模块里的同名助手。）
fn project_with_worktree(dir: &std::path::Path) -> PathBuf {
    let out = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git init failed");
    std::fs::write(dir.join("README.md"), "seed\n").unwrap();
    std::fs::write(dir.join(".gitignore"), ".yi-agent/\n.worktrees/\n").unwrap();
    for args in [
        vec!["add", "README.md", ".gitignore"],
        vec![
            "-c",
            "user.email=e@e",
            "-c",
            "user.name=E",
            "commit",
            "-q",
            "-m",
            "seed",
        ],
    ] {
        let out = std::process::Command::new("git")
            .args(&args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    }
    dir.to_path_buf()
}

fn service_with_card(dir: &std::path::Path) -> BoardService {
    let state_dir = dir.join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut board = yi_agent_kanban_core::board::Board::new();
    board.enqueue(
        yi_agent_kanban_core::card::CardId::new("card-1"),
        PathBuf::from("a.spec.md"),
        PathBuf::from("a.plan.md"),
        at(),
    );
    persist::save_board(&state_dir.join("board.json"), &board).unwrap();
    // home 指到临时目录，让 lease 落在隔离目录，不污染真实 HOME。实例根也
    // 一起钉住：`new` 会从环境解析它，而测试绝不能读到开发机上的真实实例
    // （那会让"排空中"和"依赖缺失"两条断言随机器状态而变）。
    let service = BoardService::new(state_dir, dir.to_path_buf(), Some(dir.join("home")))
        .with_instance_home(Some(dir.join("home/.yi-agent")));
    // 自动任务闸门会看上游依赖，而这些测试要测的是租约/队列本身。先把声明的
    // 技能装齐，免得每条测试都变成"依赖缺失"的重复验证；专门验证缺依赖的
    // 测试用 `service_with_missing_dependencies`。
    make_ready(&dir.join("home/.yi-agent"));
    // 派发路径会先看开关。看板已转正，两层偏好都没写时默认开启，所以夹具
    // 不再需要写任何开关文件；要关掉派发的用例自己往全局层或项目层写
    // `{"superpowers_kanban":false}`。
    service
}

/// 与 [`service_with_card`] 相同，但实例根里一个上游技能都没有。
fn service_with_missing_dependencies(dir: &std::path::Path) -> BoardService {
    let state_dir = dir.join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut board = yi_agent_kanban_core::board::Board::new();
    board.enqueue(
        yi_agent_kanban_core::card::CardId::new("card-1"),
        PathBuf::from("a.spec.md"),
        PathBuf::from("a.plan.md"),
        at(),
    );
    persist::save_board(&state_dir.join("board.json"), &board).unwrap();
    BoardService::new(state_dir, dir.to_path_buf(), Some(dir.join("home")))
        .with_instance_home(Some(dir.join("home/.yi-agent")))
}

/// 再加一张排队卡（走内存 board + 落盘，与 `service_with_card` 同一份）。
fn facts(thread_id: &str, idle: bool, alive: bool) -> crate::service::ThreadFacts {
    crate::service::ThreadFacts {
        thread_id: thread_id.to_string(),
        idle,
        alive,
    }
}

/// 宿主一个动作都不会（旧宿主、或契约里没声明能力）。
fn no_caps() -> DriverCapabilities {
    DriverCapabilities::default()
}

/// 宿主声明支持这些动作。
fn caps(actions: &[&str]) -> DriverCapabilities {
    DriverCapabilities {
        actions: actions.iter().map(|action| action.to_string()).collect(),
    }
}

/// 一拍「宿主给了完整热表快照」的输入，其中列出的会话都已**空闲**：
/// 还在宿主热表里，但没有活跃回合——它们不占全局槽位。
fn loaded_input(ids: &[&str]) -> crate::driver_observation::ObservationInput {
    loaded_snapshot(ids, true)
}

/// 同 [`loaded_input`]，但列出的会话都**正在跑回合**（`idle: false`）：
/// 它们必须继续占着全局槽位，直到回合停下。
fn loaded_busy_input(ids: &[&str]) -> crate::driver_observation::ObservationInput {
    loaded_snapshot(ids, false)
}

fn loaded_snapshot(ids: &[&str], idle: bool) -> crate::driver_observation::ObservationInput {
    crate::driver_observation::ObservationInput {
        legacy: Vec::new(),
        reported_alive: Default::default(),
        loaded: Some(
            ids.iter()
                .map(|id| crate::driver_observation::LoadedThreadFacts {
                    thread_id: (*id).to_string(),
                    idle,
                })
                .collect(),
        ),
    }
}

/// 宿主说这些会话都还忙着。
fn busy(ids: &[&str]) -> Vec<crate::service::ThreadFacts> {
    ids.iter().map(|id| facts(id, false, true)).collect()
}

/// 一拍 `driver_step`，断言它交出了一个 launch 并把它交出来。
fn launched(service: &BoardService) -> DriverAction {
    service
        .driver_step(&[], &[], None, &no_caps())
        .unwrap()
        .expect("a launch action")
}

/// 把并发配额钉成 1（写进项目日历），用来验「名额限制」。
/// 有界轮询直到 `condition` 成立。
///
/// 测试并行跑在**同一进程**里，任一处 `Command::new("git")` 都会 fork，
/// 把此刻全进程持有的 `flock` fd 一并复制给子进程；子进程 exec 前的这一
/// 小段窗口里，别的线程释放了锁也仍算被占。这是 flock 的既有性质，不是
/// 被测逻辑的问题，所以断言「名额已释放」时轮询即可（同 `merge_lock`
/// 自己那条 `one_project_admits_a_single_merger`）。
fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    condition()
}

/// 把并发峰值钉成 1，用来验「名额限制」。
///
/// 峰值**只认全局层**，所以写进注入的 home（`service_with_card` 给的
/// `<dir>/home`），不是项目目录——写项目目录现在读不到。
fn one_slot_only(service: &BoardService) {
    peak_of(service, 1);
}

/// 把全机峰值钉成 `peak`（写进注入的 home，即全局层）。
fn peak_of(service: &BoardService, peak: u16) {
    let calendar = yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: peak,
        ..Default::default()
    };
    let home = service.home.as_deref().expect("tests inject a home");
    calendar.save_global_in(home).unwrap();
}

#[test]
fn list_hides_archived_cards_but_archive_due_sweeps_terminal_ones() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut board = yi_agent_kanban_core::board::Board::new();
    let id = yi_agent_kanban_core::card::CardId::new("c1");
    board.enqueue(
        id.clone(),
        "c.spec.md".into(),
        "c.plan.md".into(),
        chrono::Local::now(),
    );
    board
        .transition(&id, yi_agent_kanban_core::card::CardState::Running)
        .unwrap();
    board
        .transition(&id, yi_agent_kanban_core::card::CardState::Cancelled)
        .unwrap();
    crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();

    // `home` 必须隔离：传 `None` 会落到真实的全局租约池，与同机
    // 其它 cargo 测试抢同一批 slot，结果随并行度时过时不过。
    let service = BoardService::new(
        state_dir.clone(),
        dir.path().to_path_buf(),
        Some(dir.path().join("home")),
    );
    // 默认宽限 24h；把「现在」推到 3 天后即超期。
    let swept = service.archive_due(chrono::Local::now() + chrono::Duration::days(3));
    assert_eq!(swept, vec![id], "超期终态卡被自动归档");
    assert_eq!(
        service.list()["cards"].as_array().unwrap().len(),
        0,
        "归档卡不出现在 list（宿主/桌面随之不显示）"
    );
}

#[test]
fn list_exposes_submission_activity_including_archived_cards() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();

    let now = chrono::Local::now();
    let today_key = now.date_naive().format("%Y-%m-%d").to_string();

    let mut board = Board::new();
    board.enqueue(
        CardId::new("active-card"),
        PathBuf::from("a.spec.md"),
        PathBuf::from("a.plan.md"),
        now,
    );
    board.enqueue(
        CardId::new("archived-card"),
        PathBuf::from("b.spec.md"),
        PathBuf::from("b.plan.md"),
        now,
    );
    let archived = CardId::new("archived-card");
    board.transition(&archived, CardState::Done).unwrap();
    board.archive(&archived).unwrap();
    board.enqueue_merge(
        CardId::new("merge-card"),
        "feat/b".into(),
        "main".into(),
        Some(archived),
        now,
    );
    crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();

    let service = BoardService::new(
        state_dir.clone(),
        dir.path().to_path_buf(),
        Some(dir.path().join("home")),
    );
    let payload = service.list();
    let cards = payload["cards"].as_array().expect("cards array");
    assert!(
        cards.iter().all(|c| c["id"] != "archived-card"),
        "archived card must stay hidden from cards[]"
    );
    assert_eq!(
        payload["activity"]["days"][&today_key].as_u64(),
        Some(2),
        "activity.days must include both active and archived implementation cards, excluding merge cards"
    );
    assert_eq!(
        payload["activity"]["days"]["2099-01-01"].as_u64(),
        None,
        "no spurious keys"
    );
}

/// `list` 必须把依赖**解析好**再给前端：已归档的前置卡不在 `cards[]` 里，
/// 前端无从自己拼出它的标题与「已满足」状态（spec §3.3）。
#[test]
fn list_exposes_resolved_dependencies_including_an_archived_satisfied_parent() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    // card-1 先跑完并归档——它既不在 `cards[]` 里，又要作为前置被解析出来。
    service.set_state("card-1", CardState::Done, None).unwrap();
    service.enqueue_card_for_test("card-2");
    service
        .set_deps("card-2", vec!["card-1".to_string()])
        .unwrap();
    service.archive_due(chrono::Local::now() + chrono::Duration::days(3));

    let cards = service.list()["cards"].as_array().unwrap().clone();
    assert_eq!(
        cards.len(),
        1,
        "the archived parent must stay out of `cards[]`: {cards:?}"
    );
    let card = &cards[0];
    assert_eq!(card["id"], "card-2");
    assert_eq!(card["depends_on"], json!(["card-1"]));
    assert_eq!(
        card["dependency_items"],
        json!([{
            "id": "card-1",
            "title": "a.spec.md",
            "state": "done",
            "archived": true,
            "status": "satisfied",
        }]),
        "an archived Done parent must resolve with its title and archived flag"
    );
    assert_eq!(
        card["blocked_by"],
        json!([]),
        "a satisfied dependency is not blocking"
    );
    assert_eq!(card["dependents"], json!([]));
}

/// 阻塞明细与下游关系都从同一份实时状态派生：前置一失败，`blocked_by`
/// 立刻改口，且不再出现在「满足」里。
#[test]
fn list_reports_blocked_by_with_the_reason_and_the_downstream_dependents() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    service
        .set_deps("card-2", vec!["card-1".to_string()])
        .unwrap();
    service
        .set_state("card-1", CardState::Failed, Some("boom"))
        .unwrap();

    let cards = service.list()["cards"].as_array().unwrap().clone();
    let card = |id: &str| {
        cards
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("card {id} missing from list"))
            .clone()
    };

    assert_eq!(
        card("card-2")["blocked_by"],
        json!([{
            "id": "card-1",
            "title": "a.spec.md",
            "state": "failed",
            "reason": "failed",
        }]),
        "a failed parent must be reported as an abnormal block"
    );
    // 反向关系：正在失败的那张卡要被告诉「谁在等它」。
    assert_eq!(
        card("card-1")["dependents"],
        json!([{ "id": "card-2", "title": "card-2.spec.md", "state": "queued" }])
    );
    assert_eq!(
        card("card-1")["blocked_by"],
        json!([]),
        "the parent is not itself blocked"
    );
}

#[test]
fn next_launch_claims_the_head_card_and_creates_its_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    let claim = service.next_launch(3, at()).unwrap().expect("a claim");
    assert_eq!(claim.card_id, "card-1");
    assert!(claim.workdir.join(".git").exists(), "worktree was created");
    assert_eq!(claim.title, "看板 · a.spec");

    // 再取一次：没有第二张排队卡 → None。
    assert!(service.next_launch(3, at()).unwrap().is_none());
}

#[test]
fn next_launch_is_gated_by_the_slot_limit() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    assert!(
        service.next_launch(0, at()).unwrap().is_none(),
        "no slot -> no claim"
    );
    // 占用那张卡后，名额用尽。
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    assert!(
        service.next_launch(1, at()).unwrap().is_none(),
        "slot taken"
    );
}

/// R1：`next_launch` 建 worktree 失败时，卡片必须**落盘**成 `Failed`。
///
/// 这是本任务最容易被重新写坏的一处：`with_board` 的契约是「闭包返回 `Err`
/// 即不落盘」，而失败路径必须先落盘 `Failed`，所以闭包内必须成功返回
/// （`Ok(None)`）并把错误留到锁外再抛。谁若改回 `return Err(..)`，卡片会停在
/// `Launching`、永远不再被认领——下面直读 `board.json` 的断言正是钉这一点。
///
/// 触发方式：预先占用分支名 `kanban/<slug>`，`git worktree add -b` 必因分支
/// 已存在而失败（`worktree.rs` 在该情形返回 `Err`）。
#[test]
fn next_launch_persists_failed_when_the_worktree_cannot_be_created() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    // service_with_card 的 state_dir / home 落点（与它保持一致）。
    let state_dir = dir.path().join(".yi-agent/superpowers-kanban");
    let leases_dir = dir.path().join("home/.yi-agent/superpowers-kanban/leases");
    let slug = crate::worktree::slugify(&CardId::new("card-1"));
    let branch = format!("kanban/{slug}");
    git_run(&project, &["branch", &branch]);

    // (a) 失败必须报出来（消息里带 "worktree for"）。
    // 用 match 而不是 `expect_err`：`LaunchClaim` 未实现 `Debug`，为一条测试去
    // 给产品类型加 derive 是扩大产品 API，这里避开即可。
    let error = match service.next_launch(1, at()) {
        Err(error) => error,
        Ok(_) => panic!("a pre-existing branch must fail the worktree creation"),
    };
    assert!(error.contains("worktree for"), "{error}");

    // (b) 经 list 看到 failed。
    assert_eq!(state_of(&service, "card-1"), "failed");

    // (c) 直读磁盘：`Failed` 必须已经落盘，而不是只活在闭包里的内存副本。
    // （这正是 `return Err(..)` 会静默破坏的那条：闭包失败 → 改动被丢弃。）
    let on_disk = persist::read_board(&state_dir);
    assert_eq!(
        on_disk.get(&CardId::new("card-1")).unwrap().state,
        CardState::Failed,
        "worktree failure must be persisted, not merely staged inside the closure"
    );

    // (d) 名额已释放：认领失败不能泄漏槽位（`claimed` 为 None → 租约就地 drop）。
    // macOS 上 flock 的释放是异步的，故有界重试而不是裸断言。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match lease::acquire_in(&leases_dir, 1) {
            Some(lease) => {
                drop(lease);
                break;
            }
            None => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the slot of a failed worktree creation was never released"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }

    // 失败后队空、名额空闲：下一轮必须如实返回 None（而不是又抢一次槽）。
    assert!(service.next_launch(1, at()).unwrap().is_none());
}

#[test]
fn mark_terminal_releases_the_slot_and_records_the_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service
        .mark_terminal(&claim.card_id, "awaiting_merge", None)
        .unwrap();
    let listed = service.list();
    let card = &listed["cards"][0];
    assert_eq!(card["state"], "awaiting_merge");
    assert_eq!(card["thread_id"], "thread-1");
    // 名额已释放：再放一张排队卡即可启动（此处队空，验证 free_slots 间接由 next_launch None 体现）。
    assert!(service.next_launch(1, at()).unwrap().is_none());
}

/// `mark_running` 只记 thread id，**不改状态**（状态归模型）。
#[test]
fn mark_running_records_the_thread_without_touching_the_state() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    let state_before = state_of(&service, &claim.card_id);
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    // 重复上报不报错、幂等。
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    assert_eq!(
        thread_of(&service, &claim.card_id).as_deref(),
        Some("thread-1")
    );
    assert_eq!(state_of(&service, &claim.card_id), state_before);
}

#[test]
fn release_fails_the_card_and_frees_the_slot() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    // 启动没成 → 没有会话，下一拍观测不到它，名额必须归还。
    service
        .release(&claim.card_id, "thread/start failed")
        .unwrap();
    assert_eq!(service.list()["cards"][0]["state"], "failed");
    service.enqueue_card_for_test("card-2");
    assert!(
        wait_until(|| service
            .next_launch(1, at())
            .unwrap()
            .is_some_and(|claim| claim.card_id == "card-2")),
        "a failed launch must hand its slot to the next queued card"
    );
}

/// `release` 是「启动没成」的专用口。若调用方把它当通用失败口、在会话已
/// 存在时调用，名额不能当场放——否则同一拍里会凭空多出一个并发位。
#[test]
fn a_released_card_keeps_its_slot_while_its_session_is_alive() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    // 名额池按日历峰值开（不再是 `next_launch` 的参数），先钉成 1。
    one_slot_only(&service);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service.release(&claim.card_id, "boom").unwrap();
    assert_eq!(state_of(&service, &claim.card_id), "failed");
    // 会话还在，名额仍被它占着：下一张排队卡抢不到那唯一一个位子。
    service.enqueue_card_for_test("card-2");
    assert!(
        service.next_launch(1, at()).unwrap().is_none(),
        "a card whose session is still alive must keep its slot"
    );
}

#[test]
fn a_legacy_running_card_without_a_thread_becomes_needs_you() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    // 模拟旧数据：把 thread_id 清成 None（在 BoardService 上加一个
    // `#[cfg(test)] pub(crate) fn clear_thread_id_for_test`，只搬字段，不碰产品逻辑）。
    service.clear_thread_id_for_test("card-1");
    service.migrate_legacy_running();
    assert_eq!(service.list()["cards"][0]["state"], "needs_you");
}

/// Step A：重启后进程内存 lease 为空，board 里仍在 `Running` 的卡片必须补领
/// 全局名额；否则全局池少算了它的占用，别的项目会拿到本该属于它的名额而超发。
#[test]
fn adopt_running_leases_reclaims_the_slot_of_a_card_that_is_still_running() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let state_dir = dir.path().join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    let leases_dir = dir.path().join("home/.yi-agent/superpowers-kanban/leases");

    // board.json：一张正在跑（有 thread id）、一张排队。
    let mut board = Board::new();
    board.enqueue(
        CardId::new("card-1"),
        PathBuf::from("a.spec.md"),
        PathBuf::from("a.plan.md"),
        at(),
    );
    board.enqueue(
        CardId::new("card-2"),
        PathBuf::from("b.spec.md"),
        PathBuf::from("b.plan.md"),
        at(),
    );
    board
        .transition(&CardId::new("card-1"), CardState::Running)
        .unwrap();
    board
        .set_thread_id(&CardId::new("card-1"), "thread-1".to_string())
        .unwrap();
    persist::save_board(&state_dir.join("board.json"), &board).unwrap();

    let service = BoardService::new(state_dir, project, Some(dir.path().join("home")));
    // 补领之前：全局池是空的，别的领取者能抢到那张在跑卡片本该占的名额。
    // 探针拿到的租约必须在 `adopt_running_leases` **之前** drop，好让池子
    // 显得空的；但 `drop` 之后 flock 是内核**异步**释放的，紧接着的补领
    // 会撞上正在释放的锁而误拿到名额（实测并行跑全套时偶发，症状为下面
    // 「the running card's slot is re-adopted」断言失败）。所以先探出
    // 「池子空」，再**有界等待**该探针租约真正释放，确认池子干净，才 adopt。
    let probe = lease::acquire_in(&leases_dir, 1);
    assert!(probe.is_some(), "restart starts with an empty pool");
    drop(probe);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if let Some(lease) = lease::acquire_in(&leases_dir, 1) {
            drop(lease);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    one_slot_only(&service);
    service.adopt_running_leases(1);
    // 补领之后：唯一的名额被在跑的卡片占住。
    assert!(
        lease::acquire_in(&leases_dir, 1).is_none(),
        "the running card's slot is re-adopted"
    );
    assert!(
        service.next_launch(1, at()).unwrap().is_none(),
        "limit=1 and the running card already fills it"
    );
    assert_eq!(
        service.list()["cards"][1]["state"],
        "queued",
        "card-2 must not be claimed while the slot is taken"
    );
}

/// 回归：**终态卡不得占用名额**。
///
/// 线上症状：三张 `done` 的卡各自带着历史 `thread_id`，而 `observations.json`
/// 是空的（daemon 刚重启、宿主还没上报）。`live` 判定把「没观测到」当成
/// 「还活着」（`is_none_or`），于是这三张早就跑完的卡**永久**占住了全局名额，
/// 后面 `queued` 的卡一张都起不来。日志里只有两行
/// `has a live session but no slot could be re-adopted`，看起来像「没槽位」，
/// 实际是「槽位被已完成的卡占着」。
///
/// 判据本该看「会话是否还在」，但终态卡已经交付完毕，它上面的 thread_id 只是
/// 历史记录。会话确实还在跑也好、已经不在了也好，都不该再挡住后面的卡：
/// `is_terminal()` 优先于观测缺失。
#[test]
fn a_finished_card_never_holds_a_slot() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let state_dir = dir.path().join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();

    // 复刻线上 board：一张 done 且留着 thread_id，一张 queued。
    let mut board = Board::new();
    board.enqueue(
        CardId::new("card-done"),
        PathBuf::from("a.spec.md"),
        PathBuf::from("a.plan.md"),
        at(),
    );
    board
        .transition(&CardId::new("card-done"), CardState::Running)
        .unwrap();
    board
        .set_thread_id(&CardId::new("card-done"), "thread-gone".to_string())
        .unwrap();
    board
        .transition(&CardId::new("card-done"), CardState::Done)
        .unwrap();
    board.enqueue(
        CardId::new("card-next"),
        PathBuf::from("b.spec.md"),
        PathBuf::from("b.plan.md"),
        at(),
    );
    persist::save_board(&state_dir.join("board.json"), &board).unwrap();
    // 观测文件留空，与线上一致：没有任何 thread 的记录。

    let service = BoardService::new(state_dir, project, Some(dir.path().join("home")));
    one_slot_only(&service);
    service.adopt_running_leases(1);

    // 唯一的名额必须还在池子里：那张 done 的卡不许占着它。
    assert!(
        service.next_launch(1, at()).unwrap().is_some(),
        "a finished card must not keep a queued card from starting"
    );
}

/// `board_auto_merge` 打开也不再派生合并卡：合并已改为会话驱动（手动），
/// 自动派生会让同一目标出现第二条无人发话就能改 main 的路径。
#[test]
fn awaiting_merge_never_derives_a_merge_card_even_with_the_preference_on() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    // 打开开关：旧行为会在这里派生一张合并卡。
    let pref = yi_agent_kanban_core::layout::project_preferences_path(&service.state_dir);
    yi_agent_kanban_core::switch::write_bool(&pref, "board_auto_merge", true).unwrap();

    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service
        .mark_terminal(&claim.card_id, "awaiting_merge", None)
        .unwrap();

    let cards = service.list()["cards"].as_array().unwrap().clone();
    assert_eq!(cards.len(), 1, "只该有那张实现卡：{cards:?}");
    assert_eq!(cards[0]["kind"], "implementation");
}

/// 一张停在 `AwaitingMerge` 的实现卡，source 分支按 `kanban/<slug>` 推导。
/// 走真实生产路径：Queued → Running → AwaitingMerge。
fn service_with_awaiting_card(project: &std::path::Path) -> (BoardService, String) {
    let service = service_with_card(project);
    service.mark_running("card-1", "thread-1").unwrap();
    service
        .mark_terminal("card-1", "awaiting_merge", None)
        .unwrap();
    let slug = crate::worktree::slugify(&CardId::new("card-1"));
    (service, format!("kanban/{slug}"))
}

/// 「实现卡」夹具：一张 `awaiting_merge` 卡，**并且**已经绑定真实开发树。
///
/// 与 [`service_with_awaiting_card`] 的区别只在 workdir：那张只写 thread、没有
/// workdir 的卡是**缺绑定**的反例，续跑必须拒绝它。成功续跑需要一份真实存在的
/// 原开发树——合并要落到那里，而不是新检出的目标树。
fn service_with_merge_bound_card(project: &std::path::Path) -> (BoardService, String) {
    let (service, source) = service_with_awaiting_card(project);
    let id = CardId::new("card-1");
    let development = crate::worktree::ensure_worktree(project, &id, &source).unwrap();
    persist::with_board(&service.state_dir, |board| {
        board
            .set_workdir(&id, development)
            .map_err(|error| error.to_string())
    })
    .unwrap();
    (service, source)
}

fn git_run(project: &std::path::Path, args: &[&str]) {
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(project)
            .args(args)
            .status()
            .unwrap()
            .success(),
        "git {args:?}"
    );
}

/// 读一张卡的当前状态字符串（经 `list`，与桌面/宿主同口径）。
fn state_of(service: &BoardService, id: &str) -> String {
    service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .map(|card| card["state"].as_str().unwrap().to_string())
        .unwrap_or_else(|| panic!("card {id} not on the board"))
}

/// 读一张卡记下的 `card_id → thread_id` 映射（解析结果，不是原始文本）。
/// 用 `list` 的口径：映射由插件持有（D5），`null` 就是「还没有会话」。
fn thread_of(service: &BoardService, id: &str) -> Option<String> {
    service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .unwrap_or_else(|| panic!("card {id} not on the board"))["thread_id"]
        .as_str()
        .map(str::to_string)
}

/// 读一张卡的判词（经 `list`：这就是「人能读到的地方」）。    ///
/// 「这张卡为什么失败」必须能从这里问出答案（spec §4.6：失败 → 原因取
/// `error`），而不是只活在 daemon 的 stderr 里。
fn detail_of(service: &BoardService, id: &str) -> Option<String> {
    service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .and_then(|card| card["detail"].as_str().map(str::to_string))
}

/// daemon 不得按 git 事实改卡片状态：分支已并入 base，卡也必须原样停着等
/// 模型/人发话。这条测试是回归锁——自动收敛一旦回来就编译失败。
#[test]
fn a_merged_branch_never_flips_a_card_to_done_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
}

/// 排队中的**实现卡**还不能合并：它必须先在会话里干活。这是唯一还留着的
/// 准入限制——其余状态由模型自己负责。
#[test]
fn merge_request_denies_a_queued_implementation_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    match service.merge_request("card-1").unwrap() {
        MergeRequest::Denied(reason) => {
            assert!(reason.contains("not awaiting_merge"), "{reason}")
        }
        other => panic!("expected Denied, got {other:?}"),
    }
}

/// 入队不拿锁：两张卡可以同时排着队。这是「排队」存在的全部前提。
#[test]
fn merge_request_only_queues_the_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    assert_eq!(
        service.merge_request("card-1").unwrap(),
        MergeRequest::Queued { position: 0 }
    );
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    service.enqueue_card_for_test("card-2");
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    assert_eq!(
        service.merge_request("card-2").unwrap(),
        MergeRequest::Queued { position: 1 },
        "a second card must be able to queue: queueing takes no lock"
    );
}

#[test]
fn merge_request_refuses_a_card_that_is_not_awaiting_merge() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "running");
    match service.merge_request("card-1").unwrap() {
        MergeRequest::Denied(reason) => {
            assert!(
                reason.contains("not awaiting_merge"),
                "must name why: {reason}"
            )
        }
        other => panic!("expected Denied, got {other:?}"),
    }
}

#[test]
fn merge_request_is_idempotent_and_keeps_the_queue_position() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    service.merge_request("card-1").unwrap();
    assert_eq!(
        service.merge_request("card-1").unwrap(),
        MergeRequest::Queued { position: 0 },
        "asking twice must not move the card to the back of the queue"
    );
}

/// 入队只写「排队」这一个状态：它不会顺手把卡推到执行态，也不碰 `merge.lock`。
#[test]
fn merge_request_never_starts_the_merge_itself() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    service.merge_request("card-1").unwrap();
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_none(),
        "queueing must not take the gate"
    );
}

/// 释放名额：只放锁，状态一动不动，且放掉之后别人能拿到。
#[test]
fn merge_finish_only_releases_the_gate_and_never_touches_git_or_state() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    // 名额由 daemon 在开跑那一拍拿到（这里模拟那一拍）。
    match crate::merge_lock::acquire_with_holder(&service.state_dir, "card-1") {
        Ok(crate::merge_lock::MergeAttempt::Granted(lock)) => {
            service.lock().merge_gate = Some(lock)
        }
        other => panic!("expected Granted, got {other:?}"),
    }
    assert_eq!(
        service.merge_finish("card-1").unwrap(),
        MergeFinish::Released
    );
    // 状态一动不动：合没合上由模型自己判断并 `state ... done`。
    assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
    // 名额已放掉，别人能拿到。`drop` 经内核解 flock 是同步的，但同一进程里
    // 另一条线程若恰在扫描同名 slot 也不该影响这里——所以直接断言，失败时
    // 把真实结局打出来。
    assert!(
        wait_until(|| matches!(
            crate::merge_lock::acquire_with_holder(&service.state_dir, "other"),
            Ok(crate::merge_lock::MergeAttempt::Granted(_))
        )),
        "the gate must be free after merge_finish"
    );
}

/// 记录在、人已死：`merge-finish` 要顺手清掉这条残留，否则界面永远显示
/// `[merging]`。`flock` 本身早由内核释放，清记录不会制造「假免费」。
#[test]
fn merge_finish_clears_a_holder_record_left_by_a_dead_process() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    assert_eq!(
        service.merge_finish("card-1").unwrap(),
        MergeFinish::Cleared
    );
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_none(),
        "a dead holder's note must not outlive it"
    );
}

#[test]
fn merge_finish_reports_cleared_when_nothing_was_held() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    assert_eq!(
        service.merge_finish("card-1").unwrap(),
        MergeFinish::Cleared
    );
}

/// 实现卡没有 `source_ref`,它的分支是 `kanban/<slug>`。指令里若拼进空串,
/// 模型就会去合一个不存在的分支——而这是合并回合唯一的输入。
#[test]
fn merge_resume_names_the_derived_branch_of_an_implementation_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            None,
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("a merge turn");
    let DriverAction::ResumeAppend { objective, .. } = action else {
        panic!("expected a resume");
    };
    assert_eq!(source, "kanban/card-1");
    assert!(
        objective.contains(&format!("take '{source}' into")),
        "the derived branch must be named verbatim: {objective}"
    );
    assert!(!objective.contains("take '' into"), "{objective}");
}

#[test]
fn the_queue_head_starts_merging_when_the_gate_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            None,
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("a merge turn");
    let DriverAction::ResumeAppend {
        card_id, objective, ..
    } = action
    else {
        panic!("expected a resume, got {action:?}");
    };
    assert_eq!(card_id, "card-1");
    assert!(objective.contains("merge"), "{objective}");
    assert!(
        objective
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("already held"),
        "the daemon already holds the gate: {objective}"
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    let holder = crate::merge_lock::read_holder(&service.state_dir).expect("holder");
    assert_eq!(holder.card_id, "card-1");
}

/// 全机峰值 4、宿主说全机已有 4 个会话在跑、看板内 0 个 → 一个都不许起。
///
/// 这是本改造最核心的回归锁：限的是**总流量**，看板只是调度工具。旧口径
/// （`free_slots(4)`）会看到「本看板 0 个在跑」，于是再起 4 个——全机变成 8。
#[test]
fn outside_sessions_consume_the_same_budget() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    peak_of(&service, 4);

    let action = service.driver_step(&[], &[], Some(4), &no_caps()).unwrap();
    assert!(
        action.is_none(),
        "全机 4 个在跑、峰值 4：看板再起就是超发，实际得到 {action:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "queued");
    assert_eq!(state_of(&service, "card-2"), "queued");
}
/// 同上但峰值 5：全机已有 4 个，余量 1 → 恰好起一张。
#[test]
fn a_launch_is_allowed_when_the_whole_machine_has_room() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    peak_of(&service, 5);

    let action = service.driver_step(&[], &[], Some(4), &no_caps()).unwrap();
    assert!(
        matches!(action, Some(DriverAction::Launch { ref card_id, .. }) if card_id == "card-1"),
        "余量 1 → 队首那张走"
    );
    assert_eq!(state_of(&service, "card-2"), "queued", "一拍只走一张");
}
/// 看板内已有 1 张在跑、宿主报的全机数里**已经包含**它 → 不得再扣一次。
///
/// 峰值 4、全机 4（含本看板那张）→ 余量 0。若实现仍在 `claim_next_launch` 里
/// 减一遍看板内的 `running_count`，就会算出「还有 3 个空位」而超发。
#[test]
fn a_running_card_is_not_subtracted_twice() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    peak_of(&service, 4);
    let claim = service.next_launch(4, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    assert_eq!(service.board_running_count(), 1);

    let action = service
        .driver_step(&busy(&["thread-1"]), &[], Some(4), &no_caps())
        .unwrap();
    assert!(
        action.is_none(),
        "全机 4 已达峰值，本看板那张已在其中，不能再起：{action:?}"
    );
    assert_eq!(state_of(&service, "card-2"), "queued");
}
/// 旧宿主不带 `sessions` → 退回**全机租约**口径（`budget = 峰值`），照常调度。
///
/// 租约本来就按活会话记、跨项目共享，比按卡片状态数「在跑」更接近真相；
/// 这里唯一不能做的是因为缺字段就整拍拒单——那会让旧宿主上的看板彻底停摆。
#[test]
fn a_host_that_does_not_report_sessions_falls_back_to_the_lease_pool() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    peak_of(&service, 4);

    let action = service.driver_step(&[], &[], None, &no_caps()).unwrap();
    assert!(
        matches!(action, Some(DriverAction::Launch { ref card_id, .. }) if card_id == "card-1"),
        "缺字段不能拒绝调度，否则旧宿主上的看板彻底停摆"
    );
}
/// 全机运行数超过峰值（例如别的进程先占了额度）：余量必须归零，不能下溢。
#[test]
fn a_running_count_above_the_peak_yields_zero_budget() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    peak_of(&service, 2);

    let action = service.driver_step(&[], &[], Some(7), &no_caps()).unwrap();
    assert!(action.is_none(), "saturating_sub：多于峰值也只会是 0");
    assert_eq!(state_of(&service, "card-1"), "queued");
}
/// 合并回合也吃全机额度：余量为 0 时队首留在队列里，不进 `running`。
///
/// 合并要跑一次真实的模型回合，和实现会话抢的是同一份额度。不设这道闸，
/// 峰值 4 的机器上会出现「4 个实现会话 + 1 个合并」= 5 个在跑。
/// 队首必须原地等（仍在队列），而不是被改成 `running` 白占合并名额。
#[test]
fn the_merge_queue_waits_when_the_whole_machine_has_no_room() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    peak_of(&service, 4);
    service.merge_request("card-1").unwrap();
    assert_eq!(state_of(&service, "card-1"), "merge_queued");

    // 全机 4 个会话在跑 → 余量 0：本拍不动队。
    assert!(
        service
            .driver_step(
                &[facts("thread-1", true, true)],
                &[],
                Some(4),
                &caps(&["resume_append"])
            )
            .unwrap()
            .is_none(),
        "no room on the whole machine means no merge turn"
    );
    assert_eq!(
        state_of(&service, "card-1"),
        "merge_queued",
        "the head stays queued instead of grabbing the gate for nothing"
    );
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_none(),
        "no gate may be taken while the turn cannot run"
    );

    // 余量回来（全机 3 个在跑）→ 队首照常开局。
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(3),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("room is back: the queue head starts");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "running");
}

/// 独立的合并卡（`add-merge`）出生即入合并队列，所以它必须由队列推进开跑，
/// 而不是走实现卡的会话通路——那条路上的会话拿不到名额，卡会永远合不进去。
#[test]
fn a_delivered_merge_card_is_started_by_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    git_run(&project, &["branch", "feat/manual"]);
    crate::dispatch::dispatch_with_service(
        &service,
        &service.state_dir,
        None,
        "enqueue_merge",
        &serde_json::json!({ "source": "feat/manual" }),
    )
    .unwrap();
    // 投递只是往 inbox 写文件；排进看板要等 daemon 消费那一拍。
    service.consume_inbox(chrono::Local::now());
    let board = persist::read_board(&service.state_dir);
    let merge_card = board
        .cards()
        .iter()
        .find(|card| card.kind == CardKind::Merge)
        .expect("the merge card was delivered")
        .clone();
    assert_eq!(merge_card.state, CardState::MergeQueued);
    let merge_id = merge_card.id.0.clone();
    let action = service
        .driver_step(&[], &[], None, &no_caps())
        .unwrap()
        .expect("a merge turn");
    let DriverAction::Launch {
        card_id, objective, ..
    } = action
    else {
        panic!("expected a launch, got {action:?}");
    };
    assert_eq!(card_id, merge_id);
    assert!(objective.contains("feat/manual"), "{objective}");
    assert_eq!(state_of(&service, &merge_id), "running");
}

/// `list` 要能告诉人「谁在合并」——只靠状态看不出来：合并期间卡就是 running。
#[test]
fn list_marks_the_card_that_holds_the_merge_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let card = |service: &BoardService| {
        service.list()["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|card| card["id"] == "card-1")
            .cloned()
            .unwrap()
    };
    assert_eq!(card(&service)["merging"], false);
    assert!(card(&service)["merge_queued_at"].is_string());
    let _ = service
        .driver_step(&[], &[], None, &caps(&["resume_append"]))
        .unwrap();
    assert_eq!(card(&service)["merging"], true);
    // 已经开跑，队列时间就清掉了。
    assert!(card(&service)["merge_queued_at"].is_null());
}

/// 读一张卡经 `list` 报出的合并队列名次。`null` 原样保留，好让断言能区分
/// 「不在队列里」与「排在第几」。
fn merge_position_of(service: &BoardService, id: &str) -> Value {
    service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .unwrap_or_else(|| panic!("card {id} not on the board"))["merge_queue_position"]
        .clone()
}

/// `merge_queue_position` 是给人看的名次：1-based，按 `(merge_queued_at, order, id)`
/// 升序——与 `promote_merge_queue` 挑队首的判据必须**是同一份**，否则页面上
/// 写着「第 1 位」的卡和实际被推进的卡会不是同一张。
#[test]
fn list_reports_one_based_merge_queue_positions_in_fifo_order() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    service.enqueue_card_for_test("card-3");
    for id in ["card-1", "card-2", "card-3"] {
        service
            .set_state(id, CardState::AwaitingMerge, None)
            .unwrap();
    }

    // 入队顺序与卡片 id 顺序刻意相反：名次只看入队时刻，不看 id / order。
    service.merge_request("card-2").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    service.merge_request("card-1").unwrap();

    assert_eq!(merge_position_of(&service, "card-2"), json!(1));
    assert_eq!(merge_position_of(&service, "card-1"), json!(2));
    assert_eq!(merge_position_of(&service, "card-3"), Value::Null);
}

/// 名次是**每拍重算**的派生值，不是写死在卡上的字段：前面那张退队之后，
/// 后面那张必须立刻显示 `1`，否则页面上会一直挂着过期名次。
#[test]
fn list_recomputes_merge_queue_positions_after_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    for id in ["card-1", "card-2"] {
        service
            .set_state(id, CardState::AwaitingMerge, None)
            .unwrap();
    }

    service.merge_request("card-1").unwrap();
    assert_eq!(merge_position_of(&service, "card-1"), json!(1));
    std::thread::sleep(std::time::Duration::from_millis(5));
    service.merge_request("card-2").unwrap();
    assert_eq!(merge_position_of(&service, "card-2"), json!(2));

    service.merge_cancel("card-1").unwrap();
    assert_eq!(merge_position_of(&service, "card-1"), Value::Null);
    assert_eq!(merge_position_of(&service, "card-2"), json!(1));
}

/// `list` 透出 `enqueued_at` 与 `terminal_at`：桌面端靠它们把「已完成」列按最新完成在前排序。
#[test]
fn list_exposes_enqueued_at_and_terminal_at_as_rfc3339() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    service.set_state("card-1", CardState::Done, None).unwrap();

    let cards = service.list()["cards"].as_array().unwrap().clone();
    let card = |id: &str| {
        cards
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("card {id} missing from list"))
    };

    let done = card("card-1");
    let queued = card("card-2");

    for entry in [done, queued] {
        let enqueued = entry["enqueued_at"]
            .as_str()
            .expect("enqueued_at must be an RFC3339 string");
        chrono::DateTime::parse_from_rfc3339(enqueued).expect("enqueued_at must parse as RFC3339");
    }

    let terminal = done["terminal_at"]
        .as_str()
        .expect("terminal card must expose terminal_at");
    chrono::DateTime::parse_from_rfc3339(terminal).expect("terminal_at must parse as RFC3339");
    assert!(
        queued["terminal_at"].is_null(),
        "non-terminal card must report null terminal_at"
    );
}

/// 队列的并列兜底：`(merge_queued_at, order, id)` 三个键必须逐级生效。
///
/// 现实里有两类并列：旧数据根本没有 `merge_queued_at`（全为 `None`），以及
/// 同一毫秒内连续入队（时间戳相同）。这时名次只能靠 `order`、再靠 `id` 定序。
/// 任何一处漏掉兜底，`list()` 的 1-based 名次与 `merge_request` 幂等返回的
/// 0-based 前置数量就会和 `promote_merge_queue` 挑出的队首分家。
#[test]
fn merge_queue_positions_break_ties_by_order_then_id() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    // 同一时刻入队，`order` 与 `id` 顺序刻意相反：只有 `order` 生效才会排对。
    let same_at = Local
        .with_ymd_and_hms(2026, 10, 1, 9, 0, 0)
        .single()
        .unwrap();
    // 最后三张是旧数据：时间戳同为 `None`，只能落在 `(order, id)` 上；
    // 其中两张 `order` 也相同，专门压 `id` 这最后一层兜底。
    let fixtures: [(&str, i64, Option<chrono::DateTime<Local>>); 6] = [
        ("card-a", 3, Some(same_at)),
        ("card-b", 2, Some(same_at)),
        ("card-c", 1, Some(same_at)),
        ("legacy-z", 4, None),
        ("legacy-x", 5, None),
        ("legacy-y", 5, None),
    ];
    persist::with_board(&service.state_dir, |board| {
        for (id, order, queued_at) in fixtures {
            board.enqueue(
                CardId::new(id),
                PathBuf::from(format!("{id}.spec.md")),
                PathBuf::from(format!("{id}.plan.md")),
                at(),
            );
            let card_id = CardId::new(id);
            board
                .transition(&card_id, CardState::MergeQueued)
                .map_err(|error| error.to_string())?;
            let card = board.get_mut(&card_id).expect("just enqueued");
            card.order = order;
            card.merge_queued_at = queued_at;
        }
        Ok(())
    })
    .unwrap();

    // 严格按 `(merge_queued_at, order, id)` 升序：`None` 时间戳在最前。
    let expected = [
        "legacy-z", "legacy-x", "legacy-y", "card-c", "card-b", "card-a",
    ];
    for (index, id) in expected.iter().enumerate() {
        assert_eq!(
            merge_position_of(&service, id),
            json!(index + 1),
            "{id} must sit at 1-based rank {} in the queue",
            index + 1
        );
        // 幂等分支回报的是 0-based 的前置数量，与展示序号同源。
        assert_eq!(
            service.merge_request(id).unwrap(),
            MergeRequest::Queued { position: index },
            "{id} must report {index} cards ahead of it"
        );
    }
}

/// 正在合并的卡不占队列名次：它已经出队开跑了（`merge_queued_at` 也清了）。
/// 若把它算进去，用户在页面上会看到「第 1 位」永远被一张已经在合并的卡占着，
/// 后面真正在等的卡从 2 开始编号。
#[test]
fn a_running_merge_holds_the_gate_but_no_queue_position() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.enqueue_card_for_test("card-2");
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-1").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    service.merge_request("card-2").unwrap();
    assert_eq!(merge_position_of(&service, "card-1"), json!(1));
    assert_eq!(merge_position_of(&service, "card-2"), json!(2));

    let action = service
        .driver_step(&[], &[], None, &caps(&["resume_append"]))
        .unwrap()
        .expect("the queue head starts merging");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_some(),
        "the running merge holds the gate"
    );

    let cards = service.list();
    let card = |id: &str| {
        cards["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|card| card["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(card("card-1")["merging"], true);
    assert_eq!(card("card-1")["merge_queue_position"], Value::Null);
    assert_eq!(card("card-2")["merge_queue_position"], json!(1));
}

/// 名额只能由持有 flock 的进程放掉。合并回合一跑完，会话里那句
/// `merge-finish` 落在**另一个进程**里、只会回 `cleared`；若 daemon 自己不回收，
/// 本项目此后再也合并不了。
#[test]
fn the_daemon_releases_the_gate_once_the_merge_turn_settles() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    service
        .driver_step(&[], &[], None, &caps(&["resume_append"]))
        .unwrap()
        .expect("a merge turn");
    assert!(crate::merge_lock::read_holder(&service.state_dir).is_some());

    // 回合还没收尾（卡仍是 running）→ 名额继续握着。
    service
        .driver_step(&[], &[], None, &caps(&["resume_append"]))
        .unwrap();
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_some(),
        "a merge still in flight must keep the gate"
    );

    // 宿主的成功回报到达：记录由 pending 升到 accepted，但**仍然**不放门。
    let action_id = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt on record")
        .action_id;
    let ok = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    };
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[ok],
            Some(1),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_some(),
        "a reported merge is not a finished merge"
    );

    // 模型判定合并成功并落 `done`，再下一拍匹配会话明确 idle → 名额归还。
    service.set_state("card-1", CardState::Done, None).unwrap();
    service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            None,
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        wait_until(|| crate::merge_lock::read_holder(&service.state_dir).is_none()),
        "the settled merge must hand the gate back"
    );
    assert!(
        wait_until(|| matches!(
            crate::merge_lock::acquire_with_holder(&service.state_dir, "next"),
            Ok(crate::merge_lock::MergeAttempt::Granted(_))
        )),
        "the next project merge must be able to take the gate"
    );
}

/// 授权合并必须回到**原开发会话**（spec §6.9）。这是本需求的核心：
/// 换一个新会话去合并，等于让一个没有上下文的陌生人替卡片收尾。
#[test]
fn an_implementation_merge_resumes_the_original_thread() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let before = service.list()["cards"][0]["workdir"].clone();
    service.merge_request("card-1").unwrap();
    let resume_caps = caps(&["resume_append"]);
    let action = service
        .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &resume_caps)
        .unwrap()
        .expect("authorized merge turn");
    assert!(
        matches!(action, DriverAction::ResumeAppend {
                ref thread_id, ref card_id, ..
            } if thread_id == "thread-1" && card_id == "card-1"),
        "the merge must resume the card's own thread, got {action:?}"
    );
    assert_eq!(thread_of(&service, "card-1").as_deref(), Some("thread-1"));
    assert_eq!(
        service.list()["cards"][0]["workdir"],
        before,
        "resuming must not rebind the card to the merge tree"
    );
}

// ---- Task 6.5:释放与崩溃恢复 ----

fn attempt_for(
    card: &str,
    action: &str,
    phase: crate::merge_attempt::MergePhase,
) -> crate::merge_attempt::MergeAttemptRecord {
    crate::merge_attempt::MergeAttemptRecord {
        version: crate::merge_attempt::ATTEMPT_VERSION,
        action_id: action.to_string(),
        card_id: card.to_string(),
        thread_id: Some("thread-1".to_string()),
        expected_workdir: PathBuf::from("/dev/tree"),
        phase,
        merge_queued_at: None,
        reason: None,
    }
}

/// 进程在写完记录、还没收到结果时死掉，且**卡片还在跑**：没有任何证据表明
/// 那一轮结束了，必须阻塞等人工确认。
///
/// （卡片已收尾 + 主仓库干净的那条自动收敛路径见
/// `startup_pending_with_settled_card_and_clean_repo_auto_clears`。）
#[test]
fn merge_recovery_blocks_a_graph_that_was_left_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    // 进程在写完记录、还没收到结果时死掉。
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Pending,
        ),
    )
    .unwrap();
    let reason = service
        .recover_merge_attempt_on_startup()
        .unwrap()
        .expect("a leftover attempt blocks merges");
    assert!(reason.contains("card-1"), "{reason}");
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .unwrap();
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Uncertain);
}

#[test]
fn merge_recovery_does_not_redispatch_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    service.recover_merge_attempt_on_startup().unwrap();
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]);
    assert!(
        action.is_none(),
        "an unsettled attempt must stop every new merge: {action:?}"
    );
}

/// 一条 `Accepted` 记录，且绑定与卡片**当前**的 thread/workdir 一致。
///
/// 重启场景里那条记录是上一进程写的，`expected_workdir` 是它当时快照下的
/// 开发树。用 `/dev/tree` 之类的假路径会让放门判据的绑定校验永远不过，测的
/// 就不再是本需求要验的那条路径。
/// 一条已经落成 `Uncertain` 的记录，带一句原因（桌面端就是靠它解释为什么卡住）。
fn uncertain_attempt(
    service: &BoardService,
    card: &str,
    action: &str,
) -> crate::merge_attempt::MergeAttemptRecord {
    let mut record = attempt_bound_to(
        service,
        card,
        action,
        crate::merge_attempt::MergePhase::Uncertain,
    );
    record.reason = Some("the merge session unloaded after a restart".to_string());
    record
}

fn attempt_bound_to(
    service: &BoardService,
    card: &str,
    action: &str,
    phase: crate::merge_attempt::MergePhase,
) -> crate::merge_attempt::MergeAttemptRecord {
    let board = persist::load_board_strict(&service.state_dir.join("board.json")).unwrap();
    let live = board
        .get(&CardId::new(card))
        .expect("the card is on the board")
        .clone();
    crate::merge_attempt::MergeAttemptRecord {
        version: crate::merge_attempt::ATTEMPT_VERSION,
        action_id: action.to_string(),
        card_id: card.to_string(),
        thread_id: live.thread_id.clone(),
        expected_workdir: live.workdir.clone().expect("the card has a workdir"),
        phase,
        merge_queued_at: None,
        reason: None,
    }
}

/// 重启前**已受理**（`Accepted`）的合并：新 daemon 必须接管它，并在卡片收尾
/// 且宿主报告该会话 `alive && idle` 之后自动放门——而不是把门永久锁死。
///
/// 这条测试是本次需求的回归锁，四个阶段各自钉住一条安全判据：
/// 1. 重启接管：记录仍是 `Accepted`，holder 刷新成本进程 pid；
/// 2. 卡还在 `Running`（即便会话已空闲）→ 不放门；
/// 3. 卡已 `Done` 但会话仍忙 → 不放门；
/// 4. 卡 `Done` + 会话 `alive && idle` → 清记录、清 holder，并推进排队中的
///    下一张合并卡。
#[test]
fn accepted_merge_survives_restart_and_releases_once_done_and_idle() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    // 上一进程留下的 holder：pid 0 永远不会被当作存活进程。
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    // 重启前这张卡正在跑合并回合。
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    let record = attempt_bound_to(
        &service,
        "card-1",
        "act-old",
        crate::merge_attempt::MergePhase::Accepted,
    );
    crate::merge_attempt::save(&service.state_dir, &record).unwrap();
    // 第二张已授权、正在排队的合并卡：它必须等到第一张真的结算完才动。
    service.enqueue_card_for_test("card-2");
    persist::with_board(&service.state_dir, |board| {
        let id = CardId::new("card-2");
        board
            .set_thread_id(&id, "thread-2".to_string())
            .map_err(|error| error.to_string())?;
        board
            .set_workdir(&id, PathBuf::from("/dev/tree-2"))
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-2").unwrap();

    // 1) 接管：已受理的记录原样保留，holder 被刷新为当前进程。
    let reason = service
        .recover_merge_attempt_on_startup()
        .unwrap()
        .expect("adoption must be reported");
    assert!(reason.contains("adopted"), "{reason}");
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .expect("the attempt stays on record"),
        record,
        "an accepted attempt must not be demoted on restart"
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .expect("the adopted gate is recorded")
            .pid,
        std::process::id(),
        "adoption must refresh the holder to this daemon"
    );

    // 2) 卡还在跑：会话即使已空闲也不放门。
    assert_eq!(state_of(&service, "card-1"), "running");
    assert!(
        resume_action(&service, &[facts("thread-1", true, true)]).is_none(),
        "a running merge must keep the gate"
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some(),
        "the attempt stays accepted while the card is still running"
    );

    // 3) 卡已收尾，但会话还忙：仍不放门。
    service.set_state("card-1", CardState::Done, None).unwrap();
    assert!(
        resume_action(&service, &[facts("thread-1", false, true)]).is_none(),
        "a busy session must keep the gate"
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some(),
        "the attempt stays accepted while the session is busy"
    );

    // 4) 收尾 + 明确空闲：放门，并把排队中的第二张合并卡推进去。
    let action = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("the next queued merge starts once the gate is released");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, ref thread_id, .. }
                if card_id == "card-2" && thread_id == "thread-2"),
        "the next merge must resume its own session: {action:?}"
    );
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .map(|next| next.card_id),
        Some("card-2".to_string()),
        "the first attempt is settled and replaced by the next one"
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .map(|holder| holder.card_id),
        Some("card-2".to_string()),
        "the gate moved to the next merge"
    );
}

/// 重启接管后原会话已经死了（app-server 也重启了）：不能替它放门，转
/// `Uncertain` 交人工核对。
#[test]
fn accepted_merge_after_restart_stays_blocked_when_git_state_is_unfinished() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    service.recover_merge_attempt_on_startup().unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    // 主仓库停在一场没做完的合并里：这才是「不能自动放门」的真正理由。
    std::fs::write(project.join(".git/MERGE_HEAD"), b"deadbeef\n").unwrap();
    assert!(
        resume_action(&service, &[facts("thread-1", true, false)]).is_none(),
        "an unfinished git transaction must not release the gate"
    );
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the record blocks rather than disappears");
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Uncertain);
    assert!(
        record
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("MERGE_HEAD")),
        "the reason must name the blocking marker: {:?}",
        record.reason
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .map(|holder| holder.card_id),
        Some("card-1".to_string()),
        "an uncertain attempt keeps holding the gate"
    );
}

/// 重启接管时合并锁已被**别的活进程**持有：不能假装接管成功，降级为
/// `Uncertain` 并说明原因。
#[test]
fn accepted_merge_after_restart_blocks_as_uncertain_when_lock_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    let held = crate::merge_lock::acquire(&service.state_dir).expect("test holds the gate");
    let reason = service
        .recover_merge_attempt_on_startup()
        .unwrap()
        .expect("a busy gate must be reported");
    assert!(reason.contains("uncertain"), "{reason}");
    let on_disk = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the record stays as evidence");
    assert_eq!(on_disk.phase, crate::merge_attempt::MergePhase::Uncertain);
    assert_eq!(on_disk.reason.as_deref(), Some(reason.as_str()));
    drop(held);
}

/// 重启后卡片仍停在合并排队态：那不是「合并收尾了」，既不放门也不重派。
#[test]
fn accepted_merge_after_restart_does_not_release_while_card_is_merge_queued() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    service.recover_merge_attempt_on_startup().unwrap();
    // 卡片回到合并队列（用户改主意又排了一次）。
    persist::with_board(&service.state_dir, |board| {
        board
            .transition(&CardId::new("card-1"), CardState::MergeQueued)
            .map_err(|error| error.to_string())
    })
    .unwrap();
    assert!(
        resume_action(&service, &[facts("thread-1", true, true)]).is_none(),
        "a merge-queued card is not a settled merge, and must not be redispatched"
    );
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt must stay accepted");
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Accepted);
    assert_eq!(
        record.action_id, "act-old",
        "the attempt is never re-minted"
    );
}

/// 重启后原合并会话已经卸载（`alive: false`），但卡片已明确收尾、主仓库也
/// 没有任何进行中的 git 事务：这就是「那一轮其实结束了」。必须自动放门并推进
/// 排队中的下一张合并卡，而不是把它写成 `uncertain` 锁死整条队列。
#[test]
fn accepted_merge_with_unloaded_session_and_clean_repo_auto_releases_and_promotes_next() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    // 上一进程留下的 holder：pid 0 永远不会被当作存活进程。
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    // 第二张已授权的合并卡在排队：第一张一结算，它必须被推进去。
    service.enqueue_card_for_test("card-2");
    persist::with_board(&service.state_dir, |board| {
        let id = CardId::new("card-2");
        board
            .set_thread_id(&id, "thread-2".to_string())
            .map_err(|error| error.to_string())?;
        board
            .set_workdir(&id, PathBuf::from("/dev/tree-2"))
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-2").unwrap();

    service.recover_merge_attempt_on_startup().unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();

    // 会话没加载、仓库干净：这一拍就该结算并放门。
    let action = service
        .driver_step(
            &[facts("thread-1", false, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .map(|record| record.card_id),
        Some("card-2".to_string()),
        "the settled attempt is cleared and replaced by the next queued merge"
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .map(|holder| holder.card_id),
        Some("card-2".to_string()),
        "the gate must move on to the next card, not stay on card-1"
    );
    assert!(
        matches!(action, Some(DriverAction::ResumeAppend { ref card_id, .. }) if card_id == "card-2"),
        "the next queued merge starts once the gate is released: {action:?}"
    );
}

/// 会话没加载、卡片也已收尾，但主仓库停在未完成的合并事务里（`MERGE_HEAD`）：
/// 绝不能放门——那份目标树可能正被写坏。记录转 `uncertain` 并写明原因，
/// 同时卡片不再被标成「合并中」。
#[test]
fn accepted_merge_with_unloaded_session_and_merge_head_turns_uncertain_with_reason() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    service.recover_merge_attempt_on_startup().unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    // 主仓库停在一场没做完的合并里。
    std::fs::write(project.join(".git/MERGE_HEAD"), b"deadbeef\n").unwrap();

    service
        .driver_step(
            &[facts("thread-1", false, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();

    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the record blocks rather than disappears");
    assert_eq!(
        record.phase,
        crate::merge_attempt::MergePhase::Uncertain,
        "an in-progress git state must not release the gate"
    );
    assert!(
        record
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("MERGE_HEAD")),
        "the reason must name what blocked it: {:?}",
        record.reason
    );

    let listing = service.list();
    assert_eq!(listing["merge_attempt"]["phase"], "uncertain");
    assert!(
        listing["merge_attempt"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("MERGE_HEAD")),
        "the reason must reach the UI: {}",
        listing["merge_attempt"]
    );
    let card = listing["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == "card-1")
        .cloned()
        .unwrap();
    assert_eq!(
        card["merging"], false,
        "an uncertain attempt is not a running merge; it must not show 合并中"
    );
}

/// 启动时遇到 `Pending` 残留，但卡片已收尾、主仓库干净：直接清掉记录与
/// holder，不必阻塞，也不必让人手动确认。
#[test]
fn startup_pending_with_settled_card_and_clean_repo_auto_clears() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Pending,
        ),
    )
    .unwrap();
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();

    let outcome = service.recover_merge_attempt_on_startup().unwrap();
    assert_eq!(outcome, None, "a settled card on a clean repo needs no one");
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir).unwrap(),
        None
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir).unwrap(),
        None,
        "the orphan holder must be cleared with the record"
    );
}

/// 启动时遇到 `Pending` 残留，但没有任何证据表明那轮合并结束了：
/// 卡片还在跑，或主仓库有 `index.lock`。两种都必须降级为 `Uncertain`
/// 并写明具体原因，绝不自动删记录。
#[test]
fn startup_pending_with_running_card_or_index_lock_turns_uncertain_with_reason() {
    // A) 卡片还在跑。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    // 夹具给的是 `awaiting_merge`（属收尾态）；这里要的是一张还在跑的卡。
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Pending,
        ),
    )
    .unwrap();
    let reason = service
        .recover_merge_attempt_on_startup()
        .unwrap()
        .expect("a running card cannot be settled automatically");
    assert!(reason.contains("Running"), "{reason}");
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the record stays as evidence");
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Uncertain);
    assert_eq!(record.reason.as_deref(), Some(reason.as_str()));

    // B) 卡片已收尾，但主仓库正在写索引。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Pending,
        ),
    )
    .unwrap();
    std::fs::write(project.join(".git/index.lock"), b"").unwrap();
    let reason = service
        .recover_merge_attempt_on_startup()
        .unwrap()
        .expect("an in-progress git state cannot be settled automatically");
    assert!(reason.contains("index.lock"), "{reason}");
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .expect("the record stays as evidence")
            .phase,
        crate::merge_attempt::MergePhase::Uncertain
    );
}

/// 一条已经 `uncertain` 的记录 + 卡片已收尾 + 主仓库干净：在线恢复必须
/// 一次性清掉记录与 holder、并把 daemon 内存里的 gate 也放掉。
#[test]
fn merge_recover_clears_uncertain_for_settled_card_and_releases_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &uncertain_attempt(&service, "card-1", "act-old"),
    )
    .unwrap();
    let _held = crate::merge_lock::acquire(&service.state_dir);

    let outcome = service.merge_recover("card-1", "act-old", None).unwrap();
    assert_eq!(outcome.card_id, "card-1");
    assert_eq!(outcome.action_id, "act-old");
    assert_eq!(outcome.card_state, Some(CardState::Done));
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir).unwrap(),
        None
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir).unwrap(),
        None,
        "the recovery must clear the gate holder"
    );
}

/// 卡片仍 `Running` 时不能替它决定结局：不传 `target_state` 必须拒绝；
/// 传了就在同一笔事务里更新卡片状态并解锁。
#[test]
fn merge_recover_rejects_running_card_without_target_state_and_updates_when_provided() {
    for (target, expected) in [
        (CardState::Done, CardState::Done),
        (CardState::NeedsYou, CardState::NeedsYou),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, _source) = service_with_merge_bound_card(&project);
        service
            .set_state("card-1", CardState::Running, None)
            .unwrap();
        crate::merge_attempt::save(
            &service.state_dir,
            &uncertain_attempt(&service, "card-1", "act-old"),
        )
        .unwrap();

        let error = service
            .merge_recover("card-1", "act-old", None)
            .expect_err("a running card needs an explicit outcome");
        assert!(error.contains("running"), "{error}");
        assert!(
            error.contains("done") && error.contains("needs_you"),
            "the message must name both choices: {error}"
        );
        assert!(
            crate::merge_attempt::read(&service.state_dir)
                .unwrap()
                .is_some(),
            "a rejected recovery must leave the record alone"
        );

        let outcome = service
            .merge_recover("card-1", "act-old", Some(target))
            .unwrap();
        assert_eq!(outcome.card_state, Some(expected));
        assert_eq!(
            state_of(&service, "card-1"),
            match expected {
                CardState::Done => "done",
                CardState::NeedsYou => "needs_you",
                other => panic!("unexpected target {other:?}"),
            }
        );
        assert_eq!(
            crate::merge_attempt::read(&service.state_dir).unwrap(),
            None
        );
    }
}

/// 三种都必须拒绝，且都不能动记录：仍在进行中（`Accepted` / `Pending`）、
/// `action_id` 对不上、主仓库有未完成的 git 事务。
#[test]
fn merge_recover_rejects_accepted_pending_mismatched_action_and_dirty_git() {
    // A) 一次仍在进行的合并（`Accepted`）不许被打断。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    let error = service
        .merge_recover("card-1", "act-old", None)
        .expect_err("an accepted merge must not be force-recovered");
    assert!(error.to_lowercase().contains("accepted"), "{error}");
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );

    // B) `Pending` 同理。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Pending,
        ),
    )
    .unwrap();
    let error = service
        .merge_recover("card-1", "act-old", None)
        .expect_err("a pending merge must not be force-recovered");
    assert!(error.to_lowercase().contains("pending"), "{error}");
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );

    // C) `action_id` 对不上：那是别人的账，不许清。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &uncertain_attempt(&service, "card-1", "act-old"),
    )
    .unwrap();
    let error = service
        .merge_recover("card-1", "act-new", None)
        .expect_err("a mismatched action id must be refused");
    assert!(error.contains("act-old"), "{error}");
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );

    // D) 主仓库停在未完成的合并里：先让人把 git 收干净。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &uncertain_attempt(&service, "card-1", "act-old"),
    )
    .unwrap();
    std::fs::write(project.join(".git/MERGE_HEAD"), b"deadbeef\n").unwrap();
    let error = service
        .merge_recover("card-1", "act-old", None)
        .expect_err("an unfinished git transaction must block recovery");
    assert!(error.contains("MERGE_HEAD"), "{error}");
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );

    // E) `target_state` 只接受 done / needs_you。
    let error = service
        .merge_recover("card-1", "act-old", Some(CardState::AwaitingMerge))
        .expect_err("only done / needs_you are valid recovery targets");
    assert!(
        error.contains("done") && error.contains("needs_you"),
        "{error}"
    );
}

#[test]
fn merge_recovery_blocks_on_an_old_holder_without_a_record() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    // 旧版:只有 holder,没有 journal。pid 已经死了也不算"工具停了"。
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    let reason = service.recover_merge_attempt_on_startup().unwrap();
    assert!(
        reason
            .as_deref()
            .is_some_and(|reason| reason.contains("holder")),
        "an orphaned holder must block, not be assumed harmless: {reason:?}"
    );
}

#[test]
fn merge_recovery_blocks_on_a_corrupt_record_instead_of_dropping_it() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    std::fs::write(service.state_dir.join("merge.attempt.json"), b"{").unwrap();
    assert!(service.recover_merge_attempt_on_startup().is_err());
    assert!(service.recover_merge_attempt_on_startup().is_err());
    assert_eq!(
        std::fs::read(service.state_dir.join("merge.attempt.json")).unwrap(),
        b"{",
        "a corrupt record is never silently discarded"
    );
}

#[test]
fn merge_recovery_refuses_without_acknowledging_a_stop() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Uncertain,
        ),
    )
    .unwrap();
    let outcome =
        crate::merge_attempt::recover_offline(&service.state_dir, "card-1", "act-old", false);
    assert!(
        outcome.is_err(),
        "recovery needs an explicit stop confirmation"
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );
}

#[test]
fn merge_recovery_requires_the_exact_action_and_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Uncertain,
        ),
    )
    .unwrap();
    assert!(
        crate::merge_attempt::recover_offline(&service.state_dir, "card-1", "act-other", true)
            .is_err(),
        "a near-miss action id must not clear the record"
    );
    assert!(
        crate::merge_attempt::recover_offline(&service.state_dir, "card-9", "act-old", true)
            .is_err(),
        "the wrong card must not clear the record"
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );
}

#[test]
fn merge_recovery_refuses_while_the_card_is_still_running() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .unwrap()
        .action_id;
    assert_eq!(state_of(&service, "card-1"), "running");
    let outcome =
        crate::merge_attempt::recover_offline(&service.state_dir, "card-1", &action_id, true);
    assert!(
        outcome.is_err(),
        "the outcome must be decided before the record is cleared"
    );
}

#[test]
fn merge_recovery_clears_an_unknown_card_after_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    // 卡被 purge 了:记录独立于卡片,所以还在;人核对过就能清。
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-gone",
            "act-old",
            crate::merge_attempt::MergePhase::Uncertain,
        ),
    )
    .unwrap();
    crate::merge_attempt::recover_offline(&service.state_dir, "card-gone", "act-old", true)
        .unwrap();
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none()
    );
    assert!(crate::merge_lock::read_holder(&service.state_dir).is_none());
}

#[test]
fn merge_recovery_refuses_while_the_daemon_still_holds_the_instance_lock() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Uncertain,
        ),
    )
    .unwrap();
    let daemon = crate::single_instance::acquire(&service.state_dir).expect("daemon lock");
    let outcome =
        crate::merge_attempt::recover_offline(&service.state_dir, "card-1", "act-old", true);
    assert!(
        outcome.is_err(),
        "recovering under a live daemon would race it"
    );
    drop(daemon);
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );
}

#[test]
fn merge_recovery_leaves_a_pending_record_for_the_daemon_to_settle() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .unwrap()
        .action_id;
    // 普通 merge-finish 不能清掉一条还没结算的记录。
    assert_eq!(
        service.merge_finish("card-1").unwrap(),
        MergeFinish::Waiting
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some()
    );
    // 另一张卡调用它:零副作用。
    assert_eq!(
        service.merge_finish("card-2").unwrap(),
        MergeFinish::Waiting
    );
    assert!(crate::merge_lock::read_holder(&service.state_dir).is_some());
    let _ = action_id;
}

#[test]
fn merge_recovery_lists_the_blocking_record_even_without_the_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for(
            "card-gone",
            "act-old",
            crate::merge_attempt::MergePhase::Uncertain,
        ),
    )
    .unwrap();
    let listed = service.list();
    assert_eq!(listed["merge_attempt"]["card_id"], "card-gone");
    assert_eq!(listed["merge_attempt"]["action_id"], "act-old");
    assert_eq!(listed["merge_attempt"]["phase"], "uncertain");
}

#[test]
fn merge_recovery_reports_a_corrupt_record_through_list() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    std::fs::write(service.state_dir.join("merge.attempt.json"), b"{").unwrap();
    let listed = service.list();
    assert!(
        listed["merge_blocked_reason"]
            .as_str()
            .is_some_and(|r| r.contains("corrupt")),
        "{listed:?}"
    );
}

// Task 6 的纯判据:五条缺一条就不该放。
#[test]
fn merge_recovery_release_predicate_needs_every_condition() {
    use crate::merge_attempt::MergePhase;
    let idle = ThreadFacts {
        thread_id: "t".into(),
        idle: true,
        alive: true,
    };
    let busy = ThreadFacts {
        thread_id: "t".into(),
        idle: false,
        alive: true,
    };
    assert!(can_release_merge(
        &MergePhase::Accepted,
        false,
        Some(2),
        3,
        true,
        Some(&idle)
    ));
    // pending 结果未回
    assert!(!can_release_merge(
        &MergePhase::Accepted,
        true,
        Some(2),
        3,
        true,
        Some(&idle)
    ));
    // 同一拍:结果生效前带来的 idle 快照不能算
    assert!(!can_release_merge(
        &MergePhase::Accepted,
        false,
        Some(3),
        3,
        true,
        Some(&idle)
    ));
    // 卡还在 running / 绑定变了
    assert!(!can_release_merge(
        &MergePhase::Accepted,
        false,
        Some(2),
        3,
        false,
        Some(&idle)
    ));
    // 会话还忙
    assert!(!can_release_merge(
        &MergePhase::Accepted,
        false,
        Some(2),
        3,
        true,
        Some(&busy)
    ));
    // 缺观测
    assert!(!can_release_merge(
        &MergePhase::Accepted,
        false,
        Some(2),
        3,
        true,
        None
    ));
    // 还没受理
    assert!(!can_release_merge(
        &MergePhase::Pending,
        false,
        None,
        3,
        true,
        Some(&idle)
    ));
    // 已经不确定的地方不自动放
    assert!(!can_release_merge(
        &MergePhase::Uncertain,
        false,
        Some(2),
        3,
        true,
        Some(&idle)
    ));
}

// ---- Task 5.5:续跑派发的边界 ----

fn resume_action(service: &BoardService, threads: &[ThreadFacts]) -> Option<DriverAction> {
    service
        .driver_step(threads, &[], Some(0), &caps(&["resume_append"]))
        .unwrap()
}

fn resume_ok(action_id: &str) -> DriverResult {
    DriverResult {
        action_id: action_id.to_string(),
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    }
}

#[test]
fn merge_resume_skips_a_busy_head_and_starts_the_next_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.enqueue_card_for_test("card-2");
    // card-2 也有自己的开发树与 thread:忙的 card-1 不该挡住它。
    let id = CardId::new("card-2");
    let branch = format!("kanban/{}", crate::worktree::slugify(&id));
    let tree = crate::worktree::ensure_worktree(&project, &id, &branch).unwrap();
    persist::with_board(&service.state_dir, |board| {
        board.set_workdir(&id, tree).map_err(|e| e.to_string())?;
        board
            .set_thread_id(&id, "thread-2".to_string())
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .unwrap();
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-1").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    service.merge_request("card-2").unwrap();
    let action = resume_action(
        &service,
        &[
            facts("thread-1", false, true),
            facts("thread-2", true, true),
        ],
    )
    .expect("the next usable card must start");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-2"),
        "{action:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
}

#[test]
fn merge_resume_dispatches_cold_without_any_observation() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let expected_state_dir = service.state_dir.to_string_lossy().into_owned();
    service.merge_request("card-1").unwrap();
    // 缺观测:允许尝试,最终由宿主的 busy 判断兜底。
    let action = resume_action(&service, &[]).expect("a cold resume must be attempted");
    let DriverAction::ResumeAppend { thread_id, env, .. } = action else {
        panic!("expected ResumeAppend, got a different action");
    };
    assert_eq!(thread_id, "thread-1");
    // 续跑回合也带 state_dir:合并完成要写回 `done`,同样靠它定位主仓库看板。
    assert!(
        env.contains(&(
            "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
            expected_state_dir
        )),
        "{env:?}"
    );
}

#[test]
fn merge_resume_keeps_the_queue_and_explains_when_the_host_cannot_resume() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    // 旧宿主:零能力、零预算。仍然要把原因说清楚,且不派任何动作。
    let action = service
        .driver_step(&[facts("thread-1", true, true)], &[], None, &no_caps())
        .unwrap();
    assert!(action.is_none(), "{action:?}");
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    let detail = service.list()["cards"][0]["detail"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(detail.contains("resume_append"), "{detail}");
    assert!(crate::merge_lock::read_holder(&service.state_dir).is_none());
}

#[test]
fn merge_resume_never_launches_a_replacement_when_the_host_cannot_resume() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    for _ in 0..3 {
        let action = service
            .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &no_caps())
            .unwrap();
        assert!(action.is_none(), "no fallback to a new session: {action:?}");
    }
    assert_eq!(thread_of(&service, "card-1").as_deref(), Some("thread-1"));
}

#[test]
fn merge_resume_sends_the_card_to_you_when_the_binding_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    // 只写 thread、没有 workdir 的卡:绑定不全,不能猜一个目录去恢复。
    let (service, _source) = service_with_awaiting_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]);
    assert!(action.is_none(), "{action:?}");
    assert_eq!(state_of(&service, "card-1"), "needs_you");
    assert!(crate::merge_lock::read_holder(&service.state_dir).is_none());
}

#[test]
fn merge_resume_reuses_an_existing_lease_instead_of_taking_a_second() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    peak_of(&service, 1);
    service.merge_request("card-1").unwrap();
    // 峰值 1,这张卡自己的会话手握着那一份名额。
    //
    // 这一拍**完全不报告** `thread-1`（传空事实 + 空结果）:观测里没有它的
    // 记录，`reconcile_leases` 走「缺证据」的保守分支（卡不是终态就继续占），
    // 手动记的那份租约因此活到 `promote_merge_queue` 看见它。
    //
    // 为什么不用 `facts("thread-1", true, true)`：那是 `idle: true`，本拍开头
    // 新增的 `reconcile_leases` 会先把这份租约放掉，`already_leased` 变成
    // false，测试就退化成「重新领一份」而不是它名字说的「复用已有的一份」。
    // 也不能用 `idle: false`：`merge_binding` 把「活着且不空闲」判为会话正忙，
    // 这一拍直接 `Skip` 合并，同样测不到复用。
    //
    // 先取租约再进锁:同一个表达式里锁两次就是自锁。
    let leases_dir = service.leases_dir.clone().unwrap();
    let own_lease = crate::lease::acquire_in(&leases_dir, 1).expect("the card's own lease");
    service
        .lock()
        .leases
        .insert(CardId::new("card-1"), own_lease);
    let action = resume_action(&service, &[]);
    assert!(
        action.is_some(),
        "an already-leased card must still merge: {action:?}"
    );
    // 复用而不是重领:峰值 1,手动那份已经占满,所以实现一旦退化成"每次都
    // 领新名额",`acquire_in` 拿不到名额、这张卡被跳过,先在上面
    // `action.is_some()` 处失败;下面两条再钉住"那份名额还在、还归 card-1",
    // 挡住"悄悄换掉/多领一份"的退化。
    let inner = service.lock();
    assert_eq!(inner.leases.len(), 1, "复用已有名额:不得再领第二份");
    assert!(
        inner.leases.contains_key(&CardId::new("card-1")),
        "复用后那份名额必须仍归 card-1"
    );
}

#[test]
fn merge_resume_writes_the_attempt_before_it_reports_running() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("expected a resume, got {action:?}");
    };
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt must be on disk before the action is handed out");
    assert_eq!(record.action_id, *action_id);
    assert_eq!(record.card_id, "card-1");
    assert_eq!(record.thread_id.as_deref(), Some("thread-1"));
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Pending);
    assert_eq!(state_of(&service, "card-1"), "running");
}

/// 顺序的**可观测**证明:安全记录写不下去时,卡绝不能已经变成 `Running`。
///
/// 把 `merge.attempt.json` 占成一个目录,`save` 的 rename 必然失败。若实现
/// 先落 `Running`,这里就会看到一张「在跑但没有记录」的卡——正是 spec §8.1
/// 禁止的中间态:重启后没人知道有合并可能已经在飞。
#[test]
fn merge_resume_does_not_report_running_when_the_attempt_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    // 目录占位:create/rename 都会失败。
    std::fs::create_dir_all(
        service
            .state_dir
            .join(crate::merge_attempt::ATTEMPT_FILE)
            .with_extension("json.tmp"),
    )
    .unwrap();

    assert!(
        resume_action(&service, &[facts("thread-1", true, true)]).is_none(),
        "without a durable attempt no action may be handed out"
    );
    assert_eq!(
        state_of(&service, "card-1"),
        "merge_queued",
        "a card must not look running when its safety record never landed"
    );
    assert!(
        matches!(crate::merge_attempt::read(&service.state_dir), Ok(None)),
        "no record may be left behind when the write failed before delivery"
    );
}

#[test]
fn merge_resume_keeps_the_original_queue_time_when_the_session_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let queued_at = service.list()["cards"][0]["merge_queued_at"].clone();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("{action:?}");
    };
    let busy = DriverResult {
        action_id: action_id.clone(),
        ok: false,
        thread_id: None,
        error: Some("the session is busy".to_string()),
        error_code: Some("busy".to_string()),
    };
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[busy],
            Some(1),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    assert_eq!(
        service.list()["cards"][0]["merge_queued_at"],
        queued_at,
        "requeueing must keep the original position"
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none(),
        "a provably undelivered merge must not keep the gate"
    );
    assert!(crate::merge_lock::read_holder(&service.state_dir).is_none());
}

#[test]
fn merge_resume_does_not_overwrite_a_state_the_model_already_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("{action:?}");
    };
    // 用户在宿主的 busy 回报之前就把它标成了 done。
    service.set_state("card-1", CardState::Done, None).unwrap();
    let busy = DriverResult {
        action_id: action_id.clone(),
        ok: false,
        thread_id: None,
        error: Some("busy".to_string()),
        error_code: Some("busy".to_string()),
    };
    service
        .driver_step(&[], &[busy], Some(0), &caps(&["resume_append"]))
        .unwrap();
    assert_eq!(
        state_of(&service, "card-1"),
        "done",
        "the user's verdict wins"
    );
}

#[test]
fn merge_resume_success_does_not_write_the_card_state() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("{action:?}");
    };
    service.set_state("card-1", CardState::Done, None).unwrap();
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[resume_ok(action_id.as_str())],
            Some(1),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "done");
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .unwrap();
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Accepted);
    assert_eq!(
        record.thread_id.as_deref(),
        Some("thread-1"),
        "an accepted merge keeps the card's original session"
    );
    assert_eq!(thread_of(&service, "card-1").as_deref(), Some("thread-1"));
}

#[test]
fn merge_resume_treats_an_unknown_failure_code_as_uncertain() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("{action:?}");
    };
    let unknown = DriverResult {
        action_id: action_id.clone(),
        ok: false,
        thread_id: None,
        error: Some("something odd".to_string()),
        error_code: None,
    };
    service
        .driver_step(&[], &[unknown], Some(0), &caps(&["resume_append"]))
        .unwrap();
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("an unclassified failure must keep the safety gate");
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Uncertain);
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_some(),
        "an uncertain merge must keep the gate"
    );
}

#[test]
fn merge_resume_sends_the_card_to_you_when_the_session_cannot_be_found() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("{action:?}");
    };
    let missing = DriverResult {
        action_id: action_id.clone(),
        ok: false,
        thread_id: None,
        error: Some("no such thread".to_string()),
        error_code: Some("thread_not_found".to_string()),
    };
    service
        .driver_step(&[], &[missing], Some(0), &caps(&["resume_append"]))
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "needs_you");
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none(),
        "a binding that cannot come back must not leave a gate behind"
    );
    assert!(crate::merge_lock::read_holder(&service.state_dir).is_none());
}

#[test]
fn merge_resume_ignores_a_result_that_does_not_match_the_attempt_on_record() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("{action:?}");
    };
    // 一份指向别处的"成功"回报:错 thread id 不能把绑定写坏。
    let wrong_thread = DriverResult {
        action_id: action_id.clone(),
        ok: true,
        thread_id: Some("thread-999".to_string()),
        error: None,
        error_code: None,
    };
    service
        .driver_step(&[], &[wrong_thread], Some(0), &caps(&["resume_append"]))
        .unwrap();
    assert_eq!(thread_of(&service, "card-1").as_deref(), Some("thread-1"));
    let record = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .unwrap();
    assert_eq!(record.phase, crate::merge_attempt::MergePhase::Uncertain);
}

#[test]
fn merge_resume_does_not_settle_a_late_result_for_an_older_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("{action:?}");
    };
    // 先让 busy 把它干净退队(本次安全记录已 CAS 清掉)。
    let busy = DriverResult {
        action_id: action_id.clone(),
        ok: false,
        thread_id: None,
        error: Some("busy".to_string()),
        error_code: Some("busy".to_string()),
    };
    service
        .driver_step(&[], &[busy], Some(0), &caps(&["resume_append"]))
        .unwrap();
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none()
    );
    // 同一份结果重投一遍:没有 pending 认领它,它绝不能把那次已经结算的
    // 动作重新变成"已受理"。卡退队后确实可以被下一次派发重新拿下,所以
    // 这里只断言"没有为旧动作伪造出 Accepted"。
    service
        .driver_step(
            &[],
            &[resume_ok(action_id.as_str())],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    if let Some(record) = crate::merge_attempt::read(&service.state_dir).unwrap() {
        assert_ne!(
            record.action_id.as_str(),
            action_id.as_str(),
            "a late result must not revive the settled attempt"
        );
        assert_eq!(
            record.phase,
            crate::merge_attempt::MergePhase::Pending,
            "a new attempt can only start from pending"
        );
    }
}

#[test]
fn merge_resume_does_not_dispatch_while_an_attempt_is_still_unsettled() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    // 记录已在盘上:哪怕卡片回到队列,也不能再派一个合并。
    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-1").unwrap();
    let again = resume_action(&service, &[facts("thread-1", true, true)]);
    assert!(
        again.is_none(),
        "a project with an unsettled attempt must not start another merge: {again:?}"
    );
}

/// P7:模型早早写了 `done`,但会话还在跑那个合并回合——名额不能放手。
/// 只有"结果之后的**新**一拍里,匹配的 thread 明确 alive 且 idle"才证明它停了。
#[test]
fn merge_resume_done_while_busy_keeps_the_project_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("a merge turn")
        .to_json();
    let result = DriverResult {
        action_id: action["action_id"].as_str().unwrap().to_string(),
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    };
    // 模型先写 done,同一拍里回报到达,而观测说会话仍然忙。
    service.set_state("card-1", CardState::Done, None).unwrap();
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[result],
            Some(1),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        crate::merge_lock::acquire(&service.state_dir).is_none(),
        "a merge still running must keep the project gate"
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some(),
        "and its safety record"
    );
    // 下一拍:会话明确 idle → 记录与门一起归还。
    service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none(),
        "an idle, finished card releases the safety record"
    );
    assert!(
        crate::merge_lock::acquire(&service.state_dir).is_some(),
        "and the project gate becomes acquirable again"
    );
}

#[test]
fn merge_resume_standalone_merge_cards_still_launch() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let expected_state_dir = service.state_dir.to_string_lossy().into_owned();
    git_run(&project, &["branch", "feat/manual"]);
    // 独立合并卡就是 `add-merge` 投递的那种:没有实现计划,本来就没有
    // "原会话"可回,所以它必须继续走 `Launch`（spec §6.8）。
    crate::dispatch::dispatch_with_service(
        &service,
        &service.state_dir,
        None,
        "enqueue_merge",
        &json!({ "source": "feat/manual" }),
    )
    .unwrap();
    service.consume_inbox(chrono::Local::now());
    let delivered = service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["kind"] == "merge")
        .and_then(|card| card["id"].as_str().map(str::to_string))
        .expect("the merge card was delivered");
    let action = resume_action(&service, &[]).expect("a standalone merge launches");
    let DriverAction::Launch { card_id, env, .. } = action else {
        panic!("a standalone merge must use Launch");
    };
    assert_eq!(card_id, delivered);
    // 独立合并卡的 Launch 也带 state_dir:合并收尾写 `done` 靠它定位看板。
    assert!(
        env.contains(&(
            "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
            expected_state_dir
        )),
        "{env:?}"
    );
}

/// 排一张独立合并卡（`add-merge` 那种）并经真实通路把它派出去，返回
/// `(card_id, action_id)`。
fn dispatch_standalone_merge_for_test(
    service: &BoardService,
    project: &std::path::Path,
    source: &str,
) -> (String, String) {
    git_run(project, &["branch", source]);
    crate::dispatch::dispatch_with_service(
        service,
        &service.state_dir,
        None,
        "enqueue_merge",
        &json!({ "source": source }),
    )
    .unwrap();
    service.consume_inbox(chrono::Local::now());
    let action = resume_action(service, &[]).expect("a standalone merge launches");
    let DriverAction::Launch {
        action_id, card_id, ..
    } = action
    else {
        panic!("a standalone merge must use Launch");
    };
    (card_id, action_id)
}

fn launch_result(action_id: &str, ok: bool, thread_id: Option<&str>) -> DriverResult {
    DriverResult {
        action_id: action_id.to_string(),
        ok,
        thread_id: thread_id.map(str::to_string),
        error: if ok {
            None
        } else {
            Some("launch failed".to_string())
        },
        error_code: None,
    }
}

/// 独立合并卡的成功回报必须把安全记录从 `Pending` 升到 `Accepted` 并回填
/// `thread_id`；随后卡片收尾 + 会话 `alive && idle` 就能自动放门。
///
/// 旧实现只写 `card_id → thread_id`，记录永远停在 `Pending`，而 `Pending`
/// 在放门判据里是**不会**被释放的——那张独立合并卡的合并门于是永远开不了局。
#[test]
fn standalone_merge_launch_ok_promotes_attempt_to_accepted_and_releases_on_idle() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let (card_id, action_id) =
        dispatch_standalone_merge_for_test(&service, &project, "feat/manual");

    // 派发那一刻记录是 `Pending`，还没有 thread。
    let pending = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("dispatching records the attempt");
    assert_eq!(pending.phase, crate::merge_attempt::MergePhase::Pending);
    assert_eq!(pending.action_id, action_id);
    assert_eq!(pending.thread_id, None);

    // 宿主回报成功 + 新会话 id。
    service
        .driver_step(
            &[facts("thread-m1", false, true)],
            &[launch_result(&action_id, true, Some("thread-m1"))],
            None,
            &no_caps(),
        )
        .unwrap();
    let accepted = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt stays on record");
    assert_eq!(accepted.phase, crate::merge_attempt::MergePhase::Accepted);
    assert_eq!(accepted.thread_id.as_deref(), Some("thread-m1"));
    assert_eq!(thread_of(&service, &card_id).as_deref(), Some("thread-m1"));
    assert!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_some(),
        "the gate is still held while the merge turn runs"
    );

    // 卡片收尾、会话空闲 → 自动放门。
    service.set_state(&card_id, CardState::Done, None).unwrap();
    service
        .driver_step(&[facts("thread-m1", true, true)], &[], None, &no_caps())
        .unwrap();
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none(),
        "a settled standalone merge must clear its attempt"
    );
    assert!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_none(),
        "a settled standalone merge must hand the gate back"
    );
}

/// 独立合并卡的启动失败回报必须把安全记录、holder、gate 与租约一起还回去。
///
/// 旧实现调的是 `merge_finish`，而记录还在时它只会返回 `Waiting`——名额于是
/// 永久卡在本进程手里，本项目再也不能合并。
#[test]
fn standalone_merge_launch_failure_clears_attempt_and_releases_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let (_card_id, action_id) =
        dispatch_standalone_merge_for_test(&service, &project, "feat/manual");
    assert!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_some()
    );

    service
        .driver_step(
            &[],
            &[launch_result(&action_id, false, None)],
            None,
            &no_caps(),
        )
        .unwrap();

    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none(),
        "a failed launch must not leave a safety record behind"
    );
    assert!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_none(),
        "a failed launch must clear its holder record"
    );
    assert!(
        wait_until(|| matches!(
            crate::merge_lock::acquire_with_holder(&service.state_dir, "other"),
            Ok(crate::merge_lock::MergeAttempt::Granted(_))
        )),
        "a failed launch must hand the gate back for the next merge"
    );
}

/// 盘上记录对不上的成功回报必须整条忽略：连 `card → thread` 映射都不能写。
///
/// 记录被外部清掉（人工恢复、另一个进程收尾）之后再到的旧回报，若仍然写
/// `set_thread_id`，就等于把一张卡的 thread 记到一次已经不存在的动作上；
/// 之后任何按 thread 归属的判断都会认错人。
#[test]
fn standalone_merge_launch_ok_ignores_a_result_without_a_matching_record() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let (card_id, action_id) =
        dispatch_standalone_merge_for_test(&service, &project, "feat/manual");
    // 外部把记录抹掉：这一回报从此没有归属。
    std::fs::remove_file(service.state_dir.join("merge.attempt.json")).unwrap();

    service
        .driver_step(
            &[],
            &[launch_result(&action_id, true, Some("thread-stale"))],
            None,
            &no_caps(),
        )
        .unwrap();

    assert_eq!(
        thread_of(&service, &card_id),
        None,
        "a stale ok must not attach a thread to the card"
    );
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none(),
        "an unowned ok must not resurrect a safety record"
    );
}

/// 记录已经被抹掉时到达的失败回报，仍然必须把名额还回去。
///
/// 没有这一步兜底，`merge_gate` 会永久卡在本进程手里：记录是 `merge_finish`
/// 唯一的「还要等」依据，记录不在时它本来就该放门。
#[test]
fn standalone_merge_launch_failure_still_releases_the_gate_without_a_record() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let (_card_id, action_id) =
        dispatch_standalone_merge_for_test(&service, &project, "feat/manual");
    std::fs::remove_file(service.state_dir.join("merge.attempt.json")).unwrap();

    service
        .driver_step(
            &[],
            &[launch_result(&action_id, false, None)],
            None,
            &no_caps(),
        )
        .unwrap();

    assert!(
        wait_until(|| matches!(
            crate::merge_lock::acquire_with_holder(&service.state_dir, "other"),
            Ok(crate::merge_lock::MergeAttempt::Granted(_))
        )),
        "a failed launch must hand the gate back even when its record is gone"
    );
}

#[test]
fn only_one_merge_starts_per_tick() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.enqueue_card_for_test("card-2");
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-1").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    service.merge_request("card-2").unwrap();
    assert_eq!(
        service.merge_request("card-2").unwrap(),
        MergeRequest::Queued { position: 1 }
    );
    let _ = service
        .driver_step(&[], &[], None, &caps(&["resume_append"]))
        .unwrap()
        .expect("first merge");
    assert_eq!(state_of(&service, "card-2"), "merge_queued");
    assert_eq!(state_of(&service, "card-1"), "running");
}

#[test]
fn a_held_gate_leaves_the_queue_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    service.merge_request("card-1").unwrap();
    let gate = crate::merge_lock::acquire_with_holder(&service.state_dir, "someone-else");
    assert!(matches!(
        gate,
        Ok(crate::merge_lock::MergeAttempt::Granted(_))
    ));
    assert!(
        service
            .driver_step(&[], &[], None, &no_caps())
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    drop(gate);
}

/// 合并回合开在**新会话**里，所以旧会话忙不忙都不影响：一张排着队的卡
/// 不该因为「它原来的会话还在跑」而被无限期压住。
#[test]
/// 原会话正忙时**不占门、不改时间**:它的候选地位让给后面那几张,
/// 最终由宿主的 busy 判断兜底（spec §6.2）。旧行为是"忙就另起一个会话",
/// 那正是这次要修掉的上下文断层。
fn a_busy_original_session_does_not_take_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let action = service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[],
            None,
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        action.is_none(),
        "a busy session is not interrupted: {action:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_none(),
        "a skipped candidate must not hold the project gate"
    );
    assert!(
        service.list()["cards"][0]["merge_queued_at"].is_string(),
        "skipping must not rewrite the original queue time"
    );
}

#[test]
fn merge_cancel_returns_a_queued_card_to_awaiting_merge() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    service.merge_request("card-1").unwrap();
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    service.merge_cancel("card-1").unwrap();
    assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
    let card = service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == "card-1")
        .cloned()
        .unwrap();
    assert!(
        card["merge_queued_at"].is_null(),
        "the timestamp must be cleared too"
    );
}

/// 已经开跑的合并不能再退：那会与一个正在跑的回合打架（spec §4.2）。
#[test]
fn merge_cancel_refuses_a_card_that_is_already_running_the_merge() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    service.merge_request("card-1").unwrap();
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    let error = service.merge_cancel("card-1").unwrap_err();
    assert!(error.contains("merge_queued"), "{error}");
}

#[test]
fn merge_request_rejects_an_unknown_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    assert!(matches!(
        service.merge_request("nope").unwrap(),
        MergeRequest::Denied(_)
    ));
}

#[test]
fn a_write_through_with_board_is_visible_to_the_service_list() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut board = yi_agent_kanban_core::board::Board::new();
    let id = yi_agent_kanban_core::card::CardId::new("c1");
    board.enqueue(
        id.clone(),
        "c.spec.md".into(),
        "c.plan.md".into(),
        chrono::Local::now(),
    );
    crate::persist::save_board(&state_dir.join("board.json"), &board).unwrap();
    // `home` 必须隔离：传 `None` 会落到真实的全局租约池，与同机
    // 其它 cargo 测试抢同一批 slot，结果随并行度时过时不过。
    let service = BoardService::new(
        state_dir.clone(),
        dir.path().to_path_buf(),
        Some(dir.path().join("home")),
    );
    // 先建好 service（其内不再缓存看板），再由「外部写者」经 with_board 改盘。
    crate::persist::with_board(&state_dir, |board| {
        board
            .transition(&id, yi_agent_kanban_core::card::CardState::Running)
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        service.list()["cards"][0]["state"],
        "running",
        "service 必须读到外部写入，而不是启动时的内存快照"
    );
}

/// 队列里两张 `queued` 卡：`driver_step` 只交出 `order` 最小的那张 launch，
/// 且至多一个动作（spec D1）。
#[test]
fn driver_step_launches_the_head_of_the_queue_when_a_slot_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");

    let DriverAction::Launch {
        card_id,
        workdir,
        objective,
        ..
    } = service
        .driver_step(&[], &[], None, &no_caps())
        .unwrap()
        .expect("a launch")
    else {
        panic!("expected a launch");
    };
    assert_eq!(card_id, "card-1", "队首（order 最小）先走");
    assert!(workdir.join(".git").exists(), "worktree 由插件建好");
    // objective 由插件给出，措辞是契约（宿主不再复刻）。
    assert!(objective.contains("a.plan.md"), "{objective}");
    assert!(objective.contains("a.spec.md"), "{objective}");
    assert!(objective.contains("Never merge yourself"), "{objective}");
    assert_eq!(
        state_of(&service, "card-1"),
        "running",
        "认领即进入 running（launching 这个中间态已删）"
    );
    assert_eq!(state_of(&service, "card-2"), "queued", "一拍只走一张");
}

/// 开关**关掉**时：一拍不派活，但仍然照常观测与落账。
///
/// 这是用户要求的核心行为——「开关关闭只观察不派发」。两条都要钉住：
/// ① 没有动作；② 回报不被丢弃（否则宿主会每拍重发同一批）。
///
/// 关闭走全局偏好层（`<home>/.yi-agent/preferences.json`）：看板已转正，
/// 不再有宿主 `flags.json` 这一层。
#[test]
fn a_closed_switch_stops_dispatch_but_still_records_the_tick() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    // 在隔离的全局层写 false，显式暂停推进。
    std::fs::write(
        dir.path().join("home/.yi-agent/preferences.json"),
        r#"{"superpowers_kanban":false}"#,
    )
    .unwrap();

    let action = service.driver_step(&[], &[], None, &no_caps()).unwrap();
    assert!(action.is_none(), "关掉的开关必须一拍都不派");
    assert_eq!(
        state_of(&service, "card-1"),
        "queued",
        "卡片必须留在队里，不能被认领"
    );
    // 观测与序号照常推进：这一拍确实被处理了，只是没有调度。
    assert_eq!(
        service.lock().driver_tick_seq,
        1,
        "关掉开关也要推进 tick 序号，否则排障时看不出'这一拍到底跑没跑'"
    );
}

/// 默认（两层偏好都没写）就必须派出同一张卡——与上一条构成对照，证明
/// "关掉不派"不是因为别的什么原因（比如依赖缺失或名额不足）导致的假象，
/// 同时钉住「默认开启」这条转正后的新契约。
#[test]
fn the_default_switch_dispatches_the_same_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");

    let action = service.driver_step(&[], &[], None, &no_caps()).unwrap();
    assert!(action.is_some(), "两层都未设置时默认开启，必须能派出");
    assert_eq!(state_of(&service, "card-1"), "running");
}

/// 项目层显式关掉时，即使全局层显式开着也不派——项目层仍是
/// "这个项目干不干活"的更细闸门，且优先于默认开启与全局层。
#[test]
fn a_project_layer_off_wins_over_the_default_and_global_layer() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    // 全局层显式开（证明结论不是"全局缺失 → 默认开"带来的）。
    std::fs::write(
        dir.path().join("home/.yi-agent/preferences.json"),
        r#"{"superpowers_kanban":true}"#,
    )
    .unwrap();
    // 项目层显式关，必须压过全局层。
    std::fs::write(
        dir.path().join(".yi-agent/preferences.json"),
        r#"{"superpowers_kanban":false}"#,
    )
    .unwrap();

    assert!(
        service
            .driver_step(&[], &[], None, &no_caps())
            .unwrap()
            .is_none(),
        "项目层关着就不该派，即使全局层开着"
    );
}

/// launch 必须带上**归属**（会话所属项目根 + 卡片句柄），否则被驱动会话在
/// 侧栏不可见：宿主 `thread/listAll` 只在 `driver_project` 有值时才把会话折进
/// 项目组，而卡片 worktree 自己的目录组会被抑制——两头落空就彻底消失，桌面
/// 也就拿不到这条会话。宿主不认识看板，唯一同时知道「项目根」与「卡片 id」的
/// 就是插件（spec §5.5「由插件侧在 driver/next 的动作里填值」）。
#[test]
fn a_launch_action_carries_the_project_root_and_the_card_ref() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    let action = service
        .driver_step(&[], &[], None, &no_caps())
        .unwrap()
        .expect("a launch");
    let value = action.to_json();
    assert_eq!(value["kind"], "launch");
    assert_eq!(
        value["driver_project"],
        project.to_string_lossy().as_ref(),
        "launch 必须带上项目根，否则宿主折不进项目组、侧栏看不到这条会话"
    );
    assert_eq!(
        value["driver_ref"], "card-1",
        "launch 必须带上卡片句柄，桌面才会把它归进「看板会话」小节"
    );
}

/// 名额（复用 `next_launch` 的租约记账）：名额占满时不再交出 launch。
#[test]
fn driver_step_stops_launching_at_the_slot_limit() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    one_slot_only(&service);

    let action = service
        .driver_step(&[], &[], None, &no_caps())
        .unwrap()
        .expect("the head launches");
    assert!(matches!(action, DriverAction::Launch { ref card_id, .. } if card_id == "card-1"));
    // 第一张还持着名额（`Launching` 也占租约）→ 第二张不出。
    assert!(
        service
            .driver_step(&[], &[], None, &no_caps())
            .unwrap()
            .is_none(),
        "no slot -> no launch"
    );
    assert_eq!(state_of(&service, "card-2"), "queued");
}

/// 宿主说会话还忙、或这台会话压根不在宿主账上：都不下结论（宿主只报 `idle`）。
#[test]
fn driver_step_leaves_a_running_card_alone_while_its_session_is_not_idle() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    std::fs::write(claim.workdir.join("x.txt"), "x\n").unwrap();

    assert!(
        service
            .driver_step(&busy(&["thread-1"]), &[], None, &no_caps())
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "running", "还忙就不动它");
    // 宿主**完全没报**这台会话（重启后它不记得任何 thread）：状态照旧不动，
    // 展示降级为 unknown。旧宿主「这一拍没提」不是「它已经没了」的证据——
    // 那正是本次要根除的误报，所以不标 stale，也不声称加载过。
    assert!(
        service
            .driver_step(&[], &[], None, &no_caps())
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    let card = &service.list()["cards"][0];
    assert_eq!(card["stale"], false, "缺证据不等于会话已经不存在");
    assert_eq!(card["session_observation"], "unknown");
}

/// 一拍完整的「Launch → 回报」：绑定还没落盘时，观测旁路就已经记下了这个
/// 会话。
///
/// 顺序是安全性质：`related_thread_ids` 会把命中本进程待办的成功回报 ID
/// 纳入本拍范围，而保存发生在消费之前，所以同一拍的 `list` 就看得到
/// `loaded`。反过来（先消费再保存），这里会看到 `unknown`。
#[test]
fn kanban_observation_observes_a_launch_before_the_binding_lands() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    // 手写一条待办，模拟 `driver_step` 刚刚交出这个 launch。
    service.remember_pending(
        "act-1",
        &yi_agent_kanban_core::card::CardId::new(claim.card_id.clone()),
        PendingKind::Launch,
    );
    let result = DriverResult {
        action_id: "act-1".to_string(),
        ok: true,
        thread_id: Some("thread-9".to_string()),
        error: None,
        error_code: None,
    };
    service
        .driver_step_with_loaded(
            &loaded_input(&["thread-9"]),
            std::slice::from_ref(&result),
            Some(1),
            &no_caps(),
        )
        .unwrap();
    assert_eq!(thread_of(&service, "card-1").as_deref(), Some("thread-9"));
    assert_eq!(
        service.list()["cards"][0]["session_observation"],
        "loaded",
        "绑定落盘前就该被观测到"
    );

    // 同一批回报再来一次：待办已摘除，不得重新生效，也不得写旁路。
    let before = std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap();
    service
        .driver_step_with_loaded(&loaded_input(&[]), &[result], Some(1), &no_caps())
        .unwrap();
    let after = std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap();
    assert_ne!(before, after, "本拍的完整快照仍然会推进观测时间");
    assert_eq!(
        service.list()["cards"][0]["session_observation"],
        "not_loaded",
        "重复回报不再把 ID 带进本拍范围"
    );
}

/// 陌生 `action_id` 带回的会话不进旁路：宿主手里可能有别的项目的动作 id，
/// 照单全收就把无关会话写进了本项目。
#[test]
fn kanban_observation_ignores_a_stranger_action_id() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let result = DriverResult {
        action_id: "act-stranger".to_string(),
        ok: true,
        thread_id: Some("thread-foreign".to_string()),
        error: None,
        error_code: None,
    };
    service
        .driver_step_with_loaded(&loaded_input(&[]), &[result], None, &no_caps())
        .unwrap();
    let file = crate::observation::load(&service.state_dir);
    assert!(
        !file.threads.contains_key("thread-foreign"),
        "陌生动作带来的会话不得落进本项目旁路"
    );
}

/// 续跑回报带回的 ID 必须**等于**派发身份；串线的 ID 不建立新绑定。
#[test]
fn kanban_observation_rejects_a_resume_with_the_wrong_thread() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.mark_running("card-1", "thread-1").unwrap();
    service.remember_pending_with_resume(
        "act-resume",
        &yi_agent_kanban_core::card::CardId::new("card-1"),
        PendingKind::ResumeForMerge,
        "thread-1",
    );
    let result = DriverResult {
        action_id: "act-resume".to_string(),
        ok: true,
        thread_id: Some("thread-elsewhere".to_string()),
        error: None,
        error_code: None,
    };
    service
        .driver_step_with_loaded(&loaded_input(&[]), &[result], None, &no_caps())
        .unwrap();
    let file = crate::observation::load(&service.state_dir);
    assert!(
        !file.threads.contains_key("thread-elsewhere"),
        "串线的续跑 ID 不能写进旁路"
    );
    assert!(
        file.threads.contains_key("thread-1"),
        "卡自己的绑定仍在观测范围内"
    );
}

/// 已受理（`Accepted`）那一拍就算 idle 也**不放**门：同一份请求里的 idle
/// 快照可能发生在结果生效之前。下一拍合规 idle 才按旧规则释放。
#[test]
fn kanban_observation_accepted_idle_waits_one_tick() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    peak_of(&service, 1);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("expected a resume, got {action:?}");
    };
    // 模型收尾 + 回报：这一拍受理，idle 观测**不得**当拍放门。
    service.set_state("card-1", CardState::Done, None).unwrap();
    assert!(
        service
            .driver_step(
                &[facts("thread-1", true, true)],
                &[resume_ok(action_id)],
                Some(1),
                &no_caps(),
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .map(|record| record.phase),
        Some(crate::merge_attempt::MergePhase::Accepted),
        "同一拍不得结算"
    );
    // 下一拍：合规 idle → 记录清掉、门释放。
    service
        .driver_step(&[facts("thread-1", true, true)], &[], Some(1), &no_caps())
        .unwrap();
    assert!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_none(),
        "晚于受理一拍且明确 idle 才允许释放"
    );
}

/// `Pending` / `Uncertain` 阶段：新事实里缺合并会话也**不得**提前放租约。
///
/// 这是本次改动最容易出事的边界——完整快照的「未命中」看起来像死亡，
/// 但一次未加载不能证明目标树那边已经停了。
#[test]
fn kanban_observation_merge_attempt_keeps_its_lease() {
    for phase in [
        crate::merge_attempt::MergePhase::Pending,
        crate::merge_attempt::MergePhase::Uncertain,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, _source) = service_with_merge_bound_card(&project);
        peak_of(&service, 1);
        service.merge_request("card-1").unwrap();
        let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
        let DriverAction::ResumeAppend { action_id, .. } = &action else {
            panic!("expected a resume, got {action:?}");
        };
        // 先把安全记录改成要测的阶段。
        let record = crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .expect("an attempt");
        crate::merge_attempt::save(
            &service.state_dir,
            &crate::merge_attempt::MergeAttemptRecord {
                phase: phase.clone(),
                ..record
            },
        )
        .unwrap();
        // 卡自己的会话这一拍没被完整快照命中。
        let before = service.lock().leases.len();
        assert_eq!(before, 1, "派发时就该拿到那份 lease");
        service
            .driver_step_with_loaded(&loaded_input(&[]), &[], Some(0), &no_caps())
            .unwrap();
        assert_eq!(
            service.lock().leases.len(),
            1,
            "{phase:?} 期间不得因一次未加载就把 lease 放走"
        );
        assert!(
            crate::merge_attempt::read(&service.state_dir)
                .unwrap()
                .is_some(),
            "{phase:?} 期间安全记录必须还在"
        );
        let _ = action_id;
    }
}

/// 热 ID 从宿主热表消失、但会话历史还在磁盘上：`list` 必须降级成
/// `not_loaded`，而卡的绑定与历史字节一个不动。
///
/// 这是「宿主忘了它」这一侧的证据：完整快照是权威的，未命中就是明确未加载；
/// 但看板**不许**因此改写 `thread_id`、`state`、`workdir`——会话历史仍然存在，
/// 人还能点开看（`thread_id` 就是入口）。
#[test]
fn kanban_observation_forgotten_hot_thread_keeps_card_binding_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    // 会话历史（夹具里的「磁盘上的字节」）：观测读不读它都必须一字不动。
    let history = project.join(".yi-agent/threads/thread-1.jsonl");
    std::fs::create_dir_all(history.parent().unwrap()).unwrap();
    std::fs::write(&history, "{\"type\":\"user\"}\n").unwrap();
    let bytes_before = std::fs::read(&history).unwrap();
    let workdir_before = service.list()["cards"][0]["workdir"].clone();

    service
        .driver_step_with_loaded(&loaded_input(&["thread-1"]), &[], Some(1), &no_caps())
        .unwrap();
    let loaded = service.list();
    assert_eq!(loaded["cards"][0]["session_observation"], "loaded");
    assert_eq!(loaded["cards"][0]["stale"], false);

    // 宿主不再报告它（完整快照里没有）。
    service
        .driver_step_with_loaded(&loaded_input(&[]), &[], Some(1), &no_caps())
        .unwrap();
    let after = service.list();
    assert_eq!(
        after["cards"][0]["session_observation"], "not_loaded",
        "a complete snapshot that omits the thread is explicit not-loaded"
    );
    assert_eq!(after["cards"][0]["stale"], true);
    assert_eq!(
        after["cards"][0]["state"], "running",
        "never migrates state"
    );
    assert_eq!(after["cards"][0]["thread_id"], "thread-1");
    assert_eq!(
        after["cards"][0]["workdir"], workdir_before,
        "observation never rewrites the workdir"
    );
    assert_eq!(
        std::fs::read(&history).unwrap(),
        bytes_before,
        "observation must not touch the session history"
    );
}

/// 归档一张**热**卡：它从人看的列表里消失，但会话仍占着名额，所以那份
/// lease 必须继续算它。
///
/// 归档只接受终态卡（`Board::archive` 明确拒绝 queued/running），所以这里
/// 用一张 `failed` 卡：它已交付、可以归档，而 `is_terminal()` 不能当作
/// 「不占名额」的依据——`release` 的契约就是「会话还活着就继续占」。
///
/// 关键点是归档**不**把卡排除出观测集合：`related_thread_ids` 收的是看板
/// 全体（含 archived），否则下一次原子保存就会把这张卡唯一的热记录剪掉，
/// 名额随之被放开。
#[test]
fn kanban_observation_archived_card_still_holds_its_lease() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service
        .driver_step_with_loaded(&loaded_busy_input(&["thread-1"]), &[], Some(1), &no_caps())
        .unwrap();
    assert_eq!(service.lock().leases.len(), 1, "the launch holds one slot");

    // 报失败（会话可能还活着，`release` 契约如此），然后归档。
    service
        .mark_terminal(&claim.card_id, "failed", Some("boom"))
        .unwrap();
    persist::with_board(&service.state_dir, |board| {
        board
            .archive(&CardId::new(&claim.card_id))
            .map_err(|error| error.to_string())
    })
    .unwrap();
    assert!(
        !service.list()["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|card| card["id"] == claim.card_id
                && card["archived"] == false
                && card["state"] != "failed"),
        "the card is archived"
    );

    // 它这一拍仍然被宿主报告为已加载 → 名额必须留着。
    service
        .driver_step_with_loaded(&loaded_busy_input(&["thread-1"]), &[], Some(1), &no_caps())
        .unwrap();
    assert!(
        crate::observation::load(&service.state_dir)
            .threads
            .contains_key("thread-1"),
        "an archived card stays in the observed set"
    );
    assert_eq!(
        service.lock().leases.len(),
        1,
        "an archived card whose session is still loaded keeps its slot"
    );
    assert!(
        service.next_launch(1, at()).unwrap().is_none(),
        "the pool stays full, so nothing new may start"
    );
}

/// `purge_archived` 之后的旁路清理：没有 attempt 引用的记录必须走，
/// **有** attempt 引用的那张必须留。
#[test]
fn kanban_observation_purge_drops_only_unreferenced_observations() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service
        .driver_step_with_loaded(&loaded_input(&["thread-1"]), &[], Some(1), &no_caps())
        .unwrap();
    assert!(
        crate::observation::load(&service.state_dir)
            .threads
            .contains_key("thread-1")
    );

    // 一次仍在飞的合并安全记录把 `thread-1` 钉住。
    crate::merge_attempt::save(
        &service.state_dir,
        &crate::merge_attempt::MergeAttemptRecord {
            version: crate::merge_attempt::ATTEMPT_VERSION,
            action_id: "a1".to_string(),
            card_id: claim.card_id.clone(),
            thread_id: Some("thread-1".to_string()),
            expected_workdir: project.canonicalize().unwrap(),
            phase: crate::merge_attempt::MergePhase::Uncertain,
            merge_queued_at: None,
            reason: None,
        },
    )
    .unwrap();
    // 卡已交付并归档 → 从活跃列表消失；只剩 attempt 还引用着那个会话。
    service
        .mark_terminal(&claim.card_id, "failed", Some("boom"))
        .unwrap();
    persist::with_board(&service.state_dir, |board| {
        board
            .archive(&CardId::new(&claim.card_id))
            .map_err(|error| error.to_string())?;
        board.purge_archived();
        Ok(())
    })
    .unwrap();
    service
        .driver_step_with_loaded(&loaded_input(&[]), &[], Some(1), &no_caps())
        .unwrap();
    assert!(
        crate::observation::load(&service.state_dir)
            .threads
            .contains_key("thread-1"),
        "a thread named by a live merge attempt must keep its record"
    );

    // 记录撤掉、卡也不再引用它：旁路随之清干净。
    std::fs::remove_file(service.state_dir.join(crate::merge_attempt::ATTEMPT_FILE)).unwrap();
    service
        .driver_step_with_loaded(&loaded_input(&[]), &[], Some(1), &no_caps())
        .unwrap();
    assert!(
        crate::observation::load(&service.state_dir)
            .threads
            .is_empty(),
        "an unreferenced record must be pruned"
    );
}

/// 余量为 0 时**不派发**，但重启补账照做：已经跑着的会话必须占住名额，
/// 而且同一张卡永远只有**一份** lease。
#[test]
fn kanban_observation_zero_budget_still_adopts_exactly_one_lease() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    // 模拟重启：进程内的租约账本清空，磁盘上头还活着。
    service.lock().leases.clear();
    assert_eq!(service.lock().leases.len(), 0);

    // 全机已跑满（limit=1，sessions_running=1）→ 余量 0。
    let action = service
        .driver_step_with_loaded(&loaded_busy_input(&["thread-1"]), &[], Some(1), &no_caps())
        .unwrap();
    assert!(action.is_none(), "budget 0 must not dispatch anything");
    assert_eq!(
        service.lock().leases.len(),
        1,
        "the running session's slot is re-adopted even with no budget"
    );

    // 再拍两次都仍是已加载：绝不允许补出第二份。
    for _ in 0..2 {
        service
            .driver_step_with_loaded(&loaded_busy_input(&["thread-1"]), &[], Some(1), &no_caps())
            .unwrap();
        assert_eq!(
            service.lock().leases.len(),
            1,
            "one card holds exactly one lease across repeated loaded ticks"
        );
    }
}

/// 坏 journal：整拍**前置拒绝**（回报未消费），租约保持原样。
///
/// 为什么不「跳过合并、照常派发」：读不懂的记录说明门的归属不可知。这一拍
/// 仍然可以派新会话，但一旦派了，宿主就会认为上一批 results 已送达；而
/// 我们其实连「那次合并到底交没交出去」都答不上来。
#[test]
fn kanban_observation_corrupt_attempt_is_rejected_before_any_effect() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service
        .driver_step(&[facts("thread-1", false, true)], &[], Some(1), &no_caps())
        .unwrap();
    assert_eq!(service.lock().leases.len(), 1);
    std::fs::write(
        service.state_dir.join(crate::merge_attempt::ATTEMPT_FILE),
        "{ not json",
    )
    .unwrap();
    let before = std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap();
    let error = service
        .driver_step(&[facts("thread-1", false, true)], &[], Some(1), &no_caps())
        .unwrap_err();
    assert!(error.contains("corrupt"), "{error}");
    assert_eq!(
        service.lock().leases.len(),
        1,
        "坏记录不得导致租约被提前释放"
    );
    assert_eq!(
        std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap(),
        before,
        "前置拒绝发生在保存之前"
    );
}

/// 观测落盘失败时**整拍不生效**：不消费回报、不推进序号、不动租约。
///
/// 用目录占据临时文件名让 `fs::write` 明确失败（不用 chmod：root／ACL
/// 环境下不可靠）。去掉占位后重试必须成功一次——证明失败是可恢复的，
/// 宿主重发同一批 results 就能把账补回来。
#[test]
fn kanban_observation_save_failure_consumes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    // 先让一张在跑的卡占住一个租约，好让「租约没动」有东西可比。
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service
        .driver_step(&[facts("thread-1", false, true)], &[], Some(1), &no_caps())
        .unwrap();
    let observations_before = std::fs::read(service.state_dir.join("observations.json")).unwrap();
    let leases_before = service.lock().leases.len();
    assert_eq!(
        leases_before, 1,
        "前置条件：这一拍的卡必须真的占着名额，否则后面的「租约不得变动」是空断言"
    );
    let tick_before = service.lock().driver_tick_seq;
    service.remember_pending(
        "act-2",
        &yi_agent_kanban_core::card::CardId::new("card-1"),
        PendingKind::Launch,
    );
    let pending_before = service.lock().pending_actions.len();
    let result = DriverResult {
        action_id: "act-2".to_string(),
        ok: true,
        thread_id: Some("thread-2".to_string()),
        error: None,
        error_code: None,
    };

    // 占住临时文件名：`observations.json.tmp` 是目录 => 写入失败。
    let blocker = service.state_dir.join("observations.json.tmp");
    std::fs::create_dir_all(&blocker).unwrap();

    let error = service
        .driver_step_with_loaded(
            &loaded_input(&["thread-2"]),
            std::slice::from_ref(&result),
            Some(1),
            &no_caps(),
        )
        .unwrap_err();
    assert!(
        error.contains("could not save session observations"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(service.state_dir.join("observations.json")).unwrap(),
        observations_before,
        "旁路文件必须原样不动"
    );
    assert_eq!(
        service.lock().pending_actions.len(),
        pending_before,
        "回报不得被消费：宿主重发时还要能对上"
    );
    assert_eq!(service.lock().driver_tick_seq, tick_before, "序号不得推进");
    assert_eq!(service.lock().leases.len(), leases_before, "租约不得变动");
    assert_eq!(
        thread_of(&service, "card-1").as_deref(),
        Some("thread-1"),
        "绑定不得被覆盖"
    );

    // 去掉占位后重试：这一拍成功，回报生效。
    std::fs::remove_dir_all(&blocker).unwrap();
    service
        .driver_step_with_loaded(&loaded_input(&["thread-2"]), &[result], Some(1), &no_caps())
        .unwrap();
    assert_eq!(thread_of(&service, "card-1").as_deref(), Some("thread-2"));
    assert!(service.lock().pending_actions.is_empty());
}

/// 坏 board：同样在前置阶段拒绝，观测文件都不该被创建或改写。
#[test]
fn kanban_observation_corrupt_board_is_rejected_before_saving() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    std::fs::write(service.state_dir.join("board.json"), "{ not json").unwrap();
    let error = service
        .driver_step_with_loaded(&loaded_input(&[]), &[], None, &no_caps())
        .unwrap_err();
    assert!(error.contains("corrupt"), "{error}");
    assert!(
        !service.state_dir.join("observations.json").exists(),
        "前置读取失败不得留下半份观测"
    );
}

/// 会话空闲**不再**等于「跑完了」：一张 running 卡在会话 idle 时状态必须
/// 原样不动。这是误报的核心回归锁。
#[test]
fn an_idle_session_never_changes_a_running_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    let threads = vec![facts("thread-1", true, true)];
    assert!(
        service
            .driver_step(&threads, &[], None, &no_caps())
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "running");
}

/// 宿主重启后它什么都不记得：卡也**不得**降级，只标 stale。
#[test]
fn a_session_the_host_forgot_never_changes_the_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    assert!(
        service
            .driver_step(&[], &[], None, &no_caps())
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "running");
}

/// 并发按**活会话**计：一张卡被模型标了 done，但会话还活着，仍占名额。
#[test]
fn a_live_session_keeps_its_slot_even_after_the_card_is_done() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    one_slot_only(&service);

    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    // 会话仍活着 → 名额继续占着，第二张起不来。
    let threads = vec![facts("thread-1", false, true)];
    assert!(
        service
            .driver_step(&threads, &[], None, &no_caps())
            .unwrap()
            .is_none()
    );
    // 会话死了 → 名额归还，第二张起得来。
    let threads = vec![facts("thread-1", false, false)];
    assert!(
        wait_until(|| service
            .driver_step(&threads, &[], None, &no_caps())
            .unwrap()
            .is_some_and(|action| matches!(
                action,
                DriverAction::Launch { ref card_id, .. } if card_id == "card-2"
            ))),
        "the slot frees for card-2"
    );
}

/// 本次 bug 的核心回归：卡片已经 `done`，会话仍留在宿主热表里
/// （`session_observation == "loaded"`），但早已空闲——它不得再占全局槽位，
/// 排队卡本拍就该拿到唯一的名额。
///
/// 关键是「展示态」与「并发口径」解耦：`loaded` 照旧展示，租约却要还。
#[test]
fn done_card_with_loaded_idle_session_releases_its_slot_for_queued_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    one_slot_only(&service);

    let claim = service.next_launch(1, at()).unwrap().unwrap();
    assert_eq!(claim.card_id, "card-1");
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    assert_eq!(service.lock().leases.len(), 1, "the launch holds the slot");

    // 宿主仍在热表里带着这个会话，但它已空闲（没有活跃回合）。
    let action = service
        .driver_step_with_loaded(&loaded_input(&["thread-1"]), &[], Some(0), &no_caps())
        .unwrap();

    assert_eq!(
        crate::observation::load(&service.state_dir).threads["thread-1"].presentation(),
        crate::observation::SessionObservation::Loaded,
        "the idle session is still recorded as loaded; the slot release is separate"
    );
    assert!(
        matches!(action, Some(DriverAction::Launch { ref card_id, .. }) if card_id == "card-2"),
        "the released slot must let the queued card start in the same tick: {action:?}"
    );
}

/// 安全不变量：卡片已 `done`，但会话还在跑回合（`idle: false`）——名额必须
/// 继续算在它头上，直到下一拍观测到它空闲。否则同一时刻会超发一个并发位。
#[test]
fn done_card_with_loaded_busy_session_still_keeps_its_slot_until_idle() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    one_slot_only(&service);

    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();

    // 会话仍在烧 token：唯一名额还是它的，card-2 起不来。
    let action = service
        .driver_step_with_loaded(&loaded_busy_input(&["thread-1"]), &[], Some(1), &no_caps())
        .unwrap();
    assert!(
        action.is_none(),
        "a busy session must keep the slot even though the card is done: {action:?}"
    );
    assert_eq!(service.lock().leases.len(), 1);
    assert_eq!(state_of(&service, "card-2"), "queued");

    // 下一拍会话空闲：名额归还，card-2 立即启动。
    let action = service
        .driver_step_with_loaded(&loaded_input(&["thread-1"]), &[], Some(0), &no_caps())
        .unwrap();
    assert!(
        matches!(action, Some(DriverAction::Launch { ref card_id, .. }) if card_id == "card-2"),
        "once the session is idle the slot frees for card-2: {action:?}"
    );
}

/// 合并队列不得被「已空闲的旧卡」挡住：`promote_merge_queue` 之前必须先
/// 对账租约，否则旧卡占着唯一名额时，合并候选连 `acquire_in` 都过不去。
#[test]
fn idle_done_card_does_not_block_merge_queue_promotion() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    one_slot_only(&service);

    // card-1：已合并收尾，但会话仍加载且已空闲（本次要修的那类僵尸记录）。
    // 先用一次观测把它的租约领回来，模拟「旧版本留下的占用」。
    assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
    service.set_state("card-1", CardState::Done, None).unwrap();
    service
        .driver_step_with_loaded(&loaded_busy_input(&["thread-1"]), &[], Some(1), &no_caps())
        .unwrap();
    assert_eq!(
        service.lock().leases.len(),
        1,
        "the done card's busy session holds the only slot"
    );

    // card-2：一张已授权、已绑定真实工作树的合并卡，排在合并队列里。
    service.enqueue_card_for_test("card-2");
    let id = CardId::new("card-2");
    let development = crate::worktree::ensure_worktree(&project, &id, "kanban/card-2").unwrap();
    persist::with_board(&service.state_dir, |board| {
        board
            .set_thread_id(&id, "thread-2".to_string())
            .map_err(|error| error.to_string())?;
        board
            .set_workdir(&id, development)
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-2").unwrap();
    assert_eq!(state_of(&service, "card-2"), "merge_queued");

    // 这一拍：card-1 的会话已空闲（仍在热表里），card-2 的会话空闲可用。
    // 对账先放掉 card-1 的槽，本拍就该推进 card-2 的合并续跑。
    let action = service
        .driver_step_with_loaded(
            &loaded_input(&["thread-1", "thread-2"]),
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();

    assert!(
        matches!(
            action,
            Some(DriverAction::ResumeAppend { ref card_id, ref thread_id, .. })
                if card_id == "card-2" && thread_id == "thread-2"
        ),
        "an idle done card must not block the merge queue: {action:?}"
    );
    assert_eq!(state_of(&service, "card-2"), "running");
}

/// 模型可以设任意非终态，但终态不可复活。
#[test]
fn the_model_may_set_any_live_state_but_not_revive_a_terminal_one() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service
        .set_state("card-1", CardState::AwaitingMerge, Some("plan done"))
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
    assert_eq!(detail_of(&service, "card-1").as_deref(), Some("plan done"));
    service.set_state("card-1", CardState::Done, None).unwrap();
    let error = service
        .set_state("card-1", CardState::Running, None)
        .unwrap_err();
    assert!(error.contains("terminal"), "{error}");
}

/// 终态不挂旧判词：`done` 的卡不该还写着「为什么还没做完」。
#[test]
fn setting_a_terminal_state_clears_the_stale_detail() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service
        .set_state("card-1", CardState::Running, Some("work in progress"))
        .unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    assert_eq!(detail_of(&service, "card-1"), None);
}

#[test]
fn set_state_rejects_an_unknown_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    assert!(
        service
            .set_state("nope", CardState::Done, None)
            .unwrap_err()
            .contains("unknown card")
    );
}

/// 依赖整表写入必须真的落盘：`list` 读的是磁盘，只改内存等于没改。
#[test]
fn set_deps_persists_the_whole_list_on_a_queued_card() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    service.enqueue_card_for_test("card-3");

    let saved = service
        .set_deps("card-3", vec!["card-1".to_string(), "card-2".to_string()])
        .unwrap();
    assert_eq!(saved, vec!["card-1", "card-2"]);

    // 直读 board.json：`with_board` 的落盘是这条写入唯一的证据。
    let board = crate::persist::load_board_strict(
        &dir.path().join(".yi-agent/superpowers-kanban/board.json"),
    )
    .unwrap();
    let card = board
        .get(&CardId::new("card-3"))
        .expect("card-3 stays on the board");
    assert_eq!(
        card.depends_on,
        vec![CardId::new("card-1"), CardId::new("card-2")]
    );

    // 整表替换语义：再写一次就把旧值换掉，而不是追加。
    let saved = service
        .set_deps("card-3", vec!["card-2".to_string()])
        .unwrap();
    assert_eq!(saved, vec!["card-2"]);
    assert_eq!(
        service.list()["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|card| card["id"] == "card-3")
            .unwrap()["depends_on"],
        json!(["card-2"])
    );
}

/// 离开 `Queued` 就锁定只读：卡可能已经开跑，改依赖等于改一份已提交的排期。
#[test]
fn set_deps_refuses_a_card_that_left_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    service
        .set_state("card-2", CardState::Running, None)
        .unwrap();

    let error = service
        .set_deps("card-2", vec!["card-1".to_string()])
        .unwrap_err();
    assert!(
        error.contains("cannot declare dependencies"),
        "the refusal must say why: {error}"
    );
    // `DependencyError` 用 `Debug` 渲染状态：`Running` 而不是 `running`。
    assert!(
        error.contains("Running"),
        "the refusal must name the state: {error}"
    );
    // 拒绝不落半截：磁盘上仍是空表。
    let card = &service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == "card-2")
        .unwrap()
        .clone();
    assert_eq!(card["depends_on"], json!([]));
}

/// 成环必须被拒，且错误里带完整环路径——只写「非法」操作者无从下手。
#[test]
fn set_deps_refuses_a_cycle_and_reports_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    // card-2 等 card-1；再让 card-1 等 card-2 就成环。
    service
        .set_deps("card-2", vec!["card-1".to_string()])
        .unwrap();

    let error = service
        .set_deps("card-1", vec!["card-2".to_string()])
        .unwrap_err();
    assert!(
        error.contains("cycle detected"),
        "the refusal must name the cycle: {error}"
    );
    assert!(
        error.contains("card-1") && error.contains("card-2"),
        "the path must be spelled out: {error}"
    );
    // 被拒的写入不留痕。
    assert_eq!(
        service.list()["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|card| card["id"] == "card-1")
            .unwrap()["depends_on"],
        json!([])
    );
}

/// `list` 把 stale 与最后活着时刻一并透出。
#[test]
fn list_marks_a_running_card_stale_when_its_session_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service.mark_running(&claim.card_id, "thread-1").unwrap();
    service
        .driver_step(&[facts("thread-1", false, true)], &[], None, &no_caps())
        .unwrap();
    assert_eq!(service.list()["cards"][0]["stale"], false);
    service
        .driver_step(&[facts("thread-1", false, false)], &[], None, &no_caps())
        .unwrap();
    let card = &service.list()["cards"][0];
    assert_eq!(card["stale"], true);
    assert!(
        card["last_alive_at"].is_string(),
        "要带上最后活着的时刻: {card}"
    );
    // 观测**永不**写回状态。
    assert_eq!(card["state"], "running");
}

/// 端到端：一张卡从排队到 done 的通路里，daemon 只负责启动，状态全部由
/// 「模型」（这里由测试代劳调 `set_state`）声明。
#[test]
fn a_card_moves_only_where_the_model_puts_it() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    let DriverAction::Launch {
        card_id, action_id, ..
    } = service
        .driver_step(&[], &[], None, &no_caps())
        .unwrap()
        .expect("launch")
    else {
        panic!("expected a launch");
    };
    // 回报带回 thread id（launch 已把卡置成 running）。
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[DriverResult {
                action_id,
                ok: true,
                thread_id: Some("thread-1".into()),
                error: None,
                error_code: None,
            }],
            None,
            &no_caps(),
        )
        .unwrap();
    assert_eq!(state_of(&service, &card_id), "running");

    // 会话空闲、模型什么都没写 → 状态不动。
    assert!(
        service
            .driver_step(&[facts("thread-1", true, true)], &[], None, &no_caps())
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, &card_id), "running");

    // 模型问用户问题 → needs_you；回话后继续 → running。
    service
        .set_state(&card_id, CardState::NeedsYou, Some("which DB?"))
        .unwrap();
    assert_eq!(state_of(&service, &card_id), "needs_you");
    service
        .set_state(&card_id, CardState::Running, None)
        .unwrap();
    // 干完 → awaiting_merge；申请名额、合并、释放、自己判 done。
    service
        .set_state(&card_id, CardState::AwaitingMerge, None)
        .unwrap();
    assert_eq!(
        service.merge_request(&card_id).unwrap(),
        MergeRequest::Queued { position: 0 }
    );
    assert_eq!(state_of(&service, &card_id), "merge_queued");
    // 下一拍：名额空 → daemon 把卡推进到 running 并追一回合（见 promote_merge_queue）。
    match crate::merge_lock::acquire_with_holder(&service.state_dir, &card_id) {
        Ok(crate::merge_lock::MergeAttempt::Granted(lock)) => {
            service.lock().merge_gate = Some(lock)
        }
        other => panic!("expected Granted, got {other:?}"),
    }
    service
        .set_state(&card_id, CardState::Running, None)
        .unwrap();
    assert_eq!(
        service.merge_finish(&card_id).unwrap(),
        MergeFinish::Released
    );
    service.set_state(&card_id, CardState::Done, None).unwrap();
    assert_eq!(state_of(&service, &card_id), "done");
}

/// D12/D5：launch 结果带回 `thread_id` → `mark_running`（映射由插件持有）。
#[test]
fn driver_step_marks_the_card_running_from_a_launch_result() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let DriverAction::Launch { action_id, .. } = launched(&service) else {
        panic!("expected a launch");
    };
    assert_eq!(state_of(&service, "card-1"), "running");

    let result = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    };
    assert!(
        service
            .driver_step(&busy(&["thread-1"]), &[result], None, &no_caps())
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    assert_eq!(
        service.list()["cards"][0]["thread_id"],
        "thread-1",
        "thread_id 由结果回报带回"
    );
}

/// launch 失败回报 → 卡 `failed`（原因取 `error`）**并让出名额**：
/// 失败的启动是可恢复的，不是死胡同。
#[test]
fn driver_step_fails_the_card_when_a_launch_result_reports_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    let DriverAction::Launch { action_id, .. } = launched(&service) else {
        panic!("expected a launch");
    };

    let result = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error: Some("worktree not found".to_string()),
        error_code: None,
    };
    // 同一拍就把名额让出来给队里下一张：失败的启动不是死胡同。
    let next = service
        .driver_step(&[], &[result], None, &no_caps())
        .unwrap()
        .expect("the freed slot goes to the next card");
    assert!(
        matches!(next, DriverAction::Launch { ref card_id, .. } if card_id == "card-2"),
        "{next:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "failed");
    assert_eq!(state_of(&service, "card-2"), "running", "认领即 running");
    // spec §4.6：「失败 → 卡 `failed`（原因取 `error`）」。原因必须**可读**——
    // 经 `list` 落到卡片上，而不是只出现在 daemon 的 stderr 里（人问的是
    // 「这张卡为什么失败」）。
    assert_eq!(
        detail_of(&service, "card-1").as_deref(),
        Some("worktree not found"),
        "失败原因取回报的 `error`，且经 list 可读"
    );
    assert_eq!(
        detail_of(&service, "card-2"),
        None,
        "刚交出去、还在跑的卡不该挂着别人的判词"
    );
}

/// 回报 `ok:false` 却没带 `error`：仍要有话说（兜底判词），不能留一张
/// 「失败了但说不出为什么」的卡。
#[test]
fn a_launch_failure_without_a_reason_still_records_one() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let DriverAction::Launch { action_id, .. } = launched(&service) else {
        panic!("expected a launch");
    };

    let result = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error: None,
        error_code: None,
    };
    service
        .driver_step(&[], &[result], None, &no_caps())
        .unwrap();

    assert_eq!(state_of(&service, "card-1"), "failed");
    assert_eq!(
        detail_of(&service, "card-1").as_deref(),
        Some("launch failed")
    );
}

/// `board.release` 与 CMD 启动通路是同一处旧缺口（启动没成 → `failed`）：它的
/// `detail` 也必须落到卡片上，否则「为什么失败」在这条通路上照样无人可答。
/// （该方法的去留见 `BoardService::release` 上的说明：spec §6 保留它。）
#[test]
fn release_records_the_detail_it_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let claim = service.next_launch(1, at()).unwrap().unwrap();
    service
        .release(&claim.card_id, "thread/start failed")
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "failed");
    assert_eq!(
        detail_of(&service, "card-1").as_deref(),
        Some("thread/start failed")
    );
}

/// worktree 建不出来时 `next_launch` 自己把卡记为 `failed`：那条原因同样
/// 要留下来（这是全自动路径上最常见的失败）。
#[test]
fn a_worktree_that_cannot_be_created_is_recorded_as_the_failure_reason() {
    let dir = tempfile::tempdir().unwrap();
    // 故意不是 git 仓库：`git worktree add` 必然失败。
    let service = service_with_card(dir.path());
    let error = match service.next_launch(1, at()) {
        Err(error) => error,
        Ok(_) => panic!("不是 git 仓库，worktree 必然建不出来"),
    };
    assert!(error.contains("worktree for card-1 failed"), "{error}");
    assert_eq!(state_of(&service, "card-1"), "failed");
    let detail = detail_of(&service, "card-1").expect("原因必须可读");
    assert!(detail.contains("worktree for card-1 failed"), "{detail}");
}

/// at-least-once：同一条回报重复投递只生效一次，且不重复占名额。
///
/// 宿主**仍认得**这台会话（它把 `thread-1` 报了回来且报「忙」），故恢复规则
/// 不介入（那一类见 `driver_step_does_not_recover_a_card_with_an_action_in_flight`）；
/// 本用例只管回报的幂等：第二条同 id 的回报找不到待办条目、原地落空。
#[test]
fn driver_step_ignores_a_redelivered_launch_result() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    service.enqueue_card_for_test("card-2");
    one_slot_only(&service);
    let DriverAction::Launch { action_id, .. } = launched(&service) else {
        panic!("expected a launch");
    };

    let result = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    };
    assert!(
        service
            .driver_step(
                &busy(&["thread-1"]),
                std::slice::from_ref(&result),
                None,
                &no_caps()
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    // 重复投递：不报错、不改状态、不多占一个名额。
    assert!(
        service
            .driver_step(
                &busy(&["thread-1"]),
                std::slice::from_ref(&result),
                None,
                &no_caps()
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    assert_eq!(
        service.list()["cards"][0]["thread_id"],
        "thread-1",
        "重复上报只刷新，不添乱"
    );
    assert!(
        service.next_launch(1, at()).unwrap().is_none(),
        "名额仍只有一个被占着"
    );
}

/// 交出的动作 JSON 就是跨进程契约：字段名与宿主逐字对齐，且**不含** `card_id`
/// （宿主不认识看板，spec D3）。
#[test]
fn the_driver_action_json_uses_the_agreed_field_names() {
    let launch = DriverAction::Launch {
        action_id: "act-1".to_string(),
        card_id: "card-1".to_string(),
        workdir: PathBuf::from("/w/card-1"),
        title: "看板 · a.spec".to_string(),
        objective: "objective".to_string(),
        driver_project: "/proj".to_string(),
        driver_ref: "card-1".to_string(),
        env: vec![("SUPERPOWERS_KANBAN_CARD".to_string(), "card-1".to_string())],
    };
    let value = launch.to_json();
    assert_eq!(value["action_id"], "act-1");
    assert_eq!(value["kind"], "launch");
    assert_eq!(value["workdir"], "/w/card-1");
    assert_eq!(value["title"], "看板 · a.spec");
    assert_eq!(value["objective"], "objective");
    assert!(value.get("card_id").is_none(), "{value}");
    assert_eq!(
        value["env"]["SUPERPOWERS_KANBAN_CARD"], "card-1",
        "插件自己决定要注入的键，宿主只透传: {value}"
    );
}

/// 宿主与插件共用的 `driver/next` 契约（**与宿主 `session_driver.rs` 的测试读
/// 同一份公共夹具**，位于 `contracts/fixtures/`）。
///
/// 这里钉住插件这一侧的两件事：① `DriverAction::to_json` 交出的形状与契约字面量
/// **按值**相等（键序不是契约，故比较解析后的 `Value`）；② 契约里的 `results[]`
/// 条目能反序列化成 `DriverResult`。插件若改字段名，这两条就红——否则宿主
/// `parse_action` 会悄悄回 `None`，或插件的 `DriverResult` 反序列化失败。
const DRIVER_CONTRACT: &str = include_str!("../../../../contracts/fixtures/driver-protocol.json");

/// 契约里的**请求**字段名，插件手工解析 `driver/next` 参数时认的就是它们
/// （`dispatch.rs`）。宿主改了发出侧的名字，这条会红。
#[test]
fn the_driver_contract_request_uses_the_field_names_the_plugin_parses() {
    let contract: Value = serde_json::from_str(DRIVER_CONTRACT).expect("契约必须是合法 JSON");
    let threads = contract["request"]["threads"]
        .as_array()
        .expect("契约必须钉住 threads[] 条目形状");
    assert!(
        threads
            .iter()
            .all(|thread| thread.get("thread_id").is_some() && thread.get("idle").is_some()),
        "threads[] 条目只由 `thread_id` + `idle` 构成：{threads:?}"
    );
    let results = contract["request"]["results"]
        .as_array()
        .expect("契约必须钉住 results[] 条目形状");
    for entry in results {
        for key in ["action_id", "ok", "thread_id", "error"] {
            assert!(
                entry.get(key).is_some(),
                "results[] 条目必须带 `{key}`：{entry}"
            );
        }
    }
    // 契约的 results[] 条目就是插件 `DriverResult` 认的形状。
    let parsed: Vec<DriverResult> = serde_json::from_value(contract["request"]["results"].clone())
        .expect("契约的 results[] 必须能反序列化成 DriverResult");
    assert_eq!(parsed[0].action_id, "act-1");
    assert!(parsed[0].ok);
    assert_eq!(parsed[0].thread_id.as_deref(), Some("thread-1"));
    assert_eq!(parsed[0].error, None);
}

/// 插件**交出**的动作形状与契约字面量按值相等：宿主 `parse_action` 认的就是这份
/// 契约里的键名（`launch` 的 workdir/title/objective，`append` 的 thread_id/
/// objective）。改一侧的名字而没同步契约，这条就红。
#[test]
fn the_driver_contract_answers_match_what_the_plugin_emits() {
    let contract: Value = serde_json::from_str(DRIVER_CONTRACT).expect("契约必须是合法 JSON");
    let answers = &contract["answers"];

    let launch = DriverAction::Launch {
        action_id: "act-2".to_string(),
        card_id: "card-1".to_string(),
        workdir: PathBuf::from("/w/card-1"),
        title: "item · a.spec".to_string(),
        objective: "do the item".to_string(),
        driver_project: "/proj".to_string(),
        driver_ref: "card-1".to_string(),
        env: vec![("PLUGIN_ITEM".to_string(), "card-1".to_string())],
    };
    // 公共夹具只冻结**形状**，取值是通用示例；插件产出的是自己的业务取值
    // （标题、env 键名都不该被公共契约绑死）。因此比较键集合 + 值类型，
    // 字段名漂移照样会红——那才是这条契约要防的东西。
    let emitted = launch.to_json();
    assert_eq!(
        sorted_keys(&emitted),
        sorted_keys(&answers["launch"]),
        "launch 的字段名与契约必须一致"
    );
    for key in [
        "action_id",
        "kind",
        "workdir",
        "title",
        "objective",
        "driver_project",
        "driver_ref",
    ] {
        assert!(emitted[key].is_string(), "`{key}` 必须是字符串：{emitted}");
    }
    assert!(emitted["env"].is_object(), "`env` 必须是对象：{emitted}");

    // 插件不再发 `append`：合并由用户在会话里发话触发，插件只负责启动。
    assert!(
        answers.get("append").is_none(),
        "契约里不该再有 append 应答"
    );

    // 「无事可做」的契约形状：`{"action": null}`。
    assert_eq!(answers["nothing"], serde_json::json!({ "action": null }));
}

/// `resume_append` 的线上形状同样是契约：宿主 `parse_action` 认的就是这几个
/// 键（`thread_id` / `workdir` / `objective` / `env`）。尤其 `card_id` 是插件
/// 内部记账键，**绝不能**出现在 JSON 里——宿主不认识看板。
#[test]
fn the_driver_contract_resume_append_matches_what_the_plugin_emits() {
    let contract: Value = serde_json::from_str(DRIVER_CONTRACT).expect("契约必须是合法 JSON");
    let expected = &contract["answers"]["resume_append"];

    let action = DriverAction::ResumeAppend {
        action_id: "act-resume".to_string(),
        card_id: "card-1".to_string(),
        thread_id: "thread-1".to_string(),
        workdir: PathBuf::from("/w/card"),
        objective: "merge authorized".to_string(),
        env: vec![("SUPERPOWERS_KANBAN_CARD".to_string(), "card-1".to_string())],
    };
    assert_eq!(
        action.to_json(),
        *expected,
        "resume_append 的线上形状必须与契约逐字段一致"
    );
    assert!(
        action.to_json().get("card_id").is_none(),
        "card_id 是插件内部记账键，不能外泄给宿主：{}",
        action.to_json()
    );

    // 两端同一份 JSON：宿主的 `resume_append_is_a_distinct_action` 断言的是
    // 同一组字段值（thread_id/workdir/objective/env）。
    assert_eq!(expected["thread_id"], "thread-1");
    assert_eq!(expected["workdir"], "/w/card");
    assert_eq!(expected["objective"], "merge authorized");
}

/// 契约里声明的能力列表就是插件认的那几个动作名：宿主少报/多报都会让调度
/// 做出错误决定（永远排队，或派一个执行不了的动作）。
#[test]
fn the_driver_contract_declares_the_actions_the_plugin_understands() {
    let contract: Value = serde_json::from_str(DRIVER_CONTRACT).expect("契约必须是合法 JSON");
    let actions = contract["request"]["capabilities"]["actions"]
        .as_array()
        .expect("契约必须钉住 capabilities.actions");
    let names: Vec<&str> = actions
        .iter()
        .map(|action| action.as_str().expect("能力名必须是字符串"))
        .collect();
    assert_eq!(names, vec!["launch", "append", "resume_append"]);

    let capabilities = caps(&names);
    assert!(capabilities.supports("resume_append"));
    assert!(capabilities.supports("launch"));
    assert!(!capabilities.supports("rebase"));
}

/// **缺能力就当不支持**：旧宿主不发表格时，默认值必须是空集。默认成「全都
/// 支持」会让插件派出宿主执行不了的动作，最后卡在不确定状态。
#[test]
fn a_host_that_declares_no_capabilities_supports_nothing() {
    let capabilities = DriverCapabilities::default();
    assert!(capabilities.actions.is_empty());
    assert!(!capabilities.supports("launch"));
    assert!(!capabilities.supports("append"));
    assert!(!capabilities.supports("resume_append"));
}

/// 能力名是精确匹配：大小写或前缀不同的名字不能被当成同一个动作。
#[test]
fn capabilities_are_matched_exactly() {
    let capabilities = &caps(&["resume_append"]);
    assert!(capabilities.supports("resume_append"));
    assert!(!capabilities.supports("Resume_Append"));
    assert!(!capabilities.supports("resume"));
    assert!(!capabilities.supports("resume_append "));
}

/// 旧宿主回报的 `results[]` 没有 `error_code`：必须默认为 `None`（= 未归类），
/// 而不是反序列化失败——回报丢了比回报形状旧要贵得多。
#[test]
fn an_old_result_without_error_code_defaults_to_none() {
    let old = serde_json::json!({
        "action_id": "act-1",
        "ok": false,
        "thread_id": null,
        "error": "boom"
    });
    let result: DriverResult = serde_json::from_value(old).expect("旧形状必须仍可解析");
    assert_eq!(result.error_code, None);

    let contract: Value = serde_json::from_str(DRIVER_CONTRACT).expect("契约必须是合法 JSON");
    let failure: DriverResult =
        serde_json::from_value(contract["results"]["failure"].clone()).expect("契约失败样例");
    assert_eq!(failure.error_code.as_deref(), Some("busy"));
}

/// `capabilities` 真的从 `driver/next` 的参数进了调度：解析出的集合与参数
/// 一致，缺字段时为空集（不是「全都支持」）。
#[test]
fn driver_next_reads_capabilities_from_the_request() {
    let params = serde_json::json!({
        "threads": [], "results": [], "sessions": { "running": 0 },
        "capabilities": { "actions": ["launch", "resume_append"] }
    });
    let capabilities = crate::dispatch::parse_capabilities(&params);
    assert_eq!(capabilities.actions, vec!["launch", "resume_append"]);
    assert!(capabilities.supports("resume_append"));

    let old = serde_json::json!({ "threads": [], "results": [] });
    let capabilities = crate::dispatch::parse_capabilities(&old);
    assert!(capabilities.actions.is_empty(), "缺字段必须按不支持处理");
}

/// 一个 JSON 对象的键，排序后返回：键序不是契约，键集合是。
fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .expect("契约比较的对象")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// 把宿主的事务日志写进实例根，形状与 `JournalStore` 落盘的一致。
fn write_journal(home: &Path, phase: &str) {
    let path = crate::drain::journal_path(home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "transactionId": "tx-00000000-aaaa",
            "plugin": "superpowers-kanban",
            "action": "update",
            "phase": phase,
            "target": {
                "release": {
                    "plugin": "superpowers-kanban",
                    "version": "0.1.0",
                    "target": "darwin-aarch64",
                    "sha256": "0".repeat(64),
                },
                "activation": 1,
            },
            "blocking": {"projects": [], "turns": []},
        }))
        .unwrap(),
    )
    .unwrap();
}

/// 把声明的上游技能都装进实例根，让自动任务闸门放行。
fn make_ready(instance_home: &Path) {
    for name in crate::readiness::declared_workflows(include_str!("../../../../kanban/plugin.json"))
        .unwrap()
        .iter()
        .map(|declared| declared.name.clone())
    {
        let skill = instance_home.join("skills").join(&name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: x\n---\n").unwrap();
    }
}

#[test]
fn a_missing_upstream_skill_stops_new_launches_but_not_the_board() {
    // 设计 §7.2：缺依赖不启动自动任务，但允许查看与收尾。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    // 这个装置的实例根是空的：声明的上游技能一个都不在。
    let service = service_with_missing_dependencies(&project);

    let blocked = service.launch_blocked_reason().expect("a reason");
    assert!(blocked.contains("brainstorming"), "{blocked}");
    assert!(
        service.next_launch(1, at()).unwrap().is_none(),
        "no card may be claimed while an upstream dependency is missing"
    );
    assert!(
        service
            .driver_step(&[], &[], Some(0), &no_caps())
            .unwrap()
            .is_none(),
        "the tick must yield no launch either"
    );
    // 看板本身仍可读，且卡片状态没被改动。
    assert_eq!(state_of(&service, "card-1"), "queued");
    let listed = service.list();
    assert!(listed["launch_blocked"].is_string());
    assert_eq!(listed["dependencies"][0]["name"], "brainstorming");
    assert_eq!(
        listed["dependencies"][0]["found_at"],
        serde_json::Value::Null
    );
}

#[test]
fn a_ready_installation_launches_normally() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    assert!(service.launch_blocked_reason().is_none());
    assert!(service.next_launch(1, at()).unwrap().is_some());
}

#[test]
fn a_draining_host_stops_new_launches_but_lets_a_running_card_finish() {
    // 排空的死锁点：旧 turn 必须还能写状态、放名额，否则屏障等不到零。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    // 排空前就已经在跑的一张卡。
    let claim = service.next_launch(1, at()).unwrap().expect("the head");
    service.mark_running(&claim.card_id, "thread-1").unwrap();

    write_journal(
        &service.instance_home.clone().expect("fixture sets it"),
        "draining",
    );
    assert!(!service.drain().allows_new_work());
    assert!(service.launch_blocked_reason().is_some());

    // 新卡不被认领。
    service.enqueue_card_for_test("card-2");
    assert!(
        service
            .driver_step(&busy(&["thread-1"]), &[], Some(0), &no_caps())
            .unwrap()
            .is_none(),
        "draining must stop new launches"
    );
    assert_eq!(state_of(&service, "card-2"), "queued");

    // 但旧卡的收尾照常：状态写 + 名额释放都成功。
    service
        .set_state("card-1", CardState::AwaitingMerge, Some("done"))
        .expect("a draining plugin must let the running card report its state");
    assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
    service
        .merge_finish("card-1")
        .expect("releasing the merge slot must work while draining");
}

#[test]
fn a_drain_that_has_finished_does_not_block_forever() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    write_journal(
        &service.instance_home.clone().expect("fixture sets it"),
        "done",
    );
    assert!(service.launch_blocked_reason().is_none());
}

#[test]
fn the_board_says_which_lifecycle_phase_is_holding_it() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    write_journal(
        &service.instance_home.clone().expect("fixture sets it"),
        "backing_up",
    );
    let listed = service.list();
    assert_eq!(listed["drain"]["state"], "draining");
    assert_eq!(listed["drain"]["phase"], "backing_up");
}

#[test]
fn a_plugin_may_not_override_a_reserved_environment_variable() {
    // 宿主侧 `managed::build_command` 已经挡一次；插件侧再挡一次，因为插件
    // 可能不经过那个 launcher 而被直接执行。
    let rejected = crate::managed::rejected_env([
        ("SUPERPOWERS_KANBAN_CARD", "card-1"),
        ("YI_AGENT_HOME", "/somewhere/else"),
    ]);
    assert_eq!(rejected, vec!["YI_AGENT_HOME".to_string()]);
    assert!(
        crate::managed::rejected_env([("SUPERPOWERS_KANBAN_CARD", "card-1")]).is_empty(),
        "non-reserved keys pass through"
    );
}

/// `Launch` 的 `env` 必须同时带上卡号与**主仓库看板状态目录**：卡片会话的
/// cwd 在 worktree 里，只有把 state_dir 注入进去，`state --self` 才能命中
/// 主仓库看板（否则落到空看板报 `unknown card`）。objective 也要带显式
/// `--state-dir` 兜底命令，冷恢复时 env 丢了也能写回。
#[test]
fn launch_action_injects_state_dir_env_and_fallback_in_objective() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    let expected_state_dir = service.state_dir.to_string_lossy().into_owned();

    let action = service
        .driver_step(&[], &[], None, &no_caps())
        .unwrap()
        .expect("should launch queued card");

    match action {
        DriverAction::Launch {
            card_id,
            objective,
            env,
            ..
        } => {
            assert!(
                env.contains(&("SUPERPOWERS_KANBAN_CARD".to_string(), card_id.clone())),
                "{env:?}"
            );
            assert!(
                env.contains(&(
                    "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
                    expected_state_dir.clone()
                )),
                "{env:?}"
            );
            let quoted_state = crate::tick::shell_quote(&expected_state_dir);
            assert!(
                objective.contains(&format!("--state-dir {quoted_state}")),
                "{objective}"
            );
            assert!(
                crate::managed::rejected_env(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                    .is_empty()
            );
        }
        other => panic!("expected Launch, got {other:?}"),
    }
}

/// 只搭一个**可派活**的服务：不预埋卡片，其余布置与 `service_with_card` 一致
/// （隔离 home、钉住实例根、把声明的上游技能装齐）。
///
/// 为什么要钉实例根：`BoardService::new` 会从环境解析它，而测试绝不能读到
/// 开发机上的真实实例——否则 `launch_blocked_reason` 的结论随机器状态变化。
fn bare_service(dir: &std::path::Path) -> BoardService {
    let state_dir = dir.join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let project_root = dir.join("repo");
    std::fs::create_dir_all(&project_root).unwrap();
    let instance_home = dir.join("home/.yi-agent");
    make_ready(&instance_home);
    BoardService::new(state_dir, project_root, Some(dir.join("home")))
        .with_instance_home(Some(instance_home))
}

/// 锁纪律回归：`next_launch` 卡在 `board.lock` 上时，`Inner` 与活动登记必须
/// 仍然可用。
///
/// 这是两阶段认领的核心不变量：若 `next_launch` 在持 `board.lock` 期间去抢
/// `Inner`（或反过来），CLI 的每一次写入都会把整个 daemon 拖住一拍。
#[test]
fn next_launch_waiting_on_board_lock_does_not_block_inner() {
    let dir = tempfile::tempdir().unwrap();
    let service = std::sync::Arc::new(bare_service(dir.path()));
    let state_dir = service.state_dir.clone();

    // 预先占住 board.lock，迫使 next_launch 阻塞在阶段 1 的 with_board 上。
    let board_lock =
        crate::file_lock::FileLock::lock_blocking(&state_dir.join("board.lock")).unwrap();

    let service_bg = std::sync::Arc::clone(&service);
    let launch_thread = std::thread::spawn(move || service_bg.next_launch(1, chrono::Local::now()));

    // 给后台线程一点时间走到 board.lock。
    std::thread::sleep(std::time::Duration::from_millis(50));
    // 它不可能已经返回：返回唯一的路是拿到 board.lock，而锁在我们手里。
    assert!(
        !launch_thread.is_finished(),
        "next_launch must still be waiting on board.lock"
    );

    // 主线程此时调用依赖 Inner 和 activity 的方法，必须在短时间内完成。
    let start = std::time::Instant::now();
    let id1 = service.mint_action_id();
    let id2 = service.mint_action_id();
    assert_ne!(id1, id2);
    service.publish_activity(1);
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "Inner / activity must not stall while next_launch waits on board.lock"
    );

    drop(board_lock);
    let outcome = launch_thread.join().unwrap().unwrap();
    assert!(outcome.is_none(), "empty board should return Ok(None)");
}

/// 锁纪律回归：活动登记与 `Inner` 是两把互不嵌套的叶子锁，两位写者并发
/// 各推 30 轮不得死锁、不得互相拖住。
#[test]
fn publish_activity_and_inner_operations_run_concurrently_without_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let service = std::sync::Arc::new(bare_service(dir.path()));

    let s1 = std::sync::Arc::clone(&service);
    let t1 = std::thread::spawn(move || {
        for i in 0..30 {
            s1.publish_activity(i % 4);
        }
    });
    let s2 = std::sync::Arc::clone(&service);
    let t2 = std::thread::spawn(move || {
        for i in 0..30 {
            let action_id = s2.mint_action_id();
            let card_id = CardId::new(format!("card-{i}"));
            s2.remember_pending(&action_id, &card_id, PendingKind::Launch);
            assert!(s2.take_pending(&action_id).is_some());
        }
    });

    t1.join().unwrap();
    t2.join().unwrap();
}

/// 两阶段回滚回归：阶段 2（建 worktree）失败后，卡片必须落盘为 `Failed`、
/// 租约必须还回池子、`Inner` 不得留下残留。
///
/// 三件事少任何一件都会让这张卡和这个槽位永久卡死：不落盘 `Failed` 它就
/// 停在 `Running` 不再被认领；不还租约名额就永远少一个。
#[test]
fn next_launch_rolls_back_state_and_lease_when_worktree_creation_fails() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    // 不是 git 仓库：阶段 2 ensure_worktree 必定失败。
    let project_root = dir.path().join("not-a-git-repo");
    std::fs::create_dir_all(&project_root).unwrap();
    let instance_home = dir.path().join("home/.yi-agent");
    make_ready(&instance_home);

    let service = BoardService::new(
        state_dir.clone(),
        project_root,
        Some(dir.path().join("home")),
    )
    .with_instance_home(Some(instance_home));
    service.enqueue_card_for_test("card-fail");

    // `LaunchClaim` 未实现 `Debug`，用 match 而不是 `expect_err`。
    let error = match service.next_launch(1, chrono::Local::now()) {
        Err(error) => error,
        Ok(_) => panic!("non-git project_root must fail worktree creation"),
    };
    assert!(error.contains("worktree for card-fail failed"), "{error}");

    // 看板中该卡已落盘为 Failed 且附带原因。
    let board = persist::read_board(&state_dir);
    let card = board.get(&CardId::new("card-fail")).unwrap();
    assert_eq!(card.state, CardState::Failed);
    assert!(
        card.detail
            .as_deref()
            .is_some_and(|d| d.contains("worktree for card-fail failed"))
    );

    // Inner 无残留：失败路径在锁外 drop 了租约，没把它塞进 `leases`。
    assert!(service.lock().leases.is_empty());

    // 租约已归还：limit=1 时可再次拿到槽位。`flock` 的释放经内核异步完成，
    // 故有界轮询（同 `lease` / `merge_lock` 自己的用例）。
    let leases_dir = service.leases_dir.as_ref().unwrap().clone();
    assert!(
        wait_until(|| crate::lease::acquire_in(&leases_dir, 1).is_some()),
        "lease slot must be released after stage-2 worktree failure"
    );
}

/// 锁纪律回归：`release_dispatch_resources` 与 `merge_finish` 都必须在
/// `Inner` 之外放 gate / lease，并清掉 holder 记录。
///
/// bd298fd 把 drop 顺序改成「短锁摘出 → 锁外清 holder → 锁外 drop」，这里
/// 钉住结果：返回时 gate 与 lease 都已真正释放（可被重新领取）。
#[test]
fn merge_finish_and_release_dispatch_resources_clear_holder_and_release_gate() {
    let dir = tempfile::tempdir().unwrap();
    let service = bare_service(dir.path());
    let state_dir = service.state_dir.clone();
    let leases_dir = service.leases_dir.as_ref().unwrap().clone();

    let gate = match crate::merge_lock::acquire_with_holder(&state_dir, "card-m1").unwrap() {
        crate::merge_lock::MergeAttempt::Granted(lock) => lock,
        other => panic!("expected Granted, got {other:?}"),
    };
    let lease = crate::lease::acquire_in(&leases_dir, 1).unwrap();
    {
        let mut inner = service.lock();
        inner.merge_gate = Some(gate);
        inner.leases.insert(CardId::new("card-m1"), lease);
    }

    service.release_dispatch_resources("card-m1", "act-1");
    assert!(service.lock().merge_gate.is_none());
    assert!(service.lock().leases.is_empty());
    assert!(crate::merge_lock::read_holder(&state_dir).is_none());
    assert!(
        wait_until(|| crate::lease::acquire_in(&leases_dir, 1).is_some()),
        "the lease slot must be free after release_dispatch_resources"
    );

    // 再测试 merge_finish 的 Released 路径。gate 的释放经内核异步完成，
    // 有界轮询直到真的拿到（不把「还没释放」当成通过）。
    let gate2 = wait_until_merge_gate(&state_dir, "card-m2");
    service.lock().merge_gate = Some(gate2);
    assert_eq!(
        service.merge_finish("card-m2").unwrap(),
        MergeFinish::Released
    );
    assert!(service.lock().merge_gate.is_none());
    assert!(crate::merge_lock::read_holder(&state_dir).is_none());
    assert!(
        wait_until(|| crate::merge_lock::acquire(&state_dir).is_some()),
        "the merge gate must be free after merge_finish released it"
    );
}

/// 有界轮询直到拿到合并闸（`drop` 后的 `flock` 释放是异步的）。
fn wait_until_merge_gate(
    state_dir: &std::path::Path,
    card_id: &str,
) -> crate::merge_lock::MergeLock {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match crate::merge_lock::acquire_with_holder(state_dir, card_id).unwrap() {
            crate::merge_lock::MergeAttempt::Granted(lock) => return lock,
            crate::merge_lock::MergeAttempt::Reclaimed(lock) => return lock,
            crate::merge_lock::MergeAttempt::Busy { .. } => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the merge gate was never released for {card_id}"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn rollback_undelivered_launch_requeues_card_and_releases_lease() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    one_slot_only(&service);

    let action = launched(&service);
    let action_id = match action {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };

    // 此时卡片处于 Running 且无 thread_id，唯一槽位被占用。
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::Running
    );

    service.rollback_undelivered_launch(&action_id);

    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Queued);
    assert!(card.thread_id.is_none());
    assert!(service.lock().pending_actions.is_empty());
    assert!(service.lock().leases.is_empty());

    // 下一拍可以重新认领同一张卡，说明租约和状态都干净恢复。
    let retry = launched(&service);
    assert!(matches!(retry, DriverAction::Launch { card_id, .. } if card_id == "card-1"));
}

#[test]
fn rollback_undelivered_launch_ignores_merge_actions_and_already_bound_cards() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    // 1) Merge 类 pending action 绝不被 rollback 碰。
    service.remember_pending(
        "act-merge-1",
        &CardId::new("card-1"),
        PendingKind::LaunchForMerge,
    );
    service.rollback_undelivered_launch("act-merge-1");
    assert!(
        service.lock().pending_actions.contains_key("act-merge-1"),
        "LaunchForMerge must not be rolled back by launch IPC failure handler"
    );

    // 2) 已经绑定了 thread_id 的 Running 卡不被退回 Queued。
    let action = launched(&service);
    let action_id = match action {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .mark_running("card-1", "thread-already-bound")
        .unwrap();
    service.rollback_undelivered_launch(&action_id);
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(card.thread_id.as_deref(), Some("thread-already-bound"));
}

#[test]
fn unacknowledged_launch_transitions_to_needs_you_and_releases_lease_after_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service =
        service_with_card(&project).with_launch_ack_timeout(std::time::Duration::from_millis(20));
    one_slot_only(&service);

    let action = launched(&service);
    assert!(matches!(action, DriverAction::Launch { .. }));

    // 等待超过 20ms，但前 2 拍（不足 3 拍）不应触发超时回收。
    std::thread::sleep(std::time::Duration::from_millis(30));
    service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::Running
    );
    service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::Running
    );

    // 第 3 拍（且已超 20ms）：转 NeedsYou、写 detail、释放租约。
    service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::NeedsYou);
    assert!(
        card.detail
            .as_deref()
            .is_some_and(|d| d.contains("no acknowledgement from host")),
        "unexpected detail: {:?}",
        card.detail
    );
    assert!(service.lock().pending_actions.is_empty());
    assert!(service.lock().leases.is_empty());
}

#[test]
fn launch_result_arriving_on_expiry_tick_is_consumed_instead_of_expired() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service =
        service_with_card(&project).with_launch_ack_timeout(std::time::Duration::from_millis(10));
    one_slot_only(&service);

    let action_id = match launched(&service) {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };

    std::thread::sleep(std::time::Duration::from_millis(20));
    service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();

    // 第 3 拍刚好带回成功回报：consume_results 先于 reap_expired_launches，必须正常绑定。
    let result = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-just-in-time".to_string()),
        error: None,
        error_code: None,
    };
    service
        .driver_step(&[], &[result], Some(1), &no_caps())
        .unwrap();
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(card.thread_id.as_deref(), Some("thread-just-in-time"));
}

#[test]
fn async_worktree_returns_none_while_preparing_then_launches_once_ready() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project).with_async_worktree(true);
    one_slot_only(&service);

    // 第一拍：worktree 尚未就绪 -> 返回 None，卡片保持 Queued，不占租约。
    let first = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert!(
        first.is_none(),
        "first tick should trigger background prep and return None"
    );
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Queued);
    assert!(service.lock().leases.is_empty());

    // 等待后台建树完成。
    let target = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
    assert!(
        wait_until(|| target.join(".git").exists() && service.lock().worktree_prep.is_none()),
        "background worktree prep should finish"
    );

    // 下一拍：worktree 已就绪 -> 立刻认领并返回 Launch。
    let second = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert!(matches!(second, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"));
}

#[test]
fn async_worktree_prepares_one_card_at_a_time_for_multiple_queued_cards() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project).with_async_worktree(true);
    peak_of(&service, 2);

    // 追加第二张排队卡。
    persist::with_board(&service.state_dir, |board| {
        board.enqueue(
            CardId::new("card-2"),
            PathBuf::from("b.spec.md"),
            PathBuf::from("b.plan.md"),
            at(),
        );
        Ok(())
    })
    .unwrap();

    // 连续触发两拍：第一张在准备时绝不并发为第二张建树。
    assert!(
        service
            .driver_step(&[], &[], Some(0), &no_caps())
            .unwrap()
            .is_none()
    );
    let target1 = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
    let target2 = crate::worktree::worktree_path(&project, &CardId::new("card-2"));
    assert!(
        wait_until(|| target1.join(".git").exists() && service.lock().worktree_prep.is_none()),
        "card-1 worktree should finish first"
    );

    // card-1 启动成功。
    let first = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert!(matches!(first, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"));

    // 下一拍为 card-2 触发后台建树。
    assert!(
        service
            .driver_step(&[], &[], Some(1), &no_caps())
            .unwrap()
            .is_none()
    );
    assert!(
        wait_until(|| target2.join(".git").exists() && service.lock().worktree_prep.is_none()),
        "card-2 worktree should finish next"
    );
    let second = service.driver_step(&[], &[], Some(1), &no_caps()).unwrap();
    assert!(matches!(second, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-2"));
}

#[test]
fn async_worktree_waits_while_prep_in_flight_even_if_dot_git_exists() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project).with_async_worktree(true);
    one_slot_only(&service);

    // 模拟 `git worktree add` 已建出 `<target>/.git` 但仍在检出工作树。
    let target = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
    std::fs::create_dir_all(target.join(".git")).unwrap();
    service.lock().worktree_prep = Some(WorktreePrep {
        card_id: CardId::new("card-1"),
    });

    // 预建在途：即使 `.git` 已存在，本拍也必须等待（不认领、不占租约）。
    let waiting = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert!(
        waiting.is_none(),
        "tick should wait while background prep is in flight"
    );
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Queued);
    assert!(service.lock().leases.is_empty());

    // 预建结束清空槽位后，下一拍看到 `.git` 即可正常认领并 Launch。
    service.lock().worktree_prep = None;
    let launched = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert!(matches!(launched, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"));
}

#[test]
fn async_worktree_failure_marks_queued_card_failed_with_detail() {
    let dir = tempfile::tempdir().unwrap();
    // 刻意不初始化 git 仓库，使 ensure_worktree 必然失败。
    let service = service_with_card(dir.path()).with_async_worktree(true);
    one_slot_only(&service);

    assert!(
        service
            .driver_step(&[], &[], Some(0), &no_caps())
            .unwrap()
            .is_none()
    );
    assert!(
        wait_until(|| {
            service.lock().worktree_prep.is_none()
                && persist::read_board(&service.state_dir)
                    .get(&CardId::new("card-1"))
                    .is_some_and(|c| c.state == CardState::Failed)
        }),
        "failed background worktree prep should mark queued card Failed"
    );
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert!(
        card.detail
            .as_deref()
            .is_some_and(|d| d.contains("worktree for card-1 failed"))
    );
}

// ---- manual stale resume ----

fn listed_card(service: &BoardService, id: &str) -> Value {
    service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("card {id} not on the board"))
}

fn save_observations(service: &BoardService, entries: &[(&str, bool)]) {
    let mut file = crate::observation::ObservationFile::default();
    for (thread_id, alive) in entries {
        file.observe(thread_id, *alive, chrono::Local::now());
    }
    crate::observation::save(&service.state_dir, &file).unwrap();
}

fn save_observation(service: &BoardService, thread_id: &str, alive: bool) {
    save_observations(service, &[(thread_id, alive)]);
}

/// A running implementation card bound to an existing workdir, whose session
/// the host explicitly reports as not loaded (`stale`).
fn service_with_stale_running_card(dir: &std::path::Path) -> (BoardService, PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let service = service_with_card(dir);
    let workdir = dir.join("wt-1");
    std::fs::create_dir_all(&workdir).unwrap();
    service.mark_running("card-1", "thread-1").unwrap();
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    persist::with_board(&service.state_dir, |board| {
        board
            .set_workdir(&CardId::new("card-1"), workdir.clone())
            .map_err(|error| error.to_string())
    })
    .unwrap();
    save_observation(&service, "thread-1", false);
    (service, workdir)
}

/// Queue a stale resume for `card-1` and dispatch it in the next tick.
fn dispatch_stale_resume(service: &BoardService) -> String {
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("a queued stale resume must dispatch");
    match action {
        DriverAction::ResumeAppend {
            action_id, card_id, ..
        } => {
            assert_eq!(card_id, "card-1");
            action_id
        }
        other => panic!("expected ResumeAppend, got {other:?}"),
    }
}

/// Deliver a result for the in-flight stale resume of `card-1`.
fn settle_stale_resume(service: &BoardService, result: DriverResult, alive: bool) {
    service
        .driver_step(
            &[facts("thread-1", true, alive)],
            std::slice::from_ref(&result),
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
}

#[test]
fn resume_stale_denies_invalid_states_and_missing_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    // 1) unknown card
    assert_eq!(
        service.resume_stale("missing").unwrap(),
        ResumeStaleRequest::Denied("unknown card: missing".to_string())
    );

    // 2) a merge card is rejected by kind before its state is even consulted
    persist::with_board(&service.state_dir, |board| {
        board.enqueue_merge(
            CardId::new("merge-1"),
            "feat".to_string(),
            "main".to_string(),
            None,
            at(),
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(
        service.resume_stale("merge-1").unwrap(),
        ResumeStaleRequest::Denied(
            "only implementation cards can be resumed from stale".to_string()
        )
    );

    // 3) queued card
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Denied("card is not running".to_string())
    );

    // 4) running but its session is loaded (not stale)
    let workdir = project.join(".worktrees").join("wt-1");
    std::fs::create_dir_all(&workdir).unwrap();
    service.mark_running("card-1", "thread-1").unwrap();
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    persist::with_board(&service.state_dir, |board| {
        board
            .set_workdir(&CardId::new("card-1"), workdir.clone())
            .map_err(|error| error.to_string())
    })
    .unwrap();
    save_observation(&service, "thread-1", true);
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Denied("card session is not stale".to_string())
    );

    // 5) stale, but its workdir is missing on disk
    save_observation(&service, "thread-1", false);
    std::fs::remove_dir_all(&workdir).unwrap();
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Denied("card workdir does not exist".to_string())
    );

    // 6) stale, but a running card without a workdir is missing its binding
    service.enqueue_card_for_test("card-2");
    persist::with_board(&service.state_dir, |board| {
        board
            .set_thread_id(&CardId::new("card-2"), "thread-2".to_string())
            .map_err(|error| error.to_string())
    })
    .unwrap();
    service
        .set_state("card-2", CardState::Running, None)
        .unwrap();
    save_observations(&service, &[("thread-1", false), ("thread-2", false)]);
    assert_eq!(
        service.resume_stale("card-2").unwrap(),
        ResumeStaleRequest::Denied("card is missing thread_id or workdir".to_string())
    );
    // Nothing was queued by any of the denied requests.
    assert!(service.lock().pending_stale_resumes.is_empty());
    assert_eq!(listed_card(&service, "card-1")["resume_pending"], false);
    assert_eq!(listed_card(&service, "card-2")["resume_pending"], false);
}

#[test]
fn resume_stale_refuses_a_merging_card_and_errors_on_corrupt_merge_records() {
    let root = tempfile::tempdir().unwrap();
    let fresh = |name: &str| {
        let sub = root.path().join(name);
        std::fs::create_dir_all(&sub).unwrap();
        service_with_stale_running_card(&sub).0
    };

    // holder-only (no attempt record): the legacy gate holder is "merging"
    let service = fresh("holder");
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Denied("card is currently merging".to_string())
    );

    // a holder for another card does not block this one
    let service = fresh("other-holder");
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"someone-else","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );

    // Pending / Accepted attempt records mean "merging"
    for (name, phase) in [
        ("pending", crate::merge_attempt::MergePhase::Pending),
        ("accepted", crate::merge_attempt::MergePhase::Accepted),
    ] {
        let service = fresh(name);
        crate::merge_attempt::save(
            &service.state_dir,
            &attempt_bound_to(&service, "card-1", "act-merge", phase),
        )
        .unwrap();
        assert_eq!(
            service.resume_stale("card-1").unwrap(),
            ResumeStaleRequest::Denied("card is currently merging".to_string()),
            "{name}"
        );
    }

    // Uncertain is not a running merge: same rule as `list()`'s `merging`
    let service = fresh("uncertain");
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-merge",
            crate::merge_attempt::MergePhase::Uncertain,
        ),
    )
    .unwrap();
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );

    // a corrupt attempt record must error, never guess "not merging"
    let service = fresh("corrupt-attempt");
    std::fs::write(
        service.state_dir.join(crate::merge_attempt::ATTEMPT_FILE),
        "{ not json",
    )
    .unwrap();
    assert!(service.resume_stale("card-1").is_err());

    // a corrupt holder (with no attempt record) must error as well
    let service = fresh("corrupt-holder");
    std::fs::write(service.state_dir.join("merge.lock.holder"), "{ not json").unwrap();
    assert!(service.resume_stale("card-1").is_err());
}

#[test]
fn resume_stale_queues_idempotently_and_exposes_resume_pending_in_list() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());

    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    assert_eq!(
        service.lock().pending_stale_resumes.len(),
        1,
        "an idempotent request must not enqueue a second entry"
    );
    assert_eq!(listed_card(&service, "card-1")["resume_pending"], true);
    assert_eq!(listed_card(&service, "card-1")["state"], "running");
}

#[test]
fn driver_step_dispatches_resume_append_for_stale_card_and_settles_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let (service, workdir) = service_with_stale_running_card(dir.path());
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("must dispatch ResumeAppend for queued stale resume");
    let DriverAction::ResumeAppend {
        action_id,
        card_id,
        thread_id,
        workdir: dispatched_workdir,
        objective,
        env,
    } = action
    else {
        panic!("expected ResumeAppend, got {action:?}");
    };
    assert_eq!(card_id, "card-1");
    assert_eq!(thread_id, "thread-1");
    assert_eq!(dispatched_workdir, workdir);
    assert_eq!(
        objective,
        crate::tick::stale_resume_objective("card-1", "a.plan.md", "a.spec.md", &service.state_dir)
    );
    assert!(objective.contains("Never merge yourself"), "{objective}");
    assert!(objective.contains("--state-dir"), "{objective}");
    assert_eq!(
        env,
        vec![
            ("SUPERPOWERS_KANBAN_CARD".to_string(), "card-1".to_string()),
            (
                "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
                service.state_dir.to_string_lossy().into_owned()
            ),
        ]
    );
    assert_eq!(
        listed_card(&service, "card-1")["resume_pending"],
        true,
        "an in-flight stale resume is still pending"
    );

    // Re-requesting while the action is in flight stays idempotent.
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    assert!(
        service.lock().pending_stale_resumes.is_empty(),
        "no second queue entry while one is in flight"
    );

    // Settling ok with the matching thread id keeps Running and clears pending.
    let ok = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    };
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[ok],
            Some(1),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(action.is_none(), "queue is empty now: {action:?}");
    let card = listed_card(&service, "card-1");
    assert_eq!(card["state"], "running");
    assert_eq!(card["resume_pending"], false);
    assert_eq!(card["stale"], false);
    assert_eq!(card["session_observation"], "loaded");
}

#[test]
fn stale_resume_failure_transitions_to_needs_you_but_busy_keeps_running() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());

    // 1) busy -> keeps Running, and the user can ask again
    let action_id = dispatch_stale_resume(&service);
    let busy = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error: Some("turn in flight".to_string()),
        error_code: Some("busy".to_string()),
    };
    settle_stale_resume(&service, busy, false);
    let card = listed_card(&service, "card-1");
    assert_eq!(card["state"], "running");
    assert_eq!(card["resume_pending"], false);
    assert!(card["detail"].is_null());

    // 2) restore_failed -> transitions to NeedsYou with detail
    let action_id = dispatch_stale_resume(&service);
    let failed = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error: Some("corrupt transcript".to_string()),
        error_code: Some("restore_failed".to_string()),
    };
    settle_stale_resume(&service, failed, false);
    let card = listed_card(&service, "card-1");
    assert_eq!(card["state"], "needs_you");
    let detail = card["detail"].as_str().unwrap_or("");
    assert!(detail.contains("restore_failed"), "{detail}");
    assert!(detail.contains("corrupt transcript"), "{detail}");
}

#[test]
fn stale_resume_failure_codes_all_hand_the_card_to_human() {
    let root = tempfile::tempdir().unwrap();
    for (index, (code, error_text)) in [
        (Some("thread_not_found"), "no such thread"),
        (Some("workdir_missing"), "workdir gone"),
        (Some("restore_failed"), "corrupt transcript"),
        (Some("delivery_failed"), "turn was not delivered"),
        (Some("something_new"), "mystery failure"),
        (None, "unclassified failure"),
    ]
    .into_iter()
    .enumerate()
    {
        let sub = root.path().join(format!("case-{index}"));
        std::fs::create_dir_all(&sub).unwrap();
        let (service, _workdir) = service_with_stale_running_card(&sub);
        let action_id = dispatch_stale_resume(&service);
        let failed = DriverResult {
            action_id,
            ok: false,
            thread_id: None,
            error: Some(error_text.to_string()),
            error_code: code.map(str::to_string),
        };
        settle_stale_resume(&service, failed, false);
        let card = listed_card(&service, "card-1");
        assert_eq!(card["state"], "needs_you", "{code:?}");
        let detail = card["detail"].as_str().unwrap_or("");
        assert!(detail.contains(error_text), "{code:?}: {detail}");
        assert!(
            detail.contains(code.unwrap_or("none reported")),
            "{code:?}: {detail}"
        );
        assert_eq!(card["resume_pending"], false, "{code:?}");
    }
}

#[test]
fn stale_resume_with_a_mismatched_thread_id_hands_the_card_to_human() {
    for (index, reported) in [Some("thread-other"), None].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join(format!("case-{index}"));
        std::fs::create_dir_all(&sub).unwrap();
        let (service, _workdir) = service_with_stale_running_card(&sub);
        let action_id = dispatch_stale_resume(&service);
        let ok = DriverResult {
            action_id,
            ok: true,
            thread_id: reported.map(str::to_string),
            error: None,
            error_code: None,
        };
        settle_stale_resume(&service, ok, false);
        let card = listed_card(&service, "card-1");
        assert_eq!(card["state"], "needs_you", "{reported:?}");
        assert_eq!(
            card["detail"],
            "the stale resume reported a different thread id than the card's own session",
            "{reported:?}"
        );
    }
}

#[test]
fn a_failed_stale_resume_does_not_overwrite_a_state_the_model_already_set() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    let action_id = dispatch_stale_resume(&service);
    // The model finishes the card before the failure result arrives.
    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    let failed = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error: Some("corrupt transcript".to_string()),
        error_code: Some("restore_failed".to_string()),
    };
    settle_stale_resume(&service, failed, false);
    let card = listed_card(&service, "card-1");
    assert_eq!(card["state"], "awaiting_merge");
    assert!(card["detail"].is_null(), "{card}");
}

#[test]
fn a_host_without_resume_append_hands_a_stale_resume_to_human() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    // A host that only declares `launch` must never get a replacement Launch.
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["launch"]),
        )
        .unwrap();
    assert!(
        action.is_none(),
        "must not fall back to a replacement session: {action:?}"
    );
    let card = listed_card(&service, "card-1");
    assert_eq!(card["state"], "needs_you");
    assert_eq!(
        card["detail"],
        "the host does not declare the resume_append action; \
         open the session manually to continue"
    );
    assert_eq!(card["resume_pending"], false);
}

#[test]
fn stale_resume_respects_the_switch_and_the_machine_budget() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );

    // switch off -> no dispatch, the request stays queued
    let prefs = dir.path().join("home/.yi-agent/preferences.json");
    std::fs::write(&prefs, r#"{"superpowers_kanban":false}"#).unwrap();
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        action.is_none(),
        "a closed switch dispatches nothing: {action:?}"
    );
    assert_eq!(listed_card(&service, "card-1")["resume_pending"], true);

    // switch on again, but the machine is full (default peak 3, 3 reported) -> budget 0
    std::fs::write(&prefs, r#"{"superpowers_kanban":true}"#).unwrap();
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(3),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        action.is_none(),
        "zero budget dispatches nothing: {action:?}"
    );
    assert_eq!(listed_card(&service, "card-1")["resume_pending"], true);

    // budget restored -> dispatches the queued stale resume
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        matches!(action, Some(DriverAction::ResumeAppend { ref card_id, ref thread_id, .. })
            if card_id == "card-1" && thread_id == "thread-1"),
        "{action:?}"
    );
}

#[test]
fn stale_resume_is_dispatched_before_new_launches() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    service.enqueue_card_for_test("card-2");
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("the stale resume precedes next_launch");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, ref thread_id, .. }
            if card_id == "card-1" && thread_id == "thread-1"),
        "{action:?}"
    );
    assert_eq!(state_of(&service, "card-2"), "queued");
}

#[test]
fn a_queued_merge_is_dispatched_before_a_stale_resume() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    // card-2: a stale running implementation card waiting for manual resume.
    let workdir = project.join(".worktrees").join("wt-2");
    std::fs::create_dir_all(&workdir).unwrap();
    service.enqueue_card_for_test("card-2");
    persist::with_board(&service.state_dir, |board| {
        let id = CardId::new("card-2");
        board
            .set_thread_id(&id, "thread-2".to_string())
            .map_err(|error| error.to_string())?;
        board
            .set_workdir(&id, workdir.clone())
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    service
        .set_state("card-2", CardState::Running, None)
        .unwrap();
    save_observation(&service, "thread-2", false);

    service.merge_request("card-1").unwrap();
    assert_eq!(
        service.resume_stale("card-2").unwrap(),
        ResumeStaleRequest::Queued
    );

    let action = service
        .driver_step(
            &[
                facts("thread-1", true, true),
                facts("thread-2", true, false),
            ],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("the queued merge goes first");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );
    assert_eq!(
        listed_card(&service, "card-2")["resume_pending"],
        true,
        "the stale request stays queued behind the merge"
    );
}

#[test]
fn a_stale_resume_settlement_does_not_count_as_a_settled_merge() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    // card-1: stale running.
    let workdir1 = project.join(".worktrees").join("wt-1");
    std::fs::create_dir_all(&workdir1).unwrap();
    persist::with_board(&service.state_dir, |board| {
        let id = CardId::new("card-1");
        board
            .set_thread_id(&id, "thread-1".to_string())
            .map_err(|error| error.to_string())?;
        board
            .set_workdir(&id, workdir1.clone())
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    save_observation(&service, "thread-1", false);
    // card-2: awaiting merge, not queued yet.
    let workdir2 = project.join(".worktrees").join("wt-2");
    std::fs::create_dir_all(&workdir2).unwrap();
    service.enqueue_card_for_test("card-2");
    persist::with_board(&service.state_dir, |board| {
        let id = CardId::new("card-2");
        board
            .set_thread_id(&id, "thread-2".to_string())
            .map_err(|error| error.to_string())?;
        board
            .set_workdir(&id, workdir2.clone())
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();

    // tick 1: dispatch card-1's stale resume while no merge is queued yet.
    let action_id = dispatch_stale_resume(&service);
    // now queue card-2 for merge.
    service.merge_request("card-2").unwrap();
    assert_eq!(state_of(&service, "card-2"), "merge_queued");

    // tick 2: settling the stale resume must not count as a settled merge,
    // so card-2's merge is promoted in this very tick.
    let ok = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    };
    let action = service
        .driver_step(
            &[facts("thread-1", true, true), facts("thread-2", true, true)],
            &[ok],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        matches!(action, Some(DriverAction::ResumeAppend { ref card_id, .. }) if card_id == "card-2"),
        "a settled stale resume must not block the merge queue: {action:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "running");
}

#[test]
fn an_in_flight_stale_resume_does_not_hold_the_merge_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    std::fs::write(
        service.state_dir.join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_bound_to(
            &service,
            "card-1",
            "act-old",
            crate::merge_attempt::MergePhase::Accepted,
        ),
    )
    .unwrap();
    service.recover_merge_attempt_on_startup().unwrap();
    service.set_state("card-1", CardState::Done, None).unwrap();
    // A stale resume is in flight for the same card (unrelated to the merge gate).
    service.remember_pending_with_resume(
        "act-stale",
        &CardId::new("card-1"),
        PendingKind::ResumeForStale,
        "thread-1",
    );

    service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir).unwrap(),
        None,
        "the settled merge must release even while a stale resume is in flight"
    );
    assert!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_none(),
        "the holder is cleared together with the record"
    );
}

/// A stale resume consumes one global machine slot from the moment it is
/// dispatched (like the merge path) and keeps it across follow-up ticks that
/// carry no result yet: `reconcile_leases` must not reclaim it while the host
/// still reports the session as unloaded (`stale`).
#[test]
fn a_stale_resume_holds_a_machine_slot_while_it_is_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    one_slot_only(&service);
    let leases_dir = service.leases_dir.clone().expect("tests inject a home");
    let card = CardId::new("card-1");

    // Dispatching the stale resume takes the only machine slot.
    let action_id = dispatch_stale_resume(&service);
    assert!(
        lease::acquire_in(&leases_dir, 1).is_none(),
        "the in-flight stale resume must hold the machine slot"
    );
    assert!(
        service.lock().leases.contains_key(&card),
        "the slot must be recorded in the service's lease table"
    );

    // A later tick with no result and the session still unloaded must not
    // reclaim that slot: the host has not yet reported the resumed turn alive.
    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(action.is_none(), "nothing else to dispatch: {action:?}");
    assert!(
        lease::acquire_in(&leases_dir, 1).is_none(),
        "reconcile_leases must not reclaim the slot of an in-flight stale resume"
    );
    assert!(service.lock().leases.contains_key(&card));

    // Host now reports the resumed turn alive and busy; settling `ok` leaves
    // the card Running and the live session keeps its slot.
    let ok = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error: None,
        error_code: None,
    };
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[ok],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "running");
    assert!(
        lease::acquire_in(&leases_dir, 1).is_none(),
        "a live busy session keeps its slot"
    );
}

/// When every machine slot is taken, a stale resume must not be dispatched
/// without accounting: the request stays queued (not skipped) and retries on
/// a later tick once a slot frees up.
#[test]
fn a_full_machine_keeps_a_stale_resume_queued_without_a_slot() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    one_slot_only(&service);
    let leases_dir = service.leases_dir.clone().expect("tests inject a home");
    // Another holder already occupies the only slot on this machine.
    let other_holder = lease::acquire_in(&leases_dir, 1).expect("test holds the only slot");
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );

    let action = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        action.is_none(),
        "no slot -> no dispatch (must not dispatch without quota accounting): {action:?}"
    );
    assert_eq!(
        listed_card(&service, "card-1")["resume_pending"],
        true,
        "the request stays queued, not dropped"
    );
    assert!(
        service
            .lock()
            .pending_stale_resumes
            .contains(&CardId::new("card-1")),
        "the request goes back to the front of the queue"
    );

    // Once the other holder lets go, the next tick dispatches it.
    drop(other_holder);
    let dispatched = wait_until(|| {
        matches!(
            service
                .driver_step(
                    &[facts("thread-1", true, false)],
                    &[],
                    Some(0),
                    &caps(&["resume_append"]),
                )
                .unwrap(),
            Some(DriverAction::ResumeAppend { ref card_id, .. }) if card_id == "card-1"
        )
    });
    assert!(
        dispatched,
        "a queued stale resume must dispatch once a machine slot is free"
    );
}

/// Settlement keeps the slot accounting honest: `busy` hands the slot to the
/// live (busy) session that is now running the turn, and a failure hands the
/// card to `needs_you` so the stale card's lease is released on reconcile.
#[test]
fn stale_resume_settlement_keeps_or_releases_the_machine_slot() {
    // 1) busy: card stays Running; the resumed session is observed alive+busy
    //    and therefore keeps the lease until it is no longer alive.
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    one_slot_only(&service);
    let leases_dir = service.leases_dir.clone().expect("tests inject a home");
    let action_id = dispatch_stale_resume(&service);
    let busy = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error: Some("turn in flight".to_string()),
        error_code: Some("busy".to_string()),
    };
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[busy],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert_eq!(state_of(&service, "card-1"), "running");
    assert_eq!(listed_card(&service, "card-1")["resume_pending"], false);
    assert!(
        lease::acquire_in(&leases_dir, 1).is_none(),
        "a busy session that is alive keeps its slot"
    );

    // The session unloads again (stale) with no resume in flight: the
    // existing reconcile rules release the stale Running card's lease.
    service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        wait_until(|| lease::acquire_in(&leases_dir, 1).is_some()),
        "a stale Running card with no in-flight resume must release its slot"
    );

    // 2) failure: card goes to needs_you and its slot is released.
    let dir2 = tempfile::tempdir().unwrap();
    let (service2, _workdir2) = service_with_stale_running_card(dir2.path());
    one_slot_only(&service2);
    let leases_dir2 = service2.leases_dir.clone().expect("tests inject a home");
    let action_id = dispatch_stale_resume(&service2);
    let failed = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error: Some("corrupt transcript".to_string()),
        error_code: Some("restore_failed".to_string()),
    };
    settle_stale_resume(&service2, failed, false);
    assert_eq!(state_of(&service2, "card-1"), "needs_you");
    assert!(
        wait_until(|| lease::acquire_in(&leases_dir2, 1).is_some()),
        "a card handed to human must release its machine slot"
    );
}
