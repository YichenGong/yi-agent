//! Windows 版一次自述命令的进程身份与收口。
//!
//! 与 Unix 版职责相同，但机制换成 Windows 原生的两件工具：
//!
//! - **Job Object**：自述进程与它拉起的后台后代都进入同一个 job，
//!   `TerminateJobObject` 一次收口整棵树。受限环境下分配/加入 job 失败时
//!   降级为直接 `child.kill()` 并记 warning——**不**能假称整棵树已被托管。
//! - **双读线程 + 有界 `mpsc`**：Windows 没有 `poll`/`O_NONBLOCK` 意义上的
//!   「无数据即返回」，所以 stdout/stderr 各起一个阻塞读线程，把 8KiB 块送进
//!   `sync_channel(16)`（约 128KiB 背压）。[`WindowsPipe`] 用 `try_recv`
//!   把「暂时没有数据」报成 `WouldBlock`，把「写端全关」报成 EOF，恰好满足
//!   [`super::drain_once`] 的状态机。

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::win_job::WinJob;

use super::{DescribeError, ObservedExit};

/// 读线程每次从管道读多少字节。与 `drain_once` 的固定缓冲一致。
const READER_CHUNK_BYTES: usize = 8 * 1024;
/// 每根流在线程间最多排队多少块（约 128KiB），防止插件狂写时无限吃内存。
const READER_QUEUE_DEPTH: usize = 16;
/// 收口时等读线程退出的总上限。树已确认终止时正常情况下读线程立刻
/// 拿到 EOF；只有逃逸的后代仍握着管道写端才会卡住，绝不能无限等。
const READER_JOIN_DEADLINE: Duration = Duration::from_secs(2);

/// 一个输出读线程，外加它的完成信号。
///
/// `done` 的发送端被移进线程，线程循环结束时发 `()`（panic 时随栈展开
/// drop，`recv_timeout` 得到 `Disconnected`）。收口时用它做有界等待，
/// 不会因为卡在管道上的线程把 `cleanup()` 永远挂住。
struct ReaderHandle {
    join: JoinHandle<()>,
    done: mpsc::Receiver<()>,
}

/// 一次自述的直接子进程、其 Job Object 与输出读端。`Drop` 兜底收口。
pub(super) struct ChildSession {
    /// 直接子进程。`None` 表示已经被 `finish` 回收。
    child: Option<Child>,
    /// 托管整棵进程树的 Job Object；`None` 表示降级为直接杀子进程。
    job: Option<WinJob>,
    /// 已观察到的退出状态；重复观察返回同一份。
    observed_exit: Option<ObservedExit>,
    /// `finish` 是否已经跑过（幂等，且 Drop 不会补第二刀）。
    finished: bool,

    pub(super) stdout: Option<WindowsPipe>,
    pub(super) stderr: Option<WindowsPipe>,

    readers: Vec<ReaderHandle>,
}

impl ChildSession {
    pub(super) fn spawn(command: &str) -> Result<Self, DescribeError> {
        let mut command = Command::new(command);
        command
            .arg("manifest")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // 挂起 spawn：子进程在进 Job Object 之前一步也不能跑，否则它抢先
        // 拉起的后代不在 job 里，收口就收不到（spawn -> assign 竞态）。
        crate::win_job::configure_suspended_no_window(&mut command);
        let mut child = command.spawn().map_err(|source| DescribeError::Io {
            stage: "spawn the plugin",
            source,
        })?;

        // 创建 job、按 pid 分配、再恢复主线程。helper 在分配/恢复失败时会把
        // 仍挂起的子进程杀掉并返回错误——此时子进程已经死了，绝不能继续
        // 用一个死进程冒充已启动的插件；创建 job 失败则会降级为无 job 继续
        // 运行（`Ok(None)`），只杀直接子进程。
        let job = crate::win_job::adopt_suspended_child(&mut child, true).map_err(|source| {
            DescribeError::Io {
                stage: "adopt the plugin into a Job Object",
                source,
            }
        })?;
        if job.is_none() {
            tracing::warn!(
                "could not create a Job Object for the plugin; falling back to killing only the direct child"
            );
        }

        // spawn 成功之后**立刻**进 guard：后续任何一步失败都走同一套清理。
        let mut session = Self {
            child: Some(child),
            job,
            observed_exit: None,
            finished: false,
            stdout: None,
            stderr: None,
            readers: Vec::new(),
        };

        let taken = (|| -> Result<(), DescribeError> {
            let child = session.child.as_mut().expect("just spawned");
            let stdout = child.stdout.take().ok_or_else(|| DescribeError::Io {
                stage: "take the plugin stdout pipe",
                source: io::Error::other("stdout was not captured as a pipe"),
            })?;
            let stderr = child.stderr.take().ok_or_else(|| DescribeError::Io {
                stage: "take the plugin stderr pipe",
                source: io::Error::other("stderr was not captured as a pipe"),
            })?;
            let (stdout_pipe, stdout_reader) = spawn_reader(stdout, "stdout")?;
            session.readers.push(stdout_reader);
            let (stderr_pipe, stderr_reader) = spawn_reader(stderr, "stderr")?;
            session.readers.push(stderr_reader);
            session.stdout = Some(stdout_pipe);
            session.stderr = Some(stderr_pipe);
            Ok(())
        })();

        if let Err(primary) = taken {
            // 与正常出口共用 combine：主因保留，清理诊断只做附注。
            let cleanup = session.finish();
            return Err(match cleanup {
                Ok(()) => primary,
                Err(cleanup) => DescribeError::WithCleanup {
                    primary: Box::new(primary),
                    cleanup: super::cleanup_message(cleanup),
                },
            });
        }
        Ok(session)
    }

    /// 观察退出。结果缓存，重复调用返回同一份。
    pub(super) fn observe(&mut self) -> Result<Option<ObservedExit>, DescribeError> {
        if self.finished {
            return Ok(self.observed_exit);
        }
        if let Some(exit) = self.observed_exit {
            return Ok(Some(exit));
        }
        let Some(child) = self.child.as_mut() else {
            return Ok(self.observed_exit);
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                let exit = ObservedExit {
                    code: status.code(),
                    signal: None,
                };
                self.observed_exit = Some(exit);
                Ok(Some(exit))
            }
            Ok(None) => Ok(None),
            Err(source) => Err(DescribeError::Io {
                stage: "wait for the plugin",
                source,
            }),
        }
    }

    /// 一次性收口：先终止 job 里的整棵进程树，再回收直接子进程。
    pub(super) fn finish(&mut self) -> Result<(), DescribeError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.cleanup()
    }

    fn cleanup(&mut self) -> Result<(), DescribeError> {
        let mut failures: Vec<String> = Vec::new();
        let observed = self.observed_exit.is_some();
        let mut tree_terminated = false;

        // 1. Job Object 一次终止整棵树（包含直接子进程与它拉起的后代）。
        //    成功与否都在这里丢弃 job handle；KILL_ON_JOB_CLOSE 是第二道保险。
        if let Some(job) = self.job.take() {
            match job.terminate(1) {
                Ok(()) => tree_terminated = true,
                Err(source) => failures.push(format!(
                    "could not terminate the plugin job object: {source}"
                )),
            }
        }

        // 2. 关掉本地读端，让读线程在下一次发送时发现接收端已走并退出。
        self.stdout = None;
        self.stderr = None;

        // 3. 未观察到退出、且整棵树没被 job 收掉时，定向杀直接子进程补刀。
        let mut confirmed_dead = observed || tree_terminated;
        if !confirmed_dead && let Some(child) = self.child.as_mut() {
            match child.kill() {
                Ok(()) => confirmed_dead = true,
                Err(_) => {
                    // 杀失败可能只是「它已经退出了」：一次 try_wait 确认。
                    if let Ok(Some(_)) = child.try_wait() {
                        confirmed_dead = true;
                    }
                }
            }
        }

        // 4. 读线程：有界等待，绝不能被逃逸的句柄永久挂住。只有确认整棵树
        //    已经死掉才尝试 join——否则后代可能仍握着管道写端。即便树已确认
        //    终止，也只在 READER_JOIN_DEADLINE 内等完成信号；到期仍未完成的
        //    读线程 detach 并留 warning。
        let readers = std::mem::take(&mut self.readers);
        if tree_terminated {
            let deadline = Instant::now() + READER_JOIN_DEADLINE;
            for reader in readers {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match reader.done.recv_timeout(remaining) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                        if reader.join.join().is_err() {
                            tracing::warn!("plugin output reader thread panicked during cleanup");
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        tracing::warn!(
                            "plugin output reader thread did not finish within {:?}; detaching it",
                            READER_JOIN_DEADLINE
                        );
                        drop(reader.join);
                    }
                }
            }
        } else if !readers.is_empty() {
            tracing::warn!(
                readers = readers.len(),
                "plugin process tree termination was not confirmed; detaching output readers"
            );
            for reader in readers {
                drop(reader.join);
            }
        }

        // 5. 回收直接子进程。确认已死才阻塞 wait，否则只做一次非阻塞尝试。
        if let Some(mut child) = self.child.take() {
            if confirmed_dead {
                loop {
                    match child.wait() {
                        Ok(_) => break,
                        Err(source) if source.kind() == io::ErrorKind::Interrupted => continue,
                        Err(source) => {
                            failures.push(format!("could not reap the plugin process: {source}"));
                            break;
                        }
                    }
                }
            } else {
                match child.try_wait() {
                    Ok(Some(_)) => {}
                    Ok(None) => failures.push(
                        "the plugin process did not exit after the cleanup signal".to_string(),
                    ),
                    Err(source) if source.kind() == io::ErrorKind::Interrupted => failures
                        .push("the plugin process could not be confirmed as reaped".to_string()),
                    Err(source) => {
                        failures.push(format!("could not reap the plugin process: {source}"));
                    }
                }
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(DescribeError::CleanupFailed(failures.join("; ")))
        }
    }
}

impl Drop for ChildSession {
    fn drop(&mut self) {
        // 兜底：正常路径已经 finish 过，这里是唯一剩下的出口（例如 panic 展开）。
        if self.finished {
            return;
        }
        self.finished = true;
        // 清理失败只 warn，绝不 panic——不覆盖正在展开的 panic，也不会二次展开。
        if let Err(error) = self.cleanup() {
            tracing::warn!(
                error = %super::cleanup_message(error),
                "plugin manifest description cleanup failed while unwinding"
            );
        }
    }
}

/// 一根管道在宿主侧的有界读端。
///
/// `drain_once` 只理解 `Read` 的三种结果：`Ok(n)` 有数据、`Ok(0)` EOF、
/// `WouldBlock` 暂时无数据。`try_recv` 的四种状态必须分别映射到它们，
/// 尤其不能把 `Empty`（线程暂时没读到）说成 `Ok(0)`——那会让状态机误判 EOF。
pub(super) struct WindowsPipe {
    receiver: mpsc::Receiver<io::Result<Vec<u8>>>,
    pending: Vec<u8>,
    pending_offset: usize,
    eof: bool,
}

impl WindowsPipe {
    fn new(receiver: mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            receiver,
            pending: Vec::new(),
            pending_offset: 0,
            eof: false,
        }
    }

    fn take_pending(&mut self, buffer: &mut [u8]) -> usize {
        let available = &self.pending[self.pending_offset..];
        let take = buffer.len().min(available.len());
        buffer[..take].copy_from_slice(&available[..take]);
        self.pending_offset += take;
        if self.pending_offset == self.pending.len() {
            self.pending.clear();
            self.pending_offset = 0;
        }
        take
    }
}

impl Read for WindowsPipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.pending_offset < self.pending.len() {
            return Ok(self.take_pending(buffer));
        }
        if self.eof {
            return Ok(0);
        }
        match self.receiver.try_recv() {
            Ok(Ok(chunk)) => {
                self.pending = chunk;
                self.pending_offset = 0;
                Ok(self.take_pending(buffer))
            }
            Ok(Err(source)) => {
                self.eof = true;
                Err(source)
            }
            Err(TryRecvError::Empty) => Err(io::Error::from(io::ErrorKind::WouldBlock)),
            Err(TryRecvError::Disconnected) => {
                self.eof = true;
                Ok(0)
            }
        }
    }
}

fn spawn_reader(
    pipe: impl Read + Send + 'static,
    name: &str,
) -> Result<(WindowsPipe, ReaderHandle), DescribeError> {
    let (sender, receiver) = mpsc::sync_channel::<io::Result<Vec<u8>>>(READER_QUEUE_DEPTH);
    let (done_sender, done_receiver) = mpsc::channel::<()>();
    let reader = std::thread::Builder::new()
        .name(format!("plugin-{name}-reader"))
        .spawn(move || {
            let mut pipe = pipe;
            let mut buffer = [0_u8; READER_CHUNK_BYTES];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        if sender.send(Ok(buffer[..read].to_vec())).is_err() {
                            // 接收端已经丢弃（收口或主流程退出）：停止读取。
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
            // 完成信号：正常退出或被丢弃时发送；panic 时 sender 随栈展开
            // drop，收口端得到 Disconnected，同样视为结束。
            let _ = done_sender.send(());
        })
        .map_err(|source| DescribeError::Io {
            stage: "start the plugin output reader",
            source,
        })?;
    Ok((
        WindowsPipe::new(receiver),
        ReaderHandle {
            join: reader,
            done: done_receiver,
        },
    ))
}
