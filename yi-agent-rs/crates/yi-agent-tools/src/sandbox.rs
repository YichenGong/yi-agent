use std::path::{Path, PathBuf};

use clap::ValueEnum;
use yi_agent_core::autonomy::YoloSwitch;

use crate::error::ToolsError;

/// Filesystem and network permissions for commands run by builtin tools.
///
/// These names intentionally match Codex's public sandbox modes. Restricted
/// modes deny network access and fail closed when the host has no backend.
/// Serialized form is the same kebab-case label as [`SandboxMode::as_str`] and
/// the CLI, so a persisted baseline reads the way the user sees it. One mapping,
/// not a second vocabulary that could drift from [`crate::SandboxMode::as_str`].
#[derive(
    Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, serde::Serialize, serde::Deserialize,
)]
#[value(rename_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    DangerFullAccess,
}

impl SandboxMode {
    /// The wire/kebab-case label, matching the clap `ValueEnum` names.
    pub fn as_str(&self) -> &'static str {
        match self {
            SandboxMode::ReadOnly => "read-only",
            SandboxMode::WorkspaceWrite => "workspace-write",
            SandboxMode::DangerFullAccess => "danger-full-access",
        }
    }
}

/// Runtime-mutable view over the sandbox mode.
///
/// `base` is the mode configured at construction time; `promotable` says
/// whether a live YOLO switch may escalate the *effective* mode to
/// [`SandboxMode::DangerFullAccess`]. A shared [`YoloSwitch`] lets callers
/// flip the effective mode without rebuilding the policy. When `base` is
/// [`SandboxMode::ReadOnly`], `promotable` is forced to false: read-only is
/// never escalated (see [`SandboxController::new`]).
#[derive(Clone, Debug)]
pub struct SandboxController {
    switch: YoloSwitch,
    base: SandboxMode,
    promotable: bool,
    /// Carry-along opt-in flag for `SandboxPolicy::with_controller`, so every
    /// assembly site that builds a controller can wire the Windows opt-in once
    /// and have it reach both the shell tool and the process manager.
    windows_allow_unsandboxed: bool,
}

impl SandboxController {
    pub fn new(switch: YoloSwitch, base: SandboxMode, promotable: bool) -> Self {
        // read-only 会话不允许被 yolo 提权;这是安全兜底,不可绕过。
        let promotable = promotable && base != SandboxMode::ReadOnly;
        Self {
            switch,
            base,
            promotable,
            windows_allow_unsandboxed: false,
        }
    }

    /// Opt in (or back out) to running restricted modes unsandboxed on Windows.
    ///
    /// Carried into every [`SandboxPolicy::with_controller`] built from this
    /// controller, including the shell tool and the process manager.
    pub fn with_windows_allow_unsandboxed(mut self, allow: bool) -> Self {
        self.windows_allow_unsandboxed = allow;
        self
    }

    /// Whether restricted modes may run unsandboxed on Windows.
    pub fn windows_allow_unsandboxed(&self) -> bool {
        self.windows_allow_unsandboxed
    }

    /// The construction-time baseline as `(mode, promotable)`.
    ///
    /// Read-only accessor, deliberately not a setter: the baseline is what the
    /// user authorized for a conversation, so it may be *read* when a resume
    /// needs trustworthy evidence, but nothing at runtime may retune it. A
    /// caller that needs a different baseline must build a new controller.
    ///
    /// `promotable` here is already normalized against read-only by
    /// [`SandboxController::new`], so the pair is always self-consistent.
    pub fn baseline(&self) -> (SandboxMode, bool) {
        (self.base, self.promotable)
    }

    pub fn effective(&self) -> SandboxMode {
        if self.switch.get() && self.promotable {
            SandboxMode::DangerFullAccess
        } else {
            self.base
        }
    }
}

#[derive(Clone, Debug)]
pub struct SandboxPolicy {
    controller: SandboxController,
    writable_roots: Vec<PathBuf>,
    /// Explicit opt-in allowing restricted modes to run unsandboxed on Windows.
    ///
    /// Windows has no OS-level filesystem/network sandbox in this build (the Job
    /// Object only guards process-tree lifetime). Restricted modes therefore
    /// fail closed unless this flag is set. Defaults to `false`.
    windows_allow_unsandboxed: bool,
}

impl SandboxPolicy {
    /// Build a policy with a private controller that never changes mode,
    /// preserving the original construction-time behavior.
    pub fn new(
        mode: SandboxMode,
        workspace_root: &Path,
        extra_writable_roots: Vec<PathBuf>,
    ) -> Self {
        let ctrl = SandboxController::new(YoloSwitch::new(false), mode, false);
        Self::with_controller(workspace_root, extra_writable_roots, ctrl)
    }

    pub fn with_controller(
        workspace_root: &Path,
        extra_writable_roots: Vec<PathBuf>,
        controller: SandboxController,
    ) -> Self {
        let windows_allow_unsandboxed = controller.windows_allow_unsandboxed();
        let mut writable_roots = Vec::with_capacity(1 + extra_writable_roots.len());
        writable_roots.push(canonicalize_root(workspace_root));
        writable_roots.extend(
            extra_writable_roots
                .into_iter()
                .map(|root| canonicalize_root(&root)),
        );
        writable_roots.sort();
        writable_roots.dedup();
        Self {
            controller,
            writable_roots,
            windows_allow_unsandboxed,
        }
    }

    /// Explicitly opt in to running restricted modes unsandboxed on Windows.
    ///
    /// The caller is responsible for surfacing that no filesystem/network
    /// isolation applies. Has no effect on macOS/Linux.
    pub fn with_windows_allow_unsandboxed(mut self, allow: bool) -> Self {
        self.windows_allow_unsandboxed = allow;
        self
    }

    /// Whether restricted modes may run unsandboxed on Windows.
    pub fn windows_allow_unsandboxed(&self) -> bool {
        self.windows_allow_unsandboxed
    }

    pub fn mode(&self) -> SandboxMode {
        self.controller.effective()
    }

    /// Whether the running command is actually backed by an OS-level sandbox.
    ///
    /// Windows has no filesystem/network sandbox backend in this build (the Job
    /// Object only guards process-tree lifetime), so it is never effectively
    /// sandboxed there. On Unix only `DangerFullAccess` is unsandboxed.
    pub fn is_effectively_sandboxed(&self) -> bool {
        is_effectively_sandboxed_for_platform(cfg!(windows), self.controller.effective())
    }

    /// A clear warning when commands run without OS-level isolation on Windows
    /// because the unsandboxed opt-in is active. `None` everywhere else.
    pub fn windows_unsandboxed_notice(&self) -> Option<&'static str> {
        windows_unsandboxed_notice_for_platform(
            cfg!(windows),
            self.controller.effective(),
            self.windows_allow_unsandboxed,
        )
    }

    /// The canonicalized roots this policy allows writes inside.
    ///
    /// Used by `ProcessManager::resolve_cwd` to reject a working directory
    /// outside the configured workspace/extra roots.
    pub fn writable_roots(&self) -> &[PathBuf] {
        &self.writable_roots
    }

    /// Whether the session gets a write/edit tool surface.
    ///
    /// Based on the construction-time `base` mode: tool registration is fixed
    /// at build time, so a YOLO promotion does not add tools to a read-only
    /// session.
    pub fn allows_writes(&self) -> bool {
        self.controller.base != SandboxMode::ReadOnly
    }

    /// Wrap a shell command in the host-native sandbox launcher.
    ///
    /// On Windows the resulting PowerShell wrapper emits a trailing cwd sentinel
    /// line so `BashTool` can persist the working directory. Callers that
    /// surface raw process output must use [`Self::process_command`] instead.
    pub fn command(
        &self,
        shell_command: &str,
        cwd: &Path,
    ) -> Result<(String, Vec<String>), ToolsError> {
        self.command_inner(shell_command, cwd, true)
    }

    /// Like [`Self::command`], but for managed background processes whose
    /// stdout/stderr are surfaced verbatim to the user.
    ///
    /// On Windows this omits the trailing cwd sentinel line from the PowerShell
    /// wrapper; a managed process owns its working directory and its streams
    /// must not contain framework-internal markers.
    pub fn process_command(
        &self,
        shell_command: &str,
        cwd: &Path,
    ) -> Result<(String, Vec<String>), ToolsError> {
        self.command_inner(shell_command, cwd, false)
    }

    fn command_inner(
        &self,
        shell_command: &str,
        cwd: &Path,
        emit_cwd_sentinel: bool,
    ) -> Result<(String, Vec<String>), ToolsError> {
        match self.controller.effective() {
            SandboxMode::DangerFullAccess => Ok(platform_full_access_command(
                shell_command,
                emit_cwd_sentinel,
            )),
            mode @ (SandboxMode::ReadOnly | SandboxMode::WorkspaceWrite) => platform_command(
                mode,
                &self.writable_roots,
                shell_command,
                cwd,
                self.windows_allow_unsandboxed,
                emit_cwd_sentinel,
            ),
        }
    }
}

fn canonicalize_root(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}

fn is_effectively_sandboxed_for_platform(is_windows: bool, mode: SandboxMode) -> bool {
    !is_windows && mode != SandboxMode::DangerFullAccess
}

const WINDOWS_UNSANDBOXED_NOTICE: &str = "Windows has no OS-level filesystem/network sandbox backend; \
     commands run without file or network isolation. Set windows_strict_sandbox = true to fail closed.";

fn windows_unsandboxed_notice_for_platform(
    is_windows: bool,
    mode: SandboxMode,
    allow_unsandboxed: bool,
) -> Option<&'static str> {
    if is_windows && mode != SandboxMode::DangerFullAccess && allow_unsandboxed {
        Some(WINDOWS_UNSANDBOXED_NOTICE)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn platform_command(
    mode: SandboxMode,
    writable_roots: &[PathBuf],
    shell_command: &str,
    _cwd: &Path,
    _windows_allow_unsandboxed: bool,
    _emit_cwd_sentinel: bool,
) -> Result<(String, Vec<String>), ToolsError> {
    const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
    if !Path::new(SANDBOX_EXEC).is_file() {
        return Err(ToolsError::SandboxUnavailable(
            "macOS sandbox-exec is unavailable".into(),
        ));
    }

    let mut policy = String::from("(version 1)\n(allow default)\n(deny network*)\n");
    if mode == SandboxMode::ReadOnly {
        policy.push_str("(deny file-write*)\n");
    } else {
        policy.push_str("(deny file-write* (subpath \"/\"))\n");
        for root in writable_roots {
            policy.push_str(&format!(
                "(allow file-write* (subpath \"{}\"))\n",
                escape_sbpl_path(root)
            ));
        }
    }
    // Git opens this device for reading *and* writing on every invocation,
    // including purely read-only ones, so without the allowance even `git log`
    // dies with `could not open '/dev/null' for reading and writing: Operation
    // not permitted`. `/dev/null` is not repository state and granting it does
    // not broaden write access to anything that persists, so it is allowed in
    // read-only mode too. Written last so it overrides the `deny file-write*`
    // above (SBPL is last-match-wins).
    policy.push_str("(allow file-write* (literal \"/dev/null\"))\n");

    Ok((
        SANDBOX_EXEC.into(),
        vec![
            "-p".into(),
            policy,
            "--".into(),
            "sh".into(),
            "-c".into(),
            shell_command.into(),
        ],
    ))
}

#[cfg(target_os = "macos")]
fn escape_sbpl_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

#[cfg(target_os = "linux")]
fn platform_command(
    mode: SandboxMode,
    writable_roots: &[PathBuf],
    shell_command: &str,
    cwd: &Path,
    _windows_allow_unsandboxed: bool,
    _emit_cwd_sentinel: bool,
) -> Result<(String, Vec<String>), ToolsError> {
    let bwrap = find_bwrap().ok_or_else(|| {
        ToolsError::SandboxUnavailable(
            "Bubblewrap (bwrap) is required for sandboxed commands".into(),
        )
    })?;
    let mut args = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--unshare-net".into(),
    ];
    if mode == SandboxMode::WorkspaceWrite {
        for root in writable_roots {
            let root = root.to_string_lossy().into_owned();
            args.extend(["--bind".into(), root.clone(), root]);
        }
    }
    args.extend([
        "--chdir".into(),
        cwd.to_string_lossy().into_owned(),
        "--".into(),
        "sh".into(),
        "-c".into(),
        shell_command.into(),
    ]);
    Ok((bwrap, args))
}

#[cfg(target_os = "linux")]
fn find_bwrap() -> Option<String> {
    ["/usr/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("bwrap"))
                    .find(|path| path.is_file())
                    .map(|path| path.to_string_lossy().into_owned())
            })
        })
}

/// Command wrapper for `DangerFullAccess` on the host platform.
#[cfg(windows)]
fn platform_full_access_command(
    shell_command: &str,
    emit_cwd_sentinel: bool,
) -> (String, Vec<String>) {
    let program = crate::shell::windows::resolve_shell_program();
    let wrapped =
        crate::shell::windows::wrap_powershell_script_with(shell_command, emit_cwd_sentinel);
    (
        program.into(),
        crate::shell::windows::powershell_args(wrapped),
    )
}

#[cfg(not(windows))]
fn platform_full_access_command(
    shell_command: &str,
    _emit_cwd_sentinel: bool,
) -> (String, Vec<String>) {
    ("sh".into(), vec!["-c".into(), shell_command.into()])
}

#[cfg(windows)]
fn platform_command(
    mode: SandboxMode,
    _writable_roots: &[PathBuf],
    shell_command: &str,
    _cwd: &Path,
    windows_allow_unsandboxed: bool,
    emit_cwd_sentinel: bool,
) -> Result<(String, Vec<String>), ToolsError> {
    if !windows_allow_unsandboxed {
        return Err(ToolsError::SandboxUnavailable(format!(
            "Windows has no {} filesystem/network sandbox backend; \
             set windows_allow_unsandboxed to explicitly run without file or network isolation",
            mode.as_str()
        )));
    }
    // Explicit opt-in: run through PowerShell. The caller must clearly warn the
    // user that no filesystem/network isolation applies.
    Ok(platform_full_access_command(
        shell_command,
        emit_cwd_sentinel,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn platform_command(
    _mode: SandboxMode,
    _writable_roots: &[PathBuf],
    _shell_command: &str,
    _cwd: &Path,
    _windows_allow_unsandboxed: bool,
    _emit_cwd_sentinel: bool,
) -> Result<(String, Vec<String>), ToolsError> {
    Err(ToolsError::SandboxUnavailable(
        "this platform has no supported sandbox backend".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn workspace_write_canonicalizes_and_deduplicates_roots() {
        let temp = TempDir::new().unwrap();
        let policy = SandboxPolicy::new(
            SandboxMode::WorkspaceWrite,
            temp.path(),
            vec![temp.path().to_path_buf()],
        );
        assert_eq!(
            policy.writable_roots,
            vec![temp.path().canonicalize().unwrap()]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn dangerous_mode_runs_sh_without_a_wrapper() {
        let policy = SandboxPolicy::new(SandboxMode::DangerFullAccess, Path::new("/tmp"), vec![]);
        assert_eq!(
            policy.command("echo ok", Path::new("/tmp")).unwrap().0,
            "sh"
        );
    }

    #[cfg(windows)]
    #[test]
    fn dangerous_mode_uses_powershell_on_windows() {
        let policy = SandboxPolicy::new(SandboxMode::DangerFullAccess, Path::new(r"C:\"), vec![]);
        let (program, args) = policy.command("echo ok", Path::new(r"C:\")).unwrap();
        assert!(
            program.eq_ignore_ascii_case("pwsh.exe")
                || program.eq_ignore_ascii_case("powershell.exe")
        );
        assert!(args.iter().any(|a| a == "-Command"));
    }

    #[cfg(windows)]
    #[test]
    fn restricted_modes_fail_closed_without_windows_opt_in() {
        for mode in [SandboxMode::WorkspaceWrite, SandboxMode::ReadOnly] {
            let policy = SandboxPolicy::new(mode, Path::new(r"C:\tmp"), vec![]);
            assert!(
                matches!(
                    policy.command("echo ok", Path::new(r"C:\tmp")),
                    Err(ToolsError::SandboxUnavailable(_))
                ),
                "{mode:?} must fail closed without opt-in"
            );
            let opted = policy.with_windows_allow_unsandboxed(true);
            assert!(
                opted.command("echo ok", Path::new(r"C:\tmp")).is_ok(),
                "{mode:?} must run once opted in"
            );
        }
    }

    #[test]
    fn effective_promotes_only_when_promotable() {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(false);
        let ctrl = SandboxController::new(sw.clone(), SandboxMode::WorkspaceWrite, true);
        assert_eq!(ctrl.effective(), SandboxMode::WorkspaceWrite);
        sw.set(true);
        assert_eq!(ctrl.effective(), SandboxMode::DangerFullAccess);

        let sw2 = yi_agent_core::autonomy::YoloSwitch::new(true);
        let ctrl2 = SandboxController::new(sw2, SandboxMode::ReadOnly, false);
        assert_eq!(ctrl2.effective(), SandboxMode::ReadOnly);
    }

    #[test]
    fn read_only_base_is_never_promotable() {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(true);
        // 即便传入 promotable=true,base=ReadOnly 也必须被 clamp 成不可提权
        let ctrl = SandboxController::new(sw, SandboxMode::ReadOnly, true);
        assert_eq!(ctrl.effective(), SandboxMode::ReadOnly);
    }

    #[test]
    fn allows_writes_follows_base_not_switch() {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(false);
        let ro = SandboxPolicy::with_controller(
            Path::new("/tmp"),
            vec![],
            SandboxController::new(sw.clone(), SandboxMode::ReadOnly, false),
        );
        assert!(!ro.allows_writes());
        let ww = SandboxPolicy::with_controller(
            Path::new("/tmp"),
            vec![],
            SandboxController::new(sw.clone(), SandboxMode::WorkspaceWrite, true),
        );
        assert!(ww.allows_writes());
        sw.set(true);
        assert!(ww.allows_writes(), "yolo 翻转不得撤销工具面");
        assert!(
            !ro.allows_writes(),
            "只读策略在 yolo 翻转后仍不得有写工具面"
        );
    }

    // 该断言验证的是「同一 controller 的 clone 共享 YoloSwitch」这一共享语义,
    // 也就是 bash 与 process manager 共享开关所依赖的性质。生产接线本身
    //(bootstrap 把同一 controller 同时交给两者)由 bootstrap 集成路径覆盖。
    #[test]
    fn one_controller_clone_backs_two_policies() {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(false);
        let ctrl = SandboxController::new(sw.clone(), SandboxMode::WorkspaceWrite, true);
        let b = SandboxPolicy::with_controller(Path::new("/tmp"), vec![], ctrl.clone());
        let p = SandboxPolicy::with_controller(Path::new("/tmp"), vec![], ctrl);
        sw.set(true);
        assert_eq!(b.mode(), SandboxMode::DangerFullAccess);
        assert_eq!(p.mode(), SandboxMode::DangerFullAccess);
    }

    #[test]
    fn policy_command_switches_with_switch() {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(false);
        let ctrl = SandboxController::new(sw.clone(), SandboxMode::WorkspaceWrite, true);
        let policy = SandboxPolicy::with_controller(Path::new("/tmp"), vec![], ctrl);
        #[cfg(target_os = "macos")]
        assert_eq!(
            policy.command("echo ok", Path::new("/tmp")).unwrap().0,
            "/usr/bin/sandbox-exec"
        );
        #[cfg(windows)]
        {
            // Windows has no restricted sandbox: workspace-write is fail-closed.
            let err = policy.command("echo ok", Path::new("C:\\")).unwrap_err();
            assert!(
                matches!(err, ToolsError::SandboxUnavailable(_)),
                "got {err:?}"
            );
        }
        sw.set(true);
        #[cfg(not(windows))]
        assert_eq!(
            policy.command("echo ok", Path::new("/tmp")).unwrap().0,
            "sh"
        );
        #[cfg(windows)]
        {
            let (program, _) = policy.command("echo ok", Path::new("C:\\")).unwrap();
            assert!(
                program.eq_ignore_ascii_case("pwsh.exe")
                    || program.eq_ignore_ascii_case("powershell.exe"),
                "got {program}"
            );
        }
    }

    #[test]
    fn is_effectively_sandboxed_reflects_platform_and_mode() {
        let ww = SandboxPolicy::new(SandboxMode::WorkspaceWrite, Path::new("/tmp"), vec![]);
        let ro = SandboxPolicy::new(SandboxMode::ReadOnly, Path::new("/tmp"), vec![]);
        let full = SandboxPolicy::new(SandboxMode::DangerFullAccess, Path::new("/tmp"), vec![]);
        assert_eq!(ww.is_effectively_sandboxed(), !cfg!(windows));
        assert_eq!(ro.is_effectively_sandboxed(), !cfg!(windows));
        assert!(!full.is_effectively_sandboxed());
        // Windows 分支用平台参数化辅助函数钉住:`cfg!(windows)` 是编译期常量,
        // 该套件在 macOS 上跑,只能这样覆盖 Windows 语义。
        assert!(!is_effectively_sandboxed_for_platform(
            true,
            SandboxMode::WorkspaceWrite
        ));
        assert!(!is_effectively_sandboxed_for_platform(
            true,
            SandboxMode::ReadOnly
        ));
        assert!(is_effectively_sandboxed_for_platform(
            false,
            SandboxMode::WorkspaceWrite
        ));
        assert!(is_effectively_sandboxed_for_platform(
            false,
            SandboxMode::ReadOnly
        ));
        assert!(!is_effectively_sandboxed_for_platform(
            false,
            SandboxMode::DangerFullAccess
        ));
    }

    #[test]
    fn windows_unsandboxed_notice_only_warns_for_restricted_opted_in_windows() {
        let opted = SandboxPolicy::new(SandboxMode::WorkspaceWrite, Path::new("/tmp"), vec![])
            .with_windows_allow_unsandboxed(true);
        assert_eq!(opted.windows_unsandboxed_notice().is_some(), cfg!(windows));
        let closed = SandboxPolicy::new(SandboxMode::WorkspaceWrite, Path::new("/tmp"), vec![]);
        assert!(closed.windows_unsandboxed_notice().is_none());
        assert!(
            windows_unsandboxed_notice_for_platform(true, SandboxMode::WorkspaceWrite, true)
                .is_some()
        );
        assert!(
            windows_unsandboxed_notice_for_platform(true, SandboxMode::ReadOnly, true).is_some()
        );
        assert!(
            windows_unsandboxed_notice_for_platform(true, SandboxMode::DangerFullAccess, true)
                .is_none()
        );
        assert!(
            windows_unsandboxed_notice_for_platform(true, SandboxMode::WorkspaceWrite, false)
                .is_none()
        );
        assert!(
            windows_unsandboxed_notice_for_platform(false, SandboxMode::WorkspaceWrite, true)
                .is_none()
        );
    }

    #[test]
    fn controller_opt_in_propagates_to_policy() {
        let sw = yi_agent_core::autonomy::YoloSwitch::new(false);
        let ctrl = SandboxController::new(sw, SandboxMode::WorkspaceWrite, false)
            .with_windows_allow_unsandboxed(true);
        assert!(ctrl.windows_allow_unsandboxed());
        let policy = SandboxPolicy::with_controller(Path::new("/tmp"), vec![], ctrl);
        assert!(policy.windows_allow_unsandboxed());
    }

    #[cfg(windows)]
    #[test]
    fn production_like_windows_policy_runs_commands_once_opted_in() {
        let dir = TempDir::new().unwrap();
        let policy = SandboxPolicy::new(SandboxMode::WorkspaceWrite, dir.path(), vec![])
            .with_windows_allow_unsandboxed(true);
        assert!(policy.command("echo ok", dir.path()).is_ok());
        assert!(policy.process_command("echo ok", dir.path()).is_ok());
    }
}
