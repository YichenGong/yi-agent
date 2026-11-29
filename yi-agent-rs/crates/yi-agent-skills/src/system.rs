use std::path::Path;

use include_dir::{Dir, include_dir};
use sha2::{Digest, Sha256};

static ASSETS_DIR: Dir = include_dir!("$CARGO_MANIFEST_DIR/src/assets");

/// Install bundled system skills into `cache_root`.
///
/// For each skill under `src/assets/`, writes its SKILL.md (and any other files)
/// to `<cache_root>/<skill-name>/`. If the target file already exists and has
/// the same content (by SHA-256), it is skipped. Otherwise it is overwritten.
///
/// Errors are returned; the caller should log and continue on failure.
pub fn install_system_skills(cache_root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(cache_root)?;

    for entry in ASSETS_DIR.dirs() {
        let name = entry
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let target_dir = cache_root.join(&name);
        std::fs::create_dir_all(&target_dir)?;
        write_dir_recursive(entry, &target_dir)?;
    }
    Ok(())
}

fn write_dir_recursive(dir: &Dir, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    for file in dir.files() {
        // file.path() is relative to the include root (e.g. "skill-creator/SKILL.md"),
        // so use just the file name to avoid double-nesting.
        let file_name = file.path().file_name().unwrap();
        let dest = target.join(file_name);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = file.contents();
        if let Ok(existing) = std::fs::read(&dest)
            && hash(&existing) == hash(content)
        {
            continue; // same content, skip
        }
        std::fs::write(&dest, content)?;
    }
    for sub in dir.dirs() {
        let sub_name = sub
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        write_dir_recursive(sub, &target.join(sub_name))?;
    }
    Ok(())
}

fn hash(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn installs_to_empty_dir() {
        let tmp = TempDir::new().unwrap();
        install_system_skills(tmp.path()).unwrap();
        assert!(tmp.path().join("skill-creator/SKILL.md").is_file());
        assert!(tmp.path().join("skill-installer/SKILL.md").is_file());
        // MCP 自助配置:用户在对话里说「帮我加一个 MCP」时靠它。
        assert!(tmp.path().join("mcp-setup/SKILL.md").is_file());
    }

    #[test]
    fn skips_unchanged_content() {
        let tmp = TempDir::new().unwrap();
        install_system_skills(tmp.path()).unwrap();
        let path = tmp.path().join("skill-creator/SKILL.md");
        let mtime1 = std::fs::metadata(&path).unwrap().modified().unwrap();
        // Run again; should skip writing
        install_system_skills(tmp.path()).unwrap();
        let mtime2 = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(mtime1, mtime2);
    }

    #[test]
    fn overwrites_changed_content() {
        let tmp = TempDir::new().unwrap();
        install_system_skills(tmp.path()).unwrap();
        let path = tmp.path().join("skill-creator/SKILL.md");
        // Modify it
        std::fs::write(&path, "modified content").unwrap();
        // Run again; should overwrite
        install_system_skills(tmp.path()).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("Skill Creator")); // back to bundled content
    }

    #[test]
    fn creates_target_dir_if_missing() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("nested/deep");
        install_system_skills(&target).unwrap();
        assert!(target.join("skill-creator/SKILL.md").is_file());
    }

    #[test]
    fn installs_the_git_diff_review_skill() {
        let tmp = tempfile::tempdir().unwrap();
        install_system_skills(tmp.path()).unwrap();
        let path = tmp.path().join("git-diff-review/SKILL.md");
        assert!(path.is_file());
        let body = std::fs::read_to_string(path).unwrap();
        assert!(body.contains("show_git_diff"), "skill must name the tool");
    }

    #[test]
    fn the_git_diff_skill_teaches_commands_not_just_a_base() {
        let tmp = tempfile::tempdir().unwrap();
        install_system_skills(tmp.path()).unwrap();
        let body = std::fs::read_to_string(tmp.path().join("git-diff-review/SKILL.md")).unwrap();
        assert!(body.contains("show_git_diff"), "skill must name the tool");
        assert!(
            body.contains("command"),
            "the tool now takes a command: {body}"
        );
        assert!(body.contains("git log"), "skill must give a log example");
        // 旧版 skill 里也出现过「只读」二字（「只读探查」），故光看这个词是空的：
        // 必须点名的是**沙箱**这条硬约束，模型照它才不去写 `git stash push` 之类。
        assert!(
            body.contains("read-only") || body.contains("只读沙箱"),
            "skill must warn about the read-only SANDBOX, not merely use the word"
        );
        // 三个渲染原语是 `show_git_diff({ as })` 的合法取值，模型得知道可以声明；
        // 少了这条，将来删掉整个 `as` 段落也不会有测试报警。
        for kind in ["diff", "log", "text"] {
            assert!(
                body.contains(kind),
                "the `as` primitives must be documented, missing {kind}"
            );
        }
        // 命令样例是「命令即接口」的全部价值所在，一条都不给等于没教。
        assert!(
            body.contains("git diff"),
            "skill must give a diff command example"
        );
    }

    /// 看板 skill 必须随主程序内置释放，而不是靠用户手工复制到用户层。
    ///
    /// 这条断言钉住两件事：资产真的被打进包里；它教的是**并入主二进制之后**
    /// 的命令面（`yi-agent kanban <verb>`），而不是已经砍掉的独立二进制。
    /// 漏掉后者时 skill 本身语法完好、测试也不会红，模型却会去敲一个不存在的
    /// 命令——这类漂移在运行期完全静默。
    #[test]
    fn installs_the_superpowers_kanban_skill() {
        let tmp = tempfile::tempdir().unwrap();
        install_system_skills(tmp.path()).unwrap();
        let path = tmp.path().join("superpowers-kanban/SKILL.md");
        assert!(path.is_file(), "superpowers-kanban skill must be bundled");
        let body = std::fs::read_to_string(path).unwrap();
        assert!(
            body.contains("yi-agent kanban add"),
            "bundled skill must teach `yi-agent kanban` commands"
        );
        assert!(
            !body.contains("superpowers-kanban add"),
            "bundled skill must not reference the removed standalone binary"
        );
    }
}
