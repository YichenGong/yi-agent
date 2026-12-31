/**
 * Screenshot fixture for the redesigned Settings dialog and the standalone
 * pairing screen.
 *
 * It mounts the **real** `SettingsDialog` (sidebar + header breadcrumb + the
 * eleven `Settings*Tab` panels, including `RemoteSettings` and
 * `SettingsRemoteTab`) and the real `PairingScreen`, against `src/index.css`
 * with canned data. Nothing here re-creates markup: every pixel in the capture
 * comes from `src/components/`.
 *
 * The fixture plays the **desktop (Tauri) host**: `window.__TAURI_INTERNALS__`
 * is installed (without it `isTauriRuntime()` is false and the 「远程访问」 tab —
 * the page this verification is mostly about — is filtered out of `visibleTabs`),
 * and `AppServices` is provided through `AppServicesProvider` because
 * `SettingsDialog` takes every seam from that context and throws without it.
 *
 * Hook name for this fixture: `window.probe`.
 *
 *   probe.select(id)        Switch the visible tab. Ids: general, features,
 *                           runtime, remote, models, skills, mcp, websearch,
 *                           kanban, tags, flags. (On the mobile layout a tab
 *                           that is not in `visibleTabs` — e.g. `remote`, which
 *                           mobile deliberately hides — falls back to the
 *                           category list, exactly like a real open does.)
 *   probe.mobile(on)        Mobile layout: the `isMobile` prop **and**
 *                           `<html data-mobile="true|false">` (the value the
 *                           app's `useIsMobile()` writes). `on=false` restores
 *                           desktop.
 *   probe.page(name)        "settings" (default) or "pairing" (standalone
 *                           `PairingScreen`).
 *   probe.scenario(name)    "servers" (default, three SSH servers in different
 *                           states) or "empty" (no SSH server + the add-server
 *                           form opened through `autoAddRemoteServer`).
 *   probe.pairing(name)     "repair" (default: prefilled relay URL, notice
 *                           banner, ghost «返回») or "fresh" (first launch).
 *   probe.mint()            Click 「生成配对码」 and wait for the QR <img>; the
 *                           QR only renders once a code exists *and* the relay
 *                           URL is non-empty.
 *   probe.focus(selector)   Focus the first element matching `selector`, for
 *                           the input focus-state capture.
 *   probe.scrollTo(selector) Scroll the settings panel so `selector` is in view
 *                           (the dialog is capped at `max-h-[760px]`, so the
 *                           「远程访问」 page's relay/QR/device cards are below
 *                           the fold in a 1280x800 capture).
 *   probe.align(selectors)  Assert every selector's box starts at the same left
 *                           edge (<=1px spread); throws with the boxes if not.
 *   probe.state()           Current probe state (debugging aid).
 *
 * Theme is not a probe: `--theme dark|light` sets `<html data-theme>` and this
 * fixture mirrors it into the `theme` prop (a MutationObserver), so the
 * 「通用」 tab's segmented control agrees with the palette on screen.
 */
import "../../src/index.css";

import { useCallback, useEffect, useMemo, useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { PairingScreen } from "../../src/components/PairingScreen";
import {
  SettingsDialog,
  type SettingsTabId,
} from "../../src/components/SettingsDialog";
import type { FlagRow } from "../../src/components/SettingsFlagsTab";
import {
  AppServicesProvider,
  type AppServices,
} from "../../src/contexts/AppServicesContext";
import { ClientRegistry } from "../../src/lib/clientRegistry";
import type { KanbanConcurrencySettings } from "../../src/lib/kanbanSettings";
import type { RpcClient } from "../../src/lib/rpc";
import { SubagentRailStore } from "../../src/lib/subagents";
import type { Theme } from "../../src/lib/theme";
import { ThreadStore } from "../../src/lib/threadStore";
import { useIsMobile } from "../../src/lib/useIsMobile";
import type { RemoteInvoke, RemoteServerView } from "../../src/RemoteSettings";

// ---------------------------------------------------------------------------
// Host: pretend to be the Tauri desktop shell.
// ---------------------------------------------------------------------------

/**
 * `isTauriRuntime()` keys off `window.__TAURI_INTERNALS__`. It must exist before
 * the first render of `SettingsDialog` (its `visibleTabs` filter calls it during
 * render). The module-level `applyHostDataset()` already ran while importing
 * `platform.ts` (module bodies run before this one), so it wrote `web`; rewrite
 * the attribute to what the real desktop shell leaves behind.
 */
(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
document.documentElement.dataset.host = "tauri";

// ---------------------------------------------------------------------------
// Canned data
// ---------------------------------------------------------------------------

/** Three servers, three different states: connected / error / disconnected. */
const SERVERS: RemoteServerView[] = [
  {
    id: "build-box",
    label: "构建机",
    host: "dev@build-box",
    port: 2222,
    remote_arch: "x86_64-unknown-linux-gnu",
    binary_version: "0.1.10",
    workspaces: ["/srv/yi-agent/docs", "/srv/yi-agent/web"],
  },
  {
    id: "gpu-box",
    label: "GPU 训练机",
    host: "dev@gpu-box",
    port: 22,
    remote_arch: "aarch64-unknown-linux-gnu",
    binary_version: "0.1.9",
  },
  {
    id: "edge-01",
    label: "边缘节点",
    host: "ops@edge-01",
    port: null,
    remote_arch: null,
    binary_version: null,
  },
];

/**
 * `remote_status` slots. `edge-01` is intentionally absent: a server with no slot
 * row is the "disconnected" case (the panel's own default), which is what the
 * third card in the capture shows.
 */
const SLOTS = {
  "build-box": { status: "connected" },
  "gpu-box": {
    status: "error",
    lastError: "ssh: connect to host gpu-box port 22: Connection refused",
  },
};

const DEVICES = [
  {
    id: "dev-8f21",
    name: "宫一尘的 iPhone",
    scope: "Control",
    created_at: 1767225600,
    last_seen_at: 1767312000,
  },
  { id: "dev-3c07", name: "iPad mini", scope: "Read", created_at: 1767139200 },
];

const PAIR_CODE = "482917";

const WEBSEARCH = {
  enabled: true,
  active_engine: "bocha",
  path: "/Users/demo/.yi-agent/websearch.json",
  engines: {
    bocha: {
      api_key_masked: "••••1234",
      has_key: true,
      base_url: "https://api.bocha.cn/v1",
      count: 25,
      freshness: "noLimit",
    },
  },
};

const MODELS = {
  models: [
    {
      name: "claude-sonnet",
      provider: "anthropic",
      api_url: "https://api.anthropic.com/v1",
      model: "claude-sonnet-4-5",
      has_key: true,
      api_key_masked: "••••9f2c",
    },
    {
      name: "qwen-local",
      provider: "openai",
      api_url: "http://127.0.0.1:8000/v1",
      model: "qwen3-coder-30b",
      has_key: false,
      api_key_masked: "",
    },
  ],
  default_model: "claude-sonnet",
  subagent_model: null,
  effective: {
    source: "catalog",
    model_ref: "claude-sonnet",
    provider: "anthropic",
    api_url: "https://api.anthropic.com/v1",
    model: "claude-sonnet-4-5",
    has_key: true,
    api_key_masked: "••••9f2c",
  },
};

const SKILLS = {
  groups: [
    {
      scope: "project",
      skills: [
        {
          name: "reclaim-worktree",
          description: "回收已合入 main 的 worktree，释放磁盘。",
          path: "/srv/yi-agent/.yi-agent/skills/reclaim-worktree/SKILL.md",
        },
        {
          name: "ui-screenshot",
          description: "用无头 Chrome 截桌面 UI，验证布局与主题。",
          path: "/srv/yi-agent/.yi-agent/skills/ui-screenshot/SKILL.md",
        },
      ],
    },
    {
      scope: "user",
      skills: [
        {
          name: "report-to-user",
          description: "汇报进展、结论与计划时的默认风格。",
          path: "/Users/demo/.yi-agent/skills/report-to-user/SKILL.md",
        },
      ],
    },
    {
      scope: "system",
      skills: [
        {
          name: "skill-creator",
          description: "创建或更新一个 skill。",
          path: "/Users/demo/.yi-agent/skills/.system/skill-creator/SKILL.md",
        },
      ],
    },
  ],
  roots: {
    project: "/srv/yi-agent/.yi-agent/skills",
    user: "/Users/demo/.yi-agent/skills",
    system: "/Users/demo/.yi-agent/skills/.system",
  },
};

const SKILL_BODY = "# report-to-user\n\n汇报默认简洁：先说问题与收益，再列证据。\n";

const MCP = {
  configured: true,
  path: "/srv/yi-agent/.yi-agent/mcp.json",
  enabled: true,
  servers: [
    {
      name: "filesystem",
      kind: "stdio",
      enabled: true,
      command: "npx",
      args: ["-y", "@modelcontextprotocol/server-filesystem", "/srv/yi-agent"],
      env_keys: ["DEBUG"],
      header_keys: [],
      tools: [
        { name: "read_file", description: "读取一个文件", read_only: true },
        { name: "write_file", description: "写入一个文件", read_only: false },
      ],
      tool_count: 2,
      read_only_count: 1,
    },
    {
      name: "github",
      kind: "http",
      enabled: false,
      command: null,
      args: [],
      env_keys: [],
      header_keys: ["Authorization"],
      url: "https://mcp.example.com/github",
      tools: null,
      tool_count: 0,
      read_only_count: 0,
    },
  ],
};

const RUNTIME = {
  live_apply_version: 1,
  revision: "rev-7f3a",
  snapshot_origin: "current",
  health: { state: "healthy", code: null, invalid_keys: [] },
  path: "/Users/demo/.yi-agent/settings.json",
  fields: [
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
      key: "tui.notifications",
      group: "tui",
      label: "终端通知",
      type: "select",
      value: "true",
      default: "true",
      description: "回合完成或等待批准时发送终端通知",
      options: ["true", "false"],
      min: null,
      max: null,
    },
  ],
};

const KANBAN: KanbanConcurrencySettings = {
  default_max_tasks: 3,
  windows: [
    { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
    { days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 8 },
  ],
  auto_merge: true,
  effective_limit: 5,
  running_sessions: 2,
};

const FLAGS: FlagRow[] = [
  {
    name: "streaming_coalesce",
    summary: "合并流式增量再推送，降低 UI 抖动",
    enabled: true,
    expires_on: "2027-06-30",
    source: "flags.json",
  },
  {
    name: "tool_call_batching",
    summary: "把同一回合的 toolCall 事件批量下发",
    enabled: false,
    expires_on: "",
    source: "default",
  },
];

const PROJECTS = ["/srv/yi-agent", "/Users/demo/notes"];

// ---------------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------------

function makeInvoke(scenario: Scenario): RemoteInvoke {
  const invoke = async <T,>(command: string): Promise<T> => {
    let answer: unknown = null;
    switch (command) {
      case "remote_enabled":
        answer = true;
        break;
      case "remote_list":
        answer = { enabled: true, servers: scenario === "empty" ? [] : SERVERS };
        break;
      case "remote_status":
        answer = { slots: scenario === "empty" ? {} : SLOTS };
        break;
      default:
        answer = null;
    }
    return answer as T;
  };
  return invoke;
}

function makeRpcCall(): AppServices["rpcCall"] {
  const call = async (method: string): Promise<unknown> => {
    switch (method) {
      case "pair/create":
        return { code: PAIR_CODE, expires_in: 300 };
      case "device/list":
        return { devices: DEVICES };
      case "websearch/get":
        return WEBSEARCH;
      case "websearch/test":
        return { ok: true, message: "搜索测试通过", elapsed_ms: 42 };
      case "model/list":
        return MODELS;
      case "skill/list":
        return SKILLS;
      case "skill/read":
        return { body: SKILL_BODY };
      case "mcp/list":
      case "mcp/set":
        return MCP;
      case "settings/read":
        return RUNTIME;
      case "settings/write":
        return { ok: true, live_apply_version: 1, changed_keys: [] };
      default:
        return {};
    }
  };
  // `RpcCall` is generic (`<T>(method, params) => Promise<T>`); a resolver that
  // answers with plain objects cannot be assigned without the usual assertion.
  return call as unknown as AppServices["rpcCall"];
}

/** One `AppServices` object per SSH scenario (identity changes with it, so the
 * remote panel refetches; `invoke` is read inside `RemoteSettings.refresh`). */
function makeServices(scenario: Scenario): AppServices {
  return {
    store: new ThreadStore(),
    railStore: new SubagentRailStore(),
    registry: new ClientRegistry<RpcClient>(),
    rpc: () => null,
    localRpc: () => null,
    rpcCall: makeRpcCall(),
    hostInvoke: makeInvoke(scenario),
    runtimeSettingsSubscribe: () => () => {},
    kanbanSettingsCall: async () => KANBAN,
    flagsCall: async (method) => {
      if (method === "flags/list") return { flags: FLAGS };
      if (method === "ui/settings/read") return { lead_max_auto_exchanges: 6 };
      if (method === "ui/settings/write") return { ok: true };
      return { ok: true };
    },
    loadFullToolItem: async () => {},
  };
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

type Page = "settings" | "pairing";
type Scenario = "servers" | "empty";
type PairingVariant = "repair" | "fresh";

interface ProbeState {
  page: Page;
  tab: SettingsTabId;
  /** `null` = follow `useIsMobile()`; a boolean overrides it (probe.mobile). */
  mobileOverride: boolean | null;
  scenario: Scenario;
  pairing: PairingVariant;
}

const INITIAL: ProbeState = {
  page: "settings",
  tab: "general",
  mobileOverride: null,
  scenario: "servers",
  pairing: "repair",
};

const afterFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

/** The resolved palette currently on `<html>`, as `--theme` (or the app) left it. */
function readDocTheme(): Exclude<Theme, "auto"> {
  return document.documentElement.dataset.theme === "light" ? "light" : "dark";
}

/** Bounding boxes of `selectors`, rounded to 0.1px, for the alignment probes. */
function boxRows(
  selectors: string[],
): Array<{ selector: string; left: number; right: number; width: number }> {
  return selectors.map((selector) => {
    const element = document.querySelector<HTMLElement>(selector);
    if (!element) throw new Error(`no element for ${selector}`);
    const box = element.getBoundingClientRect();
    return {
      selector,
      left: Math.round(box.left * 10) / 10,
      right: Math.round(box.right * 10) / 10,
      width: Math.round(box.width * 10) / 10,
    };
  });
}

function Fixture() {
  const [state, setState] = useState<ProbeState>(INITIAL);
  const detectedMobile = useIsMobile();
  const isMobile = state.mobileOverride ?? detectedMobile;
  const [docTheme, setDocTheme] = useState<Exclude<Theme, "auto">>(readDocTheme());

  // `--theme` is applied by the shot CLI on `<html data-theme>`; mirror it into
  // the prop so the 「通用」 tab's theme control matches what is on screen.
  useEffect(() => {
    const observer = new MutationObserver(() => setDocTheme(readDocTheme()));
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    return () => observer.disconnect();
  }, []);

  // Same attribute the app's `useIsMobile()` writes, from the same verdict.
  // Runs after that hook's effect on mount, and wins afterwards because only
  // this effect re-runs when the probe overrides the verdict.
  useEffect(() => {
    document.documentElement.dataset.mobile = isMobile ? "true" : "false";
  }, [isMobile]);

  const services = useMemo<AppServices>(() => makeServices(state.scenario), [state.scenario]);

  const applyTheme = useCallback((next: Theme) => {
    if (next === "auto") return;
    document.documentElement.dataset.theme = next;
  }, []);

  Object.assign(window, {
    probe: {
      async select(tab: SettingsTabId): Promise<void> {
        flushSync(() => setState((old) => ({ ...old, page: "settings", tab })));
        await afterFrame();
      },
      async mobile(on: boolean): Promise<void> {
        flushSync(() => setState((old) => ({ ...old, mobileOverride: on })));
        await afterFrame();
      },
      async page(page: Page): Promise<void> {
        flushSync(() => setState((old) => ({ ...old, page })));
        await afterFrame();
      },
      async scenario(scenario: Scenario): Promise<void> {
        flushSync(() => setState((old) => ({ ...old, page: "settings", scenario })));
        await afterFrame();
      },
      async pairing(pairing: PairingVariant): Promise<void> {
        flushSync(() => setState((old) => ({ ...old, page: "pairing", pairing })));
        await afterFrame();
      },
      /**
       * Mint a pairing code and wait for the QR <img> to appear. The card is the
       * only place with that data attribute, and its only button is 「生成配对码」.
       */
      async mint(): Promise<boolean> {
        const section = document.querySelector('[data-settings-section="remote-pairing"]');
        const button = section?.querySelector<HTMLButtonElement>("button");
        button?.click();
        for (let n = 0; n < 80; n++) {
          if (document.querySelector('[data-settings-section="remote-pairing"] img')) return true;
          await new Promise((resolve) => setTimeout(resolve, 50));
        }
        return false;
      },
      focus(selector: string): boolean {
        const element = document.querySelector<HTMLElement>(selector);
        if (!element) return false;
        element.focus();
        return true;
      },
      /**
       * Scroll the settings panel so `selector` is in view. The dialog is capped
       * at `max-h-[760px]`, so a 1280x800 capture only shows the top of the
       * 「远程访问」 page; this is how the relay/QR/device cards get captured.
       */
      scrollTo(selector: string): boolean {
        const element = document.querySelector<HTMLElement>(selector);
        if (!element) return false;
        element.scrollIntoView({ block: "center", inline: "nearest" });
        return true;
      },
      /**
       * Assert that every selector's box starts at the same left edge (<=1px
       * spread) — the "two cards are not left-aligned / double padding" check.
       * Throws with the measured boxes, so a failing run reports the numbers.
       */
      align(selectors: string[]): boolean {
        const rows = boxRows(selectors);
        const lefts = rows.map((row) => row.left);
        const spread = Math.max(...lefts) - Math.min(...lefts);
        if (spread > 1) throw new Error(`not left-aligned: ${JSON.stringify(rows)}`);
        return true;
      },
      /**
       * Throw the measured boxes as JSON. The shot CLI prints probe exceptions, so
       * `--probe "probe.measure([...])"` is how the numbers reach the terminal.
       */
      measure(selectors: string[]): never {
        throw new Error(JSON.stringify(boxRows(selectors)));
      },
      state() {
        return { ...state, isMobile, theme: docTheme };
      },
    },
  });

  const dialog = (
    <SettingsDialog
      // Remount on the two inputs that are only read while mounting / on their
      // own effect: the SSH list is fetched once per mount, and the mobile
      // layout switches the navigation shape.
      key={`${isMobile ? "mobile" : "desktop"}-${state.scenario}`}
      open
      isMobile={isMobile}
      theme={docTheme}
      onThemeChange={applyTheme}
      fontScale="standard"
      onFontScaleChange={() => {}}
      language="zh-CN"
      onLanguageChange={() => {}}
      dynamicIslandEnabled
      onToggleDynamicIsland={() => {}}
      inferenceTelemetryEnabled={false}
      onToggleInferenceTelemetry={() => {}}
      liveStageEnabled
      onToggleLiveStage={() => {}}
      cesDemoEnabled={false}
      onToggleCesDemo={() => {}}
      // The dialog is the subject of the capture: closing it would leave an
      // empty page, which the shot CLI's blank guard rejects anyway.
      onClose={() => {}}
      onServerRemoved={() => {}}
      remoteEnabled
      remoteServers={SERVERS.map(({ id, label, host, port, workspaces }) => ({
        id,
        label,
        host,
        port,
        workspaces,
      }))}
      onBrowseRemoteServer={() => {}}
      onRemoveRemoteWorkspace={() => {}}
      onConnectServer={async () => null}
      skillsProjects={PROJECTS}
      skillsDefaultProject={PROJECTS[0]}
      mcpProjects={PROJECTS}
      mcpDefaultProject={PROJECTS[0]}
      mcpThreadId="thread-7f3a"
      mcpThreadProject={PROJECTS[0]}
      relayUrl="wss://relay.example.com/connect?session=7f3a91"
      saveRelayUrl={async () => {}}
      appVersion="0.1.10"
      buildKind="dev"
      autoAddRemoteServer={state.scenario === "empty"}
      initialTab={state.tab}
    />
  );

  const pairing = (
    <PairingScreen
      key={state.pairing}
      initialUrl={
        state.pairing === "repair"
          ? "wss://relay.example.com/connect?session=7f3a91"
          : undefined
      }
      notice={state.pairing === "repair" ? "这台设备的凭据已失效，请重新配对。" : undefined}
      onCancel={state.pairing === "repair" ? () => {} : undefined}
      onPaired={() => {}}
      // Never resolves: a capture must not navigate away mid-run.
      redeem={() =>
        new Promise(() => {
          /* pending on purpose */
        })
      }
    />
  );

  return (
    <AppServicesProvider value={services}>
      {state.page === "pairing" ? pairing : dialog}
    </AppServicesProvider>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
