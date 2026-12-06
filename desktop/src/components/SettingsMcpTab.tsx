import { useEffect, useRef, useState } from "react";
import {
  listMcpServers,
  setMcpEnabled,
  type McpCall,
  type McpList,
  type McpRpc,
  type McpServerView,
} from "../lib/mcp";
import { SettingsProjectPicker } from "./SettingsProjectPicker";
import { useI18n } from "../lib/i18n";

const EMPTY: McpList = { configured: false, path: "", enabled: false, servers: [] };

/** stdio 的一行命令摘要（等宽显示、单行截断）。 */
function commandSummary(s: McpServerView): string {
  return [s.command ?? "", ...s.args].join(" ").trim();
}

/**
 * 一个开关。用 `role="switch"` 而不是 checkbox：语义上它立即生效、不是表单字段，
 * 读屏软件据此读「开/关」而非「勾选」。
 */
function Switch({
  label,
  checked,
  disabled,
  onChange,
}: {
  label: string;
  checked: boolean;
  disabled: boolean;
  onChange: (next: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative h-5 w-9 shrink-0 rounded-full transition-colors disabled:opacity-50 ${
        checked ? "bg-emerald-500" : "bg-raised"
      }`}
    >
      <span
        aria-hidden="true"
        className={`absolute top-0.5 h-4 w-4 rounded-full bg-white transition-all ${
          checked ? "left-[18px]" : "left-0.5"
        }`}
      />
    </button>
  );
}

/**
 * 「MCP」Tab。
 *
 * MCP 配置是**项目级文件**（`<项目>/.yi-agent/mcp.json`），而桌面侧车的 app-server
 * 以自己的 workdir（用户 home）为作用域，所以必须让用户明确「在看哪个项目」，并把它
 * 随每次 `mcp/list` 传下去——理由与「插件」「技能」两个 Tab 完全相同。
 *
 * 工具清单来自磁盘缓存（首次调用某个 server 时才探测），缓存缺失或指纹不匹配时
 * 显示「尚未探测」，而不是假装清单是最新的。
 *
 * 开关（全局 + 每个 server）经 `mcp/set` 写盘，**下一轮对话生效**——写盘后正在
 * 跑的会话手上还是旧工具集，所以服务端会顺手让该会话重载（见 `threadId`）。
 */
export function SettingsMcpTab({
  call,
  projects,
  defaultProject,
  threadId,
  threadProject,
}: {
  call?: McpCall;
  /** 可选项目（绝对路径）。空表时面板回落宿主 workdir。 */
  projects: string[];
  /** 首选项目（当前对话的工作目录）。不在 `projects` 里时回落到第一个。 */
  defaultProject?: string;
  /**
   * 当前打开的会话。给出时，写盘会顺手让它重载工具集，不必等下一轮或重启。
   *
   * 只在所选项目**就是**该会话的项目时才点名：服务端重载用的是 thread 自己的
   * workdir，与 `project` 参数无关，点错名会去重载一个不相干的会话。
   */
  threadId?: string;
  /** 该会话的工作目录，用于判断上面的「同一个项目」。 */
  threadProject?: string;
}) {
  const { t } = useI18n();
  const [listed, setListed] = useState<McpList>(EMPTY);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string>(() => defaultProject ?? projects[0] ?? "");
  /** server 名 → 是否展开工具清单。折叠状态不丢，避免反复展开时重复拉取。 */
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  /** 正在写盘的开关（键为 `master` 或 server 名）。同一时刻只允许一个在途。 */
  const [pending, setPending] = useState<string | null>(null);
  /** 写盘失败时的一句话，覆盖在列表上方。 */
  const [writeError, setWriteError] = useState<string | null>(null);

  const rpc = call as McpRpc | undefined;

  // 选项 = 候选 ∪ 默认项目（当前对话目录可能不在候选里，只列候选就无法选中）。
  const options = (() => {
    const seen = new Set<string>();
    const out: string[] = [];
    for (const path of [defaultProject, ...projects]) {
      const trimmed = path?.trim();
      if (!trimmed || seen.has(trimmed)) continue;
      seen.add(trimmed);
      out.push(trimmed);
    }
    return out;
  })();

  // `project` 进 ref，理由同插件/技能面板：宿主每次重渲染可能换新接缝身份，但我们
  // 只在「项目真的换了」时重新枚举。
  const projectRef = useRef(selected);
  projectRef.current = selected;

  // 项目迟到（workspaces 异步到达）时补一个默认值；用户已选定的不覆盖。
  useEffect(() => {
    if (selected !== "") return;
    const next = defaultProject ?? projects[0] ?? "";
    if (next !== "") setSelected(next);
  }, [defaultProject, projects, selected]);

  useEffect(() => {
    if (!rpc) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    void (async () => {
      try {
        const result = await listMcpServers(rpc, projectRef.current || undefined);
        if (!cancelled) setListed(result);
      } catch {
        if (!cancelled) setError(t("settings.mcp.loadError"));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [rpc, selected]);

  /**
   * 写一个开关。乐观更新后失败回滚：用户点完立刻看到状态变了，服务端拒绝时
   * 再退回真实值，并把原因写在列表上方——不要静默失败。
   */
  const toggle = (target: { scope: "master" | "server"; name?: string }, next: boolean) => {
    if (!rpc) return;
    const key = target.scope === "master" ? "master" : (target.name ?? "");
    const before = listed;
    setWriteError(null);
    setPending(key);
    // 乐观更新：只动目标那一项。
    setListed((current) => ({
      ...current,
      enabled: target.scope === "master" ? next : current.enabled,
      servers: current.servers.map((s) =>
        target.scope === "server" && s.name === target.name ? { ...s, enabled: next } : s,
      ),
    }));
    void (async () => {
      try {
        // 只有当选中的项目就是这个会话自己的项目时才点名重载。服务端按
        // thread 的 workdir 重载，与 `project` 参数无关——点错名等于去刷新
        // 一个不相干的会话。
        const selectedProject = projectRef.current || undefined;
        const sameProject =
          threadId !== undefined &&
          threadProject !== undefined &&
          threadProject.trim() !== "" &&
          selectedProject === threadProject.trim();
        const result = await setMcpEnabled(rpc, {
          project: selectedProject,
          scope: target.scope,
          name: target.name,
          enabled: next,
          threadId: sameProject ? threadId : undefined,
        });
        // 用服务端回读的整份视图覆盖本地，避免乐观值与磁盘分叉。
        setListed(result);
      } catch {
        setListed(before);
        setWriteError(t("settings.mcp.writeFailed"));
      } finally {
        setPending(null);
      }
    })();
  };

  if (!call) {
    return <p className="p-4 text-xs text-fg-subtle">{t("settings.mcp.unavailable")}</p>;
  }
  if (error) {
    return (
      <p role="alert" className="p-4 text-xs text-amber-500">
        {error}
      </p>
    );
  }

  const visible = listed.servers;

  return (
    <div>
      <SettingsProjectPicker
        options={options}
        selected={selected}
        onSelect={setSelected}
        ariaLabel={t("settings.mcp.pickerAria")}
      />
      {loading ? (
        <p className="p-4 text-xs text-fg-subtle">{t("settings.mcp.loading")}</p>
      ) : !listed.configured || visible.length === 0 ? (
        <div>
          <p className="p-4 text-sm text-fg-muted">{t("settings.mcp.empty")}</p>
          <AddMcpHelp path={listed.path} />
        </div>
      ) : (
        <>
          <div className="flex items-center justify-between border-b border-line p-4">
            <span className="text-xs text-fg-subtle">
              {listed.enabled ? t("settings.mcp.masterEnabled") : t("settings.mcp.masterDisabled")}
            </span>
            <Switch
              label={t("settings.mcp.masterSwitch")}
              checked={listed.enabled}
              disabled={pending !== null}
              onChange={(next) => toggle({ scope: "master" }, next)}
            />
          </div>
          {writeError && (
            <p role="alert" className="px-4 pt-2 text-xs text-amber-500">
              {writeError}
            </p>
          )}
          <div className="divide-y divide-line">
            {visible.map((server) => {
              const open = expanded[server.name] === true;
              return (
                <section key={server.name} className="p-4">
                  <div className="flex items-center gap-2">
                    <h2 className="min-w-0 truncate text-sm font-medium text-fg">{server.name}</h2>
                    <Switch
                      label={t("settings.mcp.serverSwitch", { name: server.name })}
                      checked={server.enabled}
                      disabled={pending !== null}
                      onChange={(next) => toggle({ scope: "server", name: server.name }, next)}
                    />
                  </div>
                  <p className="mt-1 truncate font-mono text-xs text-fg-subtle">
                    {server.kind === "http" ? (server.url ?? "") : commandSummary(server)}
                  </p>
                  {(server.envKeys.length > 0 || server.headerKeys.length > 0) && (
                    <p className="mt-1 truncate text-xs text-fg-subtle">
                      {server.envKeys.length > 0 && <>env: {server.envKeys.join(", ")}</>}
                      {server.envKeys.length > 0 && server.headerKeys.length > 0 && " · "}
                      {server.headerKeys.length > 0 && <>header: {server.headerKeys.join(", ")}</>}
                    </p>
                  )}
                  {/* 折叠范式与技能 Tab 一致：aria-expanded + ▸/▾。 */}
                  <button
                    type="button"
                    aria-expanded={open}
                    aria-label={t("settings.mcp.expandTools", { name: server.name })}
                    onClick={() => setExpanded((e) => ({ ...e, [server.name]: !open }))}
                    className="mt-2 flex w-full items-start gap-2 px-1 py-1 text-left"
                  >
                    <span aria-hidden="true" className="text-fg-subtle">
                      {open ? "▾" : "▸"}
                    </span>
                    <span className="text-xs text-fg-subtle">
                      {server.tools === null
                        ? t("settings.mcp.toolsUnprobed")
                        : server.tools.length === 0
                          ? t("settings.mcp.toolsEmpty")
                          : t("settings.mcp.toolCount", {
                              count: server.toolCount,
                              readOnly: server.readOnlyCount,
                            })}
                    </span>
                  </button>
                  {open && server.tools !== null && server.tools.length > 0 && (
                    <ul className="mt-1 pl-6">
                      {server.tools.map((tool) => (
                        <li key={tool.name} className="py-1">
                          <span className="block text-sm text-fg">
                            {tool.name}
                            {tool.read_only && (
                              <span className="ml-2 text-xs text-fg-subtle">{t("settings.mcp.readOnly")}</span>
                            )}
                          </span>
                          <span className="block text-xs text-fg-subtle">{tool.description}</span>
                        </li>
                      ))}
                    </ul>
                  )}
                </section>
              );
            })}
          </div>
        </>
      )}
    </div>
  );
}

/**
 * 「如何添加 MCP server」说明。
 *
 * 路径取服务端返回的**真实解析值**，不硬编码 `~/.yi-agent`：路径规则若变动，
 * 硬编码的文案会与事实脱节（与技能 Tab 的 `AddSkillHelp` 同一理由）。
 */
function AddMcpHelp({ path }: { path: string }) {
  const { t } = useI18n();
  return (
    <section className="border-t border-line p-4">
      <h3 className="text-sm font-medium text-fg">{t("settings.mcp.addTitle")}</h3>
      <p className="mt-2 text-xs text-fg-muted">
        {t("settings.mcp.addIntroPrefix")}
        <strong className="text-fg">{t("settings.mcp.addIntroStrong")}</strong>
        {t("settings.mcp.addIntroSuffix")}
      </p>
      {path !== "" && <p className="mt-1 break-all font-mono text-xs text-fg-subtle">{path}</p>}
      <pre className="mt-3 overflow-x-auto rounded border border-line bg-surface p-2 font-mono text-xs text-fg-muted">
        {`{
  "mcpServers": {
    "fs": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/path"] },
    "ws": { "type": "http", "url": "https://example.com/mcp" }
  }
}`}
      </pre>
      <p className="mt-2 text-xs text-fg-subtle">
        {t("settings.mcp.addFootnote")}
      </p>
    </section>
  );
}