/**
 * 通用文案：跨领域的动作/状态短词（`common.ok` 等），加上 `lib/` 纯函数里
 * 出现的用户可见文本（`common.<domain>.*`）。
 *
 * 为什么拆成这个文件：前端国际化按领域分批推进，几个任务并行改各自的模块；
 * 共用一个大文件会让每次并行都在同两个文件上解冲突。领域模块各管一段前缀
 * （见 `i18n-conventions.md`），`zh-CN.ts` 只负责拼装。
 *
 * 所有 zh 值必须与迁移前的内联字符串**逐字节相同**——既有测试以它们为回归基线。
 * 刻意不翻译：用户消息、项目路径、模型 ID、工具原始输出、后端原始报错、
 * 斜杠命令名（`/clear` 等）、品牌名 `Yi-Agent`。
 */

export const zhCommon = {
  // —— 跨领域动作与状态 ——
  "common.ok": "确定",
  "common.cancel": "取消",
  "common.save": "保存",
  "common.delete": "删除",
  "common.close": "关闭",
  "common.retry": "重试",
  "common.copy": "复制",
  "common.copied": "已复制",
  "common.loading": "加载中…",
  "common.search": "搜索",
  "common.refresh": "刷新",
  "common.none": "无",
  "common.unknown": "未知",
  "common.enabled": "已开启",
  "common.disabled": "已关闭",
  "common.itemCount": "共 {count} 项",

  // —— 时间 ——
  "common.time.unknown": "未知",
  "common.time.justNow": "刚刚",
  "common.time.minutesAgo": "{count} 分钟前",
  "common.time.hoursAgo": "{count} 小时前",
  "common.time.daysAgo": "{count} 天前",

  // —— 颜色标签 ——
  "common.color.red": "红",
  "common.color.orange": "橙",
  "common.color.yellow": "黄",
  "common.color.green": "绿",
  "common.color.blue": "蓝",
  "common.color.purple": "紫",

  // —— 错误 / 预检 ——
  "common.error.imageReadFailed": "无法读取文件：{name}",
  "common.error.heicTranscode":
    "无法转码 HEIC 图片「{name}」：当前设备不能在浏览器里解码 HEIC。请在系统相册里把它导出为 JPEG 后重试。",
  "common.error.transcodedTooLarge":
    "转码后的图片「{name}」超过 {limit} MB 上限（约 {size} MB）；请先把它裁小或降低分辨率后重试。",
  "common.error.webSearchTestFailed": "测试失败：响应无法解析",

  // —— 连接 ——
  "common.conn.disconnected": "与电脑的连接已断开，正在自动重连，无需操作。",
  "common.conn.noComputer": "电脑端未连接。请确认桌面端 App 已打开，连上后会自动恢复。",
  "common.conn.connected": "已连接",
  "common.conn.connecting": "正在连接…",
  "common.conn.exited": "已断开，正在重连…",
  "common.conn.failed": "连接失败，正在重试…",

  // —— 斜杠命令 ——
  "common.slash.clear": "清空对话上下文",
  "common.slash.compact": "压缩对话历史",
  "common.slash.fork": "从当前会话分叉出一个新副本（需会话空闲）",
  "common.slash.config": "显示当前配置",
  "common.slash.usage": "查看 token 用量与上下文占用",
  "common.slash.context": "查看当前上下文占用与组成",
  "common.slash.help": "显示帮助信息",
  "common.slash.side": "打开临时旁问（基于创建时上下文，只读）",
  "common.slash.back": "从旁问返回主会话",
  "common.slash.sideClose": "关闭当前旁问",
  "common.slash.persistent": "开启/关闭当前会话的长跑持久模式",
  "common.slash.group.session": "会话",
  "common.slash.group.side": "旁问",
  "common.slash.group.status": "状态",
  "common.slash.group.help": "帮助",
  "common.slash.noArgs": "{command} 不接受参数",

  // —— 工具摘要 ——
  "common.tool.askLead": "向组长发消息：{message}",
  "common.tool.leadCreateThread": "创建会话",
  "common.tool.leadCreateThreadWithTitle": "创建会话：{title}",
  "common.tool.leadSendMessage": "向会话发消息",
  "common.tool.leadSendMessageWithBody": "向会话发消息：{message}",
  "common.tool.leadCloseThread": "关闭会话",
  "common.tool.leadCloseThreadWithId": "关闭会话：{id}",
  "common.tool.leadDeleteThread": "删除会话",
  "common.tool.leadDeleteThreadWithId": "删除会话：{id}",
  "common.tool.listSessions": "查看可对话会话",
  "common.tool.listSessionsInProject": "查看会话（{project}）",
  "common.tool.sendToSession": "向会话发消息",
  "common.tool.sendToSessionWithBody": "向会话发消息：{message}",

  // —— 配对修复 ——
  "common.repair.deviceRemoved": "此设备已被桌面移除，请重新配对",

  // —— 首启引导 ——
  "common.onboarding.missingProvider": "未选择 API 格式",
  "common.onboarding.missingModel": "未设置模型标识",
  "common.onboarding.invalidApiUrl": "API 地址格式不正确",
  "common.onboarding.missingApiKey": "未设置 API 密钥",

  // —— 用量卡片 ——
  "common.usage.titleTotals": "Token 用量",
  "common.usage.titleSnapshot": "本轮用量",

  // —— 技能 ——
  "common.skills.scope.project": "项目",
  "common.skills.scope.user": "用户",
  "common.skills.scope.system": "系统内置",

  // —— 模型选择 ——
  "common.models.followDefault": "跟随全局默认",
  "common.models.followDefaultWith": "跟随全局默认 · {model}",
  "common.models.effortAuto": "自动",
  "common.models.effortAutoWith": "自动（{effort}）",
  "common.models.effortUnsupported": "{effort}（该模型不支持）",
  "common.models.role.explore": "代码搜索、调研与信息收集",
  "common.models.role.plan": "方案设计、拆解与架构权衡",
  "common.models.role.coding": "代码编写、修改与调试实现",
  "common.models.role.review": "代码审校、风险检查与验收",
  "common.models.role.chore": "日常运维、清理与机械性整理",

  // —— 附件 ——
  "common.attach.unsupportedType": "不支持的文件类型：{ext}",
  "common.attach.unsupportedTypeNoExt": "不支持的文件类型：（无扩展名）",
  "common.attach.unsupportedImageType": "不支持的图片类型：{ext}",
  "common.attach.unsupportedImageTypeNoExt": "不支持的图片类型：（无扩展名）",
  "common.attach.tooLargeFile": "文件超过 50 MB 上限",
  "common.attach.tooLargeImage": "图片超过 20 MB 上限",

  // —— 看板 ——
  "common.kanban.column.queued": "排队中",
  "common.kanban.column.doing": "进行中",
  "common.kanban.column.needDecision": "待处理",
  "common.kanban.column.done": "已完成",
  "common.kanban.status.merging": "合并中",
  "common.kanban.status.mergeQueuedPosition": "合并队列 #{position}",
  "common.kanban.status.mergeQueued": "合并排队中",
  "common.kanban.status.preQueued": "待入队",
  "common.kanban.status.queued": "排队中",
  "common.kanban.status.waitingDeps": "等待前置",
  "common.kanban.status.depFailed": "前置已失败",
  "common.kanban.status.depCancelled": "前置已取消",
  "common.kanban.status.depMissing": "前置已删除",
  "common.kanban.status.depAbnormal": "前置异常",
  "common.kanban.status.runningStale": "执行中 · 已失联",
  "common.kanban.status.running": "执行中",
  "common.kanban.status.needsYou": "需要处理",
  "common.kanban.status.awaitingMerge": "待合并",
  "common.kanban.status.done": "已完成",
  "common.kanban.status.failed": "失败",
  "common.kanban.status.cancelled": "已取消",
  "common.kanban.status.doingStale": "进行中 · 已失联",
  "common.kanban.status.doing": "进行中",

  // —— 子 agent 状态 ——
  "common.subagent.state.queued": "排队中",
  "common.subagent.state.running": "运行中",
  "common.subagent.state.waitingForResource": "等待资源",
  "common.subagent.state.waitingForPermission": "等待授权",
  "common.subagent.state.waitingForChildren": "等待子任务",
  "common.subagent.state.paused": "已暂停",
  "common.subagent.state.completed": "已完成",
  "common.subagent.state.completedNoChanges": "已完成，无变更",
  "common.subagent.state.blocked": "已阻塞",
  "common.subagent.state.stalled": "已停滞",
  "common.subagent.state.timedOut": "已超时",
  "common.subagent.state.budgetExhausted": "预算耗尽",
  "common.subagent.state.failed": "失败",
  "common.subagent.state.cancelled": "已取消",
  "common.subagent.state.recoveryRequired": "需要恢复",
  "common.subagent.state.unknown": "状态未知",

  // —— 后台进程 ——
  "common.process.starting": "启动中",
  "common.process.running": "运行中",
  "common.process.ready": "就绪",
  "common.process.exited": "已退出",
  "common.process.killed": "已终止",
  "common.process.failedToStart": "启动失败",
  "common.process.abnormalExit": "异常退出",

  // —— 灵动岛 ——
  "common.island.wing.runningCount": "{count} 运行",
  "common.island.wing.awaitingCount": "{count} 待审",
  "common.island.wing.finishedCount": "{count} 完成",
  "common.island.aria.runningAwaiting": "{running} 个运行中，{awaiting} 个待审批",
  "common.island.aria.runningFinishedFailed":
    "{running} 个运行中，{finished} 个已完成（含失败）",
  "common.island.aria.runningFinished": "{running} 个运行中，{finished} 个已完成",
  "common.island.aria.running": "{running} 个运行中",
  "common.island.aria.awaiting": "{awaiting} 个待审批",
  "common.island.aria.finishedFailed": "{finished} 个已完成（含失败）",
  "common.island.aria.finished": "{finished} 个已完成",

  // —— 旁问 ——
  "common.side.blocked.attachments": "先处理待发附件",
  "common.side.blocked.commandInSide": "旁问里不能执行 /{command}，先返回主会话",
  "common.side.blocked.readonlyClose": "只读设备不能关闭旁问",
  "common.side.blocked.unsupported": "当前宿主不支持旁问",
  "common.side.blocked.nested": "旁问里不能再次发起旁问",
  "common.side.blocked.readonlyOpen": "只读设备不能发起旁问",
  "common.side.blocked.notConnected": "还没有连上，无法发起旁问",
  "common.side.blocked.noParent": "先打开一条会话，再发起旁问",
  "common.side.closed.userClosed": "这条旁问已关闭",
  "common.side.closed.expired": "这条旁问因长时间空闲已关闭",
  "common.side.closed.parentCleared": "父会话被清空，这条旁问已关闭",
  "common.side.closed.parentDeleted": "父会话被删除，这条旁问已关闭",
  "common.side.closed.hostShutdown": "宿主已退出，这条旁问已关闭",
  "common.side.closed.clientDisconnected": "连接已断开，这条旁问已关闭",
  "common.side.closed.featureDisabled": "旁问功能已关闭，这条旁问已关闭",
  "common.side.closed.resourceLost": "旁问依赖的资源已失效，这条旁问已关闭",
  "common.side.closed.unknown": "这条旁问已关闭（{reason}）",
  "common.side.closeUnconfirmed": "旁问关闭未确认，可稍后重试",
  "common.side.busy": "旁问正在回答，请等待本轮结束或按 Esc 停止",
  "common.side.disconnectedCannotAsk": "连接已断开，无法提问",

  // —— 图片占位 ——
  "common.image.placeholder": "图片",
  "common.image.strippedNote": "[{label}内容未包含在快照中]",

  // —— 杂项 ——
  "common.misc.runningSessions": "{count} 个会话运行中",
  "common.misc.runningAgents": "{count} 个智能体运行中",
  "common.misc.runningSessionsAndAgents": "{sessions}，共 {agents}",
  "common.misc.remoteCannotSetSidecar": "远程客户端不支持配置本机侧车",
  "common.misc.transcriptStalled": "阅读位置暂时无法定位，可点击重定位",
  "common.misc.fontScale.small": "小",
  "common.misc.fontScale.standard": "标准",
  "common.misc.fontScale.large": "大",
  "common.misc.delegation.unavailable": "当前会话暂无法委派子 agent",
  "common.misc.delegation.authorityDenied": "运行环境拒绝了当前会话的委派权限",
  "common.misc.delegation.sessionClosed": "当前会话已关闭，无法委派子 agent",
  "common.misc.delegation.stale": "当前会话的委派连接已失效，将在下一回合重试",
  "common.misc.delegation.unknown": "子 agent 委派状态异常",
  "common.misc.superpowersInstallPrompt":
    "请帮我安装 Superpowers 技能集到 `~/.yi-agent/skills/`，步骤如下：\n1. 使用 `git clone --depth 1 https://github.com/obra/superpowers.git /tmp/superpowers-install` 克隆仓库（若临时目录已存在先清理）；\n2. 确保 `~/.yi-agent/skills` 目录存在，将 `/tmp/superpowers-install/skills/` 下的全部子目录复制到 `~/.yi-agent/skills/`；\n3. 清理 `/tmp/superpowers-install` 临时目录；\n4. 检查 `~/.yi-agent/skills/` 下已包含 `brainstorming` 和 `writing-plans`，向我简短汇报已安装的技能列表，并提醒下一轮对话即可生效。",
  "common.misc.trace.blankText": "消息不能为空",
  "common.misc.trace.queued": "消息已入队",
  "common.misc.trace.cancelSubmitted": "取消请求已提交",
  "common.misc.trace.nothingToCancel": "该任务当前没有可取消的子任务。",
  "common.misc.trace.confirmationExpired": "取消确认已失效，请重新预览后再确认。",
  "common.misc.trace.cancelFailed": "取消失败，请重新预览后再试。",
  "common.misc.trace.cancelFailedDetail": "{base}（{detail}）",
  "common.misc.trace.waitingMessage": "仍在等待服务端确认，结果尚未返回。",
  "common.misc.trace.waitingPreview": "预览请求尚未返回，结果尚未确定。",
  "common.misc.trace.waitingConfirm": "取消请求尚未返回，结果尚未确定。",
  "common.slash.sideUsage": "[问题]",
  "common.slash.persistentUsage": "[on|off]",
  "common.image.missingUploadId": "image/upload/begin 的响应缺少 uploadId",
  "common.image.missingCommittedPath": "image/upload/commit 的响应缺少 path",
} as const;

export type CommonMessageKey = keyof typeof zhCommon;
