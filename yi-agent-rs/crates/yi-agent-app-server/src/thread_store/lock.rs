use std::collections::HashMap;
use std::sync::Arc;

use super::*;

// ---------------------------------------------------------------------------
// 跨进程会话写锁
// ---------------------------------------------------------------------------

/// 某个 thread 的写者锁路径：`<root>/<thread-id>.lock`。
///
/// 与 `.jsonl` / `.meta.json` 平级。`list()` 只认 `.meta.json` 后缀，天然跳过它。
pub fn thread_lock_path(root: &Path, thread_id: &str) -> std::path::PathBuf {
    root.join(format!("{thread_id}.lock"))
}

/// 会话已被另一个 writer 持有。
#[derive(Debug)]
pub struct ThreadBusy {
    pub thread_id: String,
}

impl std::fmt::Display for ThreadBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "会话 {} 正被另一个 yi-agent 实例使用", self.thread_id)
    }
}

impl std::fmt::Display for ThreadLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy(e) => e.fmt(f),
            Self::Io(e) => write!(f, "无法创建会话锁文件: {e}"),
        }
    }
}

impl std::error::Error for ThreadBusy {}

impl std::error::Error for ThreadLockError {}

impl From<ThreadBusy> for ThreadLockError {
    fn from(e: ThreadBusy) -> Self {
        Self::Busy(e)
    }
}

/// 取锁失败的两种原因。**必须分开**：磁盘不可写报成「会话被占用」会让用户
/// 永远查不出原因，而「被占用」正是要提示用户去 `fork` 的那种。
#[derive(Debug)]
pub enum ThreadLockError {
    /// 另一个 writer 正持有该会话。
    Busy(ThreadBusy),
    /// 建目录 / 打开锁文件失败。这不是「被占用」，调用方应照常继续。
    Io(std::io::Error),
}

/// 持有的会话写锁。`Drop` 时关闭 `File`，内核随之释放 `flock`。
///
/// **锁文件永不删除。** 删掉会让「已打开同一 inode 的竞争者」锁在 unlinked 文件
/// 上，第三个进程新建同名文件后两者都以为持锁（见 `device_store.rs:78` 的同类说明）。
pub struct ThreadWriterLock {
    /// 只为持有 `flock` 而存在。字段名带下划线是因为从不读取。
    _file: std::fs::File,
    path: std::path::PathBuf,
}

impl Drop for ThreadWriterLock {
    fn drop(&mut self) {
        // 从进程级去重表移除自己，下一次 acquire 才会重新走内核 flock。
        if let Some(table) = PROCESS_LOCKS.get()
            && let Ok(mut table) = table.lock()
        {
            // 只有当表里那份**已经失效**时才删：若此时表项还升级得出来，
            // 说明是「表里那份 `Weak` 刚被我们 drop 触发」，删掉它是安全的；
            // 反过来若同路径已被别的 Arc 重新插入，则不能误删。
            let stale = table
                .get(&self.path)
                .map(|w| w.strong_count() == 0)
                .unwrap_or(true);
            if stale {
                table.remove(&self.path);
            }
        }
        // `_file` 在此之后 drop，内核锁随之释放。
    }
}

/// 表里存 `Weak`：存 `Arc` 会让表与锁互相持有，`ThreadWriterLock::drop`
/// 永远不触发——于是 `flock` 永不释放，同一进程内「关掉会话再打开」会
/// 一直被自己挡住（表现为 `WouldBlock`），且每条会话都泄漏一个描述符。
type LockTable = std::sync::Mutex<HashMap<PathBuf, std::sync::Weak<ThreadWriterLock>>>;

/// 进程级去重表：`flock` 按**打开文件描述**加锁，不按路径。
///
/// 同一进程内两次 `open` 同一路径会得到两个描述符，各拿一次锁互不阻塞——于是
/// 「本进程已持有」会被自己判成空闲。表挂在进程级静态量上，与
/// `group_store.rs:120` 的 `static LOCK` 同思路。
static PROCESS_LOCKS: std::sync::OnceLock<LockTable> = std::sync::OnceLock::new();

fn process_locks() -> &'static LockTable {
    PROCESS_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// 把文件锁失败分类成「被占用」或「真故障」。
///
/// 单独成函数是为了能被**直接测试**：真实路径上的非 Busy 错误（EBADF 之类）
/// 在进程里很难自然制造，而"打印后放行"正是要根除的行为——没有这条可直接驱动
/// 的分类函数，就只能靠测文件 open 失败来假装覆盖，那条路根本走不到文件锁。
pub(super) fn classify_flock_error(
    error: std::io::Error,
    thread_id: &str,
    path: &Path,
) -> ThreadLockError {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return ThreadLockError::Busy(ThreadBusy {
            thread_id: thread_id.to_string(),
        });
    }
    // 真故障（坏描述符 / 不支持的 fs）不能被误报成「会话被占用」，也**不能
    // 当作拿到锁放行**：放行等于两个进程同时写同一份历史。上抛 `Io`，由调用方
    // 决定降级（原 RPC 调用者的选择不变，driver 恢复路径则必须失败）。
    ThreadLockError::Io(std::io::Error::new(
        error.kind(),
        format!("flock failed on {}: {error}", path.display()),
    ))
}

/// 取某个 thread 的写锁。进程内幂等（同一路径返回同一个 `Arc`）。
///
/// 非阻塞：冲突立即返回 [`ThreadBusy`]，调用方决定是报错还是提示 `fork`。
pub fn acquire_thread_lock(
    root: &Path,
    thread_id: &str,
) -> Result<Arc<ThreadWriterLock>, ThreadLockError> {
    let path = thread_lock_path(root, thread_id);

    // 先查表：本进程已持有则直接返回同一个 Arc。
    // 用 `Weak::upgrade` 而非直接 clone：表项可能已随上一次 drop 失效。
    {
        let mut table = process_locks().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = table.get(&path).and_then(std::sync::Weak::upgrade) {
            return Ok(existing);
        }
        // 失效项顺手清掉，避免表无限增长。
        table.remove(&path);
    }

    std::fs::create_dir_all(root).map_err(ThreadLockError::Io)?;

    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(ThreadLockError::Io)?;

    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(ThreadLockError::Busy(ThreadBusy {
                    thread_id: thread_id.to_string(),
                }));
            }
            Err(std::fs::TryLockError::Error(error))
                if error.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(classify_flock_error(error, thread_id, &path));
            }
        }
    }

    let lock = Arc::new(ThreadWriterLock {
        _file: file,
        path: path.clone(),
    });
    process_locks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path, Arc::downgrade(&lock));
    Ok(lock)
}
