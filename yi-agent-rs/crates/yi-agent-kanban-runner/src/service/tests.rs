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

/// `merge_request` 的准入判据与排队语义（同构分支表驱动）：只有
/// `awaiting_merge` 能入队，其它状态与未知卡一律 `Denied`（话里带出当前
/// 状态或 `not awaiting_merge`）；入队只写 `merge_queued` 一个状态，重复申请
/// 幂等且**不拿门**。
#[test]
fn merge_request_admission_and_queueing_contract() {
    // 1) 拒绝分支：状态不对 / 未知卡。
    for (label, setup, expected) in [
        (
            "queued implementation card is denied",
            (|_s: &BoardService| {}) as fn(&BoardService),
            "not awaiting_merge",
        ),
        (
            "running card is denied",
            (|s: &BoardService| {
                s.set_state("card-1", CardState::Running, None).unwrap();
            }) as fn(&BoardService),
            "not awaiting_merge",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        setup(&service);
        match service.merge_request("card-1").unwrap() {
            MergeRequest::Denied(reason) => assert!(reason.contains(expected), "{label}: {reason}"),
            other => panic!("{label}: expected Denied, got {other:?}"),
        }
    }
    {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        assert!(
            matches!(
                service.merge_request("nope").unwrap(),
                MergeRequest::Denied(_)
            ),
            "an unknown card is denied, not an error"
        );
    }

    // 2) 通过分支：排队、第二个卡、幂等、入队不碰门。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, source) = service_with_awaiting_card(&project);
    git_run(&project, &["branch", &source]);
    assert_eq!(
        service.merge_request("card-1").unwrap(),
        MergeRequest::Queued { position: 0 }
    );
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_none(),
        "queueing must not take the gate"
    );
    assert_eq!(
        service.merge_request("card-1").unwrap(),
        MergeRequest::Queued { position: 0 },
        "asking twice must not move the card to the back of the queue"
    );
    service.enqueue_card_for_test("card-2");
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    assert_eq!(
        service.merge_request("card-2").unwrap(),
        MergeRequest::Queued { position: 1 },
        "a second card must be able to queue: queueing takes no lock"
    );
    assert_eq!(state_of(&service, "card-2"), "merge_queued");
}

/// `merge_cancel` / `merge_finish` 的边界：取消只在 `merge_queued` 上生效并
/// 清掉队列时间戳；`merge_finish` 只放门从不动状态，按「真释放 / 清死人
/// 残留 / 本来就没占」三种输入给出对应返回值。
#[test]
fn merge_cancel_and_finish_boundaries() {
    // 1) merge_cancel：排队中可退，已开跑则拒绝。
    {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, source) = service_with_awaiting_card(&project);
        git_run(&project, &["branch", &source]);
        service.merge_request("card-1").unwrap();
        assert_eq!(state_of(&service, "card-1"), "merge_queued");
        service.merge_cancel("card-1").unwrap();
        assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
        assert!(
            listed_card(&service, "card-1")["merge_queued_at"].is_null(),
            "the timestamp must be cleared too"
        );
    }
    {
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

    // 2) merge_finish：真持有 → Released 且门可再次拿到、状态一动不动。
    {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, source) = service_with_awaiting_card(&project);
        git_run(&project, &["branch", &source]);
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
        assert_eq!(state_of(&service, "card-1"), "awaiting_merge");
        assert!(
            wait_until(|| matches!(
                crate::merge_lock::acquire_with_holder(&service.state_dir, "other"),
                Ok(crate::merge_lock::MergeAttempt::Granted(_))
            )),
            "the gate must be free after merge_finish"
        );
    }

    // 3) merge_finish：死人残留 holder → Cleared 并清掉记录；本来没占 → Cleared。
    for (label, write_holder) in [("dead holder", true), ("nothing held", false)] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        if write_holder {
            std::fs::write(
                service.state_dir.join("merge.lock.holder"),
                r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
            )
            .unwrap();
        }
        assert_eq!(
            service.merge_finish("card-1").unwrap(),
            MergeFinish::Cleared,
            "{label}"
        );
        assert!(
            crate::merge_lock::read_holder(&service.state_dir).is_none(),
            "{label}: a dead holder's note must not outlive it"
        );
    }
}

/// 直接读盘上那张卡的持久字段（`merge_priority` 这类不进 `list` 的内部事实）。
fn stored_card(service: &BoardService, id: &str) -> yi_agent_kanban_core::card::Card {
    persist::load_board_strict(&service.state_dir.join("board.json"))
        .unwrap()
        .get(&CardId::new(id))
        .unwrap_or_else(|| panic!("card {id} not on the board"))
        .clone()
}

/// 给后加的一张卡绑上真实开发树与指定 thread，让它能被合并队列正常推进。
fn bind_merge_card(service: &BoardService, project: &std::path::Path, id: &str, thread_id: &str) {
    let card_id = CardId::new(id);
    let branch = format!("kanban/{}", crate::worktree::slugify(&card_id));
    let tree = crate::worktree::ensure_worktree(project, &card_id, &branch).unwrap();
    persist::with_board(&service.state_dir, |board| {
        board
            .set_workdir(&card_id, tree)
            .map_err(|error| error.to_string())?;
        board
            .set_thread_id(&card_id, thread_id.to_string())
            .map_err(|error| error.to_string())
    })
    .unwrap();
}

#[test]
fn merge_prioritize_moves_card_to_front_and_preserves_merge_queued_at() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    for (id, thread_id) in [("a", "thread-a"), ("b", "thread-b"), ("c", "thread-c")] {
        service.enqueue_card_for_test(id);
        bind_merge_card(&service, &project, id, thread_id);
        service
            .set_state(id, CardState::AwaitingMerge, None)
            .unwrap();
    }
    for id in ["a", "b", "c"] {
        service.merge_request(id).unwrap();
    }
    assert_eq!(merge_position_of(&service, "a"), json!(1));
    assert_eq!(merge_position_of(&service, "b"), json!(2));
    assert_eq!(merge_position_of(&service, "c"), json!(3));

    let c_queued_at = listed_card(&service, "c")["merge_queued_at"].clone();
    assert_eq!(service.merge_prioritize("c").unwrap(), 0);
    assert_eq!(merge_position_of(&service, "c"), json!(1));
    assert_eq!(merge_position_of(&service, "a"), json!(2));
    assert_eq!(merge_position_of(&service, "b"), json!(3));
    assert_eq!(
        listed_card(&service, "c")["merge_queued_at"],
        c_queued_at,
        "prioritizing must not rewrite the real enqueue time"
    );

    assert_eq!(service.merge_prioritize("b").unwrap(), 0);
    assert_eq!(merge_position_of(&service, "b"), json!(1));
    assert_eq!(merge_position_of(&service, "c"), json!(2));
    assert_eq!(merge_position_of(&service, "a"), json!(3));

    let action = resume_action(&service, &[]).expect("the queue head starts merging");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "b"),
        "promote_merge_queue must pick the prioritized head B: {action:?}"
    );
}

#[test]
fn merge_prioritize_is_idempotent_for_head_and_rejects_non_queued_cards() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    for id in ["a", "b"] {
        service.enqueue_card_for_test(id);
        service
            .set_state(id, CardState::AwaitingMerge, None)
            .unwrap();
    }
    service.merge_request("a").unwrap();
    service.merge_request("b").unwrap();

    assert_eq!(
        service.merge_prioritize("a").unwrap(),
        0,
        "the head is already first"
    );
    assert_eq!(
        stored_card(&service, "a").merge_priority,
        None,
        "prioritizing the head must be idempotent and leave merge_priority untouched"
    );
    assert_eq!(merge_position_of(&service, "a"), json!(1));

    service.enqueue_card_for_test("d");
    service
        .set_state("d", CardState::AwaitingMerge, None)
        .unwrap();
    let error = service.merge_prioritize("d").unwrap_err();
    assert!(
        error.contains("not merge_queued"),
        "an awaiting_merge card cannot be prioritized: {error}"
    );

    service.set_state("b", CardState::Running, None).unwrap();
    let error = service.merge_prioritize("b").unwrap_err();
    assert!(
        error.contains("not merge_queued"),
        "a running card cannot be prioritized: {error}"
    );

    let error = service.merge_prioritize("nope").unwrap_err();
    assert!(
        error.contains("unknown card"),
        "an unknown card is rejected: {error}"
    );
}

#[test]
fn merge_cancel_clears_merge_priority_so_re_request_goes_to_back() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    for id in ["a", "b", "c"] {
        service.enqueue_card_for_test(id);
        service
            .set_state(id, CardState::AwaitingMerge, None)
            .unwrap();
        service.merge_request(id).unwrap();
    }
    assert_eq!(service.merge_prioritize("c").unwrap(), 0);
    assert_eq!(merge_position_of(&service, "c"), json!(1));

    service.merge_cancel("c").unwrap();
    assert_eq!(state_of(&service, "c"), "awaiting_merge");
    assert_eq!(
        stored_card(&service, "c").merge_priority,
        None,
        "cancelling must clear the priority pin"
    );

    assert_eq!(
        service.merge_request("c").unwrap(),
        MergeRequest::Queued { position: 2 },
        "re-requested card lands behind both queued cards"
    );
    assert_eq!(merge_position_of(&service, "c"), json!(3));
    assert_eq!(merge_position_of(&service, "a"), json!(1));
    assert_eq!(merge_position_of(&service, "b"), json!(2));
}

#[test]
fn busy_merge_requeue_preserves_merge_priority() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.enqueue_card_for_test("card-2");
    bind_merge_card(&service, &project, "card-2", "thread-2");
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-1").unwrap();
    service.merge_request("card-2").unwrap();
    assert_eq!(
        service.merge_prioritize("card-2").unwrap(),
        0,
        "card-2 jumps ahead of card-1"
    );
    assert_eq!(merge_position_of(&service, "card-2"), json!(1));
    assert_eq!(merge_position_of(&service, "card-1"), json!(2));

    let action = resume_action(
        &service,
        &[facts("thread-1", true, true), facts("thread-2", true, true)],
    )
    .expect("the prioritized card must be dispatched first");
    let DriverAction::ResumeAppend {
        action_id, card_id, ..
    } = &action
    else {
        panic!("expected a resume action, got {action:?}");
    };
    assert_eq!(card_id, "card-2");

    let busy = DriverResult {
        action_id: action_id.clone(),
        ok: false,
        thread_id: None,
        error: Some("the session is busy".to_string()),
        error_code: Some("busy".to_string()),
    };
    service
        .driver_step(&[], &[busy], Some(0), &caps(&["resume_append"]))
        .unwrap();

    assert_eq!(state_of(&service, "card-2"), "merge_queued");
    assert_eq!(
        merge_position_of(&service, "card-2"),
        json!(1),
        "a busy requeue must restore the priority pin so B stays ahead of A"
    );
    assert_eq!(merge_position_of(&service, "card-1"), json!(2));
    assert!(
        stored_card(&service, "card-2").merge_priority.is_some(),
        "the priority pin itself must survive the busy requeue"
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

/// 全机预算口径（表驱动）：峰值来自全局日历；宿主上报的全机在跑数
/// `sessions` **已经包含**本看板那张卡，不得再减一次；旧宿主缺字段退回
/// 全机租约池口径；超过峰值饱和为 0，绝不能下溢。
#[test]
fn whole_machine_budget_is_table_driven() {
    for (label, peak, sessions, already_running, expected_launch) in [
        (
            "sessions at the peak leave no room",
            4u16,
            Some(4u32),
            false,
            false,
        ),
        (
            "one free slot lets the queue head start",
            5,
            Some(4),
            false,
            true,
        ),
        (
            "a running card already counted by the host is not subtracted twice",
            4,
            Some(4),
            true,
            false,
        ),
        (
            "a host that does not report sessions falls back to the lease pool",
            4,
            None,
            false,
            true,
        ),
        (
            "sessions above the peak saturate to zero",
            2,
            Some(7),
            false,
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        service.enqueue_card_for_test("card-2");
        peak_of(&service, peak);
        let threads = if already_running {
            let claim = service.next_launch(peak as usize, at()).unwrap().unwrap();
            service.mark_running(&claim.card_id, "thread-1").unwrap();
            assert_eq!(service.board_running_count(), 1, "{label}");
            busy(&["thread-1"])
        } else {
            Vec::new()
        };
        let action = service
            .driver_step(&threads, &[], sessions, &no_caps())
            .unwrap();
        assert_eq!(
            matches!(action, Some(DriverAction::Launch { ref card_id, .. }) if card_id == "card-1"),
            expected_launch,
            "{label}: {action:?}"
        );
        assert_eq!(
            state_of(&service, "card-1"),
            if expected_launch || already_running {
                "running"
            } else {
                "queued"
            },
            "{label}"
        );
        assert_eq!(state_of(&service, "card-2"), "queued", "{label}");
    }
}

/// 合并有自己的名额（`merge-slot.lock`）：开发余量为 0、开发池一个空位都没有，
/// 已 `merge_queued` 的队首照样开局。
///
/// 旧行为把合并塞进开发池（`slot-0..slot-(limit-1).lock`）并要求 `budget > 0`，
/// 于是「开发名额全被占满」时已经完工的卡永远排不上队——正是本需求要修的饥饿。
/// 合并在自己的名额里跑，只保留「全机至多一次合并」这一条不变式。
#[test]
fn the_merge_queue_promotes_even_when_dev_budget_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let peak = 2u16;
    peak_of(&service, peak);
    // 峰值个开发名额全被占满（模拟两张实现卡正在跑）。
    let leases_dir = service.leases_dir.clone().expect("tests inject a home");
    let _dev_slots: Vec<_> = (0..peak)
        .map(|_| lease::acquire_in(&leases_dir, peak as usize).expect("a dev slot"))
        .collect();
    assert!(
        lease::acquire_in(&leases_dir, peak as usize).is_none(),
        "the dev pool is full"
    );
    service.merge_request("card-1").unwrap();
    assert_eq!(state_of(&service, "card-1"), "merge_queued");

    // 全机 `peak` 个会话在跑（开发余量 0）+ 开发池满员：队首照样开局。
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(peak as u32),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("the queue head starts even when the dev budget is full");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    let holder = crate::merge_lock::read_holder(&service.state_dir).expect("holder");
    assert_eq!(holder.card_id, "card-1");
    assert!(
        lease::acquire_merge_slot_in(&leases_dir).is_none(),
        "the merge slot is taken while the merge runs"
    );
}

/// 全局不变式：一个项目同时至多一次合并。
///
/// 两张都在 `merge_queued`，第一张拿到合并锁 + 唯一的合并名额后，第二张必须原地等。
#[test]
fn only_one_merge_runs_at_a_time_even_with_multiple_merge_queued_cards() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let leases_dir = service.leases_dir.clone().expect("tests inject a home");
    // 两张都排进合并队列（card-1 来自夹具，card-2 现造）。
    service.enqueue_card_for_test("card-2");
    bind_merge_card(&service, &project, "card-2", "thread-2");
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-1").unwrap();
    service.merge_request("card-2").unwrap();
    assert_eq!(state_of(&service, "card-1"), "merge_queued");
    assert_eq!(state_of(&service, "card-2"), "merge_queued");

    // 第一张开局：拿到合并锁与唯一的合并名额。
    let idle = [facts("thread-1", true, true), facts("thread-2", true, true)];
    let action = resume_action(&service, &idle).expect("the queue head starts");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    assert_eq!(state_of(&service, "card-2"), "merge_queued");
    assert!(
        lease::acquire_merge_slot_in(&leases_dir).is_none(),
        "the only merge slot is taken"
    );

    // 下一拍：第二张绝不许同时开跑。
    let action = resume_action(
        &service,
        &[
            facts("thread-1", false, true),
            facts("thread-2", true, true),
        ],
    );
    assert!(action.is_none(), "a second merge must wait: {action:?}");
    assert_eq!(
        state_of(&service, "card-2"),
        "merge_queued",
        "the second merge card must stay queued"
    );
    assert_eq!(state_of(&service, "card-1"), "running");
    let holder = crate::merge_lock::read_holder(&service.state_dir).expect("holder");
    assert_eq!(
        holder.card_id, "card-1",
        "only one holder may exist per project"
    );
}

/// 正在跑的合并回合也计在宿主上报的全机会话数里，但**不再吃开发名额**：
/// 不减掉它，一次在跑的合并就会顶掉一张本该能起的新卡。
#[test]
fn active_merge_card_does_not_steal_dev_launch_budget() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let peak = 2u16;
    peak_of(&service, peak);
    service.merge_request("card-1").unwrap();
    // 第一拍：合并开局。
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("the merge turn starts");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );

    // 第二拍：全机满员（峰值 2），其中一个正是这次合并回合（观测说它活着且正忙）。
    // 开发名额应当是「峰值 − 1」：另一张排队卡必须照常起。
    service.enqueue_card_for_test("card-2");
    let action = service
        .driver_step(
            &busy(&["thread-1"]),
            &[],
            Some(peak as u32),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        matches!(action, Some(DriverAction::Launch { ref card_id, .. }) if card_id == "card-2"),
        "the running merge turn must not eat the dev budget: {action:?}"
    );
    assert_eq!(state_of(&service, "card-2"), "running");
}

/// `reconcile_leases` 不得把「正在合并的那张卡」当成活着的开发卡往开发池里补领
/// 一份名额：合并占用的是自己的名额（`merge-slot.lock`），再占一个开发位就是双扣。
#[test]
fn reconcile_leases_does_not_pull_active_merge_card_into_dev_slots() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    one_slot_only(&service);
    let leases_dir = service.leases_dir.clone().expect("tests inject a home");
    service.merge_request("card-1").unwrap();
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("the merge turn starts");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );
    assert!(
        service.lock().leases.is_empty(),
        "the merge turn holds no dev slot"
    );
    assert!(
        lease::acquire_merge_slot_in(&leases_dir).is_none(),
        "the merge slot is held"
    );

    // 下一拍：观测说这张合并卡的会话活着且正忙。补领逻辑对这一张必须视而不见。
    let action = service
        .driver_step(
            &busy(&["thread-1"]),
            &[],
            Some(2),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(action.is_none(), "nothing else to dispatch: {action:?}");
    assert!(
        service.lock().leases.is_empty(),
        "reconcile_leases must not re-adopt a merging card into the dev slot pool"
    );
    assert!(
        wait_until(|| lease::acquire_in(&leases_dir, 1).is_some()),
        "the only dev slot stays free for development"
    );
    assert!(
        lease::acquire_merge_slot_in(&leases_dir).is_none(),
        "the merge slot stays held while the merge is in flight"
    );
}

/// 看板被暂停（`yi-agent kanban off` ↔ 项目层 `superpowers_kanban:false`）时，
/// 合并队列也一起停：不派动作、不占合并锁、不占合并名额、不动队列。
#[test]
fn paused_board_still_blocks_merge_promotion() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    service.merge_request("card-1").unwrap();
    let prefs = yi_agent_kanban_core::layout::project_preferences_path(&service.state_dir);
    std::fs::create_dir_all(prefs.parent().unwrap()).unwrap();
    std::fs::write(&prefs, r#"{"superpowers_kanban":false}"#).unwrap();

    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap();
    assert!(
        action.is_none(),
        "a paused board dispatches nothing: {action:?}"
    );
    assert_eq!(
        state_of(&service, "card-1"),
        "merge_queued",
        "the queue head stays queued while the board is paused"
    );
    assert!(
        crate::merge_lock::read_holder(&service.state_dir).is_none(),
        "no merge lock may be taken while the board is paused"
    );
    assert!(
        matches!(crate::merge_attempt::read(&service.state_dir), Ok(None)),
        "no merge attempt record may be written while the board is paused"
    );
    assert!(
        service.lock().merge_lease.is_none(),
        "no merge slot may be taken while the board is paused"
    );

    // 恢复看板：队首照常开局（暂停只拦派发，不丢队列）。
    std::fs::write(&prefs, r#"{"superpowers_kanban":true}"#).unwrap();
    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("the queue head starts once the board is unpaused");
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

/// 合并卡即便被旧数据或人工 `state queued` 放回 `Queued`，也绝不被普通
/// `next_launch` / `driver_step` 认领：它只能走合并队列（`merge_gate` +
/// attempt 记录），任何绕过安全门的普通启动通路都必须把它留在原地。
#[test]
fn ordinary_next_launch_never_claims_a_merge_card_even_in_queued() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let state_dir = project.join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut board = Board::new();
    board.enqueue_merge(
        CardId::new("merge-1"),
        "feat/manual".into(),
        "main".into(),
        None,
        at(),
    );
    board
        .transition(&CardId::new("merge-1"), CardState::Queued)
        .unwrap();
    persist::save_board(&state_dir.join("board.json"), &board).unwrap();
    let service = BoardService::new(state_dir, project.clone(), Some(dir.path().join("home")))
        .with_instance_home(Some(dir.path().join("home/.yi-agent")));
    make_ready(&dir.path().join("home/.yi-agent"));

    // 只有一张 `Queued` 合并卡：普通认领通路不取它，driver_step 也不派动作。
    assert!(
        service.next_launch(1, at()).unwrap().is_none(),
        "a Queued merge card must never be claimed by the ordinary launch path"
    );
    let action = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
    assert!(
        action.is_none(),
        "driver_step must not launch it: {action:?}"
    );
    assert_eq!(state_of(&service, "merge-1"), "queued");

    // 后面排一张实现卡：合并卡被跳过，不钉死队列，也仍留在 `Queued`。
    service.enqueue_card_for_test("card-next");
    let claim = service
        .next_launch(1, at())
        .unwrap()
        .expect("the implementation card behind the merge card");
    assert_eq!(claim.card_id, "card-next");
    assert_eq!(
        state_of(&service, "merge-1"),
        "queued",
        "the merge card must stay Queued, never Running"
    );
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
        merge_priority: None,
        reason: None,
    }
}

/// 启动时的合并安全恢复（表驱动）：`Pending` 残留按「卡片是否收尾 + 主仓库
/// 是否干净」决定自动清掉还是转 `Uncertain`；孤儿 holder 与坏记录绝不静默丢弃。
#[test]
fn startup_merge_recovery_outcomes_are_table_driven() {
    use crate::merge_attempt::MergePhase;
    enum Expect {
        Cleared,
        Blocked {
            needle: &'static str,
            record_phase: Option<MergePhase>,
        },
        CorruptRecord,
    }
    type Setup = fn(&BoardService, &std::path::Path);
    let cases: [(&str, Setup, Expect); 5] = [
        (
            "pending record on a still-running card turns uncertain naming the card",
            |service, _project| {
                service
                    .set_state("card-1", CardState::Running, None)
                    .unwrap();
                crate::merge_attempt::save(
                    &service.state_dir,
                    &attempt_for("card-1", "act-old", MergePhase::Pending),
                )
                .unwrap();
            },
            Expect::Blocked {
                needle: "Running",
                record_phase: Some(MergePhase::Uncertain),
            },
        ),
        (
            "pending record on a settled card with a clean repo auto-clears",
            |service, _project| {
                service
                    .set_state("card-1", CardState::Running, None)
                    .unwrap();
                service.set_state("card-1", CardState::Done, None).unwrap();
                crate::merge_attempt::save(
                    &service.state_dir,
                    &attempt_bound_to(service, "card-1", "act-old", MergePhase::Pending),
                )
                .unwrap();
                std::fs::write(
                    service.state_dir.join("merge.lock.holder"),
                    r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
                )
                .unwrap();
            },
            Expect::Cleared,
        ),
        (
            "pending record on a settled card with index.lock turns uncertain naming the marker",
            |service, project| {
                service
                    .set_state("card-1", CardState::Running, None)
                    .unwrap();
                service.set_state("card-1", CardState::Done, None).unwrap();
                crate::merge_attempt::save(
                    &service.state_dir,
                    &attempt_bound_to(service, "card-1", "act-old", MergePhase::Pending),
                )
                .unwrap();
                std::fs::write(project.join(".git/index.lock"), b"").unwrap();
            },
            Expect::Blocked {
                needle: "index.lock",
                record_phase: Some(MergePhase::Uncertain),
            },
        ),
        (
            "orphan holder without a record blocks until confirmed by hand",
            |service, _project| {
                std::fs::write(
                    service.state_dir.join("merge.lock.holder"),
                    r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
                )
                .unwrap();
            },
            Expect::Blocked {
                needle: "holder",
                record_phase: None,
            },
        ),
        (
            "corrupt record errors and is never silently discarded",
            |service, _project| {
                std::fs::write(service.state_dir.join("merge.attempt.json"), b"{").unwrap();
            },
            Expect::CorruptRecord,
        ),
    ];
    for (label, setup, expect) in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, _source) = service_with_merge_bound_card(&project);
        setup(&service, &project);
        match expect {
            Expect::Cleared => {
                let outcome = service.recover_merge_attempt_on_startup().unwrap();
                assert_eq!(
                    outcome, None,
                    "{label}: a settled card on a clean repo needs no one"
                );
                assert_eq!(
                    crate::merge_attempt::read(&service.state_dir).unwrap(),
                    None,
                    "{label}"
                );
                assert_eq!(
                    crate::merge_lock::read_holder_strict(&service.state_dir).unwrap(),
                    None,
                    "{label}: the orphan holder must be cleared with the record"
                );
            }
            Expect::Blocked {
                needle,
                record_phase,
            } => {
                let reason = service
                    .recover_merge_attempt_on_startup()
                    .unwrap()
                    .unwrap_or_else(|| panic!("{label}: a blocking state must be reported"));
                assert!(reason.contains("card-1"), "{label}: {reason}");
                assert!(reason.contains(needle), "{label}: {reason}");
                if let Some(phase) = record_phase {
                    let record = crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .unwrap_or_else(|| panic!("{label}: the record stays as evidence"));
                    assert_eq!(record.phase, phase, "{label}");
                }
            }
            Expect::CorruptRecord => {
                assert!(
                    service.recover_merge_attempt_on_startup().is_err(),
                    "{label}"
                );
                assert!(
                    service.recover_merge_attempt_on_startup().is_err(),
                    "{label}: repeated startup must still refuse"
                );
                assert_eq!(
                    std::fs::read(service.state_dir.join("merge.attempt.json")).unwrap(),
                    b"{",
                    "{label}: a corrupt record is never silently discarded"
                );
            }
        }
    }
}

/// 隐患 #1（spec §1 / §3.1 / §4.3）：启动结算 `settle_pending_attempt_on_startup`
/// 只在 CAS **确实删掉了自己那条**记录时才允许清 holder；记录已经换了归属
/// 时 holder 属于别人，碰它就是把别人的安全门拆了。
///
/// 竞态用命名管道做成确定性的：把 `board.json` 换成 FIFO，结算读看板的那一下
/// 会停在读上；并发写手**先**把 `merge.attempt.json` 换成另一张卡的记录、
/// **再**关闭管道写端放行。于是「读完看板才发现记录已换主」这一真实时序被
/// 逐字重演：没有第二条时间线能把它变成绿，也不靠 sleep 赌快慢。
///
/// 两行分别走两条分支：主仓库干净（`clear_if_matches` 返回 `false` 后今天仍
/// 无条件 `clear_holder`）与主仓库有 git 事务（`demote_pending_attempt` →
/// `mark_merge_uncertain` 裸 `save` 覆盖他卡记录）。两条都不能碰他卡记录，
/// 也都不能清 holder。
///
/// FIFO 只在 Unix 上可用；Windows 上同一条不变量由 `MergeJournal` 的 CAS
/// 语义单测覆盖。
#[cfg(unix)]
#[test]
fn startup_settle_never_touches_a_foreign_attempt_or_its_holder() {
    use crate::merge_attempt::MergePhase;
    for (label, dirty_repo) in [
        ("clean repo: the CAS miss must not clear the holder", false),
        (
            "dirty repo: demoting must not overwrite another card's attempt",
            true,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, _source) = service_with_merge_bound_card(&project);
        service
            .set_state("card-1", CardState::Running, None)
            .unwrap();
        service.set_state("card-1", CardState::Done, None).unwrap();
        crate::merge_attempt::save(
            &service.state_dir,
            &attempt_bound_to(&service, "card-1", "act-old", MergePhase::Pending),
        )
        .unwrap();
        std::fs::write(
            service.state_dir.join("merge.lock.holder"),
            r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
        )
        .unwrap();
        if dirty_repo {
            std::fs::write(project.join(".git/index.lock"), b"").unwrap();
        }
        let board_path = service.state_dir.join("board.json");
        let board_text = std::fs::read_to_string(&board_path).unwrap();
        let foreign = attempt_for("card-2", "act-new", MergePhase::Pending);
        let writer = pause_next_board_read(&board_path, board_text, move |state_dir| {
            crate::merge_attempt::save(&state_dir, &foreign).unwrap();
        });
        // 结局由盘上的证据回答，不依赖返回值：修正后的口径既可能忽略、
        // 也可能报一句阻塞原因，两种都不该动别人的记录。
        let _ = service.recover_merge_attempt_on_startup();
        writer.join().unwrap();
        let record = crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .unwrap_or_else(|| panic!("{label}: the replacement attempt must survive"));
        assert_eq!(
            record.card_id, "card-2",
            "{label}: a foreign attempt must not be deleted or rewritten"
        );
        assert_eq!(
            record.action_id, "act-new",
            "{label}: a foreign attempt must not be deleted or rewritten"
        );
        assert!(
            crate::merge_lock::read_holder_strict(&service.state_dir)
                .unwrap()
                .is_some(),
            "{label}: a holder whose attempt was already replaced must not be cleared"
        );
    }
}

/// 把 `board.json` 换成命名管道，让下一次对它的读停住，直到并发方把世界改完。
///
/// 并发闭包在**关闭管道写端之前**执行：读者拿到的是旧看板、却面对一份被改过的
/// 状态文件——与真实竞态里「读完之后世界变了」的赢家完全一致，且顺序由管道
/// 关闭这一条因果保证。
///
/// 关管道之前先把 `board.json` 还原成普通文件：修正后的实现会在结算里再进
/// `with_board`，路径上若还挂着没人写的 FIFO，那次读会永远阻塞（不是 bug，
/// 是测试夹具的副作用）。读者手里的 fd 仍指向旧管道 inode，照常读到旧看板。
#[cfg(unix)]
fn pause_next_board_read(
    board_path: &std::path::Path,
    board_text: String,
    concurrent: impl FnOnce(std::path::PathBuf) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    let state_dir = board_path
        .parent()
        .expect("board.json lives in the state dir")
        .to_path_buf();
    std::fs::remove_file(board_path).unwrap();
    let c_path = std::ffi::CString::new(board_path.as_os_str().as_bytes()).unwrap();
    // SAFETY: 路径来自 tempdir 内的真实路径；`mkfifo` 只创建目录项，不写内容。
    let created = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(created, 0, "mkfifo {} failed", board_path.display());
    let board_path = board_path.to_path_buf();
    std::thread::spawn(move || {
        // open(write) 阻塞到读者打开：那正是被挡在 board 读上的那一步。
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&board_path)
            .unwrap();
        writer.write_all(board_text.as_bytes()).unwrap();
        // 还原成普通 board.json：读者已持有旧管道 inode，后续 with_board 走新文件。
        let restore = board_path.with_extension("json.fifo-restore.tmp");
        std::fs::write(&restore, board_text.as_bytes()).unwrap();
        std::fs::rename(&restore, &board_path).unwrap();
        concurrent(state_dir);
        drop(writer);
    })
}

/// 隐患 #2（spec §1 / §3.1 / §4.3）：合并结算的 attempt 阶段迁移必须经受控
/// 锁路径（`with_board` 的 `board.lock`）执行，才能与并发的 `merge_recover`
/// 串行化。
///
/// 今天的 `settle_resume_merge` 在 `with_board` 之外裸写 `merge.attempt.json`
/// （merge_queue.rs:208），所以后台那一拍一跑到结算，盘上记录就会在本测试
/// 仍持着 `board.lock` 时变成 `Accepted`——并发 `merge_recover`（整段在
/// `with_board` 内）此刻若进场，读到的是一条它无权观察的中途状态。修正后的
/// 结算在 `with_board` 内完成，必须卡在 `board.lock` 上：锁释放前记录保持
/// `Pending`，释放后才变 `Accepted`。
///
/// 「已走到结算前」的同步点不用 sleep 赌：`driver_step` 的观测旁路
/// （`observations.json`）在顺序上**先于**消费回报/结算落盘。先删掉派发那一拍
/// 留下的旁路，再等它重新出现，就知道后台线程已经过了那个界。随后在仍持锁
/// 期间有界观察记录是否被翻成 `Accepted`：一旦看见立即失败（红灯）；2 秒内
/// 没看见则是修正后的行为——线程已经过了旁路落盘，正卡在 `board.lock` 上。
#[test]
fn merge_resume_settlement_waits_for_the_board_lock_against_merge_recover() {
    use crate::merge_attempt::MergePhase;
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let service = std::sync::Arc::new(service);
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let DriverAction::ResumeAppend { action_id, .. } = &action else {
        panic!("a merge resume dispatches via ResumeAppend: {action:?}");
    };
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .expect("dispatching records the attempt")
            .phase,
        MergePhase::Pending
    );

    // 清掉派发那一拍落下的观测旁路：它重新出现即「后台已走到结算前」。
    let observations = crate::observation::path(&service.state_dir);
    std::fs::remove_file(&observations).unwrap();

    // 外部占住 board.lock，模拟并发 `merge_recover`（它整段在 `with_board` 内）。
    let board_lock =
        yi_agent_paths::flock::lock_blocking(&service.state_dir.join("board.lock")).unwrap();

    let result = resume_ok(action_id);
    let background = std::sync::Arc::clone(&service);
    let step = std::thread::spawn(move || {
        background.driver_step(&[], &[result], Some(0), &caps(&["resume_append"]))
    });

    assert!(
        wait_until(|| observations.exists()),
        "the background step must save its observation sidecar before settling"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .is_some_and(|record| record.phase == MergePhase::Accepted)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let held = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt must not vanish");
    assert_eq!(
        held.phase,
        MergePhase::Pending,
        "settlement must promote the attempt only inside board.lock; promoting \
         while merge_recover holds the lock races it"
    );

    drop(board_lock);
    step.join().unwrap().unwrap();

    let accepted = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt must survive settlement");
    assert_eq!(accepted.phase, MergePhase::Accepted);
    assert_eq!(accepted.card_id, "card-1");
    assert_eq!(
        accepted.action_id, *action_id,
        "no other card's or action's attempt may be touched"
    );
    assert_eq!(
        state_of(&service, "card-1"),
        "running",
        "a resume merge never rewrites the card state"
    );
    assert_eq!(
        thread_of(&service, "card-1").as_deref(),
        Some("thread-1"),
        "an accepted merge keeps the card's original session"
    );
}

/// 隐患 #2 的 CAS 一侧（spec §3.1 `release_if_matches`）：放门清理只能删
/// **自己那条** attempt、只能清**自己那张卡**的 holder；盘上已经换成他卡记录
/// 时，`release_dispatch_resources` 什么都不许碰。
///
/// 这一条今天已经成立（`clear_if_matches` / `clear_holder_if_matches` 本就是
/// CAS），留作守卫：Task 2/3 把放门逻辑收进 `MergeJournal` 时不得退化。
#[test]
fn release_dispatch_resources_keeps_a_foreign_attempt_and_holder() {
    use crate::merge_attempt::MergePhase;
    let dir = tempfile::tempdir().unwrap();
    let service = bare_service(dir.path());
    let state_dir = service.state_dir.clone();
    let pid = std::process::id();
    let holder = |card: &str| {
        format!(r#"{{"card_id":"{card}","pid":{pid},"since":"2026-10-01T00:00:00+08:00"}}"#)
    };

    // 他卡的那条：释放 card-1/act-old 不得删它、也不得清它的 holder。
    crate::merge_attempt::save(
        &state_dir,
        &attempt_for("card-2", "act-new", MergePhase::Pending),
    )
    .unwrap();
    std::fs::write(state_dir.join("merge.lock.holder"), holder("card-2")).unwrap();
    service.release_dispatch_resources("card-1", "act-old");
    let kept = crate::merge_attempt::read(&state_dir)
        .unwrap()
        .unwrap_or_else(|| panic!("a foreign attempt must survive release_dispatch_resources"));
    assert_eq!(kept.card_id, "card-2");
    assert_eq!(kept.action_id, "act-new");
    assert_eq!(
        crate::merge_lock::read_holder_strict(&state_dir)
            .unwrap()
            .map(|holder| holder.card_id),
        Some("card-2".to_string()),
        "a foreign card's holder must survive release_dispatch_resources"
    );

    // 对照：自己那条（card-1/act-old + 本进程 pid 的 holder）确实被清掉——
    // 守卫不能因为「什么都不做」而通过。
    crate::merge_attempt::save(
        &state_dir,
        &attempt_for("card-1", "act-old", MergePhase::Pending),
    )
    .unwrap();
    std::fs::write(state_dir.join("merge.lock.holder"), holder("card-1")).unwrap();
    service.release_dispatch_resources("card-1", "act-old");
    assert_eq!(
        crate::merge_attempt::read(&state_dir).unwrap(),
        None,
        "release must clear its own attempt"
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&state_dir).unwrap(),
        None,
        "release must clear its own holder"
    );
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
        merge_priority: None,
        reason: None,
    }
}

/// 重启接管（`Accepted` 记录）的分支表（同构场景：同一套「上一进程留下
/// Accepted 记录 → 启动接管 → 按卡/会话/git/锁事实推进」夹具，只差一个事实）：
///
/// - 活会话 + 卡 Running → 不放门；卡 Done 但会话忙 → 不放门；Done + idle
///   → 清记录并把排队中的下一张合并卡推进去（主用例）；
/// - 卡被改回 `MergeQueued` → 既不结算也不重派，记录保持 Accepted 原样；
/// - 启动时合并锁被别的活进程持有 → 降级成 `Uncertain` 并写明原因；
/// - 卡 Done 而原会话未加载 + 主仓库干净 → 自动放门并推进下一张；
/// - 卡 Done 而原会话未加载 + `MERGE_HEAD` 残留 → 转 `Uncertain` 写明
///   标记、卡不再显示「合并中」。
#[test]
fn accepted_merge_adoption_outcomes_are_table_driven() {
    use crate::merge_attempt::MergePhase;
    #[derive(Clone, Copy)]
    enum Expect {
        /// 全流程四阶段（接管 → running 不放 → busy 不放 → done+idle 放并把下一张推进去）
        FullLifecycle,
        MergeQueuedNoRelease,
        BusyLockUncertain,
        AutoReleasePromotesNext,
        MergeHeadUncertain,
    }
    struct Case {
        label: &'static str,
        with_next_merge_card: bool,
        pre_running: bool,
        lock_busy: bool,
        after_startup: fn(&BoardService, &std::path::Path),
        step_facts: Option<(bool, bool)>,
        expect: Expect,
    }
    let accepted = |service: &BoardService| {
        crate::merge_attempt::save(
            &service.state_dir,
            &attempt_bound_to(service, "card-1", "act-old", MergePhase::Accepted),
        )
        .unwrap();
    };
    let add_next_merge_card = |service: &BoardService| {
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
    };
    let cases = [
        Case {
            label: "a running card, then a busy session, then done+idle",
            with_next_merge_card: true,
            pre_running: true,
            lock_busy: false,
            after_startup: |_, _| {},
            step_facts: None,
            expect: Expect::FullLifecycle,
        },
        Case {
            label: "a card back in merge_queued is neither settled nor redispatched",
            with_next_merge_card: false,
            pre_running: false,
            lock_busy: false,
            after_startup: |service, _| {
                persist::with_board(&service.state_dir, |board| {
                    board
                        .transition(&CardId::new("card-1"), CardState::MergeQueued)
                        .map_err(|error| error.to_string())
                })
                .unwrap();
            },
            step_facts: Some((true, true)),
            expect: Expect::MergeQueuedNoRelease,
        },
        Case {
            label: "a merge lock held by another live process is reported as uncertain",
            with_next_merge_card: false,
            pre_running: false,
            lock_busy: true,
            after_startup: |_, _| {},
            step_facts: None,
            expect: Expect::BusyLockUncertain,
        },
        Case {
            label: "an unloaded session with a clean repo auto-releases and promotes the next card",
            with_next_merge_card: true,
            pre_running: true,
            lock_busy: false,
            after_startup: |service, _| {
                service.set_state("card-1", CardState::Done, None).unwrap();
            },
            step_facts: Some((false, false)),
            expect: Expect::AutoReleasePromotesNext,
        },
        Case {
            label: "an unfinished MERGE_HEAD turns the attempt uncertain and names the marker",
            with_next_merge_card: false,
            pre_running: true,
            lock_busy: false,
            after_startup: |service, project| {
                service.set_state("card-1", CardState::Done, None).unwrap();
                std::fs::write(project.join(".git/MERGE_HEAD"), b"deadbeef\n").unwrap();
            },
            step_facts: Some((false, false)),
            expect: Expect::MergeHeadUncertain,
        },
    ];
    for case in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, _source) = service_with_merge_bound_card(&project);
        // 上一进程留下的 holder：pid 0 永远不会被当作存活进程。
        std::fs::write(
            service.state_dir.join("merge.lock.holder"),
            r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
        )
        .unwrap();
        if case.pre_running {
            service
                .set_state("card-1", CardState::Running, None)
                .unwrap();
        }
        accepted(&service);
        if case.with_next_merge_card {
            add_next_merge_card(&service);
        }

        if case.lock_busy {
            let held = crate::merge_lock::acquire(&service.state_dir).expect("test holds the gate");
            let reason = service
                .recover_merge_attempt_on_startup()
                .unwrap()
                .expect("a busy gate must be reported");
            assert!(reason.contains("uncertain"), "{}: {reason}", case.label);
            let on_disk = crate::merge_attempt::read(&service.state_dir)
                .unwrap()
                .expect("the record stays as evidence");
            assert_eq!(on_disk.phase, MergePhase::Uncertain, "{}", case.label);
            assert_eq!(
                on_disk.reason.as_deref(),
                Some(reason.as_str()),
                "{}",
                case.label
            );
            drop(held);
            continue;
        }

        let startup = service.recover_merge_attempt_on_startup().unwrap();
        (case.after_startup)(&service, &project);
        match case.expect {
            Expect::FullLifecycle => {
                // 1) 接管：记录原样保留，holder 刷新为当前进程。
                let reason = startup.expect("adoption must be reported");
                assert!(reason.contains("adopted"), "{}: {reason}", case.label);
                assert_eq!(
                    crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .expect("the attempt stays on record"),
                    attempt_bound_to(&service, "card-1", "act-old", MergePhase::Accepted),
                    "{}: an accepted attempt must not be demoted on restart",
                    case.label
                );
                assert_eq!(
                    crate::merge_lock::read_holder_strict(&service.state_dir)
                        .unwrap()
                        .expect("the adopted gate is recorded")
                        .pid,
                    std::process::id(),
                    "{}: adoption must refresh the holder to this daemon",
                    case.label
                );
                // 2) 卡还在跑：即使会话空闲也不放门。
                assert_eq!(state_of(&service, "card-1"), "running", "{}", case.label);
                assert!(
                    resume_action(&service, &[facts("thread-1", true, true)]).is_none(),
                    "{}: a running merge must keep the gate",
                    case.label
                );
                assert!(
                    crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .is_some(),
                    "{}: the attempt stays accepted while the card is still running",
                    case.label
                );
                // 3) 卡已收尾但会话还忙：仍不放门。
                service.set_state("card-1", CardState::Done, None).unwrap();
                assert!(
                    resume_action(&service, &[facts("thread-1", false, true)]).is_none(),
                    "{}: a busy session must keep the gate",
                    case.label
                );
                assert!(
                    crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .is_some(),
                    "{}: the attempt stays accepted while the session is busy",
                    case.label
                );
                // 4) 收尾 + 明确空闲：放门并推进排队中的下一张。
                let action = resume_action(&service, &[facts("thread-1", true, true)])
                    .expect("the next queued merge starts once the gate is released");
                assert!(
                    matches!(action, DriverAction::ResumeAppend { ref card_id, ref thread_id, .. }
                        if card_id == "card-2" && thread_id == "thread-2"),
                    "{}: the next merge must resume its own session: {action:?}",
                    case.label
                );
                assert_eq!(
                    crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .map(|next| next.card_id),
                    Some("card-2".to_string()),
                    "{}: the first attempt is settled and replaced by the next one",
                    case.label
                );
                assert_eq!(
                    crate::merge_lock::read_holder_strict(&service.state_dir)
                        .unwrap()
                        .map(|holder| holder.card_id),
                    Some("card-2".to_string()),
                    "{}: the gate moved to the next merge",
                    case.label
                );
            }
            Expect::MergeQueuedNoRelease => {
                startup.unwrap();
                let (idle, alive) = case.step_facts.unwrap();
                assert!(
                    resume_action(&service, &[facts("thread-1", idle, alive)]).is_none(),
                    "{}: a merge-queued card is not a settled merge, and must not be redispatched",
                    case.label
                );
                let record = crate::merge_attempt::read(&service.state_dir)
                    .unwrap()
                    .expect("the attempt must stay accepted");
                assert_eq!(record.phase, MergePhase::Accepted, "{}", case.label);
                assert_eq!(
                    record.action_id, "act-old",
                    "{}: the attempt is never re-minted",
                    case.label
                );
            }
            Expect::AutoReleasePromotesNext => {
                startup.unwrap();
                let (idle, alive) = case.step_facts.unwrap();
                let action = service
                    .driver_step(
                        &[facts("thread-1", idle, alive)],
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
                    "{}: the settled attempt is cleared and replaced by the next queued merge",
                    case.label
                );
                assert_eq!(
                    crate::merge_lock::read_holder_strict(&service.state_dir)
                        .unwrap()
                        .map(|holder| holder.card_id),
                    Some("card-2".to_string()),
                    "{}: the gate must move on to the next card, not stay on card-1",
                    case.label
                );
                assert!(
                    matches!(action, Some(DriverAction::ResumeAppend { ref card_id, .. }) if card_id == "card-2"),
                    "{}: the next queued merge starts once the gate is released: {action:?}",
                    case.label
                );
            }
            Expect::MergeHeadUncertain => {
                startup.unwrap();
                let (idle, alive) = case.step_facts.unwrap();
                service
                    .driver_step(
                        &[facts("thread-1", idle, alive)],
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
                    MergePhase::Uncertain,
                    "{}: an in-progress git state must not release the gate",
                    case.label
                );
                assert!(
                    record
                        .reason
                        .as_deref()
                        .is_some_and(|reason| reason.contains("MERGE_HEAD")),
                    "{}: the reason must name what blocked it: {:?}",
                    case.label,
                    record.reason
                );
                let listing = service.list();
                assert_eq!(
                    listing["merge_attempt"]["phase"], "uncertain",
                    "{}",
                    case.label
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
                    "{}: an uncertain attempt is not a running merge",
                    case.label
                );
            }
            Expect::BusyLockUncertain => unreachable!(),
        }
    }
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

/// 离线人工恢复 `recover_offline` 的前置拒绝表（同构分支：只差一个拒绝条件）：
/// 未确认停工具 / 精确 action 与 card 不匹配 / 卡仍在 Running / daemon 还持
/// 实例锁——每种都必须拒绝且原样保留记录；确认匹配后则清掉记录与 gate。
#[test]
fn offline_merge_recovery_refusals_are_table_driven() {
    use crate::merge_attempt::MergePhase;
    enum Expect {
        Refused(&'static str),
    }
    type Setup = fn(&BoardService, &mut Option<crate::single_instance::InstanceLock>);
    let cases: [(&str, Setup, &str, &str, bool, Expect); 5] = [
        (
            "no explicit stop acknowledgement is refused",
            |_service, _lock| {},
            "card-1",
            "act-old",
            false,
            Expect::Refused("ack"),
        ),
        (
            "a near-miss action id must not clear the record",
            |_service, _lock| {},
            "card-1",
            "act-other",
            true,
            Expect::Refused("act-old"),
        ),
        (
            "the wrong card must not clear the record",
            |_service, _lock| {},
            "card-9",
            "act-old",
            true,
            Expect::Refused("card-1"),
        ),
        (
            "a running card must be decided before the record is cleared",
            |service, _lock| {
                service
                    .set_state("card-1", CardState::Running, None)
                    .unwrap();
            },
            "card-1",
            "act-old",
            true,
            Expect::Refused("still running"),
        ),
        (
            "a live daemon instance lock refuses offline recovery",
            |_service, lock| {
                *lock = Some(
                    crate::single_instance::acquire(&_service.state_dir).expect("daemon lock"),
                );
            },
            "card-1",
            "act-old",
            true,
            Expect::Refused("daemon"),
        ),
    ];
    for (label, setup, card, action, ack, expect) in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, _source) = service_with_merge_bound_card(&project);
        let mut lock = None;
        setup(&service, &mut lock);
        // 前置检查都在读记录之前，所以每种情形都先放一条与 card/action 精确
        // 匹配的 `Uncertain` 记录；被拒绝时它必须原样保留。
        crate::merge_attempt::save(
            &service.state_dir,
            &attempt_for("card-1", "act-old", MergePhase::Uncertain),
        )
        .unwrap();
        let outcome = crate::merge_attempt::recover_offline(&service.state_dir, card, action, ack);
        match expect {
            Expect::Refused(needle) => {
                let error = match outcome {
                    Err(error) => error,
                    Ok(value) => panic!("{label}: must refuse, got {value:?}"),
                };
                assert!(error.to_lowercase().contains(needle), "{label}: {error}");
                assert!(
                    crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .is_some(),
                    "{label}: a refused recovery must leave the record alone"
                );
            }
        }
        drop(lock);
    }

    // The one positive path: an unknown (purged) card whose record still matches
    // can be cleared once confirmed.
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for("card-gone", "act-old", MergePhase::Uncertain),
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

/// `list` 对合并安全记录的两种展示（同构分支：可解析记录 vs 损坏记录）：
/// 前者原样透出 card/action/phase（哪怕卡已被清掉），后者把「记录损坏」
/// 作为 `merge_blocked_reason` 报出来。
#[test]
fn list_reports_the_merge_attempt_or_its_corruption() {
    use crate::merge_attempt::MergePhase;
    // 1) 可解析记录、卡已不在看板上。
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    crate::merge_attempt::save(
        &service.state_dir,
        &attempt_for("card-gone", "act-old", MergePhase::Uncertain),
    )
    .unwrap();
    let listed = service.list();
    assert_eq!(listed["merge_attempt"]["card_id"], "card-gone");
    assert_eq!(listed["merge_attempt"]["action_id"], "act-old");
    assert_eq!(listed["merge_attempt"]["phase"], "uncertain");

    // 2) 损坏记录：没有记录可透出，但必须报出阻塞原因。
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

/// 合并续跑的结果结算表（同构分支：同一套「派发续跑 → 回报到达 → 结算」
/// 夹具，只差一个结果/前置状态）：`busy` 干净退队且不覆盖模型已写的状态、
/// `ok` 受理且不改状态、未分类错误与串线成功都转 `Uncertain` 保住门、
/// `thread_not_found` 交人工且不留门。
#[test]
fn merge_resume_settlement_outcomes_are_table_driven() {
    use crate::merge_attempt::MergePhase;
    #[derive(Clone, Copy)]
    enum Facts {
        None,
        Busy,
    }
    #[derive(Clone, Copy)]
    enum Expect {
        Requeued,
        Accepted,
        Uncertain,
        NeedsYou,
    }
    enum Outcome {
        Ok {
            thread: Option<&'static str>,
        },
        Fail {
            code: Option<&'static str>,
            error: &'static str,
        },
    }
    struct Case {
        label: &'static str,
        pre_state: Option<CardState>,
        facts: Facts,
        outcome: Outcome,
        expect: Expect,
    }
    let ok = || Outcome::Ok {
        thread: Some("thread-1"),
    };
    let cases = [
        Case {
            label: "busy requeues a delivered-but-blocked merge and keeps its position",
            pre_state: None,
            facts: Facts::Busy,
            outcome: Outcome::Fail {
                code: Some("busy"),
                error: "the session is busy",
            },
            expect: Expect::Requeued,
        },
        Case {
            label: "busy never overwrites a state the model already wrote",
            pre_state: Some(CardState::Done),
            facts: Facts::None,
            outcome: Outcome::Fail {
                code: Some("busy"),
                error: "busy",
            },
            expect: Expect::Requeued,
        },
        Case {
            label: "ok accepts the attempt and leaves the card state to the model",
            pre_state: Some(CardState::Done),
            facts: Facts::Busy,
            outcome: ok(),
            expect: Expect::Accepted,
        },
        Case {
            label: "a failure code outside the contract keeps the gate as uncertain",
            pre_state: None,
            facts: Facts::None,
            outcome: Outcome::Fail {
                code: None,
                error: "something odd",
            },
            expect: Expect::Uncertain,
        },
        Case {
            label: "an ok carrying a foreign thread is treated as uncertain",
            pre_state: None,
            facts: Facts::None,
            outcome: Outcome::Ok {
                thread: Some("thread-999"),
            },
            expect: Expect::Uncertain,
        },
        Case {
            label: "thread_not_found hands the card to the user and frees the gate",
            pre_state: None,
            facts: Facts::None,
            outcome: Outcome::Fail {
                code: Some("thread_not_found"),
                error: "no such thread",
            },
            expect: Expect::NeedsYou,
        },
    ];
    for case in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let (service, _source) = service_with_merge_bound_card(&project);
        service.merge_request("card-1").unwrap();
        let queued_at = service.list()["cards"][0]["merge_queued_at"].clone();
        let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
        let DriverAction::ResumeAppend { action_id, .. } = &action else {
            panic!("{}: {action:?}", case.label);
        };
        if let Some(state) = case.pre_state {
            service.set_state("card-1", state, None).unwrap();
        }
        let observations: Vec<ThreadFacts> = match case.facts {
            Facts::None => Vec::new(),
            Facts::Busy => vec![facts("thread-1", false, true)],
        };
        let result = match case.outcome {
            Outcome::Ok { thread } => DriverResult {
                action_id: action_id.clone(),
                ok: true,
                thread_id: thread.map(str::to_string),
                error: None,
                error_code: None,
            },
            Outcome::Fail { code, error } => DriverResult {
                action_id: action_id.clone(),
                ok: false,
                thread_id: None,
                error: Some(error.to_string()),
                error_code: code.map(str::to_string),
            },
        };
        service
            .driver_step(&observations, &[result], Some(0), &caps(&["resume_append"]))
            .unwrap();
        let record = crate::merge_attempt::read(&service.state_dir).unwrap();
        let holder = crate::merge_lock::read_holder(&service.state_dir);
        match case.expect {
            Expect::Requeued => {
                let expected = match case.pre_state.unwrap_or(CardState::MergeQueued) {
                    CardState::Done => "done",
                    CardState::MergeQueued => "merge_queued",
                    other => panic!("{}: unexpected state {other:?}", case.label),
                };
                assert_eq!(state_of(&service, "card-1"), expected, "{}", case.label);
                if expected == "merge_queued" {
                    // 干净的退队：位置保住、记录和门一起还回去。
                    assert_eq!(
                        service.list()["cards"][0]["merge_queued_at"],
                        queued_at,
                        "{}: requeueing must keep the original position",
                        case.label
                    );
                    assert!(
                        record.is_none(),
                        "{}: a provably undelivered merge must not keep the gate",
                        case.label
                    );
                    assert!(holder.is_none(), "{}", case.label);
                } else {
                    // 模型已收尾（done）：busy 回报只保留它的判词，结算走
                    // 「卡已离开派发状态」的保守分支。
                    assert!(
                        record.is_some(),
                        "{}: the attempt stays as evidence",
                        case.label
                    );
                }
            }
            Expect::Accepted => {
                assert_eq!(state_of(&service, "card-1"), "done", "{}", case.label);
                let record = record
                    .unwrap_or_else(|| panic!("{}: the attempt must stay on record", case.label));
                assert_eq!(record.phase, MergePhase::Accepted, "{}", case.label);
                assert_eq!(
                    record.thread_id.as_deref(),
                    Some("thread-1"),
                    "{}: an accepted merge keeps the card's original session",
                    case.label
                );
                assert_eq!(
                    thread_of(&service, "card-1").as_deref(),
                    Some("thread-1"),
                    "{}",
                    case.label
                );
            }
            Expect::Uncertain => {
                let record = record.unwrap_or_else(|| {
                    panic!(
                        "{}: an unclassified failure must keep the safety gate",
                        case.label
                    )
                });
                assert_eq!(record.phase, MergePhase::Uncertain, "{}", case.label);
                assert!(
                    holder.is_some(),
                    "{}: an uncertain merge must keep the gate",
                    case.label
                );
                assert_eq!(
                    thread_of(&service, "card-1").as_deref(),
                    Some("thread-1"),
                    "{}: a foreign thread must never overwrite the binding",
                    case.label
                );
            }
            Expect::NeedsYou => {
                assert_eq!(state_of(&service, "card-1"), "needs_you", "{}", case.label);
                assert!(
                    record.is_none(),
                    "{}: a binding that cannot come back must not leave a gate behind",
                    case.label
                );
                assert!(holder.is_none(), "{}", case.label);
            }
        }
    }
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

/// 独立合并卡的启动回报结算表（同构分支：同一套「派独立合并卡 → 回报到达」
/// 夹具，只差「回报成功/失败」与「安全记录还在/已被外部抹掉」两个条件）。
///
/// 覆盖的三条边界：成功回报把 `Pending` 升到 `Accepted` 并让收尾+idle 自动
/// 放门；失败回报把记录/holder/gate 一起还回去（记录被外部抹掉时也必须
/// 还门，否则 gate 永久卡死）；记录已不在时到达的成功回报整条忽略，连
/// `card → thread` 都不写。
#[test]
fn standalone_merge_launch_outcomes_are_table_driven() {
    #[derive(Clone, Copy)]
    enum Expect {
        AcceptedThenReleased,
        FailedClears,
        Ignored,
    }
    struct Case {
        label: &'static str,
        ok: bool,
        drop_record: bool,
        expect: Expect,
    }
    let cases = [
        Case {
            label: "an ok promotes the attempt to accepted and releases once done and idle",
            ok: true,
            drop_record: false,
            expect: Expect::AcceptedThenReleased,
        },
        Case {
            label: "a failed launch clears the attempt and hands the gate back",
            ok: false,
            drop_record: false,
            expect: Expect::FailedClears,
        },
        Case {
            label: "an ok with no matching record is ignored whole",
            ok: true,
            drop_record: true,
            expect: Expect::Ignored,
        },
        Case {
            label: "a failed launch still hands the gate back without a record",
            ok: false,
            drop_record: true,
            expect: Expect::Ignored,
        },
    ];
    let gate_held = |service: &BoardService| {
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_some()
    };
    for case in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        let (card_id, action_id) =
            dispatch_standalone_merge_for_test(&service, &project, "feat/manual");
        let pending = crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .expect("dispatching records the attempt");
        assert_eq!(
            pending.phase,
            crate::merge_attempt::MergePhase::Pending,
            "{}",
            case.label
        );
        assert_eq!(pending.action_id, action_id, "{}", case.label);
        assert_eq!(pending.thread_id, None, "{}", case.label);
        assert!(gate_held(&service), "{}", case.label);
        if case.drop_record {
            std::fs::remove_file(service.state_dir.join("merge.attempt.json")).unwrap();
        }

        let reported = if case.ok { Some("thread-m1") } else { None };
        let live = [facts("thread-m1", false, true)];
        let no_live: [ThreadFacts; 0] = [];
        service
            .driver_step(
                if case.ok { &live[..] } else { &no_live[..] },
                &[launch_result(&action_id, case.ok, reported)],
                None,
                &no_caps(),
            )
            .unwrap();

        match case.expect {
            Expect::AcceptedThenReleased => {
                let accepted = crate::merge_attempt::read(&service.state_dir)
                    .unwrap()
                    .expect("the attempt stays on record");
                assert_eq!(
                    accepted.phase,
                    crate::merge_attempt::MergePhase::Accepted,
                    "{}",
                    case.label
                );
                assert_eq!(
                    accepted.thread_id.as_deref(),
                    Some("thread-m1"),
                    "{}",
                    case.label
                );
                assert_eq!(
                    thread_of(&service, &card_id).as_deref(),
                    Some("thread-m1"),
                    "{}",
                    case.label
                );
                assert!(
                    gate_held(&service),
                    "{}: the gate is still held while the merge turn runs",
                    case.label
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
                    "{}: a settled standalone merge must clear its attempt",
                    case.label
                );
                assert!(
                    !gate_held(&service),
                    "{}: a settled standalone merge must hand the gate back",
                    case.label
                );
            }
            Expect::FailedClears => {
                assert!(
                    crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .is_none(),
                    "{}: a failed launch must not leave a safety record behind",
                    case.label
                );
                assert!(
                    !gate_held(&service),
                    "{}: a failed launch must clear its holder record",
                    case.label
                );
                assert!(
                    wait_until(|| matches!(
                        crate::merge_lock::acquire_with_holder(&service.state_dir, "other"),
                        Ok(crate::merge_lock::MergeAttempt::Granted(_))
                    )),
                    "{}: a failed launch must hand the gate back for the next merge",
                    case.label
                );
            }
            Expect::Ignored => {
                assert_eq!(
                    thread_of(&service, &card_id),
                    None,
                    "{}: an unowned result must not attach a thread to the card",
                    case.label
                );
                assert!(
                    crate::merge_attempt::read(&service.state_dir)
                        .unwrap()
                        .is_none(),
                    "{}: an unowned result must not resurrect a safety record",
                    case.label
                );
                if case.ok {
                    // 成功回报不归本进程待办，什么都不碰；gate 的状态留给
                    // 其它用例（失败的兜底才必须还门）。
                } else {
                    assert!(
                        wait_until(|| matches!(
                            crate::merge_lock::acquire_with_holder(&service.state_dir, "other"),
                            Ok(crate::merge_lock::MergeAttempt::Granted(_))
                        )),
                        "{}: a failed launch must hand the gate back even when its record is gone",
                        case.label
                    );
                }
            }
        }
    }
}

#[test]
fn late_standalone_success_never_writes_the_card_mapping_of_a_replaced_attempt() {
    use crate::merge_attempt::{MergeAttemptRecord, MergePhase};
    #[derive(Clone, Copy)]
    enum Replacement {
        ForeignAction,
        DemotedUncertain,
    }
    let cases = [
        (
            "the attempt was replaced by another action while settlement waited for the board lock",
            Replacement::ForeignAction,
        ),
        (
            "the attempt was demoted to uncertain while settlement waited for the board lock",
            Replacement::DemotedUncertain,
        ),
    ];
    for (label, replacement) in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = std::sync::Arc::new(service_with_card(&project));
        let (card_id, action_id) =
            dispatch_standalone_merge_for_test(&service, &project, "feat/manual");
        let pending = crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .expect("dispatching records the attempt");
        assert_eq!(pending.phase, MergePhase::Pending, "{label}");
        // 清掉派发那一拍落下的观测旁路：它重新出现即「后台已走到结算前」。
        let observations = crate::observation::path(&service.state_dir);
        std::fs::remove_file(&observations).unwrap();
        // 外部占住 board.lock：结算读完成盘上那条记录后必须在这里等锁。
        let board_lock =
            yi_agent_paths::flock::lock_blocking(&service.state_dir.join("board.lock")).unwrap();
        let result = launch_result(&action_id, true, Some("thread-late"));
        let background = std::sync::Arc::clone(&service);
        let step =
            std::thread::spawn(move || background.driver_step(&[], &[result], Some(0), &no_caps()));
        assert!(
            wait_until(|| observations.exists()),
            "{label}: the background step must save its observation sidecar before settling"
        );
        // 让后台走完锁外那次 `read_attempt()` 并真正阻塞在 `board.lock` 上，再换掉
        // 盘上的记录——这正是「锁外读过一次归属、锁内又变了」的那扇窗口。
        std::thread::sleep(std::time::Duration::from_millis(200));
        let swapped = match replacement {
            Replacement::ForeignAction => MergeAttemptRecord {
                action_id: "act-other".to_string(),
                ..pending.clone()
            },
            Replacement::DemotedUncertain => MergeAttemptRecord {
                phase: MergePhase::Uncertain,
                reason: Some("recovered by another path".to_string()),
                ..pending.clone()
            },
        };
        crate::merge_attempt::save(&service.state_dir, &swapped).unwrap();
        drop(board_lock);
        step.join().unwrap().unwrap();

        assert_eq!(
            thread_of(&service, &card_id),
            None,
            "{label}: a stale success must not attach a thread to the card"
        );
        assert_eq!(
            crate::merge_attempt::read(&service.state_dir).unwrap(),
            Some(swapped),
            "{label}: a stale success must not rewrite the attempt on record"
        );
    }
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

/// 开关偏好三层（全局 / 项目 / 默认开）的同构分支表：`driver_step` 的
/// 唯一区别就是「这一拍派不派」；关掉时卡留在队里、tick 序号照常推进。
#[test]
fn switch_preference_layers_are_table_driven() {
    #[derive(Clone, Copy)]
    enum Setup {
        GlobalOff,
        Default,
        ProjectOffOverGlobalOn,
    }
    let cases = [
        (
            "global off stops dispatch but still records the tick",
            Setup::GlobalOff,
            false,
        ),
        (
            "default switch dispatches the same card",
            Setup::Default,
            true,
        ),
        (
            "project-layer off wins over the default and the global layer",
            Setup::ProjectOffOverGlobalOn,
            false,
        ),
    ];
    for (label, setup, expect_launch) in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        service.enqueue_card_for_test("card-2");
        match setup {
            Setup::GlobalOff => {
                std::fs::write(
                    dir.path().join("home/.yi-agent/preferences.json"),
                    r#"{"superpowers_kanban":false}"#,
                )
                .unwrap();
            }
            Setup::Default => {}
            Setup::ProjectOffOverGlobalOn => {
                std::fs::write(
                    dir.path().join("home/.yi-agent/preferences.json"),
                    r#"{"superpowers_kanban":true}"#,
                )
                .unwrap();
                std::fs::write(
                    dir.path().join(".yi-agent/preferences.json"),
                    r#"{"superpowers_kanban":false}"#,
                )
                .unwrap();
            }
        }
        let action = service.driver_step(&[], &[], None, &no_caps()).unwrap();
        assert_eq!(action.is_some(), expect_launch, "{label}: {action:?}");
        if expect_launch {
            assert_eq!(state_of(&service, "card-1"), "running", "{label}");
        } else {
            assert_eq!(state_of(&service, "card-1"), "queued", "{label}");
            assert_eq!(
                service.lock().driver_tick_seq,
                1,
                "{label}: a closed switch still advances the tick sequence"
            );
        }
    }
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

/// 观测旁路只认「归属明确」的动作结果（同构分支：同一套
/// `driver_step_with_loaded` 夹具，只差结果带回来的 action_id / thread_id）：
/// - 陌生 action_id 带来的会话不进旁路；
/// - 续跑回报带回的 thread 与派发身份不一致 → 不写新绑定，卡自己的绑定仍在
///   观测范围内；
/// - 命中待办的成功回报在绑定落盘前就把会话带进观测范围（`loaded`），同批
///   结果再来一次时待办已摘除，不得重新生效。
#[test]
fn observation_sidecar_only_admits_owned_action_results() {
    #[derive(Clone, Copy)]
    enum Setup {
        Stranger,
        ResumeWrongThread,
        OwnedLaunchRedelivered,
    }
    let cases = [
        ("a stranger action id is ignored", Setup::Stranger),
        (
            "a resume reporting another thread is rejected",
            Setup::ResumeWrongThread,
        ),
        (
            "an owned launch is observed before the binding lands, once",
            Setup::OwnedLaunchRedelivered,
        ),
    ];
    for (label, setup) in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        match setup {
            Setup::Stranger => {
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
                assert!(
                    !crate::observation::load(&service.state_dir)
                        .threads
                        .contains_key("thread-foreign"),
                    "{label}: a stranger action must not write into this project's sidecar"
                );
            }
            Setup::ResumeWrongThread => {
                service.mark_running("card-1", "thread-1").unwrap();
                // 合并（`Resume` 模式）的派发身份现在整体挂在 `PendingMergeAction`
                // 上：动作 id、卡、原 thread、原 workdir 与原入队时刻。
                service.remember_pending(
                    "act-resume",
                    &yi_agent_kanban_core::card::CardId::new("card-1"),
                    PendingKind::Merge(PendingMergeAction {
                        action_id: "act-resume".to_string(),
                        card_id: "card-1".to_string(),
                        merge_queued_at: None,
                        merge_priority: None,
                        expected_workdir: service.project_root.clone(),
                        thread_id: Some("thread-1".to_string()),
                        mode: MergeMode::Resume(ResumeLedger {
                            action_id: "act-resume".to_string(),
                            thread_id: "thread-1".to_string(),
                            expected_workdir: service.project_root.clone(),
                            merge_queued_at: None,
                            merge_priority: None,
                        }),
                    }),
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
                    "{label}: a foreign resume id must not be recorded"
                );
                assert!(
                    file.threads.contains_key("thread-1"),
                    "{label}: the card's own binding stays observed"
                );
            }
            Setup::OwnedLaunchRedelivered => {
                let claim = service.next_launch(1, at()).unwrap().unwrap();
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
                assert_eq!(
                    thread_of(&service, "card-1").as_deref(),
                    Some("thread-9"),
                    "{label}"
                );
                assert_eq!(
                    service.list()["cards"][0]["session_observation"],
                    "loaded",
                    "{label}: the session is observed before the binding lands"
                );
                // 同一批回报再来一次：待办已摘除，不得重新生效。
                let before =
                    std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap();
                service
                    .driver_step_with_loaded(&loaded_input(&[]), &[result], Some(1), &no_caps())
                    .unwrap();
                let after =
                    std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap();
                assert_ne!(
                    before, after,
                    "{label}: this tick's complete snapshot still advances the observation time"
                );
                assert_eq!(
                    service.list()["cards"][0]["session_observation"],
                    "not_loaded",
                    "{label}: a redelivered result must not bring the id back into range"
                );
            }
        }
    }
}

/// 观测前置读取失败的两种同构拒绝（坏 `merge.attempt.json` / 坏 `board.json`）：
/// 整拍拒绝（回报未消费），且发生在任何落盘之前——观测文件都不该被改写或创建。
#[test]
fn observation_precondition_corruption_is_rejected_before_any_effect() {
    #[derive(Clone, Copy)]
    enum Corrupt {
        Attempt,
        Board,
    }
    for (label, corrupt) in [
        (
            "a corrupt attempt record rejects the tick before any effect",
            Corrupt::Attempt,
        ),
        (
            "a corrupt board rejects the tick before saving",
            Corrupt::Board,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        let mut before = None;
        if matches!(corrupt, Corrupt::Attempt) {
            let claim = service.next_launch(1, at()).unwrap().unwrap();
            service.mark_running(&claim.card_id, "thread-1").unwrap();
            service
                .driver_step(&[facts("thread-1", false, true)], &[], Some(1), &no_caps())
                .unwrap();
            assert_eq!(service.lock().leases.len(), 1, "{label}");
            std::fs::write(
                service.state_dir.join(crate::merge_attempt::ATTEMPT_FILE),
                "{ not json",
            )
            .unwrap();
            before =
                Some(std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap());
        } else {
            std::fs::write(service.state_dir.join("board.json"), "{ not json").unwrap();
        }
        let error = service
            .driver_step(&[facts("thread-1", false, true)], &[], Some(1), &no_caps())
            .unwrap_err();
        assert!(error.contains("corrupt"), "{label}: {error}");
        match corrupt {
            Corrupt::Attempt => {
                assert_eq!(
                    service.lock().leases.len(),
                    1,
                    "{label}: leases must not move"
                );
                assert_eq!(
                    std::fs::read_to_string(service.state_dir.join("observations.json")).unwrap(),
                    before.unwrap(),
                    "{label}: the sidecar is written after the precondition"
                );
            }
            Corrupt::Board => {
                assert!(
                    !service.state_dir.join("observations.json").exists(),
                    "{label}: a failed precondition must not leave half an observation file"
                );
            }
        }
    }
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
        let before = service
            .lock()
            .merge_lease
            .as_ref()
            .map(|(id, _)| id.clone());
        assert_eq!(
            before,
            Some(CardId::new("card-1")),
            "派发时就该拿到那份合并名额"
        );
        service
            .driver_step_with_loaded(&loaded_input(&[]), &[], Some(0), &no_caps())
            .unwrap();
        assert_eq!(
            service
                .lock()
                .merge_lease
                .as_ref()
                .map(|(id, _)| id.clone()),
            Some(CardId::new("card-1")),
            "{phase:?} 期间不得因一次未加载就把合并名额放走"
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
            merge_priority: None,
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

/// 会话观测 → 槽位账本的边界表（同构场景：同一套「一张 running 的 card-1 +
/// 可选排队 card-2」夹具，只差观测事实与卡态）：会话 idle 永不改卡态（核心
/// 误报回归锁）、宿主忘了会话也不改卡态、对已完成（done）卡而言活会话仍占
/// 名额 / 忙会话继续占 / 只有明确 idle 才归还并让排队的下一张同拍启动。
#[test]
fn session_observation_and_slot_accounting_are_table_driven() {
    /// 这一行自己驱动一或多拍，返回最后一步拿到的行动。
    type Run = fn(&BoardService) -> Option<DriverAction>;
    struct Case {
        label: &'static str,
        card_done: bool,
        enqueue_second: bool,
        one_slot: bool,
        /// 返回的最后一步是否必须恰好启动 `card-2`（`None` = 不检查）。
        last_launches_second: Option<bool>,
        stale: Option<bool>,
        observation: Option<&'static str>,
        run: Run,
    }
    let cases = [
        Case {
            label: "an idle session never changes a running card",
            card_done: false,
            enqueue_second: false,
            one_slot: false,
            last_launches_second: Some(false),
            stale: Some(false),
            observation: None,
            run: |service| {
                let threads = [facts("thread-1", true, true)];
                service
                    .driver_step(&threads, &[], None, &no_caps())
                    .unwrap()
            },
        },
        Case {
            label: "a session the host forgot never changes the card",
            card_done: false,
            enqueue_second: false,
            one_slot: false,
            last_launches_second: Some(false),
            stale: Some(false),
            observation: Some("unknown"),
            run: |service| service.driver_step(&[], &[], None, &no_caps()).unwrap(),
        },
        Case {
            label: "a live session keeps its slot even after the card is done",
            card_done: true,
            enqueue_second: true,
            one_slot: true,
            last_launches_second: Some(true),
            stale: None,
            observation: None,
            run: |service| {
                // 会话仍活着 → 名额继续占着，第二张起不来。
                let action = service
                    .driver_step(&[facts("thread-1", false, true)], &[], None, &no_caps())
                    .unwrap();
                assert!(
                    action.is_none(),
                    "a live session keeps the slot: {action:?}"
                );
                // 会话死了 → 名额归还，第二张起得来。
                let threads = [facts("thread-1", false, false)];
                let mut last = None;
                assert!(
                    wait_until(|| {
                        last = service
                            .driver_step(&threads, &[], None, &no_caps())
                            .unwrap();
                        last.as_ref().is_some_and(|action| {
                            matches!(
                                action,
                                DriverAction::Launch { card_id, .. } if card_id == "card-2"
                            )
                        })
                    }),
                    "the slot frees for card-2"
                );
                last
            },
        },
        Case {
            label: "a done card with a loaded idle session releases its slot in the same tick",
            card_done: true,
            enqueue_second: true,
            one_slot: true,
            last_launches_second: Some(true),
            stale: None,
            observation: None,
            run: |service| {
                let action = service
                    .driver_step_with_loaded(&loaded_input(&["thread-1"]), &[], Some(0), &no_caps())
                    .unwrap();
                assert_eq!(
                    crate::observation::load(&service.state_dir).threads["thread-1"].presentation(),
                    crate::observation::SessionObservation::Loaded,
                    "the idle session is still recorded as loaded; the slot release is separate"
                );
                Some(action.expect("the released slot must let the queued card start"))
            },
        },
        Case {
            label: "a done card with a loaded busy session keeps its slot until idle",
            card_done: true,
            enqueue_second: true,
            one_slot: true,
            last_launches_second: Some(true),
            stale: None,
            observation: None,
            run: |service| {
                // 会话仍在烧 token：唯一名额还是它的。
                let action = service
                    .driver_step_with_loaded(
                        &loaded_busy_input(&["thread-1"]),
                        &[],
                        Some(1),
                        &no_caps(),
                    )
                    .unwrap();
                assert!(
                    action.is_none(),
                    "a busy session must keep the slot even though the card is done: {action:?}"
                );
                assert_eq!(service.lock().leases.len(), 1);
                assert_eq!(state_of(service, "card-2"), "queued");
                // 下一拍会话空闲：名额归还，card-2 立即启动。
                service
                    .driver_step_with_loaded(&loaded_input(&["thread-1"]), &[], Some(0), &no_caps())
                    .unwrap()
            },
        },
    ];
    for case in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        if case.enqueue_second {
            service.enqueue_card_for_test("card-2");
        }
        if case.one_slot {
            one_slot_only(&service);
        }
        if case.card_done {
            let claim = service.next_launch(1, at()).unwrap().unwrap();
            assert_eq!(claim.card_id, "card-1", "{}", case.label);
            service.mark_running(&claim.card_id, "thread-1").unwrap();
            service.set_state("card-1", CardState::Done, None).unwrap();
        } else {
            service.mark_running("card-1", "thread-1").unwrap();
        }
        let last = (case.run)(&service);
        if let Some(should_launch) = case.last_launches_second {
            let is_second = matches!(
                last,
                Some(DriverAction::Launch { ref card_id, .. }) if card_id == "card-2"
            );
            assert_eq!(is_second, should_launch, "{}: {last:?}", case.label);
        }
        let expected_state = if case.card_done { "done" } else { "running" };
        assert_eq!(
            state_of(&service, "card-1"),
            expected_state,
            "{}",
            case.label
        );
        let card = listed_card(&service, "card-1");
        if let Some(stale) = case.stale {
            assert_eq!(card["stale"], stale, "{}", case.label);
        }
        if let Some(observation) = case.observation {
            assert_eq!(card["session_observation"], observation, "{}", case.label);
        }
    }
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

/// 启动失败回报的三条同构路径（同一套「启动一张卡 → 回报失败 → 断死因」夹具）：
/// `driver_step` 收到 `ok:false` 的回报把卡标 failed 并把名额让给队里下一张；
/// 没带 `error` 时也要有兜底判词；`board.release` 通路同样要把原因落到卡上。
#[test]
fn launch_failure_paths_always_record_a_readable_reason() {
    #[derive(Clone, Copy)]
    enum Path {
        ResultWithError,
        ResultWithoutReason,
        ReleaseMethod,
    }
    for (label, path) in [
        (
            "a launch result error fails the card and frees the slot",
            Path::ResultWithError,
        ),
        (
            "a launch failure without a reason still records one",
            Path::ResultWithoutReason,
        ),
        (
            "release records the detail it was given",
            Path::ReleaseMethod,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        match path {
            Path::ResultWithError => {
                service.enqueue_card_for_test("card-2");
                let DriverAction::Launch { action_id, .. } = launched(&service) else {
                    panic!("{label}: expected a launch");
                };
                let result = DriverResult {
                    action_id,
                    ok: false,
                    thread_id: None,
                    error: Some("worktree not found".to_string()),
                    error_code: None,
                };
                let next = service
                    .driver_step(&[], &[result], None, &no_caps())
                    .unwrap()
                    .expect("the freed slot goes to the next card");
                assert!(
                    matches!(next, DriverAction::Launch { ref card_id, .. } if card_id == "card-2"),
                    "{label}: {next:?}"
                );
                assert_eq!(state_of(&service, "card-1"), "failed", "{label}");
                assert_eq!(
                    state_of(&service, "card-2"),
                    "running",
                    "{label}: 认领即 running"
                );
                assert_eq!(
                    detail_of(&service, "card-1").as_deref(),
                    Some("worktree not found"),
                    "{label}: the failure reason comes from the result's error"
                );
                assert_eq!(
                    detail_of(&service, "card-2"),
                    None,
                    "{label}: a freshly launched card must not carry someone else's verdict"
                );
            }
            Path::ResultWithoutReason => {
                let DriverAction::Launch { action_id, .. } = launched(&service) else {
                    panic!("{label}: expected a launch");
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
                assert_eq!(state_of(&service, "card-1"), "failed", "{label}");
                assert_eq!(
                    detail_of(&service, "card-1").as_deref(),
                    Some("launch failed"),
                    "{label}"
                );
            }
            Path::ReleaseMethod => {
                let claim = service.next_launch(1, at()).unwrap().unwrap();
                service
                    .release(&claim.card_id, "thread/start failed")
                    .unwrap();
                assert_eq!(state_of(&service, "card-1"), "failed", "{label}");
                assert_eq!(
                    detail_of(&service, "card-1").as_deref(),
                    Some("thread/start failed"),
                    "{label}"
                );
            }
        }
    }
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

/// 宿主与插件共用的 `driver/next` 契约（**与宿主 `session_driver.rs` 的测试读
/// 同一份公共夹具**，位于 `contracts/fixtures/`）。
///
/// 一条快照钉住插件这一侧的全部线上形状：
/// 1. 契约里的 `request.threads[]` / `request.results[]` 字段名就是插件手工
///    解析 `driver/next` 参数时认的那几个，且 `results[]` 能反序列化成
///    `DriverResult`；
/// 2. `DriverAction::Launch` / `DriverAction::ResumeAppend` 交出的 JSON 键集合
///    与契约 `answers` 按值对齐（`card_id` 是插件内部记账键，绝不出现在线上）；
/// 3. 契约声称的 `capabilities.actions` 就是插件认的那几个动作名。
const DRIVER_CONTRACT: &str = include_str!("../../../../contracts/fixtures/driver-protocol.json");

#[test]
fn the_driver_contract_snapshot_matches_the_plugin() {
    let contract: Value = serde_json::from_str(DRIVER_CONTRACT).expect("契约必须是合法 JSON");

    // 1) request：threads[] 只有 thread_id + idle；results[] 四键齐全。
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
    let parsed: Vec<DriverResult> = serde_json::from_value(contract["request"]["results"].clone())
        .expect("契约的 results[] 必须能反序列化成 DriverResult");
    assert_eq!(parsed[0].action_id, "act-1");
    assert!(parsed[0].ok);
    assert_eq!(parsed[0].thread_id.as_deref(), Some("thread-1"));
    assert_eq!(parsed[0].error, None);

    // 2) answers：launch 的键集合与契约一致，且值是字符串 / env 是对象。
    let answers = &contract["answers"];
    let launch = DriverAction::Launch {
        action_id: "act-2".to_string(),
        card_id: "card-1".to_string(),
        workdir: PathBuf::from("/w/card-1"),
        title: "看板 · item".to_string(),
        objective: "do the item".to_string(),
        driver_project: "/proj".to_string(),
        driver_ref: "card-1".to_string(),
        env: vec![("SUPERPOWERS_KANBAN_CARD".to_string(), "card-1".to_string())],
    };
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
    assert_eq!(emitted["kind"], "launch");
    assert!(
        emitted.get("card_id").is_none(),
        "card_id 是插件内部记账键，不能外泄给宿主：{emitted}"
    );

    // 3) resume_append：线上形状与契约逐字段一致，同样不含 `card_id`。
    let expected = &answers["resume_append"];
    let resume = DriverAction::ResumeAppend {
        action_id: "act-resume".to_string(),
        card_id: "card-1".to_string(),
        thread_id: "thread-1".to_string(),
        workdir: PathBuf::from("/w/card"),
        objective: "merge authorized".to_string(),
        env: vec![("SUPERPOWERS_KANBAN_CARD".to_string(), "card-1".to_string())],
    };
    assert_eq!(
        resume.to_json(),
        *expected,
        "resume_append 的线上形状必须与契约逐字段一致"
    );
    assert!(
        resume.to_json().get("card_id").is_none(),
        "card_id 是插件内部记账键，不能外泄给宿主：{}",
        resume.to_json()
    );

    // 4) 契约不再有 append 应答；「无事可做」是 `{"action": null}`。
    assert!(
        answers.get("append").is_none(),
        "契约里不该再有 append 应答"
    );
    assert_eq!(answers["nothing"], serde_json::json!({ "action": null }));

    // 5) capabilities.actions 与插件认的动作名一致。
    let actions = contract["request"]["capabilities"]["actions"]
        .as_array()
        .expect("契约必须钉住 capabilities.actions");
    let names: Vec<&str> = actions
        .iter()
        .map(|action| action.as_str().expect("能力名必须是字符串"))
        .collect();
    assert_eq!(names, vec!["launch", "append", "resume_append"]);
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

/// 缺能力就当不支持（旧宿主不发表格时默认空集，而不是「全都支持」），能力名
/// 是精确匹配，且 `driver/next` 的参数真的被解析成这份集合。
#[test]
fn driver_capabilities_parse_and_match_exactly() {
    let none = DriverCapabilities::default();
    assert!(none.actions.is_empty());
    assert!(!none.supports("launch"));
    assert!(!none.supports("append"));
    assert!(!none.supports("resume_append"));

    let single = caps(&["resume_append"]);
    assert!(single.supports("resume_append"));
    assert!(!single.supports("Resume_Append"));
    assert!(!single.supports("resume"));
    assert!(!single.supports("resume_append "));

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

/// 锁纪律回归：`next_launch` 卡在 `board.lock` 上时，`Inner` 必须仍然可用。
///
/// 这是两阶段认领的核心不变量：若 `next_launch` 在持 `board.lock` 期间去抢
/// `Inner`（或反过来），CLI 的每一次写入都会把整个 daemon 拖住一拍。
#[test]
fn next_launch_waiting_on_board_lock_does_not_block_inner() {
    let dir = tempfile::tempdir().unwrap();
    let service = std::sync::Arc::new(bare_service(dir.path()));
    let state_dir = service.state_dir.clone();

    // 预先占住 board.lock，迫使 next_launch 阻塞在阶段 1 的 with_board 上。
    let board_lock = yi_agent_paths::flock::lock_blocking(&state_dir.join("board.lock")).unwrap();

    let service_bg = std::sync::Arc::clone(&service);
    let launch_thread = std::thread::spawn(move || service_bg.next_launch(1, chrono::Local::now()));

    // 给后台线程一点时间走到 board.lock。
    std::thread::sleep(std::time::Duration::from_millis(50));
    // 它不可能已经返回：返回唯一的路是拿到 board.lock，而锁在我们手里。
    assert!(
        !launch_thread.is_finished(),
        "next_launch must still be waiting on board.lock"
    );

    // 主线程此时调用依赖 Inner 的方法，必须在短时间内完成。
    let start = std::time::Instant::now();
    let id1 = service.mint_action_id();
    let id2 = service.mint_action_id();
    assert_ne!(id1, id2);
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "Inner must not stall while next_launch waits on board.lock"
    );

    drop(board_lock);
    let outcome = launch_thread.join().unwrap().unwrap();
    assert!(outcome.is_none(), "empty board should return Ok(None)");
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

    service.rollback_undelivered_action(&action_id);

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
fn rollback_undelivered_launch_ignores_already_bound_cards() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);

    // 已经绑定了 thread_id 的 Running 卡不被退回 Queued。
    let action = launched(&service);
    let action_id = match action {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .mark_running("card-1", "thread-already-bound")
        .unwrap();
    service.rollback_undelivered_action(&action_id);
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(card.thread_id.as_deref(), Some("thread-already-bound"));
}

#[test]
fn rollback_undelivered_merge_resume_restores_queue_position_and_releases_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    one_slot_only(&service);

    // 另一张合并卡先入队，使 card-1 不是队首，`merge_prioritize` 才真正写入置顶优先级。
    service.enqueue_card_for_test("card-2");
    service
        .set_state("card-2", CardState::AwaitingMerge, None)
        .unwrap();
    service.merge_request("card-2").unwrap();
    // 把 card-1 推进到 MergeQueued 并绑定会话与 workdir。
    service.merge_request("card-1").unwrap();
    service.merge_prioritize("card-1").unwrap();
    let before = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(before.state, CardState::MergeQueued);
    assert!(before.merge_queued_at.is_some());
    assert!(before.merge_priority.is_some());

    // 派发合并动作（ResumeAppend）。
    let action = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("head card-1 should dispatch merge");
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };
    assert_eq!(
        service
            .merge_journal()
            .read_attempt()
            .unwrap()
            .unwrap()
            .phase,
        crate::merge_journal::MergePhase::Pending
    );

    // 模拟 IPC 写回失败（Broken pipe）。
    service.rollback_undelivered_action(&action_id);

    let after = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(after.state, CardState::MergeQueued);
    assert_eq!(after.merge_queued_at, before.merge_queued_at);
    assert_eq!(after.merge_priority, before.merge_priority);
    assert!(service.merge_journal().read_attempt().unwrap().is_none());
    assert!(service.lock().merge_gate.is_none());
    assert!(service.lock().pending_actions.is_empty());
    assert!(service.lock().leases.is_empty());

    // 下一拍能够无感重新派发同一张卡的合并。
    let retry = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("rolled-back merge must re-dispatch on the next tick");
    assert!(matches!(
        retry,
        DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"
    ));
}

#[test]
fn rollback_undelivered_merge_standalone_restores_queue_and_releases_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    one_slot_only(&service);

    // 准备一个可合并的独立分支并投递独立合并卡。
    git_run(&project, &["branch", "feat/standalone-rollback"]);
    crate::dispatch::dispatch_with_service(
        &service,
        &service.state_dir,
        None,
        "enqueue_merge",
        &json!({ "source": "feat/standalone-rollback" }),
    )
    .unwrap();
    service.consume_inbox(chrono::Local::now());
    let card_id = service.list()["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["kind"] == "merge")
        .and_then(|card| card["id"].as_str().map(str::to_string))
        .expect("the merge card was delivered");
    let before = persist::read_board(&service.state_dir)
        .get(&CardId::new(card_id.clone()))
        .unwrap()
        .clone();
    assert_eq!(before.state, CardState::MergeQueued);

    let action = resume_action(&service, &[]).expect("standalone merge card should launch");
    let action_id = match action {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch for standalone merge, got {other:?}"),
    };

    service.rollback_undelivered_action(&action_id);

    let after = persist::read_board(&service.state_dir)
        .get(&CardId::new(card_id.clone()))
        .unwrap()
        .clone();
    assert_eq!(after.state, CardState::MergeQueued);
    assert_eq!(after.merge_queued_at, before.merge_queued_at);
    assert_eq!(after.merge_priority, before.merge_priority);
    assert!(service.merge_journal().read_attempt().unwrap().is_none());
    assert!(service.lock().merge_gate.is_none());
    assert!(service.lock().pending_actions.is_empty());
    assert!(service.lock().leases.is_empty());

    let retry =
        resume_action(&service, &[]).expect("rolled-back standalone merge must re-dispatch");
    assert!(matches!(
        retry,
        DriverAction::Launch { card_id: ref id, .. } if id == &card_id
    ));
}

#[test]
fn rollback_undelivered_merge_refuses_when_accepted_or_card_changed() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    one_slot_only(&service);

    service.merge_request("card-1").unwrap();

    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    // 手动把 attempt 升为 Accepted，模拟写回失败回调到达前已被受理的极端竞态。
    let journal = service.merge_journal();
    journal
        .with_board(|_, tx| journal.promote_to_accepted_in_board(tx, "card-1", &action_id, None))
        .unwrap();

    service.rollback_undelivered_action(&action_id);

    // 卡片仍保持 Running，安全记录仍为 Accepted，合并门未被拆掉。
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(
        journal.read_attempt().unwrap().unwrap().phase,
        crate::merge_journal::MergePhase::Accepted
    );
    assert!(service.lock().merge_gate.is_some());
}

#[test]
fn rollback_undelivered_merge_refuses_when_card_left_running() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    one_slot_only(&service);

    service.merge_request("card-1").unwrap();

    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    // 写回失败回调到达前，卡片已被人工改离 Running（attempt 仍 Pending）。
    persist::with_board(&service.state_dir, |board| {
        board
            .transition(&CardId::new("card-1"), CardState::NeedsYou)
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();

    service.rollback_undelivered_action(&action_id);

    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::NeedsYou);
    let attempt = service.merge_journal().read_attempt().unwrap().unwrap();
    assert_eq!(attempt.action_id, action_id);
    assert_eq!(attempt.phase, crate::merge_journal::MergePhase::Pending);
    assert!(service.lock().merge_gate.is_some());
}

#[test]
fn rollback_undelivered_merge_refuses_when_binding_changed() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    one_slot_only(&service);

    service.merge_request("card-1").unwrap();

    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    // 写回失败回调到达前，卡片已绑到新会话（attempt 仍 Pending）。
    persist::with_board(&service.state_dir, |board| {
        board
            .set_thread_id(&CardId::new("card-1"), "thread-rebound".to_string())
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();

    service.rollback_undelivered_action(&action_id);

    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(card.thread_id.as_deref(), Some("thread-rebound"));
    let attempt = service.merge_journal().read_attempt().unwrap().unwrap();
    assert_eq!(attempt.action_id, action_id);
    assert_eq!(attempt.phase, crate::merge_journal::MergePhase::Pending);
    assert!(service.lock().merge_gate.is_some());
}

#[test]
fn rollback_undelivered_resume_for_stale_clears_pending_and_releases_lease() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    one_slot_only(&service);

    // 派发一条失联恢复：它持有全局名额与一条 ResumeForStale pending action。
    let action_id = dispatch_stale_resume(&service);
    assert!(service.lock().pending_actions.contains_key(&action_id));
    assert!(service.lock().leases.contains_key(&CardId::new("card-1")));

    service.rollback_undelivered_action(&action_id);

    assert_eq!(state_of(&service, "card-1"), "running");
    assert!(!service.lock().pending_actions.contains_key(&action_id));
    assert!(!service.lock().leases.contains_key(&CardId::new("card-1")));

    // 请求必须被放回失联恢复队列：下一拍重新派发同一张卡，而不是被静默丢弃。
    let retry = service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[],
            Some(0),
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("rolled-back stale resume must re-dispatch on the next tick");
    assert!(matches!(
        retry,
        DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"
    ));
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

    // 第 3 拍刚好带回成功回报：consume_results 先于 reap_expired_pending_actions，必须正常绑定。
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
fn unacknowledged_merge_transitions_attempt_to_uncertain_and_preserves_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let service = service.with_launch_ack_timeout(std::time::Duration::from_millis(20));
    one_slot_only(&service);

    // 入合并队列并派发合并动作（ResumeAppend）。
    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("head card-1 should dispatch merge");
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    // 超过墙钟窗口且经过 3 拍仍无回报：降级为 Uncertain，保留安全门与租约。
    std::thread::sleep(std::time::Duration::from_millis(30));
    for _ in 0..3 {
        let next = service
            .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &no_caps())
            .unwrap();
        assert!(next.is_none());
    }

    let attempt = service.merge_journal().read_attempt().unwrap().unwrap();
    assert_eq!(attempt.action_id, action_id);
    assert_eq!(attempt.phase, crate::merge_journal::MergePhase::Uncertain);
    assert!(
        attempt.reason.as_deref().is_some_and(
            |r| r.contains("received no acknowledgement") && r.contains("merge_recover")
        ),
        "unexpected uncertain reason: {:?}",
        attempt.reason
    );
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(card.detail, attempt.reason);
    let inner = service.lock();
    assert!(inner.merge_gate.is_some());
    assert!(inner.pending_actions.is_empty());
    assert!(
        matches!(&inner.merge_lease, Some((id, _)) if *id == CardId::new("card-1")),
        "合并名额必须留在 merge_lease 里"
    );
}

#[test]
fn merge_result_arriving_on_threshold_tick_is_consumed_not_expired() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let service = service.with_launch_ack_timeout(std::time::Duration::from_millis(20));
    one_slot_only(&service);

    service.merge_request("card-1").unwrap();
    let action = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("head card-1 should dispatch merge");
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    std::thread::sleep(std::time::Duration::from_millis(30));
    // 前 2 拍不触发超时。
    service
        .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &no_caps())
        .unwrap();
    service
        .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &no_caps())
        .unwrap();
    // 第 3 拍刚好带回成功回报：consume_results 先于 reap_expired_pending_actions，
    // 必须正常升 Accepted，绝不被误杀为 Uncertain。
    service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[DriverResult {
                action_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();

    let attempt = service.merge_journal().read_attempt().unwrap().unwrap();
    assert_eq!(attempt.phase, crate::merge_journal::MergePhase::Accepted);
}

#[test]
fn unacknowledged_resume_for_stale_transitions_to_needs_you_and_releases_lease() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _workdir) = service_with_stale_running_card(dir.path());
    let service = service.with_launch_ack_timeout(std::time::Duration::from_millis(20));
    one_slot_only(&service);

    // 派发一条失联恢复：它持有全局名额与一条 ResumeForStale pending action。
    let action_id = dispatch_stale_resume(&service);
    assert!(service.lock().pending_actions.contains_key(&action_id));
    assert!(service.lock().leases.contains_key(&CardId::new("card-1")));

    std::thread::sleep(std::time::Duration::from_millis(30));
    // 宿主连续 3 拍无回报：转 NeedsYou + 原因，摘除 pending，租约由对账释放。
    for _ in 0..3 {
        service
            .driver_step(
                &[facts("thread-1", true, false)],
                &[],
                Some(0),
                &caps(&["resume_append"]),
            )
            .unwrap();
    }

    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::NeedsYou);
    assert!(
        card.detail
            .as_deref()
            .is_some_and(|d| d.contains(&format!("stale-resume action {action_id}"))),
        "unexpected detail: {:?}",
        card.detail
    );
    assert!(service.lock().pending_actions.is_empty());
    assert!(!service.lock().leases.contains_key(&CardId::new("card-1")));
}

/// 异步 worktree 预建的状态机分支表（同构场景：同一套 with_async_worktree
/// 夹具，只差「排队卡数 / 预建槽位是否在途 / 仓库是否能建树」）：
/// 预建期间返回 None 且卡保持 Queued 不占租约、就绪后下一拍 Launch；
/// 多张排队卡逐张串行预建；`.git` 已存在但在途仍要等；建树失败把卡落成
/// Failed 并把原因写进 detail。
#[test]
fn async_worktree_prep_states_are_table_driven() {
    #[derive(Clone, Copy)]
    enum Case {
        ReadyAfterPrep,
        TwoQueuedCardsSerial,
        PreppingWithDotGitPresent,
        PrepFailure,
    }
    let cases = [
        (
            "async worktree returns none while preparing then launches once ready",
            Case::ReadyAfterPrep,
        ),
        (
            "async worktree prepares one card at a time for multiple queued cards",
            Case::TwoQueuedCardsSerial,
        ),
        (
            "async worktree waits while prep is in flight even if dot git exists",
            Case::PreppingWithDotGitPresent,
        ),
        (
            "async worktree failure marks queued card failed with detail",
            Case::PrepFailure,
        ),
    ];
    for (label, case) in cases {
        let dir = tempfile::tempdir().unwrap();
        match case {
            Case::PrepFailure => {
                // 刻意不初始化 git 仓库，使 ensure_worktree 必然失败。
                let service = service_with_card(dir.path()).with_async_worktree(true);
                one_slot_only(&service);
                assert!(
                    service
                        .driver_step(&[], &[], Some(0), &no_caps())
                        .unwrap()
                        .is_none(),
                    "{label}"
                );
                assert!(
                    wait_until(|| {
                        service.lock().worktree_prep.is_none()
                            && persist::read_board(&service.state_dir)
                                .get(&CardId::new("card-1"))
                                .is_some_and(|c| c.state == CardState::Failed)
                    }),
                    "{label}: failed background worktree prep should mark queued card Failed"
                );
                assert!(
                    detail_of(&service, "card-1")
                        .is_some_and(|d| d.contains("worktree for card-1 failed")),
                    "{label}"
                );
            }
            Case::PreppingWithDotGitPresent => {
                let project = project_with_worktree(dir.path());
                let service = service_with_card(&project).with_async_worktree(true);
                one_slot_only(&service);
                // 模拟 `git worktree add` 已建出 `<target>/.git` 但仍在检出工作树。
                let target = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
                std::fs::create_dir_all(target.join(".git")).unwrap();
                service.lock().worktree_prep = Some(WorktreePrep {
                    card_id: CardId::new("card-1"),
                });
                let waiting = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
                assert!(
                    waiting.is_none(),
                    "{label}: tick waits while prep is in flight"
                );
                let card = persist::read_board(&service.state_dir)
                    .get(&CardId::new("card-1"))
                    .unwrap()
                    .clone();
                assert_eq!(card.state, CardState::Queued, "{label}");
                assert!(service.lock().leases.is_empty(), "{label}");
                service.lock().worktree_prep = None;
                let launched = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
                assert!(
                    matches!(&launched, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"),
                    "{label}: {launched:?}"
                );
            }
            Case::TwoQueuedCardsSerial => {
                let project = project_with_worktree(dir.path());
                let service = service_with_card(&project).with_async_worktree(true);
                peak_of(&service, 2);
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
                        .is_none(),
                    "{label}"
                );
                let target1 = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
                let target2 = crate::worktree::worktree_path(&project, &CardId::new("card-2"));
                assert!(
                    wait_until(
                        || target1.join(".git").exists() && service.lock().worktree_prep.is_none()
                    ),
                    "{label}: card-1 worktree should finish first"
                );
                let first = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
                assert!(
                    matches!(&first, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"),
                    "{label}: {first:?}"
                );
                assert!(
                    service
                        .driver_step(&[], &[], Some(1), &no_caps())
                        .unwrap()
                        .is_none(),
                    "{label}: card-2 prep starts on the next tick"
                );
                assert!(
                    wait_until(
                        || target2.join(".git").exists() && service.lock().worktree_prep.is_none()
                    ),
                    "{label}: card-2 worktree should finish next"
                );
                let second = service.driver_step(&[], &[], Some(1), &no_caps()).unwrap();
                assert!(
                    matches!(&second, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-2"),
                    "{label}: {second:?}"
                );
            }
            Case::ReadyAfterPrep => {
                let project = project_with_worktree(dir.path());
                let service = service_with_card(&project).with_async_worktree(true);
                one_slot_only(&service);
                let first = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
                assert!(
                    first.is_none(),
                    "{label}: first tick triggers background prep and returns None"
                );
                let card = persist::read_board(&service.state_dir)
                    .get(&CardId::new("card-1"))
                    .unwrap()
                    .clone();
                assert_eq!(card.state, CardState::Queued, "{label}");
                assert!(service.lock().leases.is_empty(), "{label}");
                let target = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
                assert!(
                    wait_until(
                        || target.join(".git").exists() && service.lock().worktree_prep.is_none()
                    ),
                    "{label}: background worktree prep should finish"
                );
                let second = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
                assert!(
                    matches!(&second, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"),
                    "{label}: {second:?}"
                );
            }
        }
    }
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

/// 手动 stale resume 的结果结算表（同构分支：同一套「派发 → 回报到达」
/// 夹具，只差一个回报）。`busy` 保持 Running 让用户再点；其余失败码全部
/// 交人工且把码与文案写进 detail；串线成功（别的/缺席的 thread id）交人工
/// 并写明原因；模型已写的新状态不被失败回报覆盖。
#[test]
fn stale_resume_settlement_outcomes_are_table_driven() {
    #[derive(Clone, Copy)]
    enum Expect {
        KeepsRunning,
        NeedsYou {
            detail_contains: &'static [&'static str],
            detail_is: Option<&'static str>,
        },
        ModelStateWins(&'static str),
    }
    enum Outcome {
        Ok {
            thread: Option<&'static str>,
        },
        Fail {
            code: Option<&'static str>,
            error: &'static str,
        },
    }
    struct Case {
        label: &'static str,
        pre_state: Option<CardState>,
        outcome: Outcome,
        expect: Expect,
    }
    let mismatched_detail =
        "the stale resume reported a different thread id than the card's own session";
    let cases = [
        Case {
            label: "busy keeps the card running so the user can ask again",
            pre_state: None,
            outcome: Outcome::Fail {
                code: Some("busy"),
                error: "turn in flight",
            },
            expect: Expect::KeepsRunning,
        },
        Case {
            label: "thread_not_found hands the card to the user",
            pre_state: None,
            outcome: Outcome::Fail {
                code: Some("thread_not_found"),
                error: "no such thread",
            },
            expect: Expect::NeedsYou {
                detail_contains: &["no such thread", "thread_not_found"],
                detail_is: None,
            },
        },
        Case {
            label: "workdir_missing hands the card to the user",
            pre_state: None,
            outcome: Outcome::Fail {
                code: Some("workdir_missing"),
                error: "workdir gone",
            },
            expect: Expect::NeedsYou {
                detail_contains: &["workdir gone", "workdir_missing"],
                detail_is: None,
            },
        },
        Case {
            label: "restore_failed hands the card to the user",
            pre_state: None,
            outcome: Outcome::Fail {
                code: Some("restore_failed"),
                error: "corrupt transcript",
            },
            expect: Expect::NeedsYou {
                detail_contains: &["corrupt transcript", "restore_failed"],
                detail_is: None,
            },
        },
        Case {
            label: "delivery_failed hands the card to the user",
            pre_state: None,
            outcome: Outcome::Fail {
                code: Some("delivery_failed"),
                error: "turn was not delivered",
            },
            expect: Expect::NeedsYou {
                detail_contains: &["turn was not delivered", "delivery_failed"],
                detail_is: None,
            },
        },
        Case {
            label: "an unknown failure code hands the card to the user",
            pre_state: None,
            outcome: Outcome::Fail {
                code: Some("something_new"),
                error: "mystery failure",
            },
            expect: Expect::NeedsYou {
                detail_contains: &["mystery failure", "something_new"],
                detail_is: None,
            },
        },
        Case {
            label: "an unclassified failure hands the card to the user",
            pre_state: None,
            outcome: Outcome::Fail {
                code: None,
                error: "unclassified failure",
            },
            expect: Expect::NeedsYou {
                detail_contains: &["unclassified failure", "none reported"],
                detail_is: None,
            },
        },
        Case {
            label: "an ok reporting another thread hands the card to the user",
            pre_state: None,
            outcome: Outcome::Ok {
                thread: Some("thread-other"),
            },
            expect: Expect::NeedsYou {
                detail_contains: &[],
                detail_is: Some(mismatched_detail),
            },
        },
        Case {
            label: "an ok reporting no thread hands the card to the user",
            pre_state: None,
            outcome: Outcome::Ok { thread: None },
            expect: Expect::NeedsYou {
                detail_contains: &[],
                detail_is: Some(mismatched_detail),
            },
        },
        Case {
            label: "a failure never overwrites a state the model already set",
            pre_state: Some(CardState::AwaitingMerge),
            outcome: Outcome::Fail {
                code: Some("restore_failed"),
                error: "corrupt transcript",
            },
            expect: Expect::ModelStateWins("awaiting_merge"),
        },
    ];
    for case in cases {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("case");
        std::fs::create_dir_all(&sub).unwrap();
        let (service, _workdir) = service_with_stale_running_card(&sub);
        let action_id = dispatch_stale_resume(&service);
        if let Some(state) = case.pre_state {
            service.set_state("card-1", state, None).unwrap();
        }
        let result = match case.outcome {
            Outcome::Ok { thread } => DriverResult {
                action_id: action_id.clone(),
                ok: true,
                thread_id: thread.map(str::to_string),
                error: None,
                error_code: None,
            },
            Outcome::Fail { code, error } => DriverResult {
                action_id: action_id.clone(),
                ok: false,
                thread_id: None,
                error: Some(error.to_string()),
                error_code: code.map(str::to_string),
            },
        };
        settle_stale_resume(&service, result, false);
        let card = listed_card(&service, "card-1");
        match case.expect {
            Expect::KeepsRunning => {
                assert_eq!(card["state"], "running", "{}", case.label);
                assert_eq!(card["resume_pending"], false, "{}", case.label);
                assert!(card["detail"].is_null(), "{}: {card}", case.label);
            }
            Expect::NeedsYou {
                detail_contains,
                detail_is,
            } => {
                assert_eq!(card["state"], "needs_you", "{}", case.label);
                assert_eq!(card["resume_pending"], false, "{}", case.label);
                let detail = card["detail"].as_str().unwrap_or("");
                for needle in detail_contains {
                    assert!(detail.contains(needle), "{}: {detail}", case.label);
                }
                if let Some(expected) = detail_is {
                    assert_eq!(detail, expected, "{}", case.label);
                }
            }
            Expect::ModelStateWins(state) => {
                assert_eq!(card["state"], state, "{}", case.label);
                assert!(card["detail"].is_null(), "{}: {card}", case.label);
            }
        }
    }
}

/// `resume_stale` 的准入拒绝表（同构分支：只差一个拒绝条件）：未知卡 /
/// 合并卡按 kind 先拒 / 态不对 / 会话不 stale / workdir 不在 / 缺绑定——
/// 每种都不入队；而记录与 holder 属于「正在合并」或损坏时，分别按
/// `Denied` / `Err` 处理。
/// `resume_stale` 的准入拒绝表（同构分支：只差一个拒绝条件）：未知卡 /
/// 合并卡按 kind 先拒 / 态不对 / 会话不 stale / workdir 不在 / 缺绑定——
/// 每种都不入队；而记录与 holder 属于「正在合并」或损坏时，分别按
/// `Denied` / `Err` 处理。
#[test]
fn resume_stale_refusals_are_table_driven() {
    type Setup = fn(&BoardService, &std::path::Path);
    #[derive(Clone, Copy)]
    enum Expect {
        Denied(&'static str),
        Queued,
        Error,
    }
    let cases: [(&str, Setup, &str, Expect); 6] = [
        (
            "unknown",
            |_, _| {},
            "missing",
            Expect::Denied("unknown card: missing"),
        ),
        (
            "merge-card",
            |service, _| {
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
            },
            "merge-1",
            Expect::Denied("only implementation cards can be resumed from stale"),
        ),
        (
            "queued",
            |service, _| {
                // 把运行中的夹具卡还原成排队态：新建看板最简单。
                let mut board = persist::read_board(&service.state_dir);
                board
                    .transition(&CardId::new("card-1"), CardState::Queued)
                    .map_err(|error| error.to_string())
                    .unwrap();
                persist::save_board(&service.state_dir.join("board.json"), &board).unwrap();
            },
            "card-1",
            Expect::Denied("card is not running"),
        ),
        (
            "loaded",
            |service, _| save_observation(service, "thread-1", true),
            "card-1",
            Expect::Denied("card session is not stale"),
        ),
        (
            "workdir-gone",
            |_service, workdir| {
                std::fs::remove_dir_all(workdir).unwrap();
            },
            "card-1",
            Expect::Denied("card workdir does not exist"),
        ),
        (
            "missing-workdir",
            |service, _| {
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
                save_observations(service, &[("thread-1", false), ("thread-2", false)]);
            },
            "card-2",
            Expect::Denied("card is missing thread_id or workdir"),
        ),
    ];
    for (name, setup, card, expect) in cases {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let (service, workdir) = service_with_stale_running_card(&sub);
        setup(&service, &workdir);
        let outcome = service.resume_stale(card);
        match expect {
            Expect::Denied(reason) => {
                assert_eq!(
                    outcome.unwrap(),
                    ResumeStaleRequest::Denied(reason.to_string()),
                    "{name}"
                );
            }
            Expect::Queued => assert_eq!(outcome.unwrap(), ResumeStaleRequest::Queued, "{name}"),
            Expect::Error => assert!(outcome.is_err(), "{name}"),
        }
        assert!(
            service.lock().pending_stale_resumes.is_empty(),
            "{name}: a refused request must not enqueue"
        );
    }

    #[derive(Clone)]
    enum GateSetup {
        Holder(&'static str),
        Attempt(crate::merge_attempt::MergePhase),
        CorruptAttempt,
        CorruptHolder,
    }

    // 合并记录 / holder 对 `resume_stale` 的判定：属于本卡且仍在进行的合并
    // （holder 或 Pending/Accepted 记录）拒绝；别的卡的 holder 与 Uncertain
    // 不拦；损坏的记录 / holder 必须报错，绝不猜「没在合并」。
    let gate_cases = [
        (
            "holder",
            GateSetup::Holder("card-1"),
            Expect::Denied("card is currently merging"),
        ),
        (
            "other-holder",
            GateSetup::Holder("someone-else"),
            Expect::Queued,
        ),
        (
            "pending",
            GateSetup::Attempt(crate::merge_attempt::MergePhase::Pending),
            Expect::Denied("card is currently merging"),
        ),
        (
            "accepted",
            GateSetup::Attempt(crate::merge_attempt::MergePhase::Accepted),
            Expect::Denied("card is currently merging"),
        ),
        (
            "uncertain",
            GateSetup::Attempt(crate::merge_attempt::MergePhase::Uncertain),
            Expect::Queued,
        ),
        ("corrupt-attempt", GateSetup::CorruptAttempt, Expect::Error),
        ("corrupt-holder", GateSetup::CorruptHolder, Expect::Error),
    ];
    for (name, gate, expect) in gate_cases {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let (service, _workdir) = service_with_stale_running_card(&sub);
        match gate {
            GateSetup::Holder(card) => {
                std::fs::write(
                    service.state_dir.join("merge.lock.holder"),
                    format!(
                        r#"{{"card_id":"{card}","pid":0,"since":"2026-10-01T00:00:00+08:00"}}"#
                    ),
                )
                .unwrap();
            }
            GateSetup::Attempt(phase) => {
                crate::merge_attempt::save(
                    &service.state_dir,
                    &attempt_bound_to(&service, "card-1", "act-merge", phase),
                )
                .unwrap();
            }
            GateSetup::CorruptAttempt => {
                std::fs::write(
                    service.state_dir.join(crate::merge_attempt::ATTEMPT_FILE),
                    "{ not json",
                )
                .unwrap();
            }
            GateSetup::CorruptHolder => {
                std::fs::write(service.state_dir.join("merge.lock.holder"), "{ not json").unwrap();
            }
        }
        let outcome = service.resume_stale("card-1");
        match expect {
            Expect::Denied(reason) => {
                assert_eq!(
                    outcome.unwrap(),
                    ResumeStaleRequest::Denied(reason.to_string()),
                    "{name}"
                );
            }
            Expect::Queued => assert_eq!(outcome.unwrap(), ResumeStaleRequest::Queued, "{name}"),
            Expect::Error => assert!(outcome.is_err(), "{name}"),
        }
    }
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

#[test]
fn auto_merge_disabled_leaves_awaiting_merge_cards_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();

    let action = service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert!(action.is_none());

    let board = persist::read_board(&service.state_dir);
    assert_eq!(
        board.get(&CardId::new("card-1")).unwrap().state,
        CardState::AwaitingMerge
    );
}

#[test]
fn auto_merge_enabled_enqueues_existing_awaiting_merge_cards() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    // Set default_max_tasks = 0 so promote_merge_queue does not consume MergeQueued yet,
    // allowing direct verification of enqueue_auto_merges ordering.
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 0,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&root.join("home"))
    .unwrap();

    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();

    let action = service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert!(action.is_none());

    let board = persist::read_board(&service.state_dir);
    let card = board.get(&CardId::new("card-1")).unwrap();
    assert_eq!(card.state, CardState::MergeQueued);
    assert!(card.merge_queued_at.is_some());
}

#[test]
fn auto_merge_enqueue_orders_cards_by_order_then_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    service.enqueue_card_for_test("card-2");
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 0,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&root.join("home"))
    .unwrap();

    // `order` deliberately opposite to id order: only `order` can decide the
    // tie-break because both cards share the single `now` used on enqueue.
    persist::with_board(&service.state_dir, |board| {
        board
            .get_mut(&CardId::new("card-2"))
            .expect("card-2 enqueued")
            .order = 1;
        board
            .get_mut(&CardId::new("card-1"))
            .expect("card-1 enqueued")
            .order = 2;
        Ok(())
    })
    .unwrap();
    for id in ["card-1", "card-2"] {
        service
            .set_state(id, CardState::AwaitingMerge, None)
            .unwrap();
    }

    let action = service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert!(action.is_none());

    let board = persist::read_board(&service.state_dir);
    let first = board.get(&CardId::new("card-2")).unwrap();
    let second = board.get(&CardId::new("card-1")).unwrap();
    assert_eq!(first.state, CardState::MergeQueued);
    assert_eq!(second.state, CardState::MergeQueued);
    assert!(first.merge_queued_at.is_some());
    assert_eq!(
        first.merge_queued_at, second.merge_queued_at,
        "one shared `now` stamps every card queued in the same tick"
    );
    assert_eq!(merge_position_of(&service, "card-2"), json!(1));
    assert_eq!(merge_position_of(&service, "card-1"), json!(2));
}

#[test]
fn auto_merge_enqueue_promotes_the_head_on_the_same_tick_when_budget_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 1,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&project.join("home"))
    .unwrap();

    let action = service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[],
            None,
            &caps(&["resume_append"]),
        )
        .unwrap()
        .expect("a merge turn");
    let DriverAction::ResumeAppend { card_id, .. } = action else {
        panic!("expected a merge resume, got {action:?}");
    };
    assert_eq!(card_id, "card-1");
    assert_eq!(state_of(&service, "card-1"), "running");
    assert_ne!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::MergeQueued
    );
}

#[test]
fn merge_cancel_opts_card_out_of_auto_merge_until_running_or_manual_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 0,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&root.join("home"))
    .unwrap();

    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::MergeQueued
    );

    // Manual cancel opts the card out of auto-merge
    service.merge_cancel("card-1").unwrap();
    let after_cancel = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(after_cancel.state, CardState::AwaitingMerge);
    assert!(after_cancel.auto_merge_opt_out);

    // Subsequent tick must NOT re-enqueue it
    service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::AwaitingMerge
    );

    // Moving back to Running clears opt-out; returning to AwaitingMerge re-enables auto-merge
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    assert!(
        !persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .auto_merge_opt_out
    );
    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::MergeQueued
    );

    // Manual merge_request also clears opt-out
    service.merge_cancel("card-1").unwrap();
    assert!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .auto_merge_opt_out
    );
    assert!(matches!(
        service.merge_request("card-1").unwrap(),
        MergeRequest::Queued { position: 0 }
    ));
    assert!(
        !persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .auto_merge_opt_out
    );
}

#[test]
fn auto_merge_does_not_enqueue_when_board_switch_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 0,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&root.join("home"))
    .unwrap();
    yi_agent_kanban_core::switch::write_layer(
        &root.join(".yi-agent/preferences.json"),
        yi_agent_kanban_core::switch::SwitchValue::Disabled,
    )
    .unwrap();

    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    let action = service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert!(action.is_none());
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::AwaitingMerge
    );
}

#[test]
fn cancel_card_cancels_all_non_terminal_states_and_clears_pending_state() {
    use crate::service::CancelCardOutcome;
    use yi_agent_kanban_core::card::CardState;

    let temp = tempfile::tempdir().unwrap();
    let service = BoardService::new(temp.path().join("state"), temp.path().to_path_buf(), None);

    // 1) PreQueued / Queued / Running / NeedsYou / AwaitingMerge / MergeQueued 均可取消
    let states = [
        ("c-pre", CardState::PreQueued, None),
        ("c-q", CardState::Queued, None),
        ("c-run", CardState::Running, Some("thread-run")),
        ("c-ny", CardState::NeedsYou, Some("thread-ny")),
        ("c-am", CardState::AwaitingMerge, Some("thread-am")),
        ("c-mq", CardState::MergeQueued, Some("thread-mq")),
    ];

    persist::with_board(&service.state_dir, |board| {
        let now = chrono::Local::now();
        for (id, state, thread_id) in &states {
            let cid = CardId::new(*id);
            if *state == CardState::PreQueued {
                board.enqueue_prequeued(cid.clone(), format!("title-{id}"), None, now);
            } else {
                board.enqueue(
                    cid.clone(),
                    PathBuf::from(format!("docs/{id}-spec.md")),
                    PathBuf::from(format!("docs/{id}-plan.md")),
                    now,
                );
                if *state != CardState::Queued {
                    board.transition(&cid, *state).unwrap();
                }
            }
            if let Some(tid) = thread_id {
                board.get_mut(&cid).unwrap().thread_id = Some((*tid).to_string());
            }
            board.get_mut(&cid).unwrap().detail = Some("some detail".to_string());
            if *state == CardState::MergeQueued {
                board.get_mut(&cid).unwrap().merge_queued_at = Some(now);
                board.get_mut(&cid).unwrap().auto_merge_opt_out = true;
            }
        }
        Ok(())
    })
    .unwrap();

    // 预先往 pending_stale_resumes 放一张 Running 卡，验证取消会清理它
    {
        let mut inner = service.lock();
        inner.pending_stale_resumes.push_back(CardId::new("c-run"));
    }

    for (id, _state, expected_tid) in &states {
        let outcome = service.cancel_card(id).unwrap();
        assert_eq!(
            outcome,
            CancelCardOutcome::Cancelled {
                thread_id: expected_tid.map(str::to_string),
            },
            "card {id} should cancel and return original thread_id"
        );
    }

    let board = persist::read_board(&service.state_dir);
    for (id, _, _) in &states {
        let card = board.get(&CardId::new(*id)).unwrap();
        assert_eq!(card.state, CardState::Cancelled);
        assert!(card.terminal_at.is_some());
        assert!(card.detail.is_none());
        assert!(card.merge_queued_at.is_none());
        assert!(!card.auto_merge_opt_out);
    }
    assert!(
        !service
            .lock()
            .pending_stale_resumes
            .contains(&CardId::new("c-run"))
    );
}

#[test]
fn cancel_card_denies_unknown_and_terminal_cards() {
    use crate::service::CancelCardOutcome;
    use yi_agent_kanban_core::card::CardState;

    let temp = tempfile::tempdir().unwrap();
    let service = BoardService::new(temp.path().join("state"), temp.path().to_path_buf(), None);

    persist::with_board(&service.state_dir, |board| {
        let now = chrono::Local::now();
        for (id, state) in [
            ("c-done", CardState::Done),
            ("c-fail", CardState::Failed),
            ("c-cancel", CardState::Cancelled),
        ] {
            let cid = CardId::new(id);
            board.enqueue(
                cid.clone(),
                PathBuf::from(format!("docs/{id}-spec.md")),
                PathBuf::from(format!("docs/{id}-plan.md")),
                now,
            );
            board.transition(&cid, state).unwrap();
        }
        Ok(())
    })
    .unwrap();

    assert!(matches!(
        service.cancel_card("no-such-card").unwrap(),
        CancelCardOutcome::Denied(reason) if reason.contains("unknown card")
    ));
    for id in ["c-done", "c-fail", "c-cancel"] {
        assert!(matches!(
            service.cancel_card(id).unwrap(),
            CancelCardOutcome::Denied(reason) if reason.contains("cannot be cancelled")
        ));
    }
}

/// 取消一张**正在合并**（`merge.lock` 已持有、记录已 `Accepted`）的卡：只把卡
/// 迁到 `Cancelled`，绝不直接拆安全门（`merge.lock` / `merge_attempt.json`）。
/// 门仍要等原合并会话明确空闲才由既有放门路径释放（spec §5 第 1 条）。
#[test]
fn cancel_card_keeps_merge_gate_until_the_session_is_idle() {
    use crate::service::{CancelCardOutcome, DriverAction};
    use yi_agent_kanban_core::card::CardState;

    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let resume_caps = caps(&["resume_append"]);

    // 1) 派发一次真实合并回合：盘上有安全记录、holder 指向 card-1。
    service.merge_request("card-1").unwrap();
    let action = service
        .driver_step(&[], &[], None, &resume_caps)
        .unwrap()
        .expect("a merge turn");
    assert!(
        matches!(action, DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"),
        "{action:?}"
    );
    let action_id = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt on record")
        .action_id;
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .map(|holder| holder.card_id),
        Some("card-1".to_string()),
        "dispatch must hold the gate for card-1"
    );

    // 2) 宿主的成功回报：记录由 Pending 升到 Accepted（会话仍忙，门不放）。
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
            &resume_caps,
        )
        .unwrap();
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .map(|record| record.phase),
        Some(crate::merge_attempt::MergePhase::Accepted),
        "the success report accepts the attempt"
    );
    assert!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_some(),
        "accepted but busy session must keep the gate"
    );

    // 3) 用户取消这张正在合并的卡：卡到终态，但门与记录原样保留。
    assert_eq!(
        service.cancel_card("card-1").unwrap(),
        CancelCardOutcome::Cancelled {
            thread_id: Some("thread-1".to_string()),
        }
    );
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::Cancelled
    );
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .map(|record| record.phase),
        Some(crate::merge_attempt::MergePhase::Accepted),
        "cancel_card must not clear the merge attempt record"
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .map(|holder| holder.card_id),
        Some("card-1".to_string()),
        "cancel_card must not hard-clear the merge safety gate"
    );

    // 4) 会话仍忙（idle=false, alive=true）：即使卡已 Cancelled 也不放门。
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[],
            Some(1),
            &resume_caps,
        )
        .unwrap();
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir)
            .unwrap()
            .map(|record| record.phase),
        Some(crate::merge_attempt::MergePhase::Accepted),
        "a busy merge session must keep the gate even after cancel"
    );
    assert!(
        crate::merge_lock::read_holder_strict(&service.state_dir)
            .unwrap()
            .is_some(),
        "a busy merge session must keep the holder even after cancel"
    );

    // 5) 会话明确空闲（idle=true, alive=true）且仓库干净：既有放门路径结算。
    service
        .driver_step(&[facts("thread-1", true, true)], &[], Some(1), &resume_caps)
        .unwrap();
    assert_eq!(
        crate::merge_attempt::read(&service.state_dir).unwrap(),
        None,
        "idle after cancel releases the settled merge attempt"
    );
    assert_eq!(
        crate::merge_lock::read_holder_strict(&service.state_dir).unwrap(),
        None,
        "idle after cancel clears the gate holder"
    );
    assert!(
        wait_until(|| matches!(
            crate::merge_lock::acquire_with_holder(&service.state_dir, "next"),
            Ok(crate::merge_lock::MergeAttempt::Granted(_))
        )),
        "the next merge must be able to take the gate once released"
    );
}

// ---- Task 4: `done` 之后异步回收 `<card.workdir>/yi-agent-rs/target` ----

/// 造一张只供 [`super::merge_queue::resolve_safe_card_target_dir`] 校验的卡。
///
/// 该函数是纯函数（不落盘、不删任何东西），所以卡片可以直接构造，不必走
/// 一整条状态迁移。
fn cleanup_card(
    workdir: Option<PathBuf>,
    state: CardState,
    kind: CardKind,
) -> yi_agent_kanban_core::card::Card {
    yi_agent_kanban_core::card::Card {
        id: CardId::new("card-1"),
        spec_path: PathBuf::from("a.spec.md"),
        plan_path: PathBuf::from("a.plan.md"),
        state,
        enqueued_at: at(),
        order: 0,
        workdir,
        task_id: None,
        thread_id: None,
        origin_thread_id: None,
        kind,
        source_ref: None,
        base_ref: None,
        origin_card: None,
        archived: false,
        terminal_at: None,
        detail: None,
        title: None,
        merge_queued_at: None,
        merge_priority: None,
        depends_on: Vec::new(),
        auto_merge_opt_out: false,
    }
}

/// 建一条真实存在的 kanban worktree 目录骨架：`<project>/.worktrees/kanban/<slug>`，
/// 内含真实的 `yi-agent-rs/target`（带一个编译产物占位文件）。
fn kanban_worktree_with_target(dir: &std::path::Path, slug: &str) -> (PathBuf, PathBuf, PathBuf) {
    let project = dir.to_path_buf();
    let workdir = project.join(".worktrees").join("kanban").join(slug);
    let target = workdir.join("yi-agent-rs").join("target");
    std::fs::create_dir_all(target.join("debug")).unwrap();
    std::fs::write(target.join("debug").join("artifact"), "built\n").unwrap();
    (project, workdir, target)
}

#[test]
fn resolve_safe_card_target_dir_accepts_done_implementation_card_in_kanban_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let (project, workdir, target) = kanban_worktree_with_target(dir.path(), "card-1");
    // 主仓库的 target 也真实存在：解析结果绝不能落到它上面。
    let main_target = project.join("yi-agent-rs").join("target");
    std::fs::create_dir_all(&main_target).unwrap();

    let card = cleanup_card(
        Some(workdir.clone()),
        CardState::Done,
        CardKind::Implementation,
    );
    let resolved = super::merge_queue::resolve_safe_card_target_dir(&project, &card)
        .expect("a done implementation card in a kanban worktree resolves its target dir");
    assert_eq!(
        resolved,
        std::fs::canonicalize(&target).unwrap(),
        "the resolved dir must be the card worktree's own canonical target"
    );
    assert_ne!(
        resolved,
        std::fs::canonicalize(&main_target).unwrap(),
        "the main checkout's target is never the cleanup target"
    );
    assert!(
        target.join("debug").join("artifact").is_file(),
        "validation is pure: nothing may be deleted while resolving"
    );

    // 没有 target 的 worktree（从没编译过）⇒ 无事可做。
    std::fs::remove_dir_all(&target).unwrap();
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &card),
        None,
        "a worktree without yi-agent-rs/target resolves to nothing"
    );
}

#[test]
fn resolve_safe_card_target_dir_rejects_non_done_card() {
    let dir = tempfile::tempdir().unwrap();
    let (project, workdir, target) = kanban_worktree_with_target(dir.path(), "card-1");

    for state in [
        CardState::PreQueued,
        CardState::Queued,
        CardState::Running,
        CardState::NeedsYou,
        CardState::AwaitingMerge,
        CardState::MergeQueued,
        CardState::Failed,
        CardState::Cancelled,
    ] {
        let card = cleanup_card(Some(workdir.clone()), state, CardKind::Implementation);
        assert_eq!(
            super::merge_queue::resolve_safe_card_target_dir(&project, &card),
            None,
            "a {state:?} card must never have its build tree cleaned"
        );
    }

    // 已 `done` 但没绑 worktree 的卡：无从谈起。
    let unbound = cleanup_card(None, CardState::Done, CardKind::Implementation);
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &unbound),
        None,
        "a done card without a workdir must be rejected"
    );
    assert!(
        target.join("debug").join("artifact").is_file(),
        "a rejected card must leave its build tree untouched"
    );
}

#[test]
fn resolve_safe_card_target_dir_rejects_main_repo_and_merge_kind_card() {
    let dir = tempfile::tempdir().unwrap();
    let (project, workdir, _target) = kanban_worktree_with_target(dir.path(), "card-1");
    let main_target = project.join("yi-agent-rs").join("target");
    std::fs::create_dir_all(main_target.join("debug")).unwrap();
    std::fs::write(main_target.join("debug").join("precious"), "keep\n").unwrap();

    // 实现卡但 workdir 指向主仓库：主检出不是任何一张卡的开发树。
    let main_card = cleanup_card(
        Some(project.clone()),
        CardState::Done,
        CardKind::Implementation,
    );
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &main_card),
        None,
        "a card whose workdir is the main checkout must be rejected"
    );

    // 合并卡即使落在 kanban worktree 里也不清：它从不拥有编译产物。
    let merge_card = cleanup_card(Some(workdir.clone()), CardState::Done, CardKind::Merge);
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &merge_card),
        None,
        "a merge card must never trigger target cleanup"
    );

    assert!(
        main_target.join("debug").join("precious").is_file(),
        "the main checkout's target must survive"
    );
    assert!(
        workdir.join("yi-agent-rs").join("target").is_dir(),
        "a rejected merge card must leave its tree untouched"
    );
}

#[test]
fn resolve_safe_card_target_dir_rejects_outside_kanban_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _workdir, _target) = kanban_worktree_with_target(dir.path(), "card-1");

    // 1) kanban 根自己（不是某张卡的 worktree）。
    let kanban_root = project.join(".worktrees").join("kanban");
    std::fs::create_dir_all(kanban_root.join("yi-agent-rs").join("target")).unwrap();
    let root_card = cleanup_card(
        Some(kanban_root.clone()),
        CardState::Done,
        CardKind::Implementation,
    );
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &root_card),
        None,
        "the kanban root itself is not a card worktree"
    );

    // 2) 同项目另一层 worktree（`.worktrees/wt-1`，不在 kanban 下）。
    let sibling = project.join(".worktrees").join("wt-1");
    std::fs::create_dir_all(sibling.join("yi-agent-rs").join("target")).unwrap();
    let sibling_card = cleanup_card(Some(sibling), CardState::Done, CardKind::Implementation);
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &sibling_card),
        None,
        "worktrees outside .worktrees/kanban are not card worktrees"
    );

    // 3) 项目之外的目录（哪怕它长得像一棵 worktree）。
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("yi-agent-rs").join("target")).unwrap();
    let outside_card = cleanup_card(
        Some(outside.path().to_path_buf()),
        CardState::Done,
        CardKind::Implementation,
    );
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &outside_card),
        None,
        "a directory outside the project must be rejected"
    );

    // 4) workdir 根本不存在。
    let missing_card = cleanup_card(
        Some(kanban_root.join("does-not-exist")),
        CardState::Done,
        CardKind::Implementation,
    );
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &missing_card),
        None,
        "a missing workdir must be rejected"
    );

    assert!(
        outside.path().join("yi-agent-rs").join("target").is_dir(),
        "a rejected directory must stay intact"
    );
}

#[test]
fn resolve_safe_card_target_dir_rejects_symlink_target_or_symlink_escape() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_path_buf();
    let main_target = project.join("yi-agent-rs").join("target");
    std::fs::create_dir_all(main_target.join("debug")).unwrap();
    std::fs::write(main_target.join("debug").join("precious"), "keep\n").unwrap();

    // (a) `yi-agent-rs/target` 自己是指向主仓库 target 的符号链接：跟着它删就是
    //     把主检出的编译缓存清空。
    let workdir = project.join(".worktrees").join("kanban").join("card-1");
    std::fs::create_dir_all(workdir.join("yi-agent-rs")).unwrap();
    symlink(&main_target, workdir.join("yi-agent-rs").join("target")).unwrap();
    let card = cleanup_card(
        Some(workdir.clone()),
        CardState::Done,
        CardKind::Implementation,
    );
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &card),
        None,
        "a symlinked target must be rejected"
    );

    // (b) 中间目录 `yi-agent-rs` 是指向 worktree 之外的符号链接：终点 `target` 本身
    //     是个真目录，但规范路径已经逃出 worktree。
    let escaped = tempfile::tempdir().unwrap();
    let escape_root = escaped.path().join("shared");
    std::fs::create_dir_all(escape_root.join("target").join("debug")).unwrap();
    std::fs::write(
        escape_root.join("target").join("debug").join("keep"),
        "keep\n",
    )
    .unwrap();
    let workdir_b = project.join(".worktrees").join("kanban").join("card-2");
    std::fs::create_dir_all(&workdir_b).unwrap();
    symlink(&escape_root, workdir_b.join("yi-agent-rs")).unwrap();
    let card_b = cleanup_card(
        Some(workdir_b.clone()),
        CardState::Done,
        CardKind::Implementation,
    );
    assert_eq!(
        super::merge_queue::resolve_safe_card_target_dir(&project, &card_b),
        None,
        "an intermediate symlink escaping the worktree must be rejected"
    );

    assert!(
        main_target.join("debug").join("precious").is_file(),
        "the symlink's real destination must survive"
    );
    assert!(
        escape_root
            .join("target")
            .join("debug")
            .join("keep")
            .is_file(),
        "the escaped destination must survive"
    );
}

#[test]
fn release_settled_merge_gate_triggers_async_target_cleanup_on_done() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let (service, _source) = service_with_merge_bound_card(&project);
    let workdir = stored_card(&service, "card-1")
        .workdir
        .expect("the merge-bound card is bound to a real worktree");

    // 卡片开发树的编译产物，以及两样**绝不能**被带走的东西：源码与线程库。
    let target = workdir.join("yi-agent-rs").join("target");
    std::fs::create_dir_all(target.join("debug")).unwrap();
    std::fs::write(target.join("debug").join("artifact"), "built\n").unwrap();
    let readme = workdir.join("README.md");
    let threads_db = workdir.join(".yi-agent").join("threads").join("threads.db");
    std::fs::create_dir_all(threads_db.parent().unwrap()).unwrap();
    std::fs::write(&threads_db, "sqlite\n").unwrap();
    assert!(readme.is_file(), "the worktree fixture ships a README.md");
    // 主检出的 target 一并放好：清理绝不能碰到它。
    let main_target = project.join("yi-agent-rs").join("target");
    std::fs::create_dir_all(main_target.join("debug")).unwrap();
    std::fs::write(main_target.join("debug").join("precious"), "keep\n").unwrap();

    let resume_caps = caps(&["resume_append"]);
    service.merge_request("card-1").unwrap();
    service
        .driver_step(&[], &[], None, &resume_caps)
        .unwrap()
        .expect("a merge turn");
    let action_id = crate::merge_attempt::read(&service.state_dir)
        .unwrap()
        .expect("the attempt on record")
        .action_id;
    service
        .driver_step(
            &[facts("thread-1", false, true)],
            &[DriverResult {
                action_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(1),
            &resume_caps,
        )
        .unwrap();
    // 模型判定合并成功并落 `done`。
    service.set_state("card-1", CardState::Done, None).unwrap();
    // 清理只放门之后才跑：这一拍之前 target 必须还在（工具在跑，不该提前删）。
    assert!(
        target.is_dir(),
        "the build tree must still exist until the merge gate is released"
    );

    // 匹配会话明确 idle → 放门 → 异步清理在后台线程里发生。
    service
        .driver_step(&[facts("thread-1", true, true)], &[], None, &resume_caps)
        .unwrap();
    assert!(
        wait_until(|| !target.exists()),
        "the card's yi-agent-rs/target must be deleted asynchronously after the done gate release"
    );
    assert!(readme.is_file(), "source files must survive the cleanup");
    assert!(
        threads_db.is_file(),
        "the thread database must survive the cleanup"
    );
    assert!(
        main_target.join("debug").join("precious").is_file(),
        "the main checkout's target must survive the cleanup"
    );
}
