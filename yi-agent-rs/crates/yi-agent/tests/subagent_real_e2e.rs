//! Ignored smoke coverage for real-provider subagent configuration.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use yi_agent_store::ipc::{IpcRequest, IpcResponse, send_request};

use common::{RealLlmTestConfig, resolve_real_llm_test_config, yi_agent_bin};

struct RealRuntimeFixture {
    fixture_root: tempfile::TempDir,
    repository: PathBuf,
    runtime_dir: PathBuf,
    /// Where the daemon actually bound: `<instance_home>/sockets/<hash>/runtime.sock`.
    /// Carrying it here keeps every caller off the old `<runtime_dir>/runtime.sock`.
    socket: PathBuf,
    daemon: Child,
}

impl Drop for RealRuntimeFixture {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn start_real_runtime_fixture(config: Option<&RealLlmTestConfig>) -> RealRuntimeFixture {
    let fixture_root = tempfile::Builder::new()
        .prefix("sre")
        .tempdir_in("/private/tmp")
        .expect("fixture tempdir");
    let repository = fixture_root.path().join("repository");
    std::fs::create_dir(&repository).expect("create fixture repository directory");
    initialize_repository(&repository);
    let runtime_dir = fixture_root.path().join("runtime");
    let mut command = Command::new(yi_agent_bin());
    command.arg("--workdir").arg(&repository);
    if let Some(config) = config {
        config.apply_to_command(&mut command);
    } else {
        // `--model` is not optional once the instance home is isolated: with no
        // catalog to fall back on, an empty model name stops the daemon at
        // *模型未配置* before it binds.
        command
            .arg("--provider")
            .arg("anthropic")
            .arg("--api-url")
            .arg("http://127.0.0.1:9")
            .arg("--api-key")
            .arg("test-only-runtime-key")
            .arg("--model")
            .arg("fixture-model");
    }
    // Its own instance home, so this fixture never touches the developer's
    // `~/.yi-agent`: with the socket under `<instance_home>/sockets/`, an inherited
    // home would put a test socket in a real installation.
    let instance_home = fixture_root.path().join("instance/.yi-agent");
    std::fs::create_dir_all(&instance_home).expect("create fixture instance home");
    // An isolated instance home starts empty, and an empty catalog sends the daemon
    // down the interactive onboarding path (*模型未配置*) before it ever binds. Write
    // the catalog that prompt would have produced: nothing listens at `api_url` on
    // purpose, these tests need a live runtime, not an answer.
    std::fs::write(
        instance_home.join("models.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "models": [{
                "name": "fixture",
                "provider": "openai",
                "api_url": "http://127.0.0.1:9",
                "model": "gpt-4o",
                "api_key": "test-key"
            }],
            "default_model": "fixture"
        }))
        .expect("serialise fixture catalog"),
    )
    .expect("write fixture catalog");
    std::fs::write(
        instance_home.join("preferences.json"),
        br#"{"onboarding_dismissed":true}"#,
    )
    .expect("write fixture preferences");
    let daemon = command
        .arg("daemon")
        .arg("serve")
        .env("YI_AGENT_RUNTIME_DIR", &runtime_dir)
        .env("YI_AGENT_HOME", &instance_home)
        .spawn()
        .expect("start isolated runtime daemon");
    let socket = yi_agent_lifecycle::scope::daemon_socket(&runtime_dir, &instance_home);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(
            send_request(&socket, IpcRequest::Status),
            Ok(IpcResponse::Status { .. })
        ) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "isolated runtime daemon did not become ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    RealRuntimeFixture {
        fixture_root,
        repository,
        runtime_dir,
        socket,
        daemon,
    }
}

fn git(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repository)
        .args(arguments)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("git stdout is UTF-8")
}

/// Runs git for predicates such as `merge-base --is-ancestor`, which signal a
/// false answer with a non-zero exit status rather than an error.
fn git_exit_status(repository: &Path, arguments: &[&str]) -> bool {
    Command::new("git")
        .current_dir(repository)
        .args(arguments)
        .output()
        .expect("run git")
        .status
        .success()
}

fn initialize_repository(repository: &Path) {
    std::fs::write(repository.join("README.md"), "real subagent fixture\n")
        .expect("write baseline README");
    std::fs::write(repository.join(".gitignore"), ".worktrees/\n")
        .expect("ignore fixture child worktrees");
    git(repository, &["init"]);
    git(repository, &["config", "user.name", "Yi"]);
    git(repository, &["config", "user.email", "yi@example.test"]);
    git(repository, &["add", "README.md", ".gitignore"]);
    git(
        repository,
        &[
            "-c",
            "user.name=Yi",
            "-c",
            "user.email=yi@example.test",
            "commit",
            "-m",
            "baseline",
        ],
    );
}

fn temporary_repository() -> tempfile::TempDir {
    let repository = tempfile::Builder::new()
        .prefix("srr")
        .tempdir_in("/private/tmp")
        .expect("tempdir");
    initialize_repository(repository.path());
    repository
}

struct RealAgentRun {
    child: Option<Child>,
}

impl RealAgentRun {
    fn wait(mut self) -> Output {
        self.child
            .take()
            .expect("real subagent process remains available")
            .wait_with_output()
            .expect("collect real subagent output")
    }
}

fn start_real_subagent(
    config: &RealLlmTestConfig,
    fixture: &RealRuntimeFixture,
    prompt: &str,
) -> RealAgentRun {
    let mut command = Command::new(yi_agent_bin());
    command
        .arg("--workdir")
        .arg(&fixture.repository)
        .arg("run")
        .arg("--subagents")
        .arg(prompt)
        .env("YI_AGENT_RUNTIME_DIR", &fixture.runtime_dir);
    config.apply_to_command(&mut command);
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map(|child| RealAgentRun { child: Some(child) })
        .expect("start real subagent")
}

fn task_snapshot(socket: &Path) -> String {
    let IpcResponse::TaskSummaries { tasks } = send_request(
        socket,
        IpcRequest::ListTaskSummaries {
            session_id: None,
            active_only: false,
            thread_id: None,
        },
    )
    .expect("list runtime task summaries") else {
        return "unexpected task-summary response".into();
    };
    tasks
        .into_iter()
        .map(|task| {
            let detail = match send_request(
                socket,
                IpcRequest::InspectTask {
                    task_id: task.task_id.clone(),
                },
            ) {
                Ok(IpcResponse::TaskDetail(detail)) => detail,
                Ok(other) => {
                    return format!("{}: unexpected detail response {other:?}", task.task_id);
                }
                Err(error) => return format!("{}: detail request failed: {error}", task.task_id),
            };
            let events = match send_request(
                socket,
                IpcRequest::ReadTaskEvents {
                    task_id: task.task_id.clone(),
                    after_event_id: None,
                },
            ) {
                Ok(IpcResponse::TaskEvents { events }) => events
                    .into_iter()
                    .map(|event| {
                        format!("{}:{}:{}", event.event_id, event.kind, event.payload_json)
                    })
                    .collect::<Vec<_>>()
                    .join(" | "),
                Ok(other) => format!("unexpected events response {other:?}"),
                Err(error) => format!("events request failed: {error}"),
            };
            format!(
                "task={} root={} state={} terminal={:?} events=[{}]",
                task.task_id, task.is_root, detail.state, detail.terminal_json, events
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn await_direct_child(socket: &Path, run: &mut RealAgentRun) -> String {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if let Some(status) = run
            .child
            .as_mut()
            .expect("real root process remains available")
            .try_wait()
            .expect("poll real root process")
        {
            let output = run
                .child
                .take()
                .expect("take exited real root process")
                .wait_with_output()
                .expect("collect exited real root output");
            panic!(
                "real root exited before spawning a child with {status}; stdout: {}; stderr: {}; runtime snapshot:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                task_snapshot(socket),
            );
        }
        let response = send_request(
            socket,
            IpcRequest::ListTaskSummaries {
                session_id: None,
                active_only: false,
                thread_id: None,
            },
        )
        .expect("list runtime tasks");
        if let IpcResponse::TaskSummaries { tasks } = response {
            // The root's DIRECT child is the delegated child. A misbehaving
            // root can also spawn a grandchild, so select by depth rather than
            // by counting non-root tasks.
            for task in tasks.into_iter().filter(|task| !task.is_root) {
                let Ok(IpcResponse::TaskDetail(detail)) = send_request(
                    socket,
                    IpcRequest::InspectTask {
                        task_id: task.task_id.clone(),
                    },
                ) else {
                    continue;
                };
                if detail.depth == 1 {
                    return task.task_id;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the root's direct child; runtime snapshot:\n{}",
            task_snapshot(socket)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn await_child_completion(
    socket: &Path,
    repository: &Path,
    task_id: &str,
) -> yi_agent_store::ipc::IpcTaskDetail {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let IpcResponse::TaskDetail(detail) = send_request(
            socket,
            IpcRequest::InspectTask {
                task_id: task_id.into(),
            },
        )
        .expect("inspect child task") else {
            panic!("expected child task detail");
        };
        if detail.state == "completed" {
            return detail;
        }
        if matches!(
            detail.state.as_str(),
            "failed" | "completed_no_changes" | "cancelled"
        ) {
            let repository_status = git(repository, &["status", "--porcelain"]);
            let repository_log = git(repository, &["log", "-1", "--format=%B"]);
            let events = match send_request(
                socket,
                IpcRequest::ReadTaskEvents {
                    task_id: task_id.into(),
                    after_event_id: None,
                },
            ) {
                Ok(IpcResponse::TaskEvents { events }) => format!("{events:?}"),
                Ok(other) => format!("unexpected event response: {other:?}"),
                Err(error) => format!("event read failed: {error}"),
            };
            panic!(
                "child task terminated before delivery in state {}; terminal: {}; repository status: {repository_status:?}; repository log: {repository_log:?}; events: {events}",
                detail.state,
                detail
                    .terminal_json
                    .as_deref()
                    .unwrap_or("no terminal evidence recorded"),
            );
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for child completion; last state: {}",
            detail.state
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn local_runtime_fixture_uses_a_tempdir_socket() {
    let fixture = start_real_runtime_fixture(None);
    let socket = &fixture.socket;
    assert!(socket.exists(), "fixture daemon must create a socket");
    assert!(fixture.runtime_dir.starts_with(fixture.fixture_root.path()));
    assert!(matches!(
        send_request(socket, IpcRequest::Status).expect("fixture daemon status"),
        IpcResponse::Status { .. }
    ));
}

#[test]
fn temporary_repository_allows_an_application_root_worktree() {
    let fixture = start_real_runtime_fixture(None);
    let socket = &fixture.socket;
    let response = send_request(
        socket,
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "fixture-root-worktree".into(),
            workspace: fixture.repository.clone(),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .expect("attach application root");
    assert!(
        matches!(response, IpcResponse::ApplicationRootAttached { .. }),
        "fixture application-root attach failed: {response:?}"
    );
}

#[test]
fn temporary_repository_has_a_clean_baseline_commit() {
    let repository = temporary_repository();

    assert!(
        !git(repository.path(), &["rev-parse", "HEAD"])
            .trim()
            .is_empty()
    );
    assert_eq!(git(repository.path(), &["status", "--porcelain"]), "");
    assert_eq!(
        git(repository.path(), &["show", "HEAD:README.md"]),
        "real subagent fixture\n"
    );
    assert_eq!(
        git(repository.path(), &["show", "HEAD:.gitignore"]),
        ".worktrees/\n"
    );
    assert_eq!(git(repository.path(), &["config", "user.name"]), "Yi\n");
    assert_eq!(
        git(repository.path(), &["config", "user.email"]),
        "yi@example.test\n"
    );
}

const DELIVERY_FILE: &str = "real-subagent-delivery.txt";
const DELIVERY_MARKER: &str = "REAL_SUBAGENT_DELIVERY_MARKER_V1";

#[test]
#[ignore]
fn real_subagent_merges_delivery_into_parent_history() {
    let Some(config) =
        resolve_real_llm_test_config().expect("real-test configuration must validate")
    else {
        eprintln!("SKIPPED: no real LLM API key configured");
        return;
    };
    let fixture = start_real_runtime_fixture(Some(&config));
    let mut run = start_real_subagent(
        &config,
        &fixture,
        "First run this exact command yourself: git worktree add -b feat/real-subagent delivery-worktree. Then call spawn_agent exactly once with mode \"coding\" and workdir \"delivery-worktree\" (pass mode: coding and that workdir) so the child runs in that worktree. Give the child this exact objective: create real-subagent-delivery.txt with exactly REAL_SUBAGENT_DELIVERY_MARKER_V1 followed by one newline; then run git add real-subagent-delivery.txt and git commit -m 'test: add real subagent delivery marker' in your workdir. The child must not delegate. Do not create that file yourself. Call wait_agent with mode \"all\" and then merge the delivered commit into the history of the checkout you started the run in with git merge --no-ff <commit> from the child's completion report. Run that merge yourself in that same checkout, not in delivery-worktree; do not leave the delivered commit unmerged.",
    );
    let socket = &fixture.socket;
    let child_id = await_direct_child(socket, &mut run);
    let delivery = await_child_completion(socket, &fixture.repository, &child_id);
    let delivery_json: serde_json::Value =
        serde_json::from_str(&delivery.delivery_json).expect("child delivery JSON");
    let child_head = delivery_json["commit"]
        .as_str()
        .unwrap_or_else(|| panic!("delivery commit missing from {delivery_json}"))
        .to_owned();
    // The child commits inside the `delivery-worktree` linked checkout, so that
    // branch tip has to BE the delivered head. This proves the child really
    // committed into the parent's worktree before we assert anything about the
    // parent's own checkout.
    assert_eq!(
        git(&fixture.repository, &["rev-parse", "feat/real-subagent"]).trim(),
        child_head,
        "the child branch tip must be the delivered commit {child_head}; delivery: {delivery_json}"
    );
    // The run started in `fixture.repository`, so that is the parent's own
    // checkout; `delivery-worktree` is a linked worktree on its own branch. The
    // child commit is therefore absent from the parent's HEAD until the parent
    // itself runs `git merge --no-ff <child-commit>`, and it is absent from the
    // parent's immutable starting point (the fixture baseline) as well. The
    // post-merge `--is-ancestor` check below pins the integration to the
    // parent, not to the child's branch.
    let parent_checkout = fixture.repository.as_path();
    let child_checkout = fixture.repository.join("delivery-worktree");
    // The child branch descends from the fixture baseline; `rev-list
    // --max-parents=0` resolves that starting commit from the delivered head
    // itself, so the baseline stays correct even if the child stacks commits.
    let baseline = git(
        parent_checkout,
        &["rev-list", "--max-parents=0", &child_head],
    )
    .lines()
    .map(str::trim)
    .find(|line| !line.is_empty() && *line != child_head)
    .unwrap_or_else(|| {
        panic!("child commit {child_head} has no baseline parent; delivery: {delivery_json}")
    })
    .to_owned();
    // These pre-merge checks query that immutable baseline rather than the
    // parent's live HEAD, so they cannot race the parent's merge: the baseline
    // never gains the child commit or the delivered file.
    assert!(
        !git_exit_status(
            parent_checkout,
            &["merge-base", "--is-ancestor", &child_head, &baseline],
        ),
        "the child commit must be absent from the parent's starting point; delivery: {delivery_json}"
    );
    assert!(
        !git_exit_status(
            parent_checkout,
            &["cat-file", "-e", &format!("{baseline}:{DELIVERY_FILE}")],
        ),
        "the delivered file must not exist at the parent's starting point; delivery: {delivery_json}"
    );
    let output = run.wait();
    assert!(
        output.status.success(),
        "real delivery root failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The runtime no longer accepts deliveries: the parent must integrate the
    // child commit itself (`git merge --no-ff <commit>`), so the child's
    // delivered commit has to appear in the parent's own history.
    let parent_log = git(parent_checkout, &["log", "--oneline", "-3"]);
    assert!(
        git_exit_status(
            parent_checkout,
            &["merge-base", "--is-ancestor", &child_head, "HEAD"],
        ),
        "the parent must have merged the child commit {child_head}; parent log: {parent_log:?}; delivery: {delivery_json}"
    );
    let merged_file = parent_checkout.join(DELIVERY_FILE);
    let merged_content = std::fs::read_to_string(&merged_file).unwrap_or_else(|error| {
        let parent_status = git(parent_checkout, &["status", "--porcelain"]);
        let parent_log = git(parent_checkout, &["log", "--oneline", "-3"]);
        let child_tree = git(
            parent_checkout,
            &["show", "--format=", "--name-only", &child_head],
        );
        panic!(
            "merged file {} is missing: {error}; child commit: {child_head}; child tree: {child_tree:?}; parent status: {parent_status:?}; parent log: {parent_log:?}; delivery: {delivery_json}",
            merged_file.display(),
        )
    });
    assert_eq!(merged_content, format!("{DELIVERY_MARKER}\n"));
    // The child's own checkout had no stray changes after its commit, and the
    // parent merging the child branch into the root checkout does not write
    // anything into that linked checkout.
    assert_eq!(
        git(&child_checkout, &["status", "--porcelain"]),
        "",
        "the child checkout must be clean after the child commits and the parent merges"
    );
    // The root checkout is not "clean": it permanently reports the child's
    // untracked linked worktree directory (`.gitignore` only covers
    // `.worktrees/`), both before and after the parent's merge. The daemon
    // owning nothing here means that untracked worktree directory is the ONLY
    // status line - no stray modifications of its own.
    assert_eq!(
        git(parent_checkout, &["status", "--porcelain"]),
        "?? delivery-worktree/\n",
        "the parent checkout must contain no stray changes beyond the child's own worktree"
    );
}

#[test]
#[ignore]
fn real_subagent_configuration_skips_without_keys_or_runs_without_leaking_key() {
    let Some(config) =
        resolve_real_llm_test_config().expect("real-test configuration must validate")
    else {
        eprintln!("SKIPPED: no real LLM API key configured");
        return;
    };
    let fixture = start_real_runtime_fixture(Some(&config));
    let output = start_real_subagent(
        &config,
        &fixture,
        "Delegate README inspection to a subagent and wait for its report. Do not modify files.",
    )
    .wait();
    assert!(output.status.success(), "real subagent process failed");
    assert!(!String::from_utf8_lossy(&output.stdout).trim().is_empty());
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("README.md")).unwrap(),
        "real subagent fixture\n"
    );
    // Spec §7: the daemon creates no root worktree, and the checkout the run
    // started in is left exactly as it was found.
    let root_worktrees = fixture.repository.join(".worktrees");
    assert!(
        !root_worktrees.exists()
            || std::fs::read_dir(&root_worktrees)
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("yi-agent-")),
        "a subagent run must not leave a daemon-created root worktree"
    );
    assert_eq!(
        git(&fixture.repository, &["status", "--porcelain"]),
        "",
        "the project checkout must be clean after the run"
    );
}
