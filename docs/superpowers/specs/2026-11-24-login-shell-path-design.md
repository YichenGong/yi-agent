# 桌面 sidecar 继承登录 shell 的 PATH

日期：2026-11-24
状态：已实施

## 问题

从 Finder / Dock 启动的桌面 App 由 launchd 拉起，环境变量是一个固定极简集合，
`PATH` 只有 `/usr/bin:/bin:/usr/sbin:/sbin`。

用户终端里那份完整 `PATH` 来自登录 shell 的启动脚本：

- `/etc/zprofile` 调 `/usr/libexec/path_helper`，把 `/etc/paths` 的目录拼进来
- `~/.zprofile` 里的 `brew shellenv` 加进 `/opt/homebrew/bin`
- `~/.zshrc` 里再追加 conda / pyenv / PHP / 各工具自己的 bin

图形应用启动时一行都不执行。于是代理继承到极简 `PATH`，跑构建和前端命令时
`command not found`，而用户自己在终端里敲同样的命令完全正常。

实测（本机 2026-11-24）：

| 命令 | 桌面侧车 | 用户终端 |
|---|---|---|
| `rg` | 找不到 | 找不到 |
| `node` | 找不到 | `/opt/homebrew/bin/node` |
| `npm` | 找不到 | `/opt/homebrew/bin/npm` |
| `cargo` | 找不到 | `~/.local/bin/cargo` |
| `brew` | 找不到 | `/opt/homebrew/bin/brew` |
| `git` | `/usr/bin/git` | `/usr/local/bin/git` |

`git` 那一行是最隐蔽的：它不报错，只是跑的是另一个版本。

## 方案

spawn 本地 sidecar 之前，向登录 shell 问一次 `PATH`，只取这一个变量注入子进程。

```
$SHELL -l -c 'printf "__YI_AGENT_PATH_BEGIN__%s__YI_AGENT_PATH_END__" "$PATH"'
```

- `-l` 是唯一的着力点：只有登录 shell 才会读 `~/.zprofile` 里的 `brew shellenv`。
- 只读 `PATH`，不导入其他环境变量，不改 App 自身的环境。
- 只作用于本地槽位，远端槽位（ssh / relay）不动。

## 三条边界

### 一、不把整段输出当 PATH

登录脚本会往 stdout 打欢迎语、版本提示、插件加载信息。用哨兵把值夹住再切出，
标记缺失 / 空串 / 纯空白一律返回 `None`，退回继承值。

不这么做有两个失败方向：把欢迎语塞进 `PATH`（查找全乱），或注入空 `PATH`
（子进程连 `/bin/ls` 都找不到，比现在更糟）。

### 二、超时即杀，退回原值

登录脚本里可能有拖着不返回的东西（网络挂载、慢速插件）。1.5 秒未返回就杀掉
探测进程并继承原 `PATH`。把 App 启动拖住比拿不到完整 `PATH` 更糟。

### 三、顺序以登录 shell 为准

登录 shell 给的顺序是用户配置的意图，原样保留在最前。继承 `PATH` 里多出来的
条目（从终端启动 App 时临时加的目录）去重后补在后面，这样从终端启动不会比从
Finder 启动少东西。

## 不做的事

- 不硬编码目录清单（`/opt/homebrew/bin` 等）：只能覆盖已知情况，用户以后在
  zshrc 里新加的目录它不会知道。
- 不在设置里暴露可配置 `PATH`：本次先解决主要缺口，配置项是后续可选增量。
- 不改 CLI 或 TUI：它们从终端启动，本来就继承完整 `PATH`。

## 已知边界

登录 shell 不等于交互式终端，不保证读到只写在 `.zshrc` 里的路径。本机实测
主要缺口（Homebrew、`~/.local/bin`、conda）都在 `.zprofile` 里，已经解决。

## 验证

单元测试 12 个（10 个探测逻辑 + 2 个注入决策），全套 lib 317 passed。

三处关键逻辑各做过变异验证，回退即红：

- 去掉超时里的 kill → 该例 30.19s 后失败
- 去掉空值判空 → 2 例失败
- 去掉去重 → 2 例失败

端到端：用 `env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin` 启动真实 `desktop`
二进制（隔离 `YI_AGENT_HOME`），desktop 进程 `PATH` 仍是 4 条，它拉起的
sidecar `PATH` 已是登录 shell 的完整 18 条。
