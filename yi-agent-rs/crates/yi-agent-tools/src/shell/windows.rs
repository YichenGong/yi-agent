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
        format!("[Console]::Out.WriteLine(\"{CWD_SENTINEL_PREFIX}\" + (Get-Location).Path); ")
    } else {
        String::new()
    };
    // `exit $yi_rc` sits AFTER the try/finally, not inside `finally`: a
    // `finally` exit would replace an explicit `exit N` from the user command,
    // while leaving it after the block lets that exit exception unwind through
    // `finally` (sentinel still written) and keep its own code.
    format!(
        "[Console]::InputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding;\ntry {{ {command} }} finally {{ $yi_rc = if ($null -ne $LASTEXITCODE) {{ $LASTEXITCODE }} elseif ($?) {{ 0 }} else {{ 1 }}; {sentinel}}}; exit $yi_rc"
    )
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
