//! 从托管后台进程输出中提取本机开发服务器 URL。
//!
//! Vite / Next / CRA 等 dev server 启动后会往 stdout/stderr 打印形如
//! `http://localhost:5173/` 的地址，前端「实时预览台」据此把地址栏自动填好，
//! 用户不必手抄端口。这里只认本机地址，且只认 `http://`：预览是挂在 Tauri
//! `<iframe>` 里的，放行公网域名或 https 会把攻击面扩大到主窗口的 CSP 之外。

use std::collections::HashSet;

/// `http://` 的长度。解析与归一化都从这里之后开始切。
const SCHEME_LEN: usize = "http://".len();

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

/// 候选串在哪个字节处结束。
///
/// `http://[::1]:5173/app` 里的 `]` 是地址本身的一部分，不能当成 `)`/`]` 边界
/// 截断——否则 IPv6 地址只剩 `http://[::1`，后续端口校验必然失败。故方括号字面量
/// 先整段跳过，再从它之后找真正的外层分隔符。
fn candidate_end(url: &str) -> usize {
    let mut index = SCHEME_LEN;
    if url[index..].starts_with('[') {
        // 只跳过**真正的**方括号字面量（`[::1]`、`[fe80::1]`）。方括号内部若含
        // 空白或换行，它就不是地址的一部分——日志里 `http://[` 换行后紧跟一行
        // `http://localhost:5173` 时，若一路找到下一行的 `]`，会把那行真地址
        // 连带吞掉。此时退回普通分隔符扫描。
        if let Some(close) = url[index..].find(']') {
            let inner = &url[index + 1..index + close];
            if !inner.is_empty() && !inner.chars().any(char::is_whitespace) {
                index += close + 1;
            }
        }
    }
    url[index..]
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | ','))
        .map_or(url.len(), |offset| index + offset)
}

/// 把一个已验证的地址里的 host 换成 `localhost`，端口/路径/查询串原样保留。
fn with_localhost_host(url: &str, host: &str) -> String {
    let tail = &url[SCHEME_LEN + host.len() + 1..];
    format!("http://localhost:{tail}")
}

/// 从一段进程输出里提取本机可访问的 `http://` URL。
///
/// 接受 `localhost` / `127.0.0.1` / `0.0.0.0` / `[::1]` 四种主机，其中
/// `0.0.0.0` 与 `[::1]` 归一化为 `localhost`（浏览器不能直连 `0.0.0.0`，而 CSP
/// 只放行 `http://localhost:*`）。端口必须是 `1..=65535`：`:0` 与 `:99999` 不是
/// 浏览器能连上的地址。候选串尾部常见的句尾标点（`.`、`;`、`:`、`!`、`?`）会被
/// 循环剥掉——终端输出里 `http://localhost:5173/.` 这种写法很常见。
///
/// 结果去重、按**最新出现在前**排序：dev server 常在同一行先打 Local 再打
/// Network，用户最关心最近的地址。
pub fn extract_local_urls(text: &str) -> Vec<String> {
    let clean = strip_ansi(text);
    let mut raw_matches: Vec<String> = Vec::new();
    let mut rest = clean.as_str();
    while let Some(idx) = rest.find("http://") {
        let candidate = &rest[idx..];
        let end = candidate_end(candidate);
        let url = candidate[..end].trim_end_matches(['.', ';', ':', '!', '?']);
        if let Some(after_scheme) = url.strip_prefix("http://") {
            let host_port = after_scheme.split('/').next().unwrap_or("");
            // `[::1]:5173` 里的冒号属地址本身，故先单独剥掉方括号字面量。
            let host_and_port = match host_port.strip_prefix('[') {
                Some(rest) => match rest.split_once(']') {
                    Some(("::1", tail)) => Some(("[::1]", tail.strip_prefix(':').unwrap_or(""))),
                    // 其它方括号字面量（`[::2]`、`[fe80::1]` 等）不是本机地址。
                    Some(_) => None,
                    None => None,
                },
                None => host_port.split_once(':'),
            };
            if let Some((host, port)) = host_and_port
                // 先要求纯十进制数字：`parse::<u16>()` 会接受前导 `+`
                // （`+5173`），而日志里那不是端口，是某种拼接噪音。
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port > 0)
                && matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]")
            {
                raw_matches.push(if matches!(host, "0.0.0.0" | "[::1]") {
                    with_localhost_host(url, host)
                } else {
                    url.to_string()
                });
            }
        }
        // 至少前进超过 `http://` 本身，避免查找在同一位置原地打转。
        rest = &candidate[end.max(SCHEME_LEN)..];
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

/// 把新发现的地址并入缓存，返回是否**真的**新增了条目。
///
/// `newly_found` 与 `existing` 都按「最新出现在前」排列（`extract_local_urls` 的
/// 输出口径）。新条目整体放在最前，因为它们都晚于缓存里的任何一条；同一条重复
/// 出现（热重载、心跳、同一行先 Local 后 Network）不算新发现。
///
/// 返回值是通知的闸门：只有真的出现此前没见过的地址时，调用方才推送
/// `process/updated`。否则高频日志会让前端不停重拉 `process/list`。
pub fn merge_detected_urls(existing: &mut Vec<String>, newly_found: Vec<String>) -> bool {
    let mut fresh: Vec<String> = Vec::new();
    for url in newly_found {
        if existing.contains(&url) || fresh.contains(&url) {
            continue;
        }
        fresh.push(url);
    }
    if fresh.is_empty() {
        return false;
    }
    fresh.extend(existing.iter().cloned());
    *existing = fresh;
    true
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

    /// 句尾标点不是地址的一部分：终端里 `http://localhost:5173/.` 这类输出很常见。
    #[test]
    fn strips_trailing_sentence_punctuation() {
        assert_eq!(
            extract_local_urls("Server ready at http://localhost:5173/."),
            vec!["http://localhost:5173/"]
        );
        assert_eq!(
            extract_local_urls("see http://127.0.0.1:3000;"),
            vec!["http://127.0.0.1:3000"]
        );
        assert_eq!(
            extract_local_urls("ready: http://localhost:4000!"),
            vec!["http://localhost:4000"]
        );
        assert_eq!(
            extract_local_urls("open http://localhost:4000?"),
            vec!["http://localhost:4000"]
        );
        assert_eq!(
            extract_local_urls("listen http://localhost:4000:"),
            vec!["http://localhost:4000"]
        );
    }

    /// 端口必须是 `1..=65535` 的真实端口：`:0` 与 `:99999` 都不是浏览器能连上的
    /// 地址，放行只会在预览台里塞一条永远打不开的候选。
    #[test]
    fn rejects_zero_and_overflow_ports() {
        assert!(extract_local_urls("http://localhost:0").is_empty());
        assert!(extract_local_urls("http://localhost:99999").is_empty());
        assert_eq!(
            extract_local_urls("http://localhost:65535"),
            vec!["http://localhost:65535"]
        );
    }

    /// 双栈 dev server 常把地址打成 `[::1]`；浏览器与 CSP 只认 `localhost`，
    /// 故与 `0.0.0.0` 同策略归一化，且路径与查询串原样保留。
    #[test]
    fn normalizes_ipv6_loopback_to_localhost() {
        assert_eq!(
            extract_local_urls("listening on http://[::1]:5173/app"),
            vec!["http://localhost:5173/app"]
        );
        assert!(
            extract_local_urls("http://[::2]:5173").is_empty(),
            "只有环回 IPv6 是本机地址"
        );
        assert_eq!(
            extract_local_urls("see [http://[::1]:3000/a?x=1]"),
            vec!["http://localhost:3000/a?x=1"],
            "外层方括号不得截断路径或查询串"
        );
    }

    /// 合并缓存与新增：只在真有新地址时返回 `true`（否则通知会变成洪水），
    /// 顺序保持「最新在前」。
    #[test]
    fn merge_detected_urls_reports_new_and_preserves_latest_first() {
        let mut cached = vec![
            "http://localhost:3000".to_string(),
            "http://localhost:5173".to_string(),
        ];
        assert!(
            !merge_detected_urls(
                &mut cached,
                vec![
                    "http://localhost:3000".to_string(),
                    "http://localhost:5173".to_string()
                ]
            ),
            "重复看到同一批地址不是新发现"
        );
        assert_eq!(
            cached,
            vec!["http://localhost:3000", "http://localhost:5173"]
        );

        assert!(merge_detected_urls(
            &mut cached,
            vec![
                "http://localhost:8080".to_string(),
                "http://localhost:3000".to_string()
            ]
        ));
        assert_eq!(
            cached,
            vec![
                "http://localhost:8080",
                "http://localhost:3000",
                "http://localhost:5173"
            ],
            "新地址在前，旧条目保持原有顺序"
        );

        assert!(
            !merge_detected_urls(&mut cached, Vec::new()),
            "没有新增时不得报告新发现"
        );
    }

    /// 端口必须是纯十进制数字：`parse::<u16>()` 会接受前导 `+`，但 `+5173`
    /// 不是端口，是拼接噪音，放行会在预览台里塞一条打不开的候选。
    #[test]
    fn rejects_signed_ports() {
        assert!(extract_local_urls("http://localhost:+5173").is_empty());
        assert!(extract_local_urls("http://localhost:-5173").is_empty());
        assert_eq!(
            extract_local_urls("http://localhost:5173"),
            vec!["http://localhost:5173"]
        );
    }

    /// 残缺的 `http://[`（没有闭合方括号，或方括号里是空白）不得把扫描器带过
    /// 下一行：日志跨行时它后面那行真地址必须照样被提取出来。
    #[test]
    fn unclosed_ipv6_bracket_does_not_swallow_the_next_line() {
        let log = "truncated http://[\nready at http://localhost:5173\n";
        assert_eq!(
            extract_local_urls(log),
            vec!["http://localhost:5173"],
            "残缺方括号不得吞掉后续行的真地址"
        );
    }
}
