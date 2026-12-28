use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::wire::{
    Command, MAX_FRAME_BYTES, PROTOCOL_VERSION, Reply, RequestEnvelope, ResponseEnvelope,
};

/// 探活卡在哪个阶段。超时诊断必须说清「连不上」还是「连上了但不说话」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStage {
    Connect,
    Write,
    Read,
}

impl std::fmt::Display for ProbeStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeStage::Connect => write!(f, "connect"),
            ProbeStage::Write => write!(f, "write"),
            ProbeStage::Read => write!(f, "read"),
        }
    }
}

#[derive(Debug)]
pub enum ClientError {
    Io(std::io::Error),
    /// 共享预算耗尽；`stage` 说明卡在哪一步。
    Timeout {
        stage: ProbeStage,
    },
    Malformed(String),
    ProtocolVersion {
        found: u32,
        expected: u32,
    },
    RequestIdMismatch {
        found: String,
        expected: String,
    },
    FrameTooLarge {
        bytes: usize,
        limit: usize,
    },
    Truncated,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Io(error) => write!(f, "ipc io error: {error}"),
            ClientError::Timeout { stage } => {
                write!(f, "ipc probe timeout during {stage}")
            }
            ClientError::Malformed(message) => write!(f, "malformed ipc frame: {message}"),
            ClientError::ProtocolVersion { found, expected } => write!(
                f,
                "ipc protocol version mismatch: daemon sent {found}, plugin speaks {expected}"
            ),
            ClientError::RequestIdMismatch { found, expected } => {
                write!(
                    f,
                    "ipc response is for request {found}, expected {expected}"
                )
            }
            ClientError::FrameTooLarge { bytes, limit } => {
                write!(f, "ipc frame is {bytes} bytes, over the {limit}-byte limit")
            }
            ClientError::Truncated => write!(f, "ipc frame ended without a newline"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<std::io::Error> for ClientError {
    fn from(error: std::io::Error) -> Self {
        ClientError::Io(error)
    }
}

/// The socket the business daemon listens on for a given runtime directory.
///
/// 宿主现在的布局是 `<instance_home>/sockets/<canonical runtime 的 SHA-256 前
/// 16 hex>/runtime.sock`（见 [`crate::daemon_socket`]），**不再**把 socket 放在
/// runtime 目录旁、也**不再**回退到 TMPDIR。旧注释描述的直通/TMPDIR 规则会让
/// 排查者按错误地址去 lsof，所以一并删除。
///
/// 查询通道（`plugin-` 前缀、TMPDIR 回退）仍是另一套规则，见 [`crate::socket`]。
pub fn socket_path(runtime_dir: &Path) -> Result<PathBuf, crate::daemon_socket::DaemonSocketError> {
    crate::daemon_socket::daemon_socket_for(runtime_dir)
}

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_request_id() -> String {
    NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed).to_string()
}

/// Serializes one request as a single newline-terminated frame.
pub fn encode_request(request_id: &str, command: Command) -> Result<Vec<u8>, ClientError> {
    let envelope = RequestEnvelope {
        protocol_version: PROTOCOL_VERSION,
        request_id: request_id.to_owned(),
        command,
    };
    let mut frame =
        serde_json::to_vec(&envelope).map_err(|error| ClientError::Malformed(error.to_string()))?;
    if frame.len() > MAX_FRAME_BYTES {
        return Err(ClientError::FrameTooLarge {
            bytes: frame.len(),
            limit: MAX_FRAME_BYTES,
        });
    }
    frame.push(b'\n');
    Ok(frame)
}

/// Validates one response frame and returns its reply.
pub fn decode_response(line: &[u8], expected_request_id: &str) -> Result<Reply, ClientError> {
    let body = line.strip_suffix(b"\n").unwrap_or(line);
    if body.len() > MAX_FRAME_BYTES {
        return Err(ClientError::FrameTooLarge {
            bytes: body.len(),
            limit: MAX_FRAME_BYTES,
        });
    }
    let envelope: ResponseEnvelope =
        serde_json::from_slice(body).map_err(|error| ClientError::Malformed(error.to_string()))?;
    if envelope.protocol_version != PROTOCOL_VERSION {
        return Err(ClientError::ProtocolVersion {
            found: envelope.protocol_version,
            expected: PROTOCOL_VERSION,
        });
    }
    if envelope.request_id != expected_request_id {
        return Err(ClientError::RequestIdMismatch {
            found: envelope.request_id,
            expected: expected_request_id.to_owned(),
        });
    }
    Ok(envelope.result)
}

/// `Status` 的唯一有界入口：连接、写、读共享一个预算。
///
/// 只允许 Status。批量/会话创建走原有的 [`send`]（无预算），它们的返回语义
/// 不在这里改变——本次修复只针对探活无限阻塞。
pub fn send_status_with_budget(
    socket: &Path,
    budget: std::time::Duration,
) -> Result<Reply, ClientError> {
    let started = std::time::Instant::now();
    let deadline = started.checked_add(budget).ok_or_else(|| {
        ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "probe budget overflow",
        ))
    })?;
    let request_id = next_request_id();
    let request = encode_request(&request_id, Command::Status)?;
    let response = crate::status_io::exchange(socket, &request, deadline)?;
    decode_response(&response, &request_id)
}

/// Sends one request and returns the reply. One connection per request, which
/// matches how the daemon serves non-subscription traffic.
pub fn send(socket: &Path, command: Command) -> Result<Reply, ClientError> {
    let request_id = next_request_id();
    let frame = encode_request(&request_id, command)?;
    let mut stream = crate::LocalStream::connect(socket)?;
    stream.write_all(&frame)?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let read = reader.read_until(b'\n', &mut line)?;
    if read == 0 {
        return Err(ClientError::Truncated);
    }
    if !line.ends_with(b"\n") {
        return Err(ClientError::Truncated);
    }
    decode_response(&line, &request_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `encode_request` 的换行成帧与帧上限、`decode_response` 的超限拒绝：
    /// 这两条是 `wire.rs`（纯 serde 形状）与 `status_budget.rs`（真实 socket 预算）
    /// 都没有直接覆盖的分支。协议版本/请求 id/畸形 JSON 的校验已在 `status_budget.rs` 覆盖。
    #[test]
    fn client_frames_are_newline_terminated_and_size_bounded() {
        let frame = encode_request("7", Command::Status).expect("case `encode`: small frame");
        assert!(
            frame.ends_with(b"\n"),
            "case `encode`: frame must end with LF"
        );
        assert_eq!(
            frame.iter().filter(|byte| **byte == b'\n').count(),
            1,
            "case `encode`: exactly one LF"
        );
        let envelope: RequestEnvelope = serde_json::from_slice(&frame[..frame.len() - 1])
            .expect("case `encode`: valid envelope");
        assert_eq!(envelope.request_id, "7", "case `encode`: request id");
        assert_eq!(
            envelope.protocol_version, PROTOCOL_VERSION,
            "case `encode`: protocol version"
        );

        let oversized_command = Command::CreateAutonomousSession {
            objective: "x".repeat(MAX_FRAME_BYTES),
            workdir: "/w".into(),
        };
        let error = encode_request("8", oversized_command).expect_err("case `encode_oversized`");
        assert!(
            matches!(error, ClientError::FrameTooLarge { .. }),
            "case `encode_oversized`: {error:?}"
        );

        let oversized_line = vec![b'x'; MAX_FRAME_BYTES + 1];
        let error = decode_response(&oversized_line, "7").expect_err("case `decode_oversized`");
        assert!(
            matches!(error, ClientError::FrameTooLarge { .. }),
            "case `decode_oversized`: {error:?}"
        );
    }
}
