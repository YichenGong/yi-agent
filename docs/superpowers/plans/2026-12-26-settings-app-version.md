# Settings General Tab App Version Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Display the current application version (and `dev` badge on dev builds) in a new "About" section at the bottom of the Settings → General tab across desktop, iOS, and browser Web UI.

**Architecture:** Introduce a small pure helper module (`desktop/src/lib/appVersion.ts`) to normalize and prioritize the Tauri shell version (`getVersion()`) over the backend `build/info` version. Capture `build/info`'s `version` field during handshake in `useHandshakeRecovery`, resolve the final version string in `App.tsx`, and thread it through `MainLayout` → `SettingsDialog` → `SettingsGeneralTab` with full zh-CN/en i18n coverage.

**Tech Stack:** TypeScript, React 19, Tailwind CSS v4, Vitest + Testing Library, `@tauri-apps/api/app`.

## Global Constraints

- Follow CLAUDE.md: never commit directly on `main`; work inside a worktree and merge back via `git merge --no-ff`.
- `SettingsGeneralTab` hides the About section when `appVersion` is `undefined` or blank (same optional-capability contract as font size and language).
- Normalize version display to a single lowercase `v` prefix (e.g. `"0.1.26"` → `"v0.1.26"`, `"v0.1.26"` → `"v0.1.26"`, `"V0.1.26"` → `"v0.1.26"`).
- Show `dev` badge only when `buildKind === "dev"`; hide for `"release"`, `"nogit"`, or `undefined`.
- Do not modify Rust backend, Tauri capability files, or release scripts.
- All user-visible copy must live in `desktop/src/lib/i18n/messages/{zh,en}/settings-general.ts` and pass `i18nCoverage.test.ts`.

---

### Task 1: Version Normalization & Priority Helper (`appVersion.ts`)

**Files:**
- Create: `desktop/src/lib/appVersion.ts`
- Create: `desktop/src/lib/appVersion.test.ts`

**Interfaces:**
- Consumes: none
- Produces:
  - `export function formatAppVersion(raw: string | null | undefined): string | null`
  - `export function resolveAppVersion(shellVersion: string | null | undefined, serverVersion: string | null | undefined): string | null`

- [ ] **Step 1: Write the failing test**

Create `desktop/src/lib/appVersion.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import { formatAppVersion, resolveAppVersion } from "./appVersion";

describe("formatAppVersion", () => {
  it("returns null for empty or missing input", () => {
    expect(formatAppVersion(undefined)).toBeNull();
    expect(formatAppVersion(null)).toBeNull();
    expect(formatAppVersion("")).toBeNull();
    expect(formatAppVersion("   ")).toBeNull();
    expect(formatAppVersion("v")).toBeNull();
    expect(formatAppVersion("V  ")).toBeNull();
  });

  it("prefixes bare versions with lowercase v", () => {
    expect(formatAppVersion("0.1.26")).toBe("v0.1.26");
    expect(formatAppVersion("  0.1.26-rc.1  ")).toBe("v0.1.26-rc.1");
  });

  it("avoids doubling an existing v/V prefix", () => {
    expect(formatAppVersion("v0.1.26")).toBe("v0.1.26");
    expect(formatAppVersion("V0.1.26")).toBe("v0.1.26");
  });
});

describe("resolveAppVersion", () => {
  it("prefers the Tauri shell version over the server version", () => {
    expect(resolveAppVersion("0.1.26", "0.1.25")).toBe("v0.1.26");
  });

  it("falls back to the server version when shell version is missing or blank", () => {
    expect(resolveAppVersion(null, "0.1.26")).toBe("v0.1.26");
    expect(resolveAppVersion("   ", "v0.1.26")).toBe("v0.1.26");
  });

  it("returns null when neither source has a valid version", () => {
    expect(resolveAppVersion(null, null)).toBeNull();
    expect(resolveAppVersion("", undefined)).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/appVersion.test.ts`
Expected: FAIL because `./appVersion` does not exist yet.

- [ ] **Step 3: Write minimal implementation**

Create `desktop/src/lib/appVersion.ts`:

```ts
/**
 * 规范化版本号展示串：统一带一个小写 `v` 前缀，空串或仅含前缀时返回 `null`。
 */
export function formatAppVersion(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const stripped = trimmed.replace(/^[vV]/, "").trim();
  if (!stripped) return null;
  return `v${stripped}`;
}

/**
 * 合并应用壳版本（Tauri `getVersion()`）与后端 `build/info` 版本。
 *
 * Tauri 桌面/iOS 端优先展示壳版本；纯浏览器端或壳读取失败时回退到后端版本。
 */
export function resolveAppVersion(
  shellVersion: string | null | undefined,
  serverVersion: string | null | undefined,
): string | null {
  return formatAppVersion(shellVersion) ?? formatAppVersion(serverVersion);
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/appVersion.test.ts`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/appVersion.ts desktop/src/lib/appVersion.test.ts
git commit -m "feat(desktop): add app version formatting and resolution helpers"
```

---

### Task 2: i18n Keys & `SettingsGeneralTab` About Section

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/settings-general.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings-general.ts`
- Modify: `desktop/src/components/SettingsGeneralTab.tsx`
- Modify: `desktop/src/components/SettingsGeneralTab.test.tsx`

**Interfaces:**
- Consumes: `formatAppVersion` from `../lib/appVersion`
- Produces: `SettingsGeneralTab` optional props:
  - `appVersion?: string`
  - `buildKind?: "dev" | "release" | "nogit"`

- [ ] **Step 1: Write the failing tests in `SettingsGeneralTab.test.tsx`**

Append a new `describe("SettingsGeneralTab about / version", ...)` block at the bottom of `desktop/src/components/SettingsGeneralTab.test.tsx`:

```tsx
describe("SettingsGeneralTab about / version", () => {
  const base = {
    theme: "dark" as const,
    onThemeChange: () => {},
  };

  const aboutSection = () => {
    const el = document.querySelector<HTMLElement>('[data-settings-section="about"]');
    if (el === null) throw new Error("about section not rendered");
    return within(el);
  };

  it("hides the about section when appVersion is omitted or blank", () => {
    render(<SettingsGeneralTab {...base} />);
    expect(document.querySelector('[data-settings-section="about"]')).toBeNull();

    cleanup();
    render(<SettingsGeneralTab {...base} appVersion="   " />);
    expect(document.querySelector('[data-settings-section="about"]')).toBeNull();
  });

  it("renders the normalized app version without a build badge on release builds", () => {
    render(
      <SettingsGeneralTab {...base} appVersion="0.1.26" buildKind="release" />,
    );
    const section = aboutSection();
    expect(section.getByText("关于")).toBeTruthy();
    expect(section.getByText("应用版本")).toBeTruthy();
    expect(section.getByText("v0.1.26")).toBeTruthy();
    expect(section.queryByText("dev")).toBeNull();
  });

  it("renders a dev badge when buildKind is dev", () => {
    render(<SettingsGeneralTab {...base} appVersion="v0.1.26" buildKind="dev" />);
    const section = aboutSection();
    expect(section.getByText("v0.1.26")).toBeTruthy();
    expect(section.getByText("dev")).toBeTruthy();
  });

  it("renders English labels under an English provider", () => {
    render(
      <I18nProvider language="en">
        <SettingsGeneralTab {...base} appVersion="0.1.26" buildKind="release" />
      </I18nProvider>,
    );
    const section = aboutSection();
    expect(section.getByText("About")).toBeTruthy();
    expect(section.getByText("Version")).toBeTruthy();
    expect(section.getByText("v0.1.26")).toBeTruthy();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/SettingsGeneralTab.test.tsx`
Expected: FAIL (`about section not rendered`).

- [ ] **Step 3: Add i18n keys and implement the About section in `SettingsGeneralTab.tsx`**

1. In `desktop/src/lib/i18n/messages/zh/settings-general.ts`, add:
```ts
  "settings.general.about": "关于",
  "settings.general.version": "应用版本",
```

2. In `desktop/src/lib/i18n/messages/en/settings-general.ts`, add:
```ts
  "settings.general.about": "About",
  "settings.general.version": "Version",
```

3. In `desktop/src/components/SettingsGeneralTab.tsx`:
- Import `formatAppVersion` from `../lib/appVersion`.
- Accept optional props `appVersion?: string` and `buildKind?: "dev" | "release" | "nogit"`.
- Compute `const formattedVersion = formatAppVersion(appVersion);`.
- After the `{showLanguage && (...)}` block inside `<section className="p-5">`, render:

```tsx
      {formattedVersion !== null && (
        <div
          data-settings-section="about"
          className="mt-8 border-t border-line pt-6"
        >
          <h2 className="text-sm font-medium text-fg">
            {t("settings.general.about")}
          </h2>
          <div className="mt-3 flex items-center justify-between gap-4">
            <span className="text-sm text-fg-muted">
              {t("settings.general.version")}
            </span>
            <div className="flex items-center gap-2">
              <span className="font-mono text-sm tabular-nums text-fg select-text">
                {formattedVersion}
              </span>
              {buildKind === "dev" && (
                <span className="rounded border border-line bg-raised px-1.5 py-0.5 font-mono text-[11px] leading-none text-fg-muted">
                  dev
                </span>
              )}
            </div>
          </div>
        </div>
      )}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/SettingsGeneralTab.test.tsx src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/settings-general.ts desktop/src/lib/i18n/messages/en/settings-general.ts desktop/src/components/SettingsGeneralTab.tsx desktop/src/components/SettingsGeneralTab.test.tsx
git commit -m "feat(desktop): render app version in settings general tab"
```

---

### Task 3: Capture `build/info` Version in `useHandshakeRecovery` & Wire `SettingsDialog` → `MainLayout` → `App`

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/App.tsx`

**Interfaces:**
- Consumes:
  - `resolveAppVersion` from `../lib/appVersion`
  - `getVersion` from `@tauri-apps/api/app` (called only when `isTauriRuntime()` is true)
  - `SettingsGeneralTab` props `appVersion` and `buildKind` (from Task 2)
- Produces:
  - `HandshakeRecoveryDeps.setServerVersion?: (v: string | null) => void`
  - `SettingsDialog` optional prop `appVersion?: string`
  - `MainLayoutModel.runtime.appVersion: string | null`

- [ ] **Step 1: Write failing tests in `useHandshakeRecovery.test.ts` and `SettingsDialog.test.tsx`**

1. In `desktop/src/hooks/useHandshakeRecovery.test.ts`, add a test verifying `build/info` forwards `version` to `setServerVersion`:

```ts
  it("reports build/info version via setServerVersion", async () => {
    const setServerVersion = vi.fn();
    const { run } = makeHarness({
      setServerVersion,
      request: (method) => {
        if (method === "build/info") {
          return Promise.resolve({ build_kind: "dev", version: "0.1.26" });
        }
        return defaultRequest(method);
      },
    });
    await run();
    expect(setServerVersion).toHaveBeenCalledWith("0.1.26");
  });
```
*(Match the exact helper signature already used in `useHandshakeRecovery.test.ts` when adding this test.)*

2. In `desktop/src/components/SettingsDialog.test.tsx`, add a test verifying `SettingsDialog` forwards `appVersion` and `buildKind` to `SettingsGeneralTab`:

```tsx
  it("passes appVersion and buildKind down to the general tab", () => {
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        appVersion="0.1.26"
        buildKind="dev"
      />,
    );
    const about = document.querySelector<HTMLElement>('[data-settings-section="about"]');
    expect(about).not.toBeNull();
    expect(within(about!).getByText("v0.1.26")).toBeTruthy();
    expect(within(about!).getByText("dev")).toBeTruthy();
  });
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts src/components/SettingsDialog.test.tsx`
Expected: FAIL (`setServerVersion` not called / `about` is null).

- [ ] **Step 3: Implement the wiring**

1. In `desktop/src/hooks/useHandshakeRecovery.ts`:
- Add `setServerVersion?: (v: string | null) => void;` to `HandshakeRecoveryDeps`.
- Destructure `setServerVersion` in `createHandshakeRecovery`.
- In `buildInfoP`:
```ts
      const buildInfoP = timed("build/info", async () => {
        try {
          const info = await globalReader.request<{
            build_kind?: unknown;
            version?: unknown;
          }>("build/info", {});
          if (isStale()) return;
          const kind = info.build_kind;
          setBuildKind(kind === "dev" || kind === "nogit" ? kind : "release");
          const rawVersion =
            typeof info.version === "string" ? info.version.trim() : "";
          setServerVersion?.(rawVersion || null);
        } catch {
          if (isStale()) return;
          setBuildKind("release");
          setServerVersion?.(null);
        }
      });
```

2. In `desktop/src/components/SettingsDialog.tsx`:
- Add `appVersion?: string;` to props destructuring and prop type definition.
- Pass `appVersion={appVersion}` and `buildKind={buildKind}` into `<SettingsGeneralTab ... />`.

3. In `desktop/src/components/MainLayout.tsx`:
- Add `appVersion: string | null;` to `MainLayoutModel.runtime`.
- Destructure `appVersion` from `model.runtime`.
- Pass `appVersion={appVersion ?? undefined}` into `<SettingsDialog ... />`.

4. In `desktop/src/App.tsx`:
- Import `getVersion` from `@tauri-apps/api/app` and `resolveAppVersion` from `./lib/appVersion`.
- Add state next to `buildKind`:
```ts
  const [serverVersion, setServerVersion] = useState<string | null>(null);
  const [shellVersion, setShellVersion] = useState<string | null>(null);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let cancelled = false;
    void getVersion()
      .then((v) => {
        if (!cancelled) setShellVersion(v);
      })
      .catch(() => {
        // 读取壳版本失败时由 `serverVersion`（build/info）兜底。
      });
    return () => {
      cancelled = true;
    };
  }, []);
```
- Pass `setServerVersion` into `createHandshakeRecovery({ ..., setBuildKind, setServerVersion, ... })`.
- Compute `const appVersion = resolveAppVersion(shellVersion, serverVersion);` and pass `appVersion` in `layoutModel.runtime`.

- [ ] **Step 4: Run targeted and full desktop tests + typecheck/build**

Run:
```bash
cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts src/components/SettingsDialog.test.tsx src/components/SettingsGeneralTab.test.tsx src/lib/appVersion.test.ts
cd desktop && npm run build
cd desktop && npm test
```
Expected: All tests pass and TypeScript + Vite build succeeds cleanly.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts desktop/src/components/SettingsDialog.tsx desktop/src/components/SettingsDialog.test.tsx desktop/src/components/MainLayout.tsx desktop/src/App.tsx
git commit -m "feat(desktop): wire shell and server app version into settings dialog"
```

---

### Task 4: Final Verification & CI Check

**Files:**
- None (verification only)

- [ ] **Step 1: Verify CI checks**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: All CI checks pass.

- [ ] **Step 2: Visual check (optional if screenshot fixture covers SettingsDialog, otherwise verify via desktop tests)**

If `desktop/npm run build` and `npm test` are green, review `git diff main...HEAD` to confirm no unintended files or formatting issues remain.
