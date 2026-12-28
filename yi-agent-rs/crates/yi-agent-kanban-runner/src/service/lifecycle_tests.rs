use super::*;

/// 安装 / 卸载期的宿主登记写入表（同构分支：同一套「临时 home + 临时项目」
/// 夹具，只差受管与否 + create/remove）：
/// - 受管 create 不写宿主登记（但照建自己的状态目录）；
/// - 受管 remove 不碰宿主登记（宿主的既有条目逐字节不变）；
/// - standalone（无宿主可代劳）仍写共享登记。
#[test]
fn install_registry_writes_are_table_driven() {
    #[derive(Clone, Copy)]
    enum Case {
        ManagedCreate,
        ManagedRemove,
        StandaloneCreate,
    }
    let cases = [
        (
            "a managed install does not write the host's registry",
            Case::ManagedCreate,
        ),
        (
            "a managed install leaves the host's registry alone on remove",
            Case::ManagedRemove,
        ),
        (
            "a standalone install still registers as resident",
            Case::StandaloneCreate,
        ),
    ];
    for (label, case) in cases {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let managed = !matches!(case, Case::StandaloneCreate);
        let mut before_remove = None;
        if matches!(case, Case::ManagedRemove) {
            // 先由"宿主"写一条别的项目的登记，再让受管插件 remove。
            std::fs::create_dir_all(dir.path().join("home/.yi-agent")).unwrap();
            let other = dir.path().join("other");
            resident::require(&dir.path().join("home/.yi-agent"), &other, "someone-else").unwrap();
            before_remove = Some(std::fs::read_to_string(registry(dir.path())).unwrap());
        }
        let service = BoardService::new(
            dir.path().join(".yi-agent/superpowers-kanban"),
            project.clone(),
            Some(dir.path().join("home")),
        );
        let service = if managed {
            service.with_managed(true)
        } else {
            service
        };
        match case {
            Case::ManagedCreate => {
                service.lifecycle_create(&project).unwrap();
                // 自己的状态目录照建——那是插件的数据目录，不归宿主。
                assert!(
                    project.join(".yi-agent/superpowers-kanban").is_dir(),
                    "{label}"
                );
                assert!(
                    !registry(dir.path()).exists(),
                    "{label}: a managed plugin must not write the host's resident registry"
                );
            }
            Case::ManagedRemove => {
                service.lifecycle_remove(&project).unwrap();
                let after = std::fs::read_to_string(registry(dir.path())).unwrap();
                assert_eq!(
                    Some(after),
                    before_remove,
                    "{label}: the host's registry must be byte-identical"
                );
            }
            Case::StandaloneCreate => {
                service.lifecycle_create(&project).unwrap();
                assert!(registry(dir.path()).exists(), "{label}");
            }
        }
    }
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

/// create/remove 生命周期的同构分支表：每条都只差「调用次数 / 调用前是否
/// 先建过」，断言登记文件的内容、幂等与状态目录的存在性。
#[test]
fn lifecycle_create_and_remove_outcomes_are_table_driven() {
    #[derive(Clone, Copy)]
    enum Case {
        CreateRegisters,
        CreateTwiceIsIdempotent,
        RemoveUnregistersAndDeletesState,
        RemoveNeverCreatedIsSafe,
    }
    let cases = [
        (
            "lifecycle_create_registers_the_project",
            Case::CreateRegisters,
        ),
        (
            "lifecycle_create_is_idempotent",
            Case::CreateTwiceIsIdempotent,
        ),
        (
            "lifecycle_remove_unregisters_and_stops",
            Case::RemoveUnregistersAndDeletesState,
        ),
        (
            "lifecycle_remove_is_safe_to_repeat",
            Case::RemoveNeverCreatedIsSafe,
        ),
    ];
    for (label, case) in cases {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path());
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        match case {
            Case::CreateRegisters => {
                service.lifecycle_create(&project).unwrap();
                // 登记落在宿主读的那个文件里，形状与宿主契约一致。
                let text = std::fs::read_to_string(registry(dir.path())).unwrap();
                let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(
                    value["projects"][0]["project"],
                    project.to_string_lossy().as_ref(),
                    "{label}"
                );
                assert_eq!(
                    value["projects"][0]["required_by"][0], "superpowers-kanban",
                    "{label}"
                );
                // 插件自己的状态目录也建出来了。
                assert!(
                    project.join(".yi-agent/superpowers-kanban").is_dir(),
                    "{label}"
                );
            }
            Case::CreateTwiceIsIdempotent => {
                service.lifecycle_create(&project).unwrap();
                service.lifecycle_create(&project).unwrap();
                let text = std::fs::read_to_string(registry(dir.path())).unwrap();
                assert_eq!(
                    text.matches("superpowers-kanban").count(),
                    1,
                    "{label}: {text}"
                );
            }
            Case::RemoveUnregistersAndDeletesState => {
                service.lifecycle_create(&project).unwrap();
                service.lifecycle_remove(&project).unwrap();
                // 「不再登记」+「状态目录已删」——不是「进程已停」（那是宿主的活）。
                let projects = resident::list(&dir.path().join("home/.yi-agent"));
                assert!(projects.is_empty(), "{label}: {projects:?}");
                assert!(
                    !project.join(".yi-agent/superpowers-kanban").exists(),
                    "{label}"
                );
            }
            Case::RemoveNeverCreatedIsSafe => {
                // 从未 create 过也能 remove（幂等），再来一次也安全。
                service.lifecycle_remove(&project).unwrap();
                service.lifecycle_remove(&project).unwrap();
            }
        }
    }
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
