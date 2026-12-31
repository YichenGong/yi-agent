import { useCallback, useEffect, useRef, useState } from "react";
import {
  listSkills,
  readSkill,
  getScopeLabels,
  type SkillGroup,
  type SkillList,
  type SkillsCall,
  type SkillsRpc,
} from "../lib/skills";
import { SettingsProjectPicker } from "./SettingsProjectPicker";
import { MarkdownText } from "./MarkdownText";
import { useI18n } from "../lib/i18n";
import { SettingsBanner, SettingsPageContainer } from "./settings/SettingsPrimitives";

const EMPTY: SkillList = {
  groups: [],
  roots: { project: "", user: "", system: "" },
};

/**
 * 「技能」Tab。
 *
 * 三层根（项目 / 用户 / 系统）由服务端按 `project` 解析——桌面侧车的 workdir 是
 * home，所以必须让用户明确「在看哪个项目」，理由与「插件」Tab 完全相同。
 *
 * 正文**点开才拉**：列表响应里不含 body，一条 skill 的正文可能有十几 KB，全部预取
 * 只会让打开设置变慢。
 */
export function SettingsSkillsTab({
  call,
  projects,
  defaultProject,
}: {
  call?: SkillsCall;
  /** 可选项目（绝对路径）。空表时面板回落宿主 workdir。 */
  projects: string[];
  /** 首选项目（当前对话的工作目录）。不在 `projects` 里时回落到第一个。 */
  defaultProject?: string;
}) {
  const { t } = useI18n();
  const [listed, setListed] = useState<SkillList>(EMPTY);
  const [loading, setLoading] = useState(true);
  const [listError, setListError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string>(() => defaultProject ?? projects[0] ?? "");
  /** path → 正文。折叠不丢，避免反复展开重复拉取。 */
  const [bodies, setBodies] = useState<Record<string, string>>({});
  /** path → 读取失败原因。 */
  const [bodyErrors, setBodyErrors] = useState<Record<string, string>>({});
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});

  const rpc = call as SkillsRpc | undefined;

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

  // `project` 进 ref，理由同插件面板：宿主每次重渲染可能换新接缝身份，但我们只在
  // 「项目真的换了」时重新枚举。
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
    setListError(null);
    void (async () => {
      try {
        const result = await listSkills(rpc, projectRef.current || undefined);
        if (!cancelled) setListed(result);
      } catch {
        if (!cancelled) setListError(t("settings.skills.listError"));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [rpc, selected]);

  /** 展开时按需拉正文；已有正文或已有错误则不重复请求。 */
  const toggle = useCallback(
    (path: string) => {
      const willExpand = !expanded[path];
      setExpanded((e) => ({ ...e, [path]: willExpand }));
      if (!willExpand || !rpc || bodies[path] !== undefined || bodyErrors[path] !== undefined) {
        return;
      }
      void (async () => {
        try {
          const body = await readSkill(rpc, path, projectRef.current || undefined);
          setBodies((b) => ({ ...b, [path]: body }));
        } catch {
          setBodyErrors((e) => ({ ...e, [path]: t("settings.skills.bodyError") }));
        }
      })();
    },
    [expanded, rpc, bodies, bodyErrors],
  );

  if (!call) {
    return (
      <SettingsPageContainer dataPage="skills">
        <p className="text-xs text-fg-subtle">{t("settings.skills.unavailable")}</p>
      </SettingsPageContainer>
    );
  }
  if (listError) {
    return (
      <SettingsPageContainer dataPage="skills">
        <SettingsBanner tone="danger" role="alert">
          {listError}
        </SettingsBanner>
      </SettingsPageContainer>
    );
  }

  const scopeLabels = getScopeLabels();
  const visible: SkillGroup[] = listed.groups.filter((g) => g.skills.length > 0);

  return (
    <SettingsPageContainer dataPage="skills">
      <SettingsProjectPicker
        options={options}
        selected={selected}
        onSelect={setSelected}
        ariaLabel={t("settings.skills.pickerAria")}
      />
      {loading ? (
        <p className="text-xs text-fg-subtle">{t("settings.skills.loading")}</p>
      ) : visible.length === 0 ? (
        <p className="text-sm text-fg-muted">{t("settings.skills.empty")}</p>
      ) : (
        <div className="space-y-3">
          {visible.map((group) => (
            <section
              key={group.scope}
              className="rounded-xl border border-line bg-surface/55 p-4"
            >
              <h3 className="text-xs font-semibold tracking-wide text-fg-muted">
                {scopeLabels[group.scope]}
              </h3>
              <ul className="mt-2">
                {group.skills.map((skill) => {
                  const open = expanded[skill.path] === true;
                  return (
                    <li key={skill.path} className="border-b border-line/50 last:border-b-0">
                      {/* 折叠范式与 ChatView 的「思考」块一致：aria-expanded + ▸/▾。 */}
                      <button
                        type="button"
                        aria-expanded={open}
                        onClick={() => toggle(skill.path)}
                        className="flex w-full items-start gap-2 px-1 py-2 text-left"
                      >
                        <span aria-hidden="true" className="text-fg-subtle">
                          {open ? "▾" : "▸"}
                        </span>
                        <span className="min-w-0">
                          <span className="block text-sm font-medium text-fg">{skill.name}</span>
                          <span className="block text-xs text-fg-subtle">{skill.description}</span>
                        </span>
                      </button>
                      {open && (
                        <div className="px-1 pb-3 pl-6">
                          {bodyErrors[skill.path] ? (
                            <SettingsBanner tone="danger" role="alert">
                              {bodyErrors[skill.path]}
                            </SettingsBanner>
                          ) : bodies[skill.path] === undefined ? (
                            <p className="text-xs text-fg-subtle">{t("settings.skills.bodyLoading")}</p>
                          ) : (
                            <div className="prose prose-sm max-w-none text-fg">
                              <MarkdownText text={bodies[skill.path]} />
                            </div>
                          )}
                        </div>
                      )}
                    </li>
                  );
                })}
              </ul>
            </section>
          ))}
        </div>
      )}
      <AddSkillHelp roots={listed.roots} />
    </SettingsPageContainer>
  );
}

/**
 * 「如何添加 Skill」说明。
 *
 * 路径一律取服务端返回的**真实解析值**，不硬编码 `~/.yi-agent/skills`：路径规则若
 * 变动，硬编码的文案会与事实脱节。
 */
function AddSkillHelp({ roots }: { roots: SkillList["roots"] }) {
  const { t } = useI18n();
  // 标签带「目录」后缀：上方的分组标题已经占用了「系统内置」，重名会让两者在
  // 可访问树与测试查询里无法区分。
  const directories = [
    {
      label: t("settings.skills.dir.project"),
      path: roots.project,
      note: t("settings.skills.dir.projectNote"),
    },
    {
      label: t("settings.skills.dir.user"),
      path: roots.user,
      note: t("settings.skills.dir.userNote"),
    },
    {
      label: t("settings.skills.dir.system"),
      path: roots.system,
      note: t("settings.skills.dir.systemNote"),
    },
  ].filter((d) => d.path !== "");

  return (
    <section className="rounded-xl border border-line bg-surface/55 p-4">
      <h3 className="text-sm font-medium text-fg">{t("settings.skills.addTitle")}</h3>
      <p className="mt-2 text-xs text-fg-muted">
        {t("settings.skills.addIntroPrefix")} <code className="font-mono">SKILL.md</code>{" "}
        {t("settings.skills.addIntroSuffix")}
      </p>
      <ul className="mt-3 space-y-1">
        {directories.map((d) => (
          <li key={d.label} className="text-xs text-fg-subtle">
            <span className="text-fg-muted">{d.label}</span>：
            <code className="font-mono">{d.path}/&lt;{t("settings.skills.pathPlaceholder")}&gt;/SKILL.md</code>
            <span className="ml-2">{d.note}</span>
          </li>
        ))}
      </ul>
      <p className="mt-3 text-xs text-fg-muted">
        {t("settings.skills.namingPrefix")} <code className="font-mono">my-skill</code>
        {t("settings.skills.namingSuffix")}
      </p>
      <pre className="mt-2 overflow-x-auto rounded-lg border border-line bg-surface p-2 font-mono text-xs text-fg-muted">
{t("settings.skills.example")}
      </pre>
      <p className="mt-3 text-xs text-fg-subtle">
        {t("settings.skills.askPrefix")} <code className="font-mono">skill-creator</code>
        {" "}{t("settings.skills.askMiddle")} <code className="font-mono">skill-installer</code>
        {" "}{t("settings.skills.askSuffix")}
      </p>
    </section>
  );
}
