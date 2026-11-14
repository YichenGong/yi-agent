# TUI 模型管理入口（新增 / 设默认 / 设默认 subagent）设计

日期：2026-11-13
状态：设计已确认，待实现

## 1. 问题

TUI 里现在**无法新增模型**，也无法设置默认模型与默认 subagent 模型。`/model` 只做两件事：列出清单、在当前会话里切换（`crates/yi-agent/src/tui/app.rs:4707` `handle_model_command`）。三条现有路径都不在 TUI 内：

| 路径 | 位置 | 为什么不够 |
|---|---|---|
| 首启终端问答 | `crates/yi-agent/src/onboarding_prompt.rs:48` `run_onboarding_prompt`，由 `crates/yi-agent/src/main.rs:2339` 在**清单未就绪时**触发一次 | 只弹一次；已有可用模型后再新增就再也见不到它 |
| 桌面设置页 | `desktop/src/components/SettingsModelsTab.tsx` → app-server `model/upsert`（`crates/yi-agent-app-server/src/model_rpc.rs:202`） | 要在另一个程序里操作；终端用户没有它 |
| 手改 `~/.yi-agent/models.json` | — | 含明文密钥、字段口径靠猜、写错一条会被整条静默跳过 |

第二个缺口是**默认值**：`ModelCatalog` 的 `default_model` / `subagent_model`（`crates/yi-agent-runtime/src/models.rs:276`）只有桌面端能设置（`model/setDefault` / `model/setSubagent`，`model_rpc.rs:330` `set_reference`）。TUI 里连读都读不到——`render_model_list`（`app.rs:4533`）只标了一个 `← 当前`。

## 2. 现状核查

| 搜索项 | 结果 |
|---|---|
| TUI 侧新增模型的代码 | **0 处**。`handle_model_command` 的三个分支是「无参=列出」「`default`=清会话覆盖」「已知名=切换」，未知名报错 |
| TUI 侧写 `models.json` | **0 处**。全仓 `save_catalog*` / `update_catalog` 的调用方只有 `model_rpc.rs`、`onboarding.rs`、`migrate.rs`、`models.rs` 自身的探测写回 |
| `default_model` / `subagent_model` 在 TUI 的可见性 | **0 处**。`render_model_list` 只用 `default_model` 判「当前」标记，`subagent_model` 一次都没读 |
| TUI 的清单是活快照还是启动快照 | **启动快照**。`app.rs:215` 是 `run_tui` 的按值参数，一路以 `&ModelCatalog` 传到 `run_loop`（`app.rs:1182`/`1228`），全程不重读 |

结论：三个缺口全是「能力已具备、入口缺失」。落盘、去重、校验、连接测试这些机制都已存在且被桌面端验证过。

**可直接复用的基础设施**：

| 能力 | 位置 | 复用方式 |
|---|---|---|
| 清单原子读-改-写（进程内锁 + 跨进程文件锁） | `models.rs:519` `update_catalog` | 新增原语全部基于它，绝不自己读-改-写 |
| 显示名去重（`X`→`X-2`→`X-3`） | `onboarding.rs:152` `import_settings_into_catalog` 内联实现 | 提取为 `append_model`，两处共用同一份 |
| 写入前校验（provider 白名单 / 必填 / URL 绝对地址） | `onboarding.rs:130` `validate_settings` | 向导直接调用，不另写一份 |
| 连接测试（15s 超时、只探测不写盘） | `onboarding.rs:231` `test_connection` | 向导在 tokio 上 spawn 它，逐帧轮询 |
| 密钥掩码 | `models.rs:720` `mask_key` | 摘要行显示 `sk-…abcd` |
| 居中浮层渲染 | `app.rs:2019` `render_runtime_notice_popup` | `Clear` + 带边框 `Block`，同一套视觉语法 |
| 单行编辑器（光标/退格/左右/粘贴） | `tui/input.rs:29` `InputLine::handle_key` | 向导每个文本字段一个 `InputLine` |
| `subagent_model` 未设 = 跟随全局默认 | `models.rs:838` `subagent_entry` | 选择器首行「（跟随全局默认）」写 `None` |
| daemon 侧子 agent 跟随清单变更 | `crates/yi-agent-subagent/src/attach.rs:232` `with_catalog_watcher` | 由 `attach.rs:1384` 的回归测试保证；改完文件即生效，不需重启 |

## 3. 范围

**做：**

- `/model add`：TUI 内四步向导（provider → api_url → model → API key）+ 确认页，**强制连接测试**，成功才落盘。显示名就等于模型标识，不额外问。
- `/model set-default [<name>]`：写 `default_model`；无参弹可上下选的选择器。
- `/model set-subagent [<name>]`：写 `subagent_model`；选择器首项是「（跟随全局默认）」= `None`。
- TUI 的清单从「启动快照」升级为「可变状态，写入后重读盘，其余时刻按需重读」。
- `/model` 列表补 `默认` / `子 agent` 标记与命令提示。

**不做：**

- **编辑已有条目**。改 `api_url` 需要「密钥不参与判定」的能力结果保留规则（`model_rpc.rs:236` 那套），以及桌面端「key 框不回填」的配合。新增是本次的真正缺口；编辑留待复用原语后另立。
- **删除条目**。删 `default_model` / `subagent_model` 指向的条目要连带清引用（`model_rpc.rs:302` `delete`）。单机 TUI 里误删一份含密钥的配置代价高，收益低。
- **向导里选 `api_style` / `reasoning_effort` / `context_length`**。这三项有既有运行期命令覆盖（`/effort`），而 `api_style` 的 `auto` 会在首次请求时自解析。向导只固化四项，与首启问答同口径。
- **全屏模型管理面板**（列表 + 快捷键 `a`/`d`/`s`/`x`）。YAGNI：命令即操作更贴近 TUI 现有语义，且省掉一套模态按键与布局测试。
- **外部改文件的实时跟随**。TUI 不轮询 `models.json`。桌面端 `/effort` 那条链路已经证明「写时重读」够用；实时 watcher 是另一件事（`CatalogWatcher` 在 app-server 与 subagent 侧已有，TUI 侧刻意不加）。
- **改动 app-server 的 `upsert`**。它带桌面专属语义（key 保持/清除、能力保留、`api_style` 全校验）与 45 个测试，强行合并是另一件工作。本次只在 runtime 侧提供原语，未来可让 `upsert` 复用。
- **单行命令形式**（`/model add <name> <provider> <model> <url> <key>`）。key 会进 scrollback 与输入历史，与「密钥不进转录」的既有约束冲突。

## 4. 行为契约

### 4.1 命令面

现有三种形态**逐字不变**（含保留字 `default` 的语义与回归测试 `model_command_default_clears_the_override`）：

| 输入 | 行为 |
|---|---|
| `/model` | 列出清单（见 §4.5） |
| `/model <name>` | 本会话切到该条目 |
| `/model default` | 清本会话覆盖，回落到 `default_model` |

新增三种：

| 输入 | 行为 |
|---|---|
| `/model add` | 打开向导（§4.2） |
| `/model set-default` | 打开选择器，Enter 后写 `default_model` |
| `/model set-default <name>` | 直接写；未知名报错且**零落盘** |
| `/model set-subagent` | 打开选择器，首项「（跟随全局默认）」 |
| `/model set-subagent <name>` | 直接写；`-` 或 `none` 表示清空 |

**为什么不用 `/model default <name>`**：`/model default` 已是「清会话覆盖」的保留形态（`app.rs:4720`）。再让它接受参数就变成上下文重载——同一个位置既能清覆盖又能改持久默认，而两者作用域完全不同（本会话 vs 全机器），是最容易配错的那类设计。`set-` 前缀是动词，与 `add` 并列，且与保留字零冲突。

**为什么 `set-subagent` 用 `-`/`none` 而不是 `default` 表示清空**：`default` 在这个子命令里会读成「设为全局默认模型」，而实际语义是「不设 subagent 覆盖」。`-` 无歧义。

### 4.2 `/model add` 向导

四步 + 一个确认/测试态。每步顶部显示步骤序号与总步数，`Esc` 退回上一步（第 1 步 `Esc` 关闭向导，不写任何东西）。

| 步 | 字段 | 交互 | 校验 |
|---|---|---|---|
| 1 | provider | `↑`/`↓` 在 anthropic / openai 间选，默认预选清单默认条目已有的 provider（空清单默认 openai） | 二选一，无法输错 |
| 2 | api_url | 文本；空 = 该 provider 默认地址（占位符直接显示将要使用的地址） | 非空时必须 `http://` / `https://` 开头（`onboarding::is_valid_api_url`） |
| 3 | model | 文本，模型标识 | 非空；不在保留字表内 |
| 4 | API key | 掩码渲染（每个字符一个 `*`），`Ctrl+R` 切换明文以便核对 | 非空 |
| 5 | 确认 | 显示四项摘要（key 用 `mask_key`）+ 测试结果区域 | Enter 开始测试 |

**不做自定义显示名，显示名 = 模型标识。** 这是刻意的取舍：`ModelSettings` 只有 `provider / model / api_url / api_key` 四项（`onboarding.rs:73`），探测、`.env` 导入、app-server 的 `onboarding/apply` 全都以它为单位。为了让用户在 TUI 里起一个别名而给这个三类调用方共用的结构加字段，代价大于收益；而少了别名，条目名与 `/model <name>` 的参数天然一致，用户不用记两套名字。

**重名不报错，确认页显示最终名字**：确认页写「将保存为 `X-2`」。去重规则与 `append_model` 一致（`X` → `X-2` → `X-3`），用户在测连接之前就看到结果，不必猜。这与首启问答的静默加后缀不同——向导里有空间提前告知。

**保留字必须拒绝**：`default`（`/model default` 是清覆盖）、`add`、`set-default`、`set-subagent`（是 `/model` 的定位参数）。由于显示名 = 模型标识，模型标识取这四个值时的条目**永远无法被选中**，所以在第 3 步就拒绝并说明理由，而不是静默保存一个用户此后点不到的东西。

**空 `api_url` 的两份解析必须同源**：探测与落盘都走 `ModelSettings::with_default_url`（`onboarding.rs:85`）。这是既有约束（`onboarding.rs:157` `with_default_url`），向导不另写一遍。

### 4.3 测试连接：强制、异步、可取消

强制（不可跳过）。与首启问答（`onboarding_prompt.rs:97`）口径一致：没验证过的配置落盘，第一次对话时变成一个难懂的错误，而子 agent 还会继承它。

- Enter 后 `tokio::runtime::Handle::current().spawn(test_connection(&settings))` + `oneshot`，界面**立刻**切到「正在测试…」。
- 每帧 `try_recv()` 轮询，**绝不 `block_on`**：`test_connection` 自带 15s 超时，阻塞主线程就是 15 秒界面冻结。
- 测试中 `Esc`：丢弃 receiver，回第 6 步，**文件一个字节都不写**。
- 失败：停在第 6 步，完整原因显示在框内；`Esc` 可退回第 2 步改地址重试，已填字段不丢。
- 测试成功后才写盘。

TUI 线程里 `Handle::current()` 可用：`app.rs:3142` 已无守卫地这么用（`refresh_process_snapshots` 的 `block_on`）。向导用的是 `spawn` + 轮询，比那处更保守。

### 4.4 写入语义

三个薄原语加在 `yi-agent-runtime/src/models.rs`，紧邻 `update_catalog`（`models.rs:519`），全部在锁内做存在性检查与修改：

```rust
pub enum CatalogEditError { NotFound(String), Io(std::io::Error) }

/// 追加一条并按策略决定是否成为默认，返回最终显示名（可能带 -2 后缀）。
pub enum DefaultPolicy { Always, IfUnset }
pub fn append_model(path: &Path, entry: ModelEntry, policy: DefaultPolicy)
    -> Result<String, CatalogEditError>;

pub fn set_default_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError>;
pub fn set_subagent_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError>;
```

- `append_model` 的 `IfUnset` = 「原本没有 `default_model` 才设为默认，不抢用户已设的」。与 `model_rpc::upsert` 的既有规则一致（`model_rpc.rs:291`），也与「新增第一个条目时不能报未配置」这条产品判断一致。
- 两个策略互不替代：`Always` 服务于「这次新增的目的就是成为默认」（首启问答、导入 `.env`），`IfUnset` 服务于「只是多一条可选」（TUI 向导）。`set_default_model` 是**独立**操作——它不改条目、只改指针，因此既不能复用 `append_model` 的策略，也不该被它取代。
- `import_settings_into_catalog`（`onboarding.rs:152`）改为委托给 `append_model(.., DefaultPolicy::Always)`，**对外行为逐字不变**（它「必有默认」），既有测试是验收门禁。
- 名字存在性检查必须在**锁内**：判完到落盘之间不许有别的写者把它删掉（`model_rpc.rs:339` 同一理由）。

### 4.5 清单可见性（修掉启动快照）

`run_tui` 的 `catalog: ModelCatalog`（`app.rs:215`）改为 `ModelState { catalog: ModelCatalog, path: PathBuf }`，由 `SessionUi` 持有：

- **本地写入成功后** `reload_from_disk()`。这是必须的：否则 `/model add` 成功但列表还是旧的。
- **`/model` 无参列清单时**也重读一次。一次 `read_to_string` 换「桌面刚加的模型立刻能选」。
- 不做后台轮询。

`handle_model_command` / `render_model_list` 保持纯函数、仍收 `&ModelCatalog`，现有 20 处测试调用点不受影响。

### 4.6 加完是否改当前会话

| 情形 | 行为 |
|---|---|
| 写入前 `default_model` 为 `None`（首次配置） | 落盘后同时下发 `DriverControl::SetModel(Some(name))`，当前会话立刻可用 |
| 写入前已有 `default_model` | **不碰当前会话**，回执提示「本会话仍用 Y；要切过去用 `/model X`」 |

理由：「加个模型」不该悄悄改掉正在跑的东西。首次配置时不存在「正在用的东西」，所以那条路径可以直接生效。

### 4.7 `set-default` / `set-subagent` 不改当前会话

只写文件，**不重建 agent**。用户在说「以后默认用它」，不是「现在换掉」。回执明确说明本会话不受影响，并提示 `/model default` 可让本会话跟随新默认——那正是清覆盖那条既有语义的用处。

`set-subagent` 改的是 daemon 侧子 agent 的模型，`build_daemon_worker_factory` 经 `with_catalog_watcher`（`attach.rs:232`）跟随清单变更，改完文件即生效，**不需要重启 daemon**（由 `attach.rs:1384` `the_attached_worker_factory_follows_a_changed_catalog` 保证）。

### 4.8 列表渲染

`render_model_list`（`app.rs:4533`）在现有 `← 当前` 之外补两个标记：

```
模型清单:
  A  provider=anthropic  model=model-a  默认
  B  provider=openai     model=model-b  子 agent  ← 当前
  C  provider=anthropic  model=model-a
子 agent: 跟随全局默认
提示: /model add 新增 · /model set-default · /model set-subagent · /model <name> 切换本会话
```

`默认` / `子 agent` 与 `← 当前` 是**三个正交的维度**：前两个是持久配置，第三个是本会话选择。三者可能落在不同条目上。

## 5. 架构

### 5.1 文件划分

新文件 `crates/yi-agent/src/tui/model_wizard.rs`，两层：

- **纯状态机**（不碰终端、不碰通道）：`ModelWizard { step, values, field, probe }` + `handle_key(key) -> WizardAction` + `collect() -> ModelSettings`。可单测，无需终端。
- **渲染**：`render_model_wizard(f, &wizard, area, theme)`，照 `render_runtime_notice_popup`（`app.rs:2019`）的形状。

挂载点：`PopupStack`（`app.rs:1074`）新增 `model_wizard: Option<ModelWizard>`；按键拦截插在 `handle_key_intercepts`（`app.rs:3094`）里 **runtime popup 之前**；`Event::Paste`（`app.rs:1846`）也路由给它；向导打开期间不调 `sync_popup`。

字段的文本编辑复用 `InputLine::handle_key`（`input.rs:29`），把 `InputAction::Submit` 解释为「下一步」。掩码不改进 `InputLine`：渲染时按显示宽度画 `*`，`buffer` 里存真值。

### 5.2 为什么不是一个大文件

`app.rs` 已 16.5k 行。向导是**自成一体的模态状态机**（输入 → 校验 → 异步探测 → 落盘），与主循环只有三个接触点（打开、按键路由、绘制）。放进 `app.rs` 会让本来只负责路由的文件再多 600 行状态。`runtime_prefs.rs` / `plugins.rs` 已经确立了这个先例。

## 6. 错误与暗角

| 情形 | 行为 |
|---|---|
| 清单文件损坏（非 JSON / 非对象） | `update_catalog` 报 `Io`（`models.rs:663` 拒绝覆盖），向导显示原因，**不静默重建**（重建会扔掉别的条目的密钥） |
| 写盘期间另一进程改了清单 | `update_catalog` 的跨进程文件锁串行化，回调基于锁内重读的清单，不覆盖别人 |
| 探测成功但写盘失败 | 明确报错「连接正常但保存失败：…」，不谎称已保存 |
| `set-default` 传未知名 | `NotFound`，零落盘，回执列出相近名字（若有） |
| 向导期间 agent 正在跑 | 允许；向导只写文件。首次配置那条路径下发的 `SetModel` 与运行中的轮次互不干扰（`DriverControl` 在轮次边界生效） |
| 终端很窄（< 60 列） | 框宽取 `min(area.width - 4, 需要宽度)`，字段折行；不裁掉步骤指示 |
| 旁支（side）视图里敲 `/model add` | 拒绝并留稿：`/model` 已是旁支的**管理命令**（`app.rs:3408` `is_management_command`），向导是管理操作，不该出现在旁支 |

## 7. 测试

每条都要能变红（改回旧行为即失败）。

**`yi-agent-runtime`（`models.rs` / `onboarding.rs`）**

- `append_model_if_unset_does_not_steal_an_existing_default`
- `append_model_always_policy_sets_the_default`
- `append_model_dedupes_display_names`（`X`→`X-2`→`X-3`）
- `set_default_model_rejects_an_unknown_name_without_writing`（断言文件内容与 mtime 均未变）
- `set_subagent_model_none_means_follow_global`
- `append_model_refuses_to_overwrite_a_corrupt_catalog`（文件保持原样）
- `import_settings_into_catalog_still_always_sets_the_default`（委托改造后的门禁：既有断言全绿，并新增一条「已存在默认时仍被覆盖成本次导入的名字」，因为 `onboarding` 的语义就是「这次导入成为默认」）

**`tui::model_wizard`**

- `provider_step_advances_and_going_back_keeps_filled_fields`
- `empty_api_url_resolves_the_same_default_the_probe_uses`
- `api_key_is_masked_and_the_plaintext_never_renders`（按渲染出的字节断言，不含 key 明文）
- `reserved_display_names_are_rejected_with_a_reason`（四个保留字逐个断言）
- `collision_shows_the_name_it_will_be_saved_as`
- `a_failed_probe_writes_nothing_and_shows_the_reason`
- `cancelling_during_the_probe_writes_nothing`
- `success_writes_exactly_one_entry`
- `first_entry_becomes_the_session_model_but_an_existing_default_is_left_alone`

**`tui::app` 集成**

- `model_add_opens_the_wizard_and_never_submits`（不产生 `Submit`，绝不发给模型）
- `wizard_swallows_keys_so_they_do_not_reach_the_input_line`
- `set_subagent_picker_first_row_writes_none`
- `model_list_marks_default_and_subagent_separately_from_the_session_selection`
- `model_list_shows_a_new_entry_after_a_write`（验证 `reload_from_disk`）

## 8. 实施顺序

1. `models.rs` 三个原语 + `import_settings_into_catalog` 委托改造（含既有测试全绿）。
2. `model_wizard.rs` 纯状态机 + 单测（暂不接 UI）。
3. 向导渲染 + `PopupStack` 挂载 + 按键/粘贴路由 + `/model add` 接入。
4. `ModelState` 重读 + `render_model_list` 三个标记。
5. `set-default` / `set-subagent` 选择器与写入。
6. `just ci` 全绿后合并。

## 9. Out of scope（重述，供实现时克制）

编辑条目、删除条目、向导里选 `api_style`/`reasoning_effort`/`context_length`、全屏管理面板、外部改文件的实时跟随、改动 app-server 的 `upsert`、单行命令形式的新增。
