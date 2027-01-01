# Release 二进制与安装包体积优化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 通过升级 Rust release profile（`opt-level = "s"` + fat LTO）、剔除前端 KaTeX 冗余旧字体格式（`.ttf`/`.woff`）以及将本地 `.dmg` 压缩格式升级为 `ULMO`，在不改变业务逻辑与崩溃隔离语义的前提下压缩 `yi-agent` CLI、桌面端 `.app` 与 `.dmg` 产物体积。

**Architecture:** 改动分布在三个独立边界：（1）`yi-agent-rs/Cargo.toml` 与 `desktop/src-tauri/Cargo.toml` 的 `[profile.release]` 编译配置；（2）`desktop/scripts/vite-katex-woff2-only.ts` 轻量 Vite transform 插件及其在 `desktop/vite.config.ts` 中的注册；（3）`scripts/rebuild.sh` 的 `hdiutil create` 压缩格式参数。三部分互不耦合，每项均可独立测试与验证。

**Tech Stack:** Rust / Cargo (`[profile.release]`), TypeScript / Vite 8 / Vitest, Bash (`hdiutil`).

## Global Constraints

- 严禁在 `yi-agent-rs/Cargo.toml` 中开启 `panic = "abort"`（生产代码依赖 `catch_unwind` 隔离工具调用、文档解析、supervisor 对账循环与 subagent）。
- 不修改 `desktop/scripts/build-sidecar.mjs`（其已传入 `--no-default-features` 关闭 `embed-web-ui`）。
- 不引入任何新的 Rust crate 或 npm 依赖。
- Vite 插件路径匹配必须同时兼容 POSIX（`/`）与 Windows（`\`）路径分隔符。
- 所有提交遵循 conventional commits，不添加 `Co-Authored-By`。

---

### Task 1: 剔除前端 KaTeX 冗余 `.ttf` / `.woff` 字体

**Files:**
- Create: `desktop/scripts/vite-katex-woff2-only.ts`
- Create: `desktop/scripts/vite-katex-woff2-only.test.ts`
- Modify: `desktop/vite.config.ts:1-22`

**Interfaces:**
- Consumes: `vite` 的 `Plugin` 类型（仅类型导入）。
- Produces:
  - `stripLegacyKatexFonts(css: string): string`
  - `katexWoff2OnlyPlugin(): Plugin`

- [ ] **Step 1: 编写失败的单元测试**

创建 `desktop/scripts/vite-katex-woff2-only.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import {
  katexWoff2OnlyPlugin,
  stripLegacyKatexFonts,
} from "./vite-katex-woff2-only";

describe("stripLegacyKatexFonts", () => {
  it("removes woff and ttf fallbacks while preserving woff2 entries", () => {
    const sample =
      '@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2"),url(fonts/KaTeX_AMS-Regular.woff) format("woff"),url(fonts/KaTeX_AMS-Regular.ttf) format("truetype")}@font-face{font-family:KaTeX_Main;src:url(fonts/KaTeX_Main-Bold.woff2) format("woff2"),url(fonts/KaTeX_Main-Bold.woff) format("woff"),url(fonts/KaTeX_Main-Bold.ttf) format("truetype")}';

    const out = stripLegacyKatexFonts(sample);

    expect(out).toBe(
      '@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2")}@font-face{font-family:KaTeX_Main;src:url(fonts/KaTeX_Main-Bold.woff2) format("woff2")}',
    );
  });

  it("leaves unrelated CSS untouched", () => {
    const css = ".prose { color: red; }";
    expect(stripLegacyKatexFonts(css)).toBe(css);
  });
});

describe("katexWoff2OnlyPlugin", () => {
  it("transforms only katex.min.css on both POSIX and Windows paths", () => {
    const plugin = katexWoff2OnlyPlugin();
    const transform = plugin.transform as (
      code: string,
      id: string,
    ) => { code: string; map: null } | null;

    const input =
      '@font-face{src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2"),url(fonts/KaTeX_AMS-Regular.woff) format("woff"),url(fonts/KaTeX_AMS-Regular.ttf) format("truetype")}';

    const posixRes = transform(
      input,
      "/repo/desktop/node_modules/katex/dist/katex.min.css?used",
    );
    expect(posixRes?.code).toBe(
      '@font-face{src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2")}',
    );

    const winRes = transform(
      input,
      "C:\\repo\\desktop\\node_modules\\katex\\dist\\katex.min.css",
    );
    expect(winRes?.code).toBe(
      '@font-face{src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2")}',
    );

    expect(transform(input, "/repo/desktop/src/index.css")).toBeNull();
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run scripts/vite-katex-woff2-only.test.ts`
Expected: FAIL（`Failed to resolve import "./vite-katex-woff2-only"`）。

- [ ] **Step 3: 实现 Vite 插件并在 `desktop/vite.config.ts` 注册**

创建 `desktop/scripts/vite-katex-woff2-only.ts`：

```ts
import type { Plugin } from "vite";

const LEGACY_FONT_FALLBACK_RE =
  /,url\([^)]+\.(?:woff|ttf)\)\s*format\(["'](?:woff|truetype)["']\)/g;

/**
 * Strip legacy `.woff` and `.ttf` fallbacks from KaTeX `@font-face` rules,
 * keeping only `.woff2` (natively supported by WKWebView, Chromium, Safari,
 * Firefox, and Edge).
 */
export function stripLegacyKatexFonts(css: string): string {
  return css.replace(LEGACY_FONT_FALLBACK_RE, "");
}

export function katexWoff2OnlyPlugin(): Plugin {
  return {
    name: "katex-woff2-only",
    enforce: "pre",
    transform(code, id) {
      const cleanId = id.split("?", 1)[0];
      if (
        !cleanId.endsWith("/katex/dist/katex.min.css") &&
        !cleanId.endsWith("\\katex\\dist\\katex.min.css")
      ) {
        return null;
      }
      return {
        code: stripLegacyKatexFonts(code),
        map: null,
      };
    },
  };
}
```

修改 `desktop/vite.config.ts`，导入并注册 `katexWoff2OnlyPlugin()`：

```ts
import { katexWoff2OnlyPlugin } from "./scripts/vite-katex-woff2-only";
```

将 `plugins: [react()]` 更新为：

```ts
  plugins: [react(), katexWoff2OnlyPlugin()],
```

- [ ] **Step 4: 运行前端单测与生产构建验证**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: 所有 Vitest 测试通过（含 `vite-katex-woff2-only.test.ts` 与 `MarkdownText.test.tsx`），且构建成功。

再核对 `desktop/dist/assets/` 字体产物：
```bash
test "$(find desktop/dist/assets -name 'KaTeX*.ttf' -o -name 'KaTeX*.woff' | wc -l | tr -d ' ')" -eq 0 \
  && test "$(find desktop/dist/assets -name 'KaTeX*.woff2' | wc -l | tr -d ' ')" -gt 0 \
  && echo "katex woff2-only verified"
```
Expected: 输出 `katex woff2-only verified`。

- [ ] **Step 5: 提交**

```bash
git add desktop/scripts/vite-katex-woff2-only.ts desktop/scripts/vite-katex-woff2-only.test.ts desktop/vite.config.ts
git commit -m "perf(desktop): strip legacy KaTeX ttf/woff fonts in Vite build"
```

---

### Task 2: 升级 `yi-agent-rs` 与 `desktop` 的 Release Profile 体积优化

**Files:**
- Modify: `yi-agent-rs/Cargo.toml:168-173`
- Modify: `desktop/src-tauri/Cargo.toml:100-106`

**Interfaces:**
- Consumes: 无
- Produces: 两个 Cargo workspace/package 的 `[profile.release]` 配置。

- [ ] **Step 1: 更新 `yi-agent-rs/Cargo.toml` 的 `[profile.release]`**

将 `yi-agent-rs/Cargo.toml` 末尾的 `[profile.release]` 块修改为：

```toml
# 远端 SSH 安装与 CLI 分发体积优化：fat LTO + 体积优先优化（opt-level = "s"）
# + 单 CGU + 剥离符号表，在不显著影响 IO/网络密集型 Agent 性能的前提下进一步
# 压缩机器码段（__text）。
# 注意：严禁开启 `panic = "abort"`——生产代码依赖 `catch_unwind` 隔离工具调用、
# 第三方文档解析器（read_document）、supervisor 对账循环与 subagent panic。
[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = "symbols"
```

- [ ] **Step 2: 更新 `desktop/src-tauri/Cargo.toml` 的 `[profile.release]`**

将 `desktop/src-tauri/Cargo.toml` 中的 `opt-level = 3` 改为 `opt-level = "s"`：

```toml
# Read the optimization guideline for more details: https://tauri.app/concept/size/#cargo-configuration
[profile.release]
codegen-units = 1
lto = true
opt-level = "s"
panic = "abort"
strip = true
```

- [ ] **Step 3: 实编 release 二进制并记录体积对比**

Run:
```bash
cd yi-agent-rs && cargo build -p yi-agent --release --no-default-features && ls -lh target/release/yi-agent && target/release/yi-agent --version
```
Expected: 编译成功，`yi-agent` 体积显著低于基线 33 MB，`--version` 正常打印。

Run:
```bash
cd desktop/src-tauri && cargo build --release && ls -lh target/release/desktop
```
Expected: 编译成功，`desktop` 体积不大于基线 11 MB。

- [ ] **Step 4: 运行快速 CI 门禁确认无回归**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: 全部通过。

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/Cargo.toml desktop/src-tauri/Cargo.toml
git commit -m "perf(build): optimize release profiles with opt-level=s and fat LTO"
```

---

### Task 3: 将 `scripts/rebuild.sh` 的本地 `.dmg` 压缩格式升级为 `ULMO`

**Files:**
- Modify: `scripts/rebuild.sh:635-642`

**Interfaces:**
- Consumes: macOS `hdiutil`（macOS 10.15+ 原生支持 `ULMO`）。
- Produces: `scripts/rebuild.sh` 中采用 `-format ULMO` 的 `.dmg` 打包命令。

- [ ] **Step 1: 修改 `scripts/rebuild.sh` 的 `hdiutil create` 格式参数**

将 `scripts/rebuild.sh` 中：
```bash
  hdiutil create -volname "yi-agent" -srcfolder "$app_src" \
    -ov -format UDZO "$dmg_src/yi-agent_${VERSION}_aarch64.dmg" >/dev/null
```
修改为：
```bash
  # ULMO（LZMA，macOS 10.15+ 原生支持）比 UDZO（zlib）压缩率高 15%~25%。
  hdiutil create -volname "yi-agent" -srcfolder "$app_src" \
    -ov -format ULMO "$dmg_src/yi-agent_${VERSION}_aarch64.dmg" >/dev/null
```

- [ ] **Step 2: 验证脚本语法与关键字**

Run:
```bash
bash -n scripts/rebuild.sh && grep -n "format ULMO" scripts/rebuild.sh
```
Expected: 退出码 0，且匹配到 `-format ULMO` 行。

- [ ] **Step 3: 提交**

```bash
git add scripts/rebuild.sh
git commit -m "perf(scripts): use ULMO (LZMA) compression for local macOS dmg"
```

---

### Task 4: 全量最终验证

**Files:**
- 无新增改动（仅验证）

- [ ] **Step 1: 运行 `yi-agent-rs` 完整本地 CI**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: 全绿。

- [ ] **Step 2: 运行 `desktop` 前端全量单测与构建**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: 全绿，且 `desktop/dist/assets/` 下无 `KaTeX*.ttf` / `KaTeX*.woff`。

- [ ] **Step 3: 汇总优化前后实测体积**

Run:
```bash
ls -lh yi-agent-rs/target/release/yi-agent desktop/src-tauri/target/release/desktop && du -sh desktop/dist
```
将实测体积对比（对比基线：`yi-agent` 33 MB、`desktop` 11 MB、`desktop/dist` 5.2 MB）附在最终汇报中。
