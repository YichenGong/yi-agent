//! 从托管后台进程输出中提取本机开发服务器 URL。
//!
//! Vite / Next / CRA 等 dev server 启动后会往 stdout/stderr 打印形如
//! `http://localhost:5173/` 的地址，前端「实时预览台」据此把地址栏自动填好，
//! 用户不必手抄端口。这里只认本机地址，且只认 `http://`：预览是挂在 Tauri
//! `<iframe>` 里的，放行公网域名或 https 会把攻击面扩大到主窗口的 CSP 之外。

use std::collections::HashSet;

/// 剥掉 ANSI 颜色/光标控制序列（Vite 会把 URL 染色，`\x1b[36m` 直接夹在
/// `http://` 前面）。只处理 `ESC [ ... <final byte>` 这一种最常见形式：其它
/// 序列（如 OSC）不会出现在 dev server 的常规输出里，为它们引入解析器是过度设计。
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            // 参数/中间字节之后第一个 `@`..=`~` 是终止字节。
            for nc in chars.by_ref() {
                if ('@'..='~').contains(&nc) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 从一段进程输出里提取本机可访问的 `http://` URL。
///
/// 接受 `localhost` / `127.0.0.1` / `0.0.0.0` 三种主机，其中 `0.0.0.0` 归一化为
/// `localhost`（浏览器不能直连 `0.0.0.0`）。结果去重、按**最新出现在前**排序：
/// dev server 常在同一行先打 Local 再打 Network，用户最关心最近的地址。
pub fn extract_local_urls(text: &str) -> Vec<String> {
    let clean = strip_ansi(text);
    let mut raw_matches: Vec<String> = Vec::new();
    let mut rest = clean.as_str();
    while let Some(idx) = rest.find("http://") {
        let candidate = &rest[idx..];
        let end = candidate
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | ','))
            .unwrap_or(candidate.len());
        let url = &candidate[..end];
        if let Some(after_scheme) = url.strip_prefix("http://") {
            let host_port = after_scheme.split('/').next().unwrap_or("");
            if let Some((host, port)) = host_port.split_once(':') {
                let valid_port = !port.is_empty() && port.chars().all(|c| c.is_ascii_digit());
                if valid_port && matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0") {
                    let normalized = if host == "0.0.0.0" {
                        url.replacen("http://0.0.0.0:", "http://localhost:", 1)
                    } else {
                        url.to_string()
                    };
                    raw_matches.push(normalized);
                }
            }
        }
        // 至少前进超过 `http://` 本身，避免查找在同一位置原地打转。
        rest = &candidate[end.max(7)..];
    }

    let mut seen = HashSet::new();
    let mut deduped = Vec::new();
    for url in raw_matches.into_iter().rev() {
        if seen.insert(url.clone()) {
            deduped.push(url);
        }
    }
    deduped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_vite_and_next_urls_with_ansi_codes() {
        let log = "\x1b[32m  ➜  Local:   \x1b[36mhttp://localhost:5173/\x1b[0m\n  ➜  Network: http://192.168.1.5:5173/\n";
        assert_eq!(extract_local_urls(log), vec!["http://localhost:5173/"]);
    }

    #[test]
    fn normalizes_zero_host_and_deduplicates_preserving_latest_first() {
        let log = "listening on http://127.0.0.1:3000\nready at http://0.0.0.0:5173\nagain http://127.0.0.1:3000\n";
        assert_eq!(
            extract_local_urls(log),
            vec!["http://127.0.0.1:3000", "http://localhost:5173"]
        );
    }

    #[test]
    fn ignores_non_local_and_https_hosts() {
        let log = "docs at https://vitejs.dev and http://example.com:8080";
        assert!(extract_local_urls(log).is_empty());
    }

    /// `0.0.0.0` 只在带端口时才归一化；裸主机（无端口）不是可点击的地址。
    #[test]
    fn requires_a_numeric_port() {
        assert!(extract_local_urls("http://localhost/").is_empty());
        assert!(extract_local_urls("http://localhost:abc").is_empty());
        assert_eq!(
            extract_local_urls("http://localhost:3000"),
            vec!["http://localhost:3000"]
        );
    }
}
