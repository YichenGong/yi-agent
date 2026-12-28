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
        // Only the FileSystem provider yields a real filesystem path; other
        // providers (Env:, HKLM:, HKCU:, Cert:, ...) would hand back a PSDrive
        // path like `Env:\` that bricks the session cwd if persisted.
        format!(
            " if ((Get-Location).Provider.Name -eq 'FileSystem') {{ [Console]::Out.WriteLine(\"{CWD_SENTINEL_PREFIX}\" + (Get-Location).ProviderPath) }}"
        )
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

/// Whether `path` is a real filesystem directory, so it is safe to persist as
/// the session cwd.
///
/// PowerShell's `Get-Location` can point at a non-filesystem PSDrive
/// (`Env:\`, `HKLM:\`, `Cert:\`, ...) whose provider path is not a real
/// directory. `is_dir()` rejects those and any stale/deleted path, preventing
/// the session cwd from being bricked.
pub fn is_valid_filesystem_cwd(path: &std::path::Path) -> bool {
    path.is_dir()
}

/// Streaming filter that keeps the internal cwd sentinel out of
/// `ToolEvent::OutputDelta` on Windows.
///
/// PowerShell writes the sentinel as the final stdout line after the wrapped
/// command finishes, but when the user command ends without a trailing newline
/// it is appended to the same line as the final output. The raw captured buffer
/// is stripped by [`extract_cwd_sentinel`], but streaming consumers see chunks
/// before EOF, so this filter scans each line for [`CWD_SENTINEL_PREFIX`]: any
/// line (or unterminated tail) containing the prefix emits everything before
/// `pos` and drops the rest of that line. Up to `CWD_SENTINEL_PREFIX.len() - 1`
/// trailing bytes are retained in `pending` across partial chunks so a prefix
/// split across chunk boundaries is still caught; the remainder is resolved at
/// the next newline or `finish()`.
#[derive(Default)]
pub struct CwdSentinelFilter {
    pending: Vec<u8>,
    /// Set once the sentinel prefix was seen in an unterminated line; all
    /// following bytes are dropped until the next newline or `finish()`.
    dropping_line: bool,
}

impl CwdSentinelFilter {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            dropping_line: false,
        }
    }

    /// Feed one raw stdout chunk and return the bytes safe to stream now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let prefix = CWD_SENTINEL_PREFIX.as_bytes();
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            if self.dropping_line {
                // Remainder of a sentinel line: drop through the next newline.
                match self.pending.iter().position(|&byte| byte == b'\n') {
                    Some(newline) => {
                        self.pending.drain(..=newline);
                        self.dropping_line = false;
                        continue;
                    }
                    None => {
                        self.pending.clear();
                        break;
                    }
                }
            }
            // Complete line: emit everything before the sentinel prefix (if
            // any) and drop the rest of the line.
            if let Some(newline) = self.pending.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=newline).collect();
                if let Some(pos) = find_subslice(&line, prefix) {
                    out.extend_from_slice(&line[..pos]);
                } else {
                    out.extend_from_slice(&line);
                }
                continue;
            }
            // Unterminated tail: if it already holds the full prefix, emit the
            // part before it and drop the rest of the line until the newline.
            if let Some(pos) = find_subslice(&self.pending, prefix) {
                out.extend_from_slice(&self.pending[..pos]);
                self.pending.clear();
                self.dropping_line = true;
                break;
            }
            // No full prefix yet: keep at most `prefix.len() - 1` trailing
            // bytes (a prefix split across chunks); earlier bytes are safe.
            let keep = prefix.len() - 1;
            if self.pending.len() > keep {
                let emit = self.pending.len() - keep;
                out.extend_from_slice(&self.pending[..emit]);
                self.pending.drain(..emit);
            }
            break;
        }
        out
    }

    /// Flush at EOF: a leftover sentinel line or truncated prefix is dropped;
    /// ordinary output is returned.
    pub fn finish(&mut self) -> Vec<u8> {
        let pending = std::mem::take(&mut self.pending);
        let dropping = std::mem::take(&mut self.dropping_line);
        let prefix = CWD_SENTINEL_PREFIX.as_bytes();
        if dropping {
            return Vec::new();
        }
        if let Some(pos) = find_subslice(&pending, prefix) {
            return pending[..pos].to_vec();
        }
        if prefix.starts_with(&pending) {
            // Truncated sentinel prefix at EOF.
            return Vec::new();
        }
        pending
    }
}

/// First index of `needle` in `haystack`, if any.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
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
    fn extract_cwd_sentinel_strips_and_reports_the_sentinel_path() {
        struct Case {
            name: &'static str,
            raw: &'static str,
            expected_body: &'static str,
            expected_cwd: Option<&'static str>,
        }
        let cases = [
            Case {
                name: "sentinel_is_stripped_from_the_last_line",
                raw: "hello\nworld\n__YI_AGENT_CWD_SENTINEL__:C:\\Users\\me\\repo\n",
                expected_body: "hello\nworld\n",
                expected_cwd: Some("C:\\Users\\me\\repo"),
            },
            Case {
                name: "sentinel_only_line_yields_empty_body",
                raw: "__YI_AGENT_CWD_SENTINEL__:C:\\Users\\me\\repo\r\n",
                expected_body: "",
                expected_cwd: Some("C:\\Users\\me\\repo"),
            },
            Case {
                name: "sentinel_after_output_without_trailing_newline_is_stripped",
                raw: "hi__YI_AGENT_CWD_SENTINEL__:C:\\tmp\\repo\r\n",
                expected_body: "hi",
                expected_cwd: Some("C:\\tmp\\repo"),
            },
            Case {
                name: "preserves_output_without_sentinel",
                raw: "just output\n",
                expected_body: "just output\n",
                expected_cwd: None,
            },
        ];
        for case in cases {
            let (body, cwd) = extract_cwd_sentinel(case.raw);
            assert_eq!(body, case.expected_body, "{}: body", case.name);
            assert_eq!(
                cwd,
                case.expected_cwd.map(PathBuf::from),
                "{}: cwd",
                case.name
            );
        }
    }

    #[test]
    fn wrap_command_checks_filesystem_provider() {
        let wrapped = wrap_powershell_script("Write-Output 'hi'");
        assert!(
            wrapped.contains("(Get-Location).Provider.Name -eq 'FileSystem'"),
            "wrapped script must gate the sentinel on the FileSystem provider: {wrapped}"
        );
        assert!(
            wrapped.contains("(Get-Location).ProviderPath"),
            "wrapped script must report the filesystem provider path: {wrapped}"
        );
    }

    #[test]
    fn cwd_sentinel_filter_strips_inline_sentinel_without_trailing_newline() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"hi__YI_AGENT_CWD_SENTINEL__:C:\\tmp\\repo\r\n");
        out.extend(filter.finish());
        assert_eq!(out, b"hi");
    }

    #[test]
    fn cwd_sentinel_filter_handles_sentinel_split_across_chunks() {
        let mut filter = CwdSentinelFilter::new();
        let mut out = filter.push(b"hi__YI_AGENT_");
        out.extend(filter.push(b"CWD_SENTINEL__:C:\\repo\r\n"));
        out.extend(filter.finish());
        assert_eq!(out, b"hi");
    }

    #[test]
    fn should_persist_cwd_rejects_nonexistent_psdrive_path() {
        assert!(!is_valid_filesystem_cwd(std::path::Path::new("Env:\\")));
        assert!(!is_valid_filesystem_cwd(std::path::Path::new("HKLM:\\")));
        assert!(!is_valid_filesystem_cwd(std::path::Path::new(
            "HKCU:\\Software"
        )));
        let tmp = tempfile::tempdir().unwrap();
        assert!(is_valid_filesystem_cwd(tmp.path()));
        assert!(!is_valid_filesystem_cwd(&tmp.path().join("missing")));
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
    fn sentinel_filter_matrix() {
        struct Case {
            name: &'static str,
            chunks: &'static [&'static [u8]],
            expected_per_push: &'static [&'static [u8]],
            expected_finish: &'static [u8],
        }
        let cases = [
            Case {
                name: "yields_sentinel_line_dropped",
                chunks: &[b"hello\n__YI_AGENT_CWD_SENTINEL__:C:\\repo\n"],
                expected_per_push: &[b"hello\n"],
                expected_finish: b"",
            },
            Case {
                name: "drops_sentinel_split_across_chunks",
                chunks: &[b"hello\n__YI_AGENT_CWD_", b"SENTINEL__:C:\\repo\r\n"],
                expected_per_push: &[b"hello\n", b""],
                expected_finish: b"",
            },
            Case {
                name: "flushes_partial_prefix_that_grows_into_normal_output",
                chunks: &[b"__YI_AGENT_CWD_", b"not-a-sentinel\n"],
                expected_per_push: &[b"", b"__YI_AGENT_CWD_not-a-sentinel\n"],
                expected_finish: b"",
            },
            Case {
                name: "passes_sentinel_followed_by_more_output",
                chunks: &[b"__YI_AGENT_CWD_SENTINEL__:C:\\repo\nnext line\n"],
                expected_per_push: &[b"next line\n"],
                expected_finish: b"",
            },
            // Per the new contract, any line containing the sentinel prefix
            // emits only `&line[..pos]` and drops the rest, even mid-line.
            Case {
                name: "truncates_prefix_appearing_mid_line",
                chunks: &[b"prefix __YI_AGENT_CWD_SENTINEL__:C:\\repo\n"],
                expected_per_push: &[b"prefix "],
                expected_finish: b"",
            },
            Case {
                name: "flushes_non_sentinel_remainder_at_eof",
                chunks: &[b"hello", b" world"],
                expected_per_push: &[b"", b""],
                expected_finish: b"hello world",
            },
            Case {
                name: "drops_split_partial_sentinel_prefix_at_eof",
                chunks: &[b"ok\n__YI_AG"],
                expected_per_push: &[b"ok\n"],
                expected_finish: b"",
            },
        ];
        for case in cases {
            assert_eq!(
                case.chunks.len(),
                case.expected_per_push.len(),
                "{}: per-push expectation count",
                case.name
            );
            let mut filter = CwdSentinelFilter::new();
            for (index, (chunk, expected)) in case
                .chunks
                .iter()
                .zip(case.expected_per_push.iter())
                .enumerate()
            {
                assert_eq!(
                    filter.push(chunk),
                    *expected,
                    "{}: push #{index}",
                    case.name
                );
            }
            assert_eq!(
                filter.finish(),
                case.expected_finish,
                "{}: finish",
                case.name
            );
        }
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
