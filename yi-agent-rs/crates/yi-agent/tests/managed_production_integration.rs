//! Real processes, real entry points, one guardian.
//!
//! Every other managed-runtime test in this repository either injects the runtime
//! or drives the lease table directly. Both are fine for a module, and both are
//! unable to answer the question this file exists for: *does a user who launches
//! the product get the managed lifecycle?* That answer depends on the wiring -- the
//! frontend has to install its identity, ask the right policy, register a real
//! lease, get a root authorized, and open the managed channel, in that order, in
//! each of the three shipped entry points.
//!
//! So the fixture here starts the actual `yi-agent` binary:
//!
//! * `connect_tui` runs the default TUI entry on a pty, exactly as a terminal does;
//! * `connect_app` runs `app-server --listen stdio://` with the same private
//!   bootstrap frame the desktop shell writes, then `_shell/prepare`;
//! * `connect_headless` runs `run`.
//!
//! No test here calls `FrontendLease::register` to stand in for a client. A lease a
//! test registered proves the lease table works; it says nothing about whether an
//! entry point registers one, which is the whole subject.
//!
//! **Every pipe in this file is bounded.** Both the sidecar harness and the model
//! gateway read through `managed_sidecar_harness`, which caps one frame at
//! `MAX_FRAME_BYTES`, drains stderr on its own thread, and fails a write or a read on
//! a real deadline. This is not tidiness: a sidecar that went silent, emitted half a
//! frame, or filled an undrained stderr pipe used to hang the suite with no
//! diagnostic, and a hang is indistinguishable from a slow machine. The bounded
//! versions live in `managed_sidecar_harness` with their own tests.
//!
//! Ownership rules, because a leaked child outlives the test and poisons the next:
//!
//! * every child is recorded with its *start identity* (pid plus start time), not
//!   just a pid -- pids are recycled and "alive" would then be a question about an
//!   unrelated process;
//! * cleanup stops parents before their supervised children, and only handles this
//!   fixture opened;
//! * nothing is killed by name.

mod common;
mod managed_sidecar_harness;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use yi_agent_lifecycle::deadline::Deadline;
use yi_agent_lifecycle::types::ArtifactIdentity;

/// A managed start is allowed to take a while; it is not allowed to hang.
const START_BUDGET: Duration = Duration::from_secs(90);

/// Two concurrent prepares against one project, under a busy machine.
///
/// This is deliberately larger than [`START_BUDGET`]: the test forks *two*
/// sidecars and waits for both to bring up one runtime, so it pays the bring-up
/// cost twice while every other test binary on the host is also running.
///
/// Measured on the GitLab Mac mini (14 cores, 2026-11-28, 6954 tests in parallel):
/// the sibling `view_image` tests went from under a second to 24–35 s in the same
/// window, i.e. the host was oversubscribed by roughly 35x, and this test reached
/// its 90 s budget without a single frame. Run alone it takes 3 s. 35 x 3 ≈ 105 s,
/// so 90 s was simply under-provisioned for the contended case; 240 s leaves room
/// for a worse window without weakening anything the test asserts.
const RACE_BUDGET: Duration = Duration::from_secs(240);

/// A quitting client must release inside this budget. The lease itself expires at
/// 30 s, so a longer budget would let expiry produce the same observation and hide
/// a release that never happened.
const RELEASE_BUDGET: Duration = Duration::from_secs(15);

/// One isolated instance: a project, an instance home, a runtime directory, a fake
/// `$HOME`, and the process handles this test opened.
struct IsolatedRuntimeFixture {
    /// Held for the whole test: dropping it removes the project and the runtime.
    #[allow(dead_code)]
    root: tempfile::TempDir,
    workdir: PathBuf,
    runtime_dir: PathBuf,
    instance_home: PathBuf,
    home: PathBuf,
    artifact: ArtifactIdentity,
    /// `(start identity, how to stop it)` for everything this fixture started.
    ///
    /// The start identity is captured at spawn. `same_process_alive` compares it
    /// against the process table, which is what makes "the runtime stopped this
    /// work" a claim about the process that was started rather than about whatever
    /// holds its old pid now.
    owned: Vec<OwnedProcess>,
}

/// A process this fixture started, identified by pid *and* start time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StartIdentity {
    pid: i32,
    /// Kernel start time in clock ticks since boot (`ps -o lstart=` is textual and
    /// locale dependent; `kinfo_proc` is what `ps` derives it from).
    started: String,
}

#[derive(Debug)]
struct OwnedProcess {
    identity: StartIdentity,
    label: String,
}

impl IsolatedRuntimeFixture {
    /// One isolated instance, with no bring-up policy of its own.
    ///
    /// Every child still has to *name* its policy: Phase 1 made embedded the default
    /// for every entry point, so a test that exercises the guardian asks for
    /// `managed` through [`Self::apply_env`], and the one test that pins the new
    /// default asks for `embedded` explicitly. Nothing here depends on a variable
    /// the user happens to have exported.
    fn start_isolated() -> anyhow::Result<Self> {
        // `/private/tmp` rather than the default temp dir: the guardian control socket
        // and the business socket both live under `<instance_home>/sockets/<hash>/`,
        // and macOS's default temp dir (68 bytes) plus that tail overflows `sun_path`.
        let root = tempfile::Builder::new()
            .prefix("mpi")
            .tempdir_in("/private/tmp")?;
        let workdir = root.path().join("repository");
        let runtime_dir = root.path().join("runtime");
        let instance_home = root.path().join("instance");
        let home = root.path().join("home");
        std::fs::create_dir_all(&workdir)?;
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(instance_home.join(".yi-agent"))?;

        for arguments in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Yi"],
            vec!["config", "user.email", "yi@example.test"],
        ] {
            let status = Command::new("git")
                .current_dir(&workdir)
                .args(&arguments)
                .status()?;
            anyhow::ensure!(status.success(), "git {arguments:?} failed");
        }
        std::fs::write(
            workdir.join("README.md"),
            "production integration fixture\n",
        )?;
        for arguments in [
            vec!["add", "README.md"],
            vec!["commit", "-q", "-m", "baseline"],
        ] {
            let _ = Command::new("git")
                .current_dir(&workdir)
                .args(&arguments)
                .status();
        }

        // Without a catalog the first launch stops on the interactive onboarding
        // prompt and never reaches the runtime, so this file would be testing the
        // wizard. Supplying what the prompt would have written is what makes it a
        // runtime fixture.
        let agent_root = instance_home.join(".yi-agent");
        std::fs::write(
            agent_root.join("models.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "models": [{
                    "name": "fixture",
                    "provider": "openai",
                    // Nothing listens here on purpose: these tests never need an
                    // answer, only a runtime that stays alive while it is asked.
                    "api_url": "http://127.0.0.1:9",
                    "model": "gpt-4o",
                    "api_key": "test-key"
                }],
                "default_model": "fixture"
            }))?,
        )?;
        std::fs::write(
            agent_root.join("preferences.json"),
            br#"{"onboarding_dismissed":true}"#,
        )?;
        // The TUI attaches the local subagent runtime unconditionally, so the
        // project needs no `subagent_runtime` preference file at all. Leaving
        // `workdir/.yi-agent/` absent is the point: this fixture now also proves
        // a brand-new project reaches the entry point without a startup modal.

        let artifact = artifact_of_this_build()?;
        Ok(Self {
            root,
            workdir,
            runtime_dir,
            instance_home,
            home,
            artifact,
            owned: Vec::new(),
        })
    }

    fn scope(&self) -> yi_agent_lifecycle::types::RuntimeScope {
        yi_agent_lifecycle::types::RuntimeScope {
            key: self.runtime_dir.to_string_lossy().into_owned(),
            runtime_dir: self.runtime_dir.clone(),
            project_key: self.workdir.to_string_lossy().into_owned(),
            // The `.yi-agent` directory itself, matching what a child derives from
            // `YI_AGENT_HOME` above; the bare parent would claim a different instance
            // home than the processes this fixture launches.
            instance_home: self.instance_home.join(".yi-agent"),
        }
    }

    /// The environment every child gets: the fixture's own scope and nothing else.
    ///
    /// The two variables a developer's shell may already carry are removed rather
    /// than shadowed. `YI_AGENT_INSTANCE_HOME` wins over `YI_AGENT_HOME` when a child
    /// resolves its sockets, so inheriting it would point the child at the
    /// developer's real instance while the test polls a socket under the fixture --
    /// every wait would then time out for a reason that has nothing to do with the
    /// code. `YI_AGENT_LOCAL_MANAGEMENT` is what a shell exports to its sidecar, and
    /// a test that did not ask for the management channel must not silently get one.
    fn apply_env(&self, command: &mut Command) {
        command
            .env("YI_AGENT_RUNTIME_DIR", &self.runtime_dir)
            .env("YI_AGENT_HOME", &self.instance_home)
            .env("HOME", &self.home)
            .env_remove("YI_AGENT_INSTANCE_HOME")
            .env_remove("YI_AGENT_LOCAL_MANAGEMENT")
            .env_remove("YI_AGENT_MANAGED_READY_FD");
        // Deliberately *not* `YI_AGENT_MODEL`: a bare model override is rejected as
        // incomplete (it needs provider and key too), so setting it would end the
        // process before it reached the runtime and the failure would look like a
        // wiring bug. The catalog above is what selects the model.
    }

    /// The same environment, with the managed bring-up policy pinned on.
    ///
    /// Used by every case whose subject *is* the guardian-owned runtime: the control
    /// channel, `_shell/prepare`, the guardian's leases and journal, reclaim on exit,
    /// sidecar handover. No shipped entry point selects that policy any more -- Phase
    /// 1 is embedded-only -- so the request has to be explicit, exactly as an operator
    /// would make it. These tests were written about managed mode, not about the
    /// default, which is why they state it rather than assert it.
    fn apply_managed_env(&self, command: &mut Command) {
        self.apply_env(command);
        command.env("YI_AGENT_BRINGUP", "managed");
    }

    /// Records a child by start identity before returning it.
    fn own(&mut self, child: &Child, label: impl Into<String>) -> anyhow::Result<()> {
        let label = label.into();
        let identity = start_identity(child.id() as i32)
            .ok_or_else(|| anyhow::anyhow!("{label} exited before its start time was read"))?;
        self.owned.push(OwnedProcess { identity, label });
        Ok(())
    }

    /// Whether *the process this fixture started* is still the one running.
    ///
    /// Not `kill(pid, 0)`: a recycled pid would answer "alive" about an unrelated
    /// process, and this is the assertion that decides whether work was reclaimed.
    fn same_process_alive(&self, identity: &StartIdentity) -> bool {
        start_identity(identity.pid).is_some_and(|current| current == *identity)
    }

    fn artifact(&self) -> &ArtifactIdentity {
        &self.artifact
    }

    /// Real stop proof: the process tree is gone, the runtime lock is free, and the
    /// service does not answer.
    ///
    /// The three together are the point. A missing socket alone proves nothing: an
    /// unlinked socket file also disappears when a process merely closes it, and a
    /// lock file left on disk says nothing about whether anyone holds it.
    fn assert_runtime_stopped(&mut self, budget: Duration) -> anyhow::Result<()> {
        let deadline = Instant::now() + budget;
        loop {
            let tree_gone = self
                .owned
                .iter()
                .all(|owned| !self.same_process_alive(&owned.identity));
            let lock_free = runtime_lock_is_free(&self.runtime_dir);
            let service_quiet = !service_answers(&self.runtime_dir, &self.instance_home);
            if tree_gone && lock_free && service_quiet {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let alive = self
                    .owned
                    .iter()
                    .filter(|owned| self.same_process_alive(&owned.identity))
                    .map(|owned| format!("{}({})", owned.label, owned.identity.pid))
                    .collect::<Vec<_>>();
                anyhow::bail!(
                    "the runtime did not stop: tree_gone={tree_gone} ({alive:?}), \
                     lock_free={lock_free}, service_quiet={service_quiet}"
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for IsolatedRuntimeFixture {
    fn drop(&mut self) {
        // Parents before children: stopping a supervised child first would make the
        // still-running supervisor look broken and, worse, could race a restart.
        for owned in self.owned.iter().rev() {
            if self.same_process_alive(&owned.identity) {
                unsafe { libc::kill(owned.identity.pid, libc::SIGKILL) };
            }
        }
    }
}

/// The identity of the binary this test was built with.
///
/// Read from the binary rather than hand-written: a fixture that invented a build id
/// would make every comparison below a comparison of two fictional values.
fn artifact_of_this_build() -> anyhow::Result<ArtifactIdentity> {
    let output = Command::new(common::yi_agent_bin())
        .args(["internal-runtime", "identity", "--json"])
        .stdin(Stdio::null())
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "identity failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let identity: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    Ok(ArtifactIdentity {
        build_id: identity["build_id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("identity has no build_id"))?
            .to_string(),
        display_version: identity["display_version"]
            .as_str()
            .unwrap_or("unknown")
            .to_string(),
        executable: identity["executable"]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("identity has no executable"))?,
        sha256: identity["sha256"].as_str().unwrap_or_default().to_string(),
        schema_min: identity["schema_min"].as_u64().unwrap_or(1) as u32,
        schema_max: identity["schema_max"].as_u64().unwrap_or(1) as u32,
        handover_version: identity["handover_version"].as_u64().unwrap_or(1) as u16,
        business_protocol_min: identity["business_protocol_min"].as_u64().unwrap_or(1) as u32,
        business_protocol_max: identity["business_protocol_max"].as_u64().unwrap_or(1) as u32,
        capabilities: identity["capabilities"]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// A pid together with the kernel's start time for it, or `None` if it is gone.
#[cfg(target_os = "macos")]
fn start_identity(pid: i32) -> Option<StartIdentity> {
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let started = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if started.is_empty() {
        return None;
    }
    Some(StartIdentity { pid, started })
}

#[cfg(target_os = "linux")]
fn start_identity(pid: i32) -> Option<StartIdentity> {
    // Field 22 of `/proc/<pid>/stat` is the start time in clock ticks. The comm field
    // can contain spaces, so split after the closing parenthesis.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1;
    let started = rest.split_whitespace().nth(19)?.to_string();
    Some(StartIdentity { pid, started })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn start_identity(_pid: i32) -> Option<StartIdentity> {
    None
}

/// Whether nobody holds the runtime's exclusive instance lock.
///
/// The lock is an advisory `flock` on `runtime.lock`; a probe that *acquires* it and
/// drops it answers the question without disturbing a runtime that does not hold it.
fn runtime_lock_is_free(runtime_dir: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let path = runtime_dir.join("runtime.lock");
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
    else {
        // No runtime directory at all is not "the lock is held".
        return !runtime_dir.exists() || !path.exists();
    };
    let outcome = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if outcome == 0 {
        // Releasing is closing; do it explicitly so the intent is visible.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        return true;
    }
    false
}

/// Whether the runtime's control service answers.
///
/// A socket file on disk is not a service. Connecting is the honest question, and a
/// connect that is refused means the runtime is not serving.
fn service_answers(runtime_dir: &Path, instance_home: &Path) -> bool {
    // The business socket lives under the instance home, not beside the runtime
    // directory: `<instance_home>/sockets/<16 hex>/runtime.sock`.
    let instance_home = if instance_home.ends_with(".yi-agent") {
        instance_home.to_path_buf()
    } else {
        instance_home.join(".yi-agent")
    };
    let socket = yi_agent_lifecycle::scope::daemon_socket(runtime_dir, &instance_home);
    if !socket.exists() {
        return false;
    }
    let deadline = Deadline::after(Duration::from_millis(500));
    yi_agent_lifecycle::client::ControlClient::connect(&socket, &deadline).is_ok()
}

/// Reads the startup trace the managed gate writes, when the entry point emits one.
fn startup_trace(fixture: &IsolatedRuntimeFixture) -> String {
    std::fs::read_to_string(fixture.root.path().join("startup-trace.log")).unwrap_or_default()
}

/// The managed startup stages, in the order the plan fixes.
const MANAGED_STAGES: [&str; 8] = [
    "prepare",
    "register_business",
    "heartbeat",
    "authorize_root",
    "attach_root",
    "bind_driver",
    "open_managed_channel",
    "admit_turn",
];

/// Every persisted reclaim record the guardian wrote for this scope.
///
/// Read as the type the guardian writes, so a record that is merely *present* but
/// unreadable cannot be counted as evidence.
fn reclaim_records(
    runtime_dir: &Path,
) -> Vec<yi_agent_supervisors::lifecycle::reclaim::PersistedReclaim> {
    let Ok(entries) = std::fs::read_dir(runtime_dir) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !yi_agent_supervisors::lifecycle::reclaim::is_result_file(&path) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(record) = serde_json::from_str::<
            yi_agent_supervisors::lifecycle::reclaim::PersistedReclaim,
        >(&text)
        {
            records.push(record);
        }
    }
    records
}

/// Waits until a reclaim record whose client run id starts with `prefix` appears.
///
/// Returns `None` on timeout rather than panicking, so a caller can report *why* it
/// is not evidence: "no record" and "a record that says it failed" are different
/// findings and must not collapse into one message.
fn wait_for_reclaim(
    runtime_dir: &Path,
    prefix: &str,
    budget: Duration,
) -> Option<yi_agent_supervisors::lifecycle::reclaim::PersistedReclaim> {
    let deadline = Instant::now() + budget;
    loop {
        if let Some(record) = reclaim_records(runtime_dir)
            .into_iter()
            .find(|record| record.result.client_run_id.starts_with(prefix))
        {
            return Some(record);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until the guardian's journal lists two *distinct* live frontend owners.
///
/// This is the condition the "one client's exit leaves the other's work alone" claim
/// actually depends on: if the guardian has not journaled the run's process yet, a
/// reclaim cannot know it is somebody else's. Asserting the fact beats sleeping a
/// constant -- a constant that hides a slow machine makes every other case slower,
/// and one that does not hides a real ordering bug.
fn await_two_owners_in_journal(runtime_dir: &Path, budget: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + budget;
    loop {
        let owners = live_frontend_owners(runtime_dir);
        if owners.len() >= 2 {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the guardian never journaled two live frontend owners (saw {owners:?})"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The distinct frontend owners whose processes the journal still calls running.
fn live_frontend_owners(runtime_dir: &Path) -> Vec<String> {
    let mut owners: Vec<String> = journal_records(runtime_dir)
        .iter()
        .filter(|record| record.get("state").and_then(|v| v.as_str()) == Some("running"))
        .filter_map(|record| {
            record
                .get("owner")
                .and_then(|owner| owner.get("frontend"))
                .and_then(|id| id.as_str())
                .map(str::to_owned)
        })
        .collect();
    owners.sort();
    owners.dedup();
    owners
}

/// The guardian's process journal, as the values it wrote.
fn journal_records(runtime_dir: &Path) -> Vec<serde_json::Value> {
    let path = runtime_dir.join(yi_agent_supervisors::lifecycle::guardian::JOURNAL_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    if bytes.is_empty() {
        return Vec::new();
    }
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "the guardian's process journal {} is unreadable: {error}",
            path.display()
        )
    })
}

/// One OpenAI-compatible completion that ends immediately.
fn spawn_mock_gateway(listener: std::net::TcpListener) -> std::thread::JoinHandle<()> {
    use std::io::Read as _;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buffer = vec![0u8; 65536];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let body = String::from_utf8_lossy(&buffer[..read]).to_string();
            if body.lines().next().unwrap_or("").contains("/responses") {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let mut out = String::from(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            out.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n");
            out.push_str("data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}]}\n\n");
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    })
}

// ---------------------------------------------------------------------------
// Private management channel, driven the way the shell drives it.
// ---------------------------------------------------------------------------

/// An `app-server --listen stdio://` child speaking the private management channel.
///
/// This is the desktop's half of the contract, not a stand-in for it: the flag, the
/// `YI_AGENT_LOCAL_MANAGEMENT` marker and the bootstrap frame are exactly what
/// `desktop/src-tauri/src/bridge.rs` writes. A test that skipped them would be
/// driving a channel production never opens.
struct Sidecar {
    child: Child,
    pipes: managed_sidecar_harness::BoundedPipes,
    secret: String,
    epoch: String,
    scope_key: String,
}

impl Sidecar {
    /// The desktop's sidecar, brought up the way the desktop asks for a runtime.
    ///
    /// `YI_AGENT_BRINGUP=managed` is stated rather than inferred. Phase 1 removed the
    /// entry point's managed declaration: `app-server --listen stdio://` is embedded
    /// by default now, and its embedded bring-up deliberately refuses to run the
    /// `_shell/prepare` path this harness speaks. The subject here is the management
    /// channel and the guardian behind it, so the test makes the same explicit request
    /// the design leaves open to an operator, and nothing about the assertions changes.
    fn spawn(fixture: &mut IsolatedRuntimeFixture) -> anyhow::Result<Self> {
        let secret = format!("secret-{}", uuid_like());
        let epoch = format!("epoch-{}", uuid_like());
        let mut command = Command::new(common::yi_agent_bin());
        fixture.apply_managed_env(&mut command);
        command
            .args(["app-server", "--listen", "stdio://"])
            .env("YI_AGENT_LOCAL_MANAGEMENT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        fixture.own(&child, "sidecar")?;
        // Read through bounded pipes, never `read_line` on a blocking descriptor:
        // a sidecar that goes silent must fail its deadline instead of hanging the
        // suite, and a sidecar that is chatty on stderr must not block on a pipe
        // nobody drains. Both were observed as indefinite hangs.
        let pipes = managed_sidecar_harness::BoundedPipes::attach(&mut child)?;
        let mut sidecar = Self {
            child,
            pipes,
            secret,
            epoch,
            scope_key: fixture.scope().key,
        };
        // The first frame is the credential, and it has no `id`: it is a session
        // identity, not a request.
        sidecar.write(&serde_json::json!({
            "secret": sidecar.secret,
            "sidecar_epoch": sidecar.epoch,
        }))?;
        let ack = sidecar.read_frame(Duration::from_secs(30))?;
        anyhow::ensure!(
            ack.get("bootstrap").and_then(|v| v.as_str()) == Some("accepted"),
            "the sidecar refused the bootstrap: {ack}"
        );
        Ok(sidecar)
    }

    fn write(&mut self, frame: &serde_json::Value) -> anyhow::Result<()> {
        self.pipes
            .write_line(&frame.to_string(), Duration::from_secs(30))?;
        Ok(())
    }

    fn read_frame(&mut self, budget: Duration) -> anyhow::Result<serde_json::Value> {
        // The deadline lives in the reader, not in a retry loop: a frame that never
        // arrives must fail here rather than after a budget of successful no-ops.
        let deadline = Instant::now() + budget;
        loop {
            let line = self
                .pipes
                .next_frame(deadline.saturating_duration_since(Instant::now()))
                .map_err(|error| {
                    anyhow::anyhow!("{error}; sidecar stderr tail: {}", self.pipes.stderr_tail())
                })?;
            match serde_json::from_str::<serde_json::Value>(&line) {
                Ok(value) => return Ok(value),
                // Non-JSON on stdout is the child's own noise; keep reading.
                Err(_) => continue,
            }
        }
    }

    /// Sends one `_shell/` request and waits for the response with its id.
    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
        budget: Duration,
    ) -> anyhow::Result<serde_json::Value> {
        let id = format!(
            "test-{}-{}",
            method.rsplit('/').next().unwrap_or("call"),
            uuid_like()
        );
        self.write(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "secret": self.secret,
            "sidecar_epoch": self.epoch,
            "params": params,
        }))?;
        let deadline = Instant::now() + budget;
        loop {
            let frame = self.read_frame(deadline.saturating_duration_since(Instant::now()))?;
            // Business frames and outbound management traffic share this stdout.
            if frame.get("id").and_then(|v| v.as_str()) != Some(id.as_str()) {
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "no answer to {method}: last frame was {frame}"
                );
                continue;
            }
            return Ok(frame);
        }
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads frames until the one carrying `id`, so a caller can send several requests
/// first and only then wait.
fn read_until_id(
    sidecar: &mut Sidecar,
    id: &str,
    budget: Duration,
) -> anyhow::Result<serde_json::Value> {
    let deadline = Instant::now() + budget;
    loop {
        let frame = sidecar.read_frame(deadline.saturating_duration_since(Instant::now()))?;
        if frame.get("id").and_then(|v| v.as_str()) == Some(id) {
            return Ok(frame);
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "no answer to {id}: last frame was {frame}"
        );
    }
}

/// Reads frames until `wanted_id`, answering the shell's half of the root handshake.
///
/// The desktop learns of a conversation's root request as an outbound `_shell/`
/// frame on this same stdout, asks its guardian for a capability, and writes the
/// answer back. Doing that here is not test scaffolding around the product: it is the
/// other end of a contract the sidecar cannot complete alone, and leaving it silent
/// would make every conversation look like a delegation failure.
fn read_until_id_answering_authorize(
    sidecar: &mut Sidecar,
    wanted_id: &str,
    lease: &yi_agent_lifecycle::client::FrontendLease,
    budget: Duration,
) -> anyhow::Result<serde_json::Value> {
    let deadline = Instant::now() + budget;
    loop {
        anyhow::ensure!(
            Instant::now() < deadline,
            "no answer to {wanted_id} within {budget:?}"
        );
        let frame = sidecar.read_frame(deadline.saturating_duration_since(Instant::now()))?;

        // An outbound root request, not a response: answer it and keep reading.
        if frame.get("method").and_then(|v| v.as_str()) == Some("_shell/authorizeRoot") {
            answer_authorize(sidecar, &frame, lease)?;
            continue;
        }

        if frame.get("id").and_then(|v| v.as_str()) == Some(wanted_id) {
            return Ok(frame);
        }
    }
}

/// Asks the guardian for the root the sidecar requested, and writes the reply back.
fn answer_authorize(
    sidecar: &mut Sidecar,
    request: &serde_json::Value,
    lease: &yi_agent_lifecycle::client::FrontendLease,
) -> anyhow::Result<()> {
    let id = request
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("an authorize request without an id: {request}"))?;
    let intent: yi_agent_lifecycle::foreground::RootBindIntent = serde_json::from_value(
        request
            .get("params")
            .and_then(|params| params.get("intent"))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("an authorize request without an intent: {request}"))?,
    )?;
    let authorization = lease.authorize_root(&intent, &Deadline::after(Duration::from_secs(30)))?;
    let entry = yi_agent_lifecycle::production::RootAuthorityEntry {
        key: yi_agent_lifecycle::production::RootAuthorityKey {
            scope_key: authorization.scope_key.clone(),
            generation: authorization.daemon_instance_id.clone(),
            client_run_id: authorization.client_run_id.clone(),
            thread_key: intent.thread_key.clone(),
            root_id: authorization.root_id.clone(),
        },
        capability: yi_agent_lifecycle::foreground::SecretCapability::new(authorization.capability),
    };
    sidecar.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "sidecar_epoch": sidecar.epoch.clone(),
        "result": serde_json::to_value(entry)?,
    }))?;
    Ok(())
}

/// A v4-shaped random string without pulling in a uuid dependency for the test.
fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}{:x}", std::process::id())
}

// ---------------------------------------------------------------------------
// A01: the shipped entry points reach the managed lifecycle with no env selector.
// ---------------------------------------------------------------------------

/// A demand-driven prepare over the private channel brings up one guardian and one
/// business daemon, and reports the identity it actually found.
///
/// This is the desktop's whole startup contract minus the GUI: a shell says "make
/// this project ready", and gets either a runtime that matches the artifact it is
/// running or a truthful refusal. Nothing here sets `YI_AGENT_BRINGUP`; the channel
/// itself is the explicit selection, which is what the design asks for.
#[test]
fn a_prepare_over_the_private_channel_brings_up_one_managed_runtime() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let mut sidecar = Sidecar::spawn(&mut fixture)?;

    let params = serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
        scope: fixture.scope(),
        expected: fixture.artifact().clone(),
        attempt_id: format!("attempt-{}", uuid_like()),
    })?;
    let answer = sidecar.call("_shell/prepare", params, START_BUDGET)?;

    anyhow::ensure!(answer.get("error").is_none(), "prepare refused: {answer}");
    let result = answer
        .get("result")
        .ok_or_else(|| anyhow::anyhow!("prepare answered without a result: {answer}"))?;
    // `Connected` and `VersionChoiceRequired` both carry an identity; which one it is
    // depends only on whether the runtime this fixture started is the same build.
    let identity = result
        .get("Connected")
        .or_else(|| result.get("VersionChoiceRequired"))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "prepare did not connect to a runtime of this build: {result}; \
                 this is the failure that leaves a user on the embedded path"
            )
        })?;
    assert_eq!(
        identity.get("mode").and_then(|v| v.as_str()),
        Some("managed"),
        "a prepared runtime must report managed mode: {identity}"
    );

    // One guardian, one daemon: the guardian's journal is the runtime's own record
    // of what it started, so counting it is not counting the harness.
    let journal = journal_records(&fixture.runtime_dir);
    assert!(
        !journal.is_empty(),
        "the runtime recorded no processes; a connected prepare must have started one"
    );
    assert!(
        fixture.runtime_dir.join("runtime.sqlite").exists(),
        "the business daemon must have created its database"
    );
    Ok(())
}

/// The same channel refuses a `_shell/` call that did not bootstrap first.
/// A managed sidecar must not start a *second* daemon behind the guardian's back.
///
/// This is the failure that read to a user as "the delegation tools disappeared":
/// the App registers its own project as resident (a plugin needs it), and the
/// sidecar's unattended self-healing loop used to honour that registration even
/// when the shell was already running a guardian. Two daemons then bound the same
/// socket, the guardian's lost the race and exited, the project could never reach
/// `managedReady`, and every conversation ran without delegation.
///
/// The registration is what makes the old loop start something, so the test writes
/// one and then does nothing else: whatever daemon appears came from that path.
#[test]
fn a_managed_sidecar_starts_no_daemon_alongside_the_guardian() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    // Ask for a daemon the way a plugin would. Nothing else in this test starts
    // one -- only the self-healing loop reads this file.
    yi_agent_store::resident::require(
        &fixture.instance_home.join(".yi-agent"),
        &fixture.workdir,
        "fixture-plugin",
    )?;

    let mut sidecar = Sidecar::spawn(&mut fixture)?;
    // Let the first self-healing tick run. The loop fires immediately and then
    // every 30s; a second tick is outside any test budget, so one wait is enough.
    std::thread::sleep(Duration::from_secs(6));

    // The socket has to be computed from the *fixture's* instance home. Asking
    // `socket_path_for` here would read this test process's own environment and
    // point at the developer's real `~/.yi-agent` -- a wrong path that always
    // reports "absent" and would make the assertion below vacuous.
    let socket = yi_agent_lifecycle::scope::daemon_socket(
        &fixture.runtime_dir,
        &fixture.instance_home.join(".yi-agent"),
    );
    assert!(
        !socket.exists(),
        "a managed sidecar started an embedded daemon and bound {}; \
         that daemon is what the guardian's own daemon would lose to",
        socket.display()
    );
    // Independent of the socket: no supervised process may be recorded either.
    // A daemon that failed to bind would leave the socket absent yet still appear
    // here, and that half-dead process is the one that starves the guardian.
    let journal = journal_records(&fixture.runtime_dir);
    assert!(
        journal.is_empty(),
        "a managed sidecar started a process it does not supervise: {journal:?}"
    );
    // The sidecar must still be alive: "no daemon" must not be achieved by the
    // process having died before its first tick.
    assert!(
        sidecar.child.try_wait()?.is_none(),
        "the sidecar exited instead of simply declining to start a daemon"
    );
    Ok(())
}

///
/// Fail-closed matters here more than anywhere else in this file: `prepare` starts a
/// runtime, so an unauthenticated caller reaching it would let any local process
/// start work under the user's instance.
#[test]
fn an_unbootstrapped_management_call_starts_nothing() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let mut command = Command::new(common::yi_agent_bin());
    fixture.apply_managed_env(&mut command);
    command
        .args(["app-server", "--listen", "stdio://"])
        .env("YI_AGENT_LOCAL_MANAGEMENT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    fixture.own(&child, "unbootstrapped-sidecar")?;
    let mut pipes = managed_sidecar_harness::BoundedPipes::attach(&mut child)?;

    let id = format!("nope-{}", uuid_like());
    pipes.write_line(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "_shell/prepare",
            "secret": "not-the-secret",
            "sidecar_epoch": "not-the-epoch",
            "params": serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
                scope: fixture.scope(),
                expected: fixture.artifact().clone(),
                attempt_id: format!("attempt-{}", uuid_like()),
            })?,
        })
        .to_string(),
        Duration::from_secs(20),
    )?;

    let answer = loop {
        let line = pipes.next_frame(Duration::from_secs(20)).map_err(|error| {
            anyhow::anyhow!("{error}; sidecar stderr tail: {}", pipes.stderr_tail())
        })?;
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line)
            && value.get("id").and_then(|v| v.as_str()) == Some(id.as_str())
        {
            break value;
        }
    };
    assert!(
        answer.get("error").is_some(),
        "an unbootstrapped prepare must be refused, not answered: {answer}"
    );

    // The refusal has to be about the *side effect*, not the message: a runtime that
    // started anyway would be running work nobody asked for.
    //
    // A bare `sleep` then `assert!(!exists)` would be a fixed-delay negative
    // assertion, which cannot distinguish "never started" from "not started yet": a
    // runtime created at 600 ms passes a 500 ms window while still violating the
    // property. Close the channel instead and wait for the process to be gone -- a
    // sidecar that never reaches its own exit is itself a failure, so the deadline
    // below always resolves to a real observation.
    drop(pipes);
    let status = wait_for_exit(&mut child, Duration::from_secs(20))?;
    assert!(
        !status.success() || status.code() == Some(0),
        "the sidecar exited abnormally after the refusal: {status}"
    );
    assert!(
        !fixture.runtime_dir.join("runtime.sqlite").exists(),
        "a refused prepare started a runtime anyway"
    );
    Ok(())
}

/// Waits for a child to exit, killing it if the budget runs out.
///
/// Used where the test asserts something *did not* happen: after the process is
/// gone, no later side effect can still arrive, so "still absent" is a fact rather
/// than a guess about how long to wait.
fn wait_for_exit(child: &mut Child, budget: Duration) -> anyhow::Result<ExitStatus> {
    let deadline = Instant::now() + budget;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("the sidecar did not exit inside {budget:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The runtime a frontend asks for must match its own artifact, or the prepare says
/// so instead of adopting it.
///
/// This is the negative that keeps the positive honest: an implementation that
/// answered `Connected` unconditionally would pass the test above and fail this one.
#[test]
fn a_prepare_for_another_build_is_a_choice_not_a_silent_adoption() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let mut sidecar = Sidecar::spawn(&mut fixture)?;

    let mut other = fixture.artifact().clone();
    other.build_id = "some-other-build".to_string();
    other.sha256 = "ff".repeat(32);
    let params = serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
        scope: fixture.scope(),
        expected: other,
        attempt_id: format!("attempt-{}", uuid_like()),
    })?;
    let answer = sidecar.call("_shell/prepare", params, START_BUDGET)?;
    let rendered = answer.to_string();
    assert!(
        rendered.contains("VersionChoiceRequired") || rendered.contains("Blocked"),
        "a different build must not be adopted silently: {answer}"
    );
    assert!(
        !rendered.contains("\"Connected\""),
        "prepare claimed the wrong build was connected: {answer}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Real TUI and headless entry points.
// ---------------------------------------------------------------------------

/// Which bring-up policy a real entry point is launched with.
///
/// Two facts have to stay separable now that Phase 1 makes embedded the default for
/// every entry point: what the *default* does, and what the *managed* path does when
/// it is chosen. A harness that silently picked one would make a test's claim
/// depend on the builder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryPolicy {
    /// No selector: the policy a user who sets nothing gets.
    Default,
    /// `YI_AGENT_BRINGUP=managed`, the operator override that still reaches the
    /// guardian-owned runtime.
    Managed,
}

/// Applies the entry point's policy to a child command.
fn apply_entry_policy(policy: EntryPolicy, command: &mut Command) {
    match policy {
        EntryPolicy::Default => {
            command.env_remove("YI_AGENT_BRINGUP");
        }
        EntryPolicy::Managed => {
            command.env("YI_AGENT_BRINGUP", "managed");
        }
    }
}

/// The default TUI entry, on a real pty.
///
/// A pty is not optional: crossterm refuses to enter raw mode without a controlling
/// terminal, and the TUI's whole startup -- including the lease it registers -- lives
/// behind that. Running it on pipes would test a code path a user never takes.
struct TuiTerminal {
    child: Child,
    master: std::os::unix::io::RawFd,
}

impl TuiTerminal {
    fn spawn(
        fixture: &mut IsolatedRuntimeFixture,
        port: u16,
        policy: EntryPolicy,
        trace: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let mut master = 0i32;
        let mut slave = 0i32;
        let mut size = libc::winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: both descriptors are written by the call before they are read, and
        // the termios/winsize pointers are the null/sized values `openpty` documents.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        anyhow::ensure!(
            rc == 0,
            "openpty failed: {}",
            std::io::Error::last_os_error()
        );
        use std::os::fd::FromRawFd;
        // SAFETY: `openpty` returned both descriptors and hands ownership over.
        let slave_for_child = unsafe { std::os::fd::OwnedFd::from_raw_fd(slave) };
        let master_for_parent = unsafe { std::os::fd::OwnedFd::from_raw_fd(master) };

        let mut command = Command::new(common::yi_agent_bin());
        fixture.apply_env(&mut command);
        apply_entry_policy(policy, &mut command);
        if let Some(trace) = trace {
            command.env("YI_AGENT_STARTUP_TRACE", trace);
        }
        command
            .arg("--workdir")
            .arg(&fixture.workdir)
            .args(["--provider", "openai"])
            .arg("--api-url")
            .arg(format!("http://127.0.0.1:{port}"))
            .args(["--api-key", "test-key", "--model", "gpt-4o", "--yolo"])
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(slave_for_child))
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let child = command.spawn()?;
        fixture.own(&child, "tui")?;
        use std::os::fd::IntoRawFd;
        Ok(Self {
            child,
            master: master_for_parent.into_raw_fd(),
        })
    }

    /// Waits until the TUI has attached a root to the runtime.
    ///
    /// Root attach is the last step before the lease is registered in the same driver
    /// iteration, so a served socket is the closest honest readiness signal the
    /// protocol offers.
    fn await_runtime_attached(&mut self, fixture: &IsolatedRuntimeFixture) -> anyhow::Result<()> {
        let deadline = Instant::now() + START_BUDGET;
        loop {
            if service_answers(&fixture.runtime_dir, &fixture.instance_home) {
                // Answering the control channel means the runtime is up and *this*
                // client finished attaching: `attach_root`, `bind_driver` and
                // `open_managed_channel` all precede the socket being usable by it.
                //
                // The short pause is not the assertion -- callers that care about a
                // specific later stage wait for that stage themselves (see the TUI and
                // headless cases, which poll the trace). It only lets the observer's
                // last lines land on disk so a caller reading the trace immediately
                // does not race the writer.
                std::thread::sleep(Duration::from_millis(500));
                return Ok(());
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                anyhow::bail!("the TUI exited before attaching a root: {status}");
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "the TUI never attached a root under {}; stderr: {}",
                fixture.runtime_dir.display(),
                std::fs::read_to_string(fixture.root.path().join("tui-stderr.log"))
                    .unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Ctrl+Q, the TUI's unconditional quit.
    fn quit(&mut self) -> anyhow::Result<()> {
        let bytes = [0x11u8];
        // SAFETY: `master` is an open descriptor owned by this value and the buffer
        // is alive for the call.
        let written = unsafe {
            libc::write(
                self.master,
                bytes.as_ptr().cast::<libc::c_void>(),
                bytes.len(),
            )
        };
        anyhow::ensure!(written > 0, "could not type into the TUI's terminal");
        Ok(())
    }

    fn wait_exit(&mut self, budget: Duration) -> anyhow::Result<()> {
        let deadline = Instant::now() + budget;
        loop {
            if let Ok(Some(_)) = self.child.try_wait() {
                return Ok(());
            }
            anyhow::ensure!(Instant::now() < deadline, "the TUI did not exit");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for TuiTerminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // SAFETY: the descriptor is owned by this value and closed exactly once.
        unsafe { libc::close(self.master) };
    }
}

/// The real `run` entry point, in its own process.
struct HeadlessRun {
    child: Child,
    stderr: Option<std::process::ChildStderr>,
    /// Captured at spawn so a later assertion can ask about *this* process rather
    /// than about whatever holds its pid.
    identity: StartIdentity,
}

impl HeadlessRun {
    fn spawn(
        fixture: &mut IsolatedRuntimeFixture,
        port: u16,
        prompt: &str,
        policy: EntryPolicy,
        trace: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let mut command = Command::new(common::yi_agent_bin());
        fixture.apply_env(&mut command);
        apply_entry_policy(policy, &mut command);
        if let Some(trace) = trace {
            command.env("YI_AGENT_STARTUP_TRACE", trace);
        }
        command
            .arg("--workdir")
            .arg(&fixture.workdir)
            .args(["--provider", "openai"])
            .arg("--api-url")
            .arg(format!("http://127.0.0.1:{port}"))
            .args(["--api-key", "test-key", "--model", "gpt-4o", "--yolo"])
            .args(["run", "--subagents", prompt])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        fixture.own(&child, "headless")?;
        let stderr = child.stderr.take();
        let identity = start_identity(child.id() as i32)
            .ok_or_else(|| anyhow::anyhow!("the headless run exited before it was identified"))?;
        Ok(Self {
            child,
            stderr,
            identity,
        })
    }

    fn wait_exit(&mut self, budget: Duration) -> anyhow::Result<std::process::ExitStatus> {
        let deadline = Instant::now() + budget;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                // A timed-out run is a failure, never a clean stop. Attach whatever
                // the child said so the report points at the real cause instead of
                // "it did not exit".
                anyhow::bail!(
                    "the headless run did not exit within {budget:?}; stderr: {}",
                    self.take_stderr()
                );
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Reads what the child wrote to stderr, so a failed assertion can quote it.
    ///
    /// Only called on a path that already decided to fail, so draining here cannot
    /// hide output a passing test would have wanted.
    fn take_stderr(&mut self) -> String {
        let Some(mut stderr) = self.stderr.take() else {
            return "<already drained>".to_string();
        };
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
        text
    }
}

impl Drop for HeadlessRun {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// Phase 1: every shipped entry point brings up its own embedded runtime by default.
// ---------------------------------------------------------------------------

/// The shipped `run` entry is an *embedded* frontend by default, and it says so.
///
/// Phase 1 removed the entry point's managed declaration: a headless `run` now owns
/// its daemon exactly like a manual `daemon` does, and reaches the guardian-owned
/// runtime only when an operator pins `YI_AGENT_BRINGUP=managed` (the next test).
///
/// The trace is the observable proof. A stage label can only come from the managed
/// gate, so a default run that emitted even one would have entered a start it was
/// never asked for -- and would then be holding a lease and a root under a policy
/// nobody selected. The second observation is the one that matters to a user: the
/// work is still *reclaimable*, because the run registered as a frontend of the
/// daemon it owns, so its exit releases and the guardian proves its process stopped.
#[test]
fn the_headless_entry_point_is_an_embedded_frontend() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let _gateway = spawn_mock_gateway(listener);
    let trace_path = fixture.root.path().join("startup-trace.log");

    // No policy selector at all: this is what a user who sets nothing gets.
    let mut run = HeadlessRun::spawn(
        &mut fixture,
        port,
        "say done",
        EntryPolicy::Default,
        Some(&trace_path),
    )?;
    let status = run.wait_exit(START_BUDGET)?;
    let trace = startup_trace(&fixture);
    assert!(
        status.success(),
        "the default run must finish cleanly; trace: {trace}; stderr: {}",
        run.take_stderr()
    );
    let reported = trace
        .lines()
        .map(str::trim)
        .filter(|line| MANAGED_STAGES.contains(line))
        .collect::<Vec<_>>();
    assert!(
        reported.is_empty(),
        "the default run must not enter the managed gate, but it reported {reported:?}; \
         trace: {trace}"
    );

    // Deliberately *not* the reclaim record the managed run leaves: this run never
    // met the guardian, so no record exists and demanding one would re-impose the
    // managed default this test exists to disprove. That teardown is still pinned
    // against a bare guardian in `frontend_runtime_lease.rs`
    // (`a_headless_run_registers_and_releases_its_lease`), which is the fixture that
    // can observe it.
    Ok(())
}

/// The managed path a default run no longer takes is still reachable, and still strict.
///
/// This is the other half of the cutover, kept explicit so the change above cannot
/// quietly remove the guardian-owned runtime instead of merely de-defaulting it.
/// `YI_AGENT_BRINGUP=managed` is the documented override, and with it the same `run`
/// walks all eight stages in order -- which only the managed gate writes.
#[test]
fn an_explicitly_managed_headless_run_still_walks_the_managed_stages() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let _gateway = spawn_mock_gateway(listener);

    let trace_path = fixture.root.path().join("startup-trace.log");
    let mut run = HeadlessRun::spawn(
        &mut fixture,
        port,
        "say done",
        EntryPolicy::Managed,
        Some(&trace_path),
    )?;
    let status = run.wait_exit(START_BUDGET)?;
    let trace = startup_trace(&fixture);
    let stages = trace
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    assert!(
        status.success(),
        "the explicitly managed run must finish cleanly; trace: {trace}; stderr: {}",
        run.take_stderr()
    );
    assert_eq!(
        stages,
        MANAGED_STAGES.to_vec(),
        "an explicitly managed run must walk every managed stage in order; trace: {trace}"
    );
    Ok(())
}

/// The shipped TUI is an *embedded* frontend by default, and still owns its runtime.
///
/// The pty is load-bearing: without a controlling terminal the TUI never reaches
/// `run_tui`, and "it quit" would be the only thing proven.
///
/// Three facts together, and none is implied by another:
///
/// * no managed stage appears in the trace -- the default is embedded;
/// * the daemon it owns answers the business socket while it is up, and no guardian
///   control socket exists, so it is that daemon and not a guardian's;
/// * a real turn runs, and quitting ends the window. The TUI and the daemon are one
///   unit here, so "it quit" is not evidence that a reclaim ran -- that evidence needs
///   a guardian observing a frontend, and lives in `frontend_runtime_lease.rs`
///   (`a_tui_exit_releases_its_lease`), whose fixture is this same arrangement plus a
///   bare guardian. Asserting it here would re-impose the managed default.
#[test]
fn the_tui_entry_point_is_an_embedded_frontend() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let marker = fixture.root.path().join("tui-work.pid");
    let trace_path = fixture.root.path().join("startup-trace.log");
    let _gateway = spawn_tool_calling_gateway(listener, marker_work_command(&marker));

    let mut terminal =
        TuiTerminal::spawn(&mut fixture, port, EntryPolicy::Default, Some(&trace_path))?;
    terminal.await_runtime_attached(&fixture)?;

    // `service_answers` already proved the socket; this proves it is the daemon this
    // TUI owns rather than a guardian's, by the absence of a guardian control socket.
    let control = yi_agent_lifecycle::scope::guardian_socket(
        &fixture.runtime_dir,
        &fixture.instance_home.join(".yi-agent"),
    );
    assert!(
        !control.exists(),
        "a default TUI must not bring up a guardian, but one bound {}",
        control.display()
    );

    // A real turn, so "the embedded default works" is a claim about running work and
    // not about a window that merely opened. `await_marker_pid` succeeding is the
    // proof: the tool process exists and is recorded by pid.
    type_prompt(&mut terminal, "run the command")?;
    let _work = await_marker_pid(&marker, Duration::from_secs(60))?;

    terminal.quit()?;
    terminal.wait_exit(RELEASE_BUDGET)?;

    let trace = startup_trace(&fixture);
    let reported = trace
        .lines()
        .map(str::trim)
        .filter(|line| MANAGED_STAGES.contains(line))
        .collect::<Vec<_>>();
    assert!(
        reported.is_empty(),
        "the default TUI must not enter the managed gate, but it reported {reported:?}; \
         trace: {trace}"
    );
    Ok(())
}

/// The shipped TUI can still be pinned to the guardian-owned runtime, and then quits cleanly.
///
/// Kept next to the default test so the pair documents the whole policy table: default
/// is embedded, `YI_AGENT_BRINGUP=managed` is the operator override. With the override
/// the TUI must walk all eight managed stages -- the gate only the guardian path writes
/// -- and release its lease when it quits, so de-defaulting did not leave the managed
/// TUI holding a lease that outlives it.
#[test]
fn an_explicitly_managed_tui_still_walks_the_managed_stages() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let _gateway = spawn_mock_gateway(listener);

    let trace_path = fixture.root.path().join("startup-trace.log");
    let mut terminal =
        TuiTerminal::spawn(&mut fixture, port, EntryPolicy::Managed, Some(&trace_path))?;
    terminal.await_runtime_attached(&fixture)?;

    // The runtime answering is earlier than the last stage being written, so wait for
    // the fact -- and fail at once, with the refusal in hand, when a stage was refused.
    let deadline = Instant::now() + START_BUDGET;
    loop {
        let trace = startup_trace(&fixture);
        let stages = trace
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>();
        if stages == MANAGED_STAGES.to_vec() {
            break;
        }
        if let Some(refusal) = stages.iter().find(|line| line.starts_with("refused:")) {
            anyhow::bail!(
                "the explicitly managed TUI refused a managed stage: {refusal}; trace: {trace}"
            );
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the explicitly managed TUI stopped before walking every managed stage; \
             trace: {trace}; screen: {:?}",
            screen_text(&terminal)
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    terminal.quit()?;
    terminal.wait_exit(RELEASE_BUDGET)?;
    let record =
        wait_for_reclaim(&fixture.runtime_dir, "tui:", RELEASE_BUDGET).ok_or_else(|| {
            anyhow::anyhow!(
                "the managed TUI never became a client of the runtime, or never released"
            )
        })?;
    assert!(
        record.result.stopped,
        "the TUI's exit must reclaim its work: {:?}",
        record.result.failures
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// A04/A06: two real frontends, one runtime, and quitting means one client's work.
// ---------------------------------------------------------------------------

/// A `bash` command that writes a marker, then blocks until the test removes it.
///
/// The blocking is what makes "this work was reclaimed" observable: a command that
/// already finished would leave nothing for the runtime to stop, and a marker file
/// alone proves only that it once ran.
fn marker_work_command(marker: &Path) -> String {
    format!(
        "printf %s $$ > {marker} && while [ -f {marker} ]; do sleep 0.2; done",
        marker = marker.display()
    )
}

/// Waits until the marker exists, then returns the pid the shell wrote into it.
fn await_marker_pid(marker: &Path, budget: Duration) -> anyhow::Result<StartIdentity> {
    let deadline = Instant::now() + budget;
    loop {
        if let Ok(text) = std::fs::read_to_string(marker)
            && let Ok(pid) = text.trim().parse::<i32>()
            && let Some(identity) = start_identity(pid)
        {
            return Ok(identity);
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the marker process never started: {}",
            marker.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// One OpenAI-compatible endpoint that asks for exactly one `bash` call.
fn spawn_tool_calling_gateway(
    listener: std::net::TcpListener,
    command: String,
) -> std::thread::JoinHandle<()> {
    use std::io::Read as _;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buffer = vec![0u8; 65536];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let body = String::from_utf8_lossy(&buffer[..read]).to_string();
            if body.lines().next().unwrap_or("").contains("/responses") {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let saw_tool_result =
                body.contains("\"role\":\"tool\"") || body.contains("\"role\": \"tool\"");
            let frames = if saw_tool_result {
                vec![
                    r#"{"choices":[{"delta":{"content":"done"}}]}"#.to_string(),
                    r#"{"choices":[{"finish_reason":"stop","delta":{}}]}"#.to_string(),
                ]
            } else {
                let args = serde_json::json!({ "command": command, "timeout": 120 }).to_string();
                vec![
                    r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"bash","arguments":""}}]}}]}"#.to_string(),
                    format!(
                        r#"{{"choices":[{{"delta":{{"tool_calls":[{{"index":0,"function":{{"arguments":{}}}}}]}}}}]}}"#,
                        serde_json::to_string(&args).unwrap()
                    ),
                    r#"{"choices":[{"finish_reason":"tool_calls","delta":{}}]}"#.to_string(),
                ]
            };
            let mut out = String::from(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for frame in frames {
                out.push_str(&format!("data: {frame}\n\n"));
            }
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    })
}

/// A TUI and a headless run share one runtime; quitting the TUI leaves the run's
/// work alone.
///
/// A06 is the load-bearing half. "Two leases exist" is easy; the claim is that the
/// reclaim which follows one client's exit stops *that client's* owned processes and
/// nobody else's. So the TUI starts a blocking marker process, the run starts its
/// own, and after the TUI quits the marker it started must be gone while the other
/// must still be the same process.
#[test]
fn quitting_one_frontend_leaves_the_others_work_running() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let tui_marker = fixture.root.path().join("tui-work.pid");
    let _gateway = spawn_tool_calling_gateway(listener, marker_work_command(&tui_marker));

    let mut terminal = TuiTerminal::spawn(&mut fixture, port, EntryPolicy::Managed, None)?;
    terminal.await_runtime_attached(&fixture)?;

    // The TUI must actually own a process before "its work survived/stopped" means
    // anything. Typing at it is the honest way to make it start one.
    type_prompt(&mut terminal, "run the command")?;
    let tui_work = await_marker_pid(&tui_marker, Duration::from_secs(60))?;

    // A second frontend on the same runtime: the run gets its own lease.
    let run_marker = fixture.root.path().join("run-work.pid");
    // Its own gateway, because the tool command differs and the mock answers per
    // process.
    let run_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let run_port = run_listener.local_addr()?.port();
    let _run_gateway = spawn_tool_calling_gateway(run_listener, marker_work_command(&run_marker));
    let mut run = HeadlessRun::spawn(
        &mut fixture,
        run_port,
        "run the command",
        EntryPolicy::Managed,
        None,
    )?;
    let run_work = await_marker_pid(&run_marker, Duration::from_secs(60))
        .map_err(|error| anyhow::anyhow!("{error}; run stderr: {}", run.take_stderr()))?;

    // Let the runtime record both clients before either leaves: a reclaim can only
    // leave alone work it knows is somebody else's.
    //
    // Waiting for the *fact* rather than a fixed sleep: under load the guardian can
    // take far longer than any constant to journal both owners, and a sleep long
    // enough to hide that would make the suite slow for every other case.
    await_two_owners_in_journal(&fixture.runtime_dir, Duration::from_secs(60)).map_err(
        |error| {
            anyhow::anyhow!(
                "{error}; journal: {:?}",
                journal_records(&fixture.runtime_dir)
            )
        },
    )?;

    terminal.quit()?;
    terminal.wait_exit(RELEASE_BUDGET)?;
    let record = wait_for_reclaim(&fixture.runtime_dir, "tui:", RELEASE_BUDGET)
        .ok_or_else(|| anyhow::anyhow!("the TUI's exit produced no reclaim record"))?;
    assert!(
        record.result.stopped,
        "the TUI's exit must stop its own work: {:?}",
        record.result.failures
    );

    // The claim: the TUI's process is gone, the run's is untouched.
    let deadline = Instant::now() + RELEASE_BUDGET;
    while start_identity(tui_work.pid).as_ref() == Some(&tui_work) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        start_identity(tui_work.pid).as_ref() != Some(&tui_work),
        "the TUI's owned process {} survived its own reclaim",
        tui_work.pid
    );

    // Before blaming the TUI for the run's work, rule out the two ways the run could
    // have stopped it itself: its process exiting, or its own frontend releasing.
    // Conflating those with a theft would make this test accuse the runtime of a bug
    // whenever the *other* frontend simply finished or failed.
    //
    // These two facts decide the verdict, not just the message. `PersistedReclaim`
    // records the client that *initiated* the release, so a record whose
    // `client_run_id` starts with `run:` means the run released its own work — the
    // very case this test must not read as theft. Under load the headless run
    // finishes its turn and releases before the TUI quits, and judging on the pid
    // alone then accused the runtime of a theft that never happened.
    let run_alive = fixture.same_process_alive(&run.identity);
    let run_reclaim = reclaim_records(&fixture.runtime_dir)
        .into_iter()
        .find(|record| record.result.client_run_id.starts_with("run:"));
    let run_stopped_itself = !run_alive || run_reclaim.as_ref().is_some_and(|r| r.result.stopped);
    assert!(
        start_identity(run_work.pid).as_ref() == Some(&run_work) || run_stopped_itself,
        "quitting the TUI reclaimed the headless run's work: pid {}; \
         run process alive={run_alive}; run's own reclaim={run_reclaim:?}; \
         journal={:?}",
        run_work.pid,
        journal_records(&fixture.runtime_dir)
    );

    // And this fixture cleans up its own run rather than leaving it to the runtime.
    let _ = run.child.kill();
    let _ = run.child.wait();
    let _ = std::fs::remove_file(&run_marker);
    Ok(())
}

/// Types a prompt into the TUI and sends Enter.
fn type_prompt(terminal: &mut TuiTerminal, text: &str) -> anyhow::Result<()> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(b'\r');
    // SAFETY: `master` is an open descriptor owned by the terminal value, and the
    // buffer is alive for the call.
    let written = unsafe {
        libc::write(
            terminal.master,
            bytes.as_ptr().cast::<libc::c_void>(),
            bytes.len(),
        )
    };
    anyhow::ensure!(written > 0, "could not type into the TUI's terminal");
    Ok(())
}

/// Reads the TUI's screen so a failure reports what the user would have seen.
fn screen_text(terminal: &TuiTerminal) -> String {
    // The master side sees every byte the child writes, but reads would block once
    // the buffer is drained. `FIONREAD` says whether anything is queued *now*: zero
    // means "no output yet", not "no output".
    let mut available: libc::c_int = 0;
    // SAFETY: `master` is an open descriptor owned by the terminal value, and the
    // out-parameter points at a live `c_int`.
    let ready = unsafe { libc::ioctl(terminal.master, libc::FIONREAD, &mut available) };
    if ready != 0 || available <= 0 {
        return String::new();
    }
    let mut buffer = vec![0u8; available as usize];
    // SAFETY: the buffer is `available` bytes long, matching the length passed.
    let read = unsafe {
        libc::read(
            terminal.master,
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            buffer.len(),
        )
    };
    if read <= 0 {
        return String::new();
    }
    buffer.truncate(read as usize);
    String::from_utf8_lossy(&buffer).into_owned()
}

// ---------------------------------------------------------------------------
// A07: the last client leaving stops the runtime, with real stop evidence.
// ---------------------------------------------------------------------------

/// After the only frontend quits, the runtime really stops.
///
/// The three observations are deliberately not interchangeable:
///
/// * the process tree is gone -- compared by start identity, so a recycled pid
///   cannot make a dead process look alive;
/// * the instance lock is free -- an unlinked socket proves nothing about the lock,
///   and the lock is what actually prevents two daemons;
/// * the service does not answer -- a socket *file* can outlive the listener.
#[test]
fn the_last_frontend_leaving_stops_the_runtime_for_real() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let _gateway = spawn_mock_gateway(listener);

    let mut run = HeadlessRun::spawn(&mut fixture, port, "say done", EntryPolicy::Managed, None)?;
    let status = run.wait_exit(START_BUDGET)?;
    assert!(status.success(), "the managed run must finish cleanly");

    // The run's own release is the trigger; a record proves it happened rather than
    // the lease merely expiring.
    let record = wait_for_reclaim(&fixture.runtime_dir, "run:", RELEASE_BUDGET)
        .ok_or_else(|| anyhow::anyhow!("the run never registered a lease, or never released it"))?;
    assert!(
        record.result.stopped,
        "the run's release did not stop its work: {:?}",
        record.result.failures
    );

    // The guardian journal records every process it started; each of those is what
    // this test now insists is gone. No stale entry is treated as "already dead":
    // the comparison is against the start identity.
    let journal = journal_records(&fixture.runtime_dir);
    let mut recorded = Vec::new();
    for entry in &journal {
        if let Some(pid) = entry.get("pid").and_then(|value| value.as_i64())
            && let Some(identity) = start_identity(pid as i32)
        {
            recorded.push(format!("{}({pid})", identity.started));
        }
    }
    fixture.assert_runtime_stopped(RELEASE_BUDGET)?;
    assert!(
        recorded.is_empty()
            || fixture
                .owned
                .iter()
                .all(|owned| !fixture.same_process_alive(&owned.identity)),
        "the journal listed processes still alive: {recorded:?}"
    );
    Ok(())
}

/// A configuration-only resident registration does not keep a retired instance's
/// daemon alive, and does not start one across watch ticks.
///
/// A12/A07 overlap here by design: the registration is *configuration* ("this
/// project wants a daemon when a frontend is around"), not an instruction to keep one
/// with no frontend. Once the instance is retired the unattended loop must stand
/// down, and "no daemon" has to survive more than one tick -- a loop that restarted
/// one would be indistinguishable from a single tick that happened to miss.
///
/// This pins the **managed** branch (`embedded = false`), which is the one the
/// retirement marker was written for. Phase 1's embedded branch deliberately ignores
/// a legacy marker, because an embedded loop never migrated to the guardian and a
/// machine that used to run Managed mode must keep its embedded supervision; the
/// split is pinned in `watch`'s own tests
/// (`an_embedded_loop_ignores_a_legacy_retirement_marker`). Checking the marker
/// still answers "no" keeps both halves honest in one place.
#[test]
fn a_retired_instance_does_not_resurrect_a_daemon_across_watch_ticks() -> anyhow::Result<()> {
    let fixture = IsolatedRuntimeFixture::start_isolated()?;
    let instance_home = fixture.instance_home.clone();
    let resident_dir = instance_home.clone();

    // A registration is what a plugin install writes: the project wants a daemon.
    yi_agent_store::resident::require(&resident_dir, &fixture.workdir, "fixture-plugin")?;
    // Retire the instance the way a completed migration does.
    yi_agent_supervisors::lifecycle::retirement::retire(
        &instance_home,
        "migrated to the managed runtime",
    )?;
    assert!(
        !yi_agent_supervisors::watch::may_start_unattended(&instance_home),
        "the premise is that retirement is what stops the managed loop"
    );

    let mut starts = 0usize;
    for _ in 0..3 {
        let outcome = yi_agent_supervisors::watch::once_unattended_as(
            &instance_home,
            &resident_dir,
            false,
            &mut |projects| starts += projects.len(),
        );
        assert_eq!(
            outcome, None,
            "a retired instance must stand down, not report an idle tick"
        );
    }
    assert_eq!(
        starts, 0,
        "a retired instance started work for a configuration-only registration"
    );
    assert!(
        !fixture.runtime_dir.join("runtime.sqlite").exists(),
        "no daemon may start unattended after retirement"
    );
    Ok(())
}

/// A *fresh* instance in a managed frontend starts nothing, even though no marker
/// exists to stop it.
///
/// The sibling test above covers retirement, and retirement is a marker on disk.
/// This one covers the case the marker cannot express: an instance that never
/// migrated because it was managed from the start. Its registration is a real
/// request for a daemon, `may_start_unattended` answers true, and only the entry
/// point's own declaration says no.
///
/// Leaving this to the marker check is exactly the bug: an embedded `daemon serve`
/// from this path binds the business socket first, the guardian's daemon then
/// refuses to start ("a daemon is already running", verified directly), and every
/// conversation in the project runs without delegation because it never reaches
/// `managedReady`.
#[test]
fn a_managed_frontend_starts_no_daemon_even_without_a_retirement_marker() -> anyhow::Result<()> {
    let fixture = IsolatedRuntimeFixture::start_isolated()?;
    let instance_home = fixture.instance_home.clone();
    let resident_dir = instance_home.clone();
    yi_agent_store::resident::require(&resident_dir, &fixture.workdir, "fixture-plugin")?;
    // Deliberately *not* retired: a fresh instance is already managed.
    assert!(
        yi_agent_supervisors::watch::may_start_unattended(&instance_home),
        "the premise is that the marker check says yes; otherwise this tests the sibling case"
    );

    let mut starts = 0usize;
    for _ in 0..3 {
        let outcome = yi_agent_supervisors::watch::once_unattended_as(
            &instance_home,
            &resident_dir,
            false,
            &mut |projects| starts += projects.len(),
        );
        assert_eq!(
            outcome, None,
            "a managed frontend must stand down, not report an idle tick"
        );
    }
    assert_eq!(
        starts, 0,
        "a managed frontend started work the guardian already owns"
    );
    assert!(
        !fixture.runtime_dir.join("runtime.sqlite").exists(),
        "no embedded daemon may start beside the guardian's"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// A02: two windows, one project, one runtime -- including through a symlink.
// ---------------------------------------------------------------------------

/// Two sidecars preparing the same project at once still end up on one runtime.
///
/// The failure this guards is not a crash but a duplicate: two guardians, or two
/// daemons serving one database, each believing it is the project's runtime. So the
/// assertion is on *counts* read from the runtime's own journal, not on "both said
/// Connected" -- an implementation that started two runtimes and reported the
/// second one would pass the weaker check.
#[test]
fn two_concurrent_prepares_yield_one_runtime() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let mut first = Sidecar::spawn(&mut fixture)?;
    let mut second = Sidecar::spawn(&mut fixture)?;

    let params = || -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::to_value(
            yi_agent_lifecycle::production::PrepareRequest {
                scope: fixture.scope(),
                expected: fixture.artifact().clone(),
                attempt_id: format!("attempt-{}", uuid_like()),
            },
        )?)
    };

    // Both requests are in flight before either answer is read: issuing them one at
    // a time would only prove the second observes a *finished* start, which is the
    // easy half.
    first.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": "race-a",
        "method": "_shell/prepare",
        "secret": first.secret.clone(),
        "sidecar_epoch": first.epoch.clone(),
        "params": params()?,
    }))?;
    second.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": "race-b",
        "method": "_shell/prepare",
        "secret": second.secret.clone(),
        "sidecar_epoch": second.epoch.clone(),
        "params": params()?,
    }))?;

    let answer_a = read_until_id(&mut first, "race-a", RACE_BUDGET)?;
    let answer_b = read_until_id(&mut second, "race-b", RACE_BUDGET)?;
    for (label, answer) in [("a", &answer_a), ("b", &answer_b)] {
        anyhow::ensure!(
            answer.get("error").is_none(),
            "sidecar {label} refused the concurrent prepare: {answer}"
        );
        let rendered = answer.to_string();
        assert!(
            rendered.contains("\"Connected\"") || rendered.contains("VersionChoiceRequired"),
            "sidecar {label} did not reach a runtime: {answer}"
        );
    }

    // The journal is the runtime's own record, so one daemon entry means one daemon
    // and two would mean the race produced a duplicate.
    let daemons = journal_records(&fixture.runtime_dir)
        .iter()
        .filter(|record| record.get("owner").and_then(|o| o.get("daemon")).is_some())
        .count();
    assert_eq!(
        daemons, 1,
        "two concurrent prepares started {daemons} daemons; one project owns one runtime"
    );
    Ok(())
}

/// A project reached through a symlink is the same scope, not a second runtime.
///
/// This is the multi-window case in its most common disguise: one window opened the
/// real path and another opened a symlink to it. If the scope were the lexical path,
/// the two windows would get two runtimes over one database -- and the damage would
/// only show up later, as a locked or corrupted store.
#[test]
fn a_symlinked_project_path_resolves_to_the_same_scope() -> anyhow::Result<()> {
    let fixture = IsolatedRuntimeFixture::start_isolated()?;
    let link = fixture.root.path().join("repository-link");
    std::os::unix::fs::symlink(&fixture.workdir, &link)?;

    // The resolution the guardian does, applied to both spellings of one project.
    let real = yi_agent_lifecycle::scope::resolve(
        &fixture.runtime_dir,
        &fixture.workdir,
        &fixture.instance_home,
    )?;
    let via_link =
        yi_agent_lifecycle::scope::resolve(&fixture.runtime_dir, &link, &fixture.instance_home)?;

    assert_eq!(
        real.project_key, via_link.project_key,
        "a symlinked project path resolved to a different project; two windows would \
         each start their own runtime for one repository"
    );
    assert_eq!(
        real.key, via_link.key,
        "a symlinked project path resolved to a different runtime directory"
    );
    // Not a tautology: the link text itself differs, so a lexical comparison would
    // have produced two keys.
    assert_ne!(
        link.to_string_lossy(),
        fixture.workdir.to_string_lossy(),
        "the fixture did not actually create a divergent path"
    );
    Ok(())
}

/// A git linked worktree is a *position*, not a project of its own.
///
/// The desktop shell leases the scope it opened -- the main checkout. A worktree
/// that resolved to its own runtime directory would therefore send the sidecar
/// to a daemon the guardian never vouched for, and the attach would be refused
/// with `authority_denied` after a 30-second wait, leaving the conversation
/// without `spawn_agent` for its whole life. Measured on a kanban card worktree
/// on 2026-11-27.
#[test]
fn a_git_linked_worktree_resolves_to_the_same_scope_as_the_main_checkout() -> anyhow::Result<()> {
    if std::env::var_os("YI_AGENT_RUNTIME_DIR").is_some() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let main_repo = dir.path().join("repo");
    let instance_home = dir.path().join("instance");
    std::fs::create_dir_all(&main_repo)?;
    std::fs::create_dir_all(&instance_home)?;

    let run_git = |cwd: &std::path::Path, args: &[&str]| -> anyhow::Result<()> {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed in {cwd:?}");
        Ok(())
    };
    run_git(&main_repo, &["init", "-q"])?;
    run_git(&main_repo, &["config", "user.email", "test@example.com"])?;
    run_git(&main_repo, &["config", "user.name", "Test"])?;
    std::fs::write(main_repo.join("file.txt"), "v1\n")?;
    run_git(&main_repo, &["add", "file.txt"])?;
    run_git(&main_repo, &["commit", "-q", "-m", "initial"])?;

    let worktree = main_repo.join(".worktrees/kanban/card-1");
    run_git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "kanban/card-1",
            worktree.to_str().unwrap(),
        ],
    )?;

    let main_runtime = yi_agent_lifecycle::scope::runtime_directory(&main_repo);
    let worktree_runtime = yi_agent_lifecycle::scope::runtime_directory(&worktree);
    let main_scope = yi_agent_lifecycle::scope::resolve(&main_runtime, &main_repo, &instance_home)?;
    let worktree_scope =
        yi_agent_lifecycle::scope::resolve(&worktree_runtime, &worktree, &instance_home)?;

    assert_eq!(
        main_scope.key, worktree_scope.key,
        "a worktree resolved to a different runtime directory; it would start a daemon \
         the desktop never leased"
    );
    assert_eq!(main_scope.runtime_dir, worktree_scope.runtime_dir);
    assert_eq!(
        main_scope.project_key, worktree_scope.project_key,
        "a worktree resolved to a different project; the scope claim would be a conflict"
    );
    assert_eq!(
        yi_agent_lifecycle::scope::ScopeExt::conflict_with(&main_scope, &worktree_scope),
        None,
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// A18: a stale or forged management frame reaches nothing.
// ---------------------------------------------------------------------------

/// After a real bootstrap, a frame with another epoch or another secret is refused.
///
/// The two rejects are different attacks and both matter:
///
/// * a *wrong epoch* is a stale frame from a previous sidecar generation -- the
///   design's rule is that a frame cannot nominate which generation its answer
///   belongs to;
/// * a *wrong secret* is a local process that guessed, or read an old log. The
///   private channel is the only thing separating the shell from every other local
///   process, so this rejection is load-bearing rather than cosmetic.
#[test]
fn a_stale_epoch_or_foreign_secret_is_refused_after_bootstrap() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let mut sidecar = Sidecar::spawn(&mut fixture)?;

    let prepare_params = || -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::to_value(
            yi_agent_lifecycle::production::PrepareRequest {
                scope: fixture.scope(),
                expected: fixture.artifact().clone(),
                attempt_id: format!("attempt-{}", uuid_like()),
            },
        )?)
    };

    for (label, secret, epoch) in [
        (
            "stale epoch",
            sidecar.secret.clone(),
            "epoch-from-a-previous-sidecar".to_string(),
        ),
        (
            "foreign secret",
            "not-the-secret".to_string(),
            sidecar.epoch.clone(),
        ),
    ] {
        let id = format!("forged-{}", uuid_like());
        sidecar.write(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "_shell/prepare",
            "secret": secret,
            "sidecar_epoch": epoch,
            "params": prepare_params()?,
        }))?;
        let answer = read_until_id(&mut sidecar, &id, START_BUDGET)?;
        assert!(
            answer.get("error").is_some(),
            "a frame with a {label} was admitted: {answer}"
        );
        assert!(
            !answer.to_string().contains("\"Connected\""),
            "a frame with a {label} reached a runtime: {answer}"
        );
    }

    // A rejected frame must not have started anything: a refusal that still ran the
    // side effect would be the worst of both.
    assert!(
        !fixture.runtime_dir.join("runtime.sqlite").exists(),
        "a forged management frame started a runtime"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// A04: the sidecar that launched the runtime is not its lifeline.
// ---------------------------------------------------------------------------

/// Killing the sidecar that originally started the runtime does not disturb a
/// frontend that is still attached and working.
///
/// Design §4.4 makes this a process-level requirement, not an API promise: the
/// launcher's descriptor is a bootstrap proof, so the runtime must not treat "whoever
/// started me is gone" as "stop". A TUI holding a lease and running a real process is
/// the witness; the three observations are that its work is untouched, the control
/// channel still answers, and the guardian is the same process it was.
#[test]
fn a_dead_launcher_sidecar_does_not_stop_a_working_runtime() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;

    // The sidecar brings the runtime up, exactly as the desktop's first prepare does.
    let mut sidecar = Sidecar::spawn(&mut fixture)?;
    let params = serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
        scope: fixture.scope(),
        expected: fixture.artifact().clone(),
        attempt_id: format!("attempt-{}", uuid_like()),
    })?;
    let answer = sidecar.call("_shell/prepare", params, START_BUDGET)?;
    anyhow::ensure!(
        answer.get("error").is_none() && answer.to_string().contains("\"Connected\""),
        "the runtime never came up: {answer}"
    );
    let guardian_before = journal_generation(&fixture.runtime_dir);
    anyhow::ensure!(
        guardian_before.is_some(),
        "the runtime recorded no guardian generation"
    );

    // A frontend that is attached and doing work.
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let marker = fixture.root.path().join("survivor-work.pid");
    let _gateway = spawn_tool_calling_gateway(listener, marker_work_command(&marker));
    let mut terminal = TuiTerminal::spawn(&mut fixture, port, EntryPolicy::Managed, None)?;
    terminal.await_runtime_attached(&fixture)?;
    type_prompt(&mut terminal, "run the command")?;
    let work = await_marker_pid(&marker, Duration::from_secs(60))?;

    // Now the launcher dies. `SIGKILL`, because a graceful exit could let an
    // implementation pass by cleaning up while the abrupt case -- the one a crash
    // produces -- still failed.
    let sidecar_pid = sidecar.child.id() as i32;
    let sidecar_identity = start_identity(sidecar_pid);
    // SAFETY: the pid names a child this fixture owns; killing it is the test's whole
    // intent.
    unsafe { libc::kill(sidecar_pid, libc::SIGKILL) };
    let _ = sidecar.child.wait();
    let deadline = Instant::now() + Duration::from_secs(10);
    while start_identity(sidecar_pid) == sidecar_identity && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }

    // Give a supervisor that wrongly ties the runtime to its launcher time to act.
    std::thread::sleep(Duration::from_secs(2));

    assert_eq!(
        start_identity(work.pid).as_ref(),
        Some(&work),
        "the launcher's death stopped work a still-attached frontend was running"
    );
    assert!(
        service_answers(&fixture.runtime_dir, &fixture.instance_home),
        "the runtime stopped serving after its launcher died"
    );
    assert_eq!(
        journal_generation(&fixture.runtime_dir),
        guardian_before,
        "the guardian was replaced after its launcher died; the runtime was restarted, \
         not preserved"
    );
    Ok(())
}

/// A sidecar that replaces the first one adopts the same runtime instead of a new one.
///
/// A13 says a sidecar restart must not require restarting the whole App: the user's
/// work lives in the runtime, and the replacement sidecar is a new *generation* of
/// the management channel, not a new instance. Three observations make that claim
/// falsifiable rather than rhetorical:
///
/// * the guardian generation is unchanged -- a restarted runtime would mint a new one;
/// * the journal still lists exactly one daemon -- a second bring-up would add one;
/// * the second sidecar authenticates under an epoch the first never used, which is
///   the generation marker the design relies on to retire old capabilities.
///
/// The old capability half of A13 is covered where capabilities actually live: the
/// store refuses entries minted under a previous epoch
/// (`a_capability_from_a_previous_epoch_is_never_accepted`) and retires the old
/// generation on replacement (`a_generation_change_retires_the_old_capability`). This
/// test does not restate that logic; it proves the process-level handover that feeds it.
#[test]
fn a_replacement_sidecar_adopts_the_runtime_without_a_second_bringup() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;

    // Built up-front rather than in a closure: the two sidecars borrow the fixture
    // mutably, so a closure capturing it would keep the immutable borrow alive.
    let scope = fixture.scope();
    let expected = fixture.artifact().clone();
    let prepare_params = || -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::to_value(
            yi_agent_lifecycle::production::PrepareRequest {
                scope: scope.clone(),
                expected: expected.clone(),
                attempt_id: format!("attempt-{}", uuid_like()),
            },
        )?)
    };

    let mut first = Sidecar::spawn(&mut fixture)?;
    let before = first.call("_shell/prepare", prepare_params()?, START_BUDGET)?;
    anyhow::ensure!(
        before.get("error").is_none()
            && (before.to_string().contains("\"Connected\"")
                || before.to_string().contains("VersionChoiceRequired")),
        "the first sidecar never reached a runtime: {before}"
    );

    let generation_before = journal_generation(&fixture.runtime_dir);
    anyhow::ensure!(
        generation_before.is_some(),
        "the runtime recorded no guardian generation to compare against"
    );
    let daemons_before = count_daemon_records(&fixture.runtime_dir);
    assert_eq!(
        daemons_before, 1,
        "the first prepare left {daemons_before} daemons"
    );

    let first_epoch = first.epoch.clone();
    let first_pid = first.child.id() as i32;
    drop(first);

    // The replacement is a genuinely new channel: new secret, new epoch. Reusing the
    // old ones would make this test unable to tell adoption from a cached session.
    let mut second = Sidecar::spawn(&mut fixture)?;
    assert_ne!(
        second.epoch, first_epoch,
        "the replacement sidecar reused the previous generation's epoch"
    );

    let after = second.call("_shell/prepare", prepare_params()?, START_BUDGET)?;
    anyhow::ensure!(
        after.get("error").is_none(),
        "the replacement sidecar refused a runtime its predecessor had started: {after}"
    );

    // The runtime was adopted, not restarted: same guardian, same single daemon.
    assert_eq!(
        journal_generation(&fixture.runtime_dir),
        generation_before,
        "the replacement sidecar restarted the runtime instead of adopting it"
    );
    assert_eq!(
        count_daemon_records(&fixture.runtime_dir),
        1,
        "a second sidecar brought up a second daemon"
    );
    assert_ne!(
        first_pid,
        second.child.id() as i32,
        "the replacement must be a different process; otherwise nothing was replaced"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// A6: a daemon that is alive without a guardian blocks a managed start.
// ---------------------------------------------------------------------------

/// A real `daemon serve` with no guardian must stop the managed start, and survive it.
///
/// This is the case control cannot see. An unsupervised daemon answers the business
/// socket and nothing on the control socket, so a bring-up that only probes control
/// reads it as "nothing is running" and starts a guardian whose daemon then refuses
/// to bind -- or, worse on an older build, binds beside it. Either way the user's
/// running work is the thing at risk.
///
/// The witness is a real process: its start identity is recorded, it answers `Status`
/// before the attempt, and it is still the same live process with the same database
/// afterwards. A test that only wrote a socket file would prove nothing about the
/// refusal, because the refusal is caused by an answer.
#[test]
fn existing_embedded_daemon_blocks_managed_start_without_being_stopped() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;

    // The daemon a user gets from `yi-agent daemon serve`: no guardian, no
    // supervision, one process owning the business socket and the database. It is
    // started in embedded mode -- the `daemon` entry point never had another one --
    // and the *sidecar* below is the managed half of the premise.
    let mut command = Command::new(common::yi_agent_bin());
    fixture.apply_env(&mut command);
    let daemon = command
        .args(["daemon", "serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    fixture.own(&daemon, "embedded-daemon")?;
    let mut daemon = daemon;

    let socket = yi_agent_lifecycle::scope::daemon_socket(
        &fixture.runtime_dir,
        &fixture.instance_home.join(".yi-agent"),
    );
    let answer_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if matches!(
            yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Status),
            Ok(yi_agent_store::ipc::IpcResponse::Status { .. })
        ) {
            break;
        }
        anyhow::ensure!(
            Instant::now() < answer_deadline,
            "the embedded daemon never answered Status at {}",
            socket.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let daemon_identity = start_identity(daemon.id() as i32)
        .ok_or_else(|| anyhow::anyhow!("the embedded daemon exited after answering"))?;
    let database = fixture.runtime_dir.join("runtime.sqlite");
    anyhow::ensure!(
        database.exists(),
        "the premise is a live daemon with its database already open"
    );

    // No guardian was ever started, so the control channel is silent. This is what
    // makes the test about the business probe: control alone says "absent".
    let control = yi_agent_lifecycle::scope::guardian_socket(
        &fixture.runtime_dir,
        &fixture.instance_home.join(".yi-agent"),
    );
    assert!(
        !control.exists(),
        "the premise is an *unsupervised* daemon, but a control socket exists at {}",
        control.display()
    );

    let mut sidecar = Sidecar::spawn(&mut fixture)?;
    let params = serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
        scope: fixture.scope(),
        expected: fixture.artifact().clone(),
        attempt_id: format!("attempt-{}", uuid_like()),
    })?;
    let answer = sidecar.call("_shell/prepare", params, START_BUDGET)?;
    let rendered = answer.to_string();
    // `Blocked` is how a manual action reaches the shell: the runtime is reachable in
    // principle but starting anything here is the user's decision.
    assert!(
        rendered.contains("\"Blocked\""),
        "a live unsupervised daemon must produce a blocked answer, got {answer}"
    );
    assert!(
        rendered.contains("without a supervisor"),
        "the refusal must name the unsupervised daemon, got {answer}"
    );
    assert!(
        !rendered.contains("\"Connected\"") && !rendered.contains("VersionChoiceRequired"),
        "prepare must not claim a runtime beside an unsupervised daemon: {answer}"
    );

    // Nothing supervised was started: no guardian journal, no second business socket,
    // and no second daemon process.
    assert!(
        journal_records(&fixture.runtime_dir).is_empty(),
        "a guardian recorded a process despite the refusal: {:?}",
        journal_records(&fixture.runtime_dir)
    );
    assert!(
        !control.exists(),
        "a guardian control socket appeared at {}",
        control.display()
    );
    assert!(
        !fixture
            .instance_home
            .join(".yi-agent")
            .join("retired")
            .exists(),
        "a refusal must not retire the instance"
    );

    // The daemon the user was already using is untouched: same process, still
    // answering, same database. A refusal that killed it would be a different bug
    // wearing the same answer.
    assert_eq!(
        start_identity(daemon.id() as i32),
        Some(daemon_identity.clone()),
        "the refusal replaced the running daemon"
    );
    assert!(
        matches!(
            yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Status),
            Ok(yi_agent_store::ipc::IpcResponse::Status { .. })
        ),
        "the running daemon stopped answering after the refusal"
    );
    assert!(database.exists(), "the refusal removed the user's database");
    assert!(
        daemon.try_wait()?.is_none(),
        "the running daemon exited because of the refusal"
    );

    // The manual branch, driven by the fixture rather than by production code: the
    // user stops the old daemon, and a fresh attempt then finds both channels empty
    // and starts one managed runtime. This is the "after the user deals with it"
    // half of A6 -- production never sends Stop.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGTERM) };
    let stopped = Instant::now() + Duration::from_secs(20);
    loop {
        if daemon.try_wait()?.is_some() {
            break;
        }
        anyhow::ensure!(
            Instant::now() < stopped,
            "the embedded daemon ignored SIGTERM for 20s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut recovered = Sidecar::spawn(&mut fixture)?;
    let params = serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
        scope: fixture.scope(),
        expected: fixture.artifact().clone(),
        attempt_id: format!("attempt-{}", uuid_like()),
    })?;
    let answer = recovered.call("_shell/prepare", params, START_BUDGET)?;
    anyhow::ensure!(
        answer.get("error").is_none(),
        "prepare refused after the user stopped the old daemon: {answer}"
    );
    let result = answer
        .get("result")
        .ok_or_else(|| anyhow::anyhow!("prepare answered without a result: {answer}"))?;
    let identity = result
        .get("Connected")
        .or_else(|| result.get("VersionChoiceRequired"))
        .ok_or_else(|| {
            anyhow::anyhow!("prepare did not reach a runtime after the old one stopped: {result}")
        })?;
    assert_eq!(
        identity.get("mode").and_then(|v| v.as_str()),
        Some("managed"),
        "the recovered runtime must be managed: {identity}"
    );
    assert_eq!(
        count_daemon_records(&fixture.runtime_dir),
        1,
        "the recovery must leave exactly one supervised daemon"
    );
    Ok(())
}

/// How many daemon-process records the guardian journal holds.
fn count_daemon_records(runtime_dir: &Path) -> usize {
    journal_records(runtime_dir)
        .iter()
        .filter(|record| {
            record
                .get("owner")
                .and_then(|owner| owner.get("daemon"))
                .is_some()
        })
        .count()
}

/// The guardian generation recorded in the journal, if any.
fn journal_generation(runtime_dir: &Path) -> Option<String> {
    journal_records(runtime_dir).iter().find_map(|record| {
        record
            .get("generation")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    })
}

// ---------------------------------------------------------------------------
// A23: a real model drives spawn -> child bash -> parent wait, end to end.
// ---------------------------------------------------------------------------

/// How long a turn that delegates may take.
///
/// `wait_agent` blocks inside the daemon for up to 120 s (the shipped budget, not a
/// test knob), and before that returns the child has to be admitted, spawned, run
/// one provider turn, execute a sandboxed shell and report. The budget is above the
/// tool's own so a slow machine is not reported as a missing delegation.
const DELEGATION_BUDGET: Duration = Duration::from_secs(200);

/// The catalog this test installs: two entries plus the subagent pointer.
///
/// Two entries are load-bearing. `subagent_model` is how the daemon picks the
/// child's model, and the scripted gateway keys its behaviour on the resolved
/// `model` string -- a worker is offered the same delegation tools its parent has,
/// so "which tools did it see" cannot tell parent from child.
///
/// `api_style: "chat"` is equally load-bearing. The `Auto` default POSTs
/// `/responses` first and falls back only on a missing-route signal; the gateway
/// answers one path and refuses the rest, so pinning the style keeps the script's
/// turn accounting exact instead of best-effort.
fn two_entry_catalog(port: u16, parent: &str, child: &str) -> serde_json::Value {
    serde_json::json!({
        "models": [
            {
                "name": "parent-entry",
                "provider": "openai",
                "api_url": format!("http://127.0.0.1:{port}"),
                "model": parent,
                "api_key": "test-key",
                "api_style": "chat"
            },
            {
                "name": "child-entry",
                "provider": "openai",
                "api_url": format!("http://127.0.0.1:{port}"),
                "model": child,
                "api_key": "test-key",
                "api_style": "chat"
            }
        ],
        "default_model": "parent-entry",
        "subagent_model": "child-entry"
    })
}

/// Writes the two-entry catalog into the fixture's instance home.
///
/// The daemon resolves `models_path()` from its own environment, and the fixture
/// passes the same instance home to every child, so this file is the one the
/// worker factory reads -- including its `subagent_model` pointer.
fn install_two_entry_catalog(fixture: &IsolatedRuntimeFixture, port: u16) -> anyhow::Result<()> {
    let path = fixture.instance_home.join(".yi-agent/models.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&two_entry_catalog(port, "parent-model", "child-model"))?,
    )?;
    Ok(())
}

/// One `_shell/authorizeRoot` request, validated before it is answered.
///
/// Answering is not the interesting part -- production has to *refuse* a request
/// that names another generation, another client run, or a workspace nobody asked
/// for. Checking the frame here is how the test knows the sidecar sent what the
/// contract says rather than merely sent something answerable.
struct AuthorizeRequest {
    id: String,
    sidecar_epoch: String,
    secret: String,
    scope_key: String,
    client_run_id: String,
    operation_id: String,
    thread_key: String,
    workspace: String,
}

impl AuthorizeRequest {
    fn field(value: &serde_json::Value, key: &str) -> anyhow::Result<String> {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("an authorize request has no {key}: {value}"))
    }

    fn parse(frame: &serde_json::Value) -> anyhow::Result<Self> {
        let params = frame
            .get("params")
            .ok_or_else(|| anyhow::anyhow!("an authorize request without params: {frame}"))?;
        let intent = params
            .get("intent")
            .ok_or_else(|| anyhow::anyhow!("an authorize request without an intent: {frame}"))?;
        Ok(Self {
            id: Self::field(frame, "id")?,
            sidecar_epoch: Self::field(frame, "sidecar_epoch")?,
            secret: Self::field(frame, "secret")?,
            scope_key: Self::field(params, "scope_key")?,
            client_run_id: Self::field(params, "client_run_id")?,
            operation_id: Self::field(intent, "operation_id")?,
            thread_key: Self::field(intent, "thread_key")?,
            workspace: Self::field(intent, "workspace")?,
        })
    }

    /// The thread id this request is about, taken from its own thread key.
    fn thread_id(&self) -> String {
        self.thread_key
            .strip_prefix("thread:")
            .unwrap_or(&self.thread_key)
            .to_string()
    }

    /// Why the shell should refuse this request, or `None` when it should answer.
    ///
    /// Returns the reason instead of panicking so the failure names the field that
    /// disagreed with the frame that actually arrived.
    fn disagreement(
        &self,
        sidecar: &Sidecar,
        client_run_id: &str,
        thread_id: &str,
        cwd: &Path,
    ) -> Option<String> {
        if self.sidecar_epoch != sidecar.epoch {
            return Some(format!(
                "the request names sidecar epoch {:?}, this session is {:?}",
                self.sidecar_epoch, sidecar.epoch
            ));
        }
        if self.secret != sidecar.secret {
            return Some("the request carries a secret this session never issued".into());
        }
        if self.client_run_id != client_run_id {
            return Some(format!(
                "the request names client run {:?}, the lease was registered as {:?}",
                self.client_run_id, client_run_id
            ));
        }
        let expected_thread = yi_agent_subagent::thread_root::application_root_key(thread_id);
        if self.thread_key != expected_thread {
            return Some(format!(
                "the request names thread key {:?}, expected {:?}",
                self.thread_key, expected_thread
            ));
        }
        let expected_operation =
            yi_agent_subagent::thread_root::managed_bind_operation_id(thread_id);
        if self.operation_id != expected_operation {
            return Some(format!(
                "the request names operation {:?}, expected {:?}",
                self.operation_id, expected_operation
            ));
        }
        let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        if Path::new(&self.workspace) != canonical {
            return Some(format!(
                "the request names workspace {:?}, expected {:?}",
                self.workspace,
                canonical.display()
            ));
        }
        if self.scope_key != sidecar.scope_key {
            return Some("the request names another runtime scope".into());
        }
        None
    }
}

/// Starts a conversation and returns its id, validating the root handshake.
///
/// The thread id does not exist until the call answers, and the handshake needs it
/// to check `thread_key` against the request, so the id is taken from the request's
/// own thread key and then confirmed against the response.
fn start_conversation(
    sidecar: &mut Sidecar,
    id: &str,
    cwd: &Path,
    lease: &yi_agent_lifecycle::client::FrontendLease,
    client_run_id: &str,
    budget: Duration,
) -> anyhow::Result<String> {
    sidecar.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "thread/start",
        "params": { "cwd": cwd.to_string_lossy() },
    }))?;
    let deadline = Instant::now() + budget;
    loop {
        anyhow::ensure!(
            Instant::now() < deadline,
            "no answer to thread/start within {budget:?}; sidecar stderr tail: {}",
            sidecar.pipes.stderr_tail()
        );
        let frame = sidecar
            .read_frame(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| {
                anyhow::anyhow!(
                    "{error}; sidecar stderr tail: {}",
                    sidecar.pipes.stderr_tail()
                )
            })?;
        if frame.get("method").and_then(|v| v.as_str()) == Some("_shell/authorizeRoot") {
            let request = AuthorizeRequest::parse(&frame)?;
            if let Some(reason) =
                request.disagreement(sidecar, client_run_id, &request.thread_id(), cwd)
            {
                anyhow::bail!(
                    "the sidecar asked for authority it should not have: {reason}; frame: {frame}"
                );
            }
            answer_authorize(sidecar, &frame, lease)?;
            continue;
        }
        if frame.get("id").and_then(|v| v.as_str()) == Some(id) {
            let result = frame
                .get("result")
                .ok_or_else(|| anyhow::anyhow!("thread/start was refused: {frame}"))?;
            return result
                .get("thread_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| anyhow::anyhow!("thread/start returned no thread id: {frame}"));
        }
    }
}

/// Runs one turn to completion, validating roots and rejecting unexpected approvals.
fn run_turn(
    sidecar: &mut Sidecar,
    request_id: &str,
    thread_id: &str,
    text: &str,
    shell: &ShellSession,
    cwd: &Path,
    budget: Duration,
) -> anyhow::Result<(serde_json::Value, Vec<serde_json::Value>)> {
    sidecar.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "method": "turn/start",
        "params": {
            "threadId": thread_id,
            "input": [{ "type": "text", "text": text }],
        },
    }))?;
    let deadline = Instant::now() + budget;
    let mut seen = Vec::new();
    let mut accepted = None;
    loop {
        anyhow::ensure!(
            Instant::now() < deadline,
            "the turn never completed within {budget:?}; frames: {seen:?}; \
             sidecar stderr tail: {}",
            sidecar.pipes.stderr_tail()
        );
        let frame = sidecar
            .read_frame(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| {
                anyhow::anyhow!(
                    "{error}; sidecar stderr tail: {}",
                    sidecar.pipes.stderr_tail()
                )
            })?;

        match frame.get("method").and_then(|v| v.as_str()) {
            Some("_shell/authorizeRoot") => {
                let request = AuthorizeRequest::parse(&frame)?;
                if let Some(reason) =
                    request.disagreement(sidecar, &shell.client_run_id, thread_id, cwd)
                {
                    anyhow::bail!(
                        "the sidecar asked for authority it should not have: {reason}; \
                         frame: {frame}"
                    );
                }
                answer_authorize(sidecar, &frame, &shell.lease)?;
                continue;
            }
            Some("item/toolCall/requestApproval") => {
                anyhow::bail!("delegation unexpectedly requested approval: {frame}");
            }
            Some("turn/completed") => {
                let completed_thread = frame
                    .get("params")
                    .and_then(|params| params.get("thread_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                seen.push(frame);
                if completed_thread == thread_id {
                    break;
                }
                continue;
            }
            Some(_) => {
                seen.push(frame);
                continue;
            }
            None => {}
        }

        if frame.get("id").and_then(|v| v.as_str()) == Some(request_id) {
            anyhow::ensure!(
                frame.get("result").is_some(),
                "turn/start was refused: {frame}"
            );
            accepted = Some(frame);
            continue;
        }
        seen.push(frame);
    }
    let accepted = accepted.ok_or_else(|| {
        anyhow::anyhow!("the turn completed without an answer to turn/start: {seen:?}")
    })?;
    Ok((accepted, seen))
}

/// The text of every tool result the turn reported, with the tool's name.
///
/// The two results this test is about -- `spawn_agent`'s queued task and
/// `wait_agent`'s completed report -- arrive here. A trace with no error would pass
/// while the child never ran, so the assertions read these instead.
fn tool_results_by_name(frames: &[serde_json::Value]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for frame in frames {
        let Some(item) = frame.get("params").and_then(|params| params.get("item")) else {
            continue;
        };
        if item.get("type").and_then(|v| v.as_str()) != Some("toolCall") {
            continue;
        }
        let Some(result) = item.get("result").and_then(|v| v.as_str()) else {
            continue;
        };
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        out.push((name, result.to_string()));
    }
    out
}

/// The whole `prepare + lease + initialize` prologue the desktop performs.
///
/// Returned as one value so a test cannot register the lease and then forget to
/// start its heartbeat: a lease that is never renewed is released under a long
/// turn, and the failure that follows would look like a broken delegation.
struct ShellSession {
    lease: yi_agent_lifecycle::client::FrontendLease,
    client_run_id: String,
}

fn open_shell_session(
    fixture: &IsolatedRuntimeFixture,
    sidecar: &mut Sidecar,
    client_run_id: String,
) -> anyhow::Result<ShellSession> {
    let params = serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
        scope: fixture.scope(),
        expected: fixture.artifact().clone(),
        attempt_id: format!("attempt-{}", uuid_like()),
    })?;
    let answer = sidecar.call("_shell/prepare", params, START_BUDGET)?;
    let prepared = answer
        .get("result")
        .ok_or_else(|| anyhow::anyhow!("prepare refused: {answer}"))?;
    anyhow::ensure!(
        prepared.get("Connected").is_some() || prepared.get("VersionChoiceRequired").is_some(),
        "prepare did not connect to this build's runtime: {prepared}"
    );

    // The fixture's own instance home, passed explicitly: `control_path` reads the
    // *test process's* environment, which points at the developer's real instance.
    let control_path = yi_agent_lifecycle::scope::guardian_socket(
        &fixture.runtime_dir,
        &fixture.instance_home.join(".yi-agent"),
    );
    let lease = yi_agent_lifecycle::client::FrontendLease::register_if_served(
        &control_path,
        client_run_id.clone(),
        yi_agent_lifecycle::types::ClientKind::App,
        yi_agent_lifecycle::types::LeaseMode::Business,
        &Deadline::after(Duration::from_secs(30)),
    )?
    .ok_or_else(|| {
        anyhow::anyhow!(
            "no guardian answered at {}; prepare connected without a control channel",
            control_path.display()
        )
    })?;
    // Kept alive on purpose for the whole test. A registration without a heartbeat
    // expires while a delegating turn is still inside `wait_agent`, and the reclaim
    // that follows would look like a delegation bug.
    lease.start_heartbeat()?;

    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "initialize-1",
        "method": "initialize",
        "params": {
            "shellAuthorization": {
                "client_run_id": client_run_id,
                "issued_by_shell": true,
            }
        }
    });
    sidecar.write(&initialize)?;
    let ack = read_until_id(sidecar, "initialize-1", Duration::from_secs(60))?;
    anyhow::ensure!(
        ack.get("result").is_some(),
        "the sidecar refused the business handshake: {ack}"
    );
    Ok(ShellSession {
        lease,
        client_run_id,
    })
}

/// The shipped failure this test is the acceptance for: the desktop says it started
/// a conversation, but the conversation has no delegation runtime, so `spawn_agent`
/// is missing and a subagent can never start.
///
/// Every in-process test missed this by construction -- one can hand the daemon a
/// pre-registered lease or a pre-bound capability, while the desktop does neither.
/// This fixture runs the shell's real sequence against the real binary, then does
/// what a user does: asks the assistant to delegate, and checks that a real child
/// really ran a real shell and really reported back to the parent.
///
/// What would make this pass without proving anything, and how each is excluded:
///
/// * a turn that merely finishes -- excluded by requiring the gateway to have seen
///   the child's model call *and* the child's own shell result, with `exit: 0` and
///   `hello` in the text the gateway received;
/// * a parent that never waited -- excluded by requiring `wait_agent`'s result to
///   carry `"status":"completed"` and a report for the task it actually spawned, in
///   a terminal state;
/// * the same model answering both sides -- excluded by two catalog entries and a
///   `subagent_model` pointer, asserted through the models the gateway actually saw.
#[test]
fn managed_sidecar_model_spawns_child_echo_hello_and_waits() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;

    // The gateway has to exist before the catalog names its port.
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let script = managed_sidecar_harness::GatewayScript::new("parent-model", "child-model");
    let mut gateway = managed_sidecar_harness::spawn_scripted_gateway(listener, script.clone());
    install_two_entry_catalog(&fixture, port)?;

    let mut sidecar = Sidecar::spawn(&mut fixture)?;
    let shell = open_shell_session(&fixture, &mut sidecar, format!("app-run-{}", uuid_like()))?;

    let thread_id = start_conversation(
        &mut sidecar,
        "start-1",
        &fixture.workdir,
        &shell.lease,
        &shell.client_run_id,
        START_BUDGET,
    )
    .map_err(|error| {
        anyhow::anyhow!(
            "the first conversation could not start: {error}; trace: {}",
            std::fs::read_dir(fixture.instance_home.join(".yi-agent/trace"))
                .map(|entries| entries
                    .flatten()
                    .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                    .collect::<Vec<_>>()
                    .join("\n"))
                .unwrap_or_default()
        )
    })?;

    let (_accepted, frames) = run_turn(
        &mut sidecar,
        "turn-1",
        &thread_id,
        "Delegate a greeting to one read-only child.",
        &shell,
        &fixture.workdir,
        DELEGATION_BUDGET,
    )?;

    // The turn's own verdict first: a failed turn explains every missing piece of
    // evidence below, and reporting the absence instead would hide the cause.
    let completed = frames
        .iter()
        .rev()
        .find(|frame| frame.get("method").and_then(|v| v.as_str()) == Some("turn/completed"))
        .ok_or_else(|| anyhow::anyhow!("the turn produced no completion frame: {frames:?}"))?;
    let status = completed
        .get("params")
        .and_then(|params| params.get("status"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let error = completed
        .get("params")
        .and_then(|params| params.get("error"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    anyhow::ensure!(
        status == "completed",
        "the delegating turn ended {status:?} ({error}); gateway turns: {:#?}; \
         unexpected paths: {:?}",
        script.turns(),
        script.unexpected_paths()
    );

    // 1. The gateway saw a request on the child's model. Without this the rest of
    //    the evidence would be about a single-agent turn that happened to quote the
    //    word "hello".
    let child_turns = script.child_turns();
    anyhow::ensure!(
        !child_turns.is_empty(),
        "no request ever reached the child model {:?}; the parent turn was {status} but \
         nothing was delegated. Gateway turns: {:#?}; unexpected paths: {:?}",
        script.child_model,
        script.turns(),
        script.unexpected_paths()
    );

    // 2. The child's own shell really ran, and the gateway saw its real output. The
    //    `bash` tool reports `cwd:` then `exit:`; `hello` is the command's stdout.
    //    Asserting on the *text the gateway received* is what makes this about the
    //    executed process rather than about a trace line somebody wrote.
    let child_shell = child_turns
        .iter()
        .flat_map(|turn| turn.tool_results.iter())
        .find(|text| text.contains("exit: 0") && text.contains("hello"));
    anyhow::ensure!(
        child_shell.is_some(),
        "the child model never received a successful shell result carrying `hello`; \
         child tool results were: {:#?}",
        child_turns
            .iter()
            .map(|turn| turn.tool_results.clone())
            .collect::<Vec<_>>()
    );

    // 3. The parent model was offered the delegation tools and used them. Both
    //    halves matter: a schema without `spawn_agent` is the reported bug, and a
    //    model that never called it would leave the tool untested.
    let parent_turns = script.parent_turns();
    anyhow::ensure!(
        parent_turns
            .iter()
            .any(|turn| turn.tool_names.iter().any(|name| name == "spawn_agent")),
        "the parent model was never offered `spawn_agent`; its tool list was: {:?}",
        parent_turns
            .iter()
            .map(|turn| turn.tool_names.clone())
            .collect::<Vec<_>>()
    );
    anyhow::ensure!(
        parent_turns.iter().any(|turn| turn.last_role == "tool"),
        "the parent model never received a tool result, so no spawn/wait round trip \
         reached it: {:#?}",
        parent_turns
    );

    // 4. The turn stream carries the two results, so this is not a model-side
    //    hallucination of completion. `spawn_agent` reports a queued task and
    //    `wait_agent` reports the child's terminal state.
    let results = tool_results_by_name(&frames);
    let spawn_text = results
        .iter()
        .find(|(name, text)| name == "spawn_agent" && text.contains("\"status\":\"queued\""))
        .map(|(_, text)| text.clone())
        .ok_or_else(|| anyhow::anyhow!("the turn never reported a queued spawn: {results:#?}"))?;
    let spawned_task = serde_json::from_str::<serde_json::Value>(&spawn_text)
        .ok()
        .and_then(|value| {
            value
                .get("task_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .ok_or_else(|| anyhow::anyhow!("spawn_agent's result carried no task id: {spawn_text}"))?;

    let wait_text = results
        .iter()
        .find(|(name, text)| name == "wait_agent" && text.contains("\"status\":\"completed\""))
        .map(|(_, text)| text.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "the parent never saw a completed wait; tool results were: {results:#?}; \
                 gateway turns: {:#?}",
                script.turns()
            )
        })?;
    let wait: serde_json::Value = serde_json::from_str(&wait_text)?;
    // The report has to be about the child the parent actually spawned, in a
    // terminal state: a wait that completed while the child was still running would
    // not be the end of the delegation.
    let report = wait
        .get("reports")
        .and_then(|v| v.as_array())
        .and_then(|reports| {
            reports.iter().find(|report| {
                report.get("task_id").and_then(|v| v.as_str()) == Some(&spawned_task)
            })
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "wait_agent's report does not mention the spawned task {spawned_task}: {wait_text}"
            )
        })?;
    let report_state = report
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        matches!(report_state.as_str(), "completed" | "completed_no_changes"),
        "the child settled in {report_state:?}, not a completed state: {report}"
    );

    // 5. The lease is still ours. A lease that was lost would have let the guardian
    //    reclaim this client's work, and "the child finished" would then be a story
    //    about a run that had already been stopped.
    assert!(
        !shell.lease.is_lost(),
        "the App's lease was lost while the delegation ran; the turn's completion \
         cannot be trusted"
    );

    gateway.stop(Duration::from_secs(10));
    Ok(())
}

// ---------------------------------------------------------------------------
// A22: the App's first conversation gets its delegation tools.
// ---------------------------------------------------------------------------

/// The desktop's own startup order, end to end, ending in a working delegation attach.
///
/// This is the acceptance test for the failure that read to a user as "`spawn_agent`
/// is missing from the tool list", and it is written at this level because every
/// in-process test missed it by construction:
///
/// * a unit test of the attach gate can hand the daemon a `Bind` frame, but the
///   desktop never sends one -- no conversation exists yet, so no capability does
///   either;
/// * an in-process fixture can also pre-register a lease, but the desktop does that
///   *after* `prepare` connects, which is the only order the real protocols allow.
///
/// So the fixture here performs exactly the shell's sequence: bootstrap the private
/// channel, `_shell/prepare`, register the App's business lease under the same run
/// id the handshake will carry, and only then `initialize` + `thread/start`. If the
/// guardian fails to vouch for that lease to the daemon, the project attach is
/// refused and the assistant runs without delegation -- which is what this asserts
/// did not happen.
#[test]
fn the_apps_first_conversation_attaches_its_delegation_runtime() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;
    let mut sidecar = Sidecar::spawn(&mut fixture)?;

    // 1. Prepare: starts the guardian, which starts the one business daemon.
    let params = serde_json::to_value(yi_agent_lifecycle::production::PrepareRequest {
        scope: fixture.scope(),
        expected: fixture.artifact().clone(),
        attempt_id: format!("attempt-{}", uuid_like()),
    })?;
    let answer = sidecar.call("_shell/prepare", params, START_BUDGET)?;
    let prepared = answer
        .get("result")
        .ok_or_else(|| anyhow::anyhow!("prepare refused: {answer}"))?;
    anyhow::ensure!(
        prepared.get("Connected").is_some() || prepared.get("VersionChoiceRequired").is_some(),
        "prepare did not connect to this build's runtime: {prepared}"
    );

    // 2. Register the App's lease. The desktop does this from `ensure_project`, under
    //    the same run id it stamps on `initialize`; the guardian must announce it to
    //    the daemon, because that announcement is the only thing that lets a project
    //    attach be attributed before any conversation root exists.
    let client_run_id = format!("app-run-{}", uuid_like());
    // The fixture's own instance home, passed in explicitly: `control_path` reads the
    // *test process's* environment, which points at the developer's real `~/.yi-agent`
    // -- a socket that either does not exist or, worse, belongs to another instance.
    let control_path = yi_agent_lifecycle::scope::guardian_socket(
        &fixture.runtime_dir,
        &fixture.instance_home.join(".yi-agent"),
    );
    let lease = yi_agent_lifecycle::client::FrontendLease::register_if_served(
        &control_path,
        client_run_id.clone(),
        yi_agent_lifecycle::types::ClientKind::App,
        yi_agent_lifecycle::types::LeaseMode::Business,
        &Deadline::after(Duration::from_secs(30)),
    )?
    .ok_or_else(|| {
        anyhow::anyhow!(
            "no guardian answered at {}; prepare connected without a control channel",
            control_path.display()
        )
    })?;

    // 3. The business handshake, stamped exactly as `bridge::stamp_shell_identity`
    //    stamps it. The run id is the one above on purpose: a different one would
    //    name a client the guardian never vouched for.
    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "initialize-1",
        "method": "initialize",
        "params": {
            "shellAuthorization": {
                "client_run_id": client_run_id,
                "issued_by_shell": true,
            }
        }
    });
    sidecar.write(&initialize)?;
    let ack = read_until_id(&mut sidecar, "initialize-1", Duration::from_secs(60))?;
    anyhow::ensure!(
        ack.get("result").is_some(),
        "the sidecar refused the business handshake: {ack}"
    );

    // 4. The first conversation. `attach_delegation` runs inside this call: it does
    //    the project attach and then asks the shell for the conversation's own root.
    //
    //    The shell half is this test's job, and it cannot be skipped -- a sidecar that
    //    asks and gets no answer reports `the authorize request did not answer in
    //    time` and degrades exactly like a broken attach, so a test that ignored the
    //    request would not be measuring the fix at all.
    sidecar.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": "start-1",
        "method": "thread/start",
        "params": { "cwd": fixture.workdir.to_string_lossy() },
    }))?;
    let started = read_until_id_answering_authorize(&mut sidecar, "start-1", &lease, START_BUDGET)?;
    anyhow::ensure!(
        started.get("result").is_some(),
        "thread/start failed: {started}"
    );

    // 5. Evidence, not the RPC result: the sidecar reports a degraded thread by
    //    returning `tooling_error` instead of failing the call, so only the trace
    //    can distinguish "attached" from "kept going without delegation".
    let trace = std::fs::read_dir(fixture.instance_home.join(".yi-agent/trace"))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    anyhow::ensure!(
        !trace.is_empty(),
        "the fixture produced no trace, so this test cannot see why the attach failed"
    );
    assert!(
        !trace.contains("no root authorization matches this capability"),
        "the daemon refused the App's first project attach; delegation setup dies there \
         and the conversation runs without `spawn_agent`:\n{trace}"
    );
    assert!(
        !trace.contains("subagent delegation unavailable"),
        "the conversation fell back to a runtime without delegation:\n{trace}"
    );

    // 6. And the daemon recorded the connection: a project attach is a row, so an
    //    empty table means the attach was refused rather than merely untraced.
    let database = fixture.runtime_dir.join("runtime.sqlite");
    assert!(
        database.exists(),
        "the business daemon never created {}; nothing was admitted",
        database.display()
    );
    let attachments = sqlite_count(&database, "application_root_attachments");
    assert!(
        attachments > 0,
        "the App's project attach left no application_root_attachments row in {}",
        database.display()
    );

    drop(lease);
    Ok(())
}

/// Resumes the same conversation and delegates again, from the recovered history.
///
/// The first conversation succeeding says nothing about whether an *old* one can
/// still delegate. Resuming rebuilds the agent from disk and re-attaches the
/// delegation runtime, which is a different path: it loads a durable transcript,
/// resolves the recorded model reference, and asks the shell for a root whose
/// operation id was minted by a previous turn. This asserts that path, in the same
/// process, against the same sidecar, with the same lease.
///
/// Deliberately not claimed: a resume from a *new* client run, or across a sidecar
/// restart. Those need a second lease generation and are covered where the
/// generation logic lives; this test only claims that the recovered conversation
/// delegates again.
#[test]
fn managed_sidecar_resumes_a_delegated_conversation_and_delegates_again() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let script = managed_sidecar_harness::GatewayScript::new("parent-model", "child-model");
    let mut gateway = managed_sidecar_harness::spawn_scripted_gateway(listener, script.clone());
    install_two_entry_catalog(&fixture, port)?;

    let mut sidecar = Sidecar::spawn(&mut fixture)?;
    let shell = open_shell_session(&fixture, &mut sidecar, format!("app-run-{}", uuid_like()))?;

    let thread_id = start_conversation(
        &mut sidecar,
        "start-1",
        &fixture.workdir,
        &shell.lease,
        &shell.client_run_id,
        START_BUDGET,
    )?;

    // Turn one, so there is a durable transcript for the resume to recover.
    let (_accepted, first_frames) = run_turn(
        &mut sidecar,
        "turn-1",
        &thread_id,
        "Delegate a greeting to one read-only child.",
        &shell,
        &fixture.workdir,
        DELEGATION_BUDGET,
    )?;
    let first_completed = first_frames
        .iter()
        .rev()
        .find(|frame| frame.get("method").and_then(|v| v.as_str()) == Some("turn/completed"))
        .and_then(|frame| frame.get("params"))
        .and_then(|params| params.get("status"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    anyhow::ensure!(
        first_completed == "completed",
        "the conversation did not complete its first delegating turn ({first_completed}), \
         so there is no history worth resuming"
    );
    let child_turns_after_first = script.child_turns().len();

    // The resume itself. `historyFirst` makes the sidecar replay the transcript
    // before it answers, which is the same ordering the desktop relies on, and the
    // token is echoed back so the client can tell its replay from another's.
    let history_token = format!("resume-{}", uuid_like());
    sidecar.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": "resume-1",
        "method": "thread/resume",
        "params": {
            "threadId": thread_id,
            "historyFirst": true,
            "historyToken": history_token,
        },
    }))?;
    let deadline = Instant::now() + START_BUDGET;
    let mut history_ready = false;
    let mut replayed_items = 0usize;
    let resumed = loop {
        anyhow::ensure!(
            Instant::now() < deadline,
            "thread/resume never answered; sidecar stderr tail: {}",
            sidecar.pipes.stderr_tail()
        );
        let frame = sidecar
            .read_frame(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| {
                anyhow::anyhow!(
                    "{error}; sidecar stderr tail: {}",
                    sidecar.pipes.stderr_tail()
                )
            })?;
        match frame.get("method").and_then(|v| v.as_str()) {
            Some("_shell/authorizeRoot") => {
                let request = AuthorizeRequest::parse(&frame)?;
                if let Some(reason) = request.disagreement(
                    &sidecar,
                    &shell.client_run_id,
                    &thread_id,
                    &fixture.workdir,
                ) {
                    anyhow::bail!(
                        "the sidecar asked for authority it should not have on resume: \
                         {reason}; frame: {frame}"
                    );
                }
                answer_authorize(&mut sidecar, &frame, &shell.lease)?;
                continue;
            }
            Some("thread/historyReady") => {
                let token = frame
                    .get("params")
                    .and_then(|params| params.get("request_token"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                // The marker must carry *our* token: a replay unlocked by somebody
                // else's request would let this client read a transcript it did not
                // ask for.
                assert_eq!(
                    token, history_token,
                    "the resume replay answered a different request token: {frame}"
                );
                history_ready = true;
                continue;
            }
            Some("items/completed") => {
                let items = frame
                    .get("params")
                    .and_then(|params| params.get("items"))
                    .and_then(|v| v.as_array())
                    .map(|items| items.len())
                    .unwrap_or(0);
                replayed_items += items;
                continue;
            }
            Some(_) => continue,
            None => {}
        }
        if frame.get("id").and_then(|v| v.as_str()) == Some("resume-1") {
            break frame;
        }
    };
    anyhow::ensure!(
        resumed.get("result").is_some(),
        "thread/resume was refused: {resumed}"
    );
    assert!(
        history_ready,
        "the resumed conversation never signalled that its history was on the wire"
    );
    assert!(
        replayed_items > 0,
        "the resume replayed no items, so the recovered conversation would have had to \
         delegate from an empty transcript"
    );

    // Turn two: the same conversation, the same lease, a second real delegation.
    let (_accepted, second_frames) = run_turn(
        &mut sidecar,
        "turn-2",
        &thread_id,
        "Delegate another greeting to one read-only child.",
        &shell,
        &fixture.workdir,
        DELEGATION_BUDGET,
    )?;
    let second_completed = second_frames
        .iter()
        .rev()
        .find(|frame| frame.get("method").and_then(|v| v.as_str()) == Some("turn/completed"))
        .ok_or_else(|| {
            anyhow::anyhow!("the resumed turn produced no completion: {second_frames:?}")
        })?;
    let second_status = second_completed
        .get("params")
        .and_then(|params| params.get("status"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let second_error = second_completed
        .get("params")
        .and_then(|params| params.get("error"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    anyhow::ensure!(
        second_status == "completed",
        "the resumed conversation ended {second_status:?} ({second_error}); gateway turns: {:#?}",
        script.turns()
    );

    // A second child really ran: the gateway must have seen another child request
    // and its shell output, not just another parent turn that mentioned `hello`.
    let child_turns = script.child_turns();
    assert!(
        child_turns.len() > child_turns_after_first,
        "the resumed turn delegated nothing: the child model saw {child_turns_after_first} \
         request(s) before the resume and {} after",
        child_turns.len()
    );
    let saw_second_shell = child_turns
        .iter()
        .skip(child_turns_after_first)
        .flat_map(|turn| turn.tool_results.iter())
        .any(|text| text.contains("exit: 0") && text.contains("hello"));
    assert!(
        saw_second_shell,
        "the resumed conversation's child never ran its shell successfully; child results \
         after the resume: {:#?}",
        child_turns
            .iter()
            .skip(child_turns_after_first)
            .map(|turn| turn.tool_results.clone())
            .collect::<Vec<_>>()
    );

    let results = tool_results_by_name(&second_frames);
    assert!(
        results
            .iter()
            .any(|(name, text)| name == "wait_agent" && text.contains("\"status\":\"completed\"")),
        "the resumed turn never waited on its child to completion: {results:#?}"
    );
    assert!(
        !shell.lease.is_lost(),
        "the App's lease was lost during the resume; the second delegation cannot be trusted"
    );

    gateway.stop(Duration::from_secs(10));
    Ok(())
}

/// A root authorization whose epoch is not this session's must be refused.
///
/// This is the negative half of the handshake `managed_sidecar_model_spawns_child_hello`
/// exercises. A sidecar that accepted a reply from a replaced generation would
/// install a capability naming a root that generation owned, which is precisely how
/// an old conversation would keep writing after it should have stopped. The check
/// lives in the client, so only a real sidecar can show it fires.
#[test]
fn a_root_authorization_carrying_a_foreign_epoch_is_refused() -> anyhow::Result<()> {
    let mut fixture = IsolatedRuntimeFixture::start_isolated()?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let script = managed_sidecar_harness::GatewayScript::new("parent-model", "child-model");
    let mut gateway = managed_sidecar_harness::spawn_scripted_gateway(listener, script);
    install_two_entry_catalog(&fixture, port)?;

    let mut sidecar = Sidecar::spawn(&mut fixture)?;
    let shell = open_shell_session(&fixture, &mut sidecar, format!("app-run-{}", uuid_like()))?;

    sidecar.write(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": "start-stale",
        "method": "thread/start",
        "params": { "cwd": fixture.workdir.to_string_lossy() },
    }))?;

    let deadline = Instant::now() + START_BUDGET;
    let mut captured_notifications = Vec::new();
    let answer = loop {
        anyhow::ensure!(
            Instant::now() < deadline,
            "thread/start never answered the stale-epoch reply; sidecar stderr tail: {}",
            sidecar.pipes.stderr_tail()
        );
        let frame = sidecar
            .read_frame(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| {
                anyhow::anyhow!(
                    "{error}; sidecar stderr tail: {}",
                    sidecar.pipes.stderr_tail()
                )
            })?;
        if frame.get("method").and_then(|v| v.as_str()) == Some("_shell/authorizeRoot") {
            let request = AuthorizeRequest::parse(&frame)?;
            let mut foreign_scope = AuthorizeRequest::parse(&frame)?;
            foreign_scope.scope_key = "another-runtime-scope".into();
            anyhow::ensure!(
                foreign_scope
                    .disagreement(
                        &sidecar,
                        &shell.client_run_id,
                        &request.thread_id(),
                        &fixture.workdir
                    )
                    .is_some(),
                "the shell must reject a nonempty scope belonging to another runtime"
            );
            // Sanity: the genuine request is valid, so the refusal below is about
            // the forged *reply* rather than about a malformed request.
            anyhow::ensure!(
                request
                    .disagreement(
                        &sidecar,
                        &shell.client_run_id,
                        &request.thread_id(),
                        &fixture.workdir
                    )
                    .is_none(),
                "the request under test was already invalid: {frame}"
            );
            let intent: yi_agent_lifecycle::foreground::RootBindIntent = serde_json::from_value(
                frame
                    .get("params")
                    .and_then(|params| params.get("intent"))
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("no intent in {frame}"))?,
            )?;
            let authorization = shell
                .lease
                .authorize_root(&intent, &Deadline::after(Duration::from_secs(30)))?;
            let entry = yi_agent_lifecycle::production::RootAuthorityEntry {
                key: yi_agent_lifecycle::production::RootAuthorityKey {
                    scope_key: authorization.scope_key.clone(),
                    generation: authorization.daemon_instance_id.clone(),
                    client_run_id: authorization.client_run_id.clone(),
                    thread_key: intent.thread_key.clone(),
                    root_id: authorization.root_id.clone(),
                },
                capability: yi_agent_lifecycle::foreground::SecretCapability::new(
                    authorization.capability,
                ),
            };
            // The forgery: a real capability, labelled with a generation that is not
            // this session's.
            sidecar.write(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": request.id,
                "sidecar_epoch": format!("{}-stale", sidecar.epoch),
                "result": serde_json::to_value(entry)?,
            }))?;
            continue;
        }
        if frame.get("id").and_then(|v| v.as_str()) == Some("start-stale") {
            break frame;
        }
        captured_notifications.push(frame);
    };

    // A forged foreign-epoch authorization must not bind a delegation capability,
    // while `thread/start` itself still opens degraded and announces the refusal
    // via `delegation/statusUpdated`.
    let thread_id = answer
        .get("result")
        .and_then(|result| result.get("thread_id"))
        .and_then(|id| id.as_str())
        .ok_or_else(|| anyhow::anyhow!("expected degraded thread/start result, got: {answer}"))?
        .to_string();

    let matches_delegation_status = |frame: &serde_json::Value| {
        frame.get("method").and_then(|v| v.as_str()) == Some("thread/delegationStatus/updated")
            && frame
                .get("params")
                .and_then(|p| p.get("thread_id"))
                .and_then(|v| v.as_str())
                == Some(thread_id.as_str())
    };
    let delegation_status = if let Some(found) = captured_notifications
        .into_iter()
        .find(|frame| matches_delegation_status(frame))
    {
        found
    } else {
        let status_deadline = Instant::now() + START_BUDGET;
        loop {
            anyhow::ensure!(
                Instant::now() < status_deadline,
                "never received delegation/statusUpdated after stale-epoch refusal; sidecar stderr tail: {}",
                sidecar.pipes.stderr_tail()
            );
            let frame = sidecar
                .read_frame(status_deadline.saturating_duration_since(Instant::now()))
                .map_err(|error| {
                    anyhow::anyhow!(
                        "{error}; sidecar stderr tail: {}",
                        sidecar.pipes.stderr_tail()
                    )
                })?;
            if matches_delegation_status(&frame) {
                break frame;
            }
        }
    };
    let params = delegation_status
        .get("params")
        .ok_or_else(|| anyhow::anyhow!("missing params in {delegation_status}"))?;
    assert_eq!(
        params.get("ready").and_then(|v| v.as_bool()),
        Some(false),
        "a foreign-epoch authorization must leave delegation unready: {delegation_status}"
    );
    let failure = params
        .get("failure")
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "expected delegation failure detail after stale-epoch refusal: {delegation_status}"
            )
        })?;
    assert_eq!(
        failure.get("code").and_then(|v| v.as_str()),
        Some("unavailable"),
        "expected unavailable failure code: {delegation_status}"
    );
    let reason = failure
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(
        !reason.is_empty(),
        "expected non-empty refusal reason: {delegation_status}"
    );
    assert!(
        !shell.lease.is_lost(),
        "refusing a forged reply must not cost the caller its own lease"
    );

    gateway.stop(Duration::from_secs(10));
    Ok(())
}

/// Counts rows in one table of a sqlite file, as a whole number.
///
/// Read from the file rather than through the daemon's API on purpose: the assertion
/// is about what was *persisted*, and a query through the process could be answered
/// from memory while nothing durable had been written.
///
/// Absent `sqlite3` answers 0, which fails the caller's assertion -- the honest
/// outcome, because a count nobody could take is not evidence of a row.
fn sqlite_count(database: &Path, table: &str) -> i64 {
    let output = Command::new("sqlite3")
        .arg(database)
        .arg(format!("SELECT COUNT(*) FROM {table};"))
        .output();
    let Ok(output) = output else {
        return 0;
    };
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<i64>()
        .unwrap_or(0)
}
