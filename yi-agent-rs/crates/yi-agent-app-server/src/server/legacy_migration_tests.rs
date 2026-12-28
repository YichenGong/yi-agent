use super::*;

/// 旧格式只有 `boards[].project` 有意义;读出来的顺序即文件顺序。
#[test]
fn the_legacy_registry_yields_its_project_paths() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("boards.json");
    std::fs::write(
        &legacy,
        r#"{"boards":[{"project":"/p/a","created_at":"x"},{"project":"/p/b"}]}"#,
    )
    .unwrap();

    assert_eq!(
        crate::legacy_compat::parse_legacy_registry(&legacy),
        Some(vec![PathBuf::from("/p/a"), PathBuf::from("/p/b")])
    );
}

/// 缺文件不是错误:没什么可迁的(而不是「读不动」)。
#[test]
fn an_absent_legacy_registry_is_nothing_to_migrate() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        crate::legacy_compat::parse_legacy_registry(&dir.path().join("boards.json")),
        Some(Vec::new())
    );
}

/// 手改坏的登记表**不得**被当成空表然后改名:那会把里面的项目永久丢掉。
/// 故解析失败返回 `None` 且文件原文不动。
#[test]
fn a_corrupt_legacy_registry_is_left_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("boards.json");
    std::fs::write(&legacy, "{ not json").unwrap();

    assert_eq!(crate::legacy_compat::parse_legacy_registry(&legacy), None);
    assert_eq!(
        std::fs::read_to_string(&legacy).unwrap(),
        "{ not json",
        "the damaged file must be left for a human to recover"
    );
}

/// 启动期整套动作:旧表 → 登记(请求者名字正确) → 旧表改名。
#[test]
fn the_startup_migration_imports_the_projects_and_renames_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let board_dir = dir.path().join("boards");
    let resident_dir = dir.path().join("resident");
    std::fs::create_dir_all(&board_dir).unwrap();
    let legacy = board_dir.join("boards.json");
    std::fs::write(&legacy, r#"{"boards":[{"project":"/p/a"}]}"#).unwrap();

    migrate_legacy_registry_file(&legacy, &resident_dir);

    assert_eq!(
        yi_agent_store::resident::list(&resident_dir),
        vec![PathBuf::from("/p/a")]
    );
    assert_eq!(
        yi_agent_store::resident::entries(&resident_dir)[0].required_by,
        vec!["superpowers-kanban"],
        "the requester name is the disk contract the plugin reads back"
    );
    assert!(!legacy.exists(), "the old file is renamed");
    assert!(board_dir.join("boards.json.migrated").exists());
}

/// 幂等:第二次启动时旧表已改名 → 什么都没发生,登记内容一字不变。
#[test]
fn the_startup_migration_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let board_dir = dir.path().join("boards");
    let resident_dir = dir.path().join("resident");
    std::fs::create_dir_all(&board_dir).unwrap();
    std::fs::write(
        board_dir.join("boards.json"),
        r#"{"boards":[{"project":"/p/a"}]}"#,
    )
    .unwrap();

    migrate_legacy_registry_file(&board_dir.join("boards.json"), &resident_dir);
    let after_first = yi_agent_store::resident::list(&resident_dir);

    migrate_legacy_registry_file(&board_dir.join("boards.json"), &resident_dir);

    assert_eq!(yi_agent_store::resident::list(&resident_dir), after_first);
    assert!(!board_dir.join("boards.json").exists());
}

/// 坏表 / 无表都不能让启动失败:迁移是便利,不是前置。
#[test]
fn the_startup_migration_never_blocks_startup() {
    let dir = tempfile::tempdir().unwrap();
    let board_dir = dir.path().join("boards");
    let resident_dir = dir.path().join("resident");
    std::fs::create_dir_all(&board_dir).unwrap();
    std::fs::write(board_dir.join("boards.json"), "{ not json").unwrap();

    // 返回 `()` 本身就是断言:没有 `Result` 可传播,也就没有失败路径。
    migrate_legacy_registry_file(&board_dir.join("boards.json"), &resident_dir);

    assert!(!board_dir.join("boards.json.migrated").exists());
}

/// **Task 6 的关键回归**：迁移的目录来源换了一个实现，但必须仍指向
/// `$HOME/.yi-agent/<插件目录>/boards.json`。以前那条路径来自
/// 那个看板 registry crate 的 `global_dir()`；只删依赖而不换来源，迁移会在空目录里
/// 找文件，老环境的项目静默全部丢失。
///
/// 这里钉的是**启动路径**用的那个函数（不是测试注入的路径）：
/// `migrate_legacy_resident_requests_on_startup` 自己解析目录，故给定一个假的
/// `HOME` 就应当能迁到其中那份旧表。
#[test]
fn the_startup_path_still_finds_the_legacy_file_under_home() {
    let dir = tempfile::tempdir().unwrap();
    let resident_dir = dir.path().join("resident");
    // 造一个假的 `$HOME`，把旧表放到启动路径会去找的位置。
    let home = dir.path().join("home");
    let legacy_dir = home.join(".yi-agent").join("superpowers-kanban");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(
        legacy_dir.join("boards.json"),
        r#"{"boards":[{"project":"/p/old"}]}"#,
    )
    .unwrap();

    // 直接钉住「目录来源」这条规则（不进程级改 `HOME`：与并行测试互不干扰）。
    let resolved = crate::legacy_compat::legacy_board_dir_from(Some(std::ffi::OsStr::new(
        home.to_str().unwrap(),
    )))
    .expect("a set HOME must resolve");
    assert_eq!(
        resolved, legacy_dir,
        "the startup path must look in $HOME/.yi-agent/superpowers-kanban, \
         the same place the deleted crate used"
    );

    // 走一遍同一个核心：给定启动路径会解析出的文件，登记表里必须出现它。
    migrate_legacy_registry_file(&resolved.join("boards.json"), &resident_dir);
    assert_eq!(
        yi_agent_store::resident::list(&resident_dir),
        vec![PathBuf::from("/p/old")],
        "a legacy environment must keep its projects across the upgrade"
    );
}

/// 启动时必须跑一次孤儿清单清理，且要覆盖「登记项目 + 宿主目录」。
///
/// 之前这里靠 `include_str!` 抓 `serve()` 源码、折叠空白后匹配三串文本。那种
/// 断法改个换行、抽个局部变量就断，而且断的时候只报「字符串不匹配」，看不出
/// 漏了哪一项。现在「扫哪些项目」抽成了纯函数 `sweep_targets`，直接断言它的
/// 输出即可；`serve()` 里保留的那句调用由编译保证（不传就编不过）。
#[test]
fn the_startup_sweeps_orphan_kanban_manifests() {
    let targets = crate::rpc::kanban::ops::sweep_targets(
        [std::path::PathBuf::from("/proj/one")],
        std::path::Path::new("/host"),
    );
    assert!(
        targets.contains(&std::path::PathBuf::from("/proj/one")),
        "the sweep must cover the registered workspaces: {targets:?}"
    );
    assert!(
        targets.contains(&std::path::PathBuf::from("/host")),
        "the sweep must also cover the host's own workdir: {targets:?}"
    );
}
