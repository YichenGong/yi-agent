import "../../src/index.css";
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { SettingsRuntimeTab } from "../../src/components/SettingsRuntimeTab";
import { setActiveLocale, type Locale } from "../../src/lib/i18n";
import type { RuntimeSettingsCall } from "../../src/lib/runtimeSettings";

const MOCK_FIELDS = [
  {
    key: "agent.max_turns",
    group: "agent",
    label: "最大轮次",
    type: "number",
    value: 800,
    default: "5000",
    description: "一次对话里 agent 最多执行的轮数",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "agent.max_direct_children",
    group: "agent",
    label: "直接子 agent 上限",
    type: "number",
    value: null,
    default: "8",
    description: "一个 agent 可同时拥有的未终止直接子 agent 数",
    options: [],
    min: 1,
    max: 65535,
  },
  {
    key: "agent.max_resident_subagents",
    group: "agent",
    label: "常驻子 agent 容量",
    type: "number",
    value: null,
    default: "64",
    description: "本 daemon 可常驻的子 agent 数；根 agent 不占额度",
    options: [],
    min: 1,
    max: 65535,
  },
  {
    key: "agent.system_prompt",
    group: "agent",
    label: "系统提示词",
    type: "text",
    value: "回复保持简洁，优先给出可执行命令与验证结果。",
    default: "",
    description: "覆盖默认系统提示词；留空表示用默认",
    options: [],
    min: null,
    max: null,
  },
  {
    key: "agent.skills_catalog_budget",
    group: "agent",
    label: "技能目录预算（字节）",
    type: "number",
    value: null,
    default: "8192",
    description: "注入系统提示词的技能目录上限；超出时按策略截断或询问",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "compact.ratio",
    group: "compact",
    label: "压缩触发占比（%）",
    type: "number",
    value: 75,
    default: "80",
    description: "上下文占用达到这个百分比时触发自动压缩",
    options: [],
    min: 1,
    max: 100,
    host_source: "environment",
    host_value: 70,
  },
  {
    key: "compact.user_budget_tokens",
    group: "compact",
    label: "压缩保留用户 token",
    type: "number",
    value: null,
    default: "20000",
    description: "压缩时保留的真实用户输入 token 数",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "compact.tool_budget_tokens",
    group: "compact",
    label: "压缩保留工具 token",
    type: "number",
    value: null,
    default: "12000",
    description: "压缩时保留的完整工具交互 token 数",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "tui.notifications",
    group: "tui",
    label: "终端通知",
    type: "select",
    value: "true",
    default: "true",
    description: "回合完成或等待批准时发送终端通知；空表示用默认（开）",
    options: ["true", "false"],
    min: null,
    max: null,
  },
  {
    key: "tui.terminal_title",
    group: "tui",
    label: "终端标题",
    type: "select",
    value: null,
    default: "true",
    description: "在终端标签页标题里显示项目名与运行状态；空表示用默认（开）",
    options: ["true", "false"],
    min: null,
    max: null,
  },
  {
    key: "tui.notification_method",
    group: "tui",
    label: "通知协议",
    type: "select",
    value: "osc9",
    default: "auto",
    description: "auto 按终端自动选择；osc9 带正文，bel 只响铃",
    options: ["auto", "osc9", "bel"],
    min: null,
    max: null,
  },
  {
    key: "tui.notification_condition",
    group: "tui",
    label: "通知触发条件",
    type: "select",
    value: null,
    default: "unfocused",
    description: "unfocused 只在窗口失焦时发；always 总是发",
    options: ["unfocused", "always"],
    min: null,
    max: null,
  },
  {
    key: "startup.sandbox",
    group: "startup",
    label: "默认沙箱档位",
    type: "select",
    value: null,
    default: "workspace-write",
    description: "启动时的文件写入沙箱；空表示用默认档位",
    options: ["read-only", "workspace-write", "danger-full-access"],
    min: null,
    max: null,
  },
  {
    key: "power.prevent_idle_sleep",
    group: "power",
    label: "干活期间防止休眠",
    type: "select",
    value: null,
    default: "true",
    description:
      "有网且（插电 或 有活在跑）时阻止系统空闲休眠；条件消失后按「保活窗口」再等一段时间",
    options: ["true", "false"],
    min: null,
    max: null,
  },
  {
    key: "power.idle_grace_minutes",
    group: "power",
    label: "条件消失后再保活多久（分钟）",
    type: "number",
    value: null,
    default: "15",
    description:
      "有网且（插电 或 有活在跑）的条件消失后，继续阻止休眠这么久；范围 1–120",
    options: [],
    min: 1,
    max: 120,
  },
  {
    key: "power.remote_touch_minutes",
    group: "power",
    label: "远端交互有效窗口（分钟）",
    type: "number",
    value: null,
    default: "5",
    description:
      "手机等远端客户端最近一次请求在这么久之内，仍算作有活在跑；不得大于上面的保活窗口。范围 1–60",
    options: [],
    min: 1,
    max: 60,
  },
];

const mockCall: RuntimeSettingsCall = async (method) => {
  if (method === "settings/read") {
    return {
      live_apply_version: 1,
      path: "/Users/demo/.yi-agent/settings.json",
      fields: MOCK_FIELDS,
    };
  }
  return { ok: true, live_apply_version: 1, changed_keys: [] };
};

/**
 * fixture 外壳：`SettingsRuntimeTab` 走 `useI18n()` 的模块级回退，切 locale 需要
 * 一次重挂才重新求值文案。`probe.locale("en")` 供 shot-mjs 的 `--probe` 调用。
 */
function Fixture() {
  const [mount, setMount] = useState(0);
  const [locale, setLocale] = useState<Locale>("zh-CN");
  Object.assign(window, {
    probe: {
      locale(next: Locale) {
        setActiveLocale(next);
        setLocale(next);
        setMount((v) => v + 1);
      },
    },
  });
  return (
    <div
      key={`${locale}-${mount}`}
      data-locale={locale}
      className="mx-auto min-h-screen max-w-2xl bg-panel text-fg"
    >
      <SettingsRuntimeTab call={mockCall} />
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
