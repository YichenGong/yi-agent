//! Tracing 初始化：文件始终记录 + 可选 stderr 输出。
//!
//! - 文件：每次启动写入独立文件 `~/.yi-agent/trace/session-YYYYMMDD-HHMMSS.jsonl`，
//!   一个 session 对应一个文件，不会交错。
//! - stderr：由 `YI_LOG` 环境变量控制（如 `debug`、`trace`、`warn`），不设则不输出到 stderr。
//!
//! 返回的 `_guard` 必须存活到程序结束，否则会丢失未刷新的日志。

use std::fs::{File, OpenOptions};
use std::path::PathBuf;

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

/// 初始化 tracing，返回的 guard 必须保活到程序结束。
pub fn init(debug: bool) -> tracing_appender::non_blocking::WorkerGuard {
    let trace_dir = trace_dir();
    let _ = std::fs::create_dir_all(&trace_dir);

    let filename = format!("session-{}.jsonl", chrono_local_timestamp());
    let filepath = trace_dir.join(filename);

    let file: File = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&filepath)
        .unwrap_or_else(|e| {
            eprintln!(
                "warning: failed to open trace file {}: {e}",
                filepath.display()
            );
            File::create(std::path::Path::new("/dev/null")).unwrap()
        });

    let (file_writer, guard) = tracing_appender::non_blocking(file);

    let file_layer = tracing_subscriber::fmt::layer()
        .json()
        .with_writer(file_writer)
        .with_filter(EnvFilter::new(file_filter(debug)));

    let registry = tracing_subscriber::registry().with(file_layer);

    // YI_LOG 控制 stderr 输出级别
    if let Ok(level) = std::env::var("YI_LOG") {
        let stderr_layer = tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_target(true)
            .with_filter(EnvFilter::new(level));
        registry.with(stderr_layer).init();
    } else {
        registry.init();
    }

    tracing::info!(
        trace_file = %filepath.display(),
        stderr_level = %std::env::var("YI_LOG").unwrap_or_else(|_| "(off)".to_string()),
        version = crate::build_info::VERSION,
        build_kind = crate::build_info::BUILD_KIND,
        "tracing initialized"
    );

    guard
}

/// 文件日志的 EnvFilter 字符串。
/// `debug=false` 时仅记录 info 及以上;`debug=true` 时额外放开核心 crate 的 debug 日志,
/// 用于记录发给 LLM 的消息内容和 LLM 返回的内容。
fn file_filter(debug: bool) -> &'static str {
    if debug {
        "info,yi_agent_core=debug,yi_agent_llm=debug"
    } else {
        "info"
    }
}

fn trace_dir() -> PathBuf {
    yi_agent_store::paths::trace_dir().unwrap_or_else(|| PathBuf::from(".yi-agent").join("trace"))
}

/// 生成 UTC 时间戳字符串 `YYYYMMDD-HHMMSS`（用于日志文件名排序）。
fn chrono_local_timestamp() -> String {
    chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_format_matches_expected_pattern() {
        let ts = chrono_local_timestamp();
        let bytes = ts.as_bytes();
        assert_eq!(bytes.len(), 15, "unexpected timestamp: {ts}");
        assert_eq!(bytes[8], b'-', "unexpected timestamp: {ts}");
        for (i, &b) in bytes.iter().enumerate() {
            if i != 8 {
                assert!(b.is_ascii_digit(), "non-digit at {i} in {ts}");
            }
        }
    }

    #[test]
    fn file_filter_debug_false_returns_info_only() {
        assert_eq!(file_filter(false), "info");
    }

    #[test]
    fn file_filter_debug_true_includes_core_and_llm_debug() {
        let filter = file_filter(true);
        assert!(filter.contains("yi_agent_core=debug"), "filter: {filter}");
        assert!(filter.contains("yi_agent_llm=debug"), "filter: {filter}");
        assert!(filter.contains("info"), "filter: {filter}");
    }
}
