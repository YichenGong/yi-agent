# yi-agent

用 Rust 写的 AI 编码助手。终端、桌面 App、浏览器三端一致，用自然语言指挥它读代码、改代码、跑命令，也可以把方案交给项目看板在后台自动开发与串行合入。

- **多端统一** —— 全屏终端 TUI、原生桌面 App（macOS / Windows）、开箱即用的浏览器 Web UI（`yi-agent web`）共用同一份会话与配置
- **项目看板（Kanban）** —— 把「对齐方案」和「后台写代码」拆开：在独立 git worktree 中并行开发、跑测验证，最后串行队列安全合入 `main`
- **轻量可控** —— 单个原生二进制、无运行时依赖；危险操作先审批，内置只读 / 工作区写入 / 完全放行三档沙箱

[English](README.en.md)

---

## 安装

```bash
npm install -g @yi-agent/yi-agent
```

需要 Node.js 14 或更高。包内含 macOS（Intel / Apple Silicon）、Linux（x64）与
Windows（x64）的预编译二进制，装完无需编译。Apple Silicon macOS 与 Windows 上还会通过
`optionalDependencies` / 安装脚本一并安装桌面 App（macOS 复制到 `/Applications`，Windows
静默运行 NSIS / MSI 安装器）。

macOS / Linux 也可以用 Homebrew：

```bash
brew install YichenGong/yi-agent/yi-agent
```

> 国内网络建议显式指定官方源 `--registry=https://registry.npmjs.org`。第三方镜像
> 同步有延迟，缺平台子包时会报 `Platform package ... not installed`。

> 若安装后提示 `command not found: yi-agent`：npm 渠道执行
> `export PATH="$(npm prefix -g)/bin:$PATH"`（并写入 `~/.zshrc` / `~/.bashrc`）；
> Homebrew 渠道执行 `eval "$(brew shellenv)"`，若路径被占用则执行
> `brew link --overwrite yi-agent`。

内网离线 dmg、从源码构建等其它安装方式见
[使用指南](docs/guide.md#其余安装方式)。Windows 从源码构建需要 Visual Studio
Build Tools（MSVC C++ 工具链）、Windows SDK、CMake 与 NASM。

## 快速开始

```bash
cd /path/to/your/project
yi-agent          # 启动交互式 TUI
yi-agent web      # 或在浏览器里打开同款图形界面（内嵌前端，开箱即用）
```

首次运行会引导你填 API 密钥与模型标识，测通后写入 `~/.yi-agent/models.json`。
之后直接用中文说要做什么：

```
> 这个项目的测试怎么跑？先看看 README 和 CI 配置
```

它会自己读文件、找答案，需要执行命令时弹窗问你一次。

## 项目看板（Superpowers Kanban）

和 AI 协作最耗人的不是写代码，而是在「对齐需求」与「盯着实现」之间反复切换。**项目看板**把这两件事拆成前后两段流水线：

- **前台对齐（你参与）**：和 AI 头脑风暴、确认设计稿（spec）与实施计划（plan），说完一句「加到看板」即可抽身去做下一个需求。
- **后台推进（看板自动跑）**：每张卡在独立的 `git worktree` 中编码、跑测试、自我验证，主分支始终干净；多张卡并行推进、互不污染。
- **串行合入（安全把关）**：实现与验证完成后，卡片停在「待处理」等你点「合并」；本项目内的合并队列一次只合一张，由该卡自己的开发会话执行，遇到解不了的冲突停下来问你。

### 看板核心能力

- **项目级即插即用**：默认随 yi-agent 提供（非实验开关）。桌面端右键项目选择「添加看板」启用，移除看板不删数据；同时支持桌面端、手机端竖屏看板与终端 TUI（`/kanban`、`Ctrl+P` 看板页）。
- **四列自动流转**：`排队中` → `进行中` → `待处理` → `已完成`。只有「待处理」列需要你介入（决策歧义或点击合并）。
- **预排队与卡片依赖**：
  - 需求未细化时说「先记着」即可创建**预排队卡**占位，不占并发槽；补齐 spec/plan 后一键提升为正式卡，卡号不变。
  - 支持声明**前置依赖**（`depends_on`）：前置卡未全部 `Done` 前自动跳过并先跑后续就绪卡片，不堵死队列；桌面详情抽屉与 TUI 均可见依赖链。
- **并发与合并队列控制**：可在「设置 → 看板」调整并发上限与时段并发窗口，空闲会话自动释放并发槽位；合并队列支持查看排队位次与随时「取消排队」。
- **内置新手引导与一键装 Superpowers**：首次打开看板自动弹出三步引导，自动检测 [superpowers](https://github.com/obra/superpowers) 技能集，未装时可点「一键安装 Superpowers」。
- **完整 CLI（已并入主二进制）**：`yi-agent kanban <verb>` 支持 `add`、`add-prequeued`、`promote`、`deps`、`merge-request`、`merge-cancel`、`list`、`on`、`off` 等全套操作。

完整四列状态说明、合并队列规则与异常处理见 [项目看板使用指南](docs/kanban-guide.md)。

## 核心功能

### Agent 与工具

- **代码读写与命令执行** —— 读文件、精确替换、全仓搜索、跑 Shell；长任务自动转后台托管，随时查看输出或终止
- **文档与表格直读（`read_document`）** —— 原生读取 PDF（按页）、DOCX（保留标题与表格）、HTML、纯文本以及电子表格（`.xlsx` / `.xls` / `.xlsm` / `.xlsb` / `.ods`），支持图片与文档拖拽附件
- **多角色子 agent** —— 派出去并行干活、实时看轨迹，支持按角色（`explore` / `plan` / `coding` / `review` / `chore`）分别指定不同模型
- **旁问（`/side`）** —— 基于当前对话快照临时插话追问，退出即销毁，不污染主会话上下文
- **联网、MCP 与 Skills** —— 内置 WebFetch / WebSearch；自然语言一句话接入或启停 MCP server（`stdio` / `http`）；支持用户级与项目级 Skills
- **自动压缩与上下文控制** —— 长会话自动压缩不中断，支持按模型配置上下文长度与全局压缩软上限

### 桌面 App、Web UI 与体验

- **原生桌面 App（macOS / Windows）与浏览器 Web UI（`yi-agent web`）** —— 同一套界面，单二进制内嵌前端，支持一次性配对码自动登录与侧栏自动更新
- **特色交互能力**（可在「设置 → 特色功能」按需开启）：
  - **实时演播台（Live Stage）**：实时预览应用与代码改动
  - **推理速度可视化**：Prefill / Decode 吞吐与瀑布流实时展示
  - **macOS 灵动岛**：贴合刘海实时显示会话状态与审批提醒
- **富文本与远程访问** —— Markdown 与 LaTeX 数学公式渲染、深/浅主题、快捷键；支持经 WebSocket / 自建 WSS 中继的多端远程访问（iOS 远程连接与扫码配对目前为实验性）

## 配合 superpowers 使用（推荐）

[superpowers](https://github.com/obra/superpowers) 是一套把工程流程写成 skill 的
开源库：先头脑风暴确认需求，再写 spec 和 plan，然后 TDD 实现，最后代码评审与验证。
yi-agent 能直接加载它，也是**项目看板**的上游工作流。

桌面端打开看板时可直接点击 **「一键安装 Superpowers」**；也可以在终端手动安装到
用户级目录（`~/.yi-agent/skills/`）：

```bash
git clone --depth 1 https://github.com/obra/superpowers.git /tmp/superpowers
mkdir -p ~/.yi-agent/skills
cp -r /tmp/superpowers/skills/* ~/.yi-agent/skills/
```

下一轮对话就能看到这些 skill，不用重启：`brainstorming`、`writing-plans`、
`executing-plans`、`test-driven-development`、`systematic-debugging`、
`requesting-code-review`、`using-git-worktrees`、`verification-before-completion`
等 15 个。

之后不用记命令，直接说需求，它多半会先走 brainstorming；也可以明确点名：

```
> 用 brainstorming 帮我把这个想法理清楚
> 用 systematic-debugging 查一下这个测试为什么挂
```

想只在某个项目里用，把 skill 放进 `<项目>/.yi-agent/skills/`。

## 更多

细节都收在 [使用指南](docs/guide.md)：非交互模式、浏览器 Web UI、远程连接、配置项与路径、
MCP 手写配置、桌面 App。看板详解见 [项目看板使用指南](docs/kanban-guide.md)，模块进度见
[docs/project-management/](docs/project-management/README.md)，开发规范见
[CLAUDE.md](CLAUDE.md)。

## 许可证

[MIT + NO CLAUDE License (MITNC-1.0)](LICENSE)（`LicenseRef-MITNC-1.0`，源码可用许可证：面向除 Anthropic 及其关联方以外的所有人采用 MIT 式宽松授权，详见 [LICENSE](LICENSE)）。
