//! 跨模块复用的测试夹具（仅 `#[cfg(test)]` 编译，不进运行期依赖）。

/// Abruptly terminate a child process so only the OS dropping its locks on
/// process teardown can free them (no graceful unwind).
///
/// Unix: `kill -9` (SIGKILL). Windows: `Child::kill` (TerminateProcess, the
/// closest equivalent — no DLL detach/unwind on the child). Both paths reap the
/// child (`wait`) so it cannot linger as a zombie or trip clippy's
/// "spawned process is never waited on".
#[cfg(unix)]
pub(crate) fn terminate_hard(holder: &mut std::process::Child) {
    let status = std::process::Command::new("kill")
        .args(["-9", &holder.id().to_string()])
        .status()
        .expect("kill -9 the holder");
    assert!(status.success(), "kill -9 必须成功");
    let _ = holder.wait();
}

#[cfg(windows)]
pub(crate) fn terminate_hard(holder: &mut std::process::Child) {
    holder.kill().expect("terminate the holder");
    let _ = holder.wait();
}
