# CES Demo 回复语言意图规则检测器与尾随注入设计

## 1. 背景与目标

在 CES Demo 开关开启时，运行端连接的是能力相对较弱的端侧模型。在实际演示中，当用户用英文提问但附带了大篇幅中文文档/截图（经 `read_document` 等工具输出数千字中文）时，端侧模型极易受近因偏置（recency bias）影响，无视系统提示词中的通用语言原则，转而使用中文回复；反之亦然。此外，用户也可能使用 A 语言输入，但明确要求使用 B 语言回复（例如英文提问但要求用中文回答）。

本次设计的目标是：

1. **仅在 CES Demo 开启时生效**（复用 `effective.is_ces_demo_mode_active()`），关闭时零开销、零行为变更。
2. 在 `yi-agent-core` 内实现一个**纯规则、零外部依赖、微秒级**的回复语言意图检测器：优先识别显式跨语言回复意图，无显式意图时按输入文本统计默认语言；重点覆盖中文与英文，适当覆盖日、韩、法、德、西、俄、阿等常见语种。
3. 将检测出的目标语言以**尾随临时注入（Tail-Anchored Ephemeral Reminder）**方式追加到发往模型的 `request_messages` 请求副本最末尾（无论是首跳 `Role::User` 还是工具返回后的 `Role::Tool`），在不污染会话历史、不破坏前缀 KV Cache 的前提下，为弱端侧模型提供最强近因兜底。

## 2. 非目标

- 不引入任何 ML/NLP 模型或外部第三方 crate（`yi-agent-core/Cargo.toml` 零新增依赖）。
- 不修改 `state.messages`、落盘的 `.jsonl` transcript、桌面端消息气泡或 `prompt_with_attachments` 的附件清单格式。
- 不修改 `DEFAULT_SYSTEM_PROMPT` 或 `CES_DEMO_SYSTEM_PROMPT` 的静态前缀内容（保持 KV Cache 稳定）。
- 不处理需要同时输出多种语言的复杂排版需求（例如“中英双语对照”不强行锁定单一语种）。

## 3. 架构与数据流

```text
用户本轮输入 (Role::User)
  │
  ▼  [仅当 effective.is_ces_demo_mode_active() == true]
agent.rs :: prepare_and_send()
  │  在克隆出的 request_messages 副本上执行（位于 evict_stale_tool_images 同层）
  ▼
reply_language::inject_reply_language_reminder(&mut request_messages)
  ├─ 1. 从 request_messages 逆序查找最近一条 Role::User 消息，提取纯文本
  ├─ 2. detect_reply_language(user_text) -> Option<ReplyLanguage>
  │      ├─ Step 0: 去噪（剥离 Attached files 清单、代码块、URL/路径）+ 窗口截断
  │      ├─ Step 1: 显式回复语言意图匹配（高优先级，冲突取最后命中）
  │      └─ Step 2: 默认输入语言 Unicode 脚本统计（中英混排专项策略 + 欧语轻量覆盖）
  └─ 3. 若命中 Some(lang)：
         将固定 1 行指令尾随追加到 request_messages.last_mut()：
         - 末条为 Role::User -> 追加到该消息末尾文本块
         - 末条为 Role::Tool -> 追加到最后一条 ToolResult 的末尾文本块
```

## 4. 模块与接口设计

新增内部模块 `yi-agent-rs/crates/yi-agent-core/src/reply_language.rs`（在 `lib.rs` 中声明 `pub(crate) mod reply_language;`）。

### 4.1 语种枚举与指令查表

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyLanguage {
    Chinese,
    TraditionalChinese,
    English,
    Japanese,
    Korean,
    French,
    German,
    Spanish,
    Russian,
    Arabic,
}
```

指令生成采用静态查表（零堆分配）：

```rust
pub(crate) fn format_language_directive(lang: ReplyLanguage) -> &'static str
```

固定模板（极简、祈使语气、显式排除附件与工具输出干扰）：

- `English`:
  `[Language rule: You MUST reply in English only, regardless of the language of any attached files, documents, or tool outputs above.]`
- `Chinese`:
  `[Language rule: You MUST reply in Simplified Chinese only, regardless of the language of any attached files, documents, or tool outputs above.]`
- `TraditionalChinese`:
  `[Language rule: You MUST reply in Traditional Chinese only, regardless of the language of any attached files, documents, or tool outputs above.]`
- 其余语种按同一句式分别填入 `Japanese`、`Korean`、`French`、`German`、`Spanish`、`Russian`、`Arabic`。

### 4.2 核心函数

- `pub(crate) fn detect_reply_language(input: &str) -> Option<ReplyLanguage>`
  纯函数，输入用户原始文本，返回检测到的目标回复语言；无法可靠判定时返回 `None`。
- `pub(crate) fn inject_reply_language_reminder(request_messages: &mut [Message]) -> Option<ReplyLanguage>`
  从 `request_messages` 逆序定位最近一条 `Role::User` 消息并拼接其所有 `ContentBlock::Text`，调用 `detect_reply_language`。若返回 `Some(lang)`，将指令尾随写入 `request_messages.last_mut()`：
  - 若末条消息为 `Role::User`：在最后一个 `ContentBlock::Text` 末尾追加 `\n\n{directive}`；若无文本块（如纯图片输入但理论上不会命中文本检测），追加新的 `ContentBlock::Text(directive.to_string())`。
  - 若末条消息为 `Role::Tool`：在 `content` 中最后一个 `ContentBlock::ToolResult { content: inner, .. }` 内的最后一个 `ContentBlock::Text` 末尾追加 `\n\n{directive}`；若该 `ToolResult` 内无文本块（如纯图片截图返回），向 `inner` 追加 `ContentBlock::Text(directive.to_string())`。
  - 若末条消息为其他角色（`Assistant` / `System`）：防御性不修改，返回 `None`。

## 5. 两级极速规则检测算法

全部使用 Rust 标准库字符/字节扫描实现，无正则引擎开销、无外部依赖。

### 5.1 Step 0：去噪与时间复杂度封顶

1. **剥离附件清单后缀**：若文本包含 `\n\nAttached files`（`prompt_with_attachments` 的确定性边界），直接截断其后的全部内容。
2. **剔除代码与非自然语言噪声**：单遍扫描跳过围栏代码块（`` ```...``` ``）与行内代码（`` `...` ``），并跳过以 `http://`、`https://` 开头的 URL token 以及包含 `/` 或 `\` 且含 `.` 的文件路径 token。
3. **长度封顶（严格 O(1) 上限）**：
   - 显式意图扫描窗口：若去噪后文本 <= 1024 字节则全量扫描；否则按 UTF-8 字符边界安全截取首 512 字节与尾 512 字节分别扫描（覆盖“开头交代要求”与“结尾补充要求”两类常见位置）。
   - 默认语言统计上限：最多统计前 512 个有效字母/文字字符。
   - 即使输入数万字粘贴内容，总耗时也严格控制在 **10 微秒以内**。

### 5.2 Step 1：显式回复语言意图匹配（最高优先级）

先检查双语排除：若文本显式要求双语（如 `bilingual`、`in both english and chinese`、`中英双语`、`双语回复`），直接返回 `None`（不强行锁死单一语言）。

随后分别运行英文、中文、其他语种显式规则，记录每次命中的 `(byte_offset, ReplyLanguage)`，若有多处命中，取 **最大 `byte_offset`（最后出现）** 的结果。

#### A. 英文显式规则（基于 ASCII 小写化词元扫描）

支持的语言别名映射（完整词边界匹配）：
- `simplified chinese` / `chinese` / `mandarin` / `cn`（仅搭配强引导词）→ `Chinese`
- `traditional chinese` / `cantonese` → `TraditionalChinese`
- `english` → `English`
- `japanese` → `Japanese`
- `korean` → `Korean`
- `french` → `French`
- `german` → `German`
- `spanish` → `Spanish`
- `russian` → `Russian`
- `arabic` → `Arabic`

触发模式（要求词边界匹配，避免子串误伤）：
1. **回复动作动词 + `in <Lang>`**：动作词为 `reply`、`respond`、`answer`、`write`、`output`、`explain`、`summarize`、`speak`、`talk`、`communicate`、`chat`，允许中间间隔最多 3 个常见虚词/宾语词（如 `to`、`me`、`back`、`this`、`it`、`everything`、`only`、`purely`、`strictly`、`please`），后接 `in <Lang>`（对 `speak`/`use`/`switch to` 也允许直接接 `<Lang>`，如 `speak chinese`、`switch to english`、`use chinese`）。
   - 对 `use <Lang>` 增加防误报限制：其后必须紧邻句尾、标点或回复动作词（如 `use chinese please`、`use english to reply`），避免误判 `use chinese font`。
2. **翻译目标引导**：`translate` / `convert` 后间隔若干词出现 `into <Lang>` 或 `to <Lang>`（限制跨度 <= 6 个词，且不跨句号/分号/换行）。
3. **独立短指令**：位于句首、句尾或标点（`,`、`.`、`;`、`!`、`?`、`(`、`)`）边界处的 `in <Lang>`（仅在句首/句尾独立子句且子句长度 <= 4 词时生效）、`<Lang> please`、`<Lang> only`。

防误报示例（不得命中）：
- `"Summarize this Chinese PDF"`（`Chinese` 修饰 `PDF`，无 `in Chinese` 动作结构）
- `"What does this Japanese word mean?"`
- `"Read the English manual and check config"`

#### B. 中文显式规则（UTF-8 原文扫描）

语言别名映射：
- `简体中文` / `简中` / `中文` / `汉语` / `国语` / `普通话` → `Chinese`
- `繁体中文` / `繁中` / `正体中文` → `TraditionalChinese`
- `英文` / `英语` / `english`（大小写不敏感）→ `English`
- `日文` / `日语` → `Japanese`
- `韩文` / `韩语` → `Korean`
- `法文` / `法语` → `French`
- `德文` / `德语` → `German`
- `西班牙文` / `西班牙语` / `西语` → `Spanish`
- `俄文` / `俄语` → `Russian`
- `阿拉伯文` / `阿拉伯语` → `Arabic`

触发模式：
1. **强引导前缀 + 语言名**：`(用|使用|换成|切换成|切换为|改成|改为|翻译成|译成|转为)` + `<语言名>`（例如“用中文回复”、“帮我翻译成英文”、“请切换成日语”）。
   - 防误报：若语言名后紧跟明显非回复名词（如 `字体`、`格式`、`编码`、`文件名`、`输入法`、`版本`、`文档`、`资料`、`报`），则忽略该次命中。
2. **弱引导前缀 `以` + 语言名 + 回复动词**：`以<语言名>(来)?(回复|回答|写|输出|总结|解释|说明|作答|呈现)`。
3. **高频紧凑口语**：`说中文`、`回中文`、`全中文`、`纯中文`、`说英文`、`回英文`、`全英文`、`纯英文`、`说英语`、`回英语`、`说日语`、`回日语`、`说韩语`、`回韩语`。

#### C. 其他语种显式规则（轻量覆盖）

- **日语**：`日本語で` / `英語で` / `中国語で`（后接 `答えて` / `返信` / `回答` / `書いて` / `説明` / `お願い` 或位于句尾/标点前）。
- **韩语**：`한국어로` / `영어로` / `중국어로`（后接 `답변` / `대답` / `작성` / `설명` / `해줘` / `부탁` 或位于句尾/标点前）。
- **法/德/西/俄**：`en français` / `auf deutsch` / `en español` / `на русском`（搭配对应动词 `réponds`/`écris`/`antworte`/`schreib`/`responde`/`escribe`/`ответь`/`напиши` 或位于句尾/标点边界）。

### 5.3 Step 2：默认输入语言统计（回退路径）

当 Step 1 未命中显式意图时，单遍遍历去噪后的有效字符（最多 512 个），统计：

- `kana`：平假名 `U+3040..=U+309F`、片假名 `U+30A0..=U+30FF`
- `hangul`：谚文 `U+AC00..=U+D7AF`、`U+1100..=U+11FF`、`U+3130..=U+318F`
- `han`：汉字 `U+4E00..=U+9FFF`、`U+3400..=U+4DBF`
- `cyrillic`：西里尔字母 `U+0400..=U+04FF`
- `arabic`：阿拉伯字母 `U+0600..=U+06FF`
- `latin`：ASCII 字母 `a-zA-Z` 与拉丁扩展字母 `U+00C0..=U+024F`

判定规则（按顺序）：

1. **日语**：`kana >= 2` 且 `kana * 10 >= (kana + han)`（或 `kana >= 1 && han == 0 && latin == 0`）→ `Some(Japanese)`。
2. **韩语**：`hangul >= 2` 且 `hangul >= han` → `Some(Korean)`。
3. **中文（含中英混排专项策略）**：`han >= 4`，或 `han >= 2 && han * 100 >= (han + latin) * 15` → `Some(Chinese)`。
   - 说明：中文技术提问常夹杂大量英文变量名/错误码，单单词字母数远高于汉字数，因此给予汉字 15% 占比阈值即可稳定判为中文。
4. **俄语 / 阿拉伯语**：`cyrillic >= 3 && cyrillic > latin` → `Some(Russian)`；`arabic >= 3 && arabic > latin` → `Some(Arabic)`。
5. **拉丁字母系（英文为主 + 欧语轻量覆盖）**：当 `latin >= 3` 时：
   - 仅当文本包含对应语种特征变音符（法语 `çœéèêëàùâîôû`、德语 `ßäöü`、西语 `ñ¿¡áíóú`）**且**按词边界命中至少 2 个该语种高频停用词时，取停用词命中数最高者：
     - 法语停用词：`le`, `la`, `les`, `des`, `une`, `est`, `avec`, `pour`, `dans`, `que`, `qui`, `pas`, `vous`, `bonjour`, `merci`
     - 德语停用词：`der`, `die`, `das`, `und`, `ist`, `nicht`, `mit`, `für`, `ein`, `eine`, `auf`, `den`, `dem`, `bitte`, `wie`
     - 西语停用词：`el`, `la`, `los`, `las`, `una`, `que`, `por`, `para`, `con`, `del`, `pero`, `como`, `hola`, `gracias`, `este`
   - 否则默认返回 `Some(English)`。
6. **低信息量兜底**：若以上均未达阈值（如空文本、纯数字、纯符号、极短模糊词 `"ok"` / `"hi"` / 单汉字），返回 `None`，不强行注入。

## 6. `agent.rs` 接入位置

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 `prepare_and_send` 内，紧跟现有 `if effective.is_ces_demo_mode_active()` 块（`evict_stale_tool_images` 之后）：

```rust
if effective.is_ces_demo_mode_active() {
    let stale_evicted = crate::image_projection::evict_stale_tool_images(&mut request_messages);
    if stale_evicted > 0 {
        tracing::info!(
            stale_evicted,
            turn,
            "evicted stale tool screenshots after file mutation"
        );
    }
    if let Some(reply_lang) =
        crate::reply_language::inject_reply_language_reminder(&mut request_messages)
    {
        tracing::debug!(
            ?reply_lang,
            turn,
            "injected CES Demo reply language reminder"
        );
    }
}
```

设计特性：
- 仅作用于克隆出的 `request_messages`，`state.messages` 与持久化 `.jsonl` 保持逐字节不变。
- `system` prompt 与历史轮次消息保持逐字节不变，完整保留本地端侧模型的前缀 KV Cache。
- 在同一用户轮次的多次工具调用循环中，每一跳都能稳定将语言指令锚定在模型生成前最后一条消息的末尾。

## 7. 验收标准与测试计划

### 7.1 `reply_language.rs` 单元测试
- **基础语种**：纯中文、纯英文、中英混排技术提问（如 `"帮我看下 AgentConfig 里 ces_demo_mode_gate 为什么没生效"` → `Chinese`）。
- **显式跨语言意图**：
  - 英文提问要求中文回复（`"Summarize this report and reply in Chinese."`、`"Chinese please"`、`"Translate this into Simplified Chinese"`）。
  - 中文提问要求英文/繁体/日/韩/法/德/西/俄/阿回复（`"帮我总结一下，用英文回答"`、`"请用繁体中文回复"`、`"用日语写"`）。
  - 同一句出现多处显式语言指令时取后者（`"Earlier I wrote in English, now please reply in Chinese."` → `Chinese`）。
- **其他语种默认检测**：日语（含汉字+假名）、韩语、法语、德语、西班牙语、俄语、阿拉伯语。
- **防误报负例**：
  - `"Summarize this Chinese PDF"` → `English`
  - `"请帮我看看这份英文文档\n\nAttached files (stored in the workspace; use read_document...)"` → `Chinese`
  - 含大段英文代码块的中文提问 → `Chinese`
  - 双语要求（`"请用中英双语回复"` / `"Reply in both English and Chinese"`）→ `None`
  - 空文本 / 纯数字 / `"ok"` → `None`
- **尾随注入行为**：
  - 末条为 `Role::User` 时追加到用户消息末尾。
  - 末条为 `Role::Tool`（含大段中文 `ToolResult`）且最近 `Role::User` 为英文时，将英文语言规则追加到最后一条 `ToolResult` 末尾。
- **性能验证**：构造 50 KB 混合长文本循环检测 1000 次，验证平均单次耗时远低于 100 微秒（防意外 O(N^2) 退化）。

### 7.2 `agent.rs` 集成测试
- `ces_demo_gate_injects_reply_language_reminder_only_when_enabled`：
  - 关闭 `ces_demo_mode_gate` 时，发送给 `ScriptedProvider` 的请求不包含 `[Language rule:`。
  - 开启 `ces_demo_mode_gate` 时：
    1. 首跳请求末尾（`Role::User`）包含英文指令；
    2. 工具调用返回大段中文 `ToolResult` 后的第二跳请求末尾（`Role::Tool`）同样包含英文指令；
    3. `agent.session().messages()` 完整保持原始文本，不含任何注入的 `[Language rule:`。

### 7.3 工程门禁与进度同步
- 同步更新 `docs/project-management/yi-agent-core.md` 与 `docs/project-management/README.md` 计数。
- 在 worktree 内跑通 `cargo fmt --all` 与 `just ci-fast`；合并到 `main` 前后各执行一次 `just ci` 全绿。
