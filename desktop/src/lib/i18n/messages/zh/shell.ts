/**
 * 主界面外壳：标题栏、侧边栏、对话区、输入区、状态栏。
 *
 * Task 3 只把 Task 2 预置的少量 key 搬进来并接进聚合器，好让后续任务（Task 6）
 * 只往本文件追加 key，不必再改 `zh-CN.ts`——几个任务并行时也就不会在聚合器上撞车。
 *
 * 命名空间（Task 6 独占）：`app.`（App 外壳与跨组件通知）、`ui.`（通用控件）、
 * `sidebar.`、`chat.`、`input.`、`status.`、`search.`、`env.`。
 *
 * 两类文案的处理口径：
 * - **原本就是中文的**：`zh` 逐字节照抄原字符串（既有测试按中文断言），`en` 给英文。
 * - **原本就是英文的**（`Send`/`Stop`/`Mode`/`Pinned`/`Token usage details` 等）：
 *   两种语言都保持英文。这些串历史上就是英文产品文案，既有测试按英文名选中控件；
 *   强行改成中文会让 28 处 `name: /send/i` 之类的断言集体失败，且对用户没有收益。
 *   这类 key 在注释里标 `[both-en]`。
 *
 * 刻意不翻译：用户消息、路径、模型 ID、工具原始输出、后端原始报错、斜杠命令名、
 * 品牌名 `Yi-Agent`。
 */
export const zhShell = {
  // —— 侧边栏 ——
  "sidebar.newThread": "新建会话",
  "sidebar.search": "搜索会话",

  // —— 对话 / 输入 ——
  "chat.send": "发送",
  "chat.stop": "停止",
  "chat.placeholder": "输入消息，回车发送",

  // ══════════════════════════════════════════════════════════════════════════
  // app.* —— App 外壳：崩溃页、运行环境提示、删除确认、附件筛选器、旁支提示
  // ══════════════════════════════════════════════════════════════════════════

  // —— 根级崩溃页（`AppCrashedScreen`，渲染在 <App /> 之外，用模块级 t） ——
  "app.crashed.title": "界面出了点问题",
  "app.crashed.body":
    "刚才的某个界面错误让整个页面停了下来。会话内容都在服务端，重新加载不会 丢东西。",
  "app.crashed.reload": "重新加载",

  // —— 内容同步 / 运行环境激活 ——
  "app.loadTimeout": "内容加载超时，请重试",
  "app.activationFailed": "激活失败",
  "app.activationTimeout": "激活超时",
  "app.runtimeNotReady": "运行环境未就绪：{reason}；请重新选择此会话以重试",
  "app.threadBusy":
    "此会话正在其他渠道或窗口中使用，当前仅可查看历史；请先关闭另一端的会话，再重新选择此会话以继续",
  "app.connectionRebuiltSync": "连接已重建，内容尚未加载完成，请重试恢复会话",
  "app.connectionRebuilt": "连接已重建",
  "app.connectionRebuiltRetry": "连接已重建，请重新选择此会话以重试",

  // —— 斜杠命令的拦截与结果 ——
  "app.compactBusy": "/compact 需等待当前任务结束或先 Stop",
  "app.compactNotReady": "运行环境尚未就绪，压缩已取消",
  "app.unknownResult": "未知结果",
  "app.slashBusy": "/{name} 需等待当前任务结束或先 Stop",
  "app.noUsageYet": "本会话还没有用量记录",
  "app.forkRunning": "这个会话正在运行，跑完再 fork",
  "app.forkFailed": "分叉失败: {error}",
  "app.clearNotReady": "运行环境尚未就绪，清空已取消",
  "app.cleared": "对话已清空",
  "app.clearFailed": "清空失败: {error}",
  "app.unknownCommand": "未知命令: /{name}",
  "app.persistentEnabled": "已开启持久模式（仅对当前会话生效）",
  "app.persistentDisabled": "已关闭持久模式",
  "app.persistentFlagOff": "需先在设置 → 实验功能中开启 persistent_mode",
  "app.persistentInvalidArg": "用法: /persistent [on|off]",
  "app.persistentFailed": "切换持久模式失败: {error}",
  "app.persistentInSide": "旁问里不能执行 /persistent，先返回主会话",
  "app.persistentNotReady": "运行环境尚未就绪，切换持久模式已取消",
  "app.draftSlashNeedsMessage": "请先发送一条消息创建会话后再使用 /{name}",

  // —— 发送前的闸门 ——
  "app.connectingWait": "正在连接，请稍候",
  "app.remoteDraftOffline": "远程服务器尚未连接，请稍后重试",
  "app.syncingWait": "正在同步，请稍候",
  "app.preparingSend": "运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送",
  "app.sendCancelledNotReady": "运行环境仍未就绪，本次发送已取消；草稿已保留，请稍后重新发送",
  "app.contentNotLoaded": "内容尚未加载完成，请先重试",
  "app.sendBlockedAttachment": "当前任务进行中，附件需等待结束或先停止后发送",
  "app.clearedElsewhere": "会话内容已在别处被清空，正在重新加载",

  // —— 一键安装 Superpowers ——
  "app.kanbanAddFailed": "添加看板失败：{error}",
  "app.kanbanRemoveFailed": "移除看板失败：{error}",
  "app.installSessionFailed": "无法创建安装会话，请检查连接后重试",
  "app.installSendFailed": "已创建安装会话，但发送安装指令失败，请稍后重试",

  // —— 附件筛选器与预检失败 ——
  "app.filter.all": "全部支持的格式",
  "app.filter.documents": "文档",
  "app.filter.images": "图片",
  "app.attachmentProblem": "{name}：{problem}",
  "app.attachmentReadError": "{name}：{error}",
  // —— 待发图片缩略图 ——
  // 待发图片是 OS 给的绝对路径，`image/read` 以 cwd 为根必然读不回来，这是预期内
  // 的事实而非错误，所以占位块给一句中性说明，不画红色失败标记。
  "app.attachmentPendingPreview": "发送后可预览",
  // 开发期不变式：旁支正文已剥掉媒体引用，任何一次读图请求都说明接缝漏了。
  "app.sideImageReadForbidden": "旁问不读取父会话的图片",
  "app.attachmentImageReadFailed": "图片读取失败：{error}",

  // —— 删除会话的确认与善后 ——
  "app.delete.childrenRunning": "这个会话还有 {count} 个子代理正在运行，删除会一并终止它们。",
  "app.delete.worktreeRemove": "将一并删除卡片 worktree：{path}（{reason}）",
  "app.delete.worktreeKeep": "卡片 worktree 将保留：{reason}",
  "app.delete.irreversible": "删除不可逆。",
  "app.delete.continue": "继续？",
  "app.delete.worktreeLeft": "卡片 worktree 未能删除，仍保留在：{path}\n原因：{reason}",
  "app.avatarFailed": "更换组长头像失败：{error}",
  "app.batchErrors": "{failed}/{total} 项操作失败：{first}",

  // —— 旁支（side conversation）的提示 ——
  "app.readonlyDevice": "只读设备：可以查看旁问与 /back 返回，不能提问或关闭",
  "app.status.side.readonly": "只读",
  "app.status.side.back": "/back 返回",
  "app.status.side.parentApproval": "父会话等待审批，回主会话处理",
  "app.side.help":
    "旁问基于创建时的上下文，只读。可连续提问；/back 或 /side-close 都会退出并丢弃本次旁问（回答随之停止），再次进入是全新环境。/usage 查看本旁问用量。",
  "app.side.helpArgSuffix": "{command} 的帮助请在主会话查看。",
  "app.side.config":
    "这条旁问沿用创建时的模型与配置；新的模型/权限改动请回主会话调整后重开旁问。",
  "app.side.usage":
    "输入 {input}，输出 {output}，缓存写 {cacheCreation}，缓存读 {cacheRead}，推理 {reasoning}",
  "app.side.usageComplete": "。",
  "app.side.usageInProgress": "（进行中）。",
  "app.side.noneOpen": "当前没有打开的旁问",
  "app.side.alreadyMain": "已经在主会话了",
  "app.side.turnFailed": "旁问这一轮失败了",

  // —— 转录区兜底与无障碍名 ——
  "app.transcriptUnrenderable": "这条会话里有一段内容无法渲染",
  "app.loadFailed": "加载失败",
  "app.aria.threadList": "会话列表",
  "app.aria.detailPanel": "会话详情",
  "app.aria.detailPanelToggle": "会话详情面板",
  "app.aria.sidebarExpand": "展开侧边栏",
  "app.sidebar.expand": "展开侧边栏 ({mod}B)",
  "app.aria.sidebarCollapse": "收起侧边栏",
  "app.sidebar.collapse": "收起侧边栏 ({mod}B)",
  "app.detail.expand": "展开会话详情",
  "app.detail.collapse": "收起会话详情",
  "app.detail.resizeAria": "调整会话详情栏宽度",
  "app.detail.close": "关闭详情",
  "app.detail.tab.subagents": "子 agent",
  "app.detail.tab.processes": "后台进程",
  "app.detail.tab.inference": "推理速度",
  "app.detail.tab.preview": "实时演播台",
  "app.detail.tab.files": "文件",
  "app.detail.tab.newTab": "新标签页",
  "app.detail.tab.sideChat": "侧边聊天",

  // ══════════════════════════════════════════════════════════════════════════
  // app.workspace.* —— 浏览器式标签条与新建标签页启动器
  // ══════════════════════════════════════════════════════════════════════════
  "app.workspace.newTabTitle": "工作区",
  "app.workspace.newTabSubtitle": "选择要打开的功能视图",
  "app.workspace.card.files.desc": "浏览、预览与编辑当前项目文件",
  "app.workspace.card.subagents.desc": "查看并追踪子 agent 任务与执行轨迹",
  "app.workspace.card.processes.desc": "监控与管理后台子进程输出",
  "app.workspace.card.inference.desc": "查看实时推理速度与遥测数据",
  "app.workspace.card.preview.desc": "交互式本地实时演播预览台",
  "app.workspace.card.sideChat.desc": "在不打断主对话的情况下就当前上下文旁问",
  "app.workspace.tab.add": "新建标签页",
  "app.workspace.tab.close": "关闭标签页",

  // ══════════════════════════════════════════════════════════════════════════
  // app.files.* —— 项目文件浏览器、预览器与轻量编辑器
  // ══════════════════════════════════════════════════════════════════════════
  "app.files.filterPlaceholder": "过滤文件名…",
  "app.files.showHidden": "显示隐藏文件",
  "app.files.refresh": "刷新",
  "app.files.emptyDir": "当前目录为空",
  "app.files.noWorkspace": "当前会话未关联项目目录",
  "app.files.mode.preview": "预览",
  "app.files.mode.source": "源码",
  "app.files.action.edit": "编辑",
  "app.files.action.save": "保存",
  "app.files.action.saving": "保存中…",
  "app.files.action.revert": "还原",
  "app.files.action.reload": "重新加载",
  "app.files.action.wrap": "自动换行",
  "app.files.action.reveal": "在文件管理器中显示",
  "app.files.conflict.banner": "该文件在你打开后已被外部修改。",
  "app.files.conflict.reload": "加载最新内容",
  "app.files.conflict.overwrite": "强制覆盖保存",
  "app.files.unsaved.prompt": "{name} 有未保存的修改。",
  "app.files.unsaved.save": "保存并关闭",
  "app.files.unsaved.discard": "放弃修改",
  "app.files.unsaved.cancel": "取消",
  "app.files.fallback.binary": "二进制文件不支持文本预览或编辑。",
  "app.files.fallback.tooLarge": "文件超过内嵌预览大小限制（{size}）。",
  "app.files.zoom.fit": "适应",
  "app.files.pdf.pageOf": "{page} / {total}", // [both-en]
  "app.files.overwrite.title": "目标已存在同名项",
  "app.files.overwrite.bodySingle": "目标位置已存在「{path}」，是否覆盖？",
  "app.files.overwrite.bodyMultiple": "以下 {count} 个目标路径已存在，是否全部覆盖？",
  "app.files.overwrite.more": "以及另外 {count} 项",
  "app.files.overwrite.confirm": "覆盖",
  "app.files.overwrite.cancel": "取消",
  "app.files.context.delete": "删除",
  "app.files.delete.title": "确认删除",
  "app.files.delete.bodyFile": "将永久删除文件「{path}」，此操作无法撤销。",
  "app.files.delete.bodyDir": "将永久删除目录「{path}」及其中的全部内容，此操作无法撤销。",
  "app.files.delete.confirm": "永久删除",
  "app.files.delete.cancel": "取消",
  "app.files.dnd.attachHint": "添加为附件",
  "app.files.dnd.errorDismiss": "关闭错误提示",
  "app.files.toggleTree.show": "显示文件目录",
  "app.files.toggleTree.hide": "隐藏文件目录",
  "app.files.resizeTreeAria": "调整文件目录宽度",

  // ══════════════════════════════════════════════════════════════════════════
  // app.preview.* —— 实时演播台（设置 → 特色功能 `live_stage_enabled`，默认关闭）
  // ══════════════════════════════════════════════════════════════════════════
  "app.preview.status.live": "LIVE",
  "app.preview.status.replay": "回放",
  "app.preview.status.disconnected": "未连接",
  "app.preview.urlPlaceholder": "http://localhost:5173",
  "app.preview.urlAria": "预览地址",
  "app.preview.urlInvalid": "只支持本机 http 地址（localhost / 127.0.0.1）",
  "app.preview.detectedFrom": "检测到 · 来自进程 {name}",
  "app.preview.detectedLabel": "检测到的地址",
  "app.preview.refresh": "刷新预览",
  "app.preview.viewport.auto": "自适应",
  "app.preview.viewport.desktop": "桌面",
  "app.preview.viewport.tablet": "平板",
  "app.preview.viewport.mobile": "手机",
  "app.preview.viewportAria": "视口宽度",
  "app.preview.demoWidth": "演示加宽",
  "app.preview.autoReload": "自动刷新",
  "app.preview.autoReloadTitle":
    "文件落盘后自动刷新预览画面（使用自带 HMR 的服务可关闭）",
  "app.preview.openExternal": "在外部浏览器打开",
  "app.preview.play": "自动回放",
  "app.preview.pause": "暂停回放",
  "app.preview.replayDisabledTurnRunning":
    "任务运行中暂不可回放，完成后可用",
  "app.preview.replayDisabledAllSkipped":
    "所有步骤已跳过，恢复至少一步后可回放",
  "app.preview.speedSlow": "慢 2.5s",
  "app.preview.speedMedium": "中 1.5s",
  "app.preview.speedFast": "快 0.8s",
  "app.preview.speedAria": "回放步进间隔",
  "app.preview.progressAria": "回放进度",
  "app.preview.backToLive": "回到 LIVE",
  "app.preview.stepCount": "{current} / {total}",
  "app.preview.stepLabel": "第 {step} 步 · {summary}",
  "app.preview.stepFallback": "第 {step} 步",
  "app.preview.hotReload": "Hot Reload",
  "app.preview.skipStep": "跳过此步",
  "app.preview.unskipStep": "恢复此步",
  "app.preview.noUrl": "尚未连接预览地址",
  "app.preview.waiting": "等待本地 dev server…",
  "app.preview.startHint": "启动一个本地 dev server，或在地址栏手动填写本机地址。",
  "app.preview.runningProcesses": "正在运行的后台进程",
  "app.preview.noProcesses": "当前会话还没有后台进程。",
  "app.preview.frameTitle": "实时演播台画面",
  "app.preview.guide.button": "使用说明",
  "app.preview.guide.title": "快速上手实时演播台",
  "app.preview.guide.close": "关闭使用说明",
  "app.preview.guide.step1Title": "连上本地页面",
  "app.preview.guide.step1Body":
    "让 AI 启动项目 dev server（会自动探测本机地址），或在上方地址栏手动填入 http://localhost:...",
  "app.preview.guide.step2Title": "边改边看",
  "app.preview.guide.step2Body":
    "AI 修改文件后画面自动刷新；可按需切换视口宽度，或点击「演示加宽」放大舞台。",
  "app.preview.guide.step3Title": "时间轴回放",
  "app.preview.guide.step3Body":
    "每次文件变更自动留快照，支持拖动进度条或自动回放历史画面，随时点「回到 LIVE」切回最新。",
  "app.preview.guide.promptLabel": "试试对 AI 说",
  "app.preview.guide.promptText":
    "帮我启动这个项目的本地 dev server，方便我在右侧实时演播台里预览效果。",
  "app.preview.guide.copy": "复制",
  "app.preview.guide.copied": "已复制",
  "app.preview.guide.gotIt": "知道了",

  // ══════════════════════════════════════════════════════════════════════════
  // inference.* —— 推理速度遥测面板（实验特性，默认关闭）
  // ══════════════════════════════════════════════════════════════════════════
  "inference.tokPerSec": "tok/s",
  "inference.ttft": "TTFT",
  "inference.outputTokens": "输出 tokens",
  "inference.pureInference": "纯推理耗时",
  "inference.estimated": "~est",
  "inference.estimatedHint": "按启发式估算的 token 数",
  "inference.prefill": "Prefill",
  "inference.decode": "Decode",
  "inference.tool": "Tool",
  "inference.waterfall": "代码 / Token 瀑布",
  "inference.live": "实时",
  "inference.measuring": "待测",
  "inference.emptyHint": "等待推理事件…",
  "inference.waveAria": "吞吐波形",
  "inference.chartAria": "推理速度遥测",

  // ══════════════════════════════════════════════════════════════════════════
  // ui.* —— 通用控件（权限模式）
  // ══════════════════════════════════════════════════════════════════════════
  "ui.mode.normal": "Normal", // [both-en]
  "ui.mode.yolo": "YOLO", // [both-en]
  "ui.mode.unknown": "Mode", // [both-en]
  "ui.mode.aria": "Permission mode: {mode}", // [both-en]
  "ui.mode.unknownValue": "unknown", // [both-en]
  "ui.mode.confirmTitle": "Enable YOLO mode?", // [both-en]
  "ui.mode.confirmSkip": "Skips tool-approval prompts.", // [both-en]
  "ui.mode.confirmSandbox": "Relaxes the OS sandbox to full access.", // [both-en]
  "ui.mode.confirmBlacklist": "Blacklisted commands are still hard-denied.", // [both-en]
  "ui.mode.cancel": "Cancel", // [both-en]
  "ui.mode.confirm": "Confirm YOLO", // [both-en]

  // ══════════════════════════════════════════════════════════════════════════
  // sidebar.*
  // ══════════════════════════════════════════════════════════════════════════
  "sidebar.searchPlaceholder": "搜索会话…",
  "sidebar.workspaces": "工作区",
  "sidebar.toggleSearch": "搜索开关",
  "sidebar.addWorkspace": "添加工作区",
  "sidebar.clearSearch": "清除搜索",
  "sidebar.settings": "设置",
  "sidebar.chooseDirectory": "选择一个目录开始",
  "sidebar.noMatches": "无匹配会话",
  "sidebar.pullToRefresh": "下拉刷新",
  "sidebar.releaseToRefresh": "松手刷新",
  "sidebar.refreshing": "刷新中…",
  "sidebar.refreshOffline": "未连接",
  "sidebar.refreshFailed": "刷新失败",
  "sidebar.pinned": "Pinned", // [both-en]
  "sidebar.collapse": "Collapse", // [both-en]
  "sidebar.expand": "Expand", // [both-en]
  "sidebar.collapsePinned": "Collapse pinned", // [both-en]
  "sidebar.expandPinned": "Expand pinned", // [both-en]
  "sidebar.newThreadHere": "New thread here", // [both-en]
  "sidebar.removeFromList": "Remove from list", // [both-en]
  "sidebar.browse": "Browse…", // [both-en]
  "sidebar.openKanban": "打开看板",
  "sidebar.addKanban": "添加看板",
  "sidebar.removeKanban": "移除看板",
  "sidebar.unlink": "取消关联",
  "sidebar.linkFolder": "关联文件夹…",
  "sidebar.kanbanRow": "看板",
  "sidebar.openKanbanAria": "打开 {name} 的看板",
  "sidebar.group.collapseAria": "折叠分组 {name}",
  "sidebar.group.expandAria": "展开分组 {name}",
  "sidebar.group.descriptionPlaceholder": "（点击添加描述）",
  "sidebar.group.delete": "删除组",
  "sidebar.group.namePlaceholder": "组名",
  "sidebar.group.descriptionFieldPlaceholder": "描述（可选）",
  "sidebar.group.create": "创建",
  "sidebar.group.cancel": "取消",
  "sidebar.group.crossWorkspace": "所选会话不在同一个 workspace，无法归于一组",
  "sidebar.group.newGroupButton": "新建组（{count}）",
  "sidebar.menu.selectedCount": "已选 {count} 个会话",
  "sidebar.menu.tagsAria": "标签",
  "sidebar.menu.noTags": "无标签",
  "sidebar.menu.forkMulti": "创建副本（{count}）",
  "sidebar.menu.fork": "创建副本",
  "sidebar.menu.rename": "重命名",
  "sidebar.menu.pin": "置顶",
  "sidebar.menu.unpin": "取消置顶",
  "sidebar.menu.pinMulti": "置顶（{count}）",
  "sidebar.menu.unpinMulti": "取消置顶（{count}）",
  "sidebar.menu.deleteConfirm": "确定删除选中的 {count} 个会话？",
  "sidebar.menu.deleteMulti": "删除（{count}）",
  "sidebar.menu.delete": "删除",
  "sidebar.driverThreads": "看板会话",
  "sidebar.driverThreadsLabel": "看板会话 ({count})",
  "sidebar.leadAvatar": "更换组长头像",
  "sidebar.newThreadButton": "+ 新建会话",
  "sidebar.missing": "(missing)", // [both-en]
  "sidebar.unreadAria": "Unread", // [both-en]
  "sidebar.unreadTitle": "Unread result", // [both-en]
  "sidebar.pinAria": "Pin thread", // [both-en]
  "sidebar.unpinAria": "Unpin thread", // [both-en]
  "sidebar.pinShort": "Pin", // [both-en]
  "sidebar.unpinShort": "Unpin", // [both-en]
  "sidebar.deleteAria": "Delete thread", // [both-en]
  "sidebar.deleteShort": "Delete", // [both-en]
  "sidebar.resizeAria": "Resize sidebar", // [both-en]
  "sidebar.statusRunning": "Running", // [both-en]
  "sidebar.statusAwaiting": "Awaiting approval", // [both-en]
  "sidebar.statusAria": "Thread status", // [both-en]
  "sidebar.statusStaleTitle": "{label}（可能过期）",
  "sidebar.thread.interruptedTooltip": "上次任务意外中断",

  // ══════════════════════════════════════════════════════════════════════════
  // chat.* —— 转录区、缓存提示、错误条、委派警告、旁支返回条
  // ══════════════════════════════════════════════════════════════════════════
  "chat.imageLoadFailed": "图片读取失败：{error}",
  "chat.loadOlder": "正在加载更早消息…",
  "chat.loadOlderButton": "加载更早消息",
  "chat.scrollToBottom": "回到底部",
  "chat.retry": "重试",
  "chat.cache.syncing": "正在同步…",
  "chat.cache.failed": "内容加载失败 · 可重试",
  "chat.cache.none": "内容未缓存 · 连接断开",
  "chat.cache.offline": "离线内容 · 更新于 {age}",
  "chat.loadingMessages": "正在加载会话内容",
  "chat.state.renderFailed": "这段内容渲染失败",
  "chat.state.loadFailed": "内容加载失败",
  "chat.state.retryHint": "侧栏和输入框还可以用：可以切到其它会话，或重新连接。",
  "chat.delegation.show": "详情",
  "chat.delegation.hide": "收起",
  "chat.error.copy": "复制",
  "chat.error.copied": "已复制",
  "chat.error.close": "关闭",
  "chat.error.dismissAria": "关闭错误提示",
  "chat.interrupted.serverRestarted": "本轮任务因服务重启而意外中断，未全部完成。",
  "chat.interrupted.sidecarExited": "后台服务意外重启，正在进行的任务已中断。",
  "chat.retryCause.idle_stall": "Provider stalled", // [both-en]
  "chat.retryCause.request_timeout": "Provider request timed out", // [both-en]
  "chat.retryCause.rate_limited": "Provider rate limited (429)", // [both-en]
  "chat.retryCause.server_error": "Provider server error (5xx)", // [both-en]
  "chat.retryCause.network_error": "Provider unreachable", // [both-en]
  "chat.retrying": "{cause} — retrying {attempt}/{max}…", // [both-en]
  "chat.side.back": "返回主会话",
  "chat.side.backTitle": "退出旁问并回到主会话：{title}",
  "chat.side.backTitleNoParent": "退出旁问并回到主会话",

  // —— 文本引用与引用侧边聊天（text selection quote） ——
  "chat.quote.addToChat": "添加到对话",
  "chat.quote.askInSideChat": "在侧边聊天中提问",
  "chat.quote.commentPlaceholder": "添加针对这段内容的评论或要求（可选）…",
  "chat.quote.delete": "删除引用",
  "chat.quote.cancel": "取消",
  "chat.quote.save": "保存",
  "chat.quote.removeChip": "移除引用：{preview}",
  "chat.quote.withComment": "已附批注",
  "chat.quote.sourceUnavailable": "原文不在当前视图中，仍可编辑或删除批注",
  "chat.quote.sideTitle": "侧边聊天",
  "chat.quote.sideClose": "关闭侧边聊天",
  "chat.quote.sideQuoteLabel": "引用内容",
  "chat.quote.removeSideQuote": "移除引用",
  "chat.quote.sideInputPlaceholder": "围绕引用内容继续提问…",
  // —— 跨会话来信气泡 ——
  "chat.incoming.leadLabel": "项目组长",
  "chat.incoming.peerAria": "来自会话 {target} 的消息",
  "chat.incoming.jumpToSessionTitle": "跳转到会话：{target}",
  "chat.incoming.jumpToSessionAria": "跳转到发送方会话 {target}",

  // —— 可折叠执行过程 ——
  "chat.turnProcess.working": "正在执行 · 已耗时 {duration}",
  "chat.turnProcess.workingNoTimer": "正在执行",
  "chat.turnProcess.completedWithDuration": "已完成开发工作 · 耗时 {duration}",
  "chat.turnProcess.completedStepsOnly": "查看执行过程（{count} 步）",
  "chat.turnProcess.stepsMeta": "{count} 次工具调用",
  "chat.turnProcess.toggleAria": "展开或收起执行过程",
  "chat.turnProcess.collapseBottom": "收起执行过程",

  // —— 对话轮次时间线（Turn Milestone Rail） ——
  "chat.milestones.navAria": "对话轮次时间线",
  "chat.milestones.header": "对话时间线 · 共 {count} 轮",
  "chat.milestones.latestBadge": "最新",
  "chat.milestones.attachmentFallback": "[附件消息]",
  "chat.milestones.olderHint": "更早对话需向上滚动加载",
  "chat.milestones.itemAria": "跳转到第 {ordinal} 轮：{preview}",

  // ══════════════════════════════════════════════════════════════════════════
  // input.* —— 输入区、模型 / 档位选择、附件 chip
  // ══════════════════════════════════════════════════════════════════════════
  "input.blocked": "这条命令在当前会话不可用",
  "input.placeholder.sideMobile": "旁问 · 输入问题（Enter 换行，点发送）· /back 返回",
  "input.placeholder.sideDesktop": "旁问 · 输入问题（Enter 发送，Shift+Enter 换行）· /back 返回",
  "input.placeholder.mobile": "Type a message… (Enter for newline, tap Send to send)", // [both-en]
  "input.placeholder.desktop": "Type a message… (Enter to send, Shift+Enter for newline)", // [both-en]
  "input.attach": "附加文件",
  "input.runCommand": "执行命令",
  "input.send": "Send", // [both-en]
  "input.stop": "Stop", // [both-en]
  "input.stopping": "停止中…",
  "input.stopUnavailable": "当前未连接到服务，无法停止",
  "input.stopTimeout": "停止请求超时，请重试",
  "input.compacting": "压缩中…",
  "input.removeAttachment": "移除 {name}",
  "input.modelAria": "模型：{label}",
  "input.effortAria": "推理档位：{label}",
  "input.modelNotFound": "模型不存在，可能已被删除",
  "input.link.titleCreate": "添加链接",
  "input.link.titleEdit": "编辑链接",
  "input.link.placeholder": "输入链接地址（如 example.com/doc）",
  "input.link.save": "保存",
  "input.link.cancel": "取消",
  "input.link.open": "打开链接",
  "input.link.unlink": "取消链接",
  "input.link.invalidUrl": "请输入有效的 http(s) 链接",

  // ══════════════════════════════════════════════════════════════════════════
  // status.*
  // ══════════════════════════════════════════════════════════════════════════
  "status.repair": "重新配对",
  "status.persistent": "∞ Persistent", // [both-en]
  "status.sleeping": "∞ Sleeping", // [both-en]
  "status.sleepingFor": "∞ Sleeping — {seconds}s", // [both-en]
  "status.sleepingWithReason": "∞ Sleeping — {seconds}s ({reason})", // [both-en]
  "status.cwdCopy": "复制路径",
  "status.cwdCopied": "已复制",
  "status.cwdReveal": "在文件管理器中显示",
  "status.usageAria": "Token usage details", // [both-en]
  "status.usageIn": "in", // [both-en]
  "status.usageCache": "cache", // [both-en]
  "status.usageOut": "out", // [both-en]
  "status.sr.fallback": "{input} in / {output} out", // [both-en]
  "status.sr.withSubagents":
    "{input} cumulative input / {cacheRead} cumulative cache read / {output} cumulative output, including subagents, {count} subagents", // [both-en]
  "status.sr.plain":
    "{input} cumulative input / {cacheRead} cumulative cache read / {output} cumulative output", // [both-en]

  // ══════════════════════════════════════════════════════════════════════════
  // search.*
  // ══════════════════════════════════════════════════════════════════════════
  "search.aria": "会话内搜索",
  "search.inputAria": "查找文本",
  "search.placeholder": "在会话中查找",
  "search.noResults": "无结果",
  "search.prev": "上一个",
  "search.next": "下一个",
  "search.close": "关闭查找",

  // ══════════════════════════════════════════════════════════════════════════
  // env.* —— 环境切换器
  // ══════════════════════════════════════════════════════════════════════════
  "env.switch": "切换环境",
  "env.local": "本机",
  "env.manage": "管理服务器...",
  "env.dot.connected": "已连接",
  "env.dot.busy": "连接中",
  "env.dot.offline": "已断开",
  "env.dot.error": "连接失败",
  "env.pendingAria": "{count} 个待审批",

  // ══════════════════════════════════════════════════════════════════════════
  // home.* —— 空会话首页（无历史消息时的居中主区）
  // ══════════════════════════════════════════════════════════════════════════
  "home.headline": "开始构建你的想法",
  "home.workspace.pick": "选择工作区…",
  "home.workspace.aria": "选择工作区",
  "home.workspace.browse": "浏览其他文件夹…",
  "home.workspace.remoteBadgeAria": "远程服务器 {label}",
  "sidebar.addLocalFolder": "添加本地文件夹…",
  "sidebar.browseRemoteServer": "从 {label} 选择文件夹…",
  "sidebar.manageRemoteServers": "管理远程服务器…",
  "sidebar.addRemoteWorkspace": "添加远程工作区…",
  "sidebar.disconnectServer": "断开服务器连接",
  "sidebar.remoteConnecting": "正在连接 {label}…",
  "sidebar.remoteOffline": "未连接到 {label}",
  "sidebar.remoteConnect": "连接",
  "sidebar.remoteInstalling": "正在安装远端组件（{label}）…",
  "sidebar.remoteError": "连接失败：{error}",
  "sidebar.remoteErrorGeneric": "连接失败",
  "sidebar.remoteRetry": "重试",
  "sidebar.remoteTrustHost": "信任主机",
  "sidebar.remoteOpenSettings": "打开远程设置",
  "sidebar.remoteWorkspaceAria": "{label} 上的远程工作区 {name}",
  "home.draftRemoteImageUnsupported":
    "新建会话草稿态暂不支持从手机上传图片，请先发送消息创建会话后再添加图片",

  // ══════════════════════════════════════════════════════════════════════════
  // updater.* —— 侧边栏右下角自动更新按钮
  // ══════════════════════════════════════════════════════════════════════════
  "updater.available": "下载新版本",
  "updater.availableAria": "下载新版本 v{version}",
  "updater.availableTitle": "发现新版本 v{version}，点击下载并重启更新",
  "updater.availableTitleWithNotes": "发现新版本 v{version}：{notes}",
  "updater.downloading": "{percent}%",
  "updater.downloadingUnknown": "下载中",
  "updater.downloadingTitle": "正在下载 v{version}...",
  "updater.installing": "安装中…",
  "updater.installingTitle": "正在安装 v{version} 并准备重启...",
  "updater.retry": "重试更新",
  "updater.errorTitle": "更新 v{version} 失败：{error}（点击重试）",
  "updater.confirmTitle": "有会话正在运行",
  "updater.confirmBody":
    "当前有 {count} 个会话正在运行，立即更新将中断这些任务并重启应用。",
  "updater.confirmCancel": "取消",
  "updater.confirmProceed": "立即更新",
} as const;
