//! Process spawning helpers (no console window on Windows).

use std::process::Command;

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
}
