use serde::{Deserialize, Serialize};

use super::*;

/// 线程的自主权模式。持久化到 `.meta.json`,重开 app 后恢复。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThreadMode {
    #[default]
    Normal,
    Yolo,
}

/// thread 元数据(`.meta.json` 的内容)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadMeta {
    pub thread_id: String,
    pub cwd: String,
    pub model: String,
    /// epoch 毫秒。
    pub created_at: i64,
    pub updated_at: i64,
    pub title: Option<String>,
    /// 该 thread 的自主权模式;旧 meta 缺失时默认 Normal。
    #[serde(default)]
    pub permission_mode: ThreadMode,
    /// 置顶顺序键：`Some` 表示已置顶（数值越大越靠前），`None` 表示未置顶。
    /// 旧 meta 缺字段时默认 `None`。
    #[serde(default)]
    pub pin_seq: Option<i64>,
    /// 被驱动的会话所属的项目根（绝对路径，canonical）。None = 普通会话。
    ///
    /// 字段名通用化自 `board_project`（被动方不再假定「谁」在驱动）。旧 meta 写的
    /// 是旧键，`alias` 让它们照样读得进来（零迁移：不写盘、不重命名文件）。
    #[serde(default, alias = "board_project")]
    pub driver_project: Option<String>,
    /// 驱动方交给本会话的**不透明**句柄（宿主不解释其含义，只在 worktree 判定时按
    /// 既有约定使用）。None = 普通会话。
    ///
    /// 字段名通用化自 `card_id`；旧键经 `alias` 兼容读取（零迁移，理由同上）。
    #[serde(default, alias = "card_id")]
    pub driver_ref: Option<String>,
    /// 会话模型覆盖：清单里的显示名。None = 跟随全局默认模型。
    /// 与 `model` 的区别：`model` 是**当前生效的 model 串**（显示用），
    /// `model_ref` 是用户在清单里选中的**显示名**（选择用）。
    #[serde(default)]
    pub model_ref: Option<String>,
    /// 会话级 reasoning effort 覆盖（七档之一）。None = 跟随条目默认（再回退
    /// 「未设置＝不发该字段」）。旧 meta 缺字段时默认 None，零迁移。
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// 会话的颜色标签 id（`TAG_IDS` 之一）。`None` = 无标签。
    /// 旧 meta 缺字段时默认 `None`（零迁移）。
    #[serde(default)]
    pub tag: Option<String>,
    /// 组长（或任意会话）的自定义 emoji 头像。`None` = 未设置（前端渲染默认 🧭）。
    ///
    /// 只在设置后才序列化（`skip_serializing_if`），旧 meta 缺字段读成 `None`，
    /// 零迁移。写入路径只经 [`ThreadStore::set_avatar`]，由它保证单字形簇/字节上限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// 是否跨轮保留思考块（Anthropic thinking / Responses encrypted_content 等）。
    ///
    /// `true`（默认）= 历史轮的推理凭证原样回传与落盘；`false` = 请求前剥离历史轮、
    /// 并把落盘 transcript 一并剥离（spec §4.1）。**旧 meta 缺字段必须解释为
    /// `true`**（零迁移：`bool` 的 `#[serde(default)]` 是 `false`，故必须显式给
    /// `default_true`，否则老会话会被静默降级为「丢弃凭证」）。
    #[serde(default = "default_true")]
    pub preserve_thinking: bool,
    /// 该会话的关联根（主根之外的附属根，canonical 绝对路径）。
    ///
    /// `thread/start` 时从本机索引快照，运行期不变——**不**随索引后续变化而追改，
    /// 故同一目录下先建的会话不会忽然多出一根。旧 meta 缺字段时为空 =
    /// 单根会话（`Vec` 的内建默认即空，无需 `default_true` 那样的显式默认）。
    #[serde(default)]
    pub extra_roots: Vec<String>,
    /// 会话角色标记。`Some("lead")` = 该会话是所属项目目录的组长;`None` = 普通会话。
    /// 旧 meta 缺字段一律读成 `None`(零迁移)。
    #[serde(default)]
    pub role: Option<String>,
    /// 该会话**可见内容集合**的世代。只有会改变服务端 item 集合的操作才递增
    /// ——今天仅 `thread/clear`（`compact` 不递增：它落盘时 items 为空、历史
    /// item 分毫未动，见 spec §1.2）。旧 meta 缺字段必须解释为 0。
    ///
    /// 客户端握手时上报自己缓存的 epoch，服务端据此裁决是否需要全量重同步。
    #[serde(default)]
    pub content_epoch: u64,
    /// 该会话最后一条 item 的 id。仅用于 `thread/listAll` 携带「客户端是否落后」
    /// 的**保守下界**——真正的锚点有效性由 `contains_item_id` 读 jsonl 判定。
    /// 第二处写入点 `promote_partial` 不维护它（偏旧只导致多补一段，不漏内容）。
    #[serde(default)]
    pub last_item_id: Option<String>,
    /// 共享已读水位（epoch 毫秒）：**所有客户端共用的**「我读到哪了」。
    ///
    /// 任一端打开会话就推进它，服务端广播给其余端，于是「手机读过 ⇒ 桌面蓝点也
    /// 消失」。**不是**每设备独立位：那会让「一端读过、另一端仍亮」变成设计意图。
    /// 单调（只取 max），因此乱序、重试、时钟回拨都不会把已读打回未读。
    /// 旧 meta 缺字段必须读成 0（零迁移：那时它还没被读过，也不该凭空冒出蓝点）。
    #[serde(default)]
    pub last_read_at: i64,
    /// 最近一次**回合结束**的时间（epoch 毫秒）。
    ///
    /// 未读的判定式是 `last_completed_at > last_read_at`，故必须与 `updated_at`
    /// 分开记：`updated_at` 在**回合开始**时也会被 `touch` 刷新，拿它当完成时间
    /// 会让「另一端刚发问、还在跑」的会话立刻亮蓝点。`clear` / `compact` 不是
    /// 回合结束，不写本字段。
    #[serde(default)]
    pub last_completed_at: i64,
    /// 用户**最后一次输入**的时间（epoch 毫秒）。`0` = 未知（本字段上线前的旧 meta）。
    ///
    /// 与 `updated_at` 分开记：`updated_at` 在回合**结束**落盘时也会刷新，故它实质是
    /// 「模型最后输出时间」；而侧栏要的是「我最后一次跟它说话的时间」。两者在一轮里
    /// 必然不同（结束晚于开始），这就是「发消息不跳、跑完才跳」的根因。
    /// 旧 meta 缺字段读成 0，由 `sort_key()` 回落 `updated_at`（零迁移）。
    #[serde(default)]
    pub last_input_at: i64,
    /// 从哪个 thread fork 而来。**仅用于展示**，任何读取路径都不看它。
    ///
    /// 既有 meta 文件都没有这个字段。`Option<T>` 在 serde 里缺失即 `None`，
    /// 所以零迁移读得进来（`old_meta_without_forked_from_reads_as_none` 钉住
    /// 这一点）。`skip_serializing_if` 保证未 fork 的会话不写这个键，避免给
    /// 所有既有 meta 平白加一个 `null`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    /// The sandbox this conversation actually ran under when it started.
    ///
    /// Startup settings are the *default for new conversations*, so a saved
    /// change must never silently re-open an old conversation wider than it was
    /// when it began running the user's tools. This field is that record.
    ///
    /// Absent means a meta written before the field existed: the loader reports
    /// `None` and activation falls back to a conservative read-only baseline with
    /// a warning. Present-but-`null` or present-but-invalid is a corrupt claim,
    /// not history, and must refuse activation instead of guessing — hence the
    /// custom deserializer rather than plain `Option`.
    #[serde(
        default,
        deserialize_with = "deserialize_present_baseline",
        skip_serializing_if = "Option::is_none"
    )]
    pub sandbox_baseline: Option<crate::session_sandbox::SandboxBaseline>,
}

/// Distinguishes "field absent" from "field present but invalid".
///
/// `#[serde(default)]` alone maps both to `None`, which would let a hand-edited
/// or partially-written meta claim "no baseline" and be treated as legacy. The
/// caller needs the difference: absent is history and takes the conservative
/// fallback, while a present-but-wrong value is corruption and must be refused.
fn deserialize_present_baseline<'de, D>(
    deserializer: D,
) -> Result<Option<crate::session_sandbox::SandboxBaseline>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    crate::session_sandbox::SandboxBaseline::deserialize(deserializer).map(Some)
}

/// 回合收尾时合并落盘的三段 meta 变更（见 [`ThreadStore::record_turn_finished`]）。
///
/// 每个字段 `None` = 本次不动该项。`title_hint` 的 `Some` 同时表达「算一次会话
/// 活跃」（刷新 `updated_at`），与单独调用 [`ThreadStore::touch`] 等价。
pub struct TurnFinishMeta<'a> {
    pub last_item_id: Option<&'a str>,
    pub title_hint: Option<&'a str>,
    pub completed_at: Option<i64>,
}

/// [`ThreadStore::record_turn_finished`] 的结果：本次实际发生了什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TurnFinishMetaResult {
    /// 本次确实写入了标题（即标题此前为空的首轮）。
    pub title_written: bool,
    /// 完成时间实际推进到的新值；未推进（更小/相等/未传）为 `None`。
    pub completed_at_advanced: Option<i64>,
}

/// `#[serde(default = "…")]` 的显式默认：`bool` 的内建默认是 `false`，而本开关
/// 的缺省语义必须为「保留」。
fn default_true() -> bool {
    true
}

// 测试用：本线程内 `update_meta_with` 实际落盘的次数。
//
// 线程局部（而非全局）是为了在 `cargo test` 的多线程调度下不被并行用例扰动。
// 供「合并后只剩一次写」与「无脏字段不写盘」这类断言给出可验证判据。
#[cfg(test)]
thread_local! {
    static META_WRITES_ON_THIS_THREAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn meta_writes_for_test() -> u64 {
    META_WRITES_ON_THIS_THREAD.with(std::cell::Cell::get)
}

impl ThreadStore {
    /// 只读一份 meta(不解析 jsonl 历史)。
    ///
    /// 与 [`load`](Self::load) 的区别:`load` 会把整份对话日志读进来,而只需要
    /// meta 字段(如 `config/read` 冷会话的 `model_ref` / `permission_mode`)的
    /// 调用方不该为此付 O(历史长度) 的代价。
    pub fn read_meta(&self, id: &str) -> io::Result<Option<ThreadMeta>> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        let _guard = self
            .meta_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let raw = match std::fs::read_to_string(self.meta_path(id)) {
            Ok(text) => text,
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                eprintln!("[app-server] failed to read thread meta ({id}): {e}");
                return Ok(None);
            }
        };
        match serde_json::from_str::<ThreadMeta>(&raw) {
            Ok(meta) => Ok(Some(meta)),
            Err(e) => {
                eprintln!("[app-server] skipping unreadable thread meta ({id}): {e}");
                Ok(None)
            }
        }
    }

    /// Read the meta file, treating only "no such file" as absent.
    ///
    /// Used by the activation paths (`load_for_activation`,
    /// `read_meta_for_activation`) so a hand-edited or partially-written meta
    /// cannot masquerade as a conversation that never had a recorded baseline.
    pub fn read_meta_strict(&self, id: &str) -> io::Result<Option<ThreadMeta>> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        match std::fs::read_to_string(self.meta_path(id)) {
            Ok(text) => serde_json::from_str::<ThreadMeta>(&text)
                .map(Some)
                .map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("thread {id} has an unreadable meta: {error}"),
                    )
                }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Just the meta, for callers that need the baseline before deciding whether
    /// to load a transcript at all. Same strictness as
    /// [`ThreadStore::load_for_activation`].
    pub fn read_meta_for_activation(&self, id: &str) -> io::Result<Option<ThreadMeta>> {
        self.read_meta_strict(id)
    }

    /// 在 store 锁内对 meta 做读-改-写。`Ok(None)` 表示 thread 不存在或 meta 不可读。
    ///
    /// 锁保证 `touch`(driver)与 `rename`(请求循环)不会互相覆盖对方的改动。
    pub(super) fn update_meta<F: FnOnce(&mut ThreadMeta)>(
        &self,
        id: &str,
        f: F,
    ) -> io::Result<Option<ThreadMeta>> {
        self.update_meta_with(id, |meta| {
            f(meta);
            true
        })
    }

    /// 与 [`ThreadStore::update_meta`] 相同，但由闭包决定**是否落盘**。
    ///
    /// 返回 `false` 表示「本次无事可做」：此时完全不写文件（`rename` 会推进
    /// mtime，让盯着 meta 的 watcher 白重读一次），但仍返回读到的 meta，调用方
    /// 据此拿到当前值。用于幂等操作——重复标记已读、重复记同一个完成时间。
    pub(super) fn update_meta_with<F: FnOnce(&mut ThreadMeta) -> bool>(
        &self,
        id: &str,
        f: F,
    ) -> io::Result<Option<ThreadMeta>> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        let _guard = self
            .meta_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = self.meta_path(id);
        let raw = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                eprintln!("[app-server] failed to read thread meta ({id}): {e}");
                return Ok(None);
            }
        };
        let mut meta = match serde_json::from_str::<ThreadMeta>(&raw) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[app-server] skipping unreadable thread meta ({id}): {e}");
                return Ok(None);
            }
        };
        if !f(&mut meta) {
            return Ok(Some(meta));
        }
        let bytes = serde_json::to_vec_pretty(&meta).map_err(io_err)?;
        write_atomic(&path, &bytes)?;
        #[cfg(test)]
        META_WRITES_ON_THIS_THREAD.with(|count| count.set(count.get() + 1));
        Ok(Some(meta))
    }

    /// 回合收尾时一次性落盘三段 meta 变更：`last_item_id`、`touch`（刷新
    /// `updated_at` + 必要时用 prompt 兜底标题）、`last_completed_at`。
    ///
    /// 原先收尾路径要串行调用 [`set_last_item_id`](Self::set_last_item_id) /
    /// [`touch`](Self::touch) / [`mark_turn_completed`](Self::mark_turn_completed)，
    /// 每个都是一次完整的「读 → 改 → 序列化 → 原子写 + fsync」。合并后在同一个
    /// `meta_lock` 临界区里做一次读-改-写，**只在确有字段变化（dirty）时**执行
    /// 唯一一次序列化 + [`write_atomic`]。
    ///
    /// 字段语义与拆分写法逐一等价：
    /// - `last_item_id`：显式 `Some` 且与现值不同才覆盖（`None` 不动既有游标）。
    /// - `title_hint`：显式 `Some` 即算一次会话活跃（刷新 `updated_at`）；仅在
    ///   非组长 && 标题为空 && 规整后非空时填充标题（`title_written`）。
    /// - `completed_at`：取 max 单调前进（更小的值不回退，`completed_at_advanced`
    ///   只在实际推进时返回 `Some`）。
    ///
    /// 未知 id / 不可读 meta / 已删除的 thread：`update_meta_with` 返回 `Ok(None)`，
    /// 这里静默返回 [`TurnFinishMetaResult::default()`] 且**绝不**重建 `.meta.json`。
    pub fn record_turn_finished(
        &self,
        id: &str,
        update: TurnFinishMeta<'_>,
    ) -> io::Result<TurnFinishMetaResult> {
        let mut result = TurnFinishMetaResult::default();
        let updated = self.update_meta_with(id, |meta| {
            let mut dirty = false;
            if let Some(last) = update.last_item_id
                && meta.last_item_id.as_deref() != Some(last)
            {
                meta.last_item_id = Some(last.to_string());
                dirty = true;
            }
            if let Some(hint) = update.title_hint {
                meta.updated_at = now_millis();
                dirty = true;
                if !is_lead_meta(meta) && meta.title.is_none() {
                    let t = title_from(hint);
                    if !t.is_empty() {
                        meta.title = Some(t);
                        result.title_written = true;
                    }
                }
            }
            if let Some(at) = update.completed_at
                && at > meta.last_completed_at
            {
                meta.last_completed_at = at;
                result.completed_at_advanced = Some(at);
                dirty = true;
            }
            dirty
        })?;
        Ok(match updated {
            Some(_) => result,
            None => TurnFinishMetaResult::default(),
        })
    }

    /// 列出所有 thread 的 meta,按 [`ThreadMeta::sort_key`] 降序（用户最后一次输入
    /// 时间;旧 meta 回落 `updated_at`）。
    ///
    /// 只读 `*.meta.json`;损坏的 meta 跳过并记 stderr。目录不存在视为空。
    pub fn list(&self) -> io::Result<Vec<ThreadMeta>> {
        let mut out = Vec::new();
        let entries = match std::fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e),
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".meta.json") {
                continue;
            }
            match std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|t| serde_json::from_str::<ThreadMeta>(&t).ok())
            {
                Some(m) => out.push(m),
                None => eprintln!("[app-server] skipping corrupt meta: {name}"),
            }
        }
        out.sort_by(|a, b| {
            b.sort_key()
                .cmp(&a.sort_key())
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
        Ok(out)
    }

    /// 组长归属键:项目状态目录 `<cwd>/.yi-agent` 的 canonical 字符串。
    ///
    /// 用 canonical 路径而非 cwd 原串,是因为同一个目录可以有多种写法(尾斜杠、
    /// 符号链接、相对路径),原串比较会让同一项目被判成两个项目、造出两个组长。
    /// canonicalize 失败(目录尚未创建)时退回原串:此时也还没有任何会话,
    /// 键取什么都只会被用一次。
    pub fn project_key(&self) -> String {
        let state_dir = self
            .root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.root.clone());
        state_dir
            .canonicalize()
            .unwrap_or(state_dir)
            .display()
            .to_string()
    }

    /// 本目录的组长,按 `created_at` 升序取第一个。
    ///
    /// 取「最早创建」而非「最新」,是为了让懒创建幂等:并发/重复调用无论如何
    /// 都收敛到同一个组长,而不是每次挑一个不同的。
    ///
    /// 只认**合法**组长(见 [`is_lead_meta`]):卡片 worktree 里那份 `role:"lead"`
    /// 是假组长,必须忽略,否则该 worktree 会在侧栏里变成带组长的顶层项目组。
    pub fn find_lead(&self) -> io::Result<Option<ThreadMeta>> {
        let mut leads: Vec<ThreadMeta> = self.list()?.into_iter().filter(is_lead_meta).collect();
        leads.sort_by_key(|a| a.created_at);
        Ok(leads.into_iter().next())
    }

    /// 仅更新合法组长标题。复用 `update_meta` 的锁与原子写路径，拒绝误把普通 thread 改成组长标题。
    pub(crate) fn set_lead_title(&self, id: &str, title: &str) -> io::Result<bool> {
        let mut updated = false;
        self.update_meta(id, |meta| {
            if is_lead_meta(meta) && meta.title.as_deref() != Some(title) {
                meta.title = Some(title.to_string());
                updated = true;
            }
        })?;
        Ok(updated)
    }

    /// 只重写 meta 的 `title` + `updated_at`。
    /// 返回 false 表示 thread 不存在或 meta 不可读。
    pub fn rename(&self, id: &str, title: &str) -> io::Result<bool> {
        Ok(self
            .update_meta(id, |meta| {
                if !is_lead_meta(meta) {
                    meta.title = Some(title.to_string());
                    meta.updated_at = now_millis();
                }
            })?
            .is_some())
    }

    /// 条件写入标题：仅当当前 `title` 恰好等于 `expected` 时替换为 `new`。
    ///
    /// 用于"LLM 生成标题"覆盖"兜底截断标题"：以兜底值为 CAS 凭据，用户若在两次
    /// 写入之间手动 `rename`，此处便会放弃覆盖——手动改名优先。返回 `Ok(false)`
    /// 表示未替换（标题已变、或 thread 不存在）。
    pub fn set_title_if_unchanged(&self, id: &str, expected: &str, new: &str) -> io::Result<bool> {
        // `update_meta` 的闭包是 `FnOnce`，用 `&mut` 捕获即可在调用后读取是否实际
        // 替换；`Ok(None)`（未知 id / meta 不可读）时闭包未执行，`replaced` 保持 false。
        let mut replaced = false;
        self.update_meta(id, |meta| {
            if !is_lead_meta(meta) && meta.title.as_deref() == Some(expected) {
                meta.title = Some(new.to_string());
                meta.updated_at = now_millis();
                replaced = true;
            }
        })?;
        Ok(replaced)
    }

    /// 只重写 meta 的 `permission_mode`。走同一把 `update_meta` 锁,
    /// 避免与并发 `rename` / `touch` 互相覆盖。
    ///
    /// 有意**不**刷新 `updated_at`:切换自主权模式属于设置变更而非 thread 活动,
    /// 不应影响按 `updated_at` 排序的列表顺序。
    /// 返回 false 表示 thread 不存在或 meta 不可读。
    pub fn set_permission_mode(&self, id: &str, mode: ThreadMode) -> io::Result<bool> {
        Ok(self
            .update_meta(id, |meta| meta.permission_mode = mode)?
            .is_some())
    }

    /// Record the sandbox a conversation runs under.
    ///
    /// Written when activation had to *decide* a baseline rather than read one:
    /// a pre-baseline meta with history gets the conservative read-only floor,
    /// and a meta created outside `thread/start` (the lazily seeded lead) adopts
    /// today's default. Persisting both means the decision is made once and the
    /// conversation never re-enters the "no evidence" path.
    ///
    /// Deliberately does not bump `updated_at`: like `set_permission_mode`, this
    /// is bookkeeping, not conversation activity, and bumping it would reorder
    /// the sidebar on every resume of an old thread.
    pub fn set_sandbox_baseline(
        &self,
        id: &str,
        baseline: crate::session_sandbox::SandboxBaseline,
    ) -> io::Result<bool> {
        Ok(self
            .update_meta(id, |meta| meta.sandbox_baseline = Some(baseline))?
            .is_some())
    }

    /// 写入置顶顺序键：`Some(seq)` = 置顶，`None` = 取消置顶。
    ///
    /// 有意**不**刷新 `updated_at`：置顶属于设置变更而非 thread 活动，不应影响
    /// 按 `updated_at` 排序的普通列表顺序（与 `set_permission_mode` 同理）。
    /// 返回 false 表示 thread 不存在或 meta 不可读。
    pub fn set_pin_seq(&self, id: &str, seq: Option<i64>) -> io::Result<bool> {
        Ok(self.update_meta(id, |meta| meta.pin_seq = seq)?.is_some())
    }

    /// 递增该 thread 的**内容世代**。调用方必须是「会改变服务端 item 集合」的
    /// 操作——今天只有 `thread/clear`（成功 `truncate` 之后）。加新调用点前请回到
    /// spec §3 的判据确认，`compact` **不是**这样的操作。
    ///
    /// 有意**不**刷新 `updated_at`：世代变更属内容维护，不应影响按活动时间的
    /// 列表排序（与 `set_permission_mode` 同款）。返回 false 表示 thread 不存在
    /// 或 meta 不可读。
    pub fn bump_content_epoch(&self, id: &str) -> io::Result<bool> {
        Ok(self
            .update_meta(id, |meta| {
                meta.content_epoch = meta.content_epoch.saturating_add(1)
            })?
            .is_some())
    }

    /// 记录该 thread 最后一条 item 的 id（`None` = 该次落盘没有 item）。
    /// 与 `persist_and_finish_turn` 的 `touch` 相邻调用，共用 `meta_lock`。
    pub fn set_last_item_id(&self, id: &str, last: Option<&str>) -> io::Result<()> {
        self.update_meta(id, |meta| meta.last_item_id = last.map(str::to_string))?;
        Ok(())
    }

    /// 写入会话的颜色标签（`None` = 清除）。
    ///
    /// 有意**不**刷新 `updated_at`：打标签是用户视图标记而非 thread 活动，不应把
    /// 会话顶到「最近更新」最前面（与 `set_pin_seq` / `set_permission_mode` 同理）。
    /// 返回 false 表示 thread 不存在或 meta 不可读。
    pub fn set_tag(&self, id: &str, tag: Option<&str>) -> io::Result<bool> {
        Ok(self
            .update_meta(id, |meta| meta.tag = tag.map(str::to_string))?
            .is_some())
    }

    /// 写入会话的自定义 emoji 头像（`None` = 恢复默认）。
    ///
    /// 与 [`Self::set_tag`] 同构：有意**不**刷新 `updated_at`——换头像是用户视图
    /// 标记而非会话活动，不应把会话顶到「最近更新」最前面。
    ///
    /// 调用方应先经 [`normalize_avatar`] 校验；这里只负责落盘。传入 `Some("")`
    /// 这类未规范化值会被原样存下，故 RPC 层务必先 `normalize_avatar`。
    /// 返回 false 表示 thread 不存在或 meta 不可读。
    pub fn set_avatar(&self, id: &str, avatar: Option<&str>) -> io::Result<bool> {
        Ok(self
            .update_meta(id, |meta| meta.avatar = avatar.map(str::to_string))?
            .is_some())
    }

    /// 推进共享已读水位到「此刻」，返回 `(last_read_at, last_completed_at)`。
    ///
    /// 单调：取 `max(旧值, now)`，故重复调用、乱序调用、系统时钟回拨都不会让
    /// 已读倒退（倒退会让已经消掉的蓝点重新亮起）。
    ///
    /// 两个值在**同一次**读-改-写里返回：调用方要用它们算
    /// `completed > read`，分两次读会让它在写入与读取之间看到一个自相矛盾的
    /// 组合（例如刚好在两步之间完成了一轮）。
    ///
    /// 有意**不**刷新 `updated_at`：读一个会话不是会话活动，不该把它顶到列表
    /// 最前面（否则「点开看一眼」就会重排侧栏）。
    ///
    /// 返回 `None` 表示 thread 不存在或 meta 不可读。
    pub fn mark_read(&self, id: &str) -> io::Result<Option<(i64, i64)>> {
        let mut watermarks = (0, 0);
        let updated = self.update_meta_with(id, |meta| {
            let next = meta.last_read_at.max(now_millis());
            // 水位没推进（重复点开同一个会话、或时钟没动）⇒ 不落盘。写一次只会
            // 推进 mtime，让盯着 meta 的地方白重读；原子文件本身也没变化。
            let advanced = next != meta.last_read_at;
            meta.last_read_at = next;
            watermarks = (meta.last_read_at, meta.last_completed_at);
            advanced
        })?;
        Ok(updated.map(|_| watermarks))
    }

    /// 记录一次**回合结束**，返回新的完成时间。
    ///
    /// 与 [`mark_read`] 一样不刷新 `updated_at`（`touch` 已经在回合结束时做过
    /// 这件事，这里再写一次只会是无谓的第二次落盘）。`clear` / `compact` 不是
    /// 回合结束，调用方不得走到这里。返回 `None` 表示 thread 不存在。
    ///
    /// `at` 由调用方给，且必须是**随 `turn/completed` 广播出去的那个值**：广播
    /// 发生在落盘之前，若这里另取一次 `now_millis()`，落盘值必然更晚。另一端的
    /// 客户端收到广播就发 `thread/markRead`，写下的已读水位于是低于完成水位，
    /// 服务端判为「读完又跑完一轮」——重连后蓝点复活。两处同源才能闭合这条缝。
    pub fn mark_turn_completed(&self, id: &str, at: i64) -> io::Result<Option<i64>> {
        let mut new_value = 0;
        let updated = self.update_meta_with(id, |meta| {
            // 取 max：`at` 由**广播那一刻**决定，可能比先前记录的值小（时钟回拨，
            // 或同一回合的两条收尾路径都走了一遍）。完成是单调事实，只前进。
            let next = meta.last_completed_at.max(at);
            let advanced = next != meta.last_completed_at;
            meta.last_completed_at = next;
            new_value = meta.last_completed_at;
            advanced
        })?;
        Ok(updated.map(|_| new_value))
    }

    /// 记录一次**用户输入**（回合开始或中途追加），返回写入后的值。
    ///
    /// 与 [`Self::mark_turn_completed`] 同口径：取 `max(旧值, now)`，故乱序调用、
    /// 时钟回拨、同一轮的两条路径都走一遍，都不会让排序键倒退。
    ///
    /// 有意**不**刷新 `updated_at`：那个字段的语义是「会话最近活跃」，仍被
    /// 列表排序与只读视野等读取方使用，混合进来只会让两处语义都失真。
    ///
    /// 返回 `None` 表示 thread 不存在或 meta 不可读。
    pub fn mark_input(&self, id: &str) -> io::Result<Option<i64>> {
        let mut new_value = 0;
        let updated = self.update_meta_with(id, |meta| {
            let next = meta.last_input_at.max(now_millis());
            let advanced = next != meta.last_input_at;
            meta.last_input_at = next;
            new_value = meta.last_input_at;
            advanced
        })?;
        Ok(updated.map(|_| new_value))
    }

    /// 更新该 thread 的模型覆盖选择（清单里的显示名），保留其余 meta 字段。
    ///
    /// 走与 `rename` / `set_permission_mode` 相同的 `update_meta` 读-改-写锁与
    /// 原子写路径，避免与并发 `touch` / `rename` 互相覆盖。
    /// 返回 `Err(NotFound)` 表示 thread 不存在或 meta 不可读。
    pub fn set_model_ref(&self, id: &str, model_ref: Option<&str>) -> io::Result<()> {
        let updated = self.update_meta(id, |meta| {
            meta.model_ref = model_ref.map(str::to_string);
            meta.updated_at = now_millis();
        })?;
        match updated {
            Some(_) => Ok(()),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "unknown thread")),
        }
    }

    /// 一次原子写同时落盘会话覆盖(`model_ref`)与**生效串**(`model`)。
    ///
    /// 切模型必须让这两个字段同进同出:分两次 `update_meta` 会给并发 `touch` /
    /// `rename` 留出「ref 已换、生效串还是旧的」的窗口,`thread/list` 便会读到
    /// 自相矛盾的组合。与 [`set_model_ref`] 共用同一把读-改-写锁与原子写路径;
    /// 有意保留两份方法(而非让 `set_model_ref` 委托),因为只改 ref 的旧调用
    /// 语义是「不动生效串」,委托会多读一次 meta 并隐式改写它。
    /// 返回 `Err(NotFound)` 表示 thread 不存在或 meta 不可读。
    pub fn set_model(&self, id: &str, model_ref: Option<&str>, model: &str) -> io::Result<()> {
        let updated = self.update_meta(id, |meta| {
            meta.model_ref = model_ref.map(str::to_string);
            meta.model = model.to_string();
            meta.updated_at = now_millis();
        })?;
        match updated {
            Some(_) => Ok(()),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "unknown thread")),
        }
    }

    /// 设置/清除该 thread 的 reasoning effort 覆盖（七档之一）。
    ///
    /// 与 [`set_model_ref`] 同款：走 `update_meta` 的读-改-写锁与原子写路径，避免
    /// 与并发 `touch` / `rename` 互相覆盖。`None` = 清覆盖（回落到条目默认）。
    /// 返回 `Err(NotFound)` 表示 thread 不存在或 meta 不可读。
    pub fn set_reasoning_effort(&self, id: &str, effort: Option<&str>) -> io::Result<()> {
        let updated = self.update_meta(id, |meta| {
            meta.reasoning_effort = effort.map(str::to_string);
            meta.updated_at = now_millis();
        })?;
        match updated {
            Some(_) => Ok(()),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "unknown thread")),
        }
    }

    /// 设置该 thread 的 `preserve_thinking`（跨轮 CoT 保留）覆盖。
    ///
    /// 与 [`set_reasoning_effort`] 同款：走 `update_meta` 的读-改-写锁与原子写路径。
    /// 返回 `Err(NotFound)` 表示 thread 不存在或 meta 不可读。
    pub fn set_preserve_thinking(&self, id: &str, preserve: bool) -> io::Result<()> {
        let updated = self.update_meta(id, |meta| {
            meta.preserve_thinking = preserve;
            meta.updated_at = now_millis();
        })?;
        match updated {
            Some(_) => Ok(()),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "unknown thread")),
        }
    }

    /// 每 turn 完成时调用:更新 `updated_at`,并在 `title` 仍为 `None` 时用
    /// `title_hint`(本轮 prompt)填充。
    ///
    /// 返回 `true` = 本次确实写入了标题(即该 thread 的首轮);调用方据此决定是否
    /// 再发起一次 LLM 标题生成。未知 id 或 meta 不可读时静默返回 `Ok(false)`。
    pub fn touch(&self, id: &str, title_hint: Option<&str>) -> io::Result<bool> {
        // `update_meta` 的闭包是 `FnOnce`,因此用 `&mut` 捕获即可在调用后读取是否
        // 实际写入;`Ok(None)`(未知 id / meta 不可读)时闭包未执行,`wrote` 保持 false。
        let mut wrote = false;
        self.update_meta(id, |meta| {
            meta.updated_at = now_millis();
            if !is_lead_meta(meta)
                && meta.title.is_none()
                && let Some(hint) = title_hint
            {
                let t = title_from(hint);
                if !t.is_empty() {
                    meta.title = Some(t);
                    wrote = true;
                }
            }
        })?;
        Ok(wrote)
    }
}
