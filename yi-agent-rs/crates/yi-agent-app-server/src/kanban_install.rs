//! 「这个项目装过看板」的权威事实。
//!
//! 存成 `<project>/.yi-agent/superpowers-kanban/added.json`，判据只是**文件在不在**。
//!
//! # 为什么不复用监督清单
//!
//! 清单是「怎么启动进程」的技术配置：随二进制升级被 `refresh` 重写、随开关拨动
//! 被删/写、随 `.yi-agent/supervisors/` 被清理而消失。若把「用户装过看板」也放在
//! 清单里，清单丢失时用户的看板就凭空消失——那正是这次要消灭的行为。
//!
//! 本模块只被两个显式动作调用：添加、移除。没有任何自动流程会创建或删除它。

// 本模块先落地「事实层」，调用方（`kanban_add` / `kanban_remove` / `kanban_installed`
// 三个 RPC）在同一分支的后续提交里接上（见 lead_loop.rs 对预留取值的同一处理）。
// 接线完成后这条 allow 必须删掉，否则会掩盖真正的死代码。
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// 看板的状态目录名。与看板二进制、清单 `name`、`switch_key` 同一套约定。
const PLUGIN_NAME: &str = "superpowers-kanban";

/// `<project>/.yi-agent/superpowers-kanban`。
fn state_dir(project: &Path) -> PathBuf {
    yi_agent_supervisors::supervisor::Layout::for_workdir(project).state_dir(PLUGIN_NAME)
}

/// `<project>/.yi-agent/superpowers-kanban/added.json`。
pub(crate) fn added_path(project: &Path) -> PathBuf {
    state_dir(project).join("added.json")
}

/// 这个项目添加过看板吗。**只看文件在不在**，不解析内容。
pub(crate) fn is_added(project: &Path) -> bool {
    added_path(project).is_file()
}

/// 记下「这个项目添加了看板」。
///
/// `switch_at_add` 只写进文件供排查（用户报「我添加了却没生效」时能分清是全局
/// 开关关着还是别的原因），**不参与任何自动决策**。
pub(crate) fn mark_added(project: &Path, switch_at_add: bool) -> Result<(), String> {
    let path = added_path(project);
    let dir = path.parent().expect("added.json always has a parent");
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let value = serde_json::json!({
        "added_at": chrono::Local::now().to_rfc3339(),
        "switch_at_add": switch_at_add,
    });
    let text = serde_json::to_string_pretty(&value)
        .map_err(|error| format!("cannot encode the record: {error}"))?;
    std::fs::write(&path, format!("{text}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// 抹掉「已添加」记录。**不碰任何看板数据**。本来就没有记录也不算错误（幂等）。
pub(crate) fn unmark_added(project: &Path) -> Result<(), String> {
    let path = added_path(project);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
    }
}

/// 在给定项目里挑出添加过看板的那些（保持传入顺序）。
pub(crate) fn installed_among(projects: &[PathBuf]) -> Vec<String> {
    projects
        .iter()
        .filter(|project| is_added(project))
        .map(|project| project.to_string_lossy().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_project_is_not_added() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_added(dir.path()));
        assert!(!added_path(dir.path()).exists());
    }

    #[test]
    fn marking_creates_the_record_and_only_that_project() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        mark_added(&a, true).unwrap();

        assert!(is_added(&a));
        // 核心不变量：另一个项目一个字节都不该被创建。
        assert!(!is_added(&b));
        assert!(!b.join(".yi-agent").exists());
    }

    #[test]
    fn the_record_carries_the_switch_state_for_diagnosis() {
        let dir = tempfile::tempdir().unwrap();
        mark_added(dir.path(), false).unwrap();
        let text = std::fs::read_to_string(added_path(dir.path())).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["switch_at_add"], false);
        assert!(value["added_at"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn unmarking_removes_the_record_but_keeps_board_data() {
        let dir = tempfile::tempdir().unwrap();
        mark_added(dir.path(), true).unwrap();
        let board = added_path(dir.path()).parent().unwrap().join("board.json");
        std::fs::write(&board, r#"{"cards":[],"next_order":0}"#).unwrap();

        unmark_added(dir.path()).unwrap();

        assert!(!is_added(dir.path()));
        // 数据必须原地保留——移除只停服务。
        assert!(board.exists());
    }

    #[test]
    fn unmarking_a_project_that_was_never_added_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(unmark_added(dir.path()).is_ok());
    }

    #[test]
    fn installed_among_reports_only_projects_with_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        mark_added(&a, true).unwrap();

        let got = installed_among(&[a.clone(), b.clone()]);
        assert_eq!(got, vec![a.to_string_lossy().to_string()]);
    }
}
