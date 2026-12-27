//! Process spawning helpers (no console window on Windows).

use std::io;
use std::process::{Child, Command, Stdio};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
pub const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Prevent console window flashing on Windows GUI subsystems. No-op on Unix.
pub fn configure_no_window(cmd: &mut Command) {
    configure_no_window_with_flags(cmd, 0);
}

/// Apply `CREATE_NO_WINDOW | extra_flags` on Windows. No-op on Unix.
pub fn configure_no_window_with_flags(cmd: &mut Command, extra_flags: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW | extra_flags);
    }
    #[cfg(not(windows))]
    {
        let _ = (cmd, extra_flags);
    }
}

/// Configure a `git` subprocess for non-interactive, windowless execution.
///
/// - `stdin(Stdio::null())`: a git command must never wait on inherited input
///   (credential prompts, `read -p`, pager keystrokes).
/// - `GIT_TERMINAL_PROMPT=0`: fail instead of blocking on a hidden prompt.
/// - `GIT_PAGER=cat`: never spawn a pager that could hang waiting for input.
/// - `CREATE_NO_WINDOW` on Windows so console flashes do not surface.
pub fn configure_git_command(cmd: &mut Command) {
    cmd.stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat");
    configure_no_window(cmd);
}

/// Spawn a detached child in its own process group with no console window.
///
/// On Windows this first attempts `CREATE_NEW_PROCESS_GROUP |
/// CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW`, so the child escapes a
/// parent Job Object and survives the caller's group exit. When the parent job
/// forbids breakaway (`PermissionDenied` / `ERROR_ACCESS_DENIED`), it retries
/// with `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` only.
///
/// On Unix the caller is responsible for any `pre_exec` (e.g. `setsid`); this
/// helper simply spawns.
pub fn spawn_new_process_group_no_window(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(windows)]
    {
        configure_no_window_with_flags(cmd, CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(child) => Ok(child),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                configure_no_window_with_flags(cmd, CREATE_NEW_PROCESS_GROUP);
                cmd.spawn()
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(windows))]
    {
        cmd.spawn()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_flag_constants_match_win32_values() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        assert_eq!(CREATE_NEW_PROCESS_GROUP, 0x0000_0200);
        assert_eq!(CREATE_BREAKAWAY_FROM_JOB, 0x0100_0000);
    }

    #[test]
    fn configure_no_window_helpers_are_callable_on_all_platforms() {
        let mut cmd = Command::new("echo");
        configure_no_window(&mut cmd);
        configure_no_window_with_flags(&mut cmd, CREATE_NEW_PROCESS_GROUP);
    }

    #[test]
    fn configure_git_command_is_callable_on_all_platforms() {
        let mut cmd = Command::new("git");
        configure_git_command(&mut cmd);
    }

    #[test]
    fn spawn_new_process_group_no_window_spawns_on_all_platforms() {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "exit", "0"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "exit 0"]);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_new_process_group_no_window(&mut cmd).expect("spawn");
        let status = child.wait().expect("wait");
        assert!(status.success());
    }
}
