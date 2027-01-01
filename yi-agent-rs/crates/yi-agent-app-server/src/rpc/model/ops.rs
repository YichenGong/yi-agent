//! `model/*` RPC：机器级模型清单（`~/.yi-agent/models.json`）的读写接缝。
//!
//! 与 `ui/settings/*` 同类：**机器级全局、不带 project 参数**。清单本体与
//! 落盘约定在 `yi_agent_runtime::models`，本模块只负责把 JSON-RPC 的
//! `method` + `params` 翻译成对清单的读/校验/改，再交回 JSON 值或 [`RpcError`]。
//!
//! 纯函数、无 I/O 之外的状态：清单路径经 [`handle_model_request_at`] 注入
//! （RPC 层传 `AppState::models_path`，测试传临时目录）。之所以不让测试改
//! `HOME`：cargo 并行跑测试，进程全局变量会让用例互相竞态。

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use yi_agent_core::subagent::SubagentRole;
use yi_agent_runtime::chatgpt_oauth::ChatgptModelsOutcome;
use yi_agent_runtime::config::{CONTEXT_LENGTH_MAX, CONTEXT_LENGTH_MIN, RuntimeConfig};
use yi_agent_runtime::models::{
    ModelCatalog, ModelEntry, ModelProvider, effective_entry_for, has_overlay_model,
    load_catalog_from, load_overlay_models_for, mask_key, try_load_catalog_from, update_catalog,
    update_catalog_if,
};
use yi_agent_runtime::reasoning_probe::ProbeOutcome;

use crate::protocol::{
    EffectiveModel, ModelEntryView, ModelListResult, RpcError, SubagentRoleWire,
};

/// `model/*` 需要知道的 ChatGPT 订阅上下文（目前只有实验开关的当前值）。
///
/// 刻意只传一个 `bool` 而不是整个 `AppState`：本模块是纯函数层，不该知道
/// `AppState` 长什么样，它的单测也不该被迫搭一个。要传的就这一件事——
/// `model/upsert(openai_chatgpt)` 在开关关闭时必须拒绝。
#[derive(Debug, Clone, Copy)]
pub struct ChatgptAccess {
    /// `chatgpt_subscription_oauth` 实验开关的当前值（每请求现读）。
    pub gate_enabled: bool,
}

/// 测试用的两个具名开关值。
///
/// 生产只有一处构造（`rpc/model/mod.rs`，由每请求现读的闸门算出），故这两个
/// 只有测试用的便利构造放在 `cfg(test)` 下——留在生产构建里就是死代码。
#[cfg(test)]
impl ChatgptAccess {
    /// 开关关闭：`openai_chatgpt` 的写入一律拒绝（测试与旧调用方的默认值）。
    pub fn disabled() -> Self {
        Self {
            gate_enabled: false,
        }
    }

    /// 开关开启：`openai_chatgpt` 可写入。
    pub fn enabled() -> Self {
        Self { gate_enabled: true }
    }
}

/// 可测核心：清单文件路径、兜底 cfg 与 ChatGPT 订阅开关均由调用方注入。
pub fn handle_model_request_at(
    path: &Path,
    method: &str,
    params: &Value,
    fallback: &RuntimeConfig,
    chatgpt: ChatgptAccess,
) -> Result<Value, RpcError> {
    match method {
        "model/list" => {
            let catalog = load_catalog_from(path);
            let result = ModelListResult {
                models: catalog.models.iter().map(ModelEntryView::from).collect(),
                default_model: catalog.default_model.clone(),
                subagent_model: catalog.subagent_model.clone(),
                // 恒为对象：空 map 序列化成 `{}`（不是省略/null），页面直接按
                // 对象读取（键缺失与空对象的区别在 JS 侧要额外兜底）。
                subagent_role_models: role_models_view(&catalog),
                effective: Some(effective_view(&catalog, fallback)),
            };
            Ok(serde_json::to_value(result).unwrap_or(Value::Null))
        }
        // 只做条目存在性校验；真正的探测在 app-server 的 async 分支里跑
        // （它要发网络请求，不能放在这个同步纯函数里）。
        "model/probe" => {
            let name = string_field(params, "name").unwrap_or_default();
            let primary = try_load_catalog_from(path).unwrap_or_default();
            match primary.models.iter().find(|m| m.name == name) {
                Some(_) => Ok(json!({ "ok": true })),
                None if has_overlay_model(path, &name) => Err(RpcError::invalid_model(format!(
                    "model '{name}' is managed externally in magpie.models.json and cannot be probed here"
                ))),
                None => Err(RpcError::model_not_found(&name)),
            }
        }
        "model/upsert" => upsert(path, params, chatgpt),
        "model/delete" => delete(path, params),
        "model/setDefault" => set_reference(path, params, Reference::Default),
        "model/setSubagent" => set_reference(path, params, Reference::Subagent),
        "model/setSubagentRole" => set_subagent_role(path, params),
        "model/importEnv" => import_env(path, fallback),
        _ => Err(RpcError::method_not_found(method)),
    }
}

/// 条目「连接身份」的指纹：探测期间它变了，结果就不可信。
///
/// **不含 `api_key`**：换密钥不影响模型支持哪些档位。与 `upsert` 里判定
/// 「能力是否仍有效」用的是同一组字段，两处必须同步，否则会出现「upsert 认为
/// 能力还有效、探测结果却被指纹判为过期」的死角。
pub fn entry_fingerprint(entry: &ModelEntry) -> String {
    format!(
        "{}|{}|{}|{}",
        entry.provider.as_str(),
        entry.api_url,
        entry.model,
        entry.api_style.as_deref().unwrap_or("auto")
    )
}

/// 把一次探测结果写回清单。返回是否真的写入。
///
/// 写前**重读并核对指纹**：一轮探测可能跑几十秒，期间条目可能被改、被删，
/// 或者被另一个客户端改成了完全不同的模型。直接拿探测开始时的内存副本落盘
/// 会覆盖掉这些并发修改。
pub fn apply_probe_result(
    path: &Path,
    name: &str,
    fingerprint: &str,
    outcome: ProbeOutcome,
) -> bool {
    // 必须走 `update_catalog_if`：探测在后台跑，写回时可能正有 RPC 在改同一份
    // 清单。裸的「读-改-写」会把并发的 `model/setDefault` 覆盖回去。
    //
    // 注意闭包语义：返回 `None` = 「什么都没变，别落盘」。因此**不能**用提前
    // `return None` 来表达「这一半没写成」——那会把另一半已经写进内存的修改
    // 一起丢掉。两半各自独立判定，只要任一有效就返回 `Some` 让整份落盘。
    update_catalog_if(path, |catalog| {
        let entry = catalog.models.iter_mut().find(|m| m.name == name)?;
        if entry_fingerprint(entry) != fingerprint {
            return None;
        }

        let mut wrote_anything = false;

        // 前半：单请求图片张数上限。`outcome.limits == None` 表示「本轮没问出
        // 结论」，此时**保留**已有记录——一次没探到不该抹掉上一次探到的。
        if let Some(limits) = outcome.limits {
            entry.limits = Some(limits);
            wrote_anything = true;
        }

        // 后半：effort 能力槽位。未知通道名写不进去，但那是它自己的失败，
        // 不该撤销上面已经写好的 limits。
        //
        // 先问「这个名字有没有槽位」再建容器：`get_or_insert_with` 会先造一个
        // 全空的 `ReasoningCapabilities` 才发现名字不认识，留下一个看着像
        // 「已探测、三通道皆无」的假记录。
        let known_channel = matches!(outcome.channel.as_str(), "chat" | "responses" | "anthropic");
        if known_channel
            && let Some(slot) = entry
                .reasoning_capabilities
                .get_or_insert_with(Default::default)
                .channel_mut(&outcome.channel)
        {
            *slot = Some(outcome.capability);
            wrote_anything = true;
        }

        wrote_anything.then_some(())
    })
    .is_ok_and(|applied| applied.is_some())
}

/// 正在探测的条目名集合（进程内）。
///
/// 用途是**去重**：用户连点两下「重新探测」不该打出两倍请求。它只是内存态，
/// 崩溃/重启即清空——那正是我们想要的，残留的「探测中」标记比重复探测更糟。
#[derive(Clone, Default)]
pub struct ProbeRegistry(Arc<Mutex<HashSet<String>>>);

impl ProbeRegistry {
    /// 登记一次探测。返回 `false` 表示同名条目已在探测中。
    pub fn try_begin(&self, name: &str) -> bool {
        self.0
            .lock()
            .map(|mut set| set.insert(name.to_string()))
            .unwrap_or(false)
    }

    pub fn finish(&self, name: &str) {
        if let Ok(mut set) = self.0.lock() {
            set.remove(name);
        }
    }

    /// 仅测试读取：生产路径只关心 `try_begin` 的返回值。
    #[cfg(test)]
    pub(crate) fn is_running(&self, name: &str) -> bool {
        self.0.lock().map(|set| set.contains(name)).unwrap_or(false)
    }
}

/// 当前默认实际解析到哪里：命中条目就用条目，否则回退 cfg（`.env`）。
/// key 一律只出掩码——与 [`entry_view`] 同一条安全约定。
///
/// 条目选择走 [`effective_entry_for`]（而非无注入语境的 `effective_entry`）：
/// app-server 可能被整包注入（provider + key 由外部管道送进来），此时进程**实际
/// 运行**的是注入包，清单默认不生效——上报必须同口径（spec §1.5 目标 4
/// 「上报 == 实际运行」）。注入时 `effective_entry_for` 返回 `None`，落到的正是
/// `"source": "env"` 那支，即注入包本身。
///
/// `api_style` / `reasoning_effort` 同 `resolve_effective` 的语义：命中条目即
/// 取条目的值（缺省 = 未设置），否则回退 cfg。二者是「生效值」，UI 据此回显。
fn effective_view(catalog: &ModelCatalog, cfg: &RuntimeConfig) -> EffectiveModel {
    match effective_entry_for(cfg, catalog, None) {
        Some(entry) => EffectiveModel::from(entry),
        None => EffectiveModel {
            source: "env".to_string(),
            model_ref: None,
            provider: cfg.provider.clone(),
            api_url: cfg.api_url.clone(),
            model: cfg.model.clone(),
            context_length: cfg.model_context_length,
            api_style: Some(cfg.api_style.as_str().to_string()),
            reasoning_effort: cfg.reasoning_effort.clone(),
            // env 来源没有能力数据：只有清单条目才有探测记录。
            reasoning_capabilities: None,
            has_key: !cfg.api_key.is_empty(),
            api_key_masked: mask_key(&cfg.api_key),
        },
    }
}

/// 角色覆写表的线上形状：一个总是存在的对象，没有绑定就是 `{}`。
///
/// 直接序列化 `BTreeMap<SubagentRole, String>`：角色的 serde 是 `snake_case`，
/// 键因此就是各角色名的 `snake_case` 拼写，与 `models.json`、
/// 前端枚举、TUI 共用同一套拼写。这里不用 `json!` 内联字段，是为了绕开
/// 「空 map 被 `skip_serializing_if` 省掉」的问题（见 `model/list` 的调用点）。
///
/// 序列化不可能失败（`BTreeMap<enum-as-str, String>`），所以这里用 `expect`
/// 把该不变量钉住：万一真的失败，宁可炸出告警也不要静默回一个 `{}` —— 那会让
/// `model/list` 谎报「没有任何角色覆写」，而磁盘上明明有，前端随后据此写入
/// 就会改错东西。
fn role_models_view(
    catalog: &ModelCatalog,
) -> std::collections::BTreeMap<SubagentRoleWire, String> {
    catalog
        .subagent_role_models
        .iter()
        .map(|(role, name)| (SubagentRoleWire::from(*role), name.clone()))
        .collect()
}

/// One entry as the wire sees it: masked key + a `has_key` flag, **never** the
/// raw `api_key`.
#[cfg(test)]
fn entry_view(entry: &ModelEntry) -> Value {
    serde_json::to_value(ModelEntryView::from(entry)).unwrap_or(Value::Null)
}

/// `openai_chatgpt` 在 `chatgpt_subscription_oauth` 开关关闭（或 release 构建）时
/// 的统一错误：点名开关名——用户要能看懂是「哪个开关没开」。
///
/// `model/upsert` 与 `model/test` 共用同一句，避免两处门控文案漂移。
pub fn chatgpt_disabled_error() -> RpcError {
    RpcError::invalid_model(
        "openai_chatgpt is unavailable: the chatgpt_subscription_oauth flag is disabled",
    )
}

/// `model/upsert`：全量校验 → 改内存 → 落盘。校验失败直接 `Err`，
/// 一个字节都不写（调用方在 `save_catalog_to` 之前就返回）。
fn upsert(path: &Path, params: &Value, chatgpt: ChatgptAccess) -> Result<Value, RpcError> {
    let name = string_field(params, "name").unwrap_or_default();
    if name.trim().is_empty() {
        return Err(RpcError::invalid_model("model name must not be empty"));
    }
    let provider_raw = string_field(params, "provider").unwrap_or_default();
    let Some(provider) = ModelProvider::parse(&provider_raw) else {
        return Err(RpcError::invalid_model(format!(
            "unknown provider: {provider_raw}"
        )));
    };
    // ChatGPT 订阅是实验开关：关闭时不许写进清单（与六个 `chatgptAuth/*` 同门）。
    // 文案点名开关名——用户要能看懂是「哪个开关没开」，而不是「provider 未知」。
    let is_chatgpt = provider == ModelProvider::OpenaiChatgpt;
    if is_chatgpt && !chatgpt.gate_enabled {
        return Err(chatgpt_disabled_error());
    }
    let api_url = string_field(params, "api_url").unwrap_or_default();
    // 订阅条目**允许** `api_url` 留空：留空即用默认订阅后端地址。这与加载期的
    // `normalize_chatgpt_api_url` 同源，于是「保存了什么」与「读回来是什么」一致。
    let api_url = if is_chatgpt && api_url.trim().is_empty() {
        yi_agent_runtime::models::OPENAI_CHATGPT_BASE_URL.to_string()
    } else {
        api_url
    };
    if api_url.trim().is_empty() {
        return Err(RpcError::invalid_model("api_url must not be empty"));
    }
    let model = string_field(params, "model").unwrap_or_default();
    if model.trim().is_empty() {
        return Err(RpcError::invalid_model("model must not be empty"));
    }
    // 通道两项：缺省/null/非字符串都按「未声明」处理（`optional_string_field`）；
    // 一旦给了字符串就必须是已知值——未知值宁可报错，也不静默落盘一个打错的值
    // （`ApiStyle::parse` 会把未知值吞成 `auto`，那是解析期的语义，不是写入期的）。
    let api_style = optional_string_field(params, "api_style");
    if let Some(v) = &api_style
        && !matches!(v.as_str(), "auto" | "responses" | "chat")
    {
        return Err(RpcError::invalid_model(
            "api_style must be auto|responses|chat",
        ));
    }
    let reasoning_effort = optional_string_field(params, "reasoning_effort");
    if let Some(v) = &reasoning_effort
        && !matches!(
            v.as_str(),
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        )
    {
        return Err(RpcError::invalid_model("unknown reasoning_effort"));
    }

    let context_length_input = context_length_field(params)?;

    // Key semantics: absent (or `null`) keeps the stored value; `""` clears it;
    // any other string overwrites. A brand-new entry with no key is keyless.
    let key_input = key_field(params)?;
    // 原地重命名（spec §3.3）：`original_name` 缺省、null、空串、纯空白或与
    // `name` 相等时一律视为未重命名，行为与旧 clients 逐字一致。
    let original_name = optional_string_field(params, "original_name")
        .filter(|s| s != &name && !s.trim().is_empty());
    let copy_key_from =
        optional_string_field(params, "copy_key_from").filter(|s| !s.trim().is_empty());
    if original_name.is_some() && copy_key_from.is_some() {
        return Err(RpcError::invalid_model(
            "copy_key_from cannot be combined with original_name",
        ));
    }
    // 校验失败的原因在锁外记录：`update_catalog_if` 闭包返回 `None` 时它必须
    // 已被写入，这样校验与落盘在同一把文件锁内原子完成，失败零写盘。
    enum UpsertReject {
        ManagedExternally(String),
        NotFound(String),
        AlreadyExists(String),
    }
    let mut reject: Option<UpsertReject> = None;
    // 读与写必须在同一把锁里：后台探测可能同时在写回能力，分开做会互相覆盖。
    let outcome = update_catalog_if(path, |catalog| {
        let existing = if let Some(orig) = &original_name {
            let Some(orig_idx) = catalog.models.iter().position(|m| &m.name == orig) else {
                reject = Some(if has_overlay_model(path, orig) {
                    UpsertReject::ManagedExternally(orig.clone())
                } else {
                    UpsertReject::NotFound(orig.clone())
                });
                return None;
            };
            if catalog.models.iter().any(|m| m.name == name) {
                reject = Some(UpsertReject::AlreadyExists(name.clone()));
                return None;
            }
            if has_overlay_model(path, &name) {
                reject = Some(UpsertReject::ManagedExternally(name.clone()));
                return None;
            }
            Some(orig_idx)
        } else if copy_key_from.is_some() {
            if catalog.models.iter().any(|m| m.name == name) {
                reject = Some(UpsertReject::AlreadyExists(name.clone()));
                return None;
            }
            if has_overlay_model(path, &name) {
                reject = Some(UpsertReject::ManagedExternally(name.clone()));
                return None;
            }
            None
        } else {
            let existing = catalog.models.iter().position(|m| m.name == name);
            if existing.is_none() && has_overlay_model(path, &name) {
                reject = Some(UpsertReject::ManagedExternally(name.clone()));
                return None;
            }
            existing
        };
        let api_key = match key_input {
            KeyInput::Keep => {
                if let Some(source) = &copy_key_from {
                    let copied = catalog
                        .models
                        .iter()
                        .find(|m| &m.name == source)
                        .map(|m| m.api_key.clone())
                        .or_else(|| {
                            load_overlay_models_for(path)
                                .into_iter()
                                .find(|m| &m.name == source)
                                .map(|m| m.api_key)
                        });
                    match copied {
                        Some(key) => key,
                        None => {
                            reject = Some(UpsertReject::NotFound(source.clone()));
                            return None;
                        }
                    }
                } else {
                    existing
                        .map(|i| catalog.models[i].api_key.clone())
                        .unwrap_or_default()
                }
            }
            KeyInput::Clear => String::new(),
            KeyInput::Set(key) => key,
        };

        // 能力结果只在「连接字段未变」时保留；任一变化都说明旧探测不再可信。
        // `api_key` 不参与判定：换密钥不影响模型支持哪些档位。
        let reasoning_capabilities = match existing {
            Some(i) => {
                let old = &catalog.models[i];
                let changed = old.provider != provider
                    || old.api_url != api_url
                    || old.model != model
                    || old.api_style != api_style;
                if changed {
                    None
                } else {
                    old.reasoning_capabilities.clone()
                }
            }
            None => None,
        };

        let limits = match existing {
            Some(i) => {
                let old = &catalog.models[i];
                let changed = old.provider != provider
                    || old.api_url != api_url
                    || old.model != model
                    || old.api_style != api_style;
                if changed { None } else { old.limits.clone() }
            }
            None => None,
        };

        let context_length = match context_length_input {
            ContextLengthInput::Keep => existing.and_then(|i| catalog.models[i].context_length),
            ContextLengthInput::Clear => None,
            ContextLengthInput::Set(value) => Some(value),
        };

        // `max_tokens` 不在 upsert 入参里：不加这一行的话，任何一次无关编辑都会
        // 把用户手写在 `models.json` 里的值抹掉。保持既有值。
        let max_tokens = existing.and_then(|i| catalog.models[i].max_tokens);

        let entry = ModelEntry {
            name: name.clone(),
            provider,
            api_url,
            model,
            api_key,
            api_style,
            reasoning_effort,
            reasoning_capabilities,
            context_length,
            max_tokens,
            limits,
        };
        match existing {
            Some(i) => catalog.models[i] = entry,
            None => catalog.models.push(entry),
        }
        // 原地重命名：把清单内部的引用一并改指新名，否则会留下悬空引用（解析时
        // 静默回退到上一档，用户看不见自己设过什么）。
        if let Some(orig) = &original_name {
            if catalog.default_model.as_deref() == Some(orig.as_str()) {
                catalog.default_model = Some(name.clone());
            }
            if catalog.subagent_model.as_deref() == Some(orig.as_str()) {
                catalog.subagent_model = Some(name.clone());
            }
            for model in catalog.subagent_role_models.values_mut() {
                if model == orig {
                    *model = name.clone();
                }
            }
        }
        // 第一个条目成为默认：否则"新增了模型却仍然报未配置"会让人无从理解。
        // 已有默认时不抢：用户显式设过的选择必须保持。
        if catalog.default_model.is_none() {
            catalog.default_model = Some(name.clone());
        }
        Some(catalog.default_model.clone())
    })
    .map_err(|error| RpcError::internal(error.to_string()))?;
    let Some(default_model) = outcome else {
        return Err(match reject {
            Some(UpsertReject::ManagedExternally(name)) => RpcError::invalid_model(format!(
                "model '{name}' is managed externally in magpie.models.json and cannot be edited here"
            )),
            Some(UpsertReject::NotFound(orig)) => RpcError::model_not_found(&orig),
            Some(UpsertReject::AlreadyExists(name)) => {
                RpcError::invalid_model(format!("model '{name}' already exists"))
            }
            // `update_catalog_if` 只在闭包返回 `None` 时返回 `None`，而每条
            // 拒绝路径都会先记下原因；到这里说明有人在闭包外漏记了。
            None => unreachable!("a rejected upsert must record its reason"),
        });
    };
    Ok(json!({ "ok": true, "default_model": default_model }))
}

/// `model/delete`：命中才删；同时把指向它的 `default_model`/`subagent_model`
/// 一并清掉，否则会留下悬空引用（解析时静默回退，用户看不见）。
fn delete(path: &Path, params: &Value) -> Result<Value, RpcError> {
    let name = string_field(params, "name").unwrap_or_default();
    let mut managed_externally = false;
    let outcome = update_catalog_if(path, |catalog| {
        if !catalog.models.iter().any(|m| m.name == name) {
            managed_externally = has_overlay_model(path, &name);
            return None;
        }
        catalog.models.retain(|m| m.name != name);
        if catalog.default_model.as_deref() == Some(name.as_str()) {
            catalog.default_model = None;
        }
        if catalog.subagent_model.as_deref() == Some(name.as_str()) {
            catalog.subagent_model = None;
        }
        // 角色覆写同样是指向条目名的引用：不清掉就留下悬空引用，解析时静默
        // 回退到上一档，用户看不见自己设过什么。
        catalog
            .subagent_role_models
            .retain(|_, model| model != &name);
        Some(())
    })
    .map_err(|error| RpcError::internal(error.to_string()))?;
    if outcome.is_none() {
        if managed_externally {
            return Err(RpcError::invalid_model(format!(
                "model '{name}' is managed externally in magpie.models.json and cannot be deleted here"
            )));
        }
        return Err(RpcError::model_not_found(&name));
    }
    Ok(json!({ "ok": true }))
}

/// `model/setSubagentRole`：给某个角色绑定一个清单条目，或清除绑定。
///
/// - `role` 必填且必须是合法角色之一（`SubagentRole::ALL`），否则**参数错**
///   （-32602）。这不是 `invalid_model`：错的是调用的形状，不是模型的配置。
/// - `name` 缺失 / `null` / 空串 / 纯空白都表示「清除该角色的覆写」，回到
///   「跟随 subagent 默认」。
/// - 非空 `name` 必须在清单里存在，否则 `model_not_found` 且零落盘。
///
/// 存在性校验放在 `update_catalog_if` 的闭包里：判完到落盘之间不许有别的写者
/// 把它删掉（与 `set_reference` 同理）。
fn set_subagent_role(path: &Path, params: &Value) -> Result<Value, RpcError> {
    let role = match params.get("role").and_then(Value::as_str) {
        Some(raw) => SubagentRole::parse(raw).ok_or_else(|| {
            // 合法角色列表只从 `SubagentRole::ALL` 派生，避免硬编码漂移。
            let allowed = SubagentRole::ALL
                .iter()
                .map(|r| r.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            RpcError::invalid_params(format!(
                "unknown subagent role: {raw} (expected one of {allowed})"
            ))
        })?,
        None => {
            return Err(RpcError::invalid_params(
                "role is required and must be a string",
            ));
        }
    };
    // 参数形状错误在碰盘之前就判掉（零落盘）。
    let requested = match params.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if name.trim().is_empty() => None,
        Some(Value::String(name)) => Some(name.clone()),
        Some(_) => return Err(RpcError::invalid_model("name must be a string or null")),
    };

    let outcome = update_catalog_if(path, |catalog| {
        if let Some(name) = &requested {
            if !catalog.models.iter().any(|m| &m.name == name) && !has_overlay_model(path, name) {
                return None;
            }
            catalog.subagent_role_models.insert(role, name.clone());
        } else {
            catalog.subagent_role_models.remove(&role);
        }
        Some(())
    })
    .map_err(|error| RpcError::internal(error.to_string()))?;

    match (outcome, requested) {
        (Some(_), _) => Ok(json!({ "ok": true })),
        (None, Some(name)) => Err(RpcError::model_not_found(&name)),
        // 只有「清除」请求 + 外部改文件才会到这里。请求要清除、绑定又已经被
        // 别人删掉了，结果是所要求的状态，所以按成功返回；但它是**空操作**，
        // 不是「刚清掉了一项」。调用方若关心「到底变没变」需要先读再写。
        (None, None) => Ok(json!({ "ok": true })),
    }
}

#[derive(Clone, Copy)]
enum Reference {
    Default,
    Subagent,
}

/// `model/setDefault` / `model/setSubagent`：`null` 或缺失 → 清除；否则必须
/// 命中已存在条目，否则 `model_not_found`（且零落盘）。
fn set_reference(path: &Path, params: &Value, which: Reference) -> Result<Value, RpcError> {
    // 参数形状错误在碰盘之前就判掉（零落盘）。
    let requested = match params.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(name.clone()),
        Some(_) => return Err(RpcError::invalid_model("name must be a string or null")),
    };
    let outcome = update_catalog_if(path, |catalog| {
        if let Some(name) = &requested {
            // 存在性也在锁内判：判完到落盘之间不许有别的写者把它删掉。
            if !catalog.models.iter().any(|m| &m.name == name) && !has_overlay_model(path, name) {
                return None;
            }
        }
        match which {
            Reference::Default => catalog.default_model = requested.clone(),
            Reference::Subagent => catalog.subagent_model = requested.clone(),
        }
        Some(())
    })
    .map_err(|error| RpcError::internal(error.to_string()))?;
    match (outcome, requested) {
        (Some(_), _) => Ok(json!({ "ok": true })),
        (None, Some(name)) => Err(RpcError::model_not_found(&name)),
        // 只有 `None` 请求+外部改文件才会到这里：按成功处理。
        (None, None) => Ok(json!({ "ok": true })),
    }
}

/// `model/importEnv`：把兜底层 `cfg`（`.env`）当前的 provider/api_url/api_key/model
/// 原子地落成清单里的一条，并把它设为 `default_model`。
///
/// 一次性完成而不是前端两步（upsert + setDefault）：只有服务端握有明文 key，
/// 且两步之间可能半途失败留下「条目落了、默认没设」的中间态。
fn import_env(path: &Path, cfg: &RuntimeConfig) -> Result<Value, RpcError> {
    if cfg.api_url.trim().is_empty() {
        return Err(RpcError::invalid_model("api_url must not be empty"));
    }
    if cfg.model.trim().is_empty() {
        return Err(RpcError::invalid_model("model must not be empty"));
    }
    let Some(provider) = ModelProvider::parse(&cfg.provider) else {
        return Err(RpcError::invalid_model(format!(
            "unknown provider: {}",
            cfg.provider
        )));
    };

    // 加后缀 + 落盘必须原子：否则并发两次导入会挑到同一个名字。
    let name = update_catalog(path, |catalog| {
        let overlay_models = load_overlay_models_for(path);
        let base = cfg.model.trim().to_string();
        // 重名自动加后缀，静默成功（收边是「零摩擦固化」，不该被重名卡住）。
        let mut name = base.clone();
        let mut n = 2u32;
        while catalog.models.iter().any(|m| m.name == name)
            || overlay_models.iter().any(|m| m.name == name)
        {
            name = format!("{base}-{n}");
            n += 1;
        }
        catalog.models.push(ModelEntry {
            name: name.clone(),
            provider,
            api_url: cfg.api_url.clone(),
            model: cfg.model.clone(),
            api_key: cfg.api_key.clone(),
            // 兜底层 cfg 的通道选择随条目固化（与 upsert 的默认语义一致）。
            api_style: Some(cfg.api_style.as_str().to_string()),
            reasoning_effort: cfg.reasoning_effort.clone(),
            reasoning_capabilities: None,
            context_length: cfg
                .model_context_length
                .filter(|&v| (CONTEXT_LENGTH_MIN..=CONTEXT_LENGTH_MAX).contains(&v)),
            max_tokens: None,
            limits: None,
        });
        catalog.default_model = Some(name.clone());
        name
    })
    .map_err(|error| RpcError::internal(error.to_string()))?;
    Ok(json!({ "ok": true, "name": name, "default_model": name }))
}

/// `model/test` 的目标是不是 ChatGPT 订阅条目。
///
/// 先看 `provider`（客户端显式声明）；没声明（旧客户端 / 只带 `name`）时按
/// `name` 查已存条目。两个都不是 chatgpt 时返回 `false`，让 `model/test` 照旧走
/// API Key 探测。
pub fn test_targets_chatgpt(path: &Path, params: &Value) -> bool {
    let declared = string_field(params, "provider").unwrap_or_default();
    // 明写了 provider 就只认它：未知 provider 绝不能因为 `name` 撞上订阅条目
    // 就被当成 chatgpt 目标（否则 `resolve_test_settings` 的「未知 provider」
    // 报错会被绕开，转而去拉订阅目录）。
    if !declared.trim().is_empty() {
        return ModelProvider::parse(&declared) == Some(ModelProvider::OpenaiChatgpt);
    }
    // 没声明 provider（旧客户端只带 `name`）：按名字查已存条目。用容错的
    // `load_catalog_from`（含 `magpie.models.json` 叠加层），与 `model/list`
    // 看到的清单同源。
    let name = string_field(params, "name").unwrap_or_default();
    if name.trim().is_empty() {
        return false;
    }
    load_catalog_from(path)
        .models
        .iter()
        .any(|entry| entry.name == name && entry.provider == ModelProvider::OpenaiChatgpt)
}

/// `openai_chatgpt` 的 `model/test` 失败时的说明。
///
/// 管理器把「未登录」「凭证失效」「上游拉取失败」「目录为空」统一折成回退清单，
/// 故这句话三种成因都要覆盖：用户照它做即可（去登录，或查网络后重试）。
const CHATGPT_TEST_UNAVAILABLE_REASON: &str =
    "ChatGPT 订阅不可用：请在设置中登录 ChatGPT 账号，并确认网络可以访问 ChatGPT 后端";

/// `model/test` 对 `openai_chatgpt` 的响应：与 API Key 探测同一份 `{ ok, reason }`。
///
/// `is_fallback == true`（管理器没拿到上游目录）⇒ `ok: false` + 一句可照做的
/// `reason`；拿到了 ⇒ `ok: true` + `reason: null`（与 `test_connection` 的成功
/// 形状逐键一致，前端不必为两种 provider 分叉解析）。
pub fn chatgpt_test_value(outcome: &ChatgptModelsOutcome) -> Value {
    if outcome.is_fallback {
        json!({ "ok": false, "reason": CHATGPT_TEST_UNAVAILABLE_REASON })
    } else {
        json!({ "ok": true, "reason": Value::Null })
    }
}

/// 把 `model/test` 的入参解析成一份可探测的 [`ModelSettings`]。
///
/// 密钥解析是本函数的核心：桌面端的 key 框不回填（明文从不经过桌面端），
/// 因此「编辑已有条目但没改 key」时，只能由服务端按 `name` 取已存明文 key。
/// 两者都拿不到时明确拒绝，绝不用空 key 去发一次注定 401 的探测。
pub fn resolve_test_settings(
    path: &Path,
    params: &Value,
) -> Result<yi_agent_runtime::onboarding::ModelSettings, RpcError> {
    let provider = string_field(params, "provider").unwrap_or_default();
    let model = string_field(params, "model").unwrap_or_default();
    let api_url = string_field(params, "api_url").unwrap_or_default();

    // ChatGPT 订阅走 OAuth 令牌，本来就没有 API Key：既不该要求填 key，也不该
    // 因为「没有 key」把一次合法调用拒掉。
    let is_chatgpt = ModelProvider::parse(&provider) == Some(ModelProvider::OpenaiChatgpt);
    let explicit = string_field(params, "api_key").filter(|k| !k.is_empty());
    let api_key = match explicit {
        Some(key) => key,
        None => {
            let name = string_field(params, "name").unwrap_or_default();
            let stored = load_catalog_from(path)
                .models
                .into_iter()
                .find(|e| e.name == name)
                .map(|e| e.api_key)
                .filter(|k| !k.is_empty());
            match stored {
                Some(key) => key,
                // 订阅条目没有 key 是正常状态：留空即可。
                None if is_chatgpt => String::new(),
                None => return Err(RpcError::invalid_model("请填写 API 密钥")),
            }
        }
    };

    let settings = yi_agent_runtime::onboarding::ModelSettings {
        provider,
        model,
        api_url,
        api_key,
    };
    // `validate_settings` 无条件要求 `api_key` 非空；订阅条目用一份占位 key 去过
    // **其余**校验（provider / model / api_url 形状照旧生效），再返回真正没有 key
    // 的那一份。这样两条路径共用同一套校验，不会因为「订阅」而放松别的约束。
    let probe = if is_chatgpt && settings.api_key.trim().is_empty() {
        yi_agent_runtime::onboarding::ModelSettings {
            api_key: "chatgpt-oauth".to_string(),
            ..settings.clone()
        }
    } else {
        settings.clone()
    };
    yi_agent_runtime::onboarding::validate_settings(&probe)
        .map_err(|e| RpcError::invalid_model(e.to_string()))?;
    Ok(settings)
}

/// `api_key` 入参的三种形态；见 [`upsert`] 的语义注释。
enum KeyInput {
    Keep,
    Clear,
    Set(String),
}

fn key_field(params: &Value) -> Result<KeyInput, RpcError> {
    Ok(match params.get("api_key") {
        // 缺省或显式 `null` 都按「保留」处理：宁可沿用旧 key，也不静默抹掉。
        None | Some(Value::Null) => KeyInput::Keep,
        Some(Value::String(key)) if key.is_empty() => KeyInput::Clear,
        Some(Value::String(key)) => KeyInput::Set(key.clone()),
        // 非字符串按非法输入拒绝，避免把一个数组/对象悄悄当成 key。
        Some(_) => return Err(RpcError::invalid_model("api_key must be a string")),
    })
}

/// `context_length` 入参的三种形态；见 [`upsert`] 的三态语义。
#[derive(Clone, Copy)]
enum ContextLengthInput {
    /// 键缺失：沿用已有值（新条目则为 `None`）。
    Keep,
    /// 显式 `null`：清空为 `None`。
    Clear,
    /// 合法范围内的整数：设为该值。
    Set(u32),
}

fn context_length_field(params: &Value) -> Result<ContextLengthInput, RpcError> {
    let Some(obj) = params.as_object() else {
        return Ok(ContextLengthInput::Keep);
    };
    let Some(raw) = obj.get("context_length") else {
        return Ok(ContextLengthInput::Keep);
    };
    if raw.is_null() {
        return Ok(ContextLengthInput::Clear);
    }
    let Some(n) = raw.as_u64() else {
        return Err(RpcError::invalid_model(format!(
            "context_length must be an integer between {CONTEXT_LENGTH_MIN} and {CONTEXT_LENGTH_MAX}"
        )));
    };
    let Ok(value) = u32::try_from(n) else {
        return Err(RpcError::invalid_model(format!(
            "context_length must be between {CONTEXT_LENGTH_MIN} and {CONTEXT_LENGTH_MAX}"
        )));
    };
    if !(CONTEXT_LENGTH_MIN..=CONTEXT_LENGTH_MAX).contains(&value) {
        return Err(RpcError::invalid_model(format!(
            "context_length must be between {CONTEXT_LENGTH_MIN} and {CONTEXT_LENGTH_MAX}"
        )));
    }
    Ok(ContextLengthInput::Set(value))
}

fn string_field(params: &Value, field: &str) -> Option<String> {
    params
        .get(field)
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// `Option<String>` 入参的宽松读取：缺失 / `null` / 非字符串 → `None`；
/// 字符串（含空串）→ `Some`。
///
/// 用于 `api_style` / `reasoning_effort` 这类「未声明即默认」的字段：非字符串
/// 既不是可用的值，也不构成拒绝理由，因此按「未声明」处理。空串会原样返回，
/// 由调用方的白名单校验决定接受与否——不在这里替调用方猜意图。
fn optional_string_field(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use yi_agent_runtime::config::RuntimeConfig;
    use yi_agent_runtime::models::ModelCatalog;

    /// 每条用例独占一份清单文件。路径注入而非改 `HOME`：并行测试下 `HOME` 是
    /// 进程全局量，改了会互相踩。
    fn catalog_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(".yi-agent").join("models.json");
        (dir, path)
    }

    /// 兜底层 cfg：全部字段可辨，便于断言「生效值来自 cfg」。
    ///
    /// `RuntimeConfig` **未实现** `Default`，必须显式构造全部字段（字段表见
    /// `yi-agent-runtime/src/config.rs:17-40`）。用 `#[cfg(test)]` 的
    /// `yi_agent_runtime::config::sample_config()` 不可行——它是 runtime crate 的
    /// `pub(crate)`，跨 crate 用不了。
    fn fallback_cfg() -> RuntimeConfig {
        RuntimeConfig {
            provider: "openai".to_string(),
            api_url: "https://env.example".to_string(),
            api_key: "env-secret-9999".to_string(),
            model: "env-model".to_string(),
            api_style: yi_agent_core::ApiStyle::Auto,
            reasoning_effort: None,
            max_tokens: None,
            max_turns: 20,
            max_resident_subagents: 8,
            max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
            subagent_timeout_policy: yi_agent_core::SubagentTimeoutPolicy::default(),
            workdir: std::path::PathBuf::from("/tmp/import-env-test"),
            system_prompt: None,
            append_system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            max_context_length: None,
            model_max_images: None,
            max_history_images: None,
            max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::WorkspaceWrite,
            sandbox_writable_roots: Vec::new(),
            windows_strict_sandbox: false,
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: false,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
            role_prompt: None,
        }
    }

    fn call(path: &Path, method: &str, params: Value) -> Result<Value, RpcError> {
        handle_model_request_at(
            path,
            method,
            &params,
            &fallback_cfg(),
            ChatgptAccess::disabled(),
        )
    }

    /// 同上，但把 `chatgpt_subscription_oauth` 开关打开（只影响 `openai_chatgpt`）。
    fn call_chatgpt(path: &Path, method: &str, params: Value) -> Result<Value, RpcError> {
        handle_model_request_at(
            path,
            method,
            &params,
            &fallback_cfg(),
            ChatgptAccess::enabled(),
        )
    }

    /// 常用 upsert 载荷，省略 `api_key`（= 保留）。
    fn entry_json(name: &str) -> Value {
        json!({
            "name": name,
            "provider": "anthropic",
            "api_url": "https://a",
            "model": "m",
            "api_key": "sk-secret-1234",
        })
    }

    fn set_capabilities(path: &Path, name: &str) {
        update_catalog(path, |catalog| {
            let entry = catalog
                .models
                .iter_mut()
                .find(|m| m.name == name)
                .expect("entry must exist");
            entry.reasoning_capabilities = Some(yi_agent_runtime::models::ReasoningCapabilities {
                anthropic: Some(yi_agent_runtime::models::ChannelCapability {
                    supported: vec!["low".into(), "high".into()],
                    probed_at: 42,
                    error: None,
                }),
                ..Default::default()
            });
        })
        .unwrap();
    }

    fn set_limits(path: &Path, name: &str) {
        update_catalog(path, |catalog| {
            let entry = catalog
                .models
                .iter_mut()
                .find(|m| m.name == name)
                .expect("entry must exist");
            entry.limits = Some(yi_agent_runtime::models::ModelLimits {
                max_images: Some(10),
                probed_at: 42,
                error: None,
            });
        })
        .unwrap();
    }

    fn limits_of(path: &Path, name: &str) -> Option<yi_agent_runtime::models::ModelLimits> {
        load_catalog_from(path)
            .models
            .into_iter()
            .find(|m| m.name == name)
            .and_then(|m| m.limits)
    }

    fn capabilities_of(
        path: &Path,
        name: &str,
    ) -> Option<yi_agent_runtime::models::ReasoningCapabilities> {
        load_catalog_from(path)
            .models
            .into_iter()
            .find(|m| m.name == name)
            .and_then(|m| m.reasoning_capabilities)
    }

    /// 图片张数上限探测结果必须落盘（与能力槽位同一次闭包写入）。
    #[test]
    fn apply_probe_result_writes_limits() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let entry = load_catalog_from(&path).models[0].clone();
        let fingerprint = entry_fingerprint(&entry);
        let applied = apply_probe_result(
            &path,
            "A",
            &fingerprint,
            ProbeOutcome {
                channel: "chat".into(),
                capability: yi_agent_runtime::models::ChannelCapability {
                    supported: Vec::new(),
                    probed_at: 0,
                    error: None,
                },
                limits: Some(yi_agent_runtime::models::ModelLimits {
                    max_images: Some(10),
                    probed_at: 42,
                    error: None,
                }),
            },
        );
        assert!(applied);
        let landed = limits_of(&path, "A").expect("limits must land");
        assert_eq!(landed.max_images, Some(10));
        assert_eq!(landed.probed_at, 42);
    }

    /// 通道名无法归因时能力槽位写不进去，但张数上限**不得跟着丢**。
    /// 两者是互相独立的结论，写入顺序必须让 limits 先落。
    #[test]
    fn a_limits_result_survives_an_unattributable_channel() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let entry = load_catalog_from(&path).models[0].clone();
        let fingerprint = entry_fingerprint(&entry);
        apply_probe_result(
            &path,
            "A",
            &fingerprint,
            ProbeOutcome {
                channel: "bogus-channel".into(),
                capability: yi_agent_runtime::models::ChannelCapability::default(),
                limits: Some(yi_agent_runtime::models::ModelLimits {
                    max_images: Some(7),
                    probed_at: 9,
                    error: None,
                }),
            },
        );
        assert_eq!(
            limits_of(&path, "A").and_then(|l| l.max_images),
            Some(7),
            "limits must not be discarded just because the channel name was unknown"
        );
        assert!(
            capabilities_of(&path, "A").is_none(),
            "an unknown channel must not create a capability slot"
        );
    }

    /// 探测没得出上限时（`limits: None`）不得清掉既有的探测记录。
    #[test]
    fn a_probe_without_limits_leaves_the_previous_limits_alone() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_limits(&path, "A");
        let fingerprint = entry_fingerprint(&load_catalog_from(&path).models[0]);
        apply_probe_result(
            &path,
            "A",
            &fingerprint,
            ProbeOutcome {
                channel: "anthropic".into(),
                capability: yi_agent_runtime::models::ChannelCapability::default(),
                limits: None,
            },
        );
        assert_eq!(
            limits_of(&path, "A").and_then(|l| l.max_images),
            Some(10),
            "a run that produced no limits must not erase the previous ones"
        );
    }

    /// 前端靠 `model/list` 读到上限；视图里必须有这个键。
    #[test]
    fn entry_view_exposes_limits() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_limits(&path, "A");
        let entry = load_catalog_from(&path).models[0].clone();
        let view = entry_view(&entry);
        assert_eq!(
            view["limits"]["max_images"],
            json!(10),
            "the wire view must carry limits: {view}"
        );
    }

    /// upsert 是整体替换：连接字段未变时必须继承已探测的上限，否则用户每在
    /// 设置里点一次「保存」就会静默清空探测结果。
    #[test]
    fn upsert_keeps_limits_when_connection_fields_are_unchanged() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_limits(&path, "A");

        // 只改 key（不参与连接身份判定）。
        call(
            &path,
            "model/upsert",
            json!({"name":"A","provider":"anthropic","api_url":"https://a","model":"m","api_key":"sk-new-9999"}),
        )
        .unwrap();

        assert_eq!(
            limits_of(&path, "A").and_then(|l| l.max_images),
            Some(10),
            "limits must survive a key-only change"
        );
    }

    /// 连接字段任一变化 → 旧上限不再可信，必须清掉。
    #[test]
    fn upsert_clears_limits_when_connection_fields_change() {
        for change in [
            json!({"provider":"openai"}),
            json!({"api_url":"https://b"}),
            json!({"model":"m2"}),
            json!({"api_style":"chat"}),
        ] {
            let (_dir, path) = catalog_path();
            call(&path, "model/upsert", entry_json("A")).unwrap();
            set_limits(&path, "A");

            let mut payload = json!({
                "name":"A","provider":"anthropic","api_url":"https://a","model":"m"
            });
            for (k, v) in change.as_object().unwrap() {
                payload[k] = v.clone();
            }
            call(&path, "model/upsert", payload).unwrap();

            assert!(
                limits_of(&path, "A").is_none(),
                "changing {change} must clear the probed limits"
            );
        }
    }

    /// 条目视图的默认形态：从未探测时 `limits` 为 null（UI 据此按不限处理）。
    #[test]
    fn an_unprobed_entry_reports_null_limits() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let entry = load_catalog_from(&path).models[0].clone();
        assert!(entry_view(&entry)["limits"].is_null());
    }

    /// 第一个条目成为默认：否则"新增了模型却仍然报未配置"会让人无从理解。
    #[test]
    fn upsert_makes_the_first_entry_the_default() {
        let (dir, path) = catalog_path();
        upsert(
            &path,
            &json!({"name":"A","provider":"anthropic","api_url":"https://a.example","model":"m","api_key":"k"}),
            ChatgptAccess::disabled(),
        )
        .unwrap();
        let catalog = yi_agent_runtime::models::load_catalog_from(&path);
        assert_eq!(catalog.default_model.as_deref(), Some("A"));
        drop(dir);
    }

    /// 已有默认时不抢：用户显式设过的选择必须保持。
    #[test]
    fn upsert_does_not_steal_an_existing_default() {
        let (dir, path) = catalog_path();
        upsert(
            &path,
            &json!({"name":"A","provider":"anthropic","api_url":"https://a.example","model":"m","api_key":"k"}),
            ChatgptAccess::disabled(),
        )
        .unwrap();
        upsert(
            &path,
            &json!({"name":"B","provider":"anthropic","api_url":"https://b.example","model":"m","api_key":"k"}),
            ChatgptAccess::disabled(),
        )
        .unwrap();
        let catalog = yi_agent_runtime::models::load_catalog_from(&path);
        assert_eq!(catalog.default_model.as_deref(), Some("A"));
        drop(dir);
    }

    /// 连接字段没变时，重新 upsert 不得清掉已探测到的能力。
    #[test]
    fn upsert_keeps_capabilities_when_connection_fields_are_unchanged() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_capabilities(&path, "A");

        // 只改 key（key 不参与能力有效性判定）。
        call(
            &path,
            "model/upsert",
            json!({"name":"A","provider":"anthropic","api_url":"https://a","model":"m","api_key":"sk-new-9999"}),
        )
        .unwrap();

        let caps = capabilities_of(&path, "A").expect("capabilities must survive a key change");
        assert_eq!(caps.anthropic.unwrap().supported, vec!["low", "high"]);
    }

    #[test]
    fn upsert_clears_capabilities_when_connection_fields_change() {
        for change in [
            json!({"provider":"openai"}),
            json!({"api_url":"https://b"}),
            json!({"model":"m2"}),
            json!({"api_style":"chat"}),
        ] {
            let (_dir, path) = catalog_path();
            call(&path, "model/upsert", entry_json("A")).unwrap();
            set_capabilities(&path, "A");

            let mut payload = json!({
                "name":"A","provider":"anthropic","api_url":"https://a","model":"m"
            });
            for (k, v) in change.as_object().unwrap() {
                payload[k] = v.clone();
            }
            call(&path, "model/upsert", payload).unwrap();

            assert!(
                capabilities_of(&path, "A").is_none(),
                "changing {change} must clear capabilities"
            );
        }
    }

    #[test]
    fn probe_result_is_dropped_when_the_fingerprint_is_stale() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let fingerprint = entry_fingerprint(&load_catalog_from(&path).models[0]);

        let stale = ProbeOutcome {
            channel: "anthropic".into(),
            capability: yi_agent_runtime::models::ChannelCapability {
                supported: vec!["low".into()],
                probed_at: 1,
                error: None,
            },
            limits: None,
        };
        assert!(!apply_probe_result(&path, "A", "stale", stale));
        assert!(
            load_catalog_from(&path).models[0]
                .reasoning_capabilities
                .is_none(),
            "a stale result must not be written"
        );

        let fresh = ProbeOutcome {
            channel: "anthropic".into(),
            capability: yi_agent_runtime::models::ChannelCapability {
                supported: vec!["low".into(), "high".into()],
                probed_at: 2,
                error: None,
            },
            limits: None,
        };
        assert!(apply_probe_result(&path, "A", &fingerprint, fresh));
        let caps = load_catalog_from(&path).models[0]
            .reasoning_capabilities
            .clone()
            .unwrap();
        assert_eq!(caps.anthropic.unwrap().supported, vec!["low", "high"]);
    }

    #[test]
    fn probe_result_on_a_deleted_entry_is_a_no_op() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let fingerprint = entry_fingerprint(&load_catalog_from(&path).models[0]);
        call(&path, "model/delete", json!({"name":"A"})).unwrap();
        let outcome = ProbeOutcome {
            channel: "anthropic".into(),
            capability: yi_agent_runtime::models::ChannelCapability::default(),
            limits: None,
        };
        assert!(!apply_probe_result(&path, "A", &fingerprint, outcome));
    }

    /// 探测结果只覆盖命中的通道槽位，不碰其它通道。
    #[test]
    fn applying_a_result_leaves_other_channels_untouched() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let fingerprint = entry_fingerprint(&load_catalog_from(&path).models[0]);
        apply_probe_result(
            &path,
            "A",
            &fingerprint,
            ProbeOutcome {
                channel: "chat".into(),
                capability: yi_agent_runtime::models::ChannelCapability {
                    supported: vec!["low".into()],
                    probed_at: 1,
                    error: None,
                },
                limits: None,
            },
        );
        apply_probe_result(
            &path,
            "A",
            &fingerprint,
            ProbeOutcome {
                channel: "responses".into(),
                capability: yi_agent_runtime::models::ChannelCapability {
                    supported: vec!["high".into()],
                    probed_at: 2,
                    error: None,
                },
                limits: None,
            },
        );
        let caps = load_catalog_from(&path).models[0]
            .reasoning_capabilities
            .clone()
            .unwrap();
        assert_eq!(caps.chat.unwrap().supported, vec!["low"]);
        assert_eq!(caps.responses.unwrap().supported, vec!["high"]);
        assert!(caps.anthropic.is_none());
    }

    /// 探测写回不得吃掉同时发生的 `default_model` 修改。
    ///
    /// 真实场景：保存模型后后台立刻起了一轮探测（最长 30s），用户在设置页
    /// 顺手设了默认模型。裸「读-改-写」下探测会用自己那份旧快照把默认值
    /// 覆盖回去——症状是「设了默认，读回来却是兜底 cfg」，而且只在两者恰好
    /// 同时完成时出现。
    #[test]
    fn a_probe_write_back_keeps_a_concurrent_default_change() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({"name":"A","provider":"anthropic","api_url":"https://a","model":"m"}),
        )
        .unwrap();
        call(
            &path,
            "model/upsert",
            json!({"name":"B","provider":"anthropic","api_url":"https://b","model":"m"}),
        )
        .unwrap();

        let entry = load_catalog_from(&path)
            .models
            .into_iter()
            .find(|m| m.name == "A")
            .expect("entry must exist");
        let fingerprint = entry_fingerprint(&entry);

        // 探测结果在锁外准备好（模拟它跑了几十秒），期间另一个写者落盘。
        call(&path, "model/setDefault", json!({"name":"B"})).unwrap();
        assert!(apply_probe_result(
            &path,
            "A",
            &fingerprint,
            ProbeOutcome {
                channel: "anthropic".into(),
                capability: yi_agent_runtime::models::ChannelCapability {
                    supported: vec!["low".into(), "high".into()],
                    probed_at: 1,
                    error: None,
                },
                limits: None,
            },
        ));

        let landed = load_catalog_from(&path);
        assert_eq!(
            landed.default_model.as_deref(),
            Some("B"),
            "the probe write-back must not resurrect a stale default_model"
        );
        assert_eq!(
            landed
                .models
                .iter()
                .find(|m| m.name == "A")
                .and_then(|m| m.reasoning_capabilities.as_ref())
                .and_then(|c| c.anthropic.as_ref())
                .map(|c| c.supported.clone()),
            Some(vec!["low".to_string(), "high".to_string()]),
            "the probed capability must still land"
        );
    }

    /// 探测期间条目被改过（指纹不符）：结果丢弃，且**不重写文件**。
    #[test]
    fn a_stale_probe_result_is_dropped_without_rewriting() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({"name":"A","provider":"anthropic","api_url":"https://a","model":"m"}),
        )
        .unwrap();
        let stale = entry_fingerprint(&load_catalog_from(&path).models.into_iter().next().unwrap());
        // 连接字段变了：旧指纹作废。
        call(
            &path,
            "model/upsert",
            json!({"name":"A","provider":"anthropic","api_url":"https://moved","model":"m"}),
        )
        .unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        assert!(
            !apply_probe_result(
                &path,
                "A",
                &stale,
                ProbeOutcome {
                    channel: "anthropic".into(),
                    capability: yi_agent_runtime::models::ChannelCapability {
                        supported: vec![],
                        probed_at: 1,
                        error: None,
                    },
                    limits: None,
                },
            ),
            "a result from a superseded connection must be refused"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "a refused result must not rewrite the file"
        );
    }

    #[test]
    fn model_list_reports_capabilities_per_entry() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_capabilities(&path, "A");
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(
            list["models"][0]["reasoning_capabilities"]["anthropic"]["supported"],
            json!(["low", "high"])
        );
    }

    #[test]
    fn probe_requires_a_known_entry() {
        let (_dir, path) = catalog_path();
        let err = call(&path, "model/probe", json!({"name":"nope"})).unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "model_not_found");
        call(&path, "model/upsert", entry_json("A")).unwrap();
        assert_eq!(
            call(&path, "model/probe", json!({"name":"A"})).unwrap(),
            json!({"ok": true})
        );
    }

    #[test]
    fn the_probe_registry_deduplicates_by_name() {
        let reg = ProbeRegistry::default();
        assert!(reg.try_begin("A"));
        assert!(!reg.try_begin("A"), "second request must be rejected");
        assert!(reg.is_running("A"));
        assert!(reg.try_begin("B"), "other names are independent");
        reg.finish("A");
        assert!(!reg.is_running("A"));
        assert!(reg.try_begin("A"), "after finishing it can run again");
    }

    #[test]
    fn list_never_returns_the_raw_key() {
        let (_dir, path) = catalog_path();
        let out = call(&path, "model/upsert", entry_json("A")).unwrap();
        assert_eq!(out["ok"], true);
        let out = call(&path, "model/list", json!({})).unwrap();
        let text = out.to_string();
        assert!(
            !text.contains("sk-secret-1234"),
            "the raw key must never be returned: {text}"
        );
        assert_eq!(out["models"][0]["has_key"], true);
        assert_eq!(out["models"][0]["api_key_masked"], "••••1234");
        assert!(out["models"][0].get("api_key").is_none());
    }

    #[test]
    fn upsert_without_api_key_keeps_the_stored_one() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai",
                "api_url": "https://b", "model": "m2"
            }),
        )
        .unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["models"][0]["api_key_masked"], "••••1234");
        assert_eq!(list["models"][0]["provider"], "openai");
        assert_eq!(list["models"][0]["model"], "m2");
    }

    #[test]
    fn an_empty_key_clears_it() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "anthropic",
                "api_url": "https://a", "model": "m", "api_key": ""
            }),
        )
        .unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["models"][0]["has_key"], false);
    }

    /// 坏输入一律 `invalid_model` 且零落盘：空名、非字符串 api_key、未知 provider、
    /// 未知 api_style、未知 reasoning_effort 逐条钉住；`context_length` 的 11 种非法
    /// 形态要求文件字节逐字不变。
    #[test]
    fn bad_upsert_inputs_are_rejected_without_writing() {
        // 空清单上：拒绝后列表仍为空。
        for (what, params) in [
            (
                "an empty name",
                json!({ "name": "  ", "provider": "openai", "api_url": "u", "model": "m" }),
            ),
            (
                "a non-string api_key",
                json!({ "name": "A", "provider": "openai", "api_url": "u", "model": "m", "api_key": 42 }),
            ),
        ] {
            let (_dir, path) = catalog_path();
            let err = call(&path, "model/upsert", params).unwrap_err();
            assert_eq!(
                err.data.unwrap()["code"],
                "invalid_model",
                "{what} must be rejected"
            );
            let list = call(&path, "model/list", json!({})).unwrap();
            assert!(
                list["models"].as_array().unwrap().is_empty(),
                "{what} must not write to disk"
            );
        }

        // 已有一条 A 时：拒绝后仍是原来那一条，一个字节都不写。
        for (what, params) in [
            (
                "an unknown provider",
                json!({ "name": "B", "provider": "gemini", "api_url": "u", "model": "m" }),
            ),
            (
                "an unknown api_style",
                json!({
                    "name": "B", "provider": "openai", "api_url": "u", "model": "m",
                    "api_style": "grpc",
                }),
            ),
            (
                "an unknown reasoning_effort",
                json!({
                    "name": "B", "provider": "openai", "api_url": "u", "model": "m",
                    "reasoning_effort": "ultra",
                }),
            ),
        ] {
            let (_dir, path) = catalog_path();
            call(&path, "model/upsert", entry_json("A")).unwrap();
            let err = call(&path, "model/upsert", params).unwrap_err();
            assert_eq!(
                err.data.unwrap()["code"],
                "invalid_model",
                "{what} must be rejected"
            );
            let list = call(&path, "model/list", json!({})).unwrap();
            assert_eq!(
                list["models"].as_array().unwrap().len(),
                1,
                "{what} must not append an entry"
            );
            assert_eq!(
                list["models"][0]["name"], "A",
                "{what}: existing entry kept"
            );
        }

        // context_length 的非法形态：文件字节必须逐字不变。
        for bad in [
            json!("128000"),
            json!(128_000.5),
            json!(true),
            json!([128_000]),
            json!({"value": 128_000}),
            json!(0),
            json!(-1),
            json!(999),
            json!(10_000_001),
            json!(4_294_967_296u64),
            json!(u64::MAX),
        ] {
            let (_dir, path) = catalog_path();
            call(
                &path,
                "model/upsert",
                json!({
                    "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                    "context_length": 128_000,
                }),
            )
            .unwrap();
            let before = std::fs::read_to_string(&path).unwrap();

            let err = call(
                &path,
                "model/upsert",
                json!({
                    "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                    "context_length": bad,
                }),
            )
            .unwrap_err();
            assert_eq!(
                err.data.unwrap()["code"],
                "invalid_model",
                "input {bad} must be rejected"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                before,
                "a rejected context_length must not rewrite the file"
            );
        }
    }

    #[test]
    fn mutating_an_unknown_model_name_is_rejected() {
        struct Case {
            name: &'static str,
            method: &'static str,
            expect_code: Option<i64>,
        }
        let cases = [
            Case {
                name: "model/setDefault",
                method: "model/setDefault",
                expect_code: Some(-32025),
            },
            Case {
                name: "model/setSubagent",
                method: "model/setSubagent",
                expect_code: None,
            },
            Case {
                name: "model/delete",
                method: "model/delete",
                expect_code: None,
            },
        ];
        for case in cases {
            let (_dir, path) = catalog_path();
            let err = call(&path, case.method, json!({ "name": "nope" })).unwrap_err();
            assert_eq!(
                err.data.unwrap()["code"],
                "model_not_found",
                "{}: missing model must report model_not_found",
                case.name
            );
            if let Some(code) = case.expect_code {
                assert_eq!(err.code, code, "{}", case.name);
            }
        }
    }

    #[test]
    fn set_default_and_subagent_then_clear_with_null() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();
        call(&path, "model/setDefault", json!({ "name": "A" })).unwrap();
        call(&path, "model/setSubagent", json!({ "name": "B" })).unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["default_model"], "A");
        assert_eq!(list["subagent_model"], "B");
        // null / 缺失 → 清除。
        call(&path, "model/setDefault", json!({ "name": null })).unwrap();
        call(&path, "model/setSubagent", json!({})).unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert!(list["default_model"].is_null());
        assert!(list["subagent_model"].is_null());
    }

    #[test]
    fn delete_removes_the_entry_and_clears_dangling_references() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();
        call(&path, "model/setDefault", json!({ "name": "A" })).unwrap();
        call(&path, "model/setSubagent", json!({ "name": "A" })).unwrap();
        call(&path, "model/delete", json!({ "name": "A" })).unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        let models = list["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["name"], "B");
        // 悬空引用必须清掉，否则解析会静默回退。
        assert!(list["default_model"].is_null());
        assert!(list["subagent_model"].is_null());
    }

    #[test]
    fn unknown_method_is_method_not_found() {
        let (_dir, path) = catalog_path();
        let err = call(&path, "model/bogus", json!({})).unwrap_err();
        assert_eq!(err.code, -32601);
    }

    #[test]
    fn a_saved_catalog_round_trips_through_the_rpc_surface() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        assert!(path.exists(), "upsert must land the file");
        // A second, independent read through the public path-based entry.
        let list = handle_model_request_at(
            &path,
            "model/list",
            &json!({}),
            &fallback_cfg(),
            ChatgptAccess::disabled(),
        )
        .unwrap();
        assert_eq!(list["models"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn effective_is_the_catalog_default_when_one_resolves() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/setDefault", json!({ "name": "A" })).unwrap();
        let out = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(out["effective"]["source"], "catalog");
        assert_eq!(out["effective"]["model_ref"], "A");
        assert_eq!(out["effective"]["model"], "m");
        assert_eq!(out["effective"]["api_key_masked"], "••••1234");
        // 明文绝不在任何字段里。
        assert!(!out.to_string().contains("sk-secret-1234"));
    }

    #[test]
    fn effective_is_the_env_fallback_when_the_catalog_cannot_resolve() {
        let (_dir, path) = catalog_path();
        // 清单为空 → 必须落到 cfg。
        let out = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(out["effective"]["source"], "env");
        assert!(out["effective"]["model_ref"].is_null());
        assert_eq!(out["effective"]["model"], "env-model");
        assert_eq!(out["effective"]["api_url"], "https://env.example");
        assert_eq!(out["effective"]["provider"], "openai");
        assert_eq!(out["effective"]["api_key_masked"], "••••9999");
        assert!(!out.to_string().contains("env-secret-9999"));
    }

    #[test]
    fn a_dangling_default_falls_back_to_env() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/setDefault", json!({ "name": "A" })).unwrap();
        call(&path, "model/delete", json!({ "name": "A" })).unwrap();
        // delete 会清掉悬空引用；再手动写一个悬空 default 覆盖该情形。
        let mut catalog = ModelCatalog::default();
        catalog.models.push(ModelEntry {
            name: "B".to_string(),
            provider: ModelProvider::parse("anthropic").unwrap(),
            api_url: "https://b".to_string(),
            model: "mb".to_string(),
            api_key: String::new(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        });
        catalog.default_model = Some("gone".to_string());
        yi_agent_runtime::models::save_catalog_to(&path, &catalog).unwrap();
        let out = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(out["effective"]["source"], "env");
        assert!(out["effective"]["model_ref"].is_null());
    }

    #[test]
    fn import_env_lands_the_fallback_and_makes_it_the_default() {
        let (_dir, path) = catalog_path();
        let out = call(&path, "model/importEnv", json!({})).unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["name"], "env-model");
        assert_eq!(out["default_model"], "env-model");

        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["models"].as_array().unwrap().len(), 1);
        assert_eq!(list["models"][0]["name"], "env-model");
        assert_eq!(list["models"][0]["api_url"], "https://env.example");
        assert_eq!(list["models"][0]["model"], "env-model");
        assert_eq!(list["models"][0]["api_key_masked"], "••••9999");
        // 导入后生效来源翻成清单，且明文不外泄。
        assert_eq!(list["effective"]["source"], "catalog");
        assert_eq!(list["effective"]["model_ref"], "env-model");
        assert!(!list.to_string().contains("env-secret-9999"));
    }

    #[test]
    fn import_env_dedupes_a_name_that_already_exists() {
        let (_dir, path) = catalog_path();
        // 清单里先有一条同名 "env-model"。
        call(
            &path,
            "model/upsert",
            json!({ "name": "env-model", "provider": "anthropic",
                    "api_url": "https://x", "model": "mx" }),
        )
        .unwrap();
        let out = call(&path, "model/importEnv", json!({})).unwrap();
        assert_eq!(out["name"], "env-model-2");
        let list = call(&path, "model/list", json!({})).unwrap();
        let names: Vec<&str> = list["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"env-model"));
        assert!(names.contains(&"env-model-2"));
        // 不覆盖既有条目，且默认指向新条目。
        assert_eq!(list["default_model"], "env-model-2");
    }

    #[test]
    fn import_env_rejects_an_invalid_fallback_without_writing() {
        let (_dir, path) = catalog_path();
        let mut cfg = fallback_cfg();
        cfg.api_url = String::new(); // 非法：url 为空
        let err = handle_model_request_at(
            &path,
            "model/importEnv",
            &json!({}),
            &cfg,
            ChatgptAccess::disabled(),
        )
        .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "invalid_model");
        assert!(!path.exists(), "a rejected import must not write a catalog");
    }

    #[test]
    fn upsert_persists_and_lists_the_two_new_optional_fields() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "api_style": "responses", "reasoning_effort": "low",
            }),
        )
        .unwrap();
        // 条目视图把两键原样回给前端。
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["models"][0]["api_style"], "responses");
        assert_eq!(list["models"][0]["reasoning_effort"], "low");
        // 且真的落进了清单文件（下一次独立读取仍能看到）。
        let reloaded = yi_agent_runtime::models::load_catalog_from(&path);
        assert_eq!(reloaded.models[0].api_style.as_deref(), Some("responses"));
        assert_eq!(reloaded.models[0].reasoning_effort.as_deref(), Some("low"));
    }

    /// `effective` 也带生效的 `api_style` / `reasoning_effort`（任务 2 的 deferred
    /// Minor）：命中条目即取条目值，供 UI 回显「当前默认跑在什么档位/通道上」。
    #[test]
    fn effective_carries_api_style_and_reasoning_effort_from_the_entry() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "api_style": "chat", "reasoning_effort": "none",
            }),
        )
        .unwrap();
        call(&path, "model/setDefault", json!({ "name": "A" })).unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["effective"]["source"], "catalog");
        assert_eq!(list["effective"]["api_style"], "chat");
        assert_eq!(list["effective"]["reasoning_effort"], "none");
    }

    /// 未命中条目时回退 cfg：`api_style` 出解析后串，`reasoning_effort` 出 cfg 值。
    #[test]
    fn effective_fallback_reports_the_cfg_values() {
        let (_dir, path) = catalog_path();
        let out = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(out["effective"]["source"], "env");
        assert_eq!(out["effective"]["api_style"], "auto");
        assert!(out["effective"]["reasoning_effort"].is_null());
    }

    /// Task 3 review fix round 1 (Finding 3, spec §1.5 goal 4 「上报 == 实际运行」):
    /// an **injected** process must not report the catalog as its effective source.
    ///
    /// The app-server is handed the injected package (provider + key piped in), yet
    /// `effective_view` called the injection-unaware `effective_entry`, so
    /// `model/list` answered `source: "catalog"` with the *default entry's* masked
    /// key while the process actually ran the injected package. The entry selection
    /// must be `effective_entry_for(cfg, catalog, None)`: under injection it returns
    /// `None`, which is exactly the `source: "env"` shape — the injected package.
    #[test]
    fn an_injected_process_reports_env_not_catalog() {
        let (_dir, path) = catalog_path();
        // A catalog with a default entry that WOULD win without injection.
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/setDefault", json!({ "name": "A" })).unwrap();

        let mut cfg = fallback_cfg();
        cfg.model_injected = true;
        let out = handle_model_request_at(
            &path,
            "model/list",
            &json!({}),
            &cfg,
            ChatgptAccess::disabled(),
        )
        .unwrap();

        assert_eq!(
            out["effective"]["source"], "env",
            "an injected process runs the injected package, so it must not report the catalog"
        );
        assert!(out["effective"]["model_ref"].is_null());
        assert_eq!(out["effective"]["model"], "env-model");
        assert_eq!(out["effective"]["provider"], "openai");
        assert_eq!(out["effective"]["api_key_masked"], "••••9999");
        // The catalog default entry's key must NOT be presented as effective.
        assert!(!out["effective"].to_string().contains("••••1234"));
    }

    #[test]
    fn upsert_without_the_new_fields_leaves_them_unset() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert!(list["models"][0]["api_style"].is_null());
        assert!(list["models"][0]["reasoning_effort"].is_null());
    }

    #[test]
    fn upsert_accepts_every_documented_effort_tier_and_api_style() {
        let (_dir, path) = catalog_path();
        for (i, tier) in ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
            .iter()
            .enumerate()
        {
            let name = format!("t{i}");
            call(
                &path,
                "model/upsert",
                json!({
                    "name": name, "provider": "openai", "api_url": "u", "model": "m",
                    "reasoning_effort": tier,
                }),
            )
            .unwrap_or_else(|e| panic!("tier {tier} must be accepted: {e:?}"));
        }
        for (i, style) in ["auto", "responses", "chat"].iter().enumerate() {
            let name = format!("s{i}");
            call(
                &path,
                "model/upsert",
                json!({
                    "name": name, "provider": "openai", "api_url": "u", "model": "m",
                    "api_style": style,
                }),
            )
            .unwrap_or_else(|e| panic!("api_style {style} must be accepted: {e:?}"));
        }
    }

    #[test]
    fn upsert_treats_a_null_or_non_string_new_field_as_unset() {
        // 非字符串既不是合法值也不是拒绝理由：按「未声明」处理（契约见
        // `optional_string_field`）。
        let payloads = [
            (
                "null new fields",
                json!({
                    "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                    "api_style": null, "reasoning_effort": null,
                }),
            ),
            (
                "non-string new fields",
                json!({
                    "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                    "api_style": 42, "reasoning_effort": ["low"],
                }),
            ),
        ];
        for (label, payload) in payloads {
            let (_dir, path) = catalog_path();
            call(&path, "model/upsert", payload).unwrap_or_else(|e| panic!("{label}: {e:?}"));
            let list = call(&path, "model/list", json!({})).unwrap();
            assert!(
                list["models"][0]["api_style"].is_null(),
                "{label}: api_style must stay unset"
            );
            assert!(
                list["models"][0]["reasoning_effort"].is_null(),
                "{label}: reasoning_effort must stay unset"
            );
        }
    }

    /// 显式给出 api_key 时用它——新增模型/改过 key 的场景。
    #[test]
    fn test_settings_prefer_explicit_api_key() {
        let (dir, path) = catalog_path();
        let _ = dir;
        let params = json!({
            "provider": "openai",
            "model": "m",
            "api_url": "https://x/v1",
            "api_key": "sk-draft",
        });
        let settings = resolve_test_settings(&path, &params).unwrap();
        assert_eq!(settings.api_key, "sk-draft");
        assert_eq!(settings.api_url, "https://x/v1");
    }

    /// 没给 api_key 时按条目名取已存明文 key——编辑但没改 key 的场景。
    #[test]
    fn test_settings_fall_back_to_named_entry_key() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({"name":"A","provider":"openai","api_url":"https://a/v1","model":"m","api_key":"sk-stored"}),
        )
        .unwrap();

        let params = json!({
            "provider": "openai",
            "model": "m",
            "api_url": "https://a/v1",
            "name": "A",
        });
        let settings = resolve_test_settings(&path, &params).unwrap();
        assert_eq!(settings.api_key, "sk-stored");
    }

    // ---------- 按角色分配的模型覆写（`model/setSubagentRole`） ----------

    /// 空清单也要有 `subagent_role_models` 这个键，值是 `{}`。
    ///
    /// 不能靠 `skip_serializing_if` 省掉：Task 7 的前端把它当对象读，键缺失
    /// 与 `{}` 在对 JS 的可用性上不同（前者要 `?? {}` 兜底，后者不用）。
    #[test]
    fn list_reports_an_empty_role_map_as_an_object() {
        let (_dir, path) = catalog_path();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(
            list["subagent_role_models"],
            json!({}),
            "no role override must still be an empty object, not null/absent"
        );
        // 没有绑定任何角色时，其它既有字段的形状不许受影响。
        assert!(list["subagent_model"].is_null());
    }

    /// 设值 → 读回 → 用 `null` 清除。三个角色同法，验证 `role` 是逐键独立的。
    #[test]
    fn set_subagent_role_binds_each_role_independently_and_null_clears() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();

        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "explore", "name": "A" }),
        )
        .unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "review", "name": "B" }),
        )
        .unwrap();

        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["subagent_role_models"]["explore"], "A");
        assert_eq!(list["subagent_role_models"]["review"], "B");
        assert!(
            list["subagent_role_models"].get("plan").is_none(),
            "roles never bound must not appear: {}",
            list["subagent_role_models"]
        );

        // `null` 清除单个角色，另一个不受影响。
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "explore", "name": null }),
        )
        .unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert!(
            list["subagent_role_models"].get("explore").is_none(),
            "a cleared role must disappear, not read as null: {}",
            list["subagent_role_models"]
        );
        assert_eq!(list["subagent_role_models"]["review"], "B");
    }

    /// 空串/纯空白与缺失等价：都表示「跟随 subagent 默认」。
    #[test]
    fn a_blank_name_clears_the_role_like_null() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "coding", "name": "A" }),
        )
        .unwrap();
        for blank in [json!(""), json!("   "), json!({})] {
            let params = if blank.is_object() {
                json!({ "role": "coding" })
            } else {
                json!({ "role": "coding", "name": blank })
            };
            call(&path, "model/setSubagentRole", params).unwrap();
            let list = call(&path, "model/list", json!({})).unwrap();
            assert!(
                list["subagent_role_models"].get("coding").is_none(),
                "a blank name must clear the binding"
            );
            // 重新设回去，下一轮继续验证另一种空白。
            call(
                &path,
                "model/setSubagentRole",
                json!({ "role": "coding", "name": "A" }),
            )
            .unwrap();
        }
    }

    /// 非法角色名是参数错（`invalid_params`，-32602），不是 `invalid_model`。
    #[test]
    fn an_unknown_role_is_invalid_params() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let err = call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "architect", "name": "A" }),
        )
        .unwrap_err();
        assert_eq!(err.code, -32602, "an unknown role is a parameter error");
        // 错误文案由 `SubagentRole::ALL` 派生，必须列出全部合法角色（含 chore）。
        let message = err.message;
        assert!(
            message.contains("explore, plan, coding, review, chore"),
            "unexpected error message: {message}"
        );
        // 零落盘：清单里不该多出任何角色绑定。
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["subagent_role_models"], json!({}));
    }

    /// `chore` 与既有四个角色同法：设值 → 读回 → `null` 清除。
    #[test]
    fn set_subagent_role_accepts_chore_and_null_clears_it() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();

        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "chore", "name": "A" }),
        )
        .unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["subagent_role_models"]["chore"], "A");

        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "chore", "name": null }),
        )
        .unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert!(
            list["subagent_role_models"].get("chore").is_none(),
            "a cleared chore role must disappear: {}",
            list["subagent_role_models"]
        );
    }

    /// 删掉被 `chore` 引用的条目，`subagent_role_models.chore` 必须同步消失。
    #[test]
    fn delete_clears_a_chore_binding_that_points_at_the_removed_entry() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "chore", "name": "A" }),
        )
        .unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "review", "name": "B" }),
        )
        .unwrap();

        call(&path, "model/delete", json!({ "name": "A" })).unwrap();

        let list = call(&path, "model/list", json!({})).unwrap();
        assert!(
            list["subagent_role_models"].get("chore").is_none(),
            "the chore binding to the deleted entry must be cleaned up: {}",
            list["subagent_role_models"]
        );
        assert_eq!(list["subagent_role_models"]["review"], "B");
    }

    /// 缺 `role` 同样是参数错。
    #[test]
    fn a_missing_role_is_invalid_params() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let err = call(&path, "model/setSubagentRole", json!({ "name": "A" })).unwrap_err();
        assert_eq!(err.code, -32602);
        let err = call(
            &path,
            "model/setSubagentRole",
            json!({ "role": 7, "name": "A" }),
        )
        .unwrap_err();
        assert_eq!(err.code, -32602, "a non-string role must be refused too");
    }

    /// 指向不存在的条目必须 `model_not_found`，且零落盘。
    #[test]
    fn binding_a_role_to_an_unknown_model_is_model_not_found() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let err = call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "explore", "name": "nope" }),
        )
        .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "model_not_found");
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["subagent_role_models"], json!({}));
    }

    /// 删掉被角色引用的条目，角色绑定必须同步消失（否则是悬空引用，
    /// 解析时会静默回退，用户看不见自己设过什么）。
    #[test]
    fn delete_clears_role_bindings_that_point_at_the_removed_entry() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "explore", "name": "A" }),
        )
        .unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "review", "name": "B" }),
        )
        .unwrap();

        call(&path, "model/delete", json!({ "name": "A" })).unwrap();

        let list = call(&path, "model/list", json!({})).unwrap();
        assert!(
            list["subagent_role_models"].get("explore").is_none(),
            "the binding to the deleted entry must be cleaned up: {}",
            list["subagent_role_models"]
        );
        assert_eq!(
            list["subagent_role_models"]["review"], "B",
            "unrelated bindings must survive the delete"
        );
    }

    /// 角色绑定要真的落盘，并被下一次独立读取看到（否则只是进程内幻觉）。
    #[test]
    fn a_role_binding_survives_an_independent_read() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "plan", "name": "A" }),
        )
        .unwrap();
        let reread = yi_agent_runtime::models::load_catalog_from(&path);
        assert_eq!(
            reread
                .subagent_role_models
                .get(&yi_agent_core::subagent::SubagentRole::Plan),
            Some(&"A".to_string())
        );
    }

    /// 既没 api_key 也没可命中的 name → 结构化拒绝，绝不用空 key 去探测。
    #[test]
    fn test_settings_reject_when_no_key_available() {
        let (_dir, path) = catalog_path();
        let params = json!({
            "provider": "openai",
            "model": "m",
            "api_url": "https://a/v1",
            "name": "missing",
        });
        assert!(resolve_test_settings(&path, &params).is_err());
    }

    /// 叠加层 `magpie.models.json` 的条目在 `model/list` 可见，可被设为默认/子代理/角色，
    /// 但在 `model/upsert` 与 `model/delete` 上受保护，绝不把叠加条目写进 `models.json`。
    #[test]
    fn magpie_overlay_entries_are_selectable_and_protected_from_user_mutations() {
        let (_dir, path) = catalog_path();
        let overlay_path = yi_agent_runtime::models::magpie_models_path_for(&path).unwrap();
        call(&path, "model/upsert", entry_json("UserModel")).unwrap();
        std::fs::write(
            &overlay_path,
            r#"{"models":[{"name":"magpie/deepseek/pro","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"deepseek/pro","api_key":"secret-magpie","api_style":"chat"}]}"#,
        )
        .unwrap();

        let list = call(&path, "model/list", json!({})).unwrap();
        let names: Vec<&str> = list["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["UserModel", "magpie/deepseek/pro"]);

        // 设为默认、子代理、角色均应成功。
        call(
            &path,
            "model/setDefault",
            json!({ "name": "magpie/deepseek/pro" }),
        )
        .unwrap();
        call(
            &path,
            "model/setSubagent",
            json!({ "name": "magpie/deepseek/pro" }),
        )
        .unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({ "role": "explore", "name": "magpie/deepseek/pro" }),
        )
        .unwrap();

        // `models.json` 中绝不能混入叠加条目。
        let primary = yi_agent_runtime::models::try_load_catalog_from(&path).unwrap();
        assert_eq!(primary.models.len(), 1);
        assert_eq!(primary.models[0].name, "UserModel");
        assert_eq!(
            primary.default_model.as_deref(),
            Some("magpie/deepseek/pro")
        );

        // 不能通过 upsert / delete / probe 改删或探测只读叠加条目。
        let edit_err = call(&path, "model/upsert", entry_json("magpie/deepseek/pro")).unwrap_err();
        assert!(
            edit_err.message.contains("magpie.models.json"),
            "unexpected upsert error: {}",
            edit_err.message
        );
        let delete_err = call(
            &path,
            "model/delete",
            json!({ "name": "magpie/deepseek/pro" }),
        )
        .unwrap_err();
        assert!(
            delete_err.message.contains("magpie.models.json"),
            "unexpected delete error: {}",
            delete_err.message
        );
        let probe_err = call(
            &path,
            "model/probe",
            json!({ "name": "magpie/deepseek/pro" }),
        )
        .unwrap_err();
        assert!(
            probe_err.message.contains("magpie.models.json"),
            "unexpected probe error: {}",
            probe_err.message
        );

        // 在连接着 Magpie 叠加层时，新增/编辑用户自己的模型不受影响。
        call(&path, "model/upsert", entry_json("UserAddedWhileConnected")).unwrap();
        let primary_after = yi_agent_runtime::models::try_load_catalog_from(&path).unwrap();
        let primary_names: Vec<&str> = primary_after
            .models
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(primary_names, vec!["UserModel", "UserAddedWhileConnected"]);

        // 若主清单与叠加层同名（用户条目优先），允许编辑和删除用户那份，不误伤叠加层。
        std::fs::write(
            &overlay_path,
            r#"{"models":[{"name":"magpie/deepseek/pro","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"deepseek/pro","api_key":"secret-magpie","api_style":"chat"},{"name":"UserModel","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"overlay-shadow","api_key":"secret-magpie"}]}"#,
        )
        .unwrap();
        call(&path, "model/upsert", entry_json("UserModel")).unwrap();
        call(&path, "model/delete", json!({ "name": "UserModel" })).unwrap();
        let primary_after_delete = yi_agent_runtime::models::try_load_catalog_from(&path).unwrap();
        assert_eq!(primary_after_delete.models.len(), 1);
        assert_eq!(
            primary_after_delete.models[0].name,
            "UserAddedWhileConnected"
        );
    }

    /// `model/importEnv` 自动避让叠加层中的同名条目（加 `-2` 后缀），且不把叠加条目写进 `models.json`。
    #[test]
    fn import_env_avoids_magpie_overlay_name_collision() {
        let (_dir, path) = catalog_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let overlay_path = yi_agent_runtime::models::magpie_models_path_for(&path).unwrap();
        std::fs::write(
            &overlay_path,
            r#"{"models":[{"name":"env-model","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"env-model","api_key":"k-magpie"}]}"#,
        )
        .unwrap();

        let result = call(&path, "model/importEnv", json!({})).unwrap();
        assert_eq!(result["name"], "env-model-2");
        assert_eq!(result["default_model"], "env-model-2");
        let primary = yi_agent_runtime::models::try_load_catalog_from(&path).unwrap();
        assert_eq!(primary.models.len(), 1);
        assert_eq!(primary.models[0].name, "env-model-2");
    }

    // ---------- 模型级 context_length ----------

    fn context_length_of(path: &Path, name: &str) -> Option<u32> {
        load_catalog_from(path)
            .models
            .into_iter()
            .find(|m| m.name == name)
            .and_then(|m| m.context_length)
    }

    /// 条目视图必须带上 `context_length`：前端据此回显用户设置。
    #[test]
    fn entry_view_exposes_context_length() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "context_length": 128_000,
            }),
        )
        .unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["models"][0]["context_length"], json!(128_000));
        // 未设置时该键仍存在，值为 null。
        call(&path, "model/upsert", entry_json("B")).unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        let b = list["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "B")
            .unwrap();
        assert!(
            b.get("context_length").is_some(),
            "key must be present: {b}"
        );
        assert!(b["context_length"].is_null());
    }

    /// `effective` 的 catalog 分支取默认条目的 `context_length`。
    #[test]
    fn effective_catalog_branch_carries_context_length() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "context_length": 64_000,
            }),
        )
        .unwrap();
        call(&path, "model/setDefault", json!({ "name": "A" })).unwrap();
        let list = call(&path, "model/list", json!({})).unwrap();
        assert_eq!(list["effective"]["source"], "catalog");
        assert_eq!(list["effective"]["context_length"], json!(64_000));
    }

    /// `effective` 的 env 分支取 `cfg.model_context_length`。
    #[test]
    fn effective_env_branch_carries_cfg_context_length() {
        let (_dir, path) = catalog_path();
        let mut cfg = fallback_cfg();
        cfg.model_context_length = Some(32_000);
        let out = handle_model_request_at(
            &path,
            "model/list",
            &json!({}),
            &cfg,
            ChatgptAccess::disabled(),
        )
        .unwrap();
        assert_eq!(out["effective"]["source"], "env");
        assert_eq!(out["effective"]["context_length"], json!(32_000));
    }

    /// upsert：设置合法值会落盘并可读回。
    #[test]
    fn upsert_sets_context_length() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "context_length": 128_000,
            }),
        )
        .unwrap();
        assert_eq!(context_length_of(&path, "A"), Some(128_000));
    }

    /// 边界值（min / max）必须接受。
    #[test]
    fn upsert_accepts_the_context_length_bounds() {
        for value in [CONTEXT_LENGTH_MIN, CONTEXT_LENGTH_MAX] {
            let (_dir, path) = catalog_path();
            call(
                &path,
                "model/upsert",
                json!({
                    "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                    "context_length": value,
                }),
            )
            .unwrap_or_else(|e| panic!("bound {value} must be accepted: {e:?}"));
            assert_eq!(context_length_of(&path, "A"), Some(value));
        }
    }

    /// 显式 `null` 清除已有值。
    #[test]
    fn upsert_with_null_clears_context_length() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "context_length": 128_000,
            }),
        )
        .unwrap();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "context_length": null,
            }),
        )
        .unwrap();
        assert_eq!(context_length_of(&path, "A"), None);
    }

    /// 缺省键保留已有值；新条目缺省即为 `None`。
    #[test]
    fn upsert_without_context_length_key_preserves_existing() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "context_length": 128_000,
            }),
        )
        .unwrap();
        // 后续 upsert 不带该键（例如只改 key）。
        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "openai", "api_url": "u", "model": "m",
                "api_key": "sk-other",
            }),
        )
        .unwrap();
        assert_eq!(
            context_length_of(&path, "A"),
            Some(128_000),
            "omitting the key must preserve the stored context_length"
        );

        // 新条目省略该键 = 未设置。
        call(&path, "model/upsert", entry_json("B")).unwrap();
        assert_eq!(context_length_of(&path, "B"), None);
    }

    /// 只改 `context_length` 时，已探测的 `reasoning_capabilities` 与 `limits` 必须保留：
    /// 它们只依赖连接身份，与窗口大小无关；指纹也不含该字段。
    #[test]
    fn upsert_changing_only_context_length_preserves_probe_results() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_capabilities(&path, "A");
        set_limits(&path, "A");
        let before_entry = load_catalog_from(&path).models[0].clone();
        let fingerprint_before = entry_fingerprint(&before_entry);

        call(
            &path,
            "model/upsert",
            json!({
                "name": "A", "provider": "anthropic", "api_url": "https://a", "model": "m",
                "context_length": 200_000,
            }),
        )
        .unwrap();

        let after_entry = load_catalog_from(&path).models[0].clone();
        assert_eq!(after_entry.context_length, Some(200_000));
        assert_eq!(
            entry_fingerprint(&after_entry),
            fingerprint_before,
            "context_length must not enter the probe fingerprint"
        );
        assert_eq!(
            capabilities_of(&path, "A")
                .and_then(|c| c.anthropic)
                .map(|c| c.supported),
            Some(vec!["low".to_string(), "high".to_string()]),
            "capabilities must survive a context_length-only change"
        );
        assert_eq!(
            limits_of(&path, "A").and_then(|l| l.max_images),
            Some(10),
            "limits must survive a context_length-only change"
        );
    }

    /// importEnv 继承合法的 `cfg.model_context_length`。
    #[test]
    fn import_env_inherits_a_valid_context_length() {
        let (_dir, path) = catalog_path();
        let mut cfg = fallback_cfg();
        cfg.model_context_length = Some(256_000);
        let out = handle_model_request_at(
            &path,
            "model/importEnv",
            &json!({}),
            &cfg,
            ChatgptAccess::disabled(),
        )
        .unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(
            context_length_of(&path, "env-model"),
            Some(256_000),
            "importEnv must inherit a valid cfg.model_context_length"
        );
    }

    /// importEnv 对越界的 `cfg.model_context_length` 静默丢弃（落成 `None`）。
    #[test]
    fn import_env_drops_an_out_of_range_context_length() {
        for bad in [0, 999, 10_000_001] {
            let (_dir, path) = catalog_path();
            let mut cfg = fallback_cfg();
            cfg.model_context_length = Some(bad);
            handle_model_request_at(
                &path,
                "model/importEnv",
                &json!({}),
                &cfg,
                ChatgptAccess::disabled(),
            )
            .unwrap();
            assert_eq!(
                context_length_of(&path, "env-model"),
                None,
                "out-of-range cfg value {bad} must be dropped"
            );
        }
    }

    // ---------- `model/upsert` 带 `original_name` 的原地重命名 ----------

    /// 原地重命名：保留原索引顺序、继承 `api_key` 与能力缓存、级联更新
    /// `default_model` / `subagent_model` / `subagent_role_models`。
    #[test]
    fn upsert_with_original_name_renames_in_place_keeps_key_and_updates_references() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();
        set_capabilities(&path, "A");
        call(&path, "model/setDefault", json!({"name": "A"})).unwrap();
        call(&path, "model/setSubagent", json!({"name": "A"})).unwrap();
        call(
            &path,
            "model/setSubagentRole",
            json!({"role": "explore", "name": "A"}),
        )
        .unwrap();
        let key_before = load_catalog_from(&path).models[0].api_key.clone();

        call(
            &path,
            "model/upsert",
            json!({
                "original_name": "A",
                "name": "A-renamed",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
            }),
        )
        .unwrap();

        let catalog = load_catalog_from(&path);
        let names: Vec<&str> = catalog.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["A-renamed", "B"], "must rename in place");
        assert_eq!(catalog.models[0].api_key, key_before);
        assert!(
            catalog.models[0].reasoning_capabilities.is_some(),
            "capabilities must survive a pure rename"
        );
        assert_eq!(catalog.default_model.as_deref(), Some("A-renamed"));
        assert_eq!(catalog.subagent_model.as_deref(), Some("A-renamed"));
        assert_eq!(
            catalog
                .subagent_role_models
                .get(&SubagentRole::Explore)
                .map(String::as_str),
            Some("A-renamed")
        );
        assert!(
            !catalog.models.iter().any(|m| m.name == "A"),
            "the old name must be gone"
        );
    }

    /// 目标名与已有条目撞名：`invalid_model` 且零写盘。
    #[test]
    fn upsert_with_original_name_rejects_duplicate_target_name() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();
        let before = std::fs::read(&path).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "original_name": "A",
                "name": "B",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
            }),
        )
        .unwrap_err();

        assert_eq!(err.data.unwrap()["code"], "invalid_model");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "a rejected rename must not rewrite models.json"
        );
    }

    /// `original_name` 为空白或等于 `name` 时等同于未传：`name` 不存在就是
    /// 新增，存在就是普通更新（向后兼容旧客户端）。
    #[test]
    fn upsert_treats_blank_or_self_original_name_as_absent() {
        let (_dir, path) = catalog_path();
        call(
            &path,
            "model/upsert",
            json!({
                "original_name": "   ",
                "name": "A",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
                "api_key": "sk-secret-1234",
            }),
        )
        .unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(
            catalog
                .models
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            vec!["A"],
            "a blank original_name must create a new entry"
        );

        // original_name == name：普通更新，不报 already_exists、不改名。
        call(
            &path,
            "model/upsert",
            json!({
                "original_name": "A",
                "name": "A",
                "provider": "openai",
                "api_url": "https://b",
                "model": "m2",
            }),
        )
        .unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].name, "A");
        assert_eq!(catalog.models[0].provider.as_str(), "openai");
        assert_eq!(
            catalog.models[0].api_key, "sk-secret-1234",
            "original_name == name must keep the stored key"
        );
    }

    /// `original_name` 不在主清单：`model_not_found(original_name)` 且零写盘。
    #[test]
    fn upsert_with_original_name_rejects_missing_original() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        let before = std::fs::read(&path).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "original_name": "NonExistent",
                "name": "A2",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
            }),
        )
        .unwrap_err();

        assert_eq!(err.data.unwrap()["code"], "model_not_found");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "a rejected rename must not rewrite models.json"
        );
    }

    /// `copy_key_from` 复制已有条目的明文 key 创建新条目：源条目不动，新条目能力缓存为空。
    #[test]
    fn upsert_with_copy_key_from_copies_key_and_keeps_source_intact() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_capabilities(&path, "A");
        let source_key = load_catalog_from(&path).models[0].api_key.clone();

        call(
            &path,
            "model/upsert",
            json!({
                "name": "A-copy",
                "copy_key_from": "A",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m-new",
            }),
        )
        .unwrap();

        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 2);
        let src = catalog.models.iter().find(|m| m.name == "A").unwrap();
        let dup = catalog.models.iter().find(|m| m.name == "A-copy").unwrap();
        assert_eq!(src.api_key, source_key);
        assert!(src.reasoning_capabilities.is_some());
        assert_eq!(dup.api_key, source_key);
        assert_eq!(dup.model, "m-new");
        assert!(
            dup.reasoning_capabilities.is_none(),
            "duplicated entry must not inherit source capabilities"
        );
        assert!(dup.limits.is_none());
    }

    /// `copy_key_from` 指向 `magpie.models.json` 叠加层条目也能拷贝 key。
    #[test]
    fn upsert_with_copy_key_from_copies_key_from_overlay_entry() {
        let (_dir, path) = catalog_path();
        let overlay_path = path.with_file_name("magpie.models.json");
        std::fs::create_dir_all(overlay_path.parent().unwrap()).unwrap();
        std::fs::write(
            &overlay_path,
            serde_json::to_string(&json!({
                "models": [{
                    "name": "OverlayModel",
                    "provider": "openai",
                    "api_url": "https://overlay.example/v1",
                    "model": "gpt-overlay",
                    "api_key": "sk-overlay-secret",
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        call(
            &path,
            "model/upsert",
            json!({
                "name": "OverlayModel-copy",
                "copy_key_from": "OverlayModel",
                "provider": "openai",
                "api_url": "https://overlay.example/v1",
                "model": "gpt-overlay-2",
            }),
        )
        .unwrap();

        let primary = try_load_catalog_from(&path).unwrap();
        assert_eq!(primary.models.len(), 1);
        assert_eq!(primary.models[0].name, "OverlayModel-copy");
        assert_eq!(primary.models[0].api_key, "sk-overlay-secret");
    }

    /// 同时提供 `copy_key_from` 与显式 `api_key` 时，显式 `api_key` 优先。
    #[test]
    fn upsert_with_copy_key_from_allows_explicit_api_key_override() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();

        call(
            &path,
            "model/upsert",
            json!({
                "name": "A-copy",
                "copy_key_from": "A",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
                "api_key": "sk-explicit-override",
            }),
        )
        .unwrap();

        let catalog = load_catalog_from(&path);
        let dup = catalog.models.iter().find(|m| m.name == "A-copy").unwrap();
        assert_eq!(dup.api_key, "sk-explicit-override");
    }

    /// `copy_key_from` 源条目不存在时返回 `model_not_found` 且零写盘。
    #[test]
    fn upsert_with_copy_key_from_rejects_missing_source() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "name": "Ghost-copy",
                "copy_key_from": "Ghost",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
            }),
        )
        .unwrap_err();

        assert_eq!(err.code, RpcError::model_not_found("Ghost").code);
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].name, "A");
    }

    /// `copy_key_from` 模式下目标名与已有条目撞名：`invalid_model` 且零写盘。
    #[test]
    fn upsert_with_copy_key_from_rejects_duplicate_target_name() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "name": "B",
                "copy_key_from": "A",
                "provider": "anthropic",
                "api_url": "https://other",
                "model": "m-other",
            }),
        )
        .unwrap_err();

        assert_eq!(err.code, RpcError::invalid_model("").code);
        assert!(err.message.contains("already exists"));
        let catalog = load_catalog_from(&path);
        let b = catalog.models.iter().find(|m| m.name == "B").unwrap();
        assert_eq!(b.api_url, "https://a");
    }

    /// `original_name` 与 `copy_key_from` 互斥：同时传入返回 `invalid_model` 且零写盘。
    #[test]
    fn upsert_rejects_copy_key_from_combined_with_original_name() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "original_name": "A",
                "copy_key_from": "A",
                "name": "A-new",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
            }),
        )
        .unwrap_err();

        assert_eq!(err.code, RpcError::invalid_model("").code);
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].name, "A");
    }

    // ---------- ChatGPT 订阅（`openai_chatgpt`） ----------

    /// 开关关闭：`model/upsert(openai_chatgpt)` 必须被拒绝，文案点名开关名（用户
    /// 要知道是哪个实验开关没开），且一个字节都不落盘。
    #[test]
    fn upsert_openai_chatgpt_is_rejected_when_the_chatgpt_gate_is_off() {
        for payload in [
            json!({
                "name": "chatgpt/gpt-5",
                "provider": "openai_chatgpt",
                "api_url": "",
                "model": "gpt-5",
            }),
            json!({
                "name": "chatgpt/gpt-5",
                "provider": "openai_chatgpt",
                "api_url": "https://chatgpt.com/backend-api/codex",
                "model": "gpt-5",
                "api_key": "sk-should-not-matter",
            }),
        ] {
            let (_dir, path) = catalog_path();
            let err = call(&path, "model/upsert", payload).unwrap_err();
            assert_eq!(err.data.unwrap()["code"], "invalid_model");
            assert!(
                err.message.contains("chatgpt_subscription_oauth"),
                "the rejection must name the flag: {}",
                err.message
            );
            assert!(!path.exists(), "a rejected upsert must not write a catalog");
        }
    }

    /// 开关开启：`openai_chatgpt` 条目允许没有 API Key、允许 `api_url` 留空
    /// （自动补 `OPENAI_CHATGPT_BASE_URL`），且 `model/list` 里 provider 就是
    /// `openai_chatgpt`（不再被折叠成 `openai`）。
    #[test]
    fn upsert_openai_chatgpt_accepts_a_keyless_entry_with_an_empty_api_url() {
        for (label, payload) in [
            (
                "api_url = \"\" / 不带 api_key",
                json!({
                    "name": "chatgpt/gpt-5",
                    "provider": "openai_chatgpt",
                    "api_url": "",
                    "model": "gpt-5",
                }),
            ),
            (
                "api_url 缺省 / api_key 显式空串",
                json!({
                    "name": "chatgpt/gpt-5",
                    "provider": "openai_chatgpt",
                    "model": "gpt-5",
                    "api_key": "",
                }),
            ),
        ] {
            let (_dir, path) = catalog_path();
            let out = call_chatgpt(&path, "model/upsert", payload)
                .unwrap_or_else(|e| panic!("{label}: {e:?}"));
            assert_eq!(out["ok"], true, "{label}");

            let list = call(&path, "model/list", json!({})).unwrap();
            let entry = &list["models"][0];
            assert_eq!(entry["name"], "chatgpt/gpt-5", "{label}");
            assert_eq!(
                entry["provider"], "openai_chatgpt",
                "{label}: provider must not be folded into openai"
            );
            assert_eq!(
                entry["api_url"],
                yi_agent_runtime::models::OPENAI_CHATGPT_BASE_URL,
                "{label}: an empty api_url must be filled with the subscription base URL"
            );
            assert_eq!(
                entry["has_key"], false,
                "{label}: a subscription entry has no API key"
            );
            assert_eq!(
                entry["api_key_masked"],
                yi_agent_runtime::models::mask_key(""),
                "{label}"
            );
        }
    }

    /// 开关开启也不放过别的校验：模型名仍然必填，未知 provider 仍然报错。
    #[test]
    fn upsert_openai_chatgpt_still_validates_the_rest() {
        let (_dir, path) = catalog_path();
        let err = call_chatgpt(
            &path,
            "model/upsert",
            json!({
                "name": "chatgpt/x",
                "provider": "openai_chatgpt",
                "api_url": "",
                "model": "",
            }),
        )
        .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "invalid_model");
        assert!(!path.exists());
    }

    /// `model/test` 的 chatgpt 判定：`provider` 明写 `openai_chatgpt` 即命中；
    /// 没声明 provider 的旧客户端按 `name` 查已存条目；其它 provider 不受影响。
    #[test]
    fn chatgpt_test_target_detection_covers_provider_and_stored_name() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call_chatgpt(
            &path,
            "model/upsert",
            json!({
                "name": "chatgpt/gpt-5",
                "provider": "openai_chatgpt",
                "api_url": "",
                "model": "gpt-5",
            }),
        )
        .unwrap();

        assert!(
            test_targets_chatgpt(
                &path,
                &json!({ "provider": "openai_chatgpt", "model": "gpt-5", "api_url": "" })
            ),
            "an explicit openai_chatgpt provider is a chatgpt target"
        );
        assert!(
            test_targets_chatgpt(&path, &json!({ "name": "chatgpt/gpt-5" })),
            "a stored openai_chatgpt entry is a chatgpt target even without `provider`"
        );
        assert!(
            !test_targets_chatgpt(
                &path,
                &json!({ "provider": "openai", "model": "m", "api_url": "https://a/v1" })
            ),
            "an openai target must stay on the API-key probe path"
        );
        assert!(
            !test_targets_chatgpt(&path, &json!({ "name": "A" })),
            "a stored anthropic entry must stay on the API-key probe path"
        );
        assert!(!test_targets_chatgpt(&path, &json!({})));
        // 未知 provider + 撞上订阅条目的 `name`：不能被当成 chatgpt 目标，
        // 否则会绕开 `resolve_test_settings` 的「未知 provider」报错。
        assert!(
            !test_targets_chatgpt(
                &path,
                &json!({ "provider": "bogus", "name": "chatgpt/gpt-5", "model": "gpt-5" })
            ),
            "an unknown provider must not be routed to chatgpt just because `name` matches"
        );
    }

    /// 未登录 / 上游失败（回退清单）⇒ `ok: false` 且给一句可照做的 `reason`；
    /// 真的拉到上游目录 ⇒ `ok: true` 且 `reason: null`（与 API Key 探测同形）。
    #[test]
    fn chatgpt_test_value_maps_the_fallback_and_ok_shapes() {
        let fallback = ChatgptModelsOutcome {
            models: Vec::new(),
            is_fallback: true,
        };
        let value = chatgpt_test_value(&fallback);
        assert_eq!(value["ok"], false);
        let reason = value["reason"]
            .as_str()
            .expect("a failed chatgpt test must explain itself");
        assert!(!reason.is_empty());

        let live = ChatgptModelsOutcome {
            models: Vec::new(),
            is_fallback: false,
        };
        let value = chatgpt_test_value(&live);
        assert_eq!(value["ok"], true);
        assert!(value["reason"].is_null());
    }

    /// `model/test` 的目标是 `openai_chatgpt` 时 `resolve_test_settings` 不得因为
    /// 「没填 API 密钥」拒绝——订阅走 OAuth，本来就没有 key；其余校验照旧生效。
    #[test]
    fn test_settings_accept_a_keyless_openai_chatgpt_target() {
        let (_dir, path) = catalog_path();
        let settings = resolve_test_settings(
            &path,
            &json!({
                "provider": "openai_chatgpt",
                "model": "gpt-5",
                "api_url": "",
            }),
        )
        .unwrap();
        assert_eq!(settings.provider, "openai_chatgpt");
        assert_eq!(settings.api_key, "");
        // `resolve_test_settings` 只解析、不规范化：空的 `api_url` 原样透出，
        // 由下游 `with_default_url()` 落成订阅后端的默认地址（探测与落盘同源）。
        assert_eq!(settings.api_url, "");
        assert_eq!(
            settings.with_default_url().api_url,
            yi_agent_runtime::models::OPENAI_CHATGPT_BASE_URL
        );

        assert!(
            resolve_test_settings(
                &path,
                &json!({ "provider": "openai_chatgpt", "model": "", "api_url": "" })
            )
            .is_err(),
            "an empty model name is still rejected for openai_chatgpt"
        );
    }
}
