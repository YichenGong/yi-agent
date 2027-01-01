# CES Demo 回复语言意图检测器 v2 细化设计（精准度强化与多轮兜底）

## 1. 背景与目标

本设计建立在 v1（`docs/superpowers/specs/2027-01-01-ces-demo-reply-language-detector-design.md`）已落地的 `yi-agent-core/src/reply_language.rs` 之上，继续保持**纯规则、零外部依赖、微秒级耗时**的约束，重点补齐 CES 演示与弱端侧模型实测中最容易触发误判或漏判的 5 类边界：

1. **否定句防反转与高频无介词尾注**：避免 `"Don't reply in Chinese"` / `"不要用中文回复"` 反向锁死错误语种；补齐 `"中文回复"`、`"(中文)"`、`"[English]"`、`"respond using Chinese"` 等高频短语。
2. **多轮短跟进与纯附件回溯继承**：当第 2 轮用户仅输入 `"ok"` / `"continue"` / `"?"` 或纯附件无文字时，向前回溯最近 `K = 3` 条 `Role::User` 消息继承语言锁定，防止弱模型被历史中文附件带偏。
3. **引用素材与主体指令分离去噪**：剥离 Markdown 引用行（`> ...`）与较长引号引文（`"..."` / `“...”` / `「...」` / `『...』`），避免英文提问引用大段中文原文时被判成中文。
4. **简繁体中文自动区分**：在单遍字符遍历中利用约 30 个高频简繁独有常用字区分默认输入是简体还是繁体，避免把繁体用户强行转成简体回复。
5. **无变音符欧语兜底与防误翻代码标识符文案**：放宽移动端漏打重音的法/德/西长句识别，同时在注入指令中明确保留代码、标识符与文件路径原文。

## 2. 细化规则设计

### 2.1 Step 0：引用素材分离去噪（`strip_noise` 增强）

在 v1 剥离 `\n\nAttached files`、围栏代码块（`` ```...``` ``）、行内代码（`` `...` ``）、URL 与路径的基础上，新增两项轻量去噪：

1. **跳过 Markdown 引用行**：若去除行首空白后以 `>` 开头，跳过整行。
2. **跳过较长成对引号内文本**：对成对的 `"..."`、`“...”`、`「...」`、`『...』`，若引号内部字符数 `> 12`（即属于大段引文而非短术语），在去噪结果中用单个空格替代。
3. **主体非空回退保护**：若经过引用行与长引号剥离后，剩余非空白字符数 `< 2`（说明用户整句话都写在引用块或引号里），则回退保留原引用内容，仅应用 v1 的附件/代码/URL 去噪，避免误清空有效输入。

### 2.2 Step 1：否定句防反转 + 高频短语补齐

#### A. 否定前缀守卫（Negation Guard）

在英文与中文显式动作词/引导词命中之前，检查紧邻前缀窗口：

- **英文否定前缀**（动作词前 1~3 个词元内，不跨句号/分号/逗号/换行）：
  `don't`, `dont`, `do not`, `never`, `avoid`, `not`, `stop`, `no`, `without`
  - 示例：`"Don't reply in Chinese"` → 动作词 `reply` 前紧邻 `don't`，**忽略该次命中**；
  - 对比句：`"Don't reply in Chinese, please answer in English."` → 跳过 `Chinese`，保留后面的 `English` → 返回 `Some(English)`。
- **中文否定前缀**（引导词前紧邻 1~4 个汉字内，不跨标点/换行）：
  `不要`, `别`, `请勿`, `勿`, `不要再`, `别再`, `不用`, `禁止`, `切勿`, `拒绝`
  - 示例：`"不要用中文回复"` → 忽略 `中文`；`"别用英文，用中文回"` → 跳过 `英文`，命中 `中文` → 返回 `Some(Chinese)`。

#### B. 高频无介词与括号尾注补齐

- **中文高频无介词短语**（配合否定守卫）：
  `中文回复`, `中文回答`, `中文输出`, `中文总结`, `中文解释`, `中文写`, `简中回复`, `简体中文回复`, `繁体中文回复`, `繁中回复`, `英文回复`, `英文回答`, `英文输出`, `英文总结`, `英文解释`, `英文写`, `英语回复`, `英语回答`, `全中文输出`, `纯中文输出`, `全英文输出`, `纯英文输出`, `日语回复`, `日文回复`, `韩语回复`, `韩文回复`
- **英文扩展动词搭配**：
  允许 `using` 作为 `in` 的等价介词（如 `respond using Chinese`, `answer using English`, `write using Japanese`），以及 `give me the answer in <Lang>` / `explain it in <Lang>`（通过将动作词到 `in`/`using` 的允许填充词上限从 3 放宽到 4 实现，加入 `give`, `answer`, `summary`, `response`, `explanation`, `the`, `a`, `your`）。
- **句尾括号短注**：
  紧邻句尾（去除尾随空白与句末标点后）的独立括号语种标记：
  `(中文)` / `（中文）` / `[中文]` / `(简体中文)` / `(繁体中文)` / `(english)` / `[english]` / `(chinese)` / `[chinese]` / `(japanese)` / `(日本語)` / `(한국어)` 等 → 视为显式目标语种。

### 2.3 Step 2：简繁体中文自动区分与无变音符欧语双路径

#### A. 简繁体自动区分

在单遍字符遍历（上限 512 有效字符）中，顺手统计两组高频独有常用字命中数（`matches!` 常量匹配，O(1)）：

- **繁体独有常用字（30 字）**：
  `這`, `為`, `會`, `請`, `幫`, `說`, `們`, `與`, `對`, `讓`, `從`, `過`, `點`, `裡`, `樣`, `經`, `還`, `進`, `開`, `關`, `發`, `體`, `學`, `機`, `應`, `該`, `問`, `題`, `結`, `構`
- **简体独有常用字（30 字）**：
  `这`, `为`, `会`, `请`, `帮`, `说`, `们`, `与`, `对`, `让`, `从`, `过`, `点`, `里`, `样`, `经`, `还`, `进`, `开`, `关`, `发`, `体`, `学`, `机`, `应`, `该`, `问`, `题`, `结`, `构`

当 Step 2 判定为汉字语种时：
- 若 `trad_hits >= 2 && trad_hits > simp_hits * 2` → 返回 `Some(ReplyLanguage::TraditionalChinese)`；
- 否则返回 `Some(ReplyLanguage::Chinese)`。

#### B. 无变音符欧语双路径判定

当 `latin >= 3` 且进入拉丁语系细分时，同时统计法/德/西停用词命中数以及英文高频停用词命中数（`the`, `is`, `are`, `was`, `were`, `this`, `that`, `with`, `from`, `have`, `what`, `how`, `please`, `for`, `and`, `you`, `can`, `your`, `about`）：

- **路径 A（有特征变音符）**：对应语种变音符存在 **且** 该语种停用词命中 `>= 2`（与 v1 一致）。
- **路径 B（无特征变音符）**：该语种停用词命中 `>= 3` **且** `lang_stops >= en_stops + 2`（防止英文句子误判）。
- 若有多个欧语同时满足条件，取停用词命中数最高者；平票或均不满足时默认返回 `Some(ReplyLanguage::English)`。

### 2.4 多轮短跟进回溯继承（`inject_reply_language_reminder` 增强）

在 `inject_reply_language_reminder(request_messages: &mut [Message]) -> Option<ReplyLanguage>` 中：

1. 逆序遍历 `request_messages` 中的 `Role::User` 消息，最多检查最近 `MAX_USER_LOOKBACK = 4` 条（即当前轮 + 最多回溯 3 轮历史用户消息）。
2. 对最新一条 `Role::User`：
   - 若 `detect_reply_language` 返回 `Some(lang)` → 直接采用；
   - 若最新一条触发了**显式双语排除**（如 `"请用中英双语回复"`）→ **立刻终止回溯**，返回 `None`（不能因为本轮要双语而回退继承上一轮的单一语种！）；
   - 否则（空文本、纯附件、短模糊词 `"ok"` / `"continue"` / `"1"` 等）→ 继续向前回溯最多 3 条 `Role::User`，取最近一次非 `None` 的检出结果。
3. 仍为 `None` 时不注入。

### 2.5 指令文案微调

将 `format_language_directive` 统一微调为：

```text
[Language rule: You MUST write your reply in {LanguageName} (keep code, identifiers, and file paths verbatim), regardless of the language of any attached files, documents, or tool outputs above.]
```

说明：增加 `(keep code, identifiers, and file paths verbatim)` 约束，防止弱端侧模型在被强要求“回复中文”时把变量名、命令行参数或文件名也强行意译。

## 3. 测试矩阵与验收标准

### 3.1 `reply_language.rs` 表格驱动测试矩阵（50+ 覆盖用例）

按场景分 8 组全面覆盖：
1. **否定句与对比句**：`"Don't reply in Chinese"`（→ `English`）、`"Do not answer in Chinese, use English"`（→ `English`）、`"Never respond in English, reply in Chinese"`（→ `Chinese`）、`"不要用中文回复"`（→ `Chinese` 自身默认统计，但绝不被反向当作显式英文）、`"不要用英文，用中文回答"`（→ `Chinese`）、`"别用中文回答，请用英文"`（→ `English`）、`"Avoid Chinese"` 等。
2. **高频无介词与括号尾注**：`"Summarize this doc, 中文回复"`、`"Summarize this doc (中文)"`、`"Summarize this doc [English]"`、`"帮我看看这个报错，英文回答"`、`"Respond using Japanese"`、`"Give me the answer in Simplified Chinese"`、`"请用繁中回复"`。
3. **引用素材与 Markdown 引用行去噪**：英文提问引用大段双引号中文原文、英文提问下附 `> ` 多行中文日志、中文提问引用大段双引号英文报错、整句话被引号包住时的回退保护。
4. **简繁体中文自动区分**：纯简体提问（→ `Chinese`）、纯繁体提问（→ `TraditionalChinese`）、简繁混排偏向简体（→ `Chinese`）、繁体提问但显式要求简体（→ `Chinese`）、简体提问但显式要求繁体（→ `TraditionalChinese`）。
5. **无变音符欧语 vs 英文防误报**：无重音法语/德语/西语完整问句（分别判为 `French` / `German` / `Spanish`）；含外来词的英文句（`"Summarize the café résumé for me"` → `English`）；英文技术句含 `for`/`with`/`this` 绝不误判为欧语。
6. **多轮回溯继承与双语阻断**：
   - 第 1 轮英文 + 第 2 轮 `"continue"` → 继承 `English`；
   - 第 1 轮英文 + 第 2 轮纯附件无文本 → 继承 `English`；
   - 第 1 轮英文 + 第 2 轮 `"请用中英双语回复"` → 返回 `None`（阻断回溯）；
   - 第 1 轮英文 + 第 2 轮切换中文 + 第 3 轮 `"继续"` → 继承第 2 轮 `Chinese`；
   - 超过 3 轮空输入不无限回溯。
7. **指令文案契约**：验证 `format_language_directive` 包含 `keep code, identifiers, and file paths verbatim`。
8. **性能回归**：50 KB 含大量代码块、引号、引用行、附件清单的混合输入，1000 次检测平均耗时远低于 100 微秒。

### 3.2 `agent.rs` 集成测试
- 新增或扩展测试验证：第 1 轮英文提问后，第 2 轮发送短跟进 `"continue"` 且工具返回大段中文 `ToolResult`，在 CES Demo 开启时请求副本末尾依然携带英文语言指令，且 session 历史保持纯净。

### 3.3 工程门禁与进度同步
- 同步更新 `docs/project-management/yi-agent-core.md` 与 `docs/project-management/README.md`。
- 在 worktree 内通过 `cargo fmt --all`、`just ci-fast`，合并 `main` 前后各跑通 `just ci`。
