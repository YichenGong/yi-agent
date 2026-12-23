# yi-agent Web 浏览器图标对齐 macOS App Logo Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the default Vite favicon in `yi-agent web` with tightly cropped web icons (`favicon.ico`, `favicon-32x32.png`, `apple-touch-icon.png`) derived from the macOS app icon `desktop/src-tauri/icons/icon.png`, and lock the result with automated tests.

**Architecture:** A standalone zero-dependency Node.js script (`desktop/scripts/generate-web-icons.mjs`) crops the 824×824 rounded-square body out of the 1024×1024 macOS icon (`offset 100,100`) using macOS `sips`, scales it to 16/32/180 px, and packs the 16×16 and 32×32 PNGs into a standard PNG-in-ICO `desktop/public/favicon.ico`. The generated static assets are committed to `desktop/public/`, wired into `desktop/index.html`, and verified by a Vitest Node test (`desktop/src/webFavicon.test.ts`) plus `vite build`.

**Tech Stack:** Node.js ESM, macOS `sips` (generation script only), Vite 8, Vitest 3.

## Global Constraints

- Do NOT modify any icon files under `desktop/src-tauri/icons/`.
- Do NOT modify `yi-agent-rs/kanban/ui/` or Rust static asset serving code (`yi-agent-rs/crates/yi-agent/src/web/`).
- Do NOT add new npm dependencies to `desktop/package.json`.
- Crop geometry for `desktop/src-tauri/icons/icon.png` (1024×1024): exact offset `(100, 100)`, size `824×824`.
- Total size of the three generated files (`favicon.ico`, `favicon-32x32.png`, `apple-touch-icon.png`) must be `< 60 * 1024` bytes.
- Preserve all existing `<title>`, `<meta name="viewport">`, anti-flash theme script, and entry module script in `desktop/index.html`.

---

### Task 1: Add failing static verification test for Web favicon assets and HTML links

**Files:**
- Create: `desktop/src/webFavicon.test.ts`

**Interfaces:**
- Consumes: `desktop/index.html`, `desktop/public/favicon.ico`, `desktop/public/favicon-32x32.png`, `desktop/public/apple-touch-icon.png`
- Produces: Vitest test suite asserting HTML icon links, file existence, PNG dimensions, ICO frame dimensions, absence of `vite.svg`, and size budget.

- [ ] **Step 1: Write the failing test**

Create `desktop/src/webFavicon.test.ts`:

```ts
/** @vitest-environment node */
import { describe, it, expect } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { existsSync, readFileSync } from "node:fs";

const dir = String((import.meta as unknown as { dirname: string }).dirname);
const desktopRoot = `${dir}/..`;
const publicDir = `${desktopRoot}/public`;
const readIndexHtml = () => readFileSync(`${desktopRoot}/index.html`, "utf8");

function readPngDimensions(buf: Uint8Array): { width: number; height: number } {
  const sig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  for (let i = 0; i < sig.length; i++) {
    expect(buf[i]).toBe(sig[i]);
  }
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  return {
    width: view.getUint32(16, false),
    height: view.getUint32(20, false),
  };
}

function readIcoSizes(buf: Uint8Array): Array<{ width: number; height: number }> {
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  expect(view.getUint16(0, true)).toBe(0); // reserved
  expect(view.getUint16(2, true)).toBe(1); // type = ICO
  const count = view.getUint16(4, true);
  const sizes: Array<{ width: number; height: number }> = [];
  for (let i = 0; i < count; i++) {
    const off = 6 + i * 16;
    sizes.push({
      width: buf[off] === 0 ? 256 : buf[off],
      height: buf[off + 1] === 0 ? 256 : buf[off + 1],
    });
  }
  return sizes;
}

describe("web favicon alignment with macOS app logo", () => {
  it("declares yi-agent favicon and apple-touch-icon links without vite.svg", () => {
    const html = readIndexHtml();
    expect(html).not.toContain("vite.svg");
    expect(html).toMatch(
      /<link\s+rel="icon"\s+href="\/favicon\.ico"\s+sizes="16x16 32x32"\s*\/>/,
    );
    expect(html).toMatch(
      /<link\s+rel="icon"\s+type="image\/png"\s+sizes="32x32"\s+href="\/favicon-32x32\.png"\s*\/>/,
    );
    expect(html).toMatch(
      /<link\s+rel="apple-touch-icon"\s+sizes="180x180"\s+href="\/apple-touch-icon\.png"\s*\/>/,
    );
  });

  it("ships valid icon assets in desktop/public within size budget and removes vite.svg", () => {
    expect(existsSync(`${publicDir}/vite.svg`)).toBe(false);

    const ico = readFileSync(`${publicDir}/favicon.ico`);
    const png32 = readFileSync(`${publicDir}/favicon-32x32.png`);
    const apple180 = readFileSync(`${publicDir}/apple-touch-icon.png`);

    expect(readIcoSizes(ico)).toEqual([
      { width: 16, height: 16 },
      { width: 32, height: 32 },
    ]);
    expect(readPngDimensions(png32)).toEqual({ width: 32, height: 32 });
    expect(readPngDimensions(apple180)).toEqual({ width: 180, height: 180 });

    const totalBytes = ico.byteLength + png32.byteLength + apple180.byteLength;
    expect(totalBytes).toBeLessThan(60 * 1024);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/webFavicon.test.ts`
Expected: FAIL — `index.html` still contains `vite.svg` and the three icon files do not exist yet.

---

### Task 2: Add icon generator script and generate tightly cropped Web icons

**Files:**
- Create: `desktop/scripts/generate-web-icons.mjs`
- Create: `desktop/public/favicon.ico`
- Create: `desktop/public/favicon-32x32.png`
- Create: `desktop/public/apple-touch-icon.png`

**Interfaces:**
- Consumes: `desktop/src-tauri/icons/icon.png` (1024×1024 RGBA PNG)
- Produces: `desktop/public/favicon.ico` (16×16 + 32×32 PNG-in-ICO), `desktop/public/favicon-32x32.png` (32×32 PNG), `desktop/public/apple-touch-icon.png` (180×180 PNG)

- [ ] **Step 1: Write `desktop/scripts/generate-web-icons.mjs`**

Create `desktop/scripts/generate-web-icons.mjs`:

```mjs
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const desktopRoot = resolve(import.meta.dirname, "..");
const srcIcon = join(desktopRoot, "src-tauri", "icons", "icon.png");
const publicDir = join(desktopRoot, "public");

// `icon.png` is 1024x1024 with macOS Dock padding + outer shadow.
// Pixels with alpha >= 128 form the exact 824x824 rounded-square body at (100, 100).
const CROP_SIZE = 824;
const CROP_OFFSET = 100;

function runSips(args) {
  execFileSync("sips", args, { stdio: "pipe" });
}

function packPngsToIco(frames) {
  const headerSize = 6;
  const entrySize = 16;
  const dirSize = headerSize + entrySize * frames.length;
  const totalSize = dirSize + frames.reduce((sum, f) => sum + f.data.length, 0);
  const out = Buffer.alloc(totalSize);

  // ICONDIR header: reserved=0, type=1 (ICO), count=frames.length
  out.writeUInt16LE(0, 0);
  out.writeUInt16LE(1, 2);
  out.writeUInt16LE(frames.length, 4);

  let dataOffset = dirSize;
  for (let i = 0; i < frames.length; i++) {
    const { size, data } = frames[i];
    const entryOffset = headerSize + i * entrySize;
    out.writeUInt8(size >= 256 ? 0 : size, entryOffset);
    out.writeUInt8(size >= 256 ? 0 : size, entryOffset + 1);
    out.writeUInt8(0, entryOffset + 2); // color palette
    out.writeUInt8(0, entryOffset + 3); // reserved
    out.writeUInt16LE(1, entryOffset + 4); // color planes
    out.writeUInt16LE(32, entryOffset + 6); // bits per pixel
    out.writeUInt32LE(data.length, entryOffset + 8);
    out.writeUInt32LE(dataOffset, entryOffset + 12);

    data.copy(out, dataOffset);
    dataOffset += data.length;
  }
  return out;
}

const workDir = mkdtempSync(join(tmpdir(), "yi-agent-web-icons-"));
try {
  const cropped = join(workDir, "cropped.png");
  const png16Path = join(workDir, "favicon-16x16.png");
  const png32Path = join(publicDir, "favicon-32x32.png");
  const apple180Path = join(publicDir, "apple-touch-icon.png");

  runSips([
    "--cropOffset",
    String(CROP_OFFSET),
    String(CROP_OFFSET),
    "-c",
    String(CROP_SIZE),
    String(CROP_SIZE),
    srcIcon,
    "--out",
    cropped,
  ]);

  runSips(["-z", "16", "16", cropped, "--out", png16Path]);
  runSips(["-z", "32", "32", cropped, "--out", png32Path]);
  runSips(["-z", "180", "180", cropped, "--out", apple180Path]);

  const icoBuffer = packPngsToIco([
    { size: 16, data: readFileSync(png16Path) },
    { size: 32, data: readFileSync(png32Path) },
  ]);
  writeFileSync(join(publicDir, "favicon.ico"), icoBuffer);

  console.log("Generated web icons in desktop/public/:");
  for (const name of ["favicon.ico", "favicon-32x32.png", "apple-touch-icon.png"]) {
    const bytes = readFileSync(join(publicDir, name)).byteLength;
    console.log(`  - ${name} (${bytes} bytes)`);
  }
} finally {
  rmSync(workDir, { recursive: true, force: true });
}
```

- [ ] **Step 2: Run the generator script**

Run: `node desktop/scripts/generate-web-icons.mjs`
Expected: Prints the three generated files with byte counts, total well under 60 KB.

- [ ] **Step 3: Visually inspect the generated icons**

Use `view_image` on `desktop/public/apple-touch-icon.png` and `desktop/public/favicon-32x32.png` to verify:
- Rounded-square body fills the frame cleanly without the Dock outer margin/shadow.
- The metallic six-spoke emblem is centered and unclipped.

---

### Task 3: Wire icons into `desktop/index.html`, remove `vite.svg`, and run full verification

**Files:**
- Modify: `desktop/index.html:5`
- Delete: `desktop/public/vite.svg`

**Interfaces:**
- Consumes: `desktop/public/favicon.ico`, `desktop/public/favicon-32x32.png`, `desktop/public/apple-touch-icon.png`
- Produces: Updated `desktop/index.html` referencing the aligned icons and passing all desktop tests and build checks.

- [ ] **Step 1: Update `desktop/index.html` and remove `desktop/public/vite.svg`**

Replace line 5 in `desktop/index.html`:

```html
    <link rel="icon" type="image/svg+xml" href="/vite.svg" />
```

with:

```html
    <link rel="icon" href="/favicon.ico" sizes="16x16 32x32" />
    <link rel="icon" type="image/png" sizes="32x32" href="/favicon-32x32.png" />
    <link rel="apple-touch-icon" sizes="180x180" href="/apple-touch-icon.png" />
```

Delete `desktop/public/vite.svg`:

```bash
rm desktop/public/vite.svg
```

- [ ] **Step 2: Run the favicon test and full desktop test suite**

Run: `cd desktop && npx vitest run src/webFavicon.test.ts && npm test`
Expected: All tests PASS (including `antiFlash.test.ts`, `mobileLayout.test.ts`, and `webFavicon.test.ts`).

- [ ] **Step 3: Run frontend production build and verify `desktop/dist/` output**

Run:

```bash
cd desktop && npm run build && ls -la dist/favicon.ico dist/favicon-32x32.png dist/apple-touch-icon.png && test ! -e dist/vite.svg
```

Expected: Build succeeds with exit code 0; the three icon files exist in `desktop/dist/`; `dist/vite.svg` does not exist.

- [ ] **Step 4: Commit the changes**

```bash
git add desktop/index.html desktop/public/favicon.ico desktop/public/favicon-32x32.png desktop/public/apple-touch-icon.png desktop/public/vite.svg desktop/scripts/generate-web-icons.mjs desktop/src/webFavicon.test.ts
git commit -m "feat(web): align browser favicon with macOS app logo"
```
