//! `thread/listAll` 与其三个 helper。
//!
//! 从 `rpc/thread/mod.rs` 的 `handle()` 逐字搬出（wave2 C3b）。

use crate::protocol::{RequestEnvelope, RequestId, ThreadStatus};
use crate::rpc::{AppState, Flow};
use crate::server::{
    collect_pinned, find_thread_dir, ok_response, thread_summary_json_with_status, write_response,
};
use crate::workspace_index::WorkspaceIndex;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "thread/listAll" => {
            // 分组两段式,与抽取前逐字等价,只多一层「归属优先」的折拢:
            // ① 按索引顺序(最近在前)为**每个**目录建组——含失效目录
            //   (exists:false、threads 空,不深扫),普通会话留在本目录组;
            // ② 带 `driver_project` 的驱动会话折进它所属的项目组(项目可不在
            //   索引里,则合成一组);只含看板会话的目录(卡片/合并 worktree)
            //   第一段被抑制,不再顶层成组。
            // **索引只摘死目录**:活目录一律留在 workspaces 里,冷会话定位靠它;
            // 唯一例外是已确认从磁盘消失的驱动 worktree,会被顺手摘掉。
            //
            // 整个应答搬到**独立 task** 里做,而不是在本臂内联等待。列表要扫
            // 每个索引目录(逐条读 meta 文件),目录多、盘慢时这段 IO 会把这
            // 一个主循环 task 整个占住:期间收到的 `turn/interrupt` 只能干等,
            // 用户看到的就是「点了 Stop 没反应」。主 runtime 是多线程的,把
            // 列表挪到别的 worker 后,主循环立刻回到 `select!`。
            //
            // 代价是扫目录期间不能借 `&mut threads`。故先把「每个 thread 此刻
            // 的状态」快照成 `HashMap<String, ThreadStatus>`,任务按快照出 JSON
            // ——除了状态来源,输出与内联版本逐字相同。
            let dirs = state.workspaces.list();
            let statuses: HashMap<String, ThreadStatus> = state
                .threads
                .iter()
                .map(|(tid, s)| {
                    (
                        tid.clone(),
                        *s.status.lock().unwrap_or_else(|p| p.into_inner()),
                    )
                })
                .collect();
            let hub = Arc::clone(state.hub);
            let client = state.client.clone();
            let workspaces = Arc::clone(state.workspaces);
            // 关掉组长时**连懒惰种组长都不该发生**：那是磁盘副作用，不是显示
            // 问题。判定函数是 `Arc`、可以搬进 `spawn_blocking`，但这里按请求
            // 现调一次并拷成 `bool`：快照的单位是「这一次列举」，不是「装配」。
            let seed_lead = (state.lead_gate)();
            // 懒建组长时同时写下基线：组长会话随后照常跑工具，没有基线的 meta
            // 会在下一次激活时被当成「历史无证据」而退回只读（见
            // `session_sandbox::resolve_activation_baseline_for_role`）。
            // 在这里算一次即快照，与 `seed_lead` 同一单位（这一次列举）。
            let seed_baseline = crate::session_sandbox::SandboxBaseline::from_parts(
                state.cfg.sandbox,
                state.cfg.sandbox_promotable,
            );
            let if_none_match = req
                .params
                .get("ifNoneMatch")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            // 在搬进别处之前先读快照：本臂之后不再持有 `state`。
            let running_subagents = state.running_subagents;
            tokio::spawn(async move {
                let reply = tokio::task::spawn_blocking(move || {
                    let payload = build_list_all_response(
                        &dirs,
                        &workspaces,
                        &statuses,
                        seed_lead,
                        seed_baseline,
                    );
                    apply_list_etag_with_subagents(
                        payload,
                        if_none_match.as_deref(),
                        running_subagents,
                    )
                })
                .await;
                let body = match reply {
                    Ok(body) => body,
                    Err(error) => {
                        eprintln!("[app-server] thread/listAll task failed: {error}");
                        json!({ "groups": [], "pinned": [] })
                    }
                };
                let _ = write_response(&hub, &client, ok_response(id, body)).await;
            });
            Ok(Flow::Continue)
        }
        _ => Ok(Flow::Unknown),
    }
}

/// 一条扫描到的 meta 及它所在目录的「未恢复 partial」探测结果。
///
/// `has_pending_turn` 必须用扫描该 meta 的目录的 [`ThreadStore`] 判定
/// （见 [`scan_workspace_metas`] 注释）；是否真的对外报为中断再由
/// `thread_summary_json_with_status` 按内存状态（仅 `Idle`）决定。
pub(crate) struct ScannedMeta {
    pub meta: crate::thread_store::ThreadMeta,
    pub has_pending_turn: bool,
}

/// 扫描索引里的每个工作目录，产出 `(目录, metas)`。
///
/// 每条 meta 随附它所在目录的 `.partial.json` 探测结果（[`ScannedMeta`]）。
/// `pending` 在**扫描该 meta 的目录**的 store 上算：`ThreadMeta.cwd` 可能为空
/// （重建的 meta），目录才是可靠的 store 根。`None` 表示「这个目录不该有内容」：
/// 路径不可用，或读取失败（权限、IO 抖动）。调用方据此把该组留成空组——与改造前
/// 「读错误降级为空组」的可见性一致。
///
/// 每个**空**项目目录顺便确保有组长（`ensure_lead_meta`）：侧栏里本就没有任何
/// 条目的项目也应有组长入口。限定「没有任何会话」的理由见 `thread/listAll` 臂内
/// 注释；读失败的目录不写（读不到就不该有副作用）；看板 worktree 绝不种组长
/// （真机上的 9 个幽灵组长正是从这里漏出去的）。
///
/// 这个是**纯阻塞函数**，由 `spawn_blocking` 调用：它只碰磁盘，不碰主循环状态，
/// 因此可以整体挪出 `select!`，避免一次长扫描把 `turn/interrupt` 一起堵住。
// 生产路径由 `build_list_all_response` 调用；`pub(crate)` 是给 `mod.rs` 里的
// `scan_workspace_metas_for_test` 测试钩子用的。
pub(crate) fn scan_workspace_metas(
    dirs: &[String],
    seed_lead: bool,
    seed_baseline: crate::session_sandbox::SandboxBaseline,
) -> Vec<(String, Option<Vec<ScannedMeta>>)> {
    let mut out = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let path = Path::new(dir);
        let store = crate::thread_store::ThreadStore::new(path);
        if !path.is_dir() {
            super::meta_cache::global_meta_cache().evict_dir(store.root());
            out.push((dir.clone(), None));
            continue;
        }
        let mut metas = match super::meta_cache::global_meta_cache().list_dir(store.root()) {
            Ok(metas) => metas,
            Err(e) => {
                eprintln!("[app-server] thread/listAll failed to list {dir}: {e}");
                out.push((dir.clone(), None));
                continue;
            }
        };
        // 条件从「本项目一个会话都没有」放宽为「本项目还没有组长」：有普通会话的
        // 项目同样需要组长入口，而此前只有空项目才会被种。判据用 `is_lead_meta`
        // （那个函数会一并排除卡片 worktree 里误落盘的假组长），与 `find_lead`
        // 同一来源。
        let has_lead = metas.iter().any(crate::thread_store::is_lead_meta);
        if seed_lead && !has_lead && !crate::driver_worktree::is_driver_worktree(path) {
            if let Err(e) =
                crate::lead::ensure_lead_meta_with_baseline(&store, path, Some(seed_baseline))
            {
                eprintln!("[app-server] thread/listAll could not ensure a lead for {dir}: {e}");
            }
            // 新落的组长 meta 并入本轮列举结果，否则「本目录的会话」是懒创建
            // **之前**的快照，刚种下的组长在这次响应里就不可见。
            //
            // 同样走缓存：新文件不在缓存里，会被自动读入并记住，不需特判。
            if let Ok(fresh) = super::meta_cache::global_meta_cache().list_dir(store.root()) {
                metas = fresh;
            }
        }
        // 反向索引预热：这次列举扫到的所有会话都属于 `dir`，顺手登记进进程级
        // 反向索引，这样重启后首次 `listAll` 就把全量冷会话预热好，后续打开任意
        // 旧会话都是 O(1) 命中（整批只取一次写锁，已登记的条目跳过）。
        crate::server::thread_index::register_thread_dirs(
            path,
            metas.iter().map(|m| m.thread_id.as_str()),
        );
        out.push((
            dir.clone(),
            Some(
                metas
                    .into_iter()
                    .map(|meta| ScannedMeta {
                        has_pending_turn: store.has_pending_turn(&meta.thread_id),
                        meta,
                    })
                    .collect(),
            ),
        ));
    }
    out
}
/// 构造 `thread/listAll` 的应答体（可离开主循环执行：不持主循环状态、不借
/// `&mut threads`；但会顺带把已确认消失的驱动 worktree 从索引里摘掉）。
///
/// 分组规则与臂内联版本逐字相同，唯一差别是状态来自 `statuses` 快照：
/// 扫描在独立 task 里跑，拿不到 `&mut threads`。
fn build_list_all_response(
    dirs: &[String],
    workspaces: &Arc<WorkspaceIndex>,
    statuses: &HashMap<String, ThreadStatus>,
    seed_lead: bool,
    seed_baseline: crate::session_sandbox::SandboxBaseline,
) -> serde_json::Value {
    let status_of = |m: &crate::thread_store::ThreadMeta| {
        statuses
            .get(&m.thread_id)
            .copied()
            .unwrap_or(ThreadStatus::Idle)
    };
    let summary = |m: &crate::thread_store::ThreadMeta, has_pending_turn: bool| {
        thread_summary_json_with_status(m, status_of(m), has_pending_turn)
    };
    // 组顺序:先索引目录(保持最近在前),再追加索引外的新项目组。
    let mut order: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut exists_of: HashMap<String, bool> = HashMap::new();
    let mut plain: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
    let mut cards: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
    let mut stale_driver_worktrees: Vec<String> = Vec::new();
    let mut fold_driver_cards =
        |metas: &[ScannedMeta],
         seen: &mut HashSet<String>,
         order: &mut Vec<String>,
         exists_of: &mut HashMap<String, bool>| {
            // 驱动会话:归入 driver_project 指定的组(可为索引外的项目)。
            for s in metas.iter().filter(|s| s.meta.driver_project.is_some()) {
                let m = &s.meta;
                let target = m.driver_project.clone().unwrap();
                if seen.insert(target.clone()) {
                    order.push(target.clone());
                    exists_of.insert(target.clone(), Path::new(&target).is_dir());
                }
                exists_of
                    .entry(target.clone())
                    .or_insert_with(|| Path::new(&target).is_dir());
                cards
                    .entry(target)
                    .or_default()
                    .push(summary(m, s.has_pending_turn));
            }
        };

    for (dir, metas) in scan_workspace_metas(dirs, seed_lead, seed_baseline) {
        // 驱动 worktree(`.worktrees/kanban*`)不是项目：无论目录是否存在、读取是否
        // 失败、里面是否躺着误落盘的幽灵组长，都**永不**顶层成组，也不贡献「自己的
        // 会话」。此前判定写在 `let Some(metas) = metas else { continue; }` 之后，
        // 导致 worktree 被删后早退跳过抑制，反而以 `exists: false` 顶层目录冒出来。
        let driver_worktree = crate::driver_worktree::is_driver_worktree(Path::new(&dir));
        if driver_worktree {
            let Some(metas) = metas else {
                // 仅当确认目录已从磁盘消失才回收索引；目录还在只是临时 IO/权限错误时
                // 不动索引，避免误删活跃卡片会话的发现入口。
                if !Path::new(&dir).is_dir() {
                    stale_driver_worktrees.push(dir);
                }
                continue;
            };
            fold_driver_cards(&metas, &mut seen, &mut order, &mut exists_of);
            continue;
        }

        if seen.insert(dir.clone()) {
            order.push(dir.clone());
            exists_of.insert(dir.clone(), Path::new(&dir).is_dir());
        }
        // `None` = 失效目录或读失败：普通用户目录照留（threads 空），与抽取前一致。
        let Some(metas) = metas else {
            continue;
        };
        let own: Vec<&ScannedMeta> = metas
            .iter()
            .filter(|s| s.meta.driver_project.is_none())
            .collect();
        // 该目录有「自己的」普通会话(或本就为空)才作为顶层组保留;
        // 否则只含驱动会话，归拢后被抑制。
        if !own.is_empty() || metas.is_empty() {
            for s in own {
                plain
                    .entry(dir.clone())
                    .or_default()
                    .push(summary(&s.meta, s.has_pending_turn));
            }
        } else {
            seen.remove(&dir);
            order.retain(|d| d != &dir);
        }
        fold_driver_cards(&metas, &mut seen, &mut order, &mut exists_of);
    }

    // 惰性自愈：把本次扫到的已消失驱动 worktree 一次性从 `workspaces.json` 摘除，
    // 放在 `collect_pinned` 之前让后续置顶收集立刻少扫这批死路径。失败只记日志，
    // 不阻断 `thread/listAll` 正常返回。
    if !stale_driver_worktrees.is_empty()
        && let Err(e) = workspaces.remove_many(&stale_driver_worktrees)
    {
        eprintln!("[app-server] failed to prune stale driver worktrees: {e}");
    }

    let groups: Vec<serde_json::Value> = order
        .iter()
        .map(|ws| {
            let mut merged = plain.remove(ws).unwrap_or_default();
            if let Some(mut folded) = cards.remove(ws) {
                merged.append(&mut folded);
            }
            // 先收集 id 再 `json!`：`merged` 在 `json!` 里被移动，之后就拿不到了。
            let live_ids: Vec<String> = merged
                .iter()
                .filter_map(|t| t["thread_id"].as_str().map(str::to_string))
                .collect();
            json!({
                "workspace": ws,
                "exists": exists_of.get(ws).copied().unwrap_or(false),
                "threads": merged,
                "groups": groups_json(ws, &live_ids),
            })
        })
        .collect();
    // `collect_pinned` 只回 meta，不带它来自哪个目录；用索引重新定位该 thread 的
    // store（meta 的 cwd 可能为空，目录才是可靠的 store 根）再探测未恢复 partial。
    let pinned: Vec<serde_json::Value> = collect_pinned(workspaces)
        .iter()
        .map(|m| {
            let has_pending_turn = find_thread_dir(workspaces, &m.thread_id).is_some_and(|dir| {
                crate::thread_store::ThreadStore::new(&dir).has_pending_turn(&m.thread_id)
            });
            summary(m, has_pending_turn)
        })
        .collect();
    json!({ "groups": groups, "pinned": pinned })
}
/// 某目录的分组表，供 `thread/listAll` 随目录一起下发。
///
/// **只读**：读路径不写盘。过滤掉的悬空成员要等到下一次写操作才真正从文件里
/// 消失（见 spec「列表」一节）——列表请求是高频路径，不该因为它触发磁盘写。
///
/// `live_ids` 是本次扫描出的、属于该目录的全部 thread id：既保证「成员仍存在」，
/// 也保证「成员仍属于这个目录」（跨目录的脏数据在这里被剔除）。
fn groups_json(workspace: &str, live_ids: &[String]) -> serde_json::Value {
    let live: HashSet<&str> = live_ids.iter().map(String::as_str).collect();
    let mut groups = crate::group_store::load(Path::new(workspace));
    crate::group_store::prune(&mut groups, |id| live.contains(id));
    serde_json::Value::Array(
        groups
            .into_iter()
            .map(|g| {
                json!({
                    "id": g.id,
                    "name": g.name,
                    "description": g.description,
                    "threadIds": g.thread_ids,
                })
            })
            .collect(),
    )
}

/// 对 `build_list_all_response` 产出的 `{ groups, pinned }` 序列化 JSON 计算
/// 确定性 ETag（`v1:<16-lowercase-hex>`）。
///
/// `serde_json::Value::Object` 底层为 `BTreeMap`，字段顺序稳定；任意对外字段
/// 变动（标题、标签、运行态、分组、置顶顺序等）都会改变摘要。
fn compute_list_etag(payload: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(3 + 16);
    hex.push_str("v1:");
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// 按条件请求语义包装 `thread/listAll` 响应：
/// - 命中 `if_none_match` → `{ "unchanged": true, "etag": ... }`
/// - 未命中或未传 → 在原 `{ groups, pinned }` 顶层附加 `"etag"`。
fn apply_list_etag(
    mut payload: serde_json::Value,
    if_none_match: Option<&str>,
) -> serde_json::Value {
    let etag = compute_list_etag(&payload);
    if let Some(expected) = if_none_match.filter(|s| !s.is_empty())
        && expected == etag
    {
        return json!({ "unchanged": true, "etag": etag });
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("etag".to_string(), json!(etag));
    }
    payload
}

/// 在 `apply_list_etag` 的基础上附带全局运行中 subagent 数快照。
///
/// 委托给 `apply_list_etag` 算摘要并插入 `etag`，**再**追加 `running_subagents`：
/// 前者对不含该字段的 payload 计算摘要，所以 subagent 数天然不进 ETag（否则每个
/// subagent 启停都会让全量会话列表缓存失效）。`unchanged` 响应**不带**该字段——
/// 命中条件请求时沿用客户端已有的值，实时变化另由 `agent/runningCount/updated` 推送。
fn apply_list_etag_with_subagents(
    payload: serde_json::Value,
    if_none_match: Option<&str>,
    running_subagents: usize,
) -> serde_json::Value {
    let mut result = apply_list_etag(payload, if_none_match);
    if result.get("unchanged").is_some() {
        return result;
    }
    if let Some(obj) = result.as_object_mut() {
        obj.insert("running_subagents".to_string(), json!(running_subagents));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload(title: &str, status: &str) -> serde_json::Value {
        json!({
            "groups": [{
                "workspace": "/tmp/ws-a",
                "exists": true,
                "threads": [{
                    "thread_id": "t1",
                    "title": title,
                    "status": status,
                }],
                "groups": [],
            }],
            "pinned": [],
        })
    }

    #[test]
    fn etag_format_is_v1_plus_16_lowercase_hex_and_deterministic() {
        let p1 = sample_payload("hello", "idle");
        let p2 = sample_payload("hello", "idle");
        let e1 = compute_list_etag(&p1);
        let e2 = compute_list_etag(&p2);
        assert_eq!(e1, e2);
        let hex = e1.strip_prefix("v1:").expect("etag must start with v1:");
        assert_eq!(hex.len(), 16);
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn apply_list_etag_without_if_none_match_returns_full_payload_with_etag() {
        let payload = sample_payload("hello", "idle");
        let expected_etag = compute_list_etag(&payload);
        let res = apply_list_etag(payload, None);
        assert!(res.get("unchanged").is_none());
        assert_eq!(res["etag"].as_str(), Some(expected_etag.as_str()));
        assert!(res["groups"].is_array());
        assert!(res["pinned"].is_array());
    }

    #[test]
    fn apply_list_etag_matching_if_none_match_returns_unchanged_without_lists() {
        let payload = sample_payload("hello", "idle");
        let etag = compute_list_etag(&payload);
        let res = apply_list_etag(payload, Some(&etag));
        assert_eq!(res["unchanged"], json!(true));
        assert_eq!(res["etag"].as_str(), Some(etag.as_str()));
        assert!(res.get("groups").is_none());
        assert!(res.get("pinned").is_none());
    }

    #[test]
    fn apply_list_etag_changes_on_any_field_mutation_and_misses_old_etag() {
        let before = sample_payload("hello", "idle");
        let old_etag = compute_list_etag(&before);

        let after_title = sample_payload("renamed", "idle");
        let res_title = apply_list_etag(after_title, Some(&old_etag));
        assert!(res_title.get("unchanged").is_none());
        assert_ne!(res_title["etag"].as_str(), Some(old_etag.as_str()));
        assert!(res_title["groups"].is_array());

        let after_status = sample_payload("hello", "running");
        let res_status = apply_list_etag(after_status, Some(&old_etag));
        assert!(res_status.get("unchanged").is_none());
        assert_ne!(res_status["etag"].as_str(), Some(old_etag.as_str()));
    }

    #[test]
    fn apply_list_etag_treats_empty_or_malformed_if_none_match_as_miss() {
        let payload = sample_payload("hello", "idle");
        let res_empty = apply_list_etag(payload.clone(), Some(""));
        assert!(res_empty.get("unchanged").is_none());
        assert!(res_empty["groups"].is_array());

        let res_bad = apply_list_etag(payload, Some("not-an-etag"));
        assert!(res_bad.get("unchanged").is_none());
        assert!(res_bad["groups"].is_array());
    }

    fn store_meta(id: &str, pin_seq: Option<i64>) -> crate::thread_store::ThreadMeta {
        crate::thread_store::ThreadMeta {
            thread_id: id.into(),
            cwd: String::new(),
            model: "m".into(),
            created_at: 1,
            updated_at: 2,
            title: Some(id.into()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq,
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
            sandbox_baseline: None,
        }
    }

    fn non_empty_partial() -> crate::thread_store::PartialTurn {
        crate::thread_store::PartialTurn {
            turn_id: "turn-1".into(),
            items: vec![crate::protocol::Item::AgentMessage {
                id: "item-1".into(),
                text: "half".into(),
            }],
            ..Default::default()
        }
    }

    fn build_for(
        dir: &std::path::Path,
        statuses: &HashMap<String, ThreadStatus>,
    ) -> serde_json::Value {
        let workspaces = Arc::new(WorkspaceIndex::new(dir.join("workspaces.json")));
        workspaces.add(dir).unwrap();
        let dirs = vec![dir.to_string_lossy().to_string()];
        build_list_all_response(
            &dirs,
            &workspaces,
            statuses,
            false,
            crate::session_sandbox::SandboxBaseline::from_parts(
                yi_agent_tools::SandboxMode::WorkspaceWrite,
                false,
            ),
        )
    }

    #[test]
    fn list_all_flags_idle_sessions_with_a_pending_partial_and_omits_the_key_otherwise() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::thread_store::ThreadStore::new(dir.path());
        store.create(&store_meta("t-idle", None)).unwrap();
        store.create(&store_meta("t-running", None)).unwrap();
        store.create(&store_meta("t-pinned", Some(7))).unwrap();
        store.write_partial("t-idle", &non_empty_partial()).unwrap();
        store
            .write_partial("t-running", &non_empty_partial())
            .unwrap();
        store
            .write_partial("t-pinned", &non_empty_partial())
            .unwrap();

        let statuses = HashMap::from([
            ("t-idle".to_string(), ThreadStatus::Idle),
            ("t-running".to_string(), ThreadStatus::Running),
        ]);
        let payload = build_for(dir.path(), &statuses);

        let threads: Vec<&serde_json::Value> = payload["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["threads"].as_array().unwrap().iter())
            .collect();
        let find = |id: &str| {
            threads
                .iter()
                .find(|t| t["thread_id"].as_str() == Some(id))
                .unwrap_or_else(|| panic!("{id} missing: {payload}"))
        };

        assert_eq!(
            find("t-idle")["has_interrupted_turn"],
            json!(true),
            "idle + non-empty partial must flag the session"
        );
        assert!(
            find("t-running").get("has_interrupted_turn").is_none(),
            "a running session's partial is a normal checkpoint, not an interruption: {payload}"
        );

        let pinned = &payload["pinned"][0];
        assert_eq!(pinned["thread_id"], json!("t-pinned"));
        assert_eq!(
            pinned["has_interrupted_turn"],
            json!(true),
            "pinned rows must carry the same flag: {payload}"
        );
    }

    #[test]
    fn list_all_omits_has_interrupted_turn_when_no_partial_exists() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::thread_store::ThreadStore::new(dir.path());
        store.create(&store_meta("t1", None)).unwrap();
        let payload = build_for(dir.path(), &HashMap::new());
        let row = &payload["groups"][0]["threads"][0];
        assert_eq!(row["thread_id"], json!("t1"));
        assert!(
            row.get("has_interrupted_turn").is_none(),
            "normal sessions must stay byte-identical: {payload}"
        );
    }

    /// `running_subagents` 是**展示快照**，不进 ETag：否则每个 subagent 启停
    /// 都会令全量会话列表缓存失效。数字变化不得改变摘要，也不得让 `unchanged`
    /// 的条件请求落空。
    #[test]
    fn attach_running_subagents_does_not_change_etag() {
        let base = json!({ "groups": [], "pinned": [] });
        let first = apply_list_etag_with_subagents(base.clone(), None, 0);
        let second = apply_list_etag_with_subagents(base.clone(), None, 5);
        assert_eq!(first["etag"], second["etag"]);
        assert_eq!(first["running_subagents"], 0);
        assert_eq!(second["running_subagents"], 5);

        let etag = first["etag"].as_str().unwrap();
        let unchanged = apply_list_etag_with_subagents(base, Some(etag), 9);
        assert_eq!(unchanged["unchanged"], true);
        // 条件命中时不得携带计数：缓存保持原样，计数只走全量回包与广播。
        assert!(unchanged.get("running_subagents").is_none());
    }
}
