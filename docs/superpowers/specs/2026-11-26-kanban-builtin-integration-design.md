# 看板内建集成设计

日期：2026-11-26
状态：待实施
范围：把 `plugins/superpowers-kanban` 的三个 crate 迁入 `yi-agent-rs` 主 workspace，
并接上宿主的 `session_driver` 框架，让宿主真正驱动看板队列；迁移完成后删除
`plugins/superpowers-kanban`。

## 1. 背景与现状（实测确认）

### 1.1 看板今天是什么

`plugins/superpowers-kanban/` 是一个**独立 cargo workspace**（自带 `Cargo.toml` 与
`Cargo.lock`），产出三件东西：

| crate | 职责 | 规模 |
|---|---|---|
| `superpowers-kanban-core` | 卡片模型、队列状态机、并发日历、开关解析 | 116 个内联测试 |
| `superpowers-kanban-ipc` | 线协议、查询 socket、daemon socket 地址规则 | 47 + 19 |
| `superpowers-kanban-runner` | 推进循环、CLI 二进制、`driver/next` 决策 | 406 + 20 |

依赖方向是严格单向 DAG：`core ← runner → ipc`，无环。

**关键事实：三个 crate 对 `yi_agent_*` 的 crate 依赖为零。** 严格 grep
`use yi_agent_`、`extern crate yi_agent`、`yi_agent_*::` 在插件 `crates/` 下 0 命中，
三份 manifest 也没有任何 path 依赖。耦合只在三处：

1. **路径字符串**：状态目录、偏好文件、租约账本、worktree 前缀。
2. **契约 JSON**：12 处 `include_str!`。
3. **环境变量**：`YI_AGENT_HOME`、`YI_AGENT_INSTANCE_HOME` 等。

结论：**搬家本身是低风险的机械操作**，真正的工作量在契约路径重锚定与宿主接入。

### 1.2 宿主今天差什么

插件的派发路径已经改成「等宿主来问」：`run_daemon` 的注释明确写着「这里**不再
创建会话**——宿主每 tick 问一次 `driver/next`，由插件在 `driver_step` 里认领队首卡
并交出通用动作」。也就是说**看板自己不派活，必须靠宿主问它**。

而宿主这一侧，2026-11-25 删除插件平台时把驱动源摘掉了：

- `session_driver::driver_plugins()` 恒返回 `Vec::new()`，注释写着「当前没有任何
  驱动源」。
- `server/driver/tick.rs` 里向看板询问的闭包被写死返回错误
  `"no driver channel exists: the plugin platform is gone"`。
- `DriverGate` 保留但 `driver_gate: None`，即无条件放行。

**因此今天的状态是：看板能排队，但没人来问，队列不会推进。** 这是「纯搬家」（方案 A）
无法解决的问题——把 crate 搬进主 workspace 而不同时接上驱动，看板照样不干活。

驱动的其余部分（`driver_step`、动作执行、跨 tick 记账与回报、`launch`/`resume_append`
动作语义、`loaded_threads` 快照、`sessions.running` 计数）**全部完好无损**，
`tick.rs:197-198` 的注释本身就写着「保留它是为了让内建驱动接入时只需要改
`driver_plugins` 与这里的闭包」。

### 1.3 三条硬约束（违反会直接红或丢数据）

**1.3.1 不能落在 `yi-agent-core`。** `core` 是唯一零内部依赖的叶子；`store` 已依
赖 `core`。看板需要 store/lifecycle/supervisors 级别的能力，塞进 core 立刻成环。

**1.3.2 不能落在 `yi-agent-supervisors`。** `supervisor.rs:507` 有一条测试
`no_plugin_name_is_hardcoded_in_the_layout`，用行为断言「supervisor 生产代码不含任何
具体插件名」。它刻意保持为「不认识任何具体插件」的通用设施。

**1.3.3 `driver_worktree::NAMESPACE = "kanban"` 的值不能改。**
`<project>/.worktrees/kanban/<slug>` 与 `-merge` 兄弟目录是**磁盘数据契约**：真机上
已有 9 例脏 worktree 只靠这条路径判据识别（幽灵组长过滤 + worktree 回收）。改了会
漏删用户的真实目录。桌面端 `isKanbanWorktree()` 也按同一口径判，两侧必须一致。

## 2. 目标与非目标

### 2.1 目标

1. 看板的三个 crate 成为 `yi-agent-rs` 主 workspace 成员，受同一套 `just ci` 门禁覆盖。
2. **宿主真正驱动看板**：`driver_plugins()` 返回看板驱动声明，`driver/next` 每拍
   真的发出去，看板交出的 `launch` / `resume_append` 由宿主执行。
3. 迁移完成后删除 `plugins/superpowers-kanban/`，并修掉依赖它的构建与 CI 入口。
4. **用户视角零变化**：CLI 命令、skill、卡片数据、开关键、worktree 命名全部照旧。

### 2.2 非目标

- **不恢复插件平台**：不做发布签名、安装激活、配额域、容器化视图、契约门禁。
- **不做桌面看板面板**：UI 源码随仓库保留以备后续，本次不接进桌面，也不删。
- **不改 `driver_worktree` 命名空间**（见 1.3.3）。
- **不重写调度器**：看板仍以独立进程运行，宿主仍通过 supervisor 清单拉起它。
- **不迁移用户数据**：用户机器上的状态目录、卡片、租约账本原地不动。
- **不合并三个 crate 为一个**：`core` 的零依赖纯度有测试价值，合并会把它丢掉。

## 3. 设计

### 3.1 crate 形态：三个 crate 平迁，加一个宿主接线 crate

搬进 `yi-agent-rs/crates/` 后保留三段结构，只改前缀：

```
yi-agent-rs/crates/
  yi-agent-kanban-core/      ← superpowers-kanban-core
  yi-agent-kanban-ipc/       ← superpowers-kanban-ipc
  yi-agent-kanban/           ← superpowers-kanban-runner（含 [[bin]]）
```

**为什么 runner 改名为 `yi-agent-kanban`**：它是这套东西对外的唯一入口（产二进制、
带 CLI、被清单引用），名字应当表达「这是 yi-agent 的看板」，而不是「看板的 runner」。

**为什么 `core` / `ipc` 也改名**：与主 workspace 其余 16 个 crate 的命名一致；
留着 `superpowers-` 前缀会让「这个东西还属于外部插件」的旧语义继续存在，与本次
「内建」的目的一致冲突。

**二进制名保持 `superpowers-kanban` 不变。** 它是用户磁盘上的契约：supervisor 清单
的 `command` 字段写的就是这个名字，`rebuild.sh` 装到 `/opt/homebrew/bin/superpowers-kanban`，
skill 里所有示例命令也都是这个名字。改二进制名等于让所有已装用户下次升级后看板消失。

**`[[bin]] name = "superpowers-kanban"`**，crate 名 `yi-agent-kanban`。
Cargo 支持这种分离，主 workspace 现有 `yi-agent` crate 也产出 `yi-agent` 二进制，
但两者不是同一个名字空间，不冲突（已核对 16 个 crate 的 bin 名）。

### 3.2 契约文件归位

12 处 `include_str!` 分两类，处理方式不同：

**A 类：宿主通用契约（4 个，已在正确位置）**

`yi-agent-rs/contracts/fixtures/{ipc-protocol,daemon-socket,driver-protocol,lifecycle-v1.schema}.json`
——2026-11-25 那次改造已经把宿主侧 4 处引用改到这里，看板侧现在走
`../../../../../yi-agent-rs/contracts/fixtures/...` 的跨仓库反向路径。

**crate 搬进主 workspace 后，这些相对路径自然变成正确的兄弟路径**，只需把
`../../../../../yi-agent-rs/contracts/` 改成 `../../../contracts/`。

**B 类：看板自有资产（8 处，要重新锚定）**

| 资产 | 今天相对路径 | 搬后位置 |
|---|---|---|
| `plugin.json` | `../../../plugin.json` | `crates/yi-agent-kanban/plugin.json` |
| `superpowers-kanban.toml`（示例日历） | `../../../superpowers-kanban.toml` | `crates/yi-agent-kanban/superpowers-kanban.toml` |
| `supervisors/superpowers-kanban.json` | `../../../supervisors/...` | `crates/yi-agent-kanban/supervisors/...` |
| `skills/superpowers-kanban/SKILL.md` | `../../../skills/...` | `crates/yi-agent-kanban/skills/...` |
| `README.md` / `INSTALL.md` | `../../../README.md` | `crates/yi-agent-kanban/` 下 |
| `contract/{host-v1,managed-v1,plugin-socket}.json` | `../../../contract/...` | `crates/yi-agent-kanban/contract/` |
| `card.rs`（测试读源码断言 enum） | 跨 crate 相对路径 | `../yi-agent-kanban-core/src/card.rs` |
| `SKILL.md` 的安装目标 `~/.yi-agent/skills/superpowers-kanban/` | — | **不变**（用户路径） |

**统一改成 `env!("CARGO_MANIFEST_DIR")` 锚定**，不再用层层 `../`。理由：这类路径在
搬家中已经算错过一次，`../` 计数对目录深度敏感、错了只在编译期报一个难读的
「file not found」。用 manifest 目录锚定后，无论 crate 放多深都正确。

**`plugin.json` 是否还需要**：它原本是插件平台的安装清单（签名、视图、方法声明、
能力）。平台已删，它现在**唯一的作用是给 `dispatch.rs` 的一条测试当「方法名声明表」**
（断言每个 `board/*` 方法都有重命名、每个重命名都被声明）。保留但缩到只含
`methods` 字段的 `plugin.json`，或直接内联成 Rust 常量——**取缩到 methods 表**，
因为它是 RPC 面的单一真相源，改成常量会让声明与实现更容易漂移。

### 3.3 驱动接入：把空壳接通

这是本次「内建」的实质。两处改动，都在 app-server：

**3.3.1 `driver_plugins()` 返回看板驱动声明**

今天返回 `Vec::new()`。改成：若该项目存在看板状态目录（或开关打开），返回
`vec!["superpowers-kanban".to_string()]`。

判定「这个项目有看板」的依据必须是**磁盘上已有的事实**，不能凭空返回：
取项目根 `.yi-agent/supervisors/superpowers-kanban.json` 清单存在，且项目根
`.yi-agent/superpowers-kanban/` 状态目录存在。

**为什么是「清单 + 状态目录」而不是「开关」**：
- 只看清单不够：清单可能残留（用户删了状态目录但忘删清单），此时不该每 3 秒去问
  一个永远连不上的 socket。
- 不能看开关：开关是看板自己判断「要不要派活」的依据，宿主替它决定会让「开关关着
  但用户想看板常驻展示」的场景失效。而且开关关闭时监督器可能已经停了进程，
  `driver_plugins` 该返回什么与「进程在不在」是两件事——进程不在时查询会失败，
  这正是 3.3.3 要如实报出的情况，而不是靠宿主预先猜。

这样：没装看板的项目不会被问；装过但开关关掉的项目仍会被问（失败或返回
`{"action": null}` 都如实记录）。

**3.3.2 查询闭包换成真的发送 `driver/next`**

`tick.rs` 里那个恒报错的闭包，改成向看板查询 socket 发一条
`{"type":"plugin.query","method":"driver/next","params":{...}}` 并读回
`plugin.result`。

**这里需要补一个宿主侧客户端**：插件平台删除时，`query_sockets()` 的调用链与
`store/src/ipc/plugin_socket.rs` 一起被删了。现在宿主持有清单声明的 socket 路径
（`SupervisorManifest::query_socket_path`，完好），但没有发一行 JSON 并读一行的
代码。

**最小实现**：在 `yi-agent-app-server` 里加一个约 60 行的查询客户端——连 Unix socket、
写一行 JSON、带超时读一行、解析 `plugin.result`/`plugin.error`。协议形状已由
`contracts/fixtures/driver-protocol.json` 冻结，两端都有测试钉住，不需要发明新协议。

**为什么不把客户端放进 `yi-agent-supervisors`**：那个 crate 被 1.3.2 的测试禁止认识
具体插件；但「连 socket 发一行 JSON」是通用能力，放进去不违反该测试（不含插件名）。
**取放进 `yi-agent-supervisors`**，与 `query_socket_path` 同处，供 future 通用驱动复用；
app-server 只负责组装 `driver/next` 的 params。

**3.3.3 失败语义必须区分三种情况**

`tick.rs` 现有代码已经把三种失败分得很清楚，接入时**不得退化**：

| 情况 | 现状日志 | 接入后 |
|---|---|---|
| 项目在常驻登记里，但没有任何驱动源 | 已有（`has no session_driver plugin`） | 保留，措辞改为「看板未启用」 |
| 问了，但连不上/超时 | 闭包返回错误 | 保留原错误文本，含 socket 路径 |
| 问了，应答形状解析不出 | 已有（`top-level keys: ...`） | 保留 |

一条硬规则：**查询失败绝不能伪装成「无事可做」**。`DriverGate` 的注释已经写明
「一次权限拒绝若被伪装成『插件没安排活』，用户会看到系统安静地停摆」。同理，连不上
看板必须留下能说明原因的日志，不能静默 continue。

**3.3.4 `DriverGate` 保持 `None`**

插件平台的授权表已删，没有可读的东西。`trait DriverGate` 本身保留（它的文档解释了
为什么是 trait 而非直接判权限：为了可测），但本次**不引入新的权限模型**——
看板是内建的第一方组件，不需要准入闸门。

**3.3.5 实验开关：看板只在开发版生效，且由宿主 flag 控制**

新增宿主 flag `superpowers_kanban`，登记进 `yi-agent-flags` 的 `REGISTRY`。这样它会
自动出现在设置页的「实验功能」列表里，用户拨开即可用——不需要改前端代码。

**这个开关同时管两件事，且必须是同一个键**：

1. **监督器要不要把看板 daemon 拉起来。** 不需要写代码：监督器读的是清单里的
   `switch_key`（`supervisor.rs:190` 走 `status_for_switch_at`）。只要把内建清单的
   `switch_key` 写成 `superpowers_kanban`，开关关闭时监督器自然不起进程。
2. **看板要不要真的派活。** `dispatch.rs` 在挑卡前先读一次这个 flag，关闭时只做
   观察与展示，不派发。

**构建类型硬闸跟随既有规则，一行都不改。** `status_for_switch_at` 与 `status_at`
在 `build_kind != "dev"` 时无条件返回 `(false, BuildKind)`。所以：

- 开发版（`-dev+sha`）：开关可拨，拨开即可用。
- 正式版（`release`）：开关恒关，看板既不启动也不派活。**用户要求「完全照现有规则，
  只在开发版生效」，这里正是既有规则的天然结果**，不需要为看板加特例。

**这推翻了注册表里一条旧断言，必须一并改掉。** `registry.rs` 现有：
`a_plugin_switch_is_not_a_host_flag` 断言 `find("superpowers_kanban").is_none()`，
理由写的是「插件自己的开关由插件在清单里声明，不进宿主注册表」。

理由在搬家后不再成立：看板不再是「第三方插件」，而是随二进制发布的第一方组件，
`switch_key` 与注册项同名正是设计意图（让监督器和派发逻辑读同一个键）。把该测试
改成新断言 `the_kanban_flag_is_registered`，并在注释里写明「这条规则针对第三方插件，
内建组件不受限」，避免以后有人照旧注释又把 flag 删掉。

**`status_for_switch_at` 保留不动。** 它是给「清单声明了一个没登记的键」走的通用路径，
搬家后没有调用者了，但它测的是「未知键一律当关」这条安全属性，删掉会丢掉那层保护。
保留并在文档里注明用途，比删掉更安全。

### 3.4 清单安装：谁把清单放到用户机器上

这是搬家后最容易漏的一环。今天两条路：

- `plugin/install`：**已删除**。
- 手工 `cp`：`INSTALL.md` §4 写着。

宿主仍有 `refresh_from_plugins()`（启动时跑 `<command> manifest` 校准磁盘清单），
但它**只刷新已存在的清单，不创建**。`rebuild.sh` 只装二进制与 skill，不装清单。

**本次不改这个现状。** 理由：改变「谁装清单」是产品行为变更，风险独立于搬家，且
`refresh` 机制能保证 `manifest` 输出与磁盘清单永不漂移。清单的分发方式留作后续任务，
本次只在 `INSTALL.md` 与模块文档里把「`plugin/install` 已删、改用 `manifest` 输出
或手工 cp」写清楚。

**但必须补一条：`manifest` 子命令的输出要与随包参考文件逐字段相等。** 这条测试今天
已有（`the_self_described_manifest_matches_the_shipped_reference`），搬后保留，
它保证手工 cp 与 `manifest` 两条路给出同一个结果。

### 3.5 依赖与版本对齐

主 workspace 的 `[workspace.dependencies]` 里**只有 `chrono` 和 `serde_json`**；
`sha2`、`libc`、`toml`、`tempfile`、`serde` 都是各 crate 自行声明。

**处理：跟随现行惯例，crate 内直接写版本号**，不新增 workspace 项。
理由：已有 8+ 个 crate 重复声明 `sha2 = "0.10"`，单独为看板引入 workspace 收敛会
让这次改动混进一次全仓重构，违反「只改与本任务相关的」。收敛是独立的清理项。

**两个必须处理的分歧**：

1. **`rust-version` 从 `1.85` 改为主 workspace 的 `1.89`**。成员 crate 必须
   `rust-version.workspace = true`，否则 `msrv-check` 门禁会用错工具链。
2. **`chrono` 需要 `serde` feature**。主 workspace 的 chrono 是
   `default-features = false, features = ["clock"]`，而看板序列化 `DateTime<Local>`。
   crate 内写 `chrono = { workspace = true, features = ["serde"] }`——Cargo 会合并
   feature，不影响其它 crate。

**删除**：插件根 `Cargo.toml`（workspace 定义）、`Cargo.lock`、
`[profile.dev] split-debuginfo = "packed"`（主 workspace 已有同一项，留着会误导）。

### 3.6 UI 与 SDK：源码保留，产物不入库

**现状**：`ui/dist/` 被 `.gitignore:85` 的例外规则强制入库
（`!/plugins/superpowers-kanban/ui/dist/`），理由是「发布清单记录 sha256，产物必须
随清单入库」。而发布清单（`plugin.json` 的 `views[].digest`）随插件平台一起废掉了，
**这条例外已经没有理由**。

而且它现在就是个坑：工作区里 `ui/dist` 已经有三个未提交改动（重新构建过），
说明入库产物与实际构建结果在漂移。

**处理**：
1. 删除 `.gitignore` 的 `!/plugins/superpowers-kanban/ui/dist/` 例外，
   `dist/` 回到通用忽略规则。
2. `git rm -r --cached` 那三个文件，让它们不再被跟踪。
3. `ui/`、`sdk/` 源码迁到 `yi-agent-rs/crates/yi-agent-kanban/{ui,sdk}/`。
4. `ui/package.json` 的 `"@yi-agent/plugin-sdk": "file:../sdk"` 同步指向新位置的
   `../sdk`（相对路径不变，因为两者一起搬）。

**为什么保留 UI 源码**：看板面板是已实现的功能，删掉等于丢弃工作成果；
接进桌面是独立任务。保留源码成本几乎为零（Node 产物不入库后只有几十 KB）。

**`kanban-ui-check` 门禁必须保留**，否则 UI 源码会在无人察觉中腐烂。它调
`npm ci` + `tsc --noEmit` + `vitest run`，进不进 `ci:` 见 3.8。

### 3.7 门禁与构建入口

**3.7.1 `justfile`**

三个 kanban recipe 的 `cd ../plugins/superpowers-kanban` 改成主 workspace 内的
`-p` 调用：

- `kanban-workspace-check`：`cargo fmt --all -- --check`（保持全 workspace）+
  `cargo test -p yi-agent-kanban-core -p yi-agent-kanban-ipc -p yi-agent-kanban`
- `kanban-ui-check`：`cd crates/yi-agent-kanban/sdk && npm ci && npm run build`，
  然后 `cd crates/yi-agent-kanban/ui && npm ci && npx tsc --noEmit && npx vitest run`
- `kanban-check`：保持聚合前两者

**这三个 recipe 仍不进 `ci:`。** 理由不变：UI 门禁需要 Node，GitLab MR 用的是
`rust:latest` 镜像；而 workspace 门禁现在会被 `ci:` 里的 `test`/`lint` 顺带覆盖
（crate 已是 workspace 成员），单独再跑一遍是重复。

**注意**：并入主 workspace 后，`just test` / `just lint` / `just fmt-check` **会自动
覆盖看板的 569 个测试**——这正是「集成进核心库」的直接收益，也是本次必须验证
`just ci` 全绿的原因（测试数从 4082 变为约 4650）。

**3.7.2 GitHub CI**

`.github/workflows/ci.yml:62-100` 的 `kanban` job：
- `:82` `workspaces: plugins/superpowers-kanban` 改为 `yi-agent-rs`
  （或删掉该行，rust-cache 会默认用 workspace 根）。
- `:94-96` `just kanban-workspace-check` 可以删（已由 `ci` job 覆盖），
  只留 UI 门禁。

**3.7.3 GitLab CI（当前已断，必修）**

`.gitlab-ci.yml:105-125` 的 `ci-plugins` job 仍在调用五个**已不存在**的 recipe：
`plugin-workspace-check`、`plugin-ui-check`、`plugin-contracts-check`、
`plugin-boundary-check`、`plugin-acceptance-check`。这条流水线现在**必然是红的**。

改为只跑 `just kanban-ui-check`（Rust 部分由 `ci-mr` 覆盖），job 名改为 `ci-kanban`，
并删掉不再需要的 `rustup component add rustfmt`（UI 门禁不需要 Rust）。

**3.7.4 `rebuild.sh`**

`build_kanban()` 的路径从 `plugins/superpowers-kanban` 改为 `yi-agent-rs` 下构建：
`cargo build --release -p yi-agent-kanban`，产物在
`yi-agent-rs/target/release/superpowers-kanban`。skill 源路径同步改。
`plugin` 子命令名可保留（用户肌肉记忆），也可改为 `kanban`——**取保留 `plugin`
并别名 `kanban`**，避免已写进用户脚本的调用失效。

**3.7.5 测试计数基线**

`yi-agent-app-server/.test-count-baseline` 里有 9 条 kanban/plugin 相关条目，它们
是 **app-server 自己的测试**（如 `a_project_with_a_plugin_manifest_is_never_evicted`、
`kanban_observation_*`），不属于被搬的 crate。**本次不动**——除非接入驱动时改了
这些测试的行为（见 3.3.1，`driver_plugins` 的语义变化会影响
`a_project_with_a_plugin_manifest_is_never_evicted` 的断言，届时按 `--update` 流程
同步并人工确认每一条）。

### 3.8 落地顺序

严格按序，每步结束都要能编译/能跑：

```
S1 搬家（纯机械，行为零变化）
S2 契约与资产重锚定
S3 宿主驱动接入
S4 删除旧目录 + 修门禁
S5 文档与计数
```

**S1 搬家**
1. `git mv` 三个 crate 到 `yi-agent-rs/crates/`，改名加前缀。
2. 各 `Cargo.toml` 改为 `workspace = true` 继承，`rust-version` 跟主 workspace，
   `chrono` 补 `serde` feature。
3. 主 `Cargo.toml` 的 `members` 与 `workspace.dependencies` 增补三项。
4. 内部 path 依赖改名（`superpowers-kanban-core` → `yi-agent-kanban-core`）。
5. 删插件根 `Cargo.toml`、`Cargo.lock`。
6. 验证：`cargo build -p yi-agent-kanban`。**预期此步失败**，且失败点全部是
   `include_str!` 找不到文件（`can't find crate` / `file not found for module`
   这类才算真问题）。这一步的验收标准是「报错只剩路径问题」，据此确认 crate 改名
   与依赖改名已彻底完成。

**S2 契约与资产重锚定**
1. 4 个宿主通用契约：`../../../../../yi-agent-rs/contracts/` → `../../../contracts/`。
2. 8 个自有资产：改成 `concat!(env!("CARGO_MANIFEST_DIR"), "/...")` 锚定。
3. 资产文件 `git mv` 到 `crates/yi-agent-kanban/` 下。
4. 验证：`cargo build -p yi-agent-kanban && cargo test -p yi-agent-kanban-core
   -p yi-agent-kanban-ipc -p yi-agent-kanban` 全绿（569 + 39）。

**S3 宿主驱动接入**
1. `yi-agent-supervisors` 加查询客户端（连 socket / 写一行 / 带超时读一行 / 解析）。
2. `driver_plugins()` 改为按磁盘事实返回看板声明。
3. `tick.rs` 的查询闭包换成真的发 `driver/next`。
4. 验证：新增测试钉住「连不上时给出可诊断错误」「应答形状不对时不静默」
   「`driver_plugins` 在无看板项目返回空」；跑 `cargo test -p yi-agent-app-server
   -p yi-agent-supervisors`。

**S4 删除旧目录 + 修门禁**
1. `git rm -r plugins/superpowers-kanban`（先确认 S1-S3 全部提交）。
2. `.gitignore` 删 `ui/dist` 例外；`git rm --cached` 那三个文件。
3. `justfile` / `ci.yml` / `.gitlab-ci.yml` / `rebuild.sh` 按 3.7 改。
4. 清理 `scripts/plugins/__pycache__`、`plugins/contracts`、`plugins/sdk` 残留。
5. 验证：`just kanban-workspace-check && just kanban-ui-check && just ci`。

**S5 文档与计数**
1. 改写 `docs/project-management/superpowers-kanban.md`：去掉「独立 workspace」表述，
   改记三个新 crate 的位置与验证入口，重算计数。
2. 更新 `docs/project-management/README.md` 索引表：`superpowers-kanban` 一行改名
   并指向新 crate。
3. 新增 `docs/project-management/yi-agent-kanban.md` 模块文件（按 CLAUDE.md
   「新增 crate 必须建模块文件」的规则）。
4. 清掉 4 处过期注释（`kanban-ipc` 三处 + `session_driver.rs` 一处仍写
   `plugins/contracts/fixtures/`）。
5. 验证：`just ci` + 文档链接检查。

## 4. 验证

### 4.1 每阶段

```
S1: cargo metadata --no-deps | grep kanban          # 三个成员就位
S2: cargo test -p yi-agent-kanban-core -p yi-agent-kanban-ipc -p yi-agent-kanban
S3: cargo test -p yi-agent-app-server -p yi-agent-supervisors
S4: just kanban-workspace-check && just kanban-ui-check && just ci
S5: just ci
```

### 4.2 端到端真机验收

必须在隔离实例上跑（`YI_AGENT_HOME` 指向临时目录），不得碰正式环境：

1. 复制一份已有卡片数据的 `.yi-agent/superpowers-kanban/` 进隔离实例 →
   `superpowers-kanban list` 必须原样读出所有卡（**验证数据不迁移也能读**）。
2. 投一张新卡 → 打开开关 → 观察宿主日志出现「问看板 `driver/next`」→ 看板
   交出 `launch` → 宿主编排的会话真的起来 → 卡片状态推进。
3. 关掉开关 → 看板进程被监督器停掉 → 宿主日志说明「看板未启用」，不再重复询问。
4. 把看板 socket 删掉/占住 → 宿主日志必须给出 socket 路径与失败原因，
   且**不得**静默 continue。
5. **开关的构建类型闸门**：开发版里拨开 `superpowers_kanban` → 派活生效；把这个键
   在 `flags.json` 里写成 `true` 后跑正式版（`YI_AGENT_BUILD_KIND=release`）→
   `flags status superpowers_kanban` 必须报 `release` 且 `source=build-kind`、
   `enabled=false`，看板不启动也不派活。

### 4.3 验收 grep（应无命中）

```
grep -rn "superpowers-kanban-core\|superpowers-kanban-ipc\|superpowers-kanban-runner" \
  yi-agent-rs --include=*.rs --include=*.toml
grep -rn "plugins/superpowers-kanban" yi-agent-rs scripts .github .gitlab-ci.yml \
  --include=*.rs --include=*.toml --include=*.sh --include=*.yml --include=justfile
```

允许保留的命中：`superpowers-kanban`（二进制名、状态目录名、switch key、
worktree 命名空间）与历史文档。

## 5. 风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| 并入后 `just ci` 测试数从 4082 涨到约 4650，全量变慢 | 合并前门禁时间变长 | 可接受；收益是看板再也不会脱离门禁。必要时给真进程测试加 nextest 分组 |
| 看板 569 个测试里有 fork/daemon 真进程测试 | 可能在 CI 上不稳 | 现有 `daemon_liveness` 已是串行（`--test-threads=1`），搬后先按现状跑通再考虑分组 |
| `driver_plugins()` 语义变更影响既有测试 | `test-count-baseline` 可能红 | 按 `--update` 流程同步，逐条人工确认 |
| 二进制名不变但构建位置变了 | `rebuild.sh` 未同步时装机拿到旧二进制 | S4 里同步改 `rebuild.sh`，并在真机验收中确认 `which superpowers-kanban` 指向新构建产物 |
| `ui/dist` 从入库改为不入库 | 有人依赖仓库里的构建产物 | 删除前确认 `npm run build` 能从源码重建（S4 第 2 步顺序保证） |
| 用户已装清单的 `command` 是绝对路径 `/opt/homebrew/bin/...` | 搬后源码位置变了但二进制路径不变 | 二进制安装路径保持不变，故用户无感；已核对 `rebuild.sh:54` |
| 环境变量与状态目录名不变 | — | 刻意保持，这是「零用户感知」的前提 |
