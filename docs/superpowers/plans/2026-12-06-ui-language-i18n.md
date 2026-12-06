# UI Language Setting & Full Frontend i18n Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a "Language" (`跟随系统` / `简体中文` / `English`) setting to the General settings tab, persist and sync it via `preferences.json` and `ui/settings/*` RPC, and internationalize all frontend UI in `desktop/src/` (desktop, iOS mobile, and Dynamic Island).

**Architecture:** Mirror the existing `Theme` architecture: a 3-state preference (`"auto" | "zh-CN" | "en"`) stored in `preferences.json` (`language` key) and cached in `localStorage["app.language"]`, resolved into a 2-state display locale (`"zh-CN" | "en"`). A zero-dependency, compile-time type-checked i18n module (`desktop/src/lib/i18n/`) provides `zhCN` and `en` dictionaries, `I18nProvider`, `useI18n()`, and module-level `t()` for non-React helpers. Cross-device sync uses a dedicated global notification `ui/language/updated`, and the Dynamic Island WebView syncs via `localStorage` + `storage` event + 1s `reconcileAppearance()`.

**Tech Stack:** Rust (`yi-agent-app-server`, `serde_json`, `ts-rs`), React 19, TypeScript 6, Vite 8, Vitest 3, Testing Library.

## Global Constraints

- **Worktree:** All edits and commits happen inside `.worktrees/ui-language-i18n` on branch `feat/ui-language-i18n`. Never modify `main` directly.
- **Zero new dependencies:** Do not add any npm or Cargo packages.
- **Three-state preference / two-state locale:** `Language = "auto" | "zh-CN" | "en"`; `Locale = "zh-CN" | "en"`. Default preference is `"auto"`. When `"auto"`, `zh*` OS languages resolve to `"zh-CN"`, all others to `"en"`; when `navigator` is absent or in default test environment without explicit override, default active locale is `"zh-CN"` so existing Chinese test assertions remain green.
- **Endonyms:** The language switcher buttons always display `简体中文` and `English` in their native scripts; only the first option translates (`跟随系统` / `System`).
- **Untranslated content:** Never translate user messages, project paths, model IDs, raw tool output, raw backend error strings, slash command names (`/clear`, `/compact`, etc.), or the brand name `Yi-Agent`.
- **Bindings & CI:** Any change to `protocol.rs` must regenerate `desktop/src/lib/generated/` via `cargo nextest run --all-features -p yi-agent-app-server export_bindings`. Final verification requires `cd desktop && npm run build && npm test` and `cd yi-agent-rs && cargo fmt --all && just ci`.

---

### Task 1: Backend `language` preference storage, RPC, and global notification

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Modify (generated): `desktop/src/lib/generated/Notification.ts`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` (unit tests)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs` (RPC tests)

**Interfaces:**
- Produces in `settings_store.rs`:
  - `pub const LANGUAGE_KEY: &str = "language";`
  - `pub enum Language { Auto, ZhCn, En }` with `as_str(self) -> &'static str`, `parse_strict(s: &str) -> Option<Language>`, `parse_lenient(s: &str) -> Language`
  - `pub fn load_language(workdir: &Path) -> Language`
  - `pub fn save_language(workdir: &Path, lang: Language) -> std::io::Result<()>`
- Produces in `protocol.rs`:
  - `Notification::LanguageUpdated { language: String }` (`#[serde(rename = "ui/language/updated")]`, `Delivery::Global`, `thread_key() -> None`)
- Produces in `rpc/ui.rs`:
  - `ui/settings/read` includes `"language": language.as_str()`
  - `ui/settings/write` accepts optional `"language"` string (`"auto" | "zh-CN" | "en"`, case-insensitive), rejects invalid values with `RpcError::invalid_params(...)`, persists to `preferences.json`, and broadcasts `Notification::LanguageUpdated { language }`.

- [ ] **Step 1: Write failing unit tests in `settings_store.rs`**

Add a `#[cfg(test)] mod language_tests` block at the bottom of `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`:

```rust
#[cfg(test)]
mod language_tests {
    use super::*;

    #[test]
    fn missing_file_defaults_to_auto() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(load_language(dir.path()), Language::Auto);
    }

    #[test]
    fn save_then_load_round_trips_and_preserves_other_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        save(dir.path(), Theme::Light).unwrap();
        for lang in [Language::ZhCn, Language::En, Language::Auto] {
            save_language(dir.path(), lang).unwrap();
            assert_eq!(load_language(dir.path()), lang);
        }
        assert_eq!(load(dir.path()), Theme::Light);
    }

    #[test]
    fn parse_strict_accepts_canonical_values_case_insensitively_and_rejects_others() {
        assert_eq!(Language::parse_strict("auto"), Some(Language::Auto));
        assert_eq!(Language::parse_strict("  ZH-CN "), Some(Language::ZhCn));
        assert_eq!(Language::parse_strict("en"), Some(Language::En));
        assert_eq!(Language::parse_strict("EN"), Some(Language::En));
        assert_eq!(Language::parse_strict("fr"), None);
        assert_eq!(Language::parse_strict(""), None);
    }

    #[test]
    fn broken_file_falls_back_to_auto() {
        for body in ["not json", r#"{"language":"fr"}"#, r#"{"language":5}"#, "[]"] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert_eq!(load_language(dir.path()), Language::Auto, "body: {body}");
        }
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/ui-language-i18n/yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(language_tests)'`
Expected: FAIL with `cannot find type Language` / `cannot find function load_language`.

- [ ] **Step 3: Implement `Language`, `load_language`, `save_language` in `settings_store.rs`**

Add `LANGUAGE_KEY`, `Language` enum, `load_language`, and `save_language` to `settings_store.rs`:

```rust
pub const LANGUAGE_KEY: &str = "language";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Language::Auto => "auto",
            Language::ZhCn => "zh-CN",
            Language::En => "en",
        }
    }

    pub fn parse_strict(s: &str) -> Option<Language> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Language::Auto),
            "zh-cn" => Some(Language::ZhCn),
            "en" => Some(Language::En),
            _ => None,
        }
    }

    pub fn parse_lenient(s: &str) -> Language {
        Self::parse_strict(s).unwrap_or(Language::Auto)
    }
}

pub fn load_language(workdir: &Path) -> Language {
    let path = preferences_path(workdir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Language::Auto,
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "could not read the language preference; using the default"
            );
            return Language::Auto;
        }
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) => value
            .get(LANGUAGE_KEY)
            .and_then(|v| v.as_str())
            .map(Language::parse_lenient)
            .unwrap_or(Language::Auto),
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "invalid language preference; using the default"
            );
            Language::Auto
        }
    }
}

pub fn save_language(workdir: &Path, language: Language) -> std::io::Result<()> {
    set_object_value(
        workdir,
        LANGUAGE_KEY,
        serde_json::Value::String(language.as_str().to_string()),
    )
}
```

- [ ] **Step 4: Add `Notification::LanguageUpdated` to `protocol.rs` and wire `rpc/ui.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`:
   - Add variant next to `TagNamesUpdated`:
     ```rust
     #[serde(rename = "ui/language/updated")]
     LanguageUpdated { language: String },
     ```
   - Add `| Notification::LanguageUpdated { .. }` to `thread_key()` (`None`) and `delivery()` (`Delivery::Global`).
   - Add a unit test `language_updated_notification_is_global` mirroring `tag_names_updated_notification_is_global`.
2. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`:
   - In `"ui/settings/read"`: call `let language = crate::settings_store::load_language(workdir);` and include `crate::settings_store::LANGUAGE_KEY: language.as_str()` in the response JSON.
   - In `"ui/settings/write"`: validate optional `req.params.get(crate::settings_store::LANGUAGE_KEY)` before persisting any key:
     ```rust
     let requested_language = if let Some(value) = req.params.get(crate::settings_store::LANGUAGE_KEY) {
         let parsed = value
             .as_str()
             .and_then(crate::settings_store::Language::parse_strict);
         match parsed {
             Some(lang) => Some(lang),
             None => {
                 write_response(
                     state.hub,
                     state.client,
                     err_response(
                         id,
                         RpcError::invalid_params(format!(
                             "unsupported language '{}': expected 'auto', 'zh-CN' or 'en'",
                             value.as_str().unwrap_or("<non-string>")
                         )),
                     ),
                 )
                 .await?;
                 return Ok(Flow::Continue);
             }
         }
     } else {
         None
     };
     ```
     Persist `save_language(workdir, lang)` when `Some(lang)`, and after `write_response(..., ok_response(...))`, broadcast `&Notification::LanguageUpdated { language: lang.as_str().to_string() }`.
3. Add RPC round-trip + invalid-param + broadcast tests in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/`.

- [ ] **Step 5: Regenerate ts-rs bindings and run backend tests**

Run:
```bash
cd .worktrees/ui-language-i18n/yi-agent-rs \
  && cargo nextest run --all-features -p yi-agent-app-server export_bindings \
  && cargo nextest run --all-features -p yi-agent-app-server -E 'test(language) | test(ui_settings)'
```
Expected: All tests PASS and `desktop/src/lib/generated/Notification.ts` includes `ui/language/updated`.

- [ ] **Step 6: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && cargo fmt --manifest-path yi-agent-rs/Cargo.toml --all \
  && git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated \
  && git commit -m "feat(app-server): persist and sync UI language preference"
```

---

### Task 2: Frontend `language.ts` and core strongly-typed `i18n/` module

**Files:**
- Create: `desktop/src/lib/language.ts`
- Create: `desktop/src/lib/language.test.ts`
- Create: `desktop/src/lib/i18n/zh-CN.ts`
- Create: `desktop/src/lib/i18n/en.ts`
- Create: `desktop/src/lib/i18n/index.ts`
- Create: `desktop/src/lib/i18n/i18n.test.ts`

**Interfaces:**
- Produces in `desktop/src/lib/language.ts`:
  - `export type Language = "auto" | "zh-CN" | "en";`
  - `export type Locale = "zh-CN" | "en";`
  - `export const LANGUAGE_STORAGE_KEY = "app.language";`
  - `export function parseLanguage(value: unknown): Language`
  - `export function resolveLanguage(language: Language, navigatorLanguages?: readonly string[]): Locale`
  - `export function readCachedLanguage(): Language | null`
  - `export function applyLanguage(language: Language): Locale`
- Produces in `desktop/src/lib/i18n/index.ts`:
  - `export type { MessageKey } from "./zh-CN";`
  - `export type TranslateParams = Record<string, string | number>;`
  - `export type TranslateFn = (key: MessageKey, params?: TranslateParams) => string;`
  - `export function getActiveLocale(): Locale`
  - `export function setActiveLocale(locale: Locale): void`
  - `export function t(key: MessageKey, params?: TranslateParams, locale?: Locale): string`
  - `export function I18nProvider({ language, children }: { language: Language; children: ReactNode }): JSX.Element`
  - `export function useI18n(): { language: Language; locale: Locale; t: TranslateFn }`

- [ ] **Step 1: Write failing tests for `language.ts` and `i18n/`**

Create `desktop/src/lib/language.test.ts`:
```ts
import { afterEach, describe, expect, it } from "vitest";
import {
  LANGUAGE_STORAGE_KEY,
  applyLanguage,
  parseLanguage,
  readCachedLanguage,
  resolveLanguage,
} from "./language";

describe("language", () => {
  afterEach(() => {
    localStorage.removeItem(LANGUAGE_STORAGE_KEY);
    document.documentElement.lang = "";
  });

  it("parses canonical values case-insensitively and falls back to auto", () => {
    expect(parseLanguage("auto")).toBe("auto");
    expect(parseLanguage("zh-CN")).toBe("zh-CN");
    expect(parseLanguage("  ZH-cn ")).toBe("zh-CN");
    expect(parseLanguage("en")).toBe("en");
    expect(parseLanguage("EN")).toBe("en");
    expect(parseLanguage("fr")).toBe("auto");
    expect(parseLanguage(null)).toBe("auto");
    expect(parseLanguage(123)).toBe("auto");
  });

  it("resolves explicit locales and auto from navigator languages", () => {
    expect(resolveLanguage("zh-CN", ["en-US"])).toBe("zh-CN");
    expect(resolveLanguage("en", ["zh-CN"])).toBe("en");
    expect(resolveLanguage("auto", ["zh-Hans-CN", "en-US"])).toBe("zh-CN");
    expect(resolveLanguage("auto", ["zh-TW"])).toBe("zh-CN");
    expect(resolveLanguage("auto", ["en-US", "zh-CN"])).toBe("en");
    expect(resolveLanguage("auto", ["ja-JP"])).toBe("en");
    expect(resolveLanguage("auto", [])).toBe("zh-CN");
  });

  it("applies lang attribute and caches raw preference", () => {
    const locale = applyLanguage("en");
    expect(locale).toBe("en");
    expect(document.documentElement.lang).toBe("en");
    expect(readCachedLanguage()).toBe("en");
  });
});
```

Create `desktop/src/lib/i18n/i18n.test.ts`:
```ts
import { afterEach, describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import { zhCN } from "./zh-CN";
import { en } from "./en";
import { I18nProvider, setActiveLocale, t, useI18n } from "./index";

function Sample() {
  const { t: tr, locale } = useI18n();
  return <div data-locale={locale}>{tr("settings.general.language")}</div>;
}

describe("i18n", () => {
  afterEach(() => {
    setActiveLocale("zh-CN");
  });

  it("keeps zh-CN and en dictionaries aligned in keys, non-empty values, and placeholders", () => {
    const zhKeys = Object.keys(zhCN).sort();
    const enKeys = Object.keys(en).sort();
    expect(enKeys).toEqual(zhKeys);

    const placeholders = (text: string) =>
      [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();

    for (const key of zhKeys as Array<keyof typeof zhCN>) {
      expect(zhCN[key].trim().length, `zhCN.${key} must be non-empty`).toBeGreaterThan(0);
      expect(en[key].trim().length, `en.${key} must be non-empty`).toBeGreaterThan(0);
      expect(
        placeholders(en[key]),
        `placeholder mismatch for ${key}`,
      ).toEqual(placeholders(zhCN[key]));
    }
  });

  it("interpolates placeholders and switches locale via I18nProvider", () => {
    expect(t("settings.general.language", undefined, "zh-CN")).toBe("语言");
    expect(t("settings.general.language", undefined, "en")).toBe("Language");

    const { rerender } = render(
      <I18nProvider language="zh-CN">
        <Sample />
      </I18nProvider>,
    );
    expect(screen.getByText("语言").getAttribute("data-locale")).toBe("zh-CN");

    rerender(
      <I18nProvider language="en">
        <Sample />
      </I18nProvider>,
    );
    expect(screen.getByText("Language").getAttribute("data-locale")).toBe("en");
  });
});
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd .worktrees/ui-language-i18n/desktop && npx vitest run src/lib/language.test.ts src/lib/i18n/i18n.test.ts`
Expected: FAIL with module not found.

- [ ] **Step 3: Implement `language.ts`, `zh-CN.ts`, `en.ts`, and `index.ts`**

1. Implement `desktop/src/lib/language.ts`:
   - `parseLanguage(value)`: trims + lowercases, maps `"zh-cn"` → `"zh-CN"`, `"en"` → `"en"`, anything else → `"auto"`.
   - `resolveLanguage(language, navigatorLanguages?)`:
     - If `language === "zh-CN"` or `language === "en"`, return `language`.
     - Otherwise inspect `navigatorLanguages` (or, if omitted, detect test environment: when `typeof import.meta !== "undefined" && import.meta.env?.MODE === "test"` return `"zh-CN"`, else read `navigator.languages` / `[navigator.language]`). If first non-empty tag starts with `"zh"` (case-insensitive) return `"zh-CN"`, if empty return `"zh-CN"`, else `"en"`.
   - `readCachedLanguage()` / `applyLanguage(language)`.
2. Create `desktop/src/lib/i18n/zh-CN.ts` and `desktop/src/lib/i18n/en.ts` starting with common & settings-general keys (each subsequent task appends its domain keys to both files).
3. Create `desktop/src/lib/i18n/index.ts` implementing `t`, `getActiveLocale`, `setActiveLocale`, `I18nProvider`, and `useI18n`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/ui-language-i18n/desktop && npx vitest run src/lib/language.test.ts src/lib/i18n/i18n.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src/lib/language.ts desktop/src/lib/language.test.ts desktop/src/lib/i18n \
  && git commit -m "feat(desktop): add language preference helper and typed i18n core"
```

---

### Task 3: Wire language state, `I18nProvider`, `SettingsGeneralTab`, and `SettingsDialog`

**Files:**
- Modify: `desktop/src/hooks/useSettingsState.ts`
- Modify: `desktop/src/hooks/useSettingsState.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.test.ts`
- Modify: `desktop/src/components/SettingsGeneralTab.tsx`
- Modify: `desktop/src/components/SettingsGeneralTab.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/lib/i18n/zh-CN.ts`
- Modify: `desktop/src/lib/i18n/en.ts`

**Interfaces:**
- Consumes: `language.ts`, `i18n/index.ts`
- Produces:
  - `useSettingsState` returns `language`, `setLanguage`, `languageTouchedRef`, `confirmedLanguageRef`, `changeLanguage`
  - `SettingsGeneralTab` accepts optional `language?: Language` and `onLanguageChange?: (lang: Language) => void`
  - `SettingsDialog` accepts optional `language?: Language` and `onLanguageChange?: (lang: Language) => void` and forwards them to `SettingsGeneralTab`
  - `App.tsx` wraps its rendered tree in `<I18nProvider language={prefs.language}>`

- [ ] **Step 1: Write failing tests for language state & General tab UI**

1. In `desktop/src/components/SettingsGeneralTab.test.tsx`:
   - Test that when `language` and `onLanguageChange` are provided, the "语言" section renders three segmented buttons (`跟随系统`, `简体中文`, `English`) with accurate `aria-pressed` state, and clicking `English` calls `onLanguageChange("en")`.
   - Test that under `I18nProvider language="en"`, the headings and options render as `Theme`, `System`, `Dark`, `Light`, `Font Size`, `Small`, `Standard`, `Large`, `Language`, `System`, `简体中文`, `English`.
2. In `desktop/src/hooks/useSettingsState.test.tsx`:
   - Test optimistic `changeLanguage("en")` calls `ui/settings/write` with `{ language: "en" }`, updates `document.documentElement.lang`, and rolls back to `confirmedLanguageRef` on RPC error.
3. In `desktop/src/hooks/useHandshakeRecovery.test.ts` and `useNotificationRouter.test.ts`:
   - Test adopting `settings.language` from `ui/settings/read` (unless `languageTouchedRef.current` is true) and following `ui/language/updated`.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd .worktrees/ui-language-i18n/desktop && npx vitest run src/components/SettingsGeneralTab.test.tsx src/hooks/useSettingsState.test.tsx src/hooks/useHandshakeRecovery.test.ts src/hooks/useNotificationRouter.test.ts`
Expected: FAIL.

- [ ] **Step 3: Implement wiring across hooks, `SettingsGeneralTab`, `SettingsDialog`, and `App.tsx`**

1. `useSettingsState.ts`: Add `language`, `languageTouchedRef`, `confirmedLanguageRef`, `changeLanguage`, and `useEffect(() => { applyLanguage(language); }, [language])`.
2. `useHandshakeRecovery.ts`: Read `settings.language` from `ui/settings/read`, call `parseLanguage`, update `confirmedLanguageRef` + `setLanguage` when `!prefs.languageTouchedRef.current`.
3. `useNotificationRouter.ts`: Handle `n.method === "ui/language/updated"`, setting `prefs.languageTouchedRef.current = true`, `prefs.confirmedLanguageRef.current = next`, `prefs.setLanguage(next)`.
4. `SettingsGeneralTab.tsx`:
   - Translate Theme, Font Size, and all helper descriptions via `useI18n()`.
   - Add the Language section after Font Size (when `language !== undefined && onLanguageChange !== undefined`) using the same segmented control styling, with buttons `[auto: t("settings.general.language.auto"), zh-CN: "简体中文", en: "English"]` and helper text `t("settings.general.language.hint")`.
5. `SettingsDialog.tsx`:
   - Translate all tab labels (`TABS`), dialog `ariaLabel`, header title, mobile back button `aria-label`, and close button `aria-label` via `useI18n()`.
   - Forward `language` and `onLanguageChange` to `SettingsGeneralTab`.
6. `App.tsx`:
   - Wrap root JSX in `<I18nProvider language={prefs.language}>`.
   - Pass `language={prefs.language}` and `onLanguageChange={prefs.changeLanguage}` to `SettingsDialog`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/ui-language-i18n/desktop && npx vitest run src/components/SettingsGeneralTab.test.tsx src/components/SettingsDialog.test.tsx src/hooks/useSettingsState.test.tsx src/hooks/useHandshakeRecovery.test.ts src/hooks/useNotificationRouter.test.ts src/App.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src \
  && git commit -m "feat(desktop): add Language section in General settings and wire i18n state"
```

---

### Task 4: Internationalize pure helper modules in `desktop/src/lib/`

**Files:**
- Modify: `desktop/src/lib/i18n/zh-CN.ts`
- Modify: `desktop/src/lib/i18n/en.ts`
- Modify: `desktop/src/lib/fontScale.ts`
- Modify: `desktop/src/lib/relativeTime.ts`
- Modify: `desktop/src/lib/errorMessage.ts`
- Modify: `desktop/src/lib/connectionError.ts`
- Modify: `desktop/src/lib/connectionStatus.ts`
- Modify: `desktop/src/lib/slash.ts`
- Modify: `desktop/src/lib/threadTags.ts`
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Modify: `desktop/src/lib/kanbanGuide.ts`
- Modify: `desktop/src/lib/toolSummary.ts`
- Modify: `desktop/src/lib/delegationStatus.ts`
- Modify: `desktop/src/lib/repairCopy.ts`
- Modify: `desktop/src/lib/onboarding.ts`
- Modify: `desktop/src/lib/island/time.ts`
- Modify: `desktop/src/lib/island/report.ts`
- Modify: `desktop/src/lib/island/appearance.ts`
- Modify (tests): corresponding `*.test.ts` files to assert English outputs alongside existing Chinese tests.

**Interfaces:**
- Consumes: `t()`, `getActiveLocale()`, `LANGUAGE_STORAGE_KEY`, `parseLanguage`, `resolveLanguage`
- Produces:
  - All listed `lib/` modules produce localized strings according to active locale (e.g., `getFontScales()`, `getSlashCommands()`, `getHelpGroups()`, `getDefaultTagNames()`, `resolveTagNames(overrides)` using localized defaults when not overridden).
  - `island/appearance.ts` adds `readCachedIslandLanguage()` and language change detection inside `watchAppearance(onLanguageChange?)` / `reconcileAppearance(onLanguageChange?)`.

- [ ] **Step 1: Audit and add dictionary keys for all `lib/` modules**

Inspect each listed `desktop/src/lib/*.ts` file for user-visible Chinese strings, add semantic keys to `zh-CN.ts` and `en.ts`, and replace inline Chinese strings with `t(...)`. Preserve exported constant shapes where existing tests depend on them (e.g., `DEFAULT_TAG_NAMES`, `FONT_SCALES`, `SLASH_COMMANDS`, `HELP_GROUPS`), while providing dynamic getters (`getSlashCommands()`, `getHelpGroups()`, `getDefaultTagNames()`, `getFontScales()`) that components call on render so switching language updates immediately.

- [ ] **Step 2: Add English locale assertions to key `lib/` unit tests**

Add `setActiveLocale("en")` test cases in `relativeTime.test.ts`, `threadTags.test.ts`, `slash.test.ts`, `kanbanColumns.test.ts`, `connectionStatus.test.ts`, `island/time.test.ts`, and `island/appearance.test.ts` (resetting to `"zh-CN"` in `afterEach`).

- [ ] **Step 3: Run all `lib/` tests and `i18n.test.ts`**

Run: `cd .worktrees/ui-language-i18n/desktop && npx vitest run src/lib`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src/lib \
  && git commit -m "feat(desktop): internationalize user-facing strings in lib helpers"
```

---

### Task 5: Internationalize all remaining Settings tabs and Remote Settings

**Files:**
- Modify: `desktop/src/lib/i18n/zh-CN.ts`
- Modify: `desktop/src/lib/i18n/en.ts`
- Modify: `desktop/src/components/SettingsFeaturesTab.tsx`
- Modify: `desktop/src/components/SettingsRuntimeTab.tsx`
- Modify: `desktop/src/components/RuntimeFieldRow.tsx`
- Modify: `desktop/src/components/RuntimeFieldControl.tsx`
- Modify: `desktop/src/components/SettingsRemoteTab.tsx`
- Modify: `desktop/src/RemoteSettings.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/components/SettingsModelList.tsx`
- Modify: `desktop/src/components/SettingsModelForm.tsx`
- Modify: `desktop/src/components/SettingsSkillsTab.tsx`
- Modify: `desktop/src/components/SettingsMcpTab.tsx`
- Modify: `desktop/src/components/SettingsWebSearchTab.tsx`
- Modify: `desktop/src/components/SettingsTagsTab.tsx`
- Modify: `desktop/src/components/SettingsFlagsTab.tsx`
- Modify: `desktop/src/components/SettingsProjectPicker.tsx`

**Interfaces:**
- Consumes: `useI18n()` / `t()`
- Produces:
  - Every settings tab renders fully in Simplified Chinese or English.
  - `SettingsRuntimeTab` translates `GROUP_LABELS`, `GROUP_HINTS`, `VALUE_LABELS`, and maps known backend runtime field `key`s to localized `label` / `description` with fallback to backend strings for unknown future keys.

- [ ] **Step 1: Add dictionary keys and migrate all 9 remaining settings tabs + `RemoteSettings`**

Migrate each file to `useI18n()`, replacing all user-visible JSX text, labels, placeholders, `aria-label`, `title`, status badges, confirmation prompts, and validation hints.

- [ ] **Step 2: Run all settings component tests and `tsc`**

Run:
```bash
cd .worktrees/ui-language-i18n/desktop \
  && npx tsc --noEmit \
  && npx vitest run src/components/Settings* src/components/RuntimeField* src/RemoteSettings.test.tsx src/lib/i18n/i18n.test.ts
```
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src \
  && git commit -m "feat(desktop): internationalize all settings tabs and remote settings"
```

---

### Task 6: Internationalize main shell, sidebar, chat, input, status bar, and `ui/` primitives

**Files:**
- Modify: `desktop/src/lib/i18n/zh-CN.ts`
- Modify: `desktop/src/lib/i18n/en.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/ui/AppCrashedScreen.tsx`
- Modify: `desktop/src/ui/ErrorBoundary.tsx`
- Modify: `desktop/src/ui/Modal.tsx`
- Modify: `desktop/src/ui/Popover.tsx`
- Modify: `desktop/src/components/TitleBar.tsx`
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`
- Modify: `desktop/src/components/EnvironmentSwitcher.tsx`
- Modify: `desktop/src/components/ChatView.tsx`
- Modify: `desktop/src/components/MessageInput.tsx`
- Modify: `desktop/src/components/SlashPopup.tsx`
- Modify: `desktop/src/components/ModelPicker.tsx`
- Modify: `desktop/src/components/ModeChip.tsx`
- Modify: `desktop/src/components/StatusBar.tsx`
- Modify: `desktop/src/components/SearchBar.tsx`
- Modify: `desktop/src/components/SideBackBar.tsx`
- Modify: `desktop/src/components/SessionErrorBanner.tsx`
- Modify: `desktop/src/components/CacheNotice.tsx`
- Modify: `desktop/src/components/DelegationWarningNotice.tsx`
- Modify: `desktop/src/components/AttachmentChips.tsx`
- Modify: `desktop/src/components/TranscriptPlaceholder.tsx`

- [ ] **Step 1: Add dictionary keys and migrate all listed files to `useI18n()` / `t()`**

Note on `AppCrashedScreen.tsx`: It renders outside `<App />` (inside `main.tsx`'s `<ErrorBoundary>`), so it uses module-level `t()` (which reads the active/cached locale initialized at module load). Ensure `main.tsx` calls `applyLanguage(readCachedLanguage() ?? "auto")` or `initActiveLocale()` before `createRoot` so even a boot-time crash screen shows in the user's language.

- [ ] **Step 2: Run tests for these components and `App.test.tsx`**

Run:
```bash
cd .worktrees/ui-language-i18n/desktop \
  && npx tsc --noEmit \
  && npx vitest run src/ui src/App.test.tsx \
     src/components/TitleBar.test.tsx src/components/ThreadSidebar.test.tsx \
     src/components/ThreadDetailPanel.test.tsx src/components/EnvironmentSwitcher.test.tsx \
     src/components/ChatView.test.tsx src/components/MessageInput.test.tsx \
     src/components/SlashPopup.test.tsx src/components/ModelPicker*.test.tsx \
     src/components/ModeChip.test.tsx src/components/StatusBar.test.tsx \
     src/components/SearchBar.test.tsx src/components/SideBackBar.test.tsx \
     src/components/SessionErrorBanner.test.tsx src/components/CacheNotice.test.tsx \
     src/components/DelegationWarningNotice.test.tsx src/components/AttachmentChips.test.tsx \
     src/components/TranscriptPlaceholder.test.tsx
```
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src \
  && git commit -m "feat(desktop): internationalize main shell, sidebar, chat, and input UI"
```

---

### Task 7: Internationalize cards, approvals, tools, subagents, processes, and diff view

**Files:**
- Modify: `desktop/src/lib/i18n/zh-CN.ts`
- Modify: `desktop/src/lib/i18n/en.ts`
- Modify: `desktop/src/components/ToolCallCard.tsx`
- Modify: `desktop/src/components/ReasoningBlock.tsx`
- Modify: `desktop/src/components/ApprovalBanner.tsx`
- Modify: `desktop/src/components/ApprovalDialog.tsx`
- Modify: `desktop/src/components/ConfigCard.tsx`
- Modify: `desktop/src/components/ContextCard.tsx`
- Modify: `desktop/src/components/UsageCard.tsx`
- Modify: `desktop/src/components/UsagePanel.tsx`
- Modify: `desktop/src/components/CompactCard.tsx`
- Modify: `desktop/src/components/HelpCard.tsx`
- Modify: `desktop/src/components/SubagentRail.tsx`
- Modify: `desktop/src/components/SubagentTrace.tsx`
- Modify: `desktop/src/components/TraceTimeline.tsx`
- Modify: `desktop/src/components/TraceEvent.tsx`
- Modify: `desktop/src/components/TraceComposer.tsx`
- Modify: `desktop/src/components/ProcessRail.tsx`
- Modify: `desktop/src/components/ProcessDetail.tsx`
- Modify: `desktop/src/components/ProcessStatusIcon.tsx`
- Modify: `desktop/src/components/GitDiffView.tsx`
- Modify: `desktop/src/components/LeadAvatarPicker.tsx`
- Modify: `desktop/src/components/MarkdownText.tsx`

- [ ] **Step 1: Add dictionary keys and migrate all listed components to `useI18n()`**

Replace all hardcoded Chinese UI strings (labels, buttons, statuses, tooltips, `aria-label`, empty states) with `t(...)`. Keep raw tool commands, outputs, file paths, and model IDs untranslated.

- [ ] **Step 2: Run tests for these components**

Run:
```bash
cd .worktrees/ui-language-i18n/desktop \
  && npx tsc --noEmit \
  && npx vitest run \
     src/components/ToolCallCard.test.tsx src/components/ReasoningBlock.test.tsx \
     src/components/Approval*.test.tsx src/components/ConfigCard.test.tsx \
     src/components/ContextCard.test.tsx src/components/UsageCard.test.tsx \
     src/components/CompactCard.test.tsx src/components/HelpCard.test.tsx \
     src/components/Subagent*.test.tsx src/components/Trace*.test.tsx \
     src/components/Process*.test.tsx src/components/GitDiffView.test.tsx \
     src/components/LeadAvatarPicker.test.tsx src/components/MarkdownText.test.tsx
```
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src \
  && git commit -m "feat(desktop): internationalize cards, approvals, subagent trace, process, and diff UI"
```

---

### Task 8: Internationalize Kanban, Onboarding, Pairing, QR Scanner, RemoteDirPicker, and Dynamic Island

**Files:**
- Modify: `desktop/src/lib/i18n/zh-CN.ts`
- Modify: `desktop/src/lib/i18n/en.ts`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/MobileKanbanView.tsx`
- Modify: `desktop/src/components/KanbanHeader.tsx`
- Modify: `desktop/src/components/KanbanCardItem.tsx`
- Modify: `desktop/src/components/KanbanCardDrawer.tsx`
- Modify: `desktop/src/components/KanbanSystemBanners.tsx`
- Modify: `desktop/src/components/KanbanGuideModal.tsx`
- Modify: `desktop/src/components/OnboardingWizard.tsx`
- Modify: `desktop/src/components/PairingScreen.tsx`
- Modify: `desktop/src/components/QrScanner.tsx`
- Modify: `desktop/src/components/RemoteDirPicker.tsx`
- Modify: `desktop/src/island.tsx`
- Modify: `desktop/src/components/DynamicIsland.tsx`
- Modify: `desktop/src/components/CompactIsland.tsx`
- Modify: `desktop/src/components/AwaitingRow.tsx`
- Modify: `desktop/src/components/FinishedList.tsx`
- Modify: `desktop/src/components/FinishedRow.tsx`
- Modify: `desktop/src/components/IslandRow.tsx`
- Modify: `desktop/src/components/RunningMarquee.tsx`

- [ ] **Step 1: Add dictionary keys and migrate all listed components**

1. Migrate Kanban, Onboarding, Pairing, QR Scanner, and RemoteDirPicker components to `useI18n()`.
2. In `desktop/src/island.tsx`:
   - Maintain `const [language, setLanguage] = useState<Language>(() => readCachedLanguage() ?? "auto");`.
   - Wrap `<DynamicIsland ... />` in `<I18nProvider language={language}>`.
   - Pass `setLanguage` callback to `watchAppearance(setLanguage)` and `reconcileAppearance(setLanguage)` so when the main window switches language, the Dynamic Island WebView re-renders immediately in the new language.
3. Migrate `DynamicIsland`, `CompactIsland`, `AwaitingRow`, `FinishedList`, `FinishedRow`, `IslandRow`, `RunningMarquee` to `useI18n()`.

- [ ] **Step 2: Run tests for these components**

Run:
```bash
cd .worktrees/ui-language-i18n/desktop \
  && npx tsc --noEmit \
  && npx vitest run \
     src/components/*Kanban*.test.tsx src/components/OnboardingWizard.test.tsx \
     src/components/PairingScreen*.test.* src/components/QrScanner.test.tsx \
     src/components/RemoteDirPicker.test.tsx src/components/DynamicIsland.test.tsx \
     src/lib/island/appearance.test.ts
```
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src \
  && git commit -m "feat(desktop): internationalize kanban, onboarding, pairing, and dynamic island UI"
```

---

### Task 9: Hardcoded-Chinese static guard, E2E language-switch tests, and full CI verification

**Files:**
- Create: `desktop/src/lib/i18n/i18nCoverage.test.ts`
- Modify: `desktop/src/App.test.tsx`

- [ ] **Step 1: Add static guard test `i18nCoverage.test.ts`**

Create `desktop/src/lib/i18n/i18nCoverage.test.ts` that scans all non-test `.ts`/`.tsx` files under:
- `desktop/src/components/`
- `desktop/src/ui/`
- `desktop/src/App.tsx`
- `desktop/src/RemoteSettings.tsx`
- `desktop/src/island.tsx`

Strip block comments (`/* ... */`) and line comments (`// ...`) before checking for Han characters (`[\u4e00-\u9fff]`), allowing only explicit endonym whitelist (`"简体中文"` in `SettingsGeneralTab.tsx`). Any remaining hardcoded Chinese string fails the test with file path and line number.

- [ ] **Step 2: Add App-level language switch integration test in `App.test.tsx`**

Add a test in `desktop/src/App.test.tsx` that:
1. Opens Settings (`设置`), clicks `English` in the Language segmented control.
2. Asserts `ui/settings/write` was sent with `{ language: "en" }`.
3. Asserts `document.documentElement.lang === "en"` and Settings tab labels immediately switch to English (`General`, `Models`, `Language`, etc.).
4. Simulates `ui/language/updated` notification `{ language: "zh-CN" }` and asserts UI switches back to Simplified Chinese.

- [ ] **Step 3: Fix any remaining hardcoded Chinese strings caught by `i18nCoverage.test.ts`**

Run: `cd .worktrees/ui-language-i18n/desktop && npx vitest run src/lib/i18n/i18nCoverage.test.ts`
If any file is flagged, migrate those strings to `zh-CN.ts` + `en.ts` and re-run until green.

- [ ] **Step 4: Run full frontend build & test suite**

Run: `cd .worktrees/ui-language-i18n/desktop && npm run build && npm test`
Expected: `tsc`, `vite build`, and all Vitest tests PASS.

- [ ] **Step 5: Run full Rust CI gate (`just ci`)**

Run: `cd .worktrees/ui-language-i18n/yi-agent-rs && cargo fmt --all && just ci`
Expected: `CI passed`.

- [ ] **Step 6: Commit final tests and fixes**

```bash
cd .worktrees/ui-language-i18n \
  && git add desktop/src yi-agent-rs \
  && git commit -m "test(desktop): add i18n coverage guard and language switch integration tests"
```
