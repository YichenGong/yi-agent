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
