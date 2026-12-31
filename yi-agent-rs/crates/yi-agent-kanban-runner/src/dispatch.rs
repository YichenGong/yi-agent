//! 插件侧查询的分派逻辑。
//!
//! 宿主只转发、不解释：`method` 与 `params` 原样送到这里，这里回一个
//! `serde_json::Value` 或一条错误消息。I/O 只发生在这个模块里，socket 层
//! 只负责编解码，因此全部分支都能用纯函数测试。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use yi_agent_kanban_core::card_id::card_id_for;
use yi_agent_kanban_core::inbox::{
    deliver_card_with_deps, deliver_merge_card, deliver_prequeued_card,
    deliver_promote_card_with_deps,
};
use yi_agent_kanban_core::layout::project_preferences_path;
use yi_agent_kanban_core::promotion::validate_promotion;
use yi_agent_kanban_core::switch::{SwitchValue, read_layer, resolve, write_layer};

use crate::service::BoardService;

/// 进程内单例：按 `state_dir` 复用同一个 `Arc<BoardService>`。
///
/// 每个查询请求都新建 `BoardService` 会丢掉内存中的 lease——`flock` 随对象
/// drop 释放，于是 `next_launch` 连调两次都能拿到「同一个」名额，
/// `mark_running` 之后的槽位记账也随之漂移。所以查询分派与推进循环必须共享
/// 同一实例，`OnceLock<Mutex<HashMap<…>>>` 就是那个「同一实例」。
fn service_for(state_dir: &Path) -> Arc<BoardService> {
    static SERVICES: OnceLock<Mutex<HashMap<PathBuf, Arc<BoardService>>>> = OnceLock::new();
    let registry = SERVICES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut services = registry.lock().unwrap_or_else(|poison| poison.into_inner());
    services
        .entry(state_dir.to_path_buf())
        .or_insert_with(|| {
            // project_root 由 state_dir 推导；home 走真实的 `global_leases_dir`。
            Arc::new(BoardService::new(
                state_dir.to_path_buf(),
                yi_agent_kanban_core::layout::project_root(state_dir),
                None,
            ))
        })
        .clone()
}

/// 卡片 id 的形状守卫：非空、且不含路径分隔符（`.` / `..` 也拒）。
///
/// id 正常是 slug，但 IPC 的 `promote` 会把调用方给的 id 直接拼进
/// `<inbox>/<id>.promote.json`；`"../../x"` 这类 id 会写到 inbox 之外，
/// 属于「输入即写入」。CLI 走的是「先查看板」，看板里没有这种 id，所以它在
/// 查板那步就挡住了；IPC 必须显式挡一次，才与 CLI 对同一输入一致。
fn valid_promote_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains('/') && !id.contains('\\')
}

/// 解析投递类方法（`enqueue` / `promote`）的可选 `depends_on`。
///
/// 缺字段 = 没有依赖（这两个方法的口径与 `card.deps` 相反：后者必须显式给出
/// 空数组才叫清空，因为「漏参」在那里等于一次静默删依赖；而建卡/提升不带依赖
/// 本来就是常态，要求调用方每次都写 `[]` 只会让旧调用方集体报错）。
/// 字段存在时必须是**非空字符串**组成的数组：`""` 会拼进投递 id，`1` 这类
/// 非字符串则是调用方 bug，都不能被悄悄当成「没有依赖」。
fn optional_depends_on(params: &Value) -> Result<Vec<String>, String> {
    let Some(raw) = params.get("depends_on") else {
        return Ok(Vec::new());
    };
    raw.as_array()
        .ok_or_else(|| "`depends_on` must be an array of card ids".to_string())?
        .iter()
        .map(|dep| {
            dep.as_str()
                .filter(|dep| !dep.is_empty())
                .map(str::to_string)
                .ok_or_else(|| "`depends_on` only accepts non-empty card ids".to_string())
        })
        .collect()
}

/// 投递前的依赖预检：看板 + 同 tick 待消费投递。
///
/// `pending_non_prequeued_ids` 补上「同 tick 的前置还没进板」这一窗口。
///
/// 必须在写 inbox **之前**跑：被拒的投递一旦留下文件，runner 会替调用方排进
/// 一张注定被回滚的卡，错误也就从「命令行立刻可见」退化成一 tick 之后的归档。
/// 去重后的结果写进投递，消费端再校验时与这里一致。CLI 与 IPC 两条投递路径
/// 共用本函数，避免校验规则被复制成两套。
pub(crate) fn validate_delivery_deps(
    state_dir: &Path,
    card_id: &str,
    deps: &[String],
) -> Result<Vec<String>, String> {
    if deps.is_empty() {
        return Ok(Vec::new());
    }
    let board = crate::persist::load_board(&state_dir.join("board.json"));
    let pending = yi_agent_kanban_core::inbox::pending_non_prequeued_ids(state_dir);
    let card = yi_agent_kanban_core::card::CardId::new(card_id);
    let requested: Vec<yi_agent_kanban_core::card::CardId> = deps
        .iter()
        .cloned()
        .map(yi_agent_kanban_core::card::CardId::new)
        .collect();
    let validated = board
        .validate_depends_on(&card, &requested, &pending)
        .map_err(|error| error.to_string())?;
    // 回来的是去重后的 id：投递文件写这一份，消费端再校验也不会与这里不一致。
    Ok(validated.into_iter().map(|dep| dep.0).collect())
}

/// 处理一条查询。`global` 是全局层开关（由调用方读好传入，测试因此不必碰 `HOME`）。
pub fn dispatch_with_global(
    state_dir: &Path,
    global: Option<SwitchValue>,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    dispatch_with_home(
        state_dir,
        yi_agent_kanban_core::calendar::ConcurrencyCalendar::home_dir().as_deref(),
        global,
        method,
        params,
    )
}

/// 同 [`dispatch_with_global`]，但由调用方指定「全局层」的 home。
///
/// 生产入口从 `HOME` 取；测试用它注入 `TempDir`，否则 `settings.write` 会写到
/// 跑测试的那个用户的真实配置里。
pub fn dispatch_with_home(
    state_dir: &Path,
    home: Option<&Path>,
    global: Option<SwitchValue>,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let service = service_for(state_dir);
    dispatch_ledgered(&service, state_dir, home, global, method, params)
}

/// 解析 `driver/next` 参数里的 `capabilities.actions`。
///
/// 缺这块（旧宿主）或任何形状不对的地方一律得到**空集**：能力是「宿主保证能执行
/// 的动作」，猜错方向很贵——多认一个，插件会派一个宿主执行不了的动作；少认一个，
/// 只是保守排队（并如实展示原因）。非字符串项直接忽略，不让一条脏数据整拍失败。
pub(crate) fn parse_capabilities(params: &Value) -> crate::service::DriverCapabilities {
    crate::service::DriverCapabilities {
        actions: params
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("actions"))
            .and_then(Value::as_array)
            .map(|actions| {
                actions
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// 分派入口本体。`service` 必须是推进循环持有的那个实例——`list` 与 `board.*`
/// 都从它读写看板与槽位租约，换成别的实例会让内存里的 lease 对不上账。
pub fn dispatch_with_service(
    service: &BoardService,
    state_dir: &Path,
    global: Option<SwitchValue>,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let home = yi_agent_kanban_core::calendar::ConcurrencyCalendar::home_dir();
    dispatch_ledgered(service, state_dir, home.as_deref(), global, method, params)
}

/// 清单声明的业务方法名 → 本模块内部分派用的名字。
///
/// 两套名字各有来源，谁都不能改对方。发布清单的 `methods[].name` 由 G1 的
/// schema 固定为 `namespace/verb` 且每段只允许 camelCase——`switch.read` 与
/// `enqueue_prequeued` 在那里都是非法写法。而这里的 match 臂是旧 supervisor
/// 协议（`plugin/query`）的线上名字，已在用的调用方按裸名问话，改名会打断它们。
///
/// 所以翻译放在这一层：清单名是**对外契约**，裸名是**内部实现**，中间这张表
/// 是唯一允许两者发生关系的地方。把别名写进 match 臂做不到——契约检查器会从
/// `dispatch_in` 的 match 表抽取 IPC 方法清单，多出来的名字会被判为「源码里
/// 存在但契约里没分类」，而它们本来就不该出现在旧协议的方法表里。
///
/// 表必须与 `kanban/plugin.json` 的 `methods` 逐条对应；
/// 漏一条会让那个方法在受管入口下报 `unknown method`，多一条则是死代码。
fn bare_method(method: &str) -> &str {
    match method {
        "board/list" => "list",
        "board/enqueue" => "enqueue",
        "board/enqueuePrequeued" => "enqueue_prequeued",
        "board/promote" => "promote",
        "board/readSwitch" => "switch.read",
        "board/writeSwitch" => "switch.write",
        // Settings reads are `board/prefs`, not `board/readSettings`: the
        // manifest checker refuses any Read method whose name contains a
        // destructive verb ("settings" contains "set"), and the rule is worth
        // keeping blunt rather than teaching it about word boundaries.
        "board/prefs" => "settings.read",
        "board/storePrefs" => "settings.write",
        "board/startLifecycle" => "lifecycle/create",
        "board/stopLifecycle" => "lifecycle/remove",
        "board/setDeps" => "card.deps",
        "board/operation" => "board.operation",
        other => other,
    }
}

/// 账本包装层：带 `request_id` 的写先结算，再进方法表。
///
/// 包装层刻意不叫 `dispatch_in`：那个名字属于契约，`check-contracts.mjs`
/// 按它定位方法表并抽取 IPC 方法清单。把它挪给包装层，抽取器就抽不到任何
/// 方法，而那条检查在空表时只报"正则过期"——很容易被当成无关噪声忽略掉。
/// 方法表留在原名下，包装层另起一个名字。（这段文字也刻意不写出那个带括号
/// 的函数签名：抽取器在源码里做字面量查找，写在注释里会先命中注释。）
fn dispatch_ledgered(
    service: &BoardService,
    state_dir: &Path,
    home: Option<&Path>,
    global: Option<SwitchValue>,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    // 声明名在进入分派前翻译成内部名：见 `bare_method` 的两套名字说明。
    let method = bare_method(method);

    // 写操作先过账本：带 `request_id` 的写按 `(id, method, params)` 幂等，
    // 崩溃或断线后重复查询得到 committed/unknown，而不是再投递一次。
    // 读操作与不带 id 的写（旧 supervisor 协议）直接走下面的分派——旧协议
    // 没有 requestId 字段，替它编一个会让"重试"和"新请求"分不开。
    if let Some(request_id) = params
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        && is_write(method)
    {
        let ledger = crate::operations::OperationLedger::open(state_dir);
        return match ledger.settle(request_id, method, params, || {
            dispatch_in(service, state_dir, home, global, method, params)
        }) {
            Ok(crate::operations::Settled::Executed { result }) => Ok(result),
            Ok(crate::operations::Settled::Replayed { result }) => Ok(result),
            Ok(crate::operations::Settled::PreviouslyRejected { error }) => Err(error),
            // 受理过但结论不可知：如实报告，不重跑。（重跑正是这条规则要防的。）
            Ok(crate::operations::Settled::Unknown) => Err(format!(
                "request {request_id} was accepted but its outcome is unknown;                      query `board/operation` instead of retrying"
            )),
            Err(error) => Err(error.to_string()),
        };
    }

    dispatch_in(service, state_dir, home, global, method, params)
}

/// 带 `request_id` 的写操作需要结算；其余方法不记流水。
///
/// 判据是"改业务状态"，与 `contract/managed-v1.json` 的 effect 同源：
/// Launch 产生新自动任务、Write/QuotaWrite/Resident 改状态，都算写。
fn is_write(method: &str) -> bool {
    matches!(
        method,
        "enqueue"
            | "enqueue_prequeued"
            | "promote"
            | "enqueue_merge"
            | "switch.write"
            | "board.next_launch"
            | "board.mark_running"
            | "board.mark_terminal"
            | "board.release"
            | "merge_request"
            | "merge_finish"
            | "merge_recover"
            | "merge_cancel"
            | "merge_prioritize"
            | "resume_stale"
            | "cancel_card"
            | "card.state"
            | "card.deps"
            | "lifecycle/create"
            | "lifecycle/remove"
            | "settings.write"
    )
}

/// 方法表本体。`home` 决定全局配置文件落在哪（`None` = 没有全局层可写）。
fn dispatch_in(
    service: &BoardService,
    state_dir: &Path,
    home: Option<&Path>,
    global: Option<SwitchValue>,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    match method {
        "list" => Ok(service.list()),
        "enqueue" => {
            let spec = params
                .get("spec_path")
                .and_then(Value::as_str)
                .ok_or_else(|| "enqueue needs a `spec_path`".to_string())?;
            let plan = params
                .get("plan_path")
                .and_then(Value::as_str)
                .ok_or_else(|| "enqueue needs a `plan_path`".to_string())?;
            // 校验先做：拒绝的投递必须一个字节都不落盘，否则 runner 会替调用方
            // 把一张注定失败的卡片排进队列。
            validate_promotion(Path::new(spec), Path::new(plan))
                .map_err(|error| error.to_string())?;
            let id = card_id_for(spec, plan);
            let depends_on = optional_depends_on(params)?;
            let depends_on = validate_delivery_deps(state_dir, &id, &depends_on)?;
            deliver_card_with_deps(state_dir, &id, spec, plan, &depends_on)
                .map_err(|error| format!("could not deliver the card: {error}"))?;
            Ok(json!({ "id": id }))
        }
        "enqueue_prequeued" => {
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| "enqueue_prequeued needs a `title`".to_string())?;
            if title.trim().is_empty() {
                return Err("enqueue_prequeued needs a non-empty `title`".to_string());
            }
            // 来源会话可选：桌面面板带上当前会话，其它调用方可以不带。
            let origin_thread_id = params
                .get("origin_thread_id")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty());
            let id = service.next_free_prequeued_id(title, chrono::Local::now());
            deliver_prequeued_card(state_dir, &id, title, origin_thread_id)
                .map_err(|error| format!("could not deliver the card: {error}"))?;
            Ok(json!({ "id": id }))
        }
        "promote" => {
            let card_id = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "promote needs an `id`".to_string())?;
            let spec = params
                .get("spec_path")
                .and_then(Value::as_str)
                .ok_or_else(|| "promote needs a `spec_path`".to_string())?;
            let plan = params
                .get("plan_path")
                .and_then(Value::as_str)
                .ok_or_else(|| "promote needs a `plan_path`".to_string())?;
            // 校验先做：拒绝的投递必须一个字节都不落盘。
            validate_promotion(Path::new(spec), Path::new(plan))
                .map_err(|error| error.to_string())?;
            // 再做 id 形状守卫与查板——两者都必须在任何投递落盘之前，否则调用方
            // 给的 `"../../x"` 会先在 inbox 外留下一个杂散文件（见 `valid_promote_id`）。
            if !valid_promote_id(card_id) {
                return Err("promote needs a valid card id".to_string());
            }
            let board = crate::persist::load_board(&state_dir.join("board.json"));
            let id = yi_agent_kanban_core::card::CardId::new(card_id);
            match board.get(&id) {
                None => return Err(format!("unknown card: {card_id}")),
                Some(card) if card.state != yi_agent_kanban_core::card::CardState::PreQueued => {
                    return Err(format!(
                        "card {card_id} is not pre-queued (state: {:?})",
                        card.state
                    ));
                }
                Some(_) => {}
            }
            let title = params.get("title").and_then(Value::as_str);
            // 依赖校验同样在任何落盘之前。提升的目标卡此刻仍是 `PreQueued`，
            // 但 `validate_depends_on` 校验的是**它的前置**，不是它自己。
            let depends_on = optional_depends_on(params)?;
            let depends_on = validate_delivery_deps(state_dir, card_id, &depends_on)?;
            deliver_promote_card_with_deps(state_dir, card_id, spec, plan, title, &depends_on)
                .map_err(|error| format!("could not deliver the promote: {error}"))?;
            Ok(json!({ "id": card_id }))
        }
        "enqueue_merge" => {
            let source = params
                .get("source")
                .and_then(Value::as_str)
                .ok_or_else(|| "enqueue_merge needs a `source`".to_string())?;
            let project_root = yi_agent_kanban_core::layout::project_root(state_dir);
            let base = match params.get("base").and_then(Value::as_str) {
                Some(base) => base.to_string(),
                None => crate::merge::default_branch(&project_root),
            };
            // 校验先做：被拒的投递必须一个字节都不落盘（与 `enqueue` 同理）。
            yi_agent_kanban_core::promotion::validate_merge_refs(source, &base)
                .map_err(|error| error.to_string())?;
            if !crate::merge::source_branch_exists(&project_root, source) {
                return Err(format!("source branch does not exist: {source}"));
            }
            let id = service.next_free_merge_id(source, &base);
            deliver_merge_card(state_dir, &id, source, &base, None)
                .map_err(|error| format!("could not deliver the card: {error}"))?;
            Ok(json!({ "id": id }))
        }
        "switch.read" => {
            let project = read_layer(&project_preferences_path(state_dir));
            // 来源要如实报告：调用方据此知道"关着"是默认、还是有人显式关过。
            let scope = if project.is_some() {
                "project"
            } else if global.is_some() {
                "global"
            } else {
                "default"
            };
            let resolved = resolve(global, project);
            Ok(json!({ "on": resolved.is_enabled(), "source": scope }))
        }
        "switch.write" => {
            let on = params
                .get("on")
                .and_then(Value::as_bool)
                .ok_or_else(|| "switch.write needs an `on` boolean".to_string())?;
            let value = if on {
                SwitchValue::Enabled
            } else {
                SwitchValue::Disabled
            };
            let path = project_preferences_path(state_dir);
            write_layer(&path, value)
                .map_err(|error| format!("could not write {}: {error}", path.display()))?;
            Ok(json!({ "on": on }))
        }
        "driver/next" => {
            // 宿主每 tick 拉一拍：给它一份会话空闲快照与上一拍的结果，回至多一个
            // 通用动作（spec §4.2/§4.3）。参数形状不对时把话说清楚——静默当成空
            // 一拍会让宿主以为「插件没事可做」而永远推不动。
            // 解析**全部**先做完，再调 service：任何一项参数不合法都必须早于
            // 副作用（尤其是早于消费回报）。旧 `threads[]` 的保守默认值由
            // `parse_observation_input` 负责，同时它把显式 `alive` 单独记下来，
            // 缺字段就不会被包装成「宿主说它还活着」。
            let input = crate::driver_observation::parse_observation_input(params)?;
            let results: Vec<crate::service::DriverResult> = params
                .get("results")
                .map(|value| {
                    serde_json::from_value(value.clone())
                        .map_err(|error| format!("driver/next could not read `results`: {error}"))
                })
                .transpose()?
                .unwrap_or_default();

            // 全机运行会话数：宿主每拍采一次，口径是「正在调模型或正在执行进程」。
            // 缺这个字段说明宿主是旧版本——退化为看板内口径（`driver_step` 里
            // 打 warn），绝不能让整拍因此失败：那会让宿主把已经消费过的 `results`
            // 当成没送到而重发。
            let sessions_running = params
                .get("sessions")
                .and_then(|sessions| sessions.get("running"))
                .and_then(Value::as_u64)
                .map(|running| running as u32);

            let capabilities = parse_capabilities(params);

            match service.driver_step_with_loaded(
                &input,
                &results,
                sessions_running,
                &capabilities,
            )? {
                Some(action) => Ok(action.to_json()),
                // 一拍无事可做：契约形状是 `{"action": null}`。
                None => Ok(json!({ "action": null })),
            }
        }
        "board.next_launch" => {
            // 手工触发的通路（CLI / IPC），手上没有宿主那一拍的快照，只能退化为
            // 看板内口径。自动化调度一律走 `driver/next`：那里才有全机运行数。
            let calendar = load_calendar(state_dir, home);
            let limit = calendar.limit_at(chrono::Local::now()) as usize;
            let budget = limit.saturating_sub(service.board_running_count());
            match service.next_launch(budget, chrono::Local::now()) {
                Ok(Some(claim)) => Ok(json!({
                    "card_id": claim.card_id,
                    "workdir": claim.workdir,
                    "title": claim.title,
                })),
                Ok(None) => Ok(Value::Null),
                Err(error) => Err(error),
            }
        }
        "board.mark_running" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "board.mark_running needs a card_id".to_string())?;
            let thread_id = params
                .get("thread_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "board.mark_running needs a thread_id".to_string())?;
            service.mark_running(card_id, thread_id)?;
            Ok(json!({"ok": true}))
        }
        "board.mark_terminal" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "board.mark_terminal needs a card_id".to_string())?;
            let outcome = params
                .get("outcome")
                .and_then(Value::as_str)
                .ok_or_else(|| "board.mark_terminal needs an outcome".to_string())?;
            let detail = params.get("detail").and_then(Value::as_str);
            service.mark_terminal(card_id, outcome, detail)?;
            Ok(json!({"ok": true}))
        }
        "board.release" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "board.release needs a card_id".to_string())?;
            let detail = params
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("launch failed");
            service.release(card_id, detail)?;
            Ok(json!({"ok": true}))
        }
        "merge_request" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "merge_request needs a card_id".to_string())?;
            // 入队不拿锁，所以这里只有「排上了」和「不让排」两种结局。真正开跑
            // 是 daemon 下一拍的事，`status: queued` 就是那条边界的说明。
            match service.merge_request(card_id)? {
                crate::service::MergeRequest::Queued { position } => Ok(json!({
                    "status": "queued",
                    "position": position,
                })),
                crate::service::MergeRequest::Denied(reason) => {
                    Ok(json!({ "status": "denied", "reason": reason }))
                }
            }
        }
        "merge_finish" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "merge_finish needs a card_id".to_string())?;
            let status = match service.merge_finish(card_id)? {
                crate::service::MergeFinish::Released => "released",
                crate::service::MergeFinish::Cleared => "cleared",
                // 有安全记录:名额由 daemon 按 journal + 观测放,这里只报告。
                crate::service::MergeFinish::Waiting => "waiting",
            };
            Ok(json!({ "status": status }))
        }
        // 在线恢复一条 `uncertain` 的合并记录（spec §3.3 A）。与 `merge-finish
        // --recover` 的离线路径同一个结论，区别是**由运行中的 daemon 执行**：
        // 桌面端监督器会在秒级内把停掉的 daemon 拉起来，离线路径在那种环境下
        // 几乎必然撞上「插件还在运行」，所以桌面/CLI 都先走这里。
        "merge_recover" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "merge_recover needs a non-empty `card_id`".to_string())?;
            let action_id = params
                .get("action_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "merge_recover needs a non-empty `action_id`".to_string())?;
            let target_state = match params.get("target_state") {
                None | Some(Value::Null) => None,
                Some(Value::String(state)) => Some(match state.as_str() {
                    "done" => yi_agent_kanban_core::card::CardState::Done,
                    "needs_you" => yi_agent_kanban_core::card::CardState::NeedsYou,
                    other => {
                        return Err(format!(
                            "merge_recover only accepts `target_state` `done` or `needs_you`, \
                             got {other}"
                        ));
                    }
                }),
                Some(_) => {
                    return Err("merge_recover `target_state` must be a string".to_string());
                }
            };
            let outcome = service.merge_recover(card_id, action_id, target_state)?;
            Ok(json!({
                "status": "recovered",
                "card_id": outcome.card_id,
                "action_id": outcome.action_id,
                // `CardState` 以 snake_case 序列化（`needs_you`、`done`），
                // 与看板 JSON 的拼写一致；不要用 `Debug` 拼名字。
                "card_state": outcome.card_state,
            }))
        }
        // 退出合并队列。只在 `merge_queued` 上成立：已经开跑的那张不退，
        // 否则会与一轮在跑的合并会话打架（spec §4.2）。
        "merge_cancel" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "merge_cancel needs a card_id".to_string())?;
            service.merge_cancel(card_id)?;
            Ok(json!({ "status": "cancelled" }))
        }
        // 将合并队列里的指定卡片置顶到队首（下一个合并）。只在 `merge_queued`
        // 上成立，不打断已在进行的合并。
        "merge_prioritize" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "merge_prioritize needs a card_id".to_string())?;
            let position = service.merge_prioritize(card_id)?;
            Ok(json!({ "status": "prioritized", "position": position }))
        }
        // 手动恢复失联实现卡（spec §4.3）：只在用户显式调用时登记一次进程内
        // 待办；是否准入（stale、running、非 merging、有绑定）由 service 判定，
        // 被拒是正常业务结果（`status: denied`），不是方法错误。
        "resume_stale" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "resume_stale needs a non-empty `card_id`".to_string())?;
            match service.resume_stale(card_id)? {
                crate::service::ResumeStaleRequest::Queued => Ok(json!({ "status": "queued" })),
                crate::service::ResumeStaleRequest::Denied(reason) => {
                    Ok(json!({ "status": "denied", "reason": reason }))
                }
            }
        }
        "cancel_card" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "cancel_card needs a non-empty `card_id`".to_string())?;
            match service.cancel_card(card_id)? {
                crate::service::CancelCardOutcome::Cancelled { thread_id } => Ok(json!({
                    "status": "cancelled",
                    "thread_id": thread_id,
                })),
                crate::service::CancelCardOutcome::Denied(reason) => Ok(json!({
                    "status": "denied",
                    "reason": reason,
                })),
            }
        }
        // 模型声明一张卡现在处于什么状态。这是 daemon 之外**唯一**写状态的
        // 入口——判断归模型，插件只落账。
        "card.state" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "card.state needs a `card_id`".to_string())?;
            let state = params
                .get("state")
                .and_then(Value::as_str)
                .ok_or_else(|| "card.state needs a `state`".to_string())?;
            let parsed = parse_state(state)?;
            let detail = params.get("detail").and_then(Value::as_str);
            service.set_state(card_id, parsed, detail)?;
            Ok(json!({ "ok": true }))
        }
        // 整表替换依赖。之所以是整表而不是增删：并发编辑下「加一条」会与别人的
        // 「减一条」互相覆盖，整表写入天然收敛到最后一个意图（spec §3.4）。
        //
        // 参数键是 `id`——app-server 的 `kanban/setDeps` 原样转发 `{id, depends_on}`。
        // `depends_on` 必须显式给出（可以是空数组表示清空）：缺字段与「清空」
        // 是两种意图，替调用方猜一种会让一次漏参变成一次静默删依赖。
        "card.deps" => {
            let card_id = params
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "card.deps needs an `id`".to_string())?;
            let depends_on = params
                .get("depends_on")
                .ok_or_else(|| "card.deps needs a `depends_on` array".to_string())?;
            let depends_on = depends_on
                .as_array()
                .ok_or_else(|| "card.deps needs a `depends_on` array".to_string())?
                .iter()
                .map(|dep| {
                    dep.as_str()
                        .filter(|dep| !dep.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| {
                            "card.deps only accepts non-empty dependency ids".to_string()
                        })
                })
                .collect::<Result<Vec<String>, String>>()?;
            let saved = service.set_deps(card_id, depends_on)?;
            Ok(json!({ "id": card_id, "depends_on": saved }))
        }
        "lifecycle/create" => {
            let project = params
                .get("project")
                .and_then(Value::as_str)
                .filter(|project| !project.is_empty())
                .ok_or_else(|| "lifecycle/create needs a `project` path".to_string())?;
            service.lifecycle_create(Path::new(project))?;
            Ok(json!({ "ok": true }))
        }
        "lifecycle/remove" => {
            let project = params
                .get("project")
                .and_then(Value::as_str)
                .filter(|project| !project.is_empty())
                .ok_or_else(|| "lifecycle/remove needs a `project` path".to_string())?;
            service.lifecycle_remove(Path::new(project))?;
            Ok(json!({ "ok": true }))
        }
        "settings.read" => {
            // 合并视图：并发字段来自全局层，其余来自项目层。调用方拿到的是一份
            // 完整载荷，不必知道字段归属。
            let calendar = load_calendar(state_dir, home);
            Ok(json!({ "settings": calendar.settings_json() }))
        }
        "settings.write" => {
            let settings = params
                .get("settings")
                .ok_or_else(|| "settings.write needs a `settings` object".to_string())?;
            // 先校验后落盘：非法输入必须一个字节都不写。
            let calendar =
                yi_agent_kanban_core::calendar::ConcurrencyCalendar::from_settings_json(settings)
                    .map_err(|error| error.to_string())?;
            // 校验已全部通过，现在才落盘。两半各写各的：并发字段进全局文件，
            // 其余留在项目文件。写全局失败时项目层还没动，不会留下半套配置。
            let home = home.ok_or_else(|| {
                "could not save settings: HOME is unset, so the global quota file \
                 has no home"
                    .to_string()
            })?;
            calendar
                .save_global_in(home)
                .map_err(|error| format!("could not save the global settings: {error}"))?;
            calendar
                .save_project(state_dir)
                .map_err(|error| format!("could not save the project settings: {error}"))?;
            Ok(json!({ "ok": true }))
        }
        // 受管写的结果查询。宿主的 `plugins/v1/operationResult` 要到 T23 才
        // 接上，而页面在断线后**必须**能问"那次写到底落没落"，否则只能重发。
        // 这条业务方法把同一本账翻给页面看：`committed` 表示已落盘，
        // `unknown` 表示受理过但结论不可知，`rejected` 表示执行过且失败。
        "board.operation" => {
            let request_id = params
                .get("request_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "board.operation needs a `request_id`".to_string())?;
            let ledger = crate::operations::OperationLedger::open(state_dir);
            let result = ledger
                .result(request_id)
                .map_err(|error| error.to_string())?;
            serde_json::to_value(result)
                .map_err(|error| format!("could not encode the operation result: {error}"))
        }
        other => Err(format!("unknown method: {other}")),
    }
}

/// 合并视图配置：`home` 决定并发字段从哪读（`None` 时回退内置默认）。
fn load_calendar(
    state_dir: &Path,
    home: Option<&Path>,
) -> yi_agent_kanban_core::calendar::ConcurrencyCalendar {
    use yi_agent_kanban_core::calendar::ConcurrencyCalendar;
    match home {
        Some(home) => ConcurrencyCalendar::load_merged_in(state_dir, home),
        None => {
            let project = ConcurrencyCalendar::load_project(state_dir);
            ConcurrencyCalendar {
                default_max_tasks: yi_agent_kanban_core::calendar::DEFAULT_MAX_TASKS,
                windows: Vec::new(),
                ..project
            }
        }
    }
}

/// 生产入口：自己读全局层，再交给 `dispatch_with_global`。
pub fn dispatch(state_dir: &Path, method: &str, params: &Value) -> Result<Value, String> {
    let global = yi_agent_kanban_core::layout::global_preferences_path()
        .as_deref()
        .and_then(yi_agent_kanban_core::switch::read_layer);
    dispatch_with_global(state_dir, global, method, params)
}

/// 解析 CLI / IPC 传来的状态名（大小写不敏感，接受下划线形式）。
fn parse_state(value: &str) -> Result<yi_agent_kanban_core::card::CardState, String> {
    use yi_agent_kanban_core::card::CardState;
    match value.to_ascii_lowercase().as_str() {
        "pre_queued" => Ok(CardState::PreQueued),
        "queued" => Ok(CardState::Queued),
        "running" => Ok(CardState::Running),
        "needs_you" => Ok(CardState::NeedsYou),
        "awaiting_merge" => Ok(CardState::AwaitingMerge),
        "merge_queued" => Ok(CardState::MergeQueued),
        "done" => Ok(CardState::Done),
        "failed" => Ok(CardState::Failed),
        "cancelled" => Ok(CardState::Cancelled),
        other => Err(format!(
            "unknown state: {other} (expected pre_queued|queued|running|needs_you|\
             awaiting_merge|merge_queued|done|failed|cancelled)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use yi_agent_kanban_core::switch::{SwitchValue, read_layer};

    /// 一个已经存在的一对 spec + plan，用来喂 `enqueue`。
    fn write_pair(dir: &Path) -> (String, String) {
        let spec = dir.join("2026-10-01-feature.spec.md");
        let plan = dir.join("2026-10-01-feature.plan.md");
        std::fs::write(&spec, "# spec").unwrap();
        std::fs::write(&plan, "# plan").unwrap();
        (
            spec.to_string_lossy().into_owned(),
            plan.to_string_lossy().into_owned(),
        )
    }

    #[test]
    fn list_returns_the_cards_on_the_board() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        // 直接落一份 board.json：list 的职责是读出队列，而不是复述 inbox。
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("card-1"),
            spec.clone().into(),
            plan.clone().into(),
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();

        let result = dispatch_with_global(dir.path(), None, "list", &json!({})).unwrap();
        let cards = result["cards"]
            .as_array()
            .expect("list returns a `cards` array");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["id"], "card-1");
        assert_eq!(cards[0]["state"], "queued");
        assert_eq!(cards[0]["spec_path"], spec);
        assert_eq!(cards[0]["plan_path"], plan);
    }

    #[test]
    fn enqueue_delivers_a_valid_pair_into_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());

        let result = dispatch_with_global(
            dir.path(),
            None,
            "enqueue",
            &json!({"spec_path": spec, "plan_path": plan}),
        )
        .unwrap();
        let id = result
            .get("id")
            .and_then(Value::as_str)
            .expect("enqueue must return an id");
        let delivered = yi_agent_kanban_core::inbox::enqueue_path(dir.path(), id);
        assert!(delivered.is_file(), "expected a delivery at {delivered:?}");
        // 不带 `depends_on` 时投递必须与旧版逐字节同形：不能多出一个空数组键。
        let text = std::fs::read_to_string(&delivered).unwrap();
        let body: Value = serde_json::from_str(&text).unwrap();
        assert!(
            body.get("depends_on").is_none(),
            "a dependency-free delivery must not carry a `depends_on` key: {text}"
        );
    }

    /// `enqueue` / `promote` 的分派护栏只测这一层独有的东西：参数形状、
    /// 路径安全、投递落盘前拒绝、以及 `depends_on` 从参数到投递文件的接线。
    /// 依赖规则本身（未知/预排队/成环）在 `kanban-core` 的
    /// `validate_depends_on` 测试里，这里不重复。
    #[test]
    fn enqueue_and_promote_dispatch_guards_keep_bad_requests_off_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue_prequeued(
            yi_agent_kanban_core::card::CardId::new("idea"),
            "旧标题".to_string(),
            None,
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();

        let cases: [(&str, &str, serde_json::Value, &str); 12] = [
            (
                "enqueue malformed depends_on",
                "enqueue",
                json!({"spec_path": spec, "plan_path": plan, "depends_on": [""]}),
                "depends_on",
            ),
            (
                "enqueue missing spec",
                "enqueue",
                json!({"spec_path": dir.path().join("missing.spec.md"), "plan_path": plan}),
                "missing.spec.md",
            ),
            (
                "promote unknown card",
                "promote",
                json!({"id": "ghost", "spec_path": spec, "plan_path": plan}),
                "unknown card: ghost",
            ),
            (
                "promote path traversal id",
                "promote",
                json!({"id": "../../x", "spec_path": spec, "plan_path": plan}),
                "valid card id",
            ),
            (
                "promote missing spec",
                "promote",
                json!({"id": "idea", "spec_path": dir.path().join("missing.spec.md"), "plan_path": plan}),
                "spec file does not exist",
            ),
            (
                "promote malformed depends_on",
                "promote",
                json!({"id": "idea", "spec_path": spec, "plan_path": plan, "depends_on": 1}),
                "depends_on",
            ),
            (
                "enqueue_prequeued missing title",
                "enqueue_prequeued",
                json!({}),
                "enqueue_prequeued needs a `title`",
            ),
            (
                "enqueue_prequeued blank title",
                "enqueue_prequeued",
                json!({"title": "   "}),
                "enqueue_prequeued needs a non-empty `title`",
            ),
            (
                "card.deps missing id",
                "card.deps",
                json!({"depends_on": []}),
                "card.deps needs an `id`",
            ),
            (
                "card.deps missing depends_on",
                "card.deps",
                json!({"id": "idea"}),
                "card.deps needs a `depends_on` array",
            ),
            (
                "card.deps non-array depends_on",
                "card.deps",
                json!({"id": "idea", "depends_on": 1}),
                "card.deps needs a `depends_on` array",
            ),
            (
                "card.deps non-string dependency id",
                "card.deps",
                json!({"id": "idea", "depends_on": [1]}),
                "card.deps only accepts non-empty dependency ids",
            ),
        ];
        for (label, method, params, expected) in cases {
            let error = dispatch_with_global(dir.path(), None, method, &params).unwrap_err();
            assert!(error.contains(expected), "{label}: {error}");
            assert!(
                !dir.path().join("inbox").exists(),
                "{label}: nothing may be written on rejection"
            );
        }
        // 路径穿越不能落到 inbox 之外。
        assert!(!dir.path().parent().unwrap().join("x.promote.json").exists());
    }

    /// 有效的 `enqueue`/`promote` 要把 `depends_on` 带进投递文件，且不碰看板。
    #[test]
    fn enqueue_and_promote_carry_depends_on_into_the_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("base-card"),
            PathBuf::from("base.spec.md"),
            PathBuf::from("base.plan.md"),
            chrono::Local::now(),
        );
        board.enqueue_prequeued(
            yi_agent_kanban_core::card::CardId::new("idea"),
            "旧标题".to_string(),
            None,
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();

        // 同 tick 待消费的前置也算数（`enqueue` 的接线）。
        yi_agent_kanban_core::inbox::deliver_card(
            dir.path(),
            "pending-parent",
            "p.spec.md",
            "p.plan.md",
        )
        .unwrap();
        let result = dispatch_with_global(
            dir.path(),
            None,
            "enqueue",
            &json!({
                "spec_path": spec,
                "plan_path": plan,
                "depends_on": ["base-card", "pending-parent"],
            }),
        )
        .unwrap();
        let id = result["id"].as_str().unwrap();
        let enqueued = yi_agent_kanban_core::inbox::enqueue_path(dir.path(), id);
        let body: Value =
            serde_json::from_str(&std::fs::read_to_string(enqueued).unwrap()).unwrap();
        assert_eq!(body["depends_on"], json!(["base-card", "pending-parent"]));

        dispatch_with_global(
            dir.path(),
            None,
            "promote",
            &json!({
                "id": "idea",
                "spec_path": spec,
                "plan_path": plan,
                "depends_on": ["base-card"],
            }),
        )
        .unwrap();
        let promoted: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("inbox/idea.promote.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(promoted["kind"], "promote");
        assert_eq!(promoted["depends_on"], json!(["base-card"]));
        // promote 只投递，不改看板状态。
        let stored = crate::persist::load_board_strict(&dir.path().join("board.json")).unwrap();
        assert_eq!(
            stored
                .get(&yi_agent_kanban_core::card::CardId::new("idea"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::PreQueued,
        );
    }

    /// `plugin.json` 里声明的每个 `board/*` 方法必须都有一条别名翻译，且别名
    /// 必须真的接到承载它的裸名分支上——清单名是契约、裸名是内部实现，中间
    /// 的别名表是唯一桥梁。
    #[test]
    fn every_declared_manifest_method_maps_to_its_dispatch_branch() {
        let manifest: Value = serde_json::from_str(include_str!("../../../kanban/plugin.json"))
            .expect("plugin.json parses");
        let declared: Vec<String> = manifest["methods"]
            .as_array()
            .expect("methods is an array")
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .filter(|name| name.starts_with("board/"))
            .map(str::to_string)
            .collect();
        assert!(
            declared.len() >= 10,
            "expected the manifest to declare the board methods, found {}",
            declared.len()
        );
        // 别名表里认识的全部公开名（`bare_method(name) != name` 的集合）。
        let known = [
            "board/list",
            "board/enqueue",
            "board/enqueuePrequeued",
            "board/promote",
            "board/readSwitch",
            "board/writeSwitch",
            "board/prefs",
            "board/storePrefs",
            "board/startLifecycle",
            "board/stopLifecycle",
            "board/setDeps",
        ];
        for name in known {
            assert!(
                declared.iter().any(|entry| entry == name),
                "the rename table knows {name} but the manifest does not declare it"
            );
            assert_ne!(
                bare_method(name),
                name,
                "the rename table does not know {name}"
            );
        }
        for name in &declared {
            assert_ne!(
                bare_method(name),
                name.as_str(),
                "the manifest declares {name} but the rename table does not know it"
            );
        }

        // 用声明名与裸名各走一遍真实分派，证明两条路径落到同一个分支。
        let dir = tempfile::tempdir().unwrap();
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("card-a"),
            PathBuf::from("a.spec.md"),
            PathBuf::from("a.plan.md"),
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();
        let declared_reply =
            dispatch_with_global(dir.path(), None, "board/list", &json!({})).unwrap();
        let bare_reply = dispatch_with_global(dir.path(), None, "list", &json!({})).unwrap();
        assert_eq!(declared_reply, bare_reply, "board/list must reach list");
        assert!(dispatch_with_global(dir.path(), None, "board/nope", &json!({})).is_err());

        // 同样验证 `setDeps -> card.deps`：声明名确实到达同一个写分支。
        let params = json!({ "id": "card-a", "depends_on": [] });
        let declared = dispatch_with_global(dir.path(), None, "board/setDeps", &params).unwrap();
        let bare = dispatch_with_global(dir.path(), None, "card.deps", &params).unwrap();
        assert_eq!(declared, bare, "board/setDeps must reach card.deps");
    }

    /// `card.deps` 是整表替换：写什么就是什么，返回落盘后的值。
    #[test]
    fn card_deps_replaces_the_whole_list_on_a_queued_card() {
        let dir = tempfile::tempdir().unwrap();
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("card-1"),
            PathBuf::from("a.spec.md"),
            PathBuf::from("a.plan.md"),
            chrono::Local::now(),
        );
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("card-2"),
            PathBuf::from("b.spec.md"),
            PathBuf::from("b.plan.md"),
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();

        let result = dispatch_with_global(
            dir.path(),
            None,
            "card.deps",
            &json!({ "id": "card-2", "depends_on": ["card-1"] }),
        )
        .unwrap();
        assert_eq!(result, json!({ "id": "card-2", "depends_on": ["card-1"] }));
        // 结果必须来自磁盘，不是内存里的回声。
        let stored = crate::persist::load_board_strict(&dir.path().join("board.json")).unwrap();
        assert_eq!(
            stored
                .get(&yi_agent_kanban_core::card::CardId::new("card-2"))
                .unwrap()
                .depends_on
                .len(),
            1
        );
    }

    /// 带 `request_id` 的整表写按账本幂等：重放不再写一次，只回同一个结果。
    #[test]
    fn card_deps_replays_from_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let mut board = yi_agent_kanban_core::board::Board::new();
        for id in ["card-1", "card-2"] {
            board.enqueue(
                yi_agent_kanban_core::card::CardId::new(id),
                PathBuf::from(format!("{id}.spec.md")),
                PathBuf::from(format!("{id}.plan.md")),
                chrono::Local::now(),
            );
        }
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();

        let params = json!({
            "id": "card-2", "depends_on": ["card-1"], "request_id": "req-1"
        });
        let first = dispatch_with_global(dir.path(), None, "card.deps", &params).unwrap();
        // 走账本重放：同一个 request id 不再执行第二遍。
        let replay = dispatch_with_global(dir.path(), None, "board/setDeps", &params).unwrap();
        assert_eq!(first, replay);
    }

    #[test]
    fn the_same_request_id_delivers_a_card_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        let params = json!({
            "spec_path": spec, "plan_path": plan, "request_id": "req-1"
        });

        let first = dispatch_with_global(dir.path(), None, "enqueue", &params).unwrap();
        let second = dispatch_with_global(dir.path(), None, "enqueue", &params).unwrap();

        // 同一个 id 第二次不投递，直接把第一次的结果还回来。
        assert_eq!(first, second);
        let id = first["id"].as_str().unwrap();
        let inbox = yi_agent_kanban_core::inbox::inbox_dir(dir.path());
        let deliveries = std::fs::read_dir(&inbox)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{id}."))
            })
            .count();
        assert_eq!(deliveries, 1, "one request id must mean one delivery");
    }

    #[test]
    fn the_same_request_id_with_different_params_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        dispatch_with_global(
            dir.path(),
            None,
            "enqueue",
            &json!({"spec_path": spec, "plan_path": plan, "request_id": "req-1"}),
        )
        .unwrap();

        let error = dispatch_with_global(
            dir.path(),
            None,
            "enqueue",
            &json!({"spec_path": spec, "plan_path": plan, "title": "other", "request_id": "req-1"}),
        )
        .unwrap_err();
        assert!(error.contains("different method or params"), "{error}");
    }

    #[test]
    fn an_interrupted_write_is_reported_unknown_and_not_redelivered() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        let params = json!({"spec_path": spec, "plan_path": plan});

        // 模拟"已受理、执行中被杀"：磁盘上只有 pending，没有结论。
        let ledger = crate::operations::OperationLedger::open(dir.path());
        ledger
            .record(
                "req-1",
                "enqueue",
                &params,
                crate::operations::Status::Pending,
                None,
                None,
            )
            .unwrap();

        let error = dispatch_with_global(
            dir.path(),
            None,
            "enqueue",
            &json!({"spec_path": spec, "plan_path": plan, "request_id": "req-1"}),
        )
        .unwrap_err();
        assert!(error.contains("unknown"), "must not guess: {error}");
        assert!(
            !yi_agent_kanban_core::inbox::inbox_dir(dir.path()).exists(),
            "an unknown outcome must not be re-delivered"
        );

        // 查询得到 unknown，页面据此显示"结果未知"而不是重发。
        let result = dispatch_with_global(
            dir.path(),
            None,
            "board.operation",
            &json!({"request_id": "req-1"}),
        )
        .unwrap();
        assert_eq!(result["status"], "unknown");
    }

    #[test]
    fn a_committed_write_can_be_queried_by_request_id() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        let result = dispatch_with_global(
            dir.path(),
            None,
            "enqueue",
            &json!({"spec_path": spec, "plan_path": plan, "request_id": "req-1"}),
        )
        .unwrap();

        let queried = dispatch_with_global(
            dir.path(),
            None,
            "board.operation",
            &json!({"request_id": "req-1"}),
        )
        .unwrap();
        assert_eq!(queried["status"], "committed");
        assert_eq!(queried["result"], result);
    }

    #[test]
    fn a_write_without_a_request_id_still_works() {
        // 旧 supervisor 协议没有 requestId 字段。替它编一个会让"重试"与
        // "新请求"分不开，所以不带 id 的写必须照旧直接执行。
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        let result = dispatch_with_global(
            dir.path(),
            None,
            "enqueue",
            &json!({"spec_path": spec, "plan_path": plan}),
        )
        .unwrap();
        assert!(result["id"].is_string());
        assert!(
            !crate::operations::OperationLedger::open(dir.path())
                .lookup("req-1")
                .unwrap()
                .is_some()
        );
    }

    /// 项目层偏好落在状态目录**旁边**，所以测试必须用真实的 `<workdir>/.yi-agent/
    /// superpowers-kanban` 布局：把临时根当 state_dir 会把文件写到临时根之外。
    fn state_dir(workdir: &Path) -> PathBuf {
        workdir.join(".yi-agent").join("superpowers-kanban")
    }

    #[test]
    fn switch_read_reports_the_value_and_which_layer_set_it() {
        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        // 两层都没设 -> 默认开启（看板已转正），来源是 default。
        let result = dispatch_with_global(&state, None, "switch.read", &json!({})).unwrap();
        assert_eq!(result["on"], true);
        assert_eq!(result["source"], "default");

        // 只有全局层、且显式关掉 -> 来源是 global，值以全局层为准。
        let result = dispatch_with_global(
            &state,
            Some(SwitchValue::Disabled),
            "switch.read",
            &json!({}),
        )
        .unwrap();
        assert_eq!(result["on"], false);
        assert_eq!(result["source"], "global");

        // 项目层压过全局层 -> 来源是 project。
        write_layer(
            &yi_agent_kanban_core::layout::project_preferences_path(&state),
            SwitchValue::Enabled,
        )
        .unwrap();
        let result = dispatch_with_global(
            &state,
            Some(SwitchValue::Disabled),
            "switch.read",
            &json!({}),
        )
        .unwrap();
        assert_eq!(result["on"], true);
        assert_eq!(result["source"], "project");
    }

    #[test]
    fn switch_write_lands_in_the_project_layer() {
        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        let result =
            dispatch_with_global(&state, None, "switch.write", &json!({"on": true})).unwrap();
        assert_eq!(result["on"], true);
        let path = yi_agent_kanban_core::layout::project_preferences_path(&state);
        assert_eq!(read_layer(&path), Some(SwitchValue::Enabled));
        assert!(
            path.starts_with(workdir.path()),
            "the project layer must stay inside the workdir: {path:?}"
        );
    }

    #[test]
    fn settings_read_returns_the_calendar_settings() {
        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        let home = workdir.path().join("home");
        let value =
            dispatch_with_home(&state, Some(&home), None, "settings.read", &json!({})).unwrap();
        assert_eq!(value["settings"]["default_max_tasks"], 3);
        assert_eq!(value["settings"]["interval_secs"], 10);
        assert!(value["settings"]["windows"].as_array().unwrap().is_empty());
    }

    /// 并发字段进全局文件、其余进项目文件；读回来是同一份合并视图。
    #[test]
    fn settings_write_then_read_round_trips() {
        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        let home = workdir.path().join("home");
        let payload = json!({
            "default_max_tasks": 5,
            "interval_secs": 25,
            "windows": [
                { "days": "Mon-Fri", "start": "09:00", "end": "24:00", "max_tasks": 3 }
            ]
        });
        dispatch_with_home(
            &state,
            Some(&home),
            None,
            "settings.write",
            &json!({ "settings": payload }),
        )
        .unwrap();

        // 峰值落在插件全局目录，不在项目目录。
        let global = home.join(".yi-agent/plugins/superpowers-kanban/superpowers-kanban.toml");
        assert!(global.is_file(), "并发配置必须落到全局文件：{global:?}");
        let global_text = std::fs::read_to_string(&global).unwrap();
        assert!(
            global_text.contains("default_max_tasks = 5"),
            "{global_text}"
        );
        assert!(
            !state.join("superpowers-kanban.toml").is_file()
                || !std::fs::read_to_string(state.join("superpowers-kanban.toml"))
                    .unwrap()
                    .contains("default_max_tasks")
        );

        // 项目文件只留三个非并发字段。
        let project = std::fs::read_to_string(state.join("superpowers-kanban.toml")).unwrap();
        assert!(project.contains("interval_secs = 25"), "{project}");

        let value =
            dispatch_with_home(&state, Some(&home), None, "settings.read", &json!({})).unwrap();
        assert_eq!(value["settings"]["default_max_tasks"], 5);
        assert_eq!(value["settings"]["interval_secs"], 25);
        assert_eq!(value["settings"]["windows"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn an_invalid_settings_write_leaves_no_file() {
        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        let home = workdir.path().join("home");
        let bad = json!({
            "default_max_tasks": 3,
            "interval_secs": 0,
            "windows": []
        });
        let error = dispatch_with_home(
            &state,
            Some(&home),
            None,
            "settings.write",
            &json!({ "settings": bad }),
        )
        .unwrap_err();
        assert!(error.contains("interval_secs"), "{error}");
        assert!(
            !state.join("superpowers-kanban.toml").exists(),
            "a rejected write must not leave the settings file behind"
        );
        assert!(
            !home.join(".yi-agent/plugins/superpowers-kanban").exists(),
            "校验失败时全局文件也不许被创建"
        );
    }

    #[test]
    fn an_unknown_method_is_an_error_not_a_silent_null() {
        let dir = tempfile::tempdir().unwrap();
        let error =
            dispatch_with_global(dir.path(), None, "destroy.everything", &json!({})).unwrap_err();
        assert!(error.contains("destroy.everything"), "{error}");
    }

    #[test]
    fn next_launch_is_gated_by_the_switch_and_reports_no_claim_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        // 未建仓库、未开开关：next_launch 不应抛错，而是回 null（无名额/无卡）。
        let value = dispatch(dir.path(), "board.next_launch", &serde_json::json!({})).unwrap();
        assert!(value.is_null());
    }

    #[test]
    fn mark_terminal_rejects_an_unknown_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let err = dispatch(
            dir.path(),
            "board.mark_terminal",
            &serde_json::json!({"card_id":"card-1","outcome":"nonsense"}),
        )
        .unwrap_err();
        assert!(err.contains("unknown outcome"), "{err}");
    }

    /// 单例是硬约束：`BoardService` 的内存 lease 随对象 drop 释放，若每个查询都新建
    /// 一个实例，`board.next_launch` 连调就能重复拿到同一名额。这里直接断言
    /// 同一 `state_dir` 复用同一实例、不同 `state_dir` 互不串用。
    #[test]
    fn one_state_directory_gets_one_shared_service_instance() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (
            dir.path().join(".yi-agent/superpowers-kanban"),
            dir.path().join("other/.yi-agent/superpowers-kanban"),
        );
        assert!(
            Arc::ptr_eq(&service_for(&a), &service_for(&a)),
            "a repeated lookup must reuse the same BoardService"
        );
        assert!(
            !Arc::ptr_eq(&service_for(&a), &service_for(&b)),
            "distinct state dirs must not share leases"
        );
    }

    /// 退队必须能从 IPC 走通：模型只会通过 dispatch 说话。
    #[test]
    fn merge_cancel_is_reachable_over_ipc() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let mut board = Board::new();
        board.enqueue(
            CardId::new("card-1"),
            "c.spec.md".into(),
            "c.plan.md".into(),
            chrono::Local::now(),
        );
        board
            .transition(&CardId::new("card-1"), CardState::AwaitingMerge)
            .unwrap();
        board
            .transition(&CardId::new("card-1"), CardState::MergeQueued)
            .unwrap();
        crate::persist::save_board(&state.join("board.json"), &board).unwrap();
        dispatch_with_global(state, None, "merge_cancel", &json!({ "card_id": "card-1" })).unwrap();
        let back = crate::persist::read_board(state);
        assert_eq!(
            back.get(&CardId::new("card-1")).unwrap().state,
            CardState::AwaitingMerge
        );
    }

    /// 置顶合并队列必须能从 IPC 走通，且返回的位置与 `list` 投影一致。
    #[test]
    fn merge_prioritize_is_reachable_over_ipc() {
        assert!(is_write("merge_prioritize"));
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        let mut board = Board::new();
        for id in ["a", "b"] {
            board.enqueue(
                CardId::new(id),
                format!("{id}.spec.md").into(),
                format!("{id}.plan.md").into(),
                chrono::Local::now(),
            );
            board
                .transition(&CardId::new(id), CardState::AwaitingMerge)
                .unwrap();
        }
        crate::persist::save_board(&state.join("board.json"), &board).unwrap();
        dispatch_with_global(state, None, "merge_request", &json!({ "card_id": "a" })).unwrap();
        dispatch_with_global(state, None, "merge_request", &json!({ "card_id": "b" })).unwrap();
        let result =
            dispatch_with_global(state, None, "merge_prioritize", &json!({ "card_id": "b" }))
                .unwrap();
        assert_eq!(result["status"], "prioritized");
        assert_eq!(result["position"], 0);
        let listed = dispatch_with_global(state, None, "list", &json!({})).unwrap();
        let cards = listed["cards"].as_array().unwrap();
        let position = |id: &str| {
            cards.iter().find(|card| card["id"] == id).unwrap()["merge_queue_position"].clone()
        };
        assert_eq!(position("b"), 1);
        assert_eq!(position("a"), 2);
    }

    #[test]
    fn parse_state_accepts_merge_queued() {
        assert_eq!(
            parse_state("merge_queued").unwrap(),
            yi_agent_kanban_core::card::CardState::MergeQueued
        );
    }

    /// `merge_recover` 的参数校验与转发：缺参数、非法 `target_state`、以及
    /// 一次真正成功的恢复都必须如实反映到返回值上。
    #[test]
    fn dispatch_merge_recover_validates_params_and_recovers_uncertain_attempt() {
        let dir = tempfile::tempdir().unwrap();
        // 恢复先查主仓库的 git 状态（非 git 目录会被保守判为不安全），所以这里
        // 需要一个真仓库，让「没有记录」这条错误能露出来。
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["init", "-q", "-b", "main"])
                .status()
                .unwrap()
                .success()
        );
        let state = dir.path().join(".yi-agent/superpowers-kanban");

        // 缺参数一律拒绝，且错误必须点名缺的那一项。
        let missing_card = dispatch_with_global(
            &state,
            None,
            "merge_recover",
            &json!({ "action_id": "act-1" }),
        )
        .unwrap_err();
        assert!(missing_card.contains("card_id"), "{missing_card}");
        let missing_action = dispatch_with_global(
            &state,
            None,
            "merge_recover",
            &json!({ "card_id": "card-1" }),
        )
        .unwrap_err();
        assert!(missing_action.contains("action_id"), "{missing_action}");
        let blank = dispatch_with_global(
            &state,
            None,
            "merge_recover",
            &json!({ "card_id": "   ", "action_id": "act-1" }),
        )
        .unwrap_err();
        assert!(blank.contains("card_id"), "{blank}");

        // 没有记录可恢复时也要如实报错，而不是悄悄成功。
        let nothing = dispatch_with_global(
            &state,
            None,
            "merge_recover",
            &json!({
                "card_id": "card-1",
                "action_id": "act-1",
            }),
        )
        .unwrap_err();
        assert!(nothing.contains("no merge attempt record"), "{nothing}");
    }

    #[test]
    fn enqueue_merge_refuses_a_missing_source_branch_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["init", "-q", "-b", "main"])
                .status()
                .unwrap()
                .success()
        );
        let state = dir.path().join(".yi-agent/superpowers-kanban");
        let error = dispatch_with_global(
            &state,
            None,
            "enqueue_merge",
            &json!({"source": "feat/x", "base": "main"}),
        )
        .unwrap_err();
        assert!(error.contains("feat/x"), "{error}");
        assert!(!yi_agent_kanban_core::inbox::inbox_dir(&state).exists());
    }

    #[test]
    fn list_reports_the_merge_payload_and_nulls_for_implementation_cards() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, plan) = write_pair(dir.path());
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("impl"),
            spec.into(),
            plan.into(),
            chrono::Local::now(),
        );
        board.enqueue_merge(
            yi_agent_kanban_core::card::CardId::new("m1"),
            "kanban/a".into(),
            "main".into(),
            Some(yi_agent_kanban_core::card::CardId::new("impl")),
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();
        let value = dispatch_with_global(dir.path(), None, "list", &json!({})).unwrap();
        let cards = value["cards"].as_array().unwrap();
        let merge = cards.iter().find(|c| c["id"] == "m1").unwrap();
        assert_eq!(merge["kind"], "merge");
        assert_eq!(merge["source"], "kanban/a");
        assert_eq!(merge["origin_card"], "impl");
        let impl_card = cards.iter().find(|c| c["id"] == "impl").unwrap();
        assert_eq!(impl_card["kind"], "implementation");
        assert!(impl_card["source"].is_null());
    }

    /// 手动恢复失联实现卡的查询入口：必须是写方法（会登记进程内待办），
    /// 未知卡由 `BoardService::resume_stale` 以 `denied` 明确拒绝。
    #[test]
    fn resume_stale_is_marked_as_write_and_reports_denied_for_unknown_card() {
        assert!(is_write("resume_stale"));
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let resp =
            dispatch_with_global(&state, None, "resume_stale", &json!({ "card_id": "nope" }))
                .unwrap();
        assert_eq!(resp["status"], "denied");
        assert!(resp["reason"].as_str().unwrap_or("").contains("nope"));
    }

    #[test]
    fn merge_request_reports_denied_for_an_unknown_card() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_dir(dir.path());
        let value =
            dispatch_with_global(&state, None, "merge_request", &json!({ "card_id": "nope" }))
                .unwrap();
        assert_eq!(value["status"], "denied");
        assert!(value["reason"].as_str().unwrap().contains("nope"));
    }

    /// 计划 T22 Step 2 点名的第二种写：重复投递合并授权不能占两次名额。
    ///
    /// `merge_request` 本身已经是幂等状态机（`merge_queued` 上再来一次不改
    /// 队列位置），但那是**业务**幂等；这条测的是**传输**幂等——同一个
    /// requestId 连投两次，第二次直接回放第一次的结果，不再走一遍业务逻辑。
    #[test]
    fn the_same_request_id_grants_a_merge_slot_only_once() {
        use yi_agent_kanban_core::card::{CardId, CardState};

        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        // 落盘一张 awaiting_merge 的实现卡；BoardService 构造时读一次。
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            CardId::new("impl"),
            "a.spec.md".into(),
            "a.plan.md".into(),
            chrono::Local::now(),
        );
        board
            .transition(&CardId::new("impl"), CardState::AwaitingMerge)
            .unwrap();
        crate::persist::save_board(&state.join("board.json"), &board).unwrap();

        let params = json!({ "card_id": "impl", "request_id": "req-merge-1" });
        let first = dispatch_with_global(&state, None, "merge_request", &params).unwrap();
        let second = dispatch_with_global(&state, None, "merge_request", &params).unwrap();
        assert_eq!(
            first, second,
            "a repeated request id replays the first answer"
        );

        // 队列里只有一张合并请求：重复投递没有把它变成两张。
        let listed = dispatch_with_global(&state, None, "list", &json!({})).unwrap();
        let queued = listed["cards"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|card| card["state"] == "merge_queued")
            .count();
        assert_eq!(queued, 1, "{listed}");
    }

    #[test]
    fn merge_finish_reports_cleared_when_nothing_is_held() {
        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        // 先落盘一张排队卡：BoardService 是进程单例，构造时读一次 board.json，
        // 之后再写文件不会被它看见（生产路径经 dispatch 改内存板）。
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("card-1"),
            "a.spec.md".into(),
            "a.plan.md".into(),
            chrono::Local::now(),
        );
        crate::persist::save_board(&state.join("board.json"), &board).unwrap();

        // 卡不在 merging → cleared。
        let value = dispatch_with_global(
            &state,
            None,
            "merge_finish",
            &json!({ "card_id": "card-1" }),
        )
        .unwrap();
        assert_eq!(value["status"], "cleared");

        // 卡不存在、本进程也没持有名额 → 仍是 cleared（`merge_finish` 只回答
        // 「名额还在不在我手上」，不查卡）。
        let value =
            dispatch_with_global(&state, None, "merge_finish", &json!({ "card_id": "nope" }))
                .unwrap();
        assert_eq!(value["status"], "cleared");
    }

    /// 真实的最小 git 仓库（与 `service.rs` 的测试搭台同型）：driver/next 要
    /// 真建 worktree，喂一个假目录不行。
    fn project_with_worktree(dir: &Path) -> PathBuf {
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(dir)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "seed\n").unwrap();
        std::fs::write(dir.join(".gitignore"), ".yi-agent/\n.worktrees/\n").unwrap();
        git(&["add", "README.md", ".gitignore"]);
        git(&[
            "-c",
            "user.email=e@e",
            "-c",
            "user.name=E",
            "commit",
            "-q",
            "-m",
            "seed",
        ]);
        dir.to_path_buf()
    }

    /// 隔离的 `BoardService`（lease 落在临时 home 里）：单例服务共用真实 `HOME`
    /// 的全局名额池，并行跑用例时会互相抢名额、把「有名额」的断言变 flaky。
    fn service_with_one_card(project: &Path) -> crate::service::BoardService {
        let state = state_dir(project);
        std::fs::create_dir_all(&state).unwrap();
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("card-1"),
            "a.spec.md".into(),
            "a.plan.md".into(),
            chrono::Local::now(),
        );
        crate::persist::save_board(&state.join("board.json"), &board).unwrap();
        // 派发路径会先看开关；看板已转正，两层偏好都没写时默认开启，所以这里
        // 不必再写任何开关文件。隔离的 home 仍然必要：lease 与全局层都落在那里，
        // 绝不读开发机的真实环境。
        let home = project.join("home");
        std::fs::create_dir_all(home.join(".yi-agent")).unwrap();
        crate::service::BoardService::new(state, project.to_path_buf(), Some(home))
    }

    /// 同 [`service_with_one_card`]，但用调用方指定的共享 home（多项目共宿主
    /// 的回归用例据此让两个看板落在同一个整机配额域里）。
    fn service_with_one_card_in(
        project: &Path,
        home: Option<PathBuf>,
    ) -> crate::service::BoardService {
        let state = state_dir(project);
        std::fs::create_dir_all(&state).unwrap();
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue(
            yi_agent_kanban_core::card::CardId::new("card-1"),
            "a.spec.md".into(),
            "a.plan.md".into(),
            chrono::Local::now(),
        );
        crate::persist::save_board(&state.join("board.json"), &board).unwrap();
        crate::service::BoardService::new(state, project.to_path_buf(), home)
    }

    /// 单个宿主托管两个项目时，宿主下发的 `sessions.running` 是整机级数字，
    /// 绝不能被每个项目的看板各自发布一遍，否则整机用量被放大 N 倍锁死配额。
    #[test]
    fn two_projects_under_one_host_do_not_multiply_quota_usage() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 5,
            ..Default::default()
        }
        .save_global_in(&home)
        .unwrap();

        let dir_a = dir.path().join("a");
        let dir_b = dir.path().join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let proj_a = project_with_worktree(&dir_a);
        let proj_b = project_with_worktree(&dir_b);
        let state_a = state_dir(&proj_a);
        let state_b = state_dir(&proj_b);
        std::fs::create_dir_all(&state_a).unwrap();
        std::fs::create_dir_all(&state_b).unwrap();

        // Enqueue one card in project B so we can observe whether it launches.
        let service_a =
            crate::service::BoardService::new(state_a.clone(), proj_a.clone(), Some(home.clone()));
        let service_b = service_with_one_card_in(&proj_b, Some(home.clone()));

        // Host publishes a single host-level activity row with 3 running sessions.
        let domain = crate::quota::QuotaDomain::resolve(&home).unwrap();
        let mut host_activity = crate::quota::LocalActivity::new(domain.clone(), "host-test-1");
        host_activity.publish(3).unwrap();

        // Host polls both projects with the same machine-wide `sessions.running = 3`.
        let _ = dispatch_with_service(
            &service_a,
            &state_a,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 3 } }),
        )
        .unwrap();
        let answer_b = dispatch_with_service(
            &service_b,
            &state_b,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 3 } }),
        )
        .unwrap();

        // Total observed activity must stay 3 (only the host row), NOT 3 + 3 + 3 = 9.
        assert_eq!(crate::quota::observe_machine(&domain).unwrap().total(), 3);
        assert_eq!(
            answer_b["kind"].as_str(),
            Some("launch"),
            "with 3/5 used across 2 projects under one host, budget must be 2 and allow launch: {answer_b}"
        );
    }

    /// 真实的一拍：宿主给了完整热表快照，看板里绑定的那个会话就在里面，
    /// 于是 `list` 必须在**同一拍**报 `loaded`，而且不 stale。
    ///
    /// 这条走完整 dispatch，钉住三件容易写错的事：① 新参数确实被读进来；
    /// ② 旁路是在消费回报之前落盘的，所以同一拍 `list` 就读得到；
    /// ③ 观测不碰卡片状态（`thread_id` 原样）。
    ///
    /// 同一张表还覆盖：完整快照未命中 → 明确 `not_loaded`（stale）但状态不动；
    /// 旧宿主（只有 `threads[]`）的显式 `alive:false` 是展示证据；
    /// 新宿主快照压过冲突的旧 `threads[]`。
    #[test]
    fn kanban_observation_dispatch_follows_snapshot_evidence() {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum ReplyAction {
            Null,
            Unchecked,
            Present,
        }
        enum Payload {
            LoadedSnapshot,
            EmptySnapshot,
            LegacyThreads,
            ConflictingLegacyList,
        }
        struct Expect {
            session_observation: &'static str,
            stale: Option<bool>,
            state: Option<&'static str>,
            reply_action: ReplyAction,
        }
        let cases: [(&str, Payload, Expect); 4] = [
            (
                "complete snapshot lists the bound thread",
                Payload::LoadedSnapshot,
                Expect {
                    session_observation: "loaded",
                    stale: Some(false),
                    state: None,
                    reply_action: ReplyAction::Null,
                },
            ),
            (
                "complete snapshot omits the bound thread",
                Payload::EmptySnapshot,
                Expect {
                    session_observation: "not_loaded",
                    stale: Some(true),
                    state: Some("running"),
                    reply_action: ReplyAction::Unchecked,
                },
            ),
            (
                "legacy host (threads[] only) with explicit alive=false",
                Payload::LegacyThreads,
                Expect {
                    session_observation: "not_loaded",
                    stale: None,
                    state: None,
                    reply_action: ReplyAction::Present,
                },
            ),
            (
                "new host snapshot beats a conflicting legacy list",
                Payload::ConflictingLegacyList,
                Expect {
                    session_observation: "loaded",
                    stale: Some(false),
                    state: None,
                    reply_action: ReplyAction::Unchecked,
                },
            ),
        ];
        for (label, payload, expected) in cases {
            let workdir = tempfile::tempdir().unwrap();
            let project = project_with_worktree(workdir.path());
            let state = state_dir(&project);
            let service = service_with_one_card(&project);
            crate::persist::with_board(&state, |board| {
                board
                    .transition(
                        &yi_agent_kanban_core::card::CardId::new("card-1"),
                        yi_agent_kanban_core::card::CardState::Running,
                    )
                    .map_err(|error| error.to_string())
            })
            .unwrap();
            service.mark_running("card-1", "thread-1").unwrap();

            let params = match payload {
                Payload::LoadedSnapshot => json!({
                    "threads": [],
                    "loaded_threads": [{"thread_id": "thread-1", "idle": true}],
                    "results": [],
                    "sessions": {"running": 0}
                }),
                Payload::EmptySnapshot => json!({
                    "threads": [],
                    "loaded_threads": [],
                    "results": [],
                    "sessions": {"running": 0}
                }),
                Payload::LegacyThreads => json!({
                    // 旧载荷：没有 loaded_threads，threads 带显式 alive。
                    "threads": [{"thread_id": "thread-1", "idle": true, "alive": false}],
                    "results": [],
                    "sessions": {"running": 1}
                }),
                Payload::ConflictingLegacyList => json!({
                    "threads": [{"thread_id": "thread-1", "idle": false, "alive": false}],
                    "loaded_threads": [{"thread_id": "thread-1", "idle": true}],
                    "results": [],
                    "sessions": {"running": 1}
                }),
            };
            let reply =
                dispatch_with_service(&service, &state, None, "driver/next", &params).unwrap();
            match expected.reply_action {
                ReplyAction::Null => {
                    assert_eq!(reply["action"], Value::Null, "{label}: {reply}");
                }
                ReplyAction::Present => {
                    assert!(reply.get("action").is_some(), "{label}: {reply}");
                }
                ReplyAction::Unchecked => {}
            }
            let card = &service.list()["cards"][0];
            assert_eq!(
                card["session_observation"], expected.session_observation,
                "{label}: session observation"
            );
            if let Some(stale) = expected.stale {
                assert_eq!(card["stale"], stale, "{label}: stale flag");
            }
            if let Some(state) = expected.state {
                assert_eq!(card["state"], state, "{label}: observation never migrates");
            }
            assert_eq!(
                card["thread_id"], "thread-1",
                "{label}: thread binding unchanged"
            );
            if expected.session_observation == "loaded" {
                assert!(card["observed_at"].as_str().is_some(), "{label}: {card}");
            }
        }
    }

    /// 坏的完整快照必须在**任何副作用之前**被拒：回报没消费、tick 没推进、
    /// 旁路没重写。
    #[test]
    fn kanban_observation_bad_snapshot_is_rejected_before_any_effect() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);
        let before = std::fs::read(state.join("board.json")).unwrap();

        let error = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({
                "threads": [],
                "loaded_threads": [{"thread_id": "thread-1", "idle": "yes"}],
                "results": []
            }),
        )
        .unwrap_err();
        assert!(error.contains("loaded_threads[0]"), "{error}");
        assert!(
            !state.join("observations.json").exists(),
            "参数错误不得留下半份观测：{error}"
        );
        assert_eq!(std::fs::read(state.join("board.json")).unwrap(), before);
    }

    /// 一拍无事可做（空板）时，契约形状是 `{"action": null}`。
    #[test]
    fn driver_next_reports_no_action_as_a_null_action() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        std::fs::create_dir_all(&state).unwrap();
        let service = crate::service::BoardService::new(
            state.clone(),
            project.clone(),
            Some(project.join("home")),
        );
        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [] }),
        )
        .unwrap();
        assert_eq!(value["action"], Value::Null, "{value}");
    }

    /// 线协议里的 `sessions.running` 必须真的被读进来：全机已满时一个都不起。
    ///
    /// 这条走的是**完整的一拍**（`dispatch_with_service` → `driver_step`），而不是
    /// 直接调服务，所以它同时钉住「参数名 `sessions.running` 没写错」——名字写错会
    /// 静默退化为看板内口径，正则测试看不出来。
    #[test]
    fn driver_next_reads_the_machine_wide_running_count_from_the_wire() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);
        // 全机峰值 2，宿主说已经有 2 个在跑（其中没有本看板的）。
        let home = project.join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 2,
            ..Default::default()
        }
        .save_global_in(&home)
        .unwrap();

        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 2 } }),
        )
        .unwrap();
        assert_eq!(
            value["action"],
            Value::Null,
            "全机已达峰值，不许再起：{value}"
        );
        // 卡仍是 queued（没被认领、没建 worktree）。
        let board = crate::persist::read_board(&state);
        assert_eq!(
            board
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Queued
        );
    }

    /// 两个实例、两个项目、同一份整机峰值：不允许各自再得到全额。
    ///
    /// 这条是 T13 的核心红例。只用 `sessions.running` 实现时它会绿——两个实例
    /// 各自上报 0，各自看到"峰值 2 还有 2 个名额"，于是合计起 4 个。只有真的
    /// 读整机活动表（宿主持锁登记的会话数）才会红。
    ///
    /// 活动行由宿主发布（`BoardService` 只读观测），所以这里模拟一个活宿主
    /// 把"整机 2 个运行会话"写进活动表。
    #[test]
    fn two_instances_do_not_each_get_the_full_machine_peak() {
        let workdir = tempfile::tempdir().unwrap();
        let dir_a = workdir.path().join("a");
        let dir_b = workdir.path().join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let project_a = project_with_worktree(&dir_a);
        let project_b = project_with_worktree(&dir_b);
        let state_a = state_dir(&project_a);
        let state_b = state_dir(&project_b);

        // 两份看板共用一个 home，因此共用一份配额域。
        let home = workdir.path().join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 2,
            ..Default::default()
        }
        .save_global_in(&home)
        .unwrap();

        // 两个实例的看板里**各自**都有一张排队卡。少了这一步，实例 B 即使
        // 拿到全额余量也无卡可起，测试会以"没有动作"通过——那是假绿。
        let enqueue = |state: &Path| {
            std::fs::create_dir_all(state).unwrap();
            let mut board = yi_agent_kanban_core::board::Board::new();
            board.enqueue(
                yi_agent_kanban_core::card::CardId::new("card-1"),
                "a.spec.md".into(),
                "a.plan.md".into(),
                chrono::Local::now(),
            );
            crate::persist::save_board(&state.join("board.json"), &board).unwrap();
        };
        enqueue(&state_a);
        enqueue(&state_b);

        let service_a = crate::service::BoardService::new(
            state_a.clone(),
            project_a.clone(),
            Some(home.clone()),
        );
        let service_b = crate::service::BoardService::new(
            state_b.clone(),
            project_b.clone(),
            Some(home.clone()),
        );

        // 实例 A 的宿主已经在跑 2 个会话：宿主把整机计数发布进活动表。
        let domain = crate::quota::QuotaDomain::resolve(&home).unwrap();
        let mut host_activity =
            crate::quota::LocalActivity::new(domain.clone(), "host-two-instances-test");
        host_activity.publish(2).unwrap();
        dispatch_with_service(
            &service_a,
            &state_a,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 2 } }),
        )
        .unwrap();

        // 实例 B 自己也上报 0 —— 它只能看到自己。若直接拿 0 去比峰值，
        // 它会以为还有 2 个名额；只有读整机活动表才看得到那 2 个。
        let value = dispatch_with_service(
            &service_b,
            &state_b,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 0 } }),
        )
        .unwrap();
        assert_eq!(
            value["kind"].as_str(),
            None,
            "整机已被实例 A 占满，实例 B 不许再起：{value}"
        );
        // 也必须真的**没有认领**：卡还是 queued。只看返回值会漏掉
        // "返回了动作但字段名不对" 这一整类错误。
        assert_eq!(
            crate::persist::read_board(&state_b)
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Queued,
            "the card must stay queued when the machine is full"
        );
    }

    /// 普通非看板回合也消耗预算。
    ///
    /// 看板只起自己那几张卡，但用户的**手动**会话也在调模型。`sessions.running`
    /// 的口径本来就包含它们；活动表也照抄这个口径，所以一个纯手动会话必须
    /// 让看板少一个名额。
    #[test]
    fn a_plain_non_board_turn_consumes_the_shared_budget() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);
        let home = project.join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 1,
            ..Default::default()
        }
        .save_global_in(&home)
        .unwrap();

        // 峰值 1，一个与看板无关的会话正开着。
        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 1 } }),
        )
        .unwrap();
        assert_eq!(
            value["kind"].as_str(),
            None,
            "手动会话也吃同一份额度：{value}"
        );
        assert_eq!(
            crate::persist::read_board(&state)
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Queued,
            "a plain manual turn must leave no room for an automatic launch"
        );
    }

    /// 默认或命中窗口的并发上限为 0 时，即使整机空闲也不派发任何看板任务。
    #[test]
    fn zero_concurrency_limit_pauses_kanban_dispatch_even_when_idle() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);
        let home = project.join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 0,
            ..Default::default()
        }
        .save_global_in(&home)
        .unwrap();

        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 0 } }),
        )
        .unwrap();
        assert_eq!(value["kind"].as_str(), None, "limit=0 时不应派发：{value}");
        assert_eq!(
            crate::persist::read_board(&state)
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Queued,
            "card must remain queued when concurrency limit is 0"
        );
    }

    /// 命中全天窗口（上限 5）时，普通会话 + 看板会话合计 5 个即占满不派发；
    /// 合计 4 个时仍有 1 个余量允许派发。
    #[test]
    fn window_limit_counts_plain_and_board_sessions_together() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);
        let home = project.join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar::from_toml(
            r#"
default_max_tasks = 1

[[window]]
days = "Mon-Sun"
all_day = true
max_tasks = 5
"#,
        )
        .unwrap()
        .save_global_in(&home)
        .unwrap();

        // 5 个运行中会话（例如 2 个普通会话 + 3 个看板会话）→ 余量为 0，不派发。
        let full = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 5 } }),
        )
        .unwrap();
        assert_eq!(full["kind"].as_str(), None, "5/5 时不应派发：{full}");
        assert_eq!(
            crate::persist::read_board(&state)
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Queued
        );

        // 降到 4 个运行中会话 → 余量为 1，允许派发。
        let open = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 4 } }),
        )
        .unwrap();
        assert_eq!(
            open["kind"].as_str(),
            Some("launch"),
            "4/5 时应派发：{open}"
        );
    }

    /// 实例关停后不能留下虚假活动继续扣额度。
    ///
    /// 活动行由宿主进程发布（每宿主 1 行），`BoardService` 只做只读观测；
    /// 这里模拟宿主关闭：发布 1 后 drop，整机观测必须在有界时间内扣回 0，
    /// 随后新宿主（另一 owner）发布时能重新计入。
    #[test]
    fn a_closed_instance_leaves_no_phantom_activity() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let domain = crate::quota::QuotaDomain::resolve(&home).unwrap();

        {
            let mut closing = crate::quota::LocalActivity::new(domain.clone(), "host-closing-test");
            closing.publish(1).unwrap();
            assert_eq!(
                crate::quota::observe_machine(&domain).unwrap().total(),
                1,
                "a live host publisher must count"
            );
        }

        // 宿主已 drop（flock 释放）。整机观测必须看到空闲，而不是被上一实例
        // 留下的数字继续扣着。有界收敛而不是一拍断言：`flock` 的释放与探测之间
        // 没有同步保证（内核异步释放；`fork`/`exec` 之间的子进程共享描述符）。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let total = crate::quota::observe_machine(&domain).unwrap().total();
            if total == 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "a closed instance must not keep burning the machine budget; still {total}"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 新宿主（另一 owner）随后可以发布并被观测到。
        let mut fresh = crate::quota::LocalActivity::new(domain.clone(), "host-fresh-test");
        fresh.publish(2).unwrap();
        assert_eq!(
            crate::quota::observe_machine(&domain).unwrap().total(),
            2,
            "a fresh host publisher must be observed after the old one closed"
        );
    }

    /// 端到端跨进程契约：一张排队卡 → 恰好一个 `launch`，字段名逐字对齐宿主
    /// `session_driver::parse_action`（spec §4.3）。
    #[test]
    fn driver_next_hands_a_launch_action_in_the_agreed_shape() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);

        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [] }),
        )
        .unwrap();
        assert_eq!(value["kind"], "launch", "{value}");
        assert!(value["action_id"].as_str().is_some_and(|id| !id.is_empty()));
        assert!(
            Path::new(value["workdir"].as_str().unwrap())
                .join(".git")
                .exists(),
            "workdir 是插件建好的 worktree：{value}"
        );
        assert_eq!(value["title"], "看板 · a.spec");
        let objective = value["objective"].as_str().unwrap();
        assert!(objective.contains("a.plan.md"), "{objective}");
        assert!(objective.contains("Never merge yourself"), "{objective}");
        // 宿主不认识看板：动作里没有卡片语义（spec D3）。
        assert!(value.get("card_id").is_none(), "{value}");

        // 一拍只走一个动作：再问一遍，卡已在 launching，不再交出动作。
        let again = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [] }),
        )
        .unwrap();
        assert_eq!(again["action"], Value::Null, "{again}");
    }

    /// 回报的形状就是宿主 `ActionResult` 的序列化：按 `action_id` 认领，
    /// 带回 `thread_id` → 卡 `running`（D5：映射由插件持有）。
    #[test]
    fn driver_next_applies_a_launch_result_by_action_id() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);

        let launch = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [] }),
        )
        .unwrap();
        let action_id = launch["action_id"].as_str().unwrap().to_string();

        // 下一拍：会话快照里多了一台忙着的会话，并回传上一拍的结果。
        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({
                "threads": [{ "thread_id": "thread-1", "idle": false }],
                "results": [{ "action_id": action_id, "ok": true, "thread_id": "thread-1" }],
            }),
        )
        .unwrap();
        assert_eq!(value["action"], Value::Null, "{value}");
        let listed = service.list();
        assert_eq!(listed["cards"][0]["state"], "running");
        assert_eq!(listed["cards"][0]["thread_id"], "thread-1");

        // 重复投递同一条回报（宿主可能重发）：不报错，也不改坏状态。
        let again = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({
                "threads": [{ "thread_id": "thread-1", "idle": false }],
                "results": [{ "action_id": action_id, "ok": true, "thread_id": "thread-1" }],
            }),
        )
        .unwrap();
        assert_eq!(again["action"], Value::Null, "{again}");
        assert_eq!(service.list()["cards"][0]["state"], "running");
    }

    /// 线程对象缺 `idle` 时**按「不闲」处理**：唯一安全的默认——把忙当闲会让
    /// 插件对一台正在跑的会话下结论（例如把 `running` 卡错判成跑完了）。
    /// 这里用一张不可能被正确判定的卡来钉住这半边：卡是 `merging`，若缺省被当成
    /// 空闲，`driver_step` 会走 git 复核把卡收尾；按「不闲」则原样不动。
    #[test]
    fn driver_next_treats_a_thread_without_idle_as_busy() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let service = service_with_one_card(&project);
        let state = state_dir(&project);
        service
            .mark_running("card-1", "thread-1")
            .expect("card-1 runs");
        service
            .set_state(
                "card-1",
                yi_agent_kanban_core::card::CardState::AwaitingMerge,
                None,
            )
            .unwrap();

        // 会话对象**没有** `idle` 字段：只能按「不闲」理解。卡的状态原样留着
        // ——插件不按 idle 改任何状态。
        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [{ "thread_id": "thread-1" }], "results": [] }),
        )
        .unwrap();
        assert_eq!(value["action"], Value::Null, "{value}");
        assert_eq!(
            service.list()["cards"][0]["state"],
            "awaiting_merge",
            "缺 `idle` 不得被当成空闲（否则会误判一个还在跑的会话）"
        );
    }

    /// 缺 `alive` 当作「还活着」：旧宿主不发这个键时，不能把所有卡判 stale。
    #[test]
    fn driver_next_treats_a_thread_without_alive_as_live() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let service = service_with_one_card(&project);
        let state = state_dir(&project);
        service
            .mark_running("card-1", "thread-1")
            .expect("card-1 runs");
        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [{ "thread_id": "thread-1", "idle": false }], "results": [] }),
        )
        .unwrap();
        assert_eq!(value["action"], Value::Null, "{value}");
        assert_eq!(service.list()["cards"][0]["stale"], false);
    }

    /// 缺 `threads` 是调用方的错，必须明确报错而不是静默回一个空拍：
    /// 静默会让宿主以为「插件没事可做」而永远推不动。
    #[test]
    fn driver_next_rejects_a_request_without_threads() {
        let workdir = tempfile::tempdir().unwrap();
        let state = state_dir(workdir.path());
        let error = dispatch_with_global(&state, None, "driver/next", &json!({ "results": [] }))
            .unwrap_err();
        assert!(error.contains("threads"), "{error}");
    }
    /// `list` 透出预排队卡的 `title` 与可选 `origin_thread_id`（宿主据它们画预排队列）。
    #[test]
    fn list_reports_prequeued_card_title_and_optional_origin_thread() {
        let cases: [(&str, Option<&str>, bool); 2] = [
            ("pre_queued title is exposed", None, false),
            (
                "origin thread is exposed when captured",
                Some("thread-abc"),
                true,
            ),
        ];
        for (label, origin_thread, has_origin) in cases {
            let dir = tempfile::tempdir().unwrap();
            let mut board = yi_agent_kanban_core::board::Board::new();
            board.enqueue_prequeued(
                yi_agent_kanban_core::card::CardId::new("idea"),
                "我的想法".into(),
                origin_thread.map(str::to_string),
                chrono::Local::now(),
            );
            crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();
            let value = dispatch_with_global(dir.path(), None, "list", &json!({})).unwrap();
            let card = &value["cards"][0];
            assert_eq!(card["id"], "idea", "{label}");
            assert_eq!(card["state"], "pre_queued", "{label}");
            assert_eq!(card["title"], "我的想法", "{label}");
            if has_origin {
                assert_eq!(card["origin_thread_id"], "thread-abc", "{label}");
            }
        }
    }

    /// `enqueue_prequeued` 落一份 `kind=prequeued` 的投递文件；可选
    /// `origin_thread_id` 原样带入。
    #[test]
    fn enqueue_prequeued_delivers_a_titled_card_with_optional_origin_thread() {
        let cases: [(&str, Option<&str>); 2] = [
            ("titled delivery without an origin thread", None),
            (
                "origin thread is carried into the delivery",
                Some("thread-abc"),
            ),
        ];
        for (label, origin_thread) in cases {
            let dir = tempfile::tempdir().unwrap();
            let mut params = json!({ "title": "my idea" });
            if let Some(origin) = origin_thread {
                params["origin_thread_id"] = json!(origin);
            }
            let value =
                dispatch_with_global(dir.path(), None, "enqueue_prequeued", &params).unwrap();
            assert_eq!(value["id"], "my-idea", "{label}");
            let text = std::fs::read_to_string(dir.path().join("inbox/my-idea.json")).unwrap();
            let delivery: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(delivery["kind"], "prequeued", "{label}");
            assert_eq!(delivery["title"], "my idea", "{label}");
            match origin_thread {
                Some(origin) => assert_eq!(delivery["origin_thread_id"], origin, "{label}"),
                None => assert!(
                    delivery.get("origin_thread_id").is_none(),
                    "{label}: no origin_thread_id key must be written: {delivery}"
                ),
            }
        }
    }

    #[test]
    fn promote_delivers_for_a_prequeued_card_without_touching_the_board() {
        let dir = tempfile::tempdir().unwrap();
        let spec = dir.path().join("a.spec.md");
        let plan = dir.path().join("a.plan.md");
        std::fs::write(&spec, "# spec").unwrap();
        std::fs::write(&plan, "# plan").unwrap();
        // promote 现在先查看板：卡必须在板上且是预排队，投递才会落盘。
        let mut board = yi_agent_kanban_core::board::Board::new();
        board.enqueue_prequeued(
            yi_agent_kanban_core::card::CardId::new("idea"),
            "旧标题".to_string(),
            None,
            chrono::Local::now(),
        );
        crate::persist::save_board(&dir.path().join("board.json"), &board).unwrap();
        let value = dispatch_with_global(
            dir.path(),
            None,
            "promote",
            &json!({
                "id": "idea",
                "spec_path": spec.to_str().unwrap(),
                "plan_path": plan.to_str().unwrap(),
                "title": "新标题",
            }),
        )
        .unwrap();
        assert_eq!(value["id"], "idea");
        let text = std::fs::read_to_string(dir.path().join("inbox/idea.promote.json")).unwrap();
        let delivery: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(delivery["kind"], "promote");
        assert_eq!(delivery["title"], "新标题");
        // 投递不改看板：翻转由 runner 消费时做。
        let board = crate::persist::load_board(&dir.path().join("board.json"));
        assert_eq!(
            board
                .get(&yi_agent_kanban_core::card::CardId::new("idea"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::PreQueued,
        );
    }

    #[test]
    fn dispatch_cancel_card_is_write_and_returns_cancelled_or_denied() {
        assert!(is_write("cancel_card"));

        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        // 缺少 card_id 返回错误
        assert!(dispatch_with_global(&state, None, "cancel_card", &json!({})).is_err());
        assert!(
            dispatch_with_global(&state, None, "cancel_card", &json!({ "card_id": "   " }))
                .is_err()
        );

        // 未知卡返回 denied
        let denied = dispatch_with_global(
            &state,
            None,
            "cancel_card",
            &json!({ "card_id": "missing" }),
        )
        .unwrap();
        assert_eq!(denied["status"], "denied");
        assert!(denied["reason"].as_str().unwrap().contains("unknown card"));

        // 正常排队卡取消返回 cancelled + thread_id
        crate::persist::with_board(&state, |board| {
            let now = chrono::Local::now();
            let cid = yi_agent_kanban_core::card::CardId::new("card-cancel-1");
            board.enqueue(
                cid.clone(),
                PathBuf::from("docs/a.md"),
                PathBuf::from("docs/b.md"),
                now,
            );
            board.get_mut(&cid).unwrap().thread_id = Some("thr-123".to_string());
            Ok(())
        })
        .unwrap();

        let cancelled = dispatch_with_global(
            &state,
            None,
            "cancel_card",
            &json!({ "card_id": "card-cancel-1" }),
        )
        .unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(cancelled["thread_id"], "thr-123");
    }
}
