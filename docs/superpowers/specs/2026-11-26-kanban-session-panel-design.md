# 看板会话页面板设计

日期：2026-11-26
状态：待实施
范围：把已内建的 `superpowers-kanban` 看板重新呈现到桌面上——作为会话页里一块
可折叠面板，由现有监督机制托管其进程。

## 1. 问题

看板已内建为 `yi-agent-kanban-{core,ipc,runner}` 三个 crate，开关
`superpowers_kanban` 也已在 `yi-agent-flags` 登记。但用户打开开关后**看不到任何
东西**。逐层核实的结果：

| 环节 | 现状 |
|---|---|
| 开关 | 正常。`~/.yi-agent/flags.json` 里可写、可读、受 `build_kind != "dev"` 闸门约束 |
| 看板二进制 | 可构建（`cargo build -p yi-agent-kanban-runner`） |
| 宿主驱动发现 | 正常。`session_driver::driver_plugins()` 按清单发现，`driver/next` 走真实 socket |
| 看板 query socket | 正常。`kanban-ipc::server` 应答 `plugin.query` 协议 |
| **进程托管** | **缺失**。没有任何清单让 `yi-agent-supervisors` 管起看板进程 |
| **桌面呈现** | **缺失**。11-25 的 `27e47c8f` 删除了全部前端插件 UI；11-04 的 `0c0323bb` 删除了宿主内看板专用路径 |

即：后端链路是通的，断的是「谁把进程拉起来」和「谁来画」。

## 2. 目标与非目标

**目标**

1. 开关打开 → 看板进程被现有监督机制拉起；关闭 → 停止。
2. 会话页出现一块可折叠面板，展开后是四列卡片，数据来自看板进程。
3. 开关关闭或看板不可用时，面板**完全不占位置**，会话页与现在逐像素一致。

**非目标**

- 不恢复插件平台：不做插件目录、安装/激活/回滚、配额域、受管视图容器、
  自定义 `plugin-asset://` 协议、`plugin-host://presentation` 桥。
  依据 `2026-11-25-remove-plugin-platform-design.md`，那一层已整体删除且不得回归。
- 不改看板自身的业务逻辑（派发、租约、合并、限流）。
- 不把看板 UI 资产（`kanban/ui/`）嵌进桌面构建。桌面只通过宿主取数据自理渲染。
- 不做侧栏入口、独立主区域页面（用户明确选折叠面板）。

> **2026-11-26 追加（推翻上面这条）**：初版只做会话页折叠面板，但用户实际打开
> 开关后**什么也看不到**。实测追出三个真正的断层，并补上了用户点名的两个入口
> （右键项目「打开看板」、项目目录下方常驻「看板」行）：
>
> 1. **`kanban/board` 读错了目录**。它按宿主进程自己的 `workdir` 找清单，而桌面
>    sidecar 的 workdir 是用户主目录，项目清单却在 `<项目>/.yi-agent/supervisors/`。
>    修法：`kanban/board` 接受 `project` 参数（`rpc/kanban.rs` 的
>    `requested_project`），`board_payload_for` 按该项目解析清单与 socket。
> 2. **清单只部署到宿主目录**。打开开关时 `flags/set` 只在 `workdir` 下写清单，
>    所有已登记项目仍为空。修法：`deploy_for_switch_in_projects` 逐个项目部署，
>    单个项目失败只记日志。
> 3. **看板查询 IPC 在 macOS 上每次都失败**（最直接的一条）。监听 socket 是
>    非阻塞的，而 `accept` 出来的连接会**继承 `O_NONBLOCK`**，`read_until` 在请求
>    到达前就返回 `EAGAIN`，看板对每次查询都答不上来。修法：
>    `kanban-ipc::server::serve_connection` 先 `set_nonblocking(false)`
>    （宿主侧 `guardian::prepare_control_stream` 早已如此，此处漏了）。
>
> 实测证据：修复前连发两次查询，第二次 `Broken pipe`、看板日志刷
> `query connection failed: Resource temporarily unavailable (os error 35)`；
> 修复后连发五次全部 `plugin.result`，`board_payload_for(project)` 返回
> `state: "ok"`。

## 3. 三个环节

### 3.1 进程托管：清单已存在，缺的是「部署它」

`yi-agent-supervisors` 已经能按清单管进程：`SupervisorManifest` 有 `name`、
`command`、`args`（支持 `{state_dir}` / `{workdir}` / `{runtime_dir}` 占位）、
`switch_key`、`stop_when_disabled`、`query_socket`、`session_driver`。它读
`<workdir>/.yi-agent/supervisors/*.json`（`refresh::manifests_dir` /
`Supervisor::manifests_dir`），开关来自 `flags.json`，`stop_when_disabled` 默认 `true`。

**这份清单已经写好了**，不需要新建：`yi-agent-rs/kanban/supervisors/superpowers-kanban.json`，
字段齐全（`switch_key: superpowers_kanban`、`session_driver: true`、
`query_socket: {state_dir}/superpowers-kanban.sock`、`stop_when_disabled: true`）。
看板二进制自己的 `manifest` 子命令是**清单的真相源**（输出 `command` 为当前可执行
文件绝对路径），随包分发的那份是参考文档，二者有测试比对防漂移。

**真正的缺口是没有任何人执行「部署」这一步**：实测 `<workdir>/.yi-agent/supervisors/`
存在但为空，`~/.yi-agent/supervisors/` 不存在。设计得很清楚——宿主跑
`superpowers-kanban manifest`，把 stdout 写进项目清单目录——但这条路径在插件平台
删除后没人接了。

因此本设计补的是：

1. 在**开关被打开时**（`flags/set` 之后，或看板首次被查询前）确保清单已部署：
   运行 `<kanban 二进制> manifest`，把输出写入 `<workdir>/.yi-agent/supervisors/
   superpowers-kanban.json`。已存在且内容一致则跳过，避免每次覆盖。
2. 命令必须是**当前源码构建产物的绝对路径**，不能用裸名
   （`main.rs:619` 已说明理由：supervisor 用 daemon 的 `PATH` 拉子进程，
   用户把二进制装在哪与那个 `PATH` 不保证一致）。
3. **不指向 `~/.yi-agent/plugins/installed/` 下的 0.3.0 旧安装**。那是插件平台
   时代的残留，版本与协议都可能过期；让它复活会制造「改代码不生效」的假象。
4. `stop_when_disabled` 保持 `true`：开关是唯一真相，关掉就该停。

### 3.2 取数：一个只读宿主方法

桌面端不直连看板 socket（那是插件进程的私有通道，且路径推导在
`kanban-core::layout` 里）。走宿主中转，复用已有设施：

- `yi_agent_supervisors::manifest::load_manifests()` 找清单、
  `query_socket_path()` 解析 socket；
- `yi_agent_supervisors::query_client::query(socket, method, params, timeout)`
  发 `plugin.query` 并读一行应答。

新增宿主 RPC `kanban/board`（只读，`effect: Read`）：

- 入参：`{ project: string }`
- 出参：`{ state: "unavailable" | "ok", board?: <看板原始应答> , detail?: string }`
- 语义：`unavailable` 表示「清单缺失 / socket 不可连 / 看板未运行」，**不是错误**。
  桌面据此隐藏面板，而不是显示报错。
- 超时用短预算（沿用 `query_client` 的调用方传入，取 3s 量级）。

数据形状由看板定义（`board/list` 的应答），宿主**不解释**它，原样转交。理由是
看板的卡片字段属于看板业务，宿主要是解析就等于把看板形状复制一份到宿主里，
下次看板改字段宿主就得跟着改。

### 3.3 呈现：会话页折叠面板

新增组件 `KanbanPanel`：

| 状态 | 渲染 |
|---|---|
| 开关关闭 | `null`（不占位置） |
| 加载中 | 一根细折叠条，显示「看板加载中」 |
| 不可用 | `null`（静默消失，原因留在日志） |
| 空队列 | 折叠条，展开后显示「暂无任务」 |
| 有卡片 | 折叠条显示计数；展开后四列 |

- 默认折叠还是展开：**默认折叠**。会话页主体是对话，面板不该抢位置。
- 折叠状态存内存，不写盘（重启后回到默认折叠）。
- 刷新：展开时每 5s 拉一次；折叠或组件不可见时**停止轮询**。
- 点击卡片关联的会话：复用既有 `thread/resume` 入口，不新增通道。
- 四列映射沿用旧版 `superpowersKanbanBoard.ts` 的规则（`0c0323bb^` 可取回作
  参考），但作为新文件重写，不 import 任何已删除模块。

## 4. 数据流

```
桌面 KanbanPanel
  │  rpc "kanban/board" {project}
  ▼
app-server rpc/kanban.rs
  │  load_manifests → query_socket_path
  │  query_client::query(socket, "list", {}, 3s)
  ▼
superpowers-kanban run  (由 supervisors 托管)
  │  plugin.query → plugin.result
  ▼
状态目录 <workdir>/.yi-agent/superpowers-kanban
```

## 5. 错误处理

| 情况 | 行为 |
|---|---|
| 开关关 | 桌面不发请求；面板 `null` |
| 清单缺失 | `kanban/board` 返回 `unavailable`；面板 `null`；日志一行说明 |
| socket 连不上（进程未起/崩溃中） | 同上。这是**正常中间态**，不刷错误弹窗 |
| 应答超时 | `unavailable` + `detail: "timeout"` |
| 应答格式不认识 | `unavailable` + `detail`；桌面仍隐藏面板，但日志保留原文 |
| 非开发版 | 开关恒为关（`build_kind != "dev"` 闸门已在 `flags::store`），面板永不出现 |

原则：**读不到看板不是会话的错误**。会话页不因看板故障变红，这与旧版
`SessionPluginView` 的既定约定一致。

## 6. 测试

**Rust**

- `manifest` 解析：新清单能被 `load_manifests` 读出，`switch_key` 与
  `stop_when_disabled` 正确。
- `kanban/board`：① 清单缺失 → `unavailable`；② socket 不存在 → `unavailable`
  且 `detail` 指出原因；③ 假 socket 应答 `plugin.result` → 原样透传 `board`；
  ④ 假 socket 不应答 → 超时 → `unavailable`（用短 timeout，不 sleep 固定值）。
- 开关闸门：`build_kind = "release"` 时该方法仍可被调用但返回 `unavailable`
  （因为进程不会起），或直接由开关判定返回 `unavailable`——二者取一并测。

**桌面**

- 开关关闭 → 组件渲染 `null`（断言容器内无节点）。
- 加载中 → 折叠条存在。
- `unavailable` → 渲染 `null`。
- 有 4 张卡分属 4 列 → 展开后四列各一张，列标题正确。
- 折叠后不再发请求（用假计时器断言调用次数不增长）。

**门禁**：`just ci`；`just kanban-ui-check`（看板 UI 自身不受影响，但要证明没被
本次改动破坏）。

## 7. 边界与已知取舍

- **面板不常驻**：折叠即停轮询，代价是展开瞬间可能有一次刷新等待。
- **不嵌入看板自带 UI**：`kanban/ui/` 那套如果嵌入，就需要恢复插件桥
  （`@yi-agent/plugin-sdk` + `postMessage` 握手 + 宿主 frame 绑定），等于把已删除
  的平台重装一遍。故桌面自渲染四列；看板自带 UI 仍可单独构建预览，但桌面不用它。
- **旧安装残留不动**：`~/.yi-agent/plugins/installed/superpowers-kanban/0.3.0`
  不删（用户数据），但清单不指向它。
- **不做卡片写操作**（提升预排队、投递新卡）在首版：先只读呈现。写操作需要
  明确「谁有权改队列」，是独立决策。

## 8. 验收

用户视角三步：

1. 打开开关 → `ps` 里出现 `superpowers-kanban run`；关掉 → 进程消失。
2. 会话页出现折叠条 → 展开见四列卡片，与 `superpowers-kanban list` 一致。
3. 开关关闭 → 会话页与改动前完全一致，无任何多余元素。
