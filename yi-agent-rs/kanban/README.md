# Superpowers Kanban 插件

完整安装步骤（含每步的预期输出与卸载）见 [INSTALL.md](INSTALL.md)。

## 安装
插件随 `yi-agent` 一起提供：CLI 是主程序的子命令 `yi-agent kanban`，skill 由
`yi-agent-skills` 内置并在启动时释放，没有单独的二进制要拷。首次启用只需一次
`plugin/install`：
1. 宿主（app-server）按同一份定义在进程内组装清单，写进
   `<项目>/.yi-agent/supervisors/superpowers-kanban.json`（`command` 是 `yi-agent`
   的绝对路径，`args` 以 `["kanban", "run", …]` 开头）。它**不**去 shell 调
   `yi-agent kanban manifest`；`manifest` 是给人核对用的自述出口。
2. 在 `<项目>/.yi-agent/preferences.json` 写入 `{"superpowers_kanban": true}`
   （或在 TUI/桌面里打开开关）。

本目录的 `supervisors/superpowers-kanban.json` 降级为**参考文档**：它与
`yi-agent kanban manifest` 的输出逐字一致（`command` 例外），这一对由
`yi-agent-kanban-runner` 里的回归锁钉住。宿主进程内组装的那份（app-server 的
`kanban_rpc::manifest_json`）由它自己的测试钉住 `args` 以 `["kanban", "run", …]`
开头；三份之间**没有**交叉比对，改动字段时要同时改这三处。

## 运行前提
daemon 常驻（`yi-agent daemon start`）。daemon 会按清单与开关拉起 `yi-agent kanban run`
并守护它。

## 卸载
删除 `supervisors/superpowers-kanban.json`（daemon 随即停掉该进程），再删除本目录。
正在 daemon 中运行的会话会照常跑完，不影响主程序。

## 配置
`superpowers-kanban.toml` 放在 `<项目>/.yi-agent/superpowers-kanban/superpowers-kanban.toml`
（示例见本目录）。旧名 `kanban.toml` 仍会被读取（迁移期兼容），但**只读不改**。

并发与时间设置也可在桌面「设置 → 插件 → superpowers-kanban」里改：默认并发上限、
时段窗口（星期/起止/上限）、推进间隔秒数。保存即写入同一个
`superpowers-kanban.toml`；推进间隔下一个 tick 生效，无需重启插件。

## 加入看板
三种入口，写的是同一个投递目录：

- 命令行：`yi-agent kanban add <spec> <plan>`（可选 `--state-dir <dir>`）
- 命令行：`yi-agent kanban add-prequeued <title>`（需求已定、spec/plan 还没写时先记一张）
- 命令行：`yi-agent kanban add-merge <source> [--base <ref>]`（可选 `--state-dir <dir>`）
- 桌面端：看板面板的入队动作（含最左 `PRE-QUEUED` 列的标题输入）

`add` 会先校验两份文件存在且互不相同，失败立刻以非零退出码报错。
投递写进 `<项目>/.yi-agent/superpowers-kanban/inbox/`，插件每 tick 消费并入队。

`add-merge` 投递一张合并卡：把 `source` 分支合进 `base`（缺省取
`origin/HEAD` 指向的默认分支）。它会先确认 `source` 分支真实存在，否则立刻报错
而不投递。

### 预排队（pre-queued）

需求已决定要做、但 spec/plan 还没写时，先记一张预排队卡持续追踪：

```
yi-agent kanban add-prequeued "需求标题"
```

它出现在看板最左的 `PRE-QUEUED` 列（桌面端侧栏摘要记为「N 预排队」），不占并发槽、
不会被起会话。设计写完、两份文件落盘后提升为正式排队卡：

```
yi-agent kanban promote <card-id> <spec> <plan> [--title <新标题>]
```

卡片的 id 在创建时由标题派生并定死（非 ASCII 标题回退为 `prequeued-<时间戳>`），
提升**不重算 id**、会重排到队尾，因此从预排队到 done 始终是同一张卡。`promote` 需在
插件下一次 tick 消费掉预排队卡之后再执行（此时卡已在 `board.json` 上）；同一 tick 内
紧跟着提升会报 `unknown card`。

预排队卡会记下**提出它的讨论会话**：在会话里经 bash 调 `yi-agent kanban
add-prequeued "<标题>"` 时，宿主已把当前会话 id 注入环境变量 `YI_AGENT_THREAD_ID`，
插件读它并随卡保存；桌面端看板面板则直接带上当前会话。桌面卡片上的会话链接在卡片
被提升/开跑前指向那次讨论，跑起来后自动切到执行会话。拿不到会话（会话外手动调用、
TUI 本地会话）时该字段为空，**不阻断**投递。

```
yi-agent kanban add-merge kanban/2026-10-03-a-feature
yi-agent kanban add-merge kanban/2026-10-03-a-feature --base develop
```

## 命令行
`yi-agent kanban <run|add|add-prequeued|promote|add-merge|merge-request|merge-finish|merge-cancel|done|state|archive|purge|list|on|off|workdir|manifest>`——`run` 是 daemon 守护的推进循环，
其余是一次性查询/写入。`workdir` 报告状态目录对应的项目根；`manifest` 把监督清单打到
stdout（供人工核对与手工安装，不写盘——宿主 `plugin/install` **不**读它，
而是按同一份定义在进程内组装，见上面「安装」）。

`run` 每 tick 除消费看板投递外，还会推进一张待合并卡（本项目同一时刻只有一张）。
**合并不是新开一个会话去做**：daemon 排到那张卡后，会把合并这一轮送回**这张卡自己的
开发会话**（`thread_id` 不变、开发 worktree 不变）。会话还在内存里就直接追加一轮；
进程重启过就按原 `thread_id` 与开发 worktree 的持久历史**冷恢复**。恢复不了（开发树
被删、日志损坏、锁被别的进程占着）时卡片转 `needs_you` 并附原因，**不会**换成另一个
会话继续合并。

合并轮自己声明结果：成功 `state <card-id> done`，冲突解决不了 `state <card-id> needs_you`。
名额由 daemon 释放——要等到这一轮的结果已回报、且那个会话在**之后**的一拍被观测为空闲。

`merge-cancel <card-id>` 只对 `merge_queued` 的卡成立，把它退回 `awaiting_merge` 并离开
队列；已经开跑的合并不能取消。`state <card-id> <state> [--detail <text>]` 是模型的声明
通路，会话里也可用 `--self`（卡号取自 `SUPERPOWERS_KANBAN_CARD`）；合并轮的提示词给出的
是显式卡号加绝对 `--state-dir`，不依赖 `--self`。

`list` 还会在末尾打印未结算的合并安全记录（`merge attempt <action-id> phase <phase> for
<card-id>`），离线恢复要用的就是这里的 action id；记录损坏时打印
`merge attempt UNREADABLE: …` 而不是当成没有记录。

`done <card-id>` 把一张 `awaiting_merge` 的卡结算为 `done`（人工合并后的登记通路，会核对
推导出的 `kanban/<slug>` 分支是否已并入默认分支并如实打印 `verified` / `branch-missing` /
`not-merged`，但不据此阻断）；`archive <card-id>|--all-terminal` 归档（隐藏但保留）；
`purge <card-id>|--all-archived` 真删（**仅限已归档**）。`list` 默认不显示归档卡，`list --all` 显示。

进入真终止态（`done`/`failed`/`cancelled`）的卡超过宽限期（`archive_grace_hours`，默认 24h，
`0` = 立即）会自动归档；`awaiting_merge`/`needs_you` 永不自动归档。

`board.json` 是看板的**唯一真相源**：daemon 与一次性 CLI 都在同一把 `board.lock`
（flock）内「读-改-写」，因此 daemon 在跑时 CLI 的 `done`/`archive`/`purge` 不会被
覆盖；daemon 缺席时同一条路径照常工作。`run` 拿不到 `plugin.lock` 时按
`instance_wait_secs`（默认 10 秒）有界等待后退出，不再无限空转。启动时还会清掉
本插件确定路径上连不上的死 socket。

## 开关：两层，各管各的

| 层 | 存哪 | 管什么 | 谁写 |
|---|---|---|---|
| **全局 flag** `superpowers_kanban` | `~/.yi-agent/flags.json` | daemon **进程起不起** | 设置页 → app-server（不经过本插件） |
| **项目开关** `superpowers_kanban` | `<项目>/.yi-agent/preferences.json` | 这个项目**干不干活** | `yi-agent kanban on\|off`，或看板 UI |

两层同名但**不是同一个东西**，读的是两个文件。

- **全局关** = 完全停掉，包括调度。清单里 `stop_when_disabled: true` 就是为这个。
  重开走设置页的 `flags/set`，那条路 app-server 直接写 `flags.json`，不经过本进程，
  所以"关"不是单向门。
- **项目关**（全局仍开）= daemon 还在，但**停止推进**：不认领新卡、不派发、
  不合并。已在跑的会话不会被取消。这时查询通道仍在，所以随时能拨回来。

`global_preferences_path`（`$HOME/.yi-agent/preferences.json`）已不再决定进程起停；
它是历史遗留的全局层，仅作为项目开关的兜底读取。

## 后台值守（开机自启，仅 macOS）

插件进程（`yi-agent kanban run`）由项目 daemon 守护，但 **daemon 本身没人守护**：
桌面 app 关着时机器重启或 daemon 崩溃，看板就停了。为此**宿主**
（桌面 app / app-server）会装一个 macOS LaunchAgent 兜底：

- **装的是什么**：`~/Library/LaunchAgents/ai.yi-agent.resident-daemon-watchman.plist`，
  `RunAtLoad` + `KeepAlive`，跑的是宿主子命令 `yi-agent resident watch`（只读通用常驻
  登记，不认识看板）。日志：`~/.yi-agent/logs/resident-daemon-watchman.log`。
- **何时装**：通用 `plugin/install` 收尾时，若宿主级开关
  `resident_daemon_watchman_enabled` 为真（**默认开**）就装；可执行文件换位置（升级）会重装。
  best-effort——装不上不影响插件安装。
- **怎么开关**：桌面「看板设置」里的「后台值守（开机自启）」开关，即宿主级偏好
  `resident_daemon_watchman_enabled`（写在 `<工作目录>/.yi-agent/preferences.json`；
  老机器上读旧键 `board_watchman_enabled` 作兜底）。关掉即卸载
  （`launchctl bootout` + 删 plist）。它与上面的插件级 `superpowers_kanban` 开关是
  **两件事**：前者管「机器重启后看板还活着吗」，后者管「要不要推进队列」。
- **不想让它碰 launchd**：以 `YI_AGENT_DISABLE_WATCHMAN=1` 启动宿主，装/卸一律退化成
  no-op。

这是**宿主**能力，不是插件的能力——`yi-agent kanban` 没有值守子命令，
删掉本插件也不会自动删这个 LaunchAgent。要删就关掉那个开关，或
`launchctl bootout gui/$(id -u)/ai.yi-agent.resident-daemon-watchman` 后删 plist。

装过旧版的机器上还留着 `ai.yi-agent.board-watchman` 这个旧标签，它的
`ProgramArguments` 是已删除的 `yi-agent boards watch`——每次登录都会拉起一个立刻
失败的进程。宿主在安装/卸载值守时会顺手 bootout 并删掉它。

## 迁移说明（旧名 → 新名）
旧布局仍被**读取**，不会被修改或删除：

| 旧 | 新 |
| --- | --- |
| 开关键 `superpowers_board` | `superpowers_kanban` |
| 状态目录 `.yi-agent/board/` | `.yi-agent/superpowers-kanban/` |
| 日历 `kanban.toml` | `superpowers-kanban.toml` |

确认新位置已就绪后，可自行删除旧文件。
