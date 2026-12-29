//! TUI 侧的会话存储封装。
//!
//! 只做三件事：持锁、把一轮的产物写进 `.jsonl`、把 `/clear` `/compact`
//! 翻译成存储层操作。所有真正的落盘语义都在 `ThreadStore`，这里不重复实现。

use std::path::Path;
use std::sync::Arc;

use yi_agent_app_server::thread_store::{
    OpeningUserPrompt, ThreadLockError, ThreadMeta, ThreadMode, ThreadStore, ThreadWriterLock,
    TurnLine, TurnRecordInput, UsageTotals, acquire_thread_lock, now_millis, prepare_turn_record,
};
use yi_agent_core::Message;

use crate::turn_log::TurnLogOutput;

/// 打开既有会话时的失败原因。
///
/// 三种必须分开：`Busy` 提示用户去 `fork`，`NotFound` 提示用 `threads` 看看
/// 有哪些会话，`Io` 是真正的磁盘问题。
#[derive(Debug)]
pub enum OpenError {
    /// 另一个 writer 持有该会话。
    Busy(String),
    /// 会话不存在。
    NotFound(String),
    Io(std::io::Error),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Busy(m) => write!(f, "{m}"),
            OpenError::NotFound(id) => write!(f, "找不到会话 {id}"),
            OpenError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// resume 时带给新 session 的用量基线。
///
/// 两个字段都要：只带 prompt 会让恢复后的判据少算上一轮回复；只带 input 会在
/// Anthropic 原生通道上漏掉缓存命中部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SeedUsage {
    pub prompt_total_tokens: u32,
    pub output_tokens: u32,
}

impl SeedUsage {
    fn from_turn_usage(usage: &yi_agent_app_server::thread_store::TurnUsage) -> Self {
        Self {
            // 旧日志没有派生字段时回退到 input_tokens（与今天的口径完全一致）。
            prompt_total_tokens: usage.prompt_total_tokens.unwrap_or(usage.input_tokens),
            output_tokens: usage.output_tokens,
        }
    }
}

/// resume 时一次性取出的种子：转录 + 用量 + 会话元信息。
///
/// 收成结构而不是四元组：`load_seed_with_meta` 的四个返回值里两对都是
/// `Option<String>`，裸元组调用点极易把 `model_ref` 与 `reasoning_effort` 写反，
/// 且类型检查发现不了（同为 `Option<String>`）。命名字段让读侧自解释。
pub(crate) struct SeedWithMeta {
    pub messages: Vec<Message>,
    pub usage: Option<SeedUsage>,
    /// 用户上次选中的清单显示名。
    pub model_ref: Option<String>,
    /// 上次的 effort 会话覆盖（七档之一）。
    pub reasoning_effort: Option<String>,
}

/// TUI 进程持有的会话句柄：store + 锁 + id。
pub struct TuiSessionStore {
    store: ThreadStore,
    thread_id: String,
    /// 只要本进程在写这个 thread 就持有。字段名带下划线是因为从不读取——
    /// 它的作用是活到 `TuiSessionStore` drop。
    _lock: Arc<ThreadWriterLock>,
    /// 已落盘轮次的累计用量，供 `Translator::new` 的 baseline 用。
    baseline: UsageTotals,
}

impl TuiSessionStore {
    /// 新建会话：立刻写 meta 并持锁。
    ///
    /// 不建 meta 的话 `--last` 永远看不到终端建的会话；不持锁的话等于给别的
    /// 进程留了后门。两件事必须一起做。
    /// Create a new conversation and record the sandbox it runs under.
    ///
    /// The baseline is written here, not derived later: this is the only moment
    /// the invoking configuration is known to be the one the conversation
    /// actually started with.
    pub fn create_new(
        workdir: &Path,
        model: &str,
        mode: ThreadMode,
        sandbox: yi_agent_tools::SandboxMode,
        sandbox_promotable: bool,
    ) -> std::io::Result<Self> {
        let store = ThreadStore::new(workdir);
        let thread_id = format!("thread-{}", uuid::Uuid::new_v4());
        let now = now_millis();
        let meta = ThreadMeta {
            thread_id: thread_id.clone(),
            cwd: workdir.to_string_lossy().to_string(),
            model: model.to_string(),
            created_at: now,
            updated_at: now,
            title: None,
            permission_mode: mode,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: Some(
                yi_agent_app_server::session_sandbox::SandboxBaseline::from_parts(
                    sandbox,
                    sandbox_promotable,
                ),
            ),
        };
        store.create(&meta)?;
        let lock = acquire_thread_lock(store.root(), &thread_id)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(Self {
            store,
            thread_id,
            _lock: lock,
            baseline: UsageTotals::default(),
        })
    }

    /// 打开既有会话：载入并用其累计用量作为 baseline。
    ///
    /// 持锁失败与不存在是两回事，必须区分——前者提示 fork，后者提示 threads。
    pub fn open(workdir: &Path, thread_id: &str) -> Result<Self, OpenError> {
        let store = ThreadStore::new(workdir);
        let loaded = store
            .load(thread_id)
            .map_err(OpenError::Io)?
            .ok_or_else(|| OpenError::NotFound(thread_id.to_string()))?;

        let lock = acquire_thread_lock(store.root(), thread_id).map_err(|e| match e {
            ThreadLockError::Busy(busy) => OpenError::Busy(busy.to_string()),
            ThreadLockError::Io(io) => OpenError::Io(io),
        })?;

        Ok(Self {
            store,
            thread_id: thread_id.to_string(),
            _lock: lock,
            baseline: loaded.totals,
        })
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub fn baseline_totals(&self) -> UsageTotals {
        self.baseline
    }

    /// 一轮结束后的落盘。失败由调用方记日志，不阻断对话。
    ///
    /// 组装统一交给 `thread_store::prepare_turn_record`：补齐队首
    /// `Item::UserMessage`（`user-<uuid>`）、修复悬空 `tool_use`、拼
    /// `TurnLine::Turn`，与 `app-server` 同一条口径。此前这里手拼条目，
    /// 漏了未配对工具调用修复。
    pub fn append_turn(&self, turn: &TurnLogOutput, messages: &[Message]) -> std::io::Result<()> {
        let prepared = prepare_turn_record(TurnRecordInput {
            opening_user: Some(OpeningUserPrompt {
                item_id: format!("user-{}", uuid::Uuid::new_v4()),
                text: &turn.prompt,
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            }),
            completed_items: turn.completed_items.clone(),
            messages: messages.to_vec(),
            // 与 `ThreadMeta.preserve_thinking` 的默认值一致：跨轮保留思考块。
            preserve_thinking: true,
            usage: turn.usage.clone(),
            usage_total: turn.usage_total.clone(),
            turn_id: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        });
        if prepared.repaired_unpaired_tool_uses > 0 {
            eprintln!(
                "[yi-agent] repaired {} unpaired tool_use block(s) before persisting thread {}",
                prepared.repaired_unpaired_tool_uses, self.thread_id
            );
        }
        self.store.append_turn(&self.thread_id, &prepared.record)
    }

    /// 更新 `updated_at` 并在标题为空时用首轮 prompt 兜底。
    ///
    /// 用既有的 `touch` 而不是自己拼标题：`title_from` 与 `first_user_text`
    /// 都是 crate 私有，CLI 调不到；而且 `touch` 还处理了 `is_lead_meta` 不写
    /// 标题这条规则。
    pub fn touch(&self, first_prompt: &str) -> std::io::Result<()> {
        let _ = self.store.touch(&self.thread_id, Some(first_prompt))?;
        Ok(())
    }

    /// 记录一次用户输入时间戳，使 `--last` / `threads` 与桌面端按 `sort_key()` 同口径排序。
    ///
    /// `touch` 只推进 `updated_at`，而改标题/改配置同样会刷新它；把「最近一次真实
    /// 输入」单独记进 `last_input_at`，`ThreadMeta::sort_key()` 才会优先它，后台
    /// 元信息刷新就抢不走「最近会话」。失败由调用方记日志，不阻断对话。
    pub fn mark_input(&self) -> std::io::Result<()> {
        let _ = self.store.mark_input(&self.thread_id)?;
        Ok(())
    }

    /// 落盘一次 `/model` 切换：会话覆盖显示名与生效 model 串同一次原子写。
    ///
    /// 只写元信息，**不**调 `mark_input`：切换模型不是用户输入，伪造
    /// `last_input_at` 会让 `--last` / `threads` 把一次配置变更误当成新对话。
    pub fn set_model(&self, model_ref: Option<&str>, model: &str) -> std::io::Result<()> {
        self.store.set_model(&self.thread_id, model_ref, model)
    }

    /// 落盘一次 `/effort` 切换（`None` = 清覆盖，回落条目默认）。
    ///
    /// 与 [`Self::set_model`] 同理：只动元信息，不伪造输入时间戳。
    pub fn set_reasoning_effort(&self, effort: Option<&str>) -> std::io::Result<()> {
        self.store.set_reasoning_effort(&self.thread_id, effort)
    }

    /// `/clear`：删对话记录 + 清 partial + 递增 `content_epoch` + 清空
    /// `last_item_id` 游标。
    ///
    /// 三步顺序固定在 `ThreadStore::clear_history` 单一真源里，与 `app-server`
    /// 的 `SessionCommand::Clear` 共用。`content_epoch` 递增让客户端全量重同步；
    /// 游标必须清掉，否则 `thread/listAll` 继续报已被删除的 item id。
    /// 与原先的 `?` 语义一致：`truncate` 失败直接返回，meta 收尾若有错误则返回
    /// 第一个错误。
    pub fn clear(&self) -> std::io::Result<()> {
        let report = self.store.clear_history(&self.thread_id)?;
        if let Some(e) = report.bump_epoch_error {
            return Err(e);
        }
        if let Some(e) = report.clear_last_item_id_error {
            return Err(e);
        }
        Ok(())
    }

    /// `/compact`：只换上下文，不写 items。
    ///
    /// items 为空是**故意的**：`/compact` 不改变用户可见的内容集合，回放时
    /// 不该多出一段。这条与 `thread/compact` 的落盘口径一致。
    pub fn compact(&self, new_messages: &[Message]) -> std::io::Result<()> {
        self.store.append_turn(
            &self.thread_id,
            &TurnLine::Turn {
                items: Vec::new(),
                usage: None,
                usage_total: None,
                messages: new_messages.to_vec(),
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )
    }

    /// 载入可种进新 `Session` 的转录，并带上恢复所需的会话元信息
    /// （`model_ref` / `reasoning_effort`）。
    ///
    /// 用 `forkable_messages` 截断，而不是整份 messages：会话末尾若停在
    /// 「assistant 发了 tool_use 但 tool_result 还没回来」的半轮，整份种子
    /// 会让下一轮请求带上一个没有配对结果的 tool_use——API 直接 400。
    /// 同一函数 fork 也在用，两处共享一条截断规则。
    ///
    /// 返回的 `SeedUsage` 让 auto-compact 在 resume 后的首轮即生效，
    /// 不必等到第一次真实测量。转录、用量与元信息取自**同一次**
    /// `ThreadStore::load`：分开读会多走一趟 SQLite，两次读之间会话还可能被
    /// 另一进程改动。
    ///
    /// TUI 的 `run_resume` / `run_fork` 与 headless `run --resume` 共用这一个
    /// 入口——任何一处绕过它去读裸转录，都会让该入口静默丢掉会话级模型 / effort。
    pub fn load_seed_with_meta(&self) -> std::io::Result<SeedWithMeta> {
        let loaded = self
            .store
            .load(&self.thread_id)?
            .ok_or_else(|| std::io::Error::other("thread disappeared"))?;
        let session = yi_agent_core::Session::from_messages(loaded.messages);
        Ok(SeedWithMeta {
            messages: yi_agent_core::forkable_messages(&session),
            usage: loaded.usage.as_ref().map(SeedUsage::from_turn_usage),
            model_ref: loaded.meta.model_ref,
            reasoning_effort: loaded.meta.reasoning_effort,
        })
    }

    /// 回放用：返回落盘的 items 与是否有崩溃残留的轮次。
    ///
    /// 与 `load_seed` 分开：种子要的是可发给 provider 的转录，回放要的是
    /// 用户可见的条目，两者不是同一份数据。
    pub fn load_for_replay(
        &self,
    ) -> std::io::Result<yi_agent_app_server::thread_store::LoadedThread> {
        self.store
            .load(&self.thread_id)?
            .ok_or_else(|| std::io::Error::other("thread disappeared"))
    }

    /// 这份会话是否已有值得 resume 的内容。
    ///
    /// 刚启动就退出的空会话不该提示「你可以 resume」——那条命令恢复出来仍是
    /// 空的，提示它只会让用户白跑一趟。`items` 与 `messages` 都要看：`/compact`
    /// 写的是 `items: []` + 压缩后的 `messages`，此时屏幕上没有新条目但上下文
    /// 确实存在。
    pub fn has_resumable_content(&self) -> std::io::Result<bool> {
        let loaded = self.load_for_replay()?;
        Ok(!loaded.items.is_empty() || !loaded.messages.is_empty())
    }

    /// 把崩溃残留的 checkpoint 升格进主日志。
    ///
    /// resume 必须做：采纳的 partial 是那一轮唯一的持久副本，不 append 就返回，
    /// 用户下一条消息的 turn-start checkpoint 会原子覆盖同一文件，该轮 items
    /// 永久丢失，而 session 上下文仍「记得」它们，造成 item 与上下文不一致。
    ///
    /// 返回 `true` 表示确实升格了。
    pub fn promote_pending(&self) -> std::io::Result<bool> {
        self.store.promote_partial(&self.thread_id)
    }

    #[cfg(test)]
    fn load_for_test(&self) -> std::io::Result<yi_agent_app_server::thread_store::LoadedThread> {
        Ok(self
            .store
            .load(&self.thread_id)?
            .expect("thread should exist"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_core::Role;

    /// 一轮的落盘输入（无已完成条目、无用量）。用户消息由
    /// `prepare_turn_record` 按 `prompt` 补齐，测试不再自己拼 `Item`。
    fn turn(prompt: &str) -> TurnLogOutput {
        TurnLogOutput {
            prompt: prompt.to_string(),
            completed_items: Vec::new(),
            usage: None,
            usage_total: None,
        }
    }

    /// 有界轮询重开一个刚刚 `drop` 过的会话。
    ///
    /// `drop` 只关掉本进程那个描述符，内核释放 `flock` 与 `close()` 之间没有
    /// 同步语义。本职位的偶发来源更具体：**测试并行时的 fork**。同模块的
    /// `second_open_of_same_thread_is_busy` 会 `spawn` 子进程，fork 会复制
    /// **所有线程**持有的描述符——包括别的测试正持有的那把锁。子进程 `exec`
    /// 之前内核认为锁仍被持有，于是紧随 `drop` 的非阻塞 `open` 偶发拿到
    /// `Busy`。实测：单线程跑 26 次零失败；并行满载 15 次偶发 1~3 次失败；
    /// 只跑 `session_store::tests` 20 次零失败，跑整个测试二进制才出现，
    /// 据此定位为释放时序而非逻辑错误（同 `docs/bug-list.md` 里
    /// `yi-agent-kanban-runner` `lease.rs` 的已知同类问题）。
    ///
    /// 只改测试：产品语义（冲突即 `Busy`，不阻塞）不动。
    fn reopen_within_a_bounded_wait(dir: &std::path::Path, id: &str) -> TuiSessionStore {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match TuiSessionStore::open(dir, id) {
                Ok(store) => return store,
                Err(OpenError::Busy(_)) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(other) => panic!("重开会话失败: {other}"),
            }
        }
    }

    #[test]
    fn create_new_writes_meta_and_holds_lock() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "claude-test",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        assert!(store.thread_id().starts_with("thread-"));

        // meta 必须已落盘，否则 `--last` 看不到终端建的会话
        let meta_path = dir
            .path()
            .join(".yi-agent")
            .join("threads")
            .join(format!("{}.meta.json", store.thread_id()));
        assert!(meta_path.exists(), "create_new 必须立刻写 meta");

        // 锁文件必须存在
        let lock_path = dir
            .path()
            .join(".yi-agent")
            .join("threads")
            .join(format!("{}.lock", store.thread_id()));
        assert!(lock_path.exists());
    }

    #[test]
    fn append_then_reopen_restores_items_and_messages() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        let id = store.thread_id().to_string();

        let messages = vec![Message {
            role: Role::User,
            content: vec![yi_agent_core::ContentBlock::Text("hello".into())],
        }];
        store.append_turn(&turn("hello"), &messages).unwrap();
        store.touch("hello").unwrap();
        drop(store);

        let reopened = reopen_within_a_bounded_wait(dir.path(), &id);
        let loaded = reopened.load_for_test().unwrap();
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.meta.title.as_deref(), Some("hello"));
    }

    #[test]
    fn clear_empties_the_log_but_keeps_the_meta() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        let id = store.thread_id().to_string();
        store.append_turn(&turn("x"), &[]).unwrap();

        store.clear().unwrap();

        let loaded = store.load_for_test().unwrap();
        assert!(loaded.items.is_empty(), "truncate 后 items 必须为空");
        let meta_path = dir
            .path()
            .join(".yi-agent")
            .join("threads")
            .join(format!("{id}.meta.json"));
        assert!(meta_path.exists(), "meta 必须保留");
        assert_eq!(loaded.meta.content_epoch, 1, "content_epoch 必须递增");
    }

    /// `/clear` 必须把 `last_item_id` 游标也清掉。
    ///
    /// `app-server` 的 `SessionCommand::Clear` 早就这么做：清空后游标还指着已被
    /// 删除的 item id，`thread/listAll` 会继续报陈旧锚点。CLI 此前只做
    /// `truncate` + `bump_content_epoch`，漏了这一步。
    #[test]
    fn clear_resets_the_last_item_id_cursor() {
        let dir = tempfile::TempDir::new().unwrap();
        let session = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        let id = session.thread_id().to_string();
        session.append_turn(&turn("清空前的一轮"), &[]).unwrap();
        session.store.set_last_item_id(&id, Some("u1")).unwrap();
        assert_eq!(
            session
                .load_for_test()
                .unwrap()
                .meta
                .last_item_id
                .as_deref(),
            Some("u1"),
            "前置条件：清空前游标指向最后一条 item"
        );

        session.clear().unwrap();

        let loaded = session.load_for_test().unwrap();
        assert_eq!(loaded.meta.content_epoch, 1, "content_epoch 必须递增");
        assert_eq!(
            loaded.meta.last_item_id, None,
            "/clear 后游标必须清空：否则 thread/listAll 继续报已被删除的 item id"
        );
    }

    #[test]
    #[cfg(unix)]
    fn second_open_of_same_thread_is_busy() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        let id = first.thread_id().to_string();
        let lock_path = dir
            .path()
            .join(".yi-agent")
            .join("threads")
            .join(format!("{id}.lock"));

        // **必须用真子进程**：`flock` 按打开文件描述加锁，同进程内再 open 一次
        // 会先命中进程级去重表，根本走不到内核。而且本进程自己还持有 `first`，
        // 不先释放的话子进程也抢不到——所以先 drop 掉。
        drop(first);

        let exe = std::env::current_exe().unwrap();
        let mut holder = std::process::Command::new(exe)
            .args([
                "--exact",
                "session_store::tests::child_holds_lock",
                "--nocapture",
                "--ignored",
            ])
            .env("YI_LOCK_PATH", &lock_path)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        {
            use std::io::{BufRead, BufReader};
            let stdout = holder.stdout.take().unwrap();
            let mut reader = BufReader::new(stdout);
            let mut seen = String::new();
            let mut got = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                seen.push_str(&line);
                if line.contains("LOCK_HELD") {
                    got = true;
                    break;
                }
            }
            assert!(got, "子进程必须先成功持锁，实际: {seen}");
        }

        match TuiSessionStore::open(dir.path(), &id) {
            Err(OpenError::Busy(_)) => {}
            other => panic!("期望 Busy，实际 {:?}", other.err().map(|e| e.to_string())),
        }

        holder.kill().ok();
        holder.wait().ok();
    }

    /// 由 `second_open_of_same_thread_is_busy` 以子进程方式调用。
    #[test]
    #[ignore]
    #[cfg(unix)]
    fn child_holds_lock() {
        use std::io::Write;
        let path = std::path::PathBuf::from(std::env::var("YI_LOCK_PATH").unwrap());
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .unwrap();
        let rc = unsafe {
            libc::flock(
                std::os::unix::io::AsRawFd::as_raw_fd(&file),
                libc::LOCK_EX | libc::LOCK_NB,
            )
        };
        assert_eq!(rc, 0, "子进程必须能拿到锁");
        println!("LOCK_HELD");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[test]
    fn compact_replaces_messages_without_adding_items() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();

        store
            .append_turn(
                &turn("first"),
                &[Message {
                    role: Role::User,
                    content: vec![yi_agent_core::ContentBlock::Text("first".into())],
                }],
            )
            .unwrap();

        let compacted = vec![Message {
            role: Role::User,
            content: vec![yi_agent_core::ContentBlock::Text("摘要".into())],
        }];
        store.compact(&compacted).unwrap();

        let loaded = store.load_for_test().unwrap();
        // items 不变：/compact 不改变用户可见的内容集合。
        assert_eq!(loaded.items.len(), 1, "compact 不该增删 items");
        // messages 换成了压缩后的那份。
        assert_eq!(loaded.messages.len(), 1);
        assert!(matches!(
            &loaded.messages[0].content[0],
            yi_agent_core::ContentBlock::Text(t) if t == "摘要"
        ));
    }

    #[test]
    fn load_seed_drops_a_trailing_unpaired_tool_use() {
        use yi_agent_core::ContentBlock;

        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();

        // 一轮正常的问答 + 一条「assistant 发了 tool_use 但没结果」的半轮。
        let messages = vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text("hi".into())],
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text("hello".into())],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text("run it".into())],
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "tool-1".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"cmd": "ls"}),
                }],
            },
        ];
        // 直接写底层 `ThreadStore`，模拟这份未修复的「老日志」：CLI 的
        // `append_turn` 现在会在落盘前修复悬空 tool_use（见下方修复测试），
        // 而历史日志仍然是原样，`load_seed` 的兜底截断必须依旧生效。
        store
            .store
            .append_turn(
                &store.thread_id,
                &TurnLine::Turn {
                    items: Vec::new(),
                    usage: None,
                    usage_total: None,
                    messages,
                    turn_id: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                },
            )
            .unwrap();

        let seed = store.load_seed_with_meta().unwrap().messages;
        // 末尾那条孤立 tool_use 必须被丢掉：带着它发下一轮请求，API 会 400
        // （tool_use 没有配对的 tool_result）。
        assert_eq!(
            seed.len(),
            3,
            "末尾未配对的 tool_use 必须被裁掉，实际 {} 条",
            seed.len()
        );
        assert_eq!(seed[2].role, Role::User);
    }

    /// 新落盘的一轮若带悬空 `tool_use`，`append_turn` 必须当场修复：
    /// 与 `app-server` 的 `persist_and_finish_turn` 共用
    /// `prepare_turn_record` 的 `repair_unpaired_tool_uses`。
    #[test]
    fn append_turn_repairs_a_trailing_unpaired_tool_use() {
        use yi_agent_core::ContentBlock;

        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();

        let messages = vec![
            Message::user("run it"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "tool-1".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"cmd": "ls"}),
                }],
            },
        ];
        store.append_turn(&turn("run it"), &messages).unwrap();

        let loaded = store.load_for_test().unwrap();
        let last = loaded.messages.last().expect("必须有修复后的消息");
        assert_eq!(
            last.role,
            Role::Tool,
            "悬空 tool_use 必须被补一条 tool_result"
        );
        assert!(
            matches!(
                last.content.as_slice(),
                [ContentBlock::ToolResult { tool_use_id, is_error: true, .. }]
                    if tool_use_id == "tool-1"
            ),
            "必须合成 error tool_result 来配对悬空 tool_use"
        );
    }

    #[test]
    fn turn_log_carries_the_full_prompt_total() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            yi_agent_app_server::thread_store::ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store
            .append_turn(
                &TurnLogOutput {
                    prompt: "hi".into(),
                    completed_items: Vec::new(),
                    usage: Some(yi_agent_app_server::thread_store::TurnUsage {
                        model: "m".into(),
                        input_tokens: 100,
                        output_tokens: 40,
                        cache_creation_input_tokens: 0,
                        cache_read_input_tokens: 900,
                        prompt_total_tokens: Some(1000),
                    }),
                    usage_total: None,
                },
                &[Message::user("hi")],
            )
            .unwrap();

        let usage = store
            .load_seed_with_meta()
            .unwrap()
            .usage
            .expect("seed must carry usage");
        assert_eq!(usage.prompt_total_tokens, 1000);
        assert_eq!(usage.output_tokens, 40);
    }

    #[test]
    fn load_seed_falls_back_to_input_when_the_log_predates_the_field() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            yi_agent_app_server::thread_store::ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store
            .append_turn(
                &TurnLogOutput {
                    prompt: "hi".into(),
                    completed_items: Vec::new(),
                    usage: Some(yi_agent_app_server::thread_store::TurnUsage {
                        model: "m".into(),
                        input_tokens: 100,
                        output_tokens: 40,
                        cache_creation_input_tokens: 0,
                        cache_read_input_tokens: 0,
                        prompt_total_tokens: None,
                    }),
                    usage_total: None,
                },
                &[Message::user("hi")],
            )
            .unwrap();

        assert_eq!(
            store
                .load_seed_with_meta()
                .unwrap()
                .usage
                .expect("seed must carry usage")
                .prompt_total_tokens,
            100,
            "旧日志没有派生字段时必须回退 input_tokens"
        );
    }

    /// `/model` 与 `/effort` 落盘后，重开会话必须能读回同一对元信息。
    ///
    /// 同时钉住「不伪造输入时间戳」的反面——写入的是 `model_ref` / `reasoning_effort`，
    /// 而不是 `last_input_at`。
    #[test]
    fn set_model_and_reasoning_effort_round_trip_through_load_seed_with_meta() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store.set_model(Some("MyModel"), "gpt-4o").unwrap();
        store.set_reasoning_effort(Some("high")).unwrap();

        let seed = store.load_seed_with_meta().unwrap();
        assert_eq!(seed.model_ref.as_deref(), Some("MyModel"));
        assert_eq!(seed.reasoning_effort.as_deref(), Some("high"));

        // 清覆盖（`/model default` + `/effort default`）后同样要读回 `None`。
        store.set_model(None, "gpt-4o").unwrap();
        store.set_reasoning_effort(None).unwrap();
        let seed = store.load_seed_with_meta().unwrap();
        assert!(seed.model_ref.is_none());
        assert!(seed.reasoning_effort.is_none());
    }

    #[test]
    fn load_for_replay_returns_items_and_pending_flag() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store.append_turn(&turn("回放我"), &[]).unwrap();

        let loaded = store.load_for_replay().unwrap();
        assert_eq!(loaded.items.len(), 1, "回放要的是 items，不是 messages");
        assert!(!loaded.pending_turn);
        // 与 load_seed_with_meta 互不干扰：种子侧照样能读到同一份 messages。
        assert!(store.load_seed_with_meta().is_ok());
    }

    #[test]
    fn a_fresh_session_has_nothing_to_resume() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        assert!(
            !store.has_resumable_content().unwrap(),
            "刚建的空会话不该提示 resume"
        );
    }

    #[test]
    fn a_session_with_a_turn_is_resumable() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store
            .append_turn(
                &turn("问"),
                &[Message {
                    role: Role::User,
                    content: vec![yi_agent_core::ContentBlock::Text("问".into())],
                }],
            )
            .unwrap();
        assert!(store.has_resumable_content().unwrap());
    }

    #[test]
    fn a_compact_only_session_is_still_resumable() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        // /compact 的落盘形态：items 为空，但 messages 有压缩后的上下文。
        store
            .compact(&[Message {
                role: Role::User,
                content: vec![yi_agent_core::ContentBlock::Text("摘要".into())],
            }])
            .unwrap();
        assert!(
            store.has_resumable_content().unwrap(),
            "屏上没有条目但上下文在，仍值得 resume"
        );
    }

    #[test]
    fn a_cleared_session_has_nothing_to_resume() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store
            .append_turn(
                &turn("问"),
                &[Message {
                    role: Role::User,
                    content: vec![yi_agent_core::ContentBlock::Text("问".into())],
                }],
            )
            .unwrap();
        store.clear().unwrap();
        assert!(
            !store.has_resumable_content().unwrap(),
            "/clear 之后恢复出来是空的，不该提示 resume"
        );
    }

    #[test]
    fn mark_input_advances_last_input_at_in_meta() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        assert_eq!(store.load_for_test().unwrap().meta.last_input_at, 0);
        store.mark_input().unwrap();
        assert!(
            store.load_for_test().unwrap().meta.last_input_at > 0,
            "写入输入时间后 --last / threads 才能按 sort_key() 选中这条会话"
        );
    }

    #[test]
    fn open_of_unknown_thread_is_not_found() {
        let dir = tempfile::TempDir::new().unwrap();
        match TuiSessionStore::open(dir.path(), "thread-nope") {
            Err(OpenError::NotFound(_)) => {}
            other => panic!("期望 NotFound，实际 {:?}", other.err()),
        }
    }
}
