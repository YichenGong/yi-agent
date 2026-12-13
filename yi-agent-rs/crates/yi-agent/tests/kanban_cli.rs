//! `yi-agent kanban <verb>` 端到端测试：真实主二进制、真实退出码、纯 stdout。
//!
//! # 这些测试在防什么
//!
//! 1. **stdout 被主程序日志污染**。`manifest` 的 stdout 必须是可直接
//!    `serde_json` 解析的单一 JSON——任何 tracing 行混进来都会让宿主读不到清单。
//! 2. **clap 抢走 `--help`**。看板自己的 `USAGE` 与退出码 2 是它对外契约；
//!    若主二进制的 clap 拦截了 `-h`/`--help`，输出就变成 `yi-agent` 的帮助。
//! 3. **空参数没有落到看板解析器**。`yi-agent kanban` 必须打印看板 `USAGE`
//!    并返回 2，而不是 clap 的 "requires a subcommand" 或 panic。
//! 4. **workdir 输出不纯净**。它要能直接当路径用，所以只能有项目根一行。

use std::process::Command;

fn yi_agent() -> Command {
    Command::new(env!("CARGO_BIN_EXE_yi-agent"))
}

#[test]
fn kanban_manifest_prints_pure_json_with_kanban_run_args() {
    let output = yi_agent().args(["kanban", "manifest"]).output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("valid utf-8 stdout");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be pure JSON with no tracing lines");
    assert_eq!(parsed["name"], "superpowers-kanban");
    let args = parsed["args"].as_array().expect("args array");
    assert_eq!(args[0], "kanban");
    assert_eq!(args[1], "run");
    let command = parsed["command"].as_str().expect("command string");
    assert!(
        std::path::Path::new(command).is_absolute(),
        "manifest command must be absolute: {command}"
    );
}

#[test]
fn kanban_help_prints_kanban_usage_not_clap_help() {
    let output = yi_agent().args(["kanban", "--help"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("usage: yi-agent kanban <run|add|"),
        "expected kanban usage, got stderr:\n{stderr}"
    );
}

/// 空参数不是 clap 的错误：它必须和 `--help` 一样落到看板解析器，返回 2 并
/// 打印看板的 `USAGE`。
#[test]
fn kanban_without_a_verb_prints_kanban_usage_and_exits_two() {
    let output = yi_agent().args(["kanban"]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("usage: yi-agent kanban <run|add|"),
        "expected kanban usage, got stderr:\n{stderr}"
    );
}

/// 在临时 `state_dir` 上跑一条看板命令，返回退出码与 stdout/stderr。
fn run_kanban(state_dir: &std::path::Path, args: &[&str]) -> (Option<i32>, String, String) {
    let output = yi_agent()
        .arg("kanban")
        .args(args)
        .arg("--state-dir")
        .arg(state_dir)
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn kanban_workdir_prints_project_root_purely() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join(".yi-agent/superpowers-kanban");
    let output = yi_agent()
        .args(["kanban", "workdir", "--state-dir"])
        .arg(&state_dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.trim(), tmp.path().display().to_string());
}

/// `deps` 的三种形态走真实二进制：只读查看未知卡、离线写入、以及写后被 `list`
/// 看见。这是「命令面存在且退出码诚实」的端到端证据，单元测试已经覆盖了细节。
#[test]
fn kanban_deps_views_and_writes_dependencies_offline() {
    use yi_agent_kanban_core::board::Board;
    use yi_agent_kanban_core::card::CardId;

    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();

    let mut board = Board::new();
    let now = chrono::Local::now();
    for id in ["parent", "child"] {
        board.enqueue(
            CardId::new(id),
            format!("{id}.spec.md").into(),
            format!("{id}.plan.md").into(),
            now,
        );
    }
    yi_agent_kanban_runner::persist::save_board(&state_dir.join("board.json"), &board).unwrap();

    // 未知卡：非零退出，且不写任何东西。
    let (code, _, stderr) = run_kanban(&state_dir, &["deps", "ghost"]);
    assert_eq!(code, Some(1), "stderr: {stderr}");
    assert!(stderr.contains("ghost"), "{stderr}");

    // 离线追加：没有 daemon 在听，必须落盘成功。
    let (code, stdout, stderr) = run_kanban(&state_dir, &["deps", "child", "--add", "parent"]);
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");

    // 只读查看必须看得到刚写的依赖。
    let (code, stdout, stderr) = run_kanban(&state_dir, &["deps", "child"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(stdout.contains("parent"), "{stdout}");

    // list 的阻塞摘要：parent 还是 queued，所以 child 是正常等待。
    let (code, stdout, _) = run_kanban(&state_dir, &["list"]);
    assert_eq!(code, Some(0));
    let child_line = stdout.lines().find(|line| line.contains("child")).unwrap();
    assert!(
        child_line.contains("[waiting: parent (queued)]"),
        "{child_line}"
    );

    // --clear 清空后，摘要消失。
    let (code, _, stderr) = run_kanban(&state_dir, &["deps", "child", "--clear"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let (_, stdout, _) = run_kanban(&state_dir, &["list"]);
    let child_line = stdout.lines().find(|line| line.contains("child")).unwrap();
    assert!(!child_line.contains("[waiting"), "{child_line}");
}

/// 互斥操作在真实二进制上也是用法错误（退出码 2），且一个字节都不写。
#[test]
fn kanban_deps_rejects_conflicting_flags_with_usage_exit_code() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    let (code, _, stderr) = run_kanban(&state_dir, &["deps", "c", "--add", "a", "--clear"]);
    assert_eq!(code, Some(2), "stderr: {stderr}");
    assert!(
        !state_dir.join("board.json").exists(),
        "nothing may be written"
    );
}

/// `add --depends-on` 在真实二进制上：未知名前置 → 非零退出且不写投递。
#[test]
fn kanban_add_depends_on_refuses_an_unknown_parent_before_delivering() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join(".yi-agent/superpowers-kanban");
    std::fs::create_dir_all(&state_dir).unwrap();
    let spec = tmp.path().join("new.spec.md");
    let plan = tmp.path().join("new.plan.md");
    std::fs::write(&spec, "# spec").unwrap();
    std::fs::write(&plan, "# plan").unwrap();

    let (code, _, stderr) = run_kanban(
        &state_dir,
        &[
            "add",
            &spec.to_string_lossy(),
            &plan.to_string_lossy(),
            "--depends-on",
            "ghost",
        ],
    );
    assert_eq!(code, Some(1), "stderr: {stderr}");
    assert!(stderr.contains("ghost"), "{stderr}");
    assert!(
        !state_dir.join("inbox").exists(),
        "nothing may be delivered"
    );
}
