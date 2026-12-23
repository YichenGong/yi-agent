# yi-agent Web 浏览器图标对齐 macOS App Logo 设计说明

## 1. 背景与问题

`yi-agent web` 托管 `desktop/` 构建出的静态前端产物（磁盘 `--dist` 或 `embed-web-ui` 编译期内嵌）。当前 `desktop/index.html` 第 5 行仍保留 Vite 脚手架默认的 favicon：

```html
<link rel="icon" type="image/svg+xml" href="/vite.svg" />
```

导致在浏览器标签页、书签栏和移动端主屏幕图标中显示的是 Vite 图标，而不是 yi-agent 的 macOS App Logo（`desktop/src-tauri/icons/icon.png`）。

## 2. 目标与范围

### 目标

1. 将 `yi-agent web` 浏览器图标（favicon 与 Apple Touch Icon）对齐为 macOS App Logo。
2. 裁掉 macOS App 图标源图四周用于 Dock 的透明安全留白及外投影，使圆角矩形图标本体在 16×16 / 32×32 浏览器标签页中占满可用区域、视觉尺寸与常见网站图标一致。
3. 提供可复现的图标生成脚本，确保后续更新 macOS App Logo 时可一键同步 Web 图标。
4. 通过静态单测锁住 `desktop/index.html` 图标声明与 `desktop/public/` 产物文件，防止回归到 `vite.svg` 或出现失效链接。

### 非目标

- 不修改 `desktop/src-tauri/icons/` 下的任何原生桌面/iOS 图标。
- 不修改独立看板前端 `yi-agent-rs/kanban/ui/`。
- 不修改 `yi-agent-rs/crates/yi-agent/src/web/assets.rs` 或 `build.rs`（`assets.rs` 已对 `.ico` 返回 `image/x-icon`、对 `.png` 返回 `image/png`；`build.rs` 的 `collect_dist_files` 会自动收集 `desktop/dist/` 下除 `island.html` 和 `.map` 外的全部静态文件）。
- 不引入新的 npm 运行时或开发依赖（脚本使用 macOS 系统自带 `sips` 与 Node.js 标准库完成裁剪、缩放与 `.ico` 封装）。

## 3. 设计方案

### 3.1 源图与裁剪几何

源图：`desktop/src-tauri/icons/icon.png`（1024×1024 RGBA PNG）。

实测源图非透明像素分布：
- `alpha >= 128`（图标圆角矩形本体）：`x ∈ [100, 923]`、`y ∈ [100, 923]`，严格居中、尺寸 **824×824**。
- `alpha ∈ [1, 127]`：macOS Dock 外投影（延伸至 `x ∈ [38, 985]`、`y ∈ [60, 1007]`）。

Web 图标裁剪区域定为 `offset (100, 100)`、尺寸 `824×824`（精确包裹圆角矩形本体，去除外投影与四周 100px 透明边距）。

### 3.2 生成产物清单

输出到 `desktop/public/`（Vite 构建时原样复制到 `desktop/dist/` 根目录）：

| 文件路径 | 格式与尺寸 | 用途 |
|---|---|---|
| `desktop/public/favicon.ico` | ICO（内嵌 16×16 与 32×32 PNG 帧） | 浏览器默认 `/favicon.ico` 请求与传统标签页/书签图标 |
| `desktop/public/favicon-32x32.png` | PNG 32×32 RGBA | 现代桌面浏览器高分屏标签页 |
| `desktop/public/apple-touch-icon.png` | PNG 180×180 RGBA | iOS/iPadOS 主屏幕书签、macOS Safari 收藏夹与标签页概览 |

同时删除不再被任何文件引用的 `desktop/public/vite.svg`（`desktop/public/tauri.svg` 若无引用检查后再决定不动，保持本次改动聚焦，不扩大无关删除面）。

体积预算：三个图标文件总大小应 `< 60 KB`，对 `embed-web-ui` 单二进制体积影响可忽略。

### 3.3 `desktop/index.html` 声明

将 `desktop/index.html` 中的 `<link rel="icon" type="image/svg+xml" href="/vite.svg" />` 替换为：

```html
    <link rel="icon" href="/favicon.ico" sizes="16x16 32x32" />
    <link rel="icon" type="image/png" sizes="32x32" href="/favicon-32x32.png" />
    <link rel="apple-touch-icon" sizes="180x180" href="/apple-touch-icon.png" />
```

不改动 `desktop/index.html` 中的 `<title>`、`<meta name="viewport">`、反闪烁主题脚本与入口脚本。

### 3.4 生成脚本

新增 `desktop/scripts/generate-web-icons.mjs`：
- 读取 `desktop/src-tauri/icons/icon.png`（固定相对路径，基于 `import.meta.dirname` 解析，不依赖 cwd）。
- 使用 macOS `sips` 将源图按 `offset (100, 100)` 裁剪为 `824×824` 临时 PNG，并高质量缩放到 16×16、32×32、180×180。
- 使用 Node.js 标准库（零第三方依赖）将 16×16 与 32×32 PNG 按标准 ICO（PNG-in-ICO，Vista+ / 全现代浏览器标准）格式打包为 `desktop/public/favicon.ico`。
- 输出 `desktop/public/favicon-32x32.png` 与 `desktop/public/apple-touch-icon.png`，并清理临时目录。
- 在 `desktop/package.json` 中不强制绑定到 `npm run build`（生成的图标随源码入库，避免在非 macOS CI 环境中依赖 `sips`）。

## 4. 验证与测试策略

1. **静态单元测试**（`desktop/src/webFavicon.test.ts`，在 Vitest Node 环境下运行，仿照 `desktop/src/mobileLayout.test.ts` 模式）：
   - 断言 `desktop/index.html` 不再包含 `vite.svg`。
   - 断言 `desktop/index.html` 声明了 `/favicon.ico`、`/favicon-32x32.png`、`/apple-touch-icon.png`。
   - 断言三个文件在 `desktop/public/` 中真实存在且非空。
   - 解析 PNG IHDR 校验 `favicon-32x32.png` 为 `32×32`、`apple-touch-icon.png` 为 `180×180`。
   - 解析 ICO 头校验 `favicon.ico` 为合法 ICO（type=1）且包含 16×16 与 32×32 两帧。
   - 校验三个文件总大小 `< 60 * 1024` 字节。
2. **构建验证**：
   - `cd desktop && npm test` 全绿。
   - `cd desktop && npm run build` 成功，且 `desktop/dist/` 下存在 `favicon.ico`、`favicon-32x32.png`、`apple-touch-icon.png`，不存在 `vite.svg`。
3. **视觉抽检**：
   - 人工/工具查看生成的 `apple-touch-icon.png` 与 `favicon-32x32.png`，确认圆角本体完整、无裁切错位、无明显透明外边距。
4. **Rust 侧回归验证**：
   - 若涉及 `yi-agent-rs/` 改动则跑 `just ci`；本次不改 Rust 代码，但可跑 `cargo nextest run --all-features -p yi-agent -E 'test(disk_static_router)'` 确认静态资源路由测试无异常。

## 5. 风险与约束

- `generate-web-icons.mjs` 依赖 macOS `sips`，仅在需要从源图重新生成图标时手动执行；日常构建与 CI 直接使用已提交的 `desktop/public/` 静态图标，跨平台（Linux/Windows/macOS）均无额外依赖。
- 浏览器对 `/favicon.ico` 有强缓存，但 `yi-agent-rs/crates/yi-agent/src/web/assets.rs` 对非 `assets/` 路径统一返回 `Cache-Control: no-cache`，因此升级后浏览器会自动重新协商拿到新图标。
