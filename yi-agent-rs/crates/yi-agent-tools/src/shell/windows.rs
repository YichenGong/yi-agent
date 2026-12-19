//! Windows PowerShell shell backend and cwd sentinel helpers.
//!
//! The pure helpers here (script wrapping, sentinel parsing) compile on every
//! platform so their tests run on macOS/Linux CI as well as Windows. The
//! program resolution probes the host PATH only on Windows.

use std::path::PathBuf;

/// Prefix of the final stdout line emitted by `wrap_powershell_script`.
pub const CWD_SENTINEL_PREFIX: &str = "__YI_AGENT_CWD_SENTINEL__:";

/// Resolve the PowerShell executable to launch.
///
/// Prefers PowerShell 7 (`pwsh.exe`) when it is on PATH, falling back to the
/// built-in Windows PowerShell 5.1 (`powershell.exe`). On non-Windows hosts
/// the only portable shell is `sh`.
pub fn resolve_shell_program() -> &'static str {
    if cfg!(windows) {
        if executable_on_path("pwsh.exe") {
            "pwsh.exe"
        } else {
            "powershell.exe"
        }
    } else {
        "sh"
    }
}

fn executable_on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(name);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

/// Arguments for launching PowerShell with a wrapped script.
pub fn powershell_args(wrapped_script: String) -> Vec<String> {
    vec![
        "-NoLogo".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-ExecutionPolicy".into(),
        "Bypass".into(),
        "-Command".into(),
        wrapped_script,
    ]
}

/// Wrap a user command so PowerShell emits UTF-8 and reports the final cwd.
///
/// The `finally` block runs even when the command fails, prints the cwd
/// sentinel to stdout, and exits with the command's status so callers can
/// parse both the exit code and the real working directory.
pub fn wrap_powershell_script(command: &str) -> String {
    wrap_powershell_script_with(command, true)
}

/// Wrap a user command for PowerShell, optionally emitting the cwd sentinel.
///
/// Managed background processes surface raw output and own their cwd, so they
/// must not emit the sentinel line. They still want the UTF-8 setup and the
/// exit-code-preserving wrapper (`emit_cwd_sentinel == false`).
pub fn wrap_powershell_script_with(command: &str, emit_cwd_sentinel: bool) -> String {
    let sentinel = if emit_cwd_sentinel {
        format!(" [Console]::Out.WriteLine(\"{CWD_SENTINEL_PREFIX}\" + (Get-Location).Path);")
    } else {
        String::new()
    };
    // `{command}` sits on its own line so a trailing `#` comment in the user
    // command cannot comment out the closing brace/finally/exit.
    //
    // `$?` is captured before `$LASTEXITCODE` is consulted: a failing cmdlet
    // after a native command that exited 0 leaves `$LASTEXITCODE` at 0, so
    // honouring `$?` first prevents masking the failure as exit 0.
    //
    // `exit $yi_rc` sits AFTER the try/finally, not inside `finally`: a
    // `finally` exit would replace an explicit `exit N` from the user command,
    // while leaving it after the block lets that exit exception unwind through
    // `finally` (sentinel still written) and keep its own code.
    format!(
        "[Console]::InputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding;\n$global:LASTEXITCODE = $null;\ntry {{\n{command}\n}} finally {{\n$yi_ok = $?; $yi_rc = if (-not $yi_ok) {{ if ($LASTEXITCODE) {{ $LASTEXITCODE }} else {{ 1 }} }} elseif ($null -ne $LASTEXITCODE) {{ $LASTEXITCODE }} else {{ 0 }};{sentinel}\n}};\nexit $yi_rc"
    )
}

/// Streaming filter that keeps the internal cwd sentinel line out of
/// `ToolEvent::OutputDelta` on Windows.
///
/// PowerShell writes the sentinel as the final stdout line after the wrapped
/// command finishes. The raw captured buffer is stripped by
/// [`extract_cwd_sentinel`], but streaming consumers see chunks before EOF, so
/// this filter withholds a trailing line that starts with (or is a prefix of)
/// [`CWD_SENTINEL_PREFIX`] and drops it when it completes. Lines whose prefix
/// only appears mid-line (ordinary user output) are passed through unchanged.
#[derive(Default)]
pub struct CwdSentinelFilter {
    pending: Vec<u8>,
}

impl CwdSentinelFilter {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Feed one raw stdout chunk and return the bytes safe to stream now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(newline) = self.pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=newline).collect();
            if !line.starts_with(CWD_SENTINEL_PREFIX.as_bytes()) {
                out.extend_from_slice(&line);
            }
        }
        // Keep a trailing partial line only while it could still grow into the
        // sentinel line; anything else is safe to stream immediately.
        if self.pending.starts_with(CWD_SENTINEL_PREFIX.as_bytes()) {
            // Candidate sentinel: withhold until the newline or EOF resolves it.
        } else if CWD_SENTINEL_PREFIX
            .as_bytes()
            .starts_with(self.pending.as_slice())
        {
            // Partial prefix (e.g. "__YI_AG"): could become the sentinel line.
        } else {
            out.extend_from_slice(&self.pending);
            self.pending.clear();
        }
        out
    }

    /// Flush at EOF: any remaining non-sentinel remainder is returned; a
    /// candidate sentinel (complete or truncated) is discarded.
    pub fn finish(&mut self) -> Vec<u8> {
        let pending = std::mem::take(&mut self.pending);
        if pending.starts_with(CWD_SENTINEL_PREFIX.as_bytes())
            || CWD_SENTINEL_PREFIX
                .as_bytes()
                .starts_with(pending.as_slice())
        {
            Vec::new()
        } else {
            pending
        }
    }
}

/// Strip the trailing cwd sentinel line from captured stdout.
///
/// Returns the remaining output (including its original trailing newlines)
/// plus the sentinel path when the last non-empty line carried one.
pub fn extract_cwd_sentinel(stdout: &str) -> (String, Option<PathBuf>) {
    let trimmed_end = stdout.trim_end_matches(['\r', '\n']);
    let line_start = trimmed_end.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let last_line = trimmed_end[line_start..].trim_end_matches('\r');
    // The command may finish without a trailing newline, in which case the
    // sentinel is appended to the same line as the final output. Search from
    // the right for the last sentinel marker on that line.
    let Some(offset) = last_line.rfind(CWD_SENTINEL_PREFIX) else {
        return (stdout.to_string(), None);
    };
    let rest = &last_line[offset + CWD_SENTINEL_PREFIX.len()..];
    if rest.is_empty() {
        return (stdout.to_string(), None);
    }
    let body = stdout[..line_start + offset].to_string();
    (body, Some(PathBuf::from(rest)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_sentinel_is_stripped_from_the_last_line() {
        let raw = "hello\nworld\n__YI_AGENT_CWD_SENTINEL__:C:\\Users\\me\\repo\n";
        let (body, cwd) = extract_cwd_sentinel(raw);
        assert_eq!(body, "hello\nworld\n");
        assert_eq!(cwd, Some(PathBuf::from("C:\\Users\\me\\repo")));
    }

    #[test]
    fn windows_sentinel_only_line_yields_empty_body() {
        let raw = "__YI_AGENT_CWD_SENTINEL__:C:\\Users\\me\\repo\r\n";
        let (body, cwd) = extract_cwd_sentinel(raw);
        assert_eq!(body, "");
        assert_eq!(cwd, Some(PathBuf::from("C:\\Users\\me\\repo")));
    }

    #[test]
    fn windows_sentinel_after_output_without_trailing_newline_is_stripped() {
        let raw = "hi__YI_AGENT_CWD_SENTINEL__:C:\\tmp\\repo\r\n";
        let (body, cwd) = extract_cwd_sentinel(raw);
        assert_eq!(body, "hi");
        assert_eq!(cwd, Some(PathBuf::from("C:\\tmp\\repo")));
    }

    #[test]
    fn windows_sentinel_preserves_output_without_sentinel() {
        let raw = "just output\n";
        let (body, cwd) = extract_cwd_sentinel(raw);
        assert_eq!(body, "just output\n");
        assert_eq!(cwd, None);
    }

    #[test]
    fn windows_wrap_script_sets_utf8_and_emits_sentinel() {
        let wrapped = wrap_powershell_script("Write-Output 'hi'");
        assert!(wrapped.contains("UTF8Encoding"));
        assert!(wrapped.contains("Write-Output 'hi'"));
        assert!(wrapped.contains(CWD_SENTINEL_PREFIX));
        assert!(wrapped.contains("exit $yi_rc"));
    }

    #[test]
    fn windows_wrap_script_without_sentinel_keeps_utf8_and_exit_code() {
        let wrapped = wrap_powershell_script_with("Write-Output 'hi'", false);
        assert!(wrapped.contains("UTF8Encoding"));
        assert!(wrapped.contains("Write-Output 'hi'"));
        assert!(!wrapped.contains(CWD_SENTINEL_PREFIX));
        assert!(wrapped.contains("exit $yi_rc"));
    }

    #[test]
    fn resolve_shell_program_is_non_empty() {
        let program = resolve_shell_program();
        assert!(!program.is_empty());
        if cfg!(windows) {
            assert!(
                program.eq_ignore_ascii_case("pwsh.exe")
                    || program.eq_ignore_ascii_case("powershell.exe")
            );
        } else {
            assert_eq!(program, "sh");
        }
    }

    #[test]
    fn windows_wrap_script_puts_command_on_its_own_line() {
        let wrapped = wrap_powershell_script("Write-Output ok # trailing comment");
        let lines: Vec<&str> = wrapped.lines().collect();
        let command_index = lines
            .iter()
            .position(|line| *line == "Write-Output ok # trailing comment")
            .expect("command must be on its own line");
        assert!(
            lines[command_index - 1].starts_with("try {"),
            "try block must open on the previous line: {wrapped}"
        );
        assert!(
            lines[command_index + 1].starts_with("} finally {"),
            "finally must start after the command line: {wrapped}"
        );
    }

    #[test]
    fn windows_wrap_script_prioritises_dollar_question_over_last_exit_code() {
        let wrapped = wrap_powershell_script_with("Write-Output ok", false);
        assert!(wrapped.contains("$global:LASTEXITCODE = $null;"));
        let ok_capture = wrapped
            .find("$yi_ok = $?;")
            .expect("must capture $? after the command");
        let exit_branch = wrapped
            .find("if (-not $yi_ok)")
            .expect("must branch on $yi_ok first");
        assert!(
            ok_capture < exit_branch,
            "pipeline success must be captured before computing the exit code"
        );
        // The `$?`-false branch consults $LASTEXITCODE, the `$?`-true branch
        // uses $LASTEXITCODE only when it is set.
        assert!(wrapped.contains(
            "if (-not $yi_ok) { if ($LASTEXITCODE) { $LASTEXITCODE } else { 1 } } elseif ($null -ne $LASTEXITCODE) { $LASTEXITCODE } else { 0 }"
        ));
    }

    #[test]
    fn sentinel_filter_yields_sentinel_line_dropped() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"hello\n__YI_AGENT_CWD_SENTINEL__:C:\\repo\n");
        out.extend(filter.finish());
        assert_eq!(out, b"hello\n");
    }

    #[test]
    fn sentinel_filter_drops_sentinel_split_across_chunks() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"hello\n__YI_AGENT_CWD_");
        assert_eq!(out, b"hello\n");
        out.extend(filter.push(b"SENTINEL__:C:\\repo\r\n"));
        out.extend(filter.finish());
        assert_eq!(out, b"hello\n");
    }

    #[test]
    fn sentinel_filter_flushes_partial_prefix_that_grows_into_normal_output() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"__YI_AGENT_CWD_");
        assert!(out.is_empty());
        out.extend(filter.push(b"not-a-sentinel\n"));
        out.extend(filter.finish());
        assert_eq!(out, b"__YI_AGENT_CWD_not-a-sentinel\n");
    }

    #[test]
    fn sentinel_filter_passes_sentinel_followed_by_more_output() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"__YI_AGENT_CWD_SENTINEL__:C:\\repo\nnext line\n");
        out.extend(filter.finish());
        assert_eq!(out, b"next line\n");
    }

    #[test]
    fn sentinel_filter_keeps_prefix_appearing_mid_line() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"prefix __YI_AGENT_CWD_SENTINEL__:C:\\repo\n");
        out.extend(filter.finish());
        assert_eq!(out, b"prefix __YI_AGENT_CWD_SENTINEL__:C:\\repo\n");
    }

    #[test]
    fn sentinel_filter_flushes_non_sentinel_remainder_at_eof() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"hello");
        out.extend(filter.push(b" world"));
        out.extend(filter.finish());
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn sentinel_filter_drops_split_partial_sentinel_prefix_at_eof() {
        let mut filter = CwdSentinelFilter::new();
        assert_eq!(filter.push(b"ok\n__YI_AG"), b"ok\n");
        assert!(filter.finish().is_empty());
    }

    #[test]
    fn windows_powershell_args_include_noninteractive_flags() {
        let args = powershell_args("script".into());
        assert_eq!(
            args,
            vec![
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                "script"
            ]
        );
    }
}
