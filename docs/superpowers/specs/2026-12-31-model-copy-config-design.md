# 添加模型时复制已有模型配置 — 设计文档

**日期**：2026-12-31  
**范围**：桌面端「设置 → 模型」新增表单（`desktop/`）+ `app-server` 模型管理 RPC（`yi-agent-rs/crates/yi-agent-app-server/`）

---

## 1. 背景与目标

在同一 API 供应商或代理网关下新增多个模型（例如同一 API URL 与 API Key 下分别配置不同模型 ID 或不同推理档位）时，用户目前每次点击「添加模型」都需要从空白表单重填 `provider`、`api_url`、`api_key`、`context_length` 等重复字段。

本功能在「新增模型」表单内提供一个**从已有模型复制配置**的选择器，让用户一键填充现有模型配置后再微调保存；同时严格维持既有安全不变量——**后端永不向前端下发明文 API Key**，由后端在保存和测试连接时安全地代为继承原条目的明文密钥。

---

## 2. 总体方案

扩展既有 `model/upsert` RPC，新增可选参数 `copy_key_from?: string`，复用全部既有校验、落盘锁、自动能力探测（`maybe_probe_after_upsert`）与远端服务器代理路径；测试连接直接复用既有 `model/test` 的 `name` 参数。前端在新增模式下提供顶部「从已有模型复制」下拉框、默认副本命名、密钥沿用提示以及本地重名拦截。

### 全局约束

- **明文密钥不落前端**：`model/list` 与 `ModelEntryView` 继续只回 `has_key` 与 `api_key_masked`，绝不下发明文 `api_key`。
- **列表行保持简洁**：不在 `SettingsModelList` 每行增加额外按钮，复制入口仅位于「新增模型」表单顶部。
- **不破坏旧客户端 upsert 语义**：未传 `copy_key_from` 且未传 `original_name` 时，`model/upsert` 保持既有按 `name` 新增或覆盖的幂等行为。
- **双语同步**：`desktop/src/lib/i18n/messages/zh/settings.ts` 与 `en/settings.ts` 同步补齐所有新增文案键。

---

## 3. 后端设计（`yi-agent-app-server`）

### 3.1 `model/upsert` 入参扩展

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs::upsert` 中解析新可选字段：

- `copy_key_from?: string`
  - 缺省、`null`、空串或纯空白一律视为 `None`（与 `original_name` 的解析口径一致）。
  - **与 `original_name` 互斥**：若 `original_name` 与 `copy_key_from` 同时为 `Some`，立即返回 `RpcError::invalid_model("copy_key_from cannot be combined with original_name")`，零写盘。

### 3.2 锁内校验与密钥继承语义

在 `update_catalog_if(path, |catalog| ...)` 文件锁闭包内，当 `copy_key_from = Some(source)` 时：

1. **禁止覆盖已有条目**：
   - 若主清单 `catalog.models` 中已存在同名条目 `name` → 拒绝并返回 `UpsertReject::AlreadyExists(name)`（`RpcError::invalid_model("model '{name}' already exists")`），零写盘。
   - 若 `has_overlay_model(path, &name)` 为真 → 拒绝并返回 `UpsertReject::ManagedExternally(name)`，零写盘。
2. **解析密钥**：
   - 当 `key_input` 为 `KeyInput::Keep`（入参未传 `api_key` 或为 `null`）：
     - 先在主清单 `catalog.models` 中按 `source` 查找；若未找到，再在只读叠加层 `load_overlay_models_for(path)` 中查找（支持从 `magpie.models.json` 管理的条目复制配置生成用户自有条目）。
     - 找到 → 拷贝其 `api_key`（若源条目本身无 Key，则新条目 `api_key` 为空串）。
     - 找不到（例如并发场景下源条目已被删除）→ 拒绝并返回 `UpsertReject::NotFound(source)`（`RpcError::model_not_found(source)`），零写盘。
   - 当 `key_input` 为 `KeyInput::Set(key)` 或 `KeyInput::Clear`：以显式传入的 `api_key` 为准。
3. **能力探测与默认引用**：
   - 新条目的 `reasoning_capabilities`、`limits`、`max_tokens` 均初始化为 `None`，不复制源条目的探测缓存。写盘成功后，由现有 `maybe_probe_after_upsert` 自动触发对新条目的异步能力探测。
   - `default_model` 遵循既有规则：仅当 `catalog.default_model.is_none()` 时设为新条目，否则不动。

### 3.3 `model/test`

既有 `ops.rs::resolve_test_settings` 已支持「`api_key` 缺省时按 `name` 从 `load_catalog_from(path)`（含主清单与叠加层）读取明文 Key，同时使用请求里的 `provider` / `model` / `api_url` 探测」。复制态测试连接无需修改后端。

---

## 4. 前端设计（`desktop/`）

### 4.1 `desktop/src/lib/models.ts`

1. `ModelUpsertInput` 新增可选字段 `copy_key_from?: string`。
2. `upsertModel` 仅在 `input.copy_key_from !== undefined` 时将 `copy_key_from` 写入 JSON-RPC 参数对象。
3. 新增纯函数 `suggestCopyName(sourceName: string, existingNames: ReadonlySet<string> | readonly string[]): string`：
   - 先尝试 `${sourceName}-copy`。
   - 若已存在，依次尝试 `${sourceName}-copy-2`、`${sourceName}-copy-3`… 直到不冲突为止。

### 4.2 `ModelDraft` 与 `SettingsModelForm`

1. `ModelDraft` 新增字段 `copiedFrom: string | null`：
   - 空白新增：`original: null, copiedFrom: null`。
   - 编辑已有条目：`original: entry.name, copiedFrom: null`。
   - 选中参考模型复制：`original: null, copiedFrom: entry.name`。
2. **「从已有模型复制」选择器**：
   - 渲染条件：仅当 `draft.original === null` 且 `copyableModels.length > 0` 时渲染在标题栏下方、「基础信息」分组上方。
   - 选项列表：
     - 空值 `""`：文案「不复制（从空白开始）」/ `"None (start blank)"`。
     - 每个已有模型：`value={entry.name}`，显示 `${entry.name} (${entry.model})`（或当 `entry.name === entry.model` 时仅显示 `entry.name`）。
   - 切换行为：
     - 选中某条目 `entry`：调用 `onCopyFrom(entry.name)`，填充：
       - `name`: `suggestCopyName(entry.name, existingNames)`
       - `model`: `entry.model`
       - `provider`: `entry.provider`
       - `api_url`: `entry.api_url`
       - `reasoning_effort`: `entry.reasoning_effort ?? UNSET`
       - `context_length`: `entry.context_length != null ? String(entry.context_length) : ""`
       - `api_style`: `entry.api_style ?? UNSET`
       - `api_key`: `""`，`keyEdited: false`，`copiedFrom: entry.name`
       - 清空 `actionError` 与 `testResult`；「高级」保持当前或默认折叠（设为 `false`，与编辑态一致）。
     - 切回 `""`：重置为空白新增草稿（`copiedFrom: null`），清空 `actionError` 与 `testResult`。
3. **API Key 区域反馈**：
   - 当 `draft.original === null && draft.copiedFrom !== null && !draft.keyEdited` 且对应的 `copySourceEntry` 存在时：
     - 标签右侧显示来源状态：
       - `copySourceEntry.has_key` 为真：「将沿用 `{name}` 的密钥（`{masked}`）」/ `"Will reuse key from {name} ({masked})"`
       - `copySourceEntry.has_key` 为假：「`{name}` 未设置密钥」/ `"{name} has no key set"`
     - 输入框 `placeholder` 显示「留空则沿用原密钥」/ `"Leave empty to reuse source key"`。
   - 一旦用户在密钥框输入（`keyEdited: true`），右侧沿用提示隐藏，改为使用用户输入的新密钥。
4. **推理档位列表 (`effortTiers`)**：
   - 新增模式（无论是否复制）均展示全部 `REASONING_EFFORTS`，不受源模型能力探测结果限制，方便用户修改 `model` ID 后自由选择档位。

### 4.3 `SettingsModelsTab` 保存与测试行为

1. **保存 (`saveDraft`)**：
   - 本地重名拦截：当 `draft.original === null` 时，若 `catalog.models.some((m) => m.name === draft.name.trim())`，立即内联报错 `settings.models.form.nameExists`（「模型「{name}」已存在，请换一个名称」），保留表单草稿，不发 RPC。
   - 当 `draft.original === null && draft.copiedFrom !== null && !draft.keyEdited` 时，设置 `input.copy_key_from = draft.copiedFrom` 且不传 `input.api_key`。
   - 当 `draft.keyEdited` 为真时，只传 `input.api_key = draft.api_key`，不传 `input.copy_key_from`。
2. **测试连接 (`runTest`)**：
   - `draft.keyEdited` 为真 → 传 `{ api_key: draft.api_key }`。
   - 否则若 `draft.original !== null` → 传 `{ name: draft.original }`。
   - 否则若 `draft.copiedFrom !== null` → 传 `{ name: draft.copiedFrom }`。
   - 否则 → 传 `{ api_key: draft.api_key }`。

---

## 5. 测试计划

### 后端单测（`yi-agent-app-server::rpc::model::ops::tests`）

1. `upsert_with_copy_key_from_copies_key_and_keeps_source_intact`：主清单源条目有 Key 与能力缓存，复制创建新条目时省略 `api_key`，新条目继承相同明文 Key、源条目不变、新条目能力缓存为 `None`。
2. `upsert_with_copy_key_from_copies_key_from_overlay_entry`：源条目位于同目录 `magpie.models.json` 叠加层时，能成功拷贝 Key 并在主清单创建新条目。
3. `upsert_with_copy_key_from_allows_explicit_api_key_override`：同时传 `copy_key_from` 与非空 `api_key` 时，新条目使用显式 `api_key`。
4. `upsert_with_copy_key_from_rejects_missing_source`：源条目不存在时返回 `model_not_found`，零写盘。
5. `upsert_with_copy_key_from_rejects_duplicate_target_name`：目标 `name` 与已有条目重名时返回 `invalid_model`（already exists），零写盘。
6. `upsert_rejects_copy_key_from_combined_with_original_name`：同时传 `original_name` 与 `copy_key_from` 返回 `invalid_model`，零写盘。

### 前端单测（Vitest）

1. `desktop/src/lib/models.test.ts`：
   - `upsertModel` 在 `copy_key_from` 提供/省略时的参数透传行为。
   - `suggestCopyName` 递增命名（无冲突 → `-copy`、已存在 `-copy` → `-copy-2`、已存在 `-copy` 与 `-copy-2` → `-copy-3`）。
2. `desktop/src/components/SettingsModelForm.test.tsx`：
   - 新增模式且 `copyableModels` 非空时显示「从已有模型复制」下拉框；编辑模式或 `copyableModels` 为空时不显示。
   - 复制态下（`copiedFrom` 非空且 `!keyEdited`）展示沿用密钥提示与对应 placeholder；源条目无 Key 时显示未设置提示；`keyEdited: true` 后隐藏沿用提示。
3. `desktop/src/components/SettingsModelsTab.test.tsx`：
   - 选中已有模型后自动填充全部配置字段和 `-copy` 名称；切回空白选项后重置表单。
   - 复制态不改 Key 保存：调用 `model/upsert` 带 `copy_key_from` 且不含 `api_key`。
   - 复制态修改 Key 保存：调用 `model/upsert` 带 `api_key` 且不含 `copy_key_from`。
   - 复制态点击「测试」且未改 Key：调用 `model/test` 带 `name: <源模型名>`。
   - 新增模式填已有模型名保存：本地内联报错并阻止调用 `model/upsert`。
