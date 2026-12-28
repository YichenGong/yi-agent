use super::*;

/// 受管实例：登记归宿主，插件一个字节都不写宿主登记文件。
#[test]
fn a_managed_install_does_not_write_the_hosts_registry() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let service = BoardService::new(
        dir.path().join(".yi-agent/superpowers-kanban"),
        project.clone(),
        Some(dir.path().join("home")),
    )
    .with_managed(true);

    service.lifecycle_create(&project).unwrap();

    // 自己的状态目录照建——那是插件的数据目录，不归宿主。
    assert!(project.join(".yi-agent/superpowers-kanban").is_dir());
    // 宿主登记文件**不存在**：设计 §7.1 说这由宿主管。
    assert!(
        !registry(dir.path()).exists(),
        "a managed plugin must not write the host's resident registry"
    );
}

/// 受管实例的 remove 也不去动宿主登记（否则会把宿主别的条目一起重写）。
#[test]
fn a_managed_install_leaves_the_hosts_registry_alone_on_remove() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    // 先由"宿主"写一条别的项目的登记，再让受管插件 remove。
    std::fs::create_dir_all(dir.path().join("home/.yi-agent")).unwrap();
    let other = dir.path().join("other");
    resident::require(&dir.path().join("home/.yi-agent"), &other, "someone-else").unwrap();
    let before = std::fs::read_to_string(registry(dir.path())).unwrap();

    let service = BoardService::new(
        dir.path().join(".yi-agent/superpowers-kanban"),
        project.clone(),
        Some(dir.path().join("home")),
    )
    .with_managed(true);
    service.lifecycle_remove(&project).unwrap();

    let after = std::fs::read_to_string(registry(dir.path())).unwrap();
    assert_eq!(before, after, "the host's registry must be byte-identical");
}

/// standalone（无宿主）仍写共享登记：那时没有宿主可以代劳。
#[test]
fn a_standalone_install_still_registers_as_resident() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let service = BoardService::new(
        dir.path().join(".yi-agent/superpowers-kanban"),
        project.clone(),
        Some(dir.path().join("home")),
    );

    service.lifecycle_create(&project).unwrap();

    assert!(registry(dir.path()).exists());
}

/// 建一个把 `home` 指到临时目录的 service（登记与租约都不碰真实 HOME）。
fn service(dir: &Path) -> BoardService {
    let state_dir = dir.join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    BoardService::new(state_dir, dir.to_path_buf(), Some(dir.join("home")))
}

fn registry(dir: &Path) -> PathBuf {
    dir.join("home/.yi-agent/resident-daemons.json")
}

#[test]
fn lifecycle_create_registers_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();

    service.lifecycle_create(&project).unwrap();

    // 登记落在宿主读的那个文件里，形状与宿主契约一致。
    let text = std::fs::read_to_string(registry(dir.path())).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        value["projects"][0]["project"],
        project.to_string_lossy().as_ref()
    );
    assert_eq!(value["projects"][0]["required_by"][0], "superpowers-kanban");
    // 插件自己的状态目录也建出来了。
    assert!(project.join(".yi-agent/superpowers-kanban").is_dir());
}

#[test]
fn lifecycle_create_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();

    service.lifecycle_create(&project).unwrap();
    service.lifecycle_create(&project).unwrap();

    let text = std::fs::read_to_string(registry(dir.path())).unwrap();
    assert_eq!(text.matches("superpowers-kanban").count(), 1, "{text}");
}

#[test]
fn lifecycle_remove_unregisters_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    service.lifecycle_create(&project).unwrap();

    service.lifecycle_remove(&project).unwrap();

    // 「不再登记」+「状态目录已删」——不是「进程已停」（那是宿主的活）。
    let projects = resident::list(&dir.path().join("home/.yi-agent"));
    assert!(projects.is_empty(), "{projects:?}");
    assert!(!project.join(".yi-agent/superpowers-kanban").exists());
}

#[test]
fn lifecycle_remove_is_safe_to_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();

    // 从未 create 过也能 remove（幂等），再来一次也安全。
    service.lifecycle_remove(&project).unwrap();
    service.lifecycle_remove(&project).unwrap();
}

#[test]
fn the_dispatch_channel_exposes_lifecycle_create_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let state_dir = dir.path().join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();

    // 走注入版分派：生产入口 `dispatch()` 里的 `service_for` 用 `home = None`，
    // 那会落到**真实** `$HOME/.yi-agent`——测试绝不能写用户的真登记表
    // （失败时会把临时目录的登记永久漏进去）。
    let service = BoardService::new(
        state_dir.clone(),
        project.clone(),
        Some(dir.path().join("home")),
    );

    let created = crate::dispatch::dispatch_with_service(
        &service,
        &state_dir,
        None,
        "lifecycle/create",
        &serde_json::json!({ "project": project.to_string_lossy() }),
    )
    .unwrap();
    assert_eq!(created["ok"], true);

    let removed = crate::dispatch::dispatch_with_service(
        &service,
        &state_dir,
        None,
        "lifecycle/remove",
        &serde_json::json!({ "project": project.to_string_lossy() }),
    )
    .unwrap();
    assert_eq!(removed["ok"], true);

    // 登记写在注入的 home 下，真实 `$HOME` 未被碰过。
    assert!(registry(dir.path()).exists());
    assert!(resident::list(&dir.path().join("home/.yi-agent")).is_empty());
}

#[test]
fn lifecycle_needs_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();

    // 缺 project：给一条说清楚的错，而不是静默 no-op。create 与 remove 都要挡。
    for method in ["lifecycle/create", "lifecycle/remove"] {
        let error =
            crate::dispatch::dispatch(&state_dir, method, &serde_json::json!({})).unwrap_err();
        assert!(error.contains("project"), "{method}: {error}");
        let error =
            crate::dispatch::dispatch(&state_dir, method, &serde_json::json!({ "project": "" }))
                .unwrap_err();
        assert!(error.contains("project"), "{method}: {error}");
    }
}
