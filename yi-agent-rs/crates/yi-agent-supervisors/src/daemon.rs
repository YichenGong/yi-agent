//! Per-project runtime daemon lifecycle: start it in its own session so it
//! outlives the desktop app, probe whether it answers, and stop it.
//!
//! Decision 4 of the plan is "the daemon keeps running after the desktop app
//! quits". That holds only if the child leaves the app's session *and* process
//! group; a group signal aimed at the app would otherwise take the daemon down
//! with it. [`spawn_detached`] therefore calls `setsid` in the child.
//!
//! Nothing here names a plugin: the daemon serves whatever manifests the
//! project declares.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use yi_agent_store::ipc::{DaemonClient, IpcRequest, reply_budget, socket_path_for};

/// How often the readiness and shutdown loops re-probe the socket.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long [`stop`] waits for a daemon that answered `Stop` to actually go
/// quiet before giving up.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long [`ensure_running`] waits for a freshly spawned daemon to answer.
/// Generous enough for a cold plugin load, short enough that a wedged start
/// does not look like a hung UI.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The per-project runtime directory whose socket the daemon owns.
///
/// `YI_AGENT_RUNTIME_DIR` overrides it, which is what lets a development
/// instance run beside a stable one in the same worktree: the instance lock and
/// socket live in the runtime directory, so two daemons must not share it.
///
/// Resolved through `yi-agent-store`, the one rule every other component
/// uses. Keeping a private copy of the join here is how a git linked worktree
/// would end up pointing its supervised children at a socket the host daemon
/// never bound.
pub(crate) fn runtime_dir(project: &Path) -> PathBuf {
    runtime_dir_from(std::env::var_os("YI_AGENT_RUNTIME_DIR").as_deref(), project)
}

/// [`runtime_dir`] with the override passed in, and the environment left alone.
///
/// Kept separate because a caller that already holds an explicit value must not
/// have a process-wide override reapplied on top of it: a test or a supervised
/// child that names its own directory would otherwise be redirected at whatever
/// daemon the surrounding session happens to be using.
fn runtime_dir_from(override_dir: Option<&std::ffi::OsStr>, project: &Path) -> PathBuf {
    override_dir
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| yi_agent_store::scope::default_runtime_directory(project))
}

/// Make sure `project` has a live daemon: reuse the one already answering,
/// otherwise spawn one detached and wait for it to come up.
///
/// Generic and idempotent, so the app-server, the CLI watch loop, and the RPC
/// paths all get the same behaviour from one implementation: a project that
/// already has a live daemon (perhaps because a thread was opened there first)
/// keeps it — two daemons on one project would fight over the runtime lock.
///
/// Returns whether a daemon answers at the end. That is the convention every
/// caller relies on, so it is part of this function's contract rather than of
/// any particular launcher.
pub fn ensure_running(project: &Path) -> Result<bool, String> {
    ensure_running_for(project, READY_TIMEOUT)
}

/// [`ensure_running`] with an explicit budget, so a caller that holds the
/// instance gate can bound how long it holds it.
///
/// The budget is checked *before* spawning: once a detached daemon exists, no
/// budget can un-spawn it. That ordering is what lets the caller say truthfully
/// "I did not start anything" when it runs out of time.
pub fn ensure_running_until(
    project: &Path,
    deadline: &yi_agent_store::deadline::Deadline,
) -> Result<bool, String> {
    ensure_running_for_deadline(project, deadline)
}

fn ensure_running_for(project: &Path, timeout: Duration) -> Result<bool, String> {
    let deadline = yi_agent_store::deadline::Deadline::after(timeout);
    ensure_running_for_deadline(project, &deadline)
}

fn ensure_running_for_deadline(
    project: &Path,
    deadline: &yi_agent_store::deadline::Deadline,
) -> Result<bool, String> {
    if is_running(project) {
        return Ok(true);
    }
    // Refuse to start a side effect whose result we would have no budget to
    // observe: a daemon launched now would be an orphan the caller believes it
    // never started.
    if deadline.is_expired() {
        return Err("the daemon-start budget was already spent".to_string());
    }
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot locate this executable to start the daemon: {error}"))?;
    spawn_detached(&exe, project)
        .map_err(|error| format!("could not start the daemon: {error}"))?;
    Ok(wait_ready_for(project, deadline))
}

/// Spawn `exe daemon serve` for `project` in a new session, detached from the
/// caller's process group, with every stdio stream on `/dev/null`.
///
/// Returns the child's pid. The child deliberately outlives the caller: the
/// desktop app must be able to quit without its projects' daemons going down.
pub fn spawn_detached(exe: &Path, project: &Path) -> std::io::Result<u32> {
    let mut command = std::process::Command::new(exe);
    command
        .args(["daemon", "serve"])
        .current_dir(project)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // setsid: 让子进程成为新会话的首领，脱离父进程的会话与进程组。
    // 没有这一步，app 以进程组信号退出时会把 daemon 一并杀掉，
    // 「关掉 app 后看板继续跑」就不成立。
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Windows 没有 setsid：CREATE_NEW_PROCESS_GROUP 让 daemon 不随调用方的
    // 进程组退出，DETACHED_PROCESS 不继承父控制台，CREATE_NO_WINDOW 不给它
    // 弹出新控制台窗口。三者合起来等价于脱离。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    Ok(command.spawn()?.id())
}

/// Poll `project`'s daemon socket until it answers a `Status`, or `timeout`
/// elapses. Returns whether it became ready in time.
pub fn wait_ready(project: &Path, timeout: Duration) -> bool {
    wait_ready_until(project, &yi_agent_store::deadline::Deadline::after(timeout))
}

/// [`wait_ready`] against a shared budget, so the wait cannot outlive the
/// caller's own remaining time.
pub fn wait_ready_until(project: &Path, limit: &yi_agent_store::deadline::Deadline) -> bool {
    wait_ready_for(project, limit)
}

fn wait_ready_for(project: &Path, limit: &yi_agent_store::deadline::Deadline) -> bool {
    wait_ready_in_for(&runtime_dir(project), limit)
}

#[cfg(all(test, unix))]
fn wait_ready_in(runtime: &Path, timeout: Duration) -> bool {
    let deadline = yi_agent_store::deadline::Deadline::after(timeout);
    wait_ready_in_for(runtime, &deadline)
}

fn wait_ready_in_for(runtime: &Path, limit: &yi_agent_store::deadline::Deadline) -> bool {
    let deadline = Instant::now() + limit.remaining();
    loop {
        if is_running_in(runtime) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL.min(remaining));
    }
}

/// Whether `project`'s daemon is up and answering right now.
///
/// "Answering" is the only honest signal available: the socket either accepts a
/// `Status` request or it does not.
pub fn is_running(project: &Path) -> bool {
    is_running_in(&runtime_dir(project))
}

fn is_running_in(runtime: &Path) -> bool {
    let Ok(socket) = socket_path_for(runtime) else {
        // An unresolvable socket path means there is nothing to talk to.
        return false;
    };
    // Any reply frame counts as running -- the same rule the old
    // `send_request(Status).is_ok()` applied, and it must stay that way. A daemon
    // wedged on a broken repository answers `Status` with `Error(internal)` but
    // still owns the socket; `probe_status` would read that as absent, so
    // `ensure_running_for_deadline` would spawn a rival daemon and `stop_in`
    // would declare a live process already stopped.
    //
    // The deadline is `reply_budget(Status)`, the same 30s bound the old call
    // imposed, now covering connect and write too -- `UnixStream::connect` has
    // no timeout of its own, so a wedged daemon must not hang the supervisor.
    let deadline = yi_agent_store::deadline::Deadline::after(reply_budget(&IpcRequest::Status));
    DaemonClient::with_socket(socket).answers(&deadline)
}

/// Ask `project`'s daemon to stop, then wait until its socket goes quiet.
///
/// Idempotent: a project with no running daemon is already stopped. Errors only
/// when a daemon keeps answering past [`STOP_TIMEOUT`].
pub fn stop(project: &Path) -> Result<(), String> {
    stop_in(&runtime_dir(project), project)
}

fn stop_in(runtime: &Path, project: &Path) -> Result<(), String> {
    let socket = socket_path_for(runtime).map_err(|error| {
        format!(
            "cannot resolve the daemon socket for {}: {error}",
            project.display()
        )
    })?;

    if is_running_in(runtime)
        && let Err(error) = DaemonClient::with_socket(socket).stop()
    {
        // It died between the probe and the send: still a successful stop.
        if !is_running_in(runtime) {
            return Ok(());
        }
        return Err(format!(
            "could not tell the daemon for {} to stop: {error}",
            project.display()
        ));
    }

    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        if !is_running_in(runtime) {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "the daemon for {} did not stop within {STOP_TIMEOUT:?}",
                project.display()
            ));
        }
        std::thread::sleep(POLL_INTERVAL.min(remaining));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn empty_project() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        (dir, project)
    }

    #[test]
    fn runtime_dir_from_uses_project_dir_when_override_is_absent_or_empty() {
        let (_dir, project) = empty_project();
        assert_eq!(
            runtime_dir_from(None, &project),
            project.join(".yi-agent").join("runtime")
        );
        assert_eq!(
            runtime_dir_from(Some(std::ffi::OsStr::new("")), &project),
            project.join(".yi-agent").join("runtime")
        );
    }

    /// Regression test: running `cargo test -p yi-agent-supervisors` from a
    /// subagent (which inherits `YI_AGENT_RUNTIME_DIR` pointing at the host
    /// project's live daemon) must never target that host daemon via `stop()`.
    #[test]
    fn a_project_with_no_daemon_is_not_running_and_never_becomes_ready() {
        let (_dir, project) = empty_project();
        let runtime = runtime_dir_from(None, &project);
        assert!(!is_running_in(&runtime));
        assert!(!wait_ready_in(&runtime, Duration::from_millis(50)));
    }

    #[test]
    fn stopping_a_project_with_no_daemon_succeeds() {
        // `stop` is idempotent: it is called on removal paths that may already
        // have a quiet daemon, and must not turn that into a failure.
        let (_dir, project) = empty_project();
        let runtime = runtime_dir_from(None, &project);
        assert_eq!(stop_in(&runtime, &project), Ok(()));
    }

    #[test]
    fn a_detached_child_leads_its_own_session_and_runs_in_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let marker = dir.path().join("child.txt");
        let stub = dir.path().join("stub.sh");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\n{{ echo pid=$$; echo cwd=$(pwd); echo pgid=$(ps -o pgid= -p $$ | tr -d ' '); }} > {}\nsleep 30\n",
                marker.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&stub).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o755);
        std::fs::set_permissions(&stub, perms).unwrap();

        let pid = spawn_detached(&stub, &project).unwrap();

        // 等 stub 写出自己的身份。文件是重定向时先建、内容后写，只判 exists 会
        // 读到空文件、在下面 get 的 unwrap 上随机 panic，故按内容轮询。
        //
        // 宽预算：100 x 20ms 的 2s 上限把机器负载写进了断言（实测并发下会超）。
        // 20s 是 backstop，不是期望值。
        let budget = std::time::Duration::from_secs(20);
        let deadline = std::time::Instant::now() + budget;
        let mut text;
        loop {
            text = std::fs::read_to_string(&marker).unwrap_or_default();
            if ["pid=", "cwd=", "pgid="]
                .iter()
                .all(|key| text.contains(key))
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // 超时后不要在各字段的 `unwrap()` 上 panic——那会把「子进程没起来」报
        // 成「Option::unwrap on None」，丢掉真正的原因。先给出可读诊断。
        assert!(
            ["pid=", "cwd=", "pgid="]
                .iter()
                .all(|key| text.contains(key)),
            "the detached child never reported its identity within {budget:?}; \
             marker file held: {text:?}"
        );
        let get = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .expect("the diagnostic assert above guarantees every key is present")
                .to_string()
        };

        assert_eq!(
            get("cwd"),
            project.canonicalize().unwrap().display().to_string()
        );
        assert_eq!(
            get("pgid"),
            get("pid"),
            "setsid 没生效：子进程仍是父进程会话/进程组的成员，app 退出会把它一起带走"
        );

        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }

    #[test]
    fn the_daemon_runtime_dir_honours_the_override() {
        let workdir = std::path::Path::new("/proj/a");
        assert_eq!(
            super::runtime_dir_from(Some(std::ffi::OsStr::new("/tmp/inst/runtime")), workdir),
            std::path::PathBuf::from("/tmp/inst/runtime")
        );
        assert_eq!(
            super::runtime_dir_from(None, workdir),
            std::path::PathBuf::from("/proj/a/.yi-agent/runtime")
        );
        assert_eq!(
            super::runtime_dir_from(Some(std::ffi::OsStr::new("")), workdir),
            std::path::PathBuf::from("/proj/a/.yi-agent/runtime")
        );
    }
}
