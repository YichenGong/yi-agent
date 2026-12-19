//! Status 探活的 Named Pipe IO：连接、写、读共享同一个 deadline。
//!
//! 与 Unix 版不同，Windows 没有 `poll`；`LocalStream` 按调用超时处理
//! `WouldBlock`。这里用 1ms 的短睡循环反复检查共享 deadline，保证
//! 「单次阻塞不越过总预算、重试不延长截止时间」。

use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use yi_agent_store::deadline::Deadline;
use yi_agent_store::ipc::transport::LocalStream;

use crate::client::{ClientError, ProbeStage};

/// 非阻塞等待的轮询间隔。与 store 的 Windows deadline 等待保持一致。
const WAIT_SLICE: Duration = Duration::from_millis(1);

/// 用同一个 deadline 执行一次「写完整一帧 + 读完整一帧」。
pub(super) fn exchange(
    socket: &Path,
    request: &[u8],
    deadline: Instant,
) -> Result<Vec<u8>, ClientError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(ClientError::Timeout {
            stage: ProbeStage::Connect,
        });
    }
    let budget = Deadline::after(remaining);
    let mut stream = LocalStream::connect_with_deadline(socket, &budget).map_err(|error| {
        let error = match error {
            yi_agent_store::ipc::IpcError::Io(error) => error,
            other => std::io::Error::other(other.to_string()),
        };
        if error.kind() == ErrorKind::TimedOut || Instant::now() >= deadline {
            ClientError::Timeout {
                stage: ProbeStage::Connect,
            }
        } else {
            ClientError::Io(error)
        }
    })?;
    stream.set_nonblocking(true)?;
    write_all(&mut stream, request, deadline)?;
    read_one_frame(&mut stream, deadline)
}

fn remaining_or_timeout(deadline: Instant, stage: ProbeStage) -> Result<Duration, ClientError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(ClientError::Timeout { stage });
    }
    Ok(remaining)
}

fn write_all(stream: &mut LocalStream, bytes: &[u8], deadline: Instant) -> Result<(), ClientError> {
    let mut offset = 0;
    while offset < bytes.len() {
        remaining_or_timeout(deadline, ProbeStage::Write)?;
        match stream.write(&bytes[offset..]) {
            Ok(0) => {
                return Err(ClientError::Io(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "socket accepted zero bytes",
                )));
            }
            Ok(written) => offset += written,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let remaining = remaining_or_timeout(deadline, ProbeStage::Write)?;
                std::thread::sleep(WAIT_SLICE.min(remaining));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(ClientError::Io(error)),
        }
    }
    Ok(())
}

fn read_one_frame(stream: &mut LocalStream, deadline: Instant) -> Result<Vec<u8>, ClientError> {
    let mut buffer = Vec::new();
    let mut chunk = vec![0_u8; 4096];
    loop {
        remaining_or_timeout(deadline, ProbeStage::Read)?;
        let read = match stream.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let remaining = remaining_or_timeout(deadline, ProbeStage::Read)?;
                std::thread::sleep(WAIT_SLICE.min(remaining));
                continue;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(ClientError::Io(error)),
        };
        if read == 0 {
            return Err(ClientError::Truncated);
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
            let body_len = index + 1;
            if body_len - 1 > crate::wire::MAX_FRAME_BYTES {
                return Err(ClientError::FrameTooLarge {
                    bytes: body_len - 1,
                    limit: crate::wire::MAX_FRAME_BYTES,
                });
            }
            return Ok(buffer[..body_len].to_vec());
        }
        if buffer.len() > crate::wire::MAX_FRAME_BYTES {
            return Err(ClientError::FrameTooLarge {
                bytes: buffer.len(),
                limit: crate::wire::MAX_FRAME_BYTES,
            });
        }
    }
}
