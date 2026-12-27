use yi_agent_core::ContentBlock;

use super::policy::first_user_text;
use super::*;
use crate::protocol::Item;

/// 把 `src` 下的普通文件复制到 `dst`，跳过分片上传的 `.tmp` 暂存区。
///
/// 只遍历一层：附件目录的形状恒为 `<tid>/<hash>-<name>`（见
/// [`crate::attachments::stored_relative_path`]），内嵌递归没有必要。非普通文件
/// 同样跳过——与 `image/read` 拒绝 FIFO 同一条理由：一个怪异条目不该把主循环挂住。
fn copy_attachment_tree(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        if from.file_name().and_then(|n| n.to_str()) == Some(".tmp") {
            continue;
        }
        if !from.is_file() {
            continue;
        }
        if let Some(name) = from.file_name() {
            std::fs::copy(&from, dst.join(name))?;
        }
    }
    Ok(())
}

/// 把历史里指向源会话附件目录的路径改写成新会话的。
///
/// `Item` 与 `Message` 是两套不同的形状，都要走；`ToolResult` 里的内容块可能
/// 再嵌套 `Image`，故 `ContentBlock` 侧必须递归。
fn rewrite_attachment_paths(loaded: &mut LoadedThread, from: &str, to: &str) {
    let src_prefix = format!(".yi-agent/attachments/{from}/");
    let dst_prefix = format!(".yi-agent/attachments/{to}/");
    let remap = |p: &mut String| {
        // `strip_prefix` 而不是 `starts_with` + 拼接：`thread-a` 是 `thread-ab`
        // 的前缀，后者不该被改写。
        if let Some(rest) = p.strip_prefix(src_prefix.as_str()) {
            *p = format!("{dst_prefix}{rest}");
        }
    };

    for item in &mut loaded.items {
        match item {
            Item::UserMessage {
                attachments,
                images,
                ..
            }
            | Item::UserInterjection {
                attachments,
                images,
                ..
            } => {
                for a in attachments {
                    remap(&mut a.path);
                }
                for i in images {
                    remap(&mut i.path);
                }
            }
            Item::ToolCall { images, .. } => {
                for i in images {
                    remap(&mut i.path);
                }
            }
            _ => {}
        }
    }

    fn remap_blocks(blocks: &mut [ContentBlock], remap: &impl Fn(&mut String)) {
        for block in blocks {
            match block {
                ContentBlock::Image { path: Some(p), .. } => remap(p),
                ContentBlock::ToolResult { content, .. } => remap_blocks(content, remap),
                _ => {}
            }
        }
    }

    for message in &mut loaded.messages {
        remap_blocks(&mut message.content, &remap);
    }
}

impl ThreadStore {
    /// 从 `from` 物理复制出一个新会话。
    ///
    /// **必须实现在本模块内**：标题截断要用 `title_from`（`pub(crate)`），
    /// 写在 CLI 侧只能要么扩大 API、要么复制一份截断规则。
    ///
    /// 只读源会话——`load` 已在内存里合并了崩溃残留的 partial，不需要也不应该
    /// 对源调 `promote_partial`。
    pub fn fork_thread(&self, from: &str, new_id: &str) -> io::Result<String> {
        if !valid_id(new_id) {
            return Err(invalid_id(new_id));
        }

        // 先取源锁：防止复制到「半轮」内容。拿不到直接失败，不建半个新会话。
        let _src_lock = acquire_thread_lock(&self.root, from).map_err(|e| match e {
            ThreadLockError::Busy(busy) => {
                io::Error::new(io::ErrorKind::WouldBlock, busy.to_string())
            }
            ThreadLockError::Io(err) => err,
        })?;

        // Strict on the source: a fork copies this conversation's messages
        // *and* its sandbox baseline. If the meta cannot be read, the baseline
        // is unknown, and a tolerant read would silently rebuild the meta and
        // hand the copy "no record" — which then activates at the read-only
        // floor at best, or adopts a default the user never chose for this
        // history at worst. Refusing here keeps a corrupt source from being
        // laundered into a fresh, apparently-legitimate conversation.
        let mut loaded = self
            .load_for_activation(from)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("thread {from}")))?;

        let now = now_millis();
        // `title_from` 会把整串再截到 30 字。源标题通常已经是 30 字，直接拼
        // ` (fork)` 会被截掉后缀，副本与原件在侧栏里一模一样。故先给后缀留位置。
        const FORK_SUFFIX: &str = " (fork)";
        const TITLE_LIMIT: usize = 30;
        let title = loaded
            .meta
            .title
            .clone()
            // 老会话可能没有标题：从首条用户消息派生，否则副本会和原件一起显示
            // `(untitled)`，同样分不出谁是谁。
            .or_else(|| first_user_text(&loaded.messages))
            .map(|t| {
                let normalized = t.split_whitespace().collect::<Vec<_>>().join(" ");
                let head: String = normalized
                    .chars()
                    .take(TITLE_LIMIT - FORK_SUFFIX.chars().count())
                    .collect();
                format!("{head}{FORK_SUFFIX}")
            });

        let meta = ThreadMeta {
            thread_id: new_id.to_string(),
            cwd: loaded.meta.cwd.clone(),
            model: loaded.meta.model.clone(),
            created_at: now,
            updated_at: now,
            title,
            permission_mode: loaded.meta.permission_mode,
            // 新会话不继承用户的整理意图
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: loaded.meta.model_ref.clone(),
            reasoning_effort: loaded.meta.reasoning_effort.clone(),
            tag: None,
            avatar: None,
            preserve_thinking: loaded.meta.preserve_thinking,
            // 历史提到的文件可能在这些根里，不继承则 fork 后工具访问不到。
            // 已消失的目录要滤掉，否则 fork 出来的会话一启动就报错。
            extra_roots: loaded
                .meta
                .extra_roots
                .iter()
                .filter(|p| Path::new(p).is_dir())
                .cloned()
                .collect(),
            // 唯一组长不变量：一个项目只能有一个 lead
            role: None,
            // A fork inherits the source conversation's sandbox, not today's
            // default. The messages being copied were produced under the
            // source's baseline, and widening the sandbox on copy would grant
            // tools access the user never authorized for that history.
            sandbox_baseline: loaded.meta.sandbox_baseline,
            forked_from: Some(from.to_string()),
            content_epoch: 0,
            // 锚点/已读/完成时刻都不能继承：继承 last_item_id 会让桌面端的
            // 锚点校验拒绝 fork 会话的首轮；新会话必须未读、从未完成。
            last_item_id: None,
            anchor_sha: loaded.meta.anchor_sha.clone(),
            last_read_at: 0,
            last_completed_at: 0,
            // 新会话的用户输入时间为空：策略同 `last_completed_at`——不继承源会话的
            // 「最后一次说话」；在用户第一次对它说话前，`sort_key()` 会回落到
            // `updated_at`（即 `now`），让刚 fork 出来的会话先排在最前便于立即找到。
            last_input_at: 0,
        };
        // 路径重写与目录复制必须一起做：只复制不改引用，工具按旧路径读不到文件。
        rewrite_attachment_paths(&mut loaded, from, new_id);

        self.create(&meta)?;

        // 附件跟会话走同一条生命周期：`thread/delete` 会删掉
        // `.yi-agent/attachments/<tid>/`。不搬过来的话，用户「试完分支、删掉
        // 旧那条」之后，副本里的图片会静默变成空白。
        //
        // cwd 从 store 的 root（`<cwd>/.yi-agent/threads`）上溯两级推出，与
        // `thread/delete` 同一写法：`meta.cwd` 在 meta 缺失/损坏时会被
        // `rebuild_meta` 填成空串，不能用来拼路径。
        if let Some(cwd) = self.root().parent().and_then(|p| p.parent()) {
            let attachments_root = cwd.join(".yi-agent").join("attachments");
            let src_dir = attachments_root.join(from);
            if src_dir.is_dir() {
                let dst_dir = attachments_root.join(new_id);
                copy_attachment_tree(&src_dir, &dst_dir)?;
            }
        }

        // 新会话从诞生起就归本进程
        let _new_lock = acquire_thread_lock(&self.root, new_id).map_err(|e| match e {
            ThreadLockError::Busy(busy) => {
                io::Error::new(io::ErrorKind::WouldBlock, busy.to_string())
            }
            ThreadLockError::Io(err) => err,
        })?;

        // `usage` 与 `usage_total` 都必须给：`rpc/thread.rs:662` 的
        // `if let Some(u) = loaded.usage` 会挡掉 None 时的整个用量通知，
        // 只给 usage_total 的话客户端仍显示 0。
        let totals = loaded.totals;
        // 累计值封顶而不是回绕：溢出的后果是数字突然变小，比封顶更难解释。
        let sat = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
        let usage_total = TurnUsage {
            model: loaded
                .usage
                .as_ref()
                .map(|u| u.model.clone())
                .unwrap_or_else(|| loaded.meta.model.clone()),
            input_tokens: sat(totals.input_tokens),
            output_tokens: sat(totals.output_tokens),
            cache_creation_input_tokens: sat(totals.cache_creation_input_tokens),
            cache_read_input_tokens: sat(totals.cache_read_input_tokens),
            prompt_total_tokens: None,
        };
        self.append_turn(
            new_id,
            &TurnLine::Turn {
                items: loaded.items,
                usage: loaded.usage,
                usage_total: Some(usage_total),
                messages: loaded.messages,
                turn_id: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )?;
        // `thread_turn_timings` 以 `thread_id` 为键，不随 `thread_items` 的复制
        // 自动跟过去：显式把源会话的历史计时复制给分叉会话，保持两侧展示一致。
        self.db().copy_turn_timings(from, new_id)?;

        Ok(new_id.to_string())
    }
}
