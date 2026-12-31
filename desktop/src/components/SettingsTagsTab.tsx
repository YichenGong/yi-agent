import { useState } from "react";
import { isImeEnter, useImeGuard } from "../lib/imeEnter";
import { useI18n } from "../lib/i18n";
import {
  getDefaultTagNames,
  TAG_DOT_CLASS,
  TAG_IDS,
  TAG_NAME_MAX_LEN,
  type TagId,
} from "../lib/threadTags";
import {
  SETTINGS_INPUT_CLASS,
  SettingsBanner,
  SettingsPageContainer,
  SettingsSection,
} from "./settings/SettingsPrimitives";

/** 一行的编辑态：受控值 + 上一次已保存值（用于失败回填与「是否已改动」判定）。 */
interface RowState {
  value: string;
  error: string | null;
}

/**
 * 设置里的「标签」Tab：改 6 个颜色标签的显示名。
 *
 * 名字是**全局**的（所有会话共用同一套定义），故这里改的是宿主级偏好，而非某条
 * 会话的属性。只改名、不能增删颜色、不能改色值——那是本功能的非目标。
 */
export function SettingsTagsTab({
  tagNames,
  onSave,
}: {
  tagNames: Record<TagId, string>;
  onSave: (tagId: TagId, name: string) => Promise<void> | void;
}) {
  const { t } = useI18n();
  const ime = useImeGuard();
  const [rows, setRows] = useState<Record<TagId, RowState>>(() => {
    const initial = {} as Record<TagId, RowState>;
    for (const id of TAG_IDS) initial[id] = { value: tagNames[id], error: null };
    return initial;
  });

  const commit = (id: TagId) => {
    const raw = rows[id].value;
    const name = raw.trim();
    if (name === "") {
      setRows((prev) => ({ ...prev, [id]: { ...prev[id], error: t("settings.tags.nameEmpty") } }));
      return;
    }
    if (name.length > TAG_NAME_MAX_LEN) {
      setRows((prev) => ({
        ...prev,
        [id]: { ...prev[id], error: t("settings.tags.nameTooLong", { max: TAG_NAME_MAX_LEN }) },
      }));
      return;
    }
    // 未改动就直接清掉可能残留的错误，不发请求。
    if (name === tagNames[id]) {
      setRows((prev) => ({ ...prev, [id]: { value: name, error: null } }));
      return;
    }
    setRows((prev) => ({ ...prev, [id]: { value: name, error: null } }));
    void onSave(id, name);
  };

  return (
    <SettingsPageContainer dataPage="tags">
      <SettingsSection
        title={t("settings.tags.title")}
        description={t("settings.tags.hint")}
        bodyClassName="divide-y divide-line"
      >
        <ul className="divide-y divide-line">
          {TAG_IDS.map((id) => (
            <li key={id} className="flex flex-wrap items-center gap-3 px-4 py-3.5">
              <span
                aria-hidden="true"
                className={`size-3.5 shrink-0 rounded-full ${TAG_DOT_CLASS[id]}`}
              />
              <div className="min-w-0 max-w-xs flex-1">
                <input
                  // 默认名按当前 locale 现取：`DEFAULT_TAG_NAMES` 是模块加载时的兼容
                  // 导出，切到英文后它仍是中文，aria-label 会变成「Red标签名」的混搭。
                  aria-label={t("settings.tags.inputAria", {
                    default: getDefaultTagNames()[id],
                  })}
                  data-tag-name-input={id}
                  value={rows[id].value}
                  maxLength={TAG_NAME_MAX_LEN}
                  onChange={(e) =>
                    setRows((prev) => ({
                      ...prev,
                      [id]: { value: e.target.value, error: prev[id].error },
                    }))
                  }
                  onCompositionStart={ime.onCompositionStart}
                  onCompositionEnd={ime.onCompositionEnd}
                  onBlur={() => {
                    ime.resetComposition();
                    commit(id);
                  }}
                  onKeyDown={(e) => {
                    // 中文输入法确认候选的 Enter 不能提交（否则会吞掉半个词）。
                    if (e.key === "Enter" && !isImeEnter(e, ime.composing.current)) commit(id);
                  }}
                  className={SETTINGS_INPUT_CLASS}
                />
              </div>
              {rows[id].error && (
                <SettingsBanner tone="danger" role="alert">
                  {rows[id].error}
                </SettingsBanner>
              )}
            </li>
          ))}
        </ul>
      </SettingsSection>
    </SettingsPageContainer>
  );
}
