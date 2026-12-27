//! TUI color themes: semantic slots + terminal background detection.

use ratatui::style::Color;

/// Which terminal background the theme was picked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiThemeKind {
    Dark,
    Light,
}

/// Semantic color slots. Renderers never name a raw ANSI color: they ask for a
/// role (`fg_muted`, `accent`, ...) so the same code reads correctly on both a
/// light and a dark terminal.
///
/// Values are `Rgb` on purpose. ANSI slots (`Color::DarkGray`) resolve to
/// whatever the terminal's palette says, which is exactly why the old TUI went
/// unreadable on light backgrounds: the same SGR 90 is near-invisible on one
/// theme and correct on another.
#[derive(Debug, Clone, Copy)]
pub struct TuiTheme {
    pub kind: TuiThemeKind,
    /// Body foreground. Used where a foreground must be explicit (e.g. text on
    /// the input stripe), not to paint over the terminal default.
    pub fg: Color,
    /// Secondary: tool-result summaries, trace steps, popup empty states.
    pub fg_muted: Color,
    /// Faintest: model name, fold hints, "已略去 N 条更早的历史".
    pub fg_faint: Color,
    /// Emphasis: inline code, math, slash menu, "发消息>".
    pub accent: Color,
    /// In progress / advisory.
    pub warn: Color,
    /// Failure / denial / cancellation.
    pub danger: Color,
    /// Success / completion.
    pub success: Color,
    /// Raised surface background (popup cards, trace panels).
    ///
    /// Deliberately only a hair above the page: it is meant to give popups an
    /// edge, not to read as a distinct band. Do **not** use it for the input
    /// card — see [`Self::input_bg`].
    pub bg_raised: Color,
    /// Input card background. Must read as a clearly distinct band against the
    /// page, unlike `bg_raised`.
    ///
    /// The dark value is the pre-2026-10-31 `Indexed(240)`, restored at the
    /// user's request ("same strength as the old one"). The light value is the
    /// visually equivalent gray: the old `#585858` on a white page left body
    /// text at 2.32:1, which is exactly the defect
    /// `2026-10-31-tui-light-terminal-theme-design.md` removed.
    pub input_bg: Color,
    /// Selected row foreground / background.
    pub sel_fg: Color,
    pub sel_bg: Color,
    /// Cursor. Rendering uses REVERSED, so these only matter where a solid
    /// block is needed.
    ///
    /// Nothing reads them yet: the cursor is drawn with REVERSED, which needs no
    /// colors. They exist so a future solid-block cursor has theme-controlled
    /// values instead of a fresh hardcoded white/black pair.
    //
    // Not redundant in this crate: `yi-agent` is a binary, so a `pub`
    // field is still unreachable from outside and `dead_code` warns.
    #[allow(dead_code)]
    pub cursor_fg: Color,
    #[allow(dead_code)]
    pub cursor_bg: Color,
}

impl TuiTheme {
    /// Equivalent to the historical look, with the faint grays lightened: the
    /// old `DarkGray` (#585858) was only 2.34:1 on a dark background.
    pub const DARK: TuiTheme = TuiTheme {
        kind: TuiThemeKind::Dark,
        fg: Color::Rgb(0xe4, 0xe4, 0xe4),       // 13.11:1 on #1e1e1e
        fg_muted: Color::Rgb(0xb2, 0xb2, 0xb2), //  7.86:1
        fg_faint: Color::Rgb(0x8c, 0x8c, 0x8c), //  4.96:1
        accent: Color::Rgb(0x5f, 0xd7, 0xd7),   //  9.68:1
        warn: Color::Rgb(0xe3, 0xc5, 0x6b),     //  9.90:1
        danger: Color::Rgb(0xff, 0x7b, 0x72),   //  6.61:1
        success: Color::Rgb(0x7e, 0xe7, 0x87),  // 10.85:1
        bg_raised: Color::Rgb(0x2a, 0x2a, 0x2a), // 1.16 vs #1e1e1e
        input_bg: Color::Rgb(0x58, 0x58, 0x58), // 2.34 vs #1e1e1e; fg 5.60:1
        sel_fg: Color::Rgb(0xff, 0xff, 0xff),   //  5.06:1 on sel_bg
        sel_bg: Color::Rgb(0x2f, 0x6f, 0xbf),
        cursor_fg: Color::Rgb(0x1e, 0x1e, 0x1e),
        cursor_bg: Color::Rgb(0xe4, 0xe4, 0xe4),
    };

    /// Re-picked values, not an inversion: inverting the dark palette yields
    /// pure black on pure white and blows the contrast budget.
    pub const LIGHT: TuiTheme = TuiTheme {
        kind: TuiThemeKind::Light,
        fg: Color::Rgb(0x1f, 0x1f, 0x1f),       // 16.48:1 on #ffffff
        fg_muted: Color::Rgb(0x4a, 0x4a, 0x4a), //  8.86:1
        fg_faint: Color::Rgb(0x6b, 0x6b, 0x6b), //  5.33:1
        accent: Color::Rgb(0x0a, 0x6b, 0x6b),   //  6.31:1
        warn: Color::Rgb(0x7a, 0x5c, 0x00),     //  6.25:1
        danger: Color::Rgb(0xa0, 0x18, 0x18),   //  7.96:1
        success: Color::Rgb(0x14, 0x69, 0x1f),  //  6.84:1
        bg_raised: Color::Rgb(0xed, 0xed, 0xed), // 1.17 vs #ffffff
        input_bg: Color::Rgb(0xb9, 0xb9, 0xb9), // 1.96 vs #ffffff; fg 8.40:1
        sel_fg: Color::Rgb(0xff, 0xff, 0xff),   //  6.44:1 on sel_bg
        sel_bg: Color::Rgb(0x1f, 0x5f, 0xa8),
        cursor_fg: Color::Rgb(0xff, 0xff, 0xff),
        cursor_bg: Color::Rgb(0x1f, 0x1f, 0x1f),
    };

    pub fn of(kind: TuiThemeKind) -> TuiTheme {
        match kind {
            TuiThemeKind::Dark => TuiTheme::DARK,
            TuiThemeKind::Light => TuiTheme::LIGHT,
        }
    }
}

/// WCAG 2.1 relative luminance of an sRGB color.
///
/// `Color::Reset` and the ANSI palette slots have no fixed sRGB value; they are
/// approximated as mid-gray so the math stays total instead of panicking.
#[cfg_attr(windows, allow(dead_code))] // OSC 11 path is unix-only
pub(crate) fn relative_luminance(color: Color) -> f32 {
    fn channel(v: u8) -> f32 {
        let v = v as f32 / 255.0;
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    let (r, g, b) = match color {
        Color::Rgb(r, g, b) => (r, g, b),
        // Not used by any theme slot; a neutral value keeps callers total.
        _ => (0x80, 0x80, 0x80),
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// The normalized `light`/`dark` override, if `value` is one.
///
/// Single source of truth for "is this a valid override": `detect_theme_kind`
/// uses it for its decision table and `detect_theme_from_terminal` uses it to
/// decide whether the 200ms probe can be skipped. Duplicating the check would
/// let a third accepted value be added in one place only, silently re-arming a
/// pointless probe wait.
fn override_kind(value: &str) -> Option<TuiThemeKind> {
    match value.trim().to_ascii_lowercase().as_str() {
        "light" => Some(TuiThemeKind::Light),
        "dark" => Some(TuiThemeKind::Dark),
        _ => None,
    }
}

/// Resolve the theme from an explicit override and/or a raw OSC 11 reply.
///
/// Pure so the decision table is testable without a terminal. Precedence:
/// valid env override, then the reply's luminance, then `Dark`.
#[cfg_attr(windows, allow(dead_code))] // OSC 11 path is unix-only
pub fn detect_theme_kind(env_override: Option<&str>, reply: Option<&str>) -> TuiThemeKind {
    let normalized = env_override.map(str::trim).map(str::to_ascii_lowercase);
    let normalized = normalized.as_deref();
    if let Some(kind) = normalized.and_then(override_kind) {
        return kind;
    }
    // An empty override is not a typo worth warning about.
    if let Some(value) = normalized.filter(|value| !value.is_empty()) {
        tracing::warn!(
            value = %value,
            "ignoring unknown YI_AGENT_THEME; falling back to background detection"
        );
    }

    let Some(parsed) = reply.and_then(|r| parse_osc11_reply(r.as_bytes())) else {
        return TuiThemeKind::Dark;
    };
    if relative_luminance(Color::Rgb(parsed.0, parsed.1, parsed.2)) > 0.5 {
        TuiThemeKind::Light
    } else {
        TuiThemeKind::Dark
    }
}

/// Parse `ESC ] 11 ; rgb:RRRR/GGGG/BBBB <ST|BEL>` into 8-bit components.
///
/// Accepts 1- to 4-digit hex per channel (the xterm protocol allows any width
/// in that range; xterm itself writes 4) and both `ST` and `BEL` terminators.
///
/// The `ESC ] 11 ;` preamble is optional: callers that only keep the `rgb:`
/// tail can pass that too, so the decision is made on the `rgb:` marker
/// (`rgba:` also accepted) rather than on the wire preamble.
#[cfg_attr(windows, allow(dead_code))] // OSC 11 path is unix-only
pub fn parse_osc11_reply(bytes: &[u8]) -> Option<(u8, u8, u8)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let body = text
        .split_once("rgb:")
        .or_else(|| text.split_once("rgba:"))
        .map(|(_, rest)| rest)?;
    // Strip the trailing ST (ESC \) / BEL / C1 ST, and any stray bytes that
    // follow the reply in a batched read.
    let body = body.split(['\x1b', '\x07', '\u{9c}']).next()?.trim();

    let mut parts = body.split('/');
    let mut channel = || -> Option<u8> {
        let raw = parts.next()?.trim();
        if raw.is_empty() || raw.len() > 4 || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(raw, 16).ok()?;
        // `ffff` → 255 and `ff` → 255: scale by the width actually written.
        let scale = 16u32.pow(raw.len() as u32) - 1;
        Some(((value * 255 + scale / 2) / scale) as u8)
    };
    Some((channel()?, channel()?, channel()?))
}

/// Detect the terminal background, falling back to `Dark` on any failure.
///
/// Must run in raw mode (see the OSC 11 note in
/// `docs/superpowers/specs/2026-10-31-tui-light-terminal-theme-design.md`
/// §3.3): without it the tty line-buffers and the reply never arrives.
///
/// Never writes to stdout/stderr on a failure path: a stray byte during TUI
/// startup corrupts the frame.
pub fn detect_theme_from_terminal() -> TuiThemeKind {
    let env_override = std::env::var("YI_AGENT_THEME").ok();
    if let Some(kind) = env_override.as_deref().and_then(override_kind) {
        // A valid override needs no probe: skip the 200ms wait entirely.
        return kind;
    }
    #[cfg(windows)]
    {
        detect_theme_windows()
    }
    #[cfg(not(windows))]
    {
        let reply = query_osc11();
        detect_theme_kind(env_override.as_deref(), reply.as_deref())
    }
}

/// Windows system-theme detection: registry `AppsUseLightTheme`, then
/// `COLORFGBG`, then `Dark`.
///
/// Windows has no OSC 11 probe (`poll_readable` is unix-only), so ask the
/// system instead: `AppsUseLightTheme` is the DWORD the Windows light/dark
/// toggle writes, and `COLORFGBG` covers terminals that export it (mintty,
/// WSL interop shells). `Dark` is the last resort, matching the historical
/// default.
#[cfg(windows)]
fn detect_theme_windows() -> TuiThemeKind {
    if let Some(value) = windows_apps_use_light_theme() {
        return theme_from_apps_use_light_theme(value);
    }
    std::env::var("COLORFGBG")
        .ok()
        .and_then(|value| theme_from_colorfgbg(&value))
        .unwrap_or(TuiThemeKind::Dark)
}

/// Map the Windows `AppsUseLightTheme` DWORD to a theme kind.
///
/// `1` = light, `0` = dark. Any non-zero value counts as light so a future
/// boolean encoding cannot silently flip a light system to dark.
#[cfg_attr(not(windows), allow(dead_code))]
fn theme_from_apps_use_light_theme(value: u32) -> TuiThemeKind {
    if value != 0 {
        TuiThemeKind::Light
    } else {
        TuiThemeKind::Dark
    }
}

/// Parse `COLORFGBG` (`"fg;bg"`, e.g. `"15;0"` or `"0;15"`) into a theme kind.
///
/// The de-facto convention (urxvt, konsole, mintty) puts the background index
/// last. Of the 16 xterm palette slots, `7` (light gray) and the bright
/// `9..=15` are light backgrounds; `0..=6` and `8` (dark gray) are dark
/// backgrounds. An unparseable value yields `None` so the caller falls back
/// to `Dark`.
#[cfg_attr(not(windows), allow(dead_code))]
fn theme_from_colorfgbg(value: &str) -> Option<TuiThemeKind> {
    let background = value.rsplit(';').next()?.trim();
    let index: u8 = background.parse().ok()?;
    Some(if index == 7 || index >= 9 {
        TuiThemeKind::Light
    } else {
        TuiThemeKind::Dark
    })
}

/// Read `HKCU\...\Themes\Personalize\AppsUseLightTheme`, or `None` when the
/// key is missing / unreadable (e.g. older Windows builds).
#[cfg(windows)]
fn windows_apps_use_light_theme() -> Option<u32> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `subkey` / `value` are live NUL-terminated UTF-16 buffers, `data`
    // is a live DWORD and `size` states its exact byte length, so the API
    // writes at most that DWORD; `pdwtype` is null (we don't need the type).
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    (status == ERROR_SUCCESS).then_some(data)
}

/// `poll` for readability on a raw fd, bounded to `timeout_ms`.
///
/// `Some(true)` = readable, `Some(false)` = nothing yet (also what `EINTR`
/// maps to: no data arrived, keep looping), `None` = the wait itself failed or
/// the platform has no `poll`, in which case the caller falls back to `Dark`.
///
/// Platform-gated on purpose: `libc::poll` does not exist on Windows, and this
/// module is not otherwise unix-only.
#[cfg(unix)]
fn poll_readable(fd: libc::c_int, timeout_ms: libc::c_int) -> Option<bool> {
    let mut pollfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pollfd` is one initialized entry and nfds is 1, so poll reads
    // and writes exactly that element.
    let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
    if ready >= 0 {
        return Some(ready > 0);
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::Interrupted {
        return Some(false);
    }
    tracing::warn!(%error, "OSC 11 probe poll failed");
    None
}

/// No `libc::poll` here: report "cannot wait" so the probe is skipped and the
/// caller keeps the `Dark` default.
#[cfg(not(unix))]
fn poll_readable(_fd: libc::c_int, _timeout_ms: libc::c_int) -> Option<bool> {
    None
}

/// fd 0 where `libc` names it; libc's windows-msvc build does not.
#[cfg(unix)]
const STDIN_FD: libc::c_int = libc::STDIN_FILENO;
#[cfg(not(unix))]
const STDIN_FD: libc::c_int = 0;

/// Read one byte straight from fd 0. `Ok(None)` means EOF.
///
/// This deliberately bypasses `std::io::Stdin`: that handle is a
/// `BufReader<StdinRaw>` with an 8 KiB buffer, so a 1-byte `read` takes the
/// `fill_buf()` path and pulls *every* pending byte into userspace while fd 0
/// becomes empty. The next `poll` would then see no data and spin to the
/// deadline, throwing away a perfectly good OSC 11 reply.
#[cfg(unix)]
fn read_stdin_byte() -> std::io::Result<Option<u8>> {
    let mut byte = 0u8;
    // SAFETY: `byte` is one writable byte and the count is 1, so the kernel
    // writes at most that byte.
    let read = unsafe { libc::read(STDIN_FD, &mut byte as *mut u8 as *mut libc::c_void, 1) };
    if read == 0 {
        return Ok(None);
    }
    if read < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some(byte))
}

/// Unreachable in practice (`poll_readable` never reports readable without a
/// `poll`), kept so the probe body type-checks on every platform.
#[cfg(not(unix))]
fn read_stdin_byte() -> std::io::Result<Option<u8>> {
    Ok(None)
}

/// Ask the terminal for its background color, bounded to 200ms.
///
/// Returns the raw reply text for `detect_theme_kind`. `None` on timeout, on a
/// non-tty, or when the terminal does not implement OSC 11.
///
/// Uses `libc::poll`/`libc::read` on fd 0 rather than `crossterm::event::poll`
/// / `read` (which *consumes* the reply byte, so a following `Read` would block
/// past the 200ms budget) and rather than `std::io::Stdin` (whose `BufReader`
/// desynchronizes our reader from `poll`; see `read_stdin_byte`).
#[allow(dead_code)] // Reached only through `detect_theme_from_terminal`.
fn query_osc11() -> Option<String> {
    use std::io::{IsTerminal, Write};

    const BUDGET: std::time::Duration = std::time::Duration::from_millis(200);
    const POLL_SLICE_MS: u128 = 10;
    const MAX_REPLY_BYTES: usize = 256;

    if !cfg!(unix) {
        // Without `poll`/`read` on fd 0 the reply could never be collected, so
        // do not even ask: a written query would land in the input queue
        // unread and show up later as phantom input.
        tracing::warn!("OSC 11 probe is unsupported on this platform; assuming dark");
        return None;
    }

    if !std::io::stdin().is_terminal() {
        return None;
    }

    {
        // The one legal stdout write in this module; exempted from the
        // scan in `probe_failure_writes_nothing`.
        let stdout = std::io::stdout(); // theme-guard: allow: OSC 11 query
        let mut out = stdout.lock();
        if out.write_all(b"\x1b]11;?\x1b\\").is_err() || out.flush().is_err() {
            tracing::warn!("OSC 11 probe could not write the query");
            return None;
        }
    }

    let deadline = std::time::Instant::now() + BUDGET;
    let mut collected: Vec<u8> = Vec::new();

    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            tracing::warn!("OSC 11 probe timed out; assuming a dark background");
            return None;
        }
        // Poll in short slices so a terminal that ignores OSC 11 cannot hang
        // startup, and so the deadline is honoured even if poll overshoots.
        let remaining = deadline.saturating_duration_since(now);
        let slice_ms = remaining.as_millis().clamp(1, POLL_SLICE_MS) as libc::c_int;

        match poll_readable(STDIN_FD, slice_ms) {
            Some(true) => {}
            Some(false) => continue,
            None => return None,
        }

        let byte = match read_stdin_byte() {
            // EOF: the tty went away mid-probe, nothing more will arrive.
            Ok(Some(byte)) => byte,
            Ok(None) => return None,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                tracing::warn!(%error, "OSC 11 probe read failed");
                return None;
            }
        };

        // Cap before pushing so the buffer never exceeds the bound.
        if collected.len() >= MAX_REPLY_BYTES {
            tracing::warn!("OSC 11 probe overshot {MAX_REPLY_BYTES} bytes; giving up");
            return None;
        }
        // C1 ST (0x9c) also terminates. A bare 0x9c is invalid standalone
        // UTF-8, so it must not enter the buffer or `String::from_utf8` below
        // would reject a valid reply; a UTF-8-encoded U+009C (c2 9c) is kept
        // and stripped by `parse_osc11_reply`.
        if byte == 0x9c {
            if collected.last() == Some(&0xc2) {
                collected.push(byte);
            }
            break;
        }
        collected.push(byte);

        // BEL terminates; ST is ESC \ (the ESC itself is just accumulated).
        if byte == 0x07 || (byte == b'\\' && collected.len() >= 2) {
            break;
        }
    }

    String::from_utf8(collected)
        .inspect_err(|error| tracing::warn!(%error, "OSC 11 probe reply was not UTF-8"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_themes_meet_contrast_floor() {
        // Every foreground slot must clear WCAG AA body text (4.5:1) against the
        // background it is assumed to sit on.
        for (theme, assumed_bg) in [
            (TuiTheme::DARK, Color::Rgb(0x1e, 0x1e, 0x1e)),
            (TuiTheme::LIGHT, Color::Rgb(0xff, 0xff, 0xff)),
        ] {
            for (name, fg) in [
                ("fg", theme.fg),
                ("fg_muted", theme.fg_muted),
                ("fg_faint", theme.fg_faint),
                ("accent", theme.accent),
                ("warn", theme.warn),
                ("danger", theme.danger),
                ("success", theme.success),
            ] {
                let ratio = contrast_ratio(fg, assumed_bg);
                assert!(
                    ratio >= 4.5,
                    "{:?} {name} is only {ratio:.2}:1 on the assumed background",
                    theme.kind
                );
            }
        }
    }

    #[test]
    fn raised_surface_is_distinguishable() {
        // Popup cards only need a hair of separation; they are borders, not
        // bands. The input card has its own, much stronger, slot below.
        assert!(contrast_ratio(TuiTheme::DARK.bg_raised, Color::Rgb(0x1e, 0x1e, 0x1e)) >= 1.15);
        assert!(contrast_ratio(TuiTheme::LIGHT.bg_raised, Color::Rgb(0xff, 0xff, 0xff)) >= 1.15);
    }

    /// The input card must read as an obvious band. `bg_raised` at 1.16 looked
    /// invisible on a real terminal whose page was `#282c34` rather than the
    /// assumed `#1e1e1e` (only 1.025 there), which is the bug this slot fixes.
    #[test]
    fn input_card_is_clearly_distinguishable() {
        let dark = contrast_ratio(TuiTheme::DARK.input_bg, Color::Rgb(0x1e, 0x1e, 0x1e));
        let light = contrast_ratio(TuiTheme::LIGHT.input_bg, Color::Rgb(0xff, 0xff, 0xff));
        assert!(dark >= 1.9, "dark input card is only {dark:.2}:1");
        assert!(light >= 1.9, "light input card is only {light:.2}:1");
    }

    /// The dark card restores the pre-2026-10-31 `Indexed(240)` look at the
    /// user's request ("same strength as the old one").
    #[test]
    fn dark_input_card_restores_the_old_band_strength() {
        let old = contrast_ratio(Color::Rgb(0x58, 0x58, 0x58), Color::Rgb(0x1e, 0x1e, 0x1e));
        let now = contrast_ratio(TuiTheme::DARK.input_bg, Color::Rgb(0x1e, 0x1e, 0x1e));
        assert!(
            (now - old).abs() < 0.05,
            "dark card is {now:.2}:1, old band was {old:.2}:1"
        );
    }

    #[test]
    fn selection_text_is_readable() {
        for theme in [TuiTheme::DARK, TuiTheme::LIGHT] {
            let ratio = contrast_ratio(theme.sel_fg, theme.sel_bg);
            assert!(ratio >= 4.5, "{:?} selection is {ratio:.2}:1", theme.kind);
        }
    }

    #[test]
    fn body_text_on_raised_surface_is_readable() {
        for theme in [TuiTheme::DARK, TuiTheme::LIGHT] {
            let ratio = contrast_ratio(theme.fg, theme.bg_raised);
            assert!(
                ratio >= 4.5,
                "{:?} body-on-raised is {ratio:.2}:1",
                theme.kind
            );
        }
    }

    #[test]
    fn body_text_on_input_card_is_readable() {
        for theme in [TuiTheme::DARK, TuiTheme::LIGHT] {
            let ratio = contrast_ratio(theme.fg, theme.input_bg);
            assert!(
                ratio >= 4.5,
                "{:?} body-on-input-card is {ratio:.2}:1",
                theme.kind
            );
        }
    }

    #[test]
    fn of_maps_kind_to_the_matching_constant() {
        assert_eq!(TuiTheme::of(TuiThemeKind::Dark).kind, TuiThemeKind::Dark);
        assert_eq!(TuiTheme::of(TuiThemeKind::Light).kind, TuiThemeKind::Light);
        assert_eq!(TuiTheme::of(TuiThemeKind::Light).fg, TuiTheme::LIGHT.fg);
    }

    #[test]
    fn env_var_overrides_probe() {
        // Even if the terminal says dark, an explicit override wins.
        assert_eq!(
            detect_theme_kind(Some("light"), Some("rgb:1e1e/1e1e/1e1e")),
            TuiThemeKind::Light
        );
        assert_eq!(
            detect_theme_kind(Some("dark"), Some("rgb:ffff/ffff/ffff")),
            TuiThemeKind::Dark
        );
    }

    #[test]
    fn env_var_is_trimmed_and_case_insensitive() {
        assert_eq!(
            detect_theme_kind(Some("  LIGHT  "), None),
            TuiThemeKind::Light
        );
        assert_eq!(detect_theme_kind(Some("Dark"), None), TuiThemeKind::Dark);
    }

    #[test]
    fn invalid_env_var_falls_through_to_probe() {
        // A typo must not lock the user into the wrong theme silently; fall
        // through to the terminal's own answer.
        assert_eq!(
            detect_theme_kind(Some("purple"), Some("rgb:ffff/ffff/ffff")),
            TuiThemeKind::Light
        );
        assert_eq!(
            detect_theme_kind(Some("purple"), Some("rgb:1e1e/1e1e/1e1e")),
            TuiThemeKind::Dark
        );
    }

    #[test]
    fn osc11_reply_parsed_as_light() {
        assert_eq!(
            parse_osc11_reply(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"),
            Some((0xff, 0xff, 0xff))
        );
        assert_eq!(
            detect_theme_kind(None, Some("rgb:ffff/ffff/ffff")),
            TuiThemeKind::Light
        );
    }

    #[test]
    fn osc11_reply_parsed_as_dark() {
        assert_eq!(
            detect_theme_kind(None, Some("rgb:1e1e/1e1e/1e1e")),
            TuiThemeKind::Dark
        );
    }

    #[test]
    fn osc11_bel_terminator_is_accepted() {
        // xterm answers with BEL instead of ST depending on the version.
        assert_eq!(
            parse_osc11_reply(b"\x1b]11;rgb:0000/0000/0000\x07"),
            Some((0x00, 0x00, 0x00))
        );
    }

    #[test]
    fn four_digit_components_are_scaled() {
        // `rgb:ffff/ffff/ffff` is 4 hex digits per channel, not 2.
        assert_eq!(
            parse_osc11_reply(b"\x1b]11;rgb:8080/8080/8080\x1b\\"),
            Some((0x80, 0x80, 0x80))
        );
        assert_eq!(
            parse_osc11_reply(b"\x1b]11;rgb:ff/ff/ff\x1b\\"),
            Some((0xff, 0xff, 0xff))
        );
    }

    #[test]
    fn apps_use_light_theme_maps_nonzero_to_light() {
        // Windows writes 1 for the light toggle and 0 for dark; any non-zero
        // counts as light so a future encoding cannot flip a light system.
        assert_eq!(theme_from_apps_use_light_theme(1), TuiThemeKind::Light);
        assert_eq!(theme_from_apps_use_light_theme(0), TuiThemeKind::Dark);
        assert_eq!(theme_from_apps_use_light_theme(2), TuiThemeKind::Light);
    }

    #[test]
    fn colorfgbg_reads_the_background_index() {
        // The convention puts the background index last.
        assert_eq!(theme_from_colorfgbg("15;0"), Some(TuiThemeKind::Dark));
        assert_eq!(theme_from_colorfgbg("0;15"), Some(TuiThemeKind::Light));
        assert_eq!(theme_from_colorfgbg("0;7"), Some(TuiThemeKind::Light));
        assert_eq!(theme_from_colorfgbg("0;8"), Some(TuiThemeKind::Dark));
        assert_eq!(theme_from_colorfgbg("0;9"), Some(TuiThemeKind::Light));
    }

    #[test]
    fn unparseable_colorfgbg_yields_none() {
        assert_eq!(theme_from_colorfgbg(""), None);
        assert_eq!(theme_from_colorfgbg("garbage"), None);
        assert_eq!(theme_from_colorfgbg("0;not-a-number"), None);
    }

    #[test]
    fn probe_timeout_falls_back_to_dark() {
        // No reply at all: startup must not hang or panic.
        assert_eq!(detect_theme_kind(None, None), TuiThemeKind::Dark);
    }

    /// The failure paths must leave stdout untouched (spec §4.2, §3.7).
    ///
    /// The invariant is about *stdout*, not about the returned `Option`: a
    /// library that bare-writes a line lands inside the frame being drawn and
    /// smears the input stripe (`docs/bug-list.md:101`).
    ///
    /// A real fd 1 capture is not reachable from a test without an unsafe
    /// process-global swap of the stdout handle, and it would not work anyway:
    /// libtest installs its own fd 1 redirect, so a raw `poll` on fd 1 sees
    /// nothing even when code writes to stdout (verified with a manual
    /// `write_all(b"leaked")` mutation). So the claim is pinned from two sides,
    /// neither of which pretends to be a capture:
    ///
    /// 1. Runtime: exercise the failure paths a test process can reach — stdin
    ///    is not a tty under `cargo test`, so `query_osc11` bails before the
    ///    query — and assert the deterministic no-reply outcome. This proves
    ///    the path is entered and returns cleanly; it does *not* prove fd 1
    ///    stayed quiet, which is exactly why prong 2 exists.
    /// 2. Static: production `theme.rs` names no write channel to fd 1/2 —
    ///    no `print!`/`println!`/`eprint!`/`eprintln!`/`dbg!`, no
    ///    `stdout()`/`stderr()`, no `STDOUT_FILENO`/`STDERR_FILENO`. The one
    ///    legal stdout write, the 6-byte OSC 11 query, is a greppable
    ///    `theme-guard: allow` (the same escape hatch `tui_theme_guard.rs`
    ///    uses). `tracing::warn!` is the only reporting channel on failure
    ///    paths; it goes to the file layer (`tracing_init.rs:38`), not to a
    ///    terminal.
    #[test]
    #[cfg(unix)]
    fn probe_failure_writes_nothing() {
        use std::io::IsTerminal;

        // Prong 1: the reachable failure path runs and is deterministic.
        assert!(
            !std::io::stdin().is_terminal(),
            "this test relies on a non-tty stdin; under a tty the probe \
             legitimately writes the OSC 11 query first"
        );
        assert_eq!(query_osc11(), None, "non-tty stdin must yield no reply");
        let env = std::env::var("YI_AGENT_THEME").ok();
        assert_eq!(
            detect_theme_from_terminal(),
            // A reply is impossible without a tty, so the pure decision table
            // predicts the full result; comparing against it keeps the
            // assertion valid when the environment carries an override.
            detect_theme_kind(env.as_deref(), None)
        );

        // Prong 2: static, over production code only — the test module is cut
        // up front, so this test cannot match its own literals.
        let production = include_str!("theme.rs")
            .split("mod tests {")
            .next()
            .expect("theme.rs opens a test module");
        let banned: Vec<String> = ["print", "eprint", "println", "eprintln", "dbg"]
            .into_iter()
            .map(|stem| format!("{stem}!"))
            .chain(
                ["stdout()", "stderr()", "STDOUT_FILENO", "STDERR_FILENO"]
                    .into_iter()
                    .map(str::to_string),
            )
            .collect();
        let allowed = "theme-guard: allow";
        let found: Vec<(usize, &str)> = production
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.contains(allowed))
            .filter(|(_, line)| banned.iter().any(|needle| line.contains(needle.as_str())))
            .map(|(number, line)| (number + 1, line.trim()))
            .collect();
        assert!(
            found.is_empty(),
            "theme.rs must not write straight to fd 1/2; use tracing::warn!:{found:#?}"
        );
    }

    #[test]
    fn unparseable_reply_falls_back_to_dark() {
        assert_eq!(detect_theme_kind(None, Some("garbage")), TuiThemeKind::Dark);
        assert_eq!(
            detect_theme_kind(None, Some("rgb:zz/zz/zz")),
            TuiThemeKind::Dark
        );
    }

    #[test]
    fn mid_gray_lands_on_the_dark_side() {
        // Threshold is luminance > 0.5. #808080 is ~0.216, so it must be Dark:
        // a grayish terminal should keep the historical look rather than flip
        // to a light theme with weak contrast.
        assert_eq!(
            detect_theme_kind(None, Some("rgb:8080/8080/8080")),
            TuiThemeKind::Dark
        );
    }

    /// WCAG 2.1 contrast ratio. Local (12 lines) instead of pulling a palette
    /// crate: we only need relative luminance of two sRGB colors.
    fn contrast_ratio(a: Color, b: Color) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }
}
