# 会话侧边栏自动更新按钮设计（Desktop Auto-Updater）

## 背景与目标

桌面端（Tauri 2，macOS arm64 与 Windows x64）目前缺乏应用内自动更新能力：用户必须手动前往 GitHub Releases / GitLab / npm 升级。

本设计在左侧会话侧边栏（`ThreadSidebar`）底部栏右下角引入自动更新按钮：

- 后台静默检测 GitHub Releases 最新版本；
- 平时无更新时隐藏，保持侧边栏干净；
- 检测到新版本后在侧边栏右下角呈现紧凑更新按钮，点击即可在应用内下载、校验签名、原地替换并自动重启；
- 若点击时仍有会话正在运行（streaming 或等待审批），先弹出确认弹窗避免意外中断任务。

## 范围与非目标

**包含：**

1. 桌面端 Tauri 2 集成官方 `tauri-plugin-updater` 与 `tauri-plugin-process`；
2. 独立更新状态机、Hook（`useAppUpdater`）与侧边栏右下角按钮组件（`UpdateButton`）；
3. `ThreadSidebar` 底部栏接入与中英文 i18n 文案；
4. GitHub Actions 发版流水线（`.github/workflows/release.yml`）与 macOS / Windows 打包脚本产出签名更新产物与 `latest.json` 清单。

**不包含：**

- Web 端（`yi-agent web`）与 iOS 端自动更新（两类宿主不初始化 updater、不发请求、不渲染按钮）；
- GitLab 内网自动更新源或自定义镜像配置；
- 无人值守后台自动重启（必须由用户显式点击更新按钮触发）；
- 侧边栏常驻「手动检查更新」按钮或设置页内更新入口。

## 架构设计

### 1. 宿主边界与插件接入

- **仅桌面端启用**：
  - Rust 侧：`desktop/src-tauri/Cargo.toml` 在 `[target.'cfg(not(any(target_os = "android", target_os = "ios")))'.dependencies]` 下添加：
    - `tauri-plugin-updater = "2"`
    - `tauri-plugin-process = "2"`
  - `desktop/src-tauri/src/lib.rs` 的 `#[cfg(desktop)]` 链式初始化中注册：
    - `.plugin(tauri_plugin_updater::Builder::new().build())`
    - `.plugin(tauri_plugin_process::init())`
  - ACL：`desktop/src-tauri/capabilities/default.json` 的 `permissions` 追加 `"updater:default"` 与 `"process:allow-restart"`。
  - 前端：`desktop/package.json` 添加 `@tauri-apps/plugin-updater` 与 `@tauri-apps/plugin-process`。
  - 运行时守卫：前端仅在 `isTauriRuntime() && !isIos()` 为 `true` 时启用 updater；其余环境（浏览器、iOS、Vitest 默认 jsdom）为 no-op。
- **Tauri 配置（`desktop/src-tauri/tauri.conf.json`）**：
  - `bundle.createUpdaterArtifacts` 保持关闭于默认开发配置，仅在发版脚本（有签名私钥时）按需开启或通过 `tauri signer sign` 显式签名，保证本地 `npm run tauri build` 与 GitLab `release-dmg.sh` 无需私钥即可正常构建。
  - `plugins.updater` 配置：
    - `endpoints`: `["https://github.com/YichenGong/yi-agent/releases/latest/download/latest.json"]`
    - `pubkey`: minisign 公钥字符串（占位符由发版前一次性 `npx tauri signer generate` 生成并填回，且在 CI 密钥未配置时不阻断日常开发构建）。
- **重启与 sidecar 清理**：
  - `relaunch()` 会触发 Tauri 正常退出流程，命中 `desktop/src-tauri/src/lib.rs` 现有的 `RunEvent::ExitRequested` 分支，自动执行 `bridge::begin_shutdown(app)` 与 `bridge::kill_all_slots(app)`，确保 sidecar 与远端槽位干净退出后再启动新版本。

### 2. 前端状态机与模块划分

将纯状态逻辑、Tauri 副作用和 UI 拆成三个小而聚焦的模块：

1. **`desktop/src/lib/appUpdater.ts`**（纯逻辑，零 React / Tauri 依赖，可完整单测）
   - 常量：
     - `INITIAL_CHECK_DELAY_MS = 5_000`（启动后延迟 5 秒首次检查，避开冷启动握手高峰）
     - `CHECK_INTERVAL_MS = 4 * 60 * 60 * 1000`（每 4 小时定期静默检查）
   - 状态类型 `UpdaterState`（判别联合）：
     - `{ phase: "idle" }`
     - `{ phase: "checking" }`
     - `{ phase: "available"; version: string; notes: string | null }`
     - `{ phase: "downloading"; version: string; downloadedBytes: number; totalBytes: number | null; percent: number | null }`
     - `{ phase: "installing"; version: string }`
     - `{ phase: "error"; version: string; message: string }`
   - 纯函数：
     - `computeDownloadPercent(downloadedBytes: number, totalBytes: number | null): number | null`（向下取整并 clamp 到 `0..100`；`totalBytes === null || totalBytes <= 0` 返回 `null`）
     - `reduceUpdaterEvent(state: UpdaterState, event: UpdaterAction): UpdaterState`（单向状态转换，保证 `downloading` / `installing` 期间忽略后台周期检查结果，不覆盖用户正在进行的下载）
     - `formatUpdateTooltip(state: UpdaterState, t)`（生成 hover 提示文案，含版本号、精简 release notes 或错误摘要）

2. **`desktop/src/hooks/useAppUpdater.ts`**（副作用层，支持依赖注入以便单测）
   - 仅在 `enabled = isTauriRuntime() && !isIos()` 时启动定时器。
   - 使用动态 `import("@tauri-apps/plugin-updater")` 与 `import("@tauri-apps/plugin-process")` 加载插件，避免 Web/iOS 构建或测试环境在模块求值期触碰 Tauri IPC。
   - 持有最新 `Update` 实例的 ref（用于点击时执行 `downloadAndInstall` 与卸载时调用 `close()` 释放资源）。
   - 静默检查（`checkQuietly`）：
     - 若当前处于 `downloading` 或 `installing`，直接跳过；
     - 捕获并忽略所有网络 / 404 / 解析错误，不进入 `error` 态、不弹 toast。
   - 用户触发安装（`installUpdate`）：
     - 若无缓存的 `Update` 实例则先调用一次 `check()`；
     - 调用 `update.downloadAndInstall((ev) => ...)`：
       - `Started`：记录 `contentLength ?? null`，切入 `downloading`；
       - `Progress`：累加 `chunkLength`，更新百分比；
       - `Finished`：切入 `installing`；
     - 下载安装成功后调用 `relaunch()`；
     - 任何一步抛错则切入 `{ phase: "error", version, message }`，允许用户点击按钮重试。

3. **`desktop/src/components/UpdateButton.tsx`**（纯展示 + 确认弹窗）
   - Props：
     - `state: UpdaterState`
     - `runningCount: number`
     - `onInstall: () => void`
   - 渲染规则：
     - `phase === "idle" || phase === "checking"`：返回 `null`（不占位、不渲染）。
     - `phase === "available"`：渲染带 `data-update-button=""` 的紧凑高亮按钮（更新箭头图标 + 固定文案「下载新版本」/ 英文 `Download update`，hover tooltip 显示具体版本号 `v{version}` 与 release notes 摘要；宽/窄侧栏下通过 `shrink-0` 与紧凑 padding 防止挤压左侧设置按钮与运行中计数）。
     - `phase === "downloading"`：`disabled`，显示旋转图标 + `{percent}%`（`percent === null` 时仅显示“下载中”或省略数字的紧凑状态）。
     - `phase === "installing"`：`disabled`，显示“安装中…”。
     - `phase === "error"`：可点击重试，错误语义色（`text-red-400` / 错误边框），tooltip 附带 `state.message`。
   - 点击确认门禁：
     - 点击时若 `runningCount > 0`，打开基于现有 `desktop/src/ui/Modal.tsx` 的确认弹窗：
       - 标题：「有会话正在运行」
       - 说明：「当前有 {count} 个会话正在运行，立即更新将中断这些任务并重启应用。」
       - 按钮：「取消」/「立即更新」（确认后关闭弹窗并调用 `onInstall()`）。
     - 若 `runningCount === 0`，直接调用 `onInstall()`。

### 3. `ThreadSidebar` 底部栏布局

`desktop/src/components/ThreadSidebar.tsx` 底部栏当前结构：

```tsx
<div className="mt-auto flex items-center border-t border-line p-2">
  <button aria-label={t("sidebar.settings")} ... />
  <ActiveSessionCount count={runningCount} subagentCount={runningSubagents} stale={statusStale} />
</div>
```

改造后：
- 在 `ActiveSessionCount` 右侧放入 `<div className="ml-auto shrink-0"><UpdateButton ... /></div>`（当 `UpdateButton` 返回 `null` 时可不渲染或零宽），确保：
  - 始终固定在左侧侧边栏的右下方；
  - 左侧设置按钮与运行中会话计数位置不变；
  - 窄侧边栏（默认最小宽度）下通过 `min-w-0` / `truncate` 与 `shrink-0` 互不重叠、不撑破侧栏高度。
- `ThreadSidebar` 接收可选 prop `updater?: { state: UpdaterState; onInstall: () => void }`（默认 `undefined`，兼容所有既有单测与浏览器 fixture，无需改动无关测试；同时便于 `ui-screenshot` fixture 传入 mock 状态截图验收）。
- `App.tsx`（经 `MainLayout.tsx` 透传）调用 `useAppUpdater()` 并将 `{ state, onInstall }` 传入 `ThreadSidebar`。

### 4. 发版流水线与签名产物（GitHub Releases）

1. **macOS arm64（`desktop/scripts/package-npm-app.sh` + `.github/workflows/release.yml` `macos-release`）**：
   - `package-npm-app.sh` 保持先执行 `tauri build --bundles app`、再执行三层 `codesign --force --sign -` 与 `codesign --verify --strict` 的既有顺序；
   - 在签名校验通过后，将最终的 `yi-agent.app` 打包为 `yi-agent-rs/dist/yi-agent_${VERSION}_aarch64.app.tar.gz`（使用 `tar -czf ... -C "$(dirname "$APP_SRC")" yi-agent.app`）；
   - 当环境变量 `TAURI_SIGNING_PRIVATE_KEY` 存在时，调用 `npx tauri signer sign <tar.gz>` 产出 `yi-agent_${VERSION}_aarch64.app.tar.gz.sig`（本地无私钥时跳过签名并打印提示，不阻断本地构建）；
   - `macos-release` 的 `Upload macOS/Linux release assets` 将 `*.app.tar.gz` 与 `*.app.tar.gz.sig` 一并纳入 `macos-dist` artifact。

2. **Windows x64（`desktop/scripts/package-npm-app-windows.mjs` + `.github/workflows/release.yml` `windows-release`）**：
   - 在 `signAndVerify([nsisPath, msiPath])` 完成后（确保签名覆盖最终 Authenticode 签名后的字节），若存在 `TAURI_SIGNING_PRIVATE_KEY`，调用 `npx tauri signer sign <nsisPath>` 产出 `<nsisPath>.sig`，并随 `stageArtifacts` 一并复制到 `yi-agent-rs/dist/`；
   - `windows-release` 的 `Upload Windows release assets` 将 `*-setup.exe.sig` 纳入 `windows-dist` artifact。

3. **汇总生成 `latest.json`（新增 `desktop/scripts/generate-updater-manifest.mjs` + `github-release`）**：
   - 纯 Node 脚本，导出可单测的纯函数 `buildUpdaterManifest({ version, repo, tag, pubDate, notes, platforms })`；
   - 读取 `yi-agent-rs/dist/yi-agent_${VERSION}_aarch64.app.tar.gz.sig` 与 `yi-agent-rs/dist/yi-agent_${VERSION}_x64-setup.exe.sig`（两个平台签名均存在时生成 `yi-agent-rs/dist/latest.json`）；
   - 输出标准 Tauri v2 updater JSON：
     ```json
     {
       "version": "0.1.26",
       "notes": "See GitHub Release v0.1.26",
       "pub_date": "2026-12-23T00:00:00Z",
       "platforms": {
         "darwin-aarch64": {
           "signature": "<sig>",
           "url": "https://github.com/YichenGong/yi-agent/releases/download/v0.1.26/yi-agent_0.1.26_aarch64.app.tar.gz"
         },
         "windows-x86_64": {
           "signature": "<sig>",
           "url": "https://github.com/YichenGong/yi-agent/releases/download/v0.1.26/yi-agent_0.1.26_x64-setup.exe"
         }
       }
     }
     ```
   - `github-release` job：
     - 资产校验更新为同时校验 6 个既有基础资产 + `yi-agent_${VERSION}_aarch64.app.tar.gz`；当签名文件存在时运行 `generate-updater-manifest.mjs` 生成 `latest.json` 并随 `softprops/action-gh-release@v2` 一并上传（`*.app.tar.gz`、`*.sig`、`latest.json`）。
     - 在 `macos-release` 与 `windows-release` 步骤注入 `TAURI_SIGNING_PRIVATE_KEY` 与 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` secrets。

## 错误处理与边界情况

- **网络不可达 / GitHub 限流 / 尚未发布 `latest.json`**：后台静默检查捕获所有异常并保持 `idle`，不弹窗、不打扰用户。
- **签名不匹配 / 下载中断**：仅在用户主动点击更新后进入 `error` 态，展示明确失败状态并允许点击重试。
- **重复点击 / 下载中遇到周期检查**：`downloading` 与 `installing` 态按钮禁用，且周期检查直接短路，避免状态抖动。
- **组件卸载 / 热重载**：清理所有 timer 与未完成的 `Update` 句柄（`update.close()`）。
- **dev / 本地无签名密钥环境**：`tauri.conf.json` 与打包脚本允许无私钥构建，不会破坏 `just ci`、本地 `tauri build` 或 GitLab `release-dmg.sh`。

## 测试与验收标准

1. **前端单测（Vitest）**：
   - `desktop/src/lib/appUpdater.test.ts`：覆盖百分比计算、全部状态转换、下载中忽略周期检查、tooltip 格式化。
   - `desktop/src/hooks/useAppUpdater.test.tsx`：覆盖仅桌面 Tauri 启用、延迟检查与周期检查、静默失败吞错、点击下载进度回调与 `relaunch()`、下载失败进入错误重试态。
   - `desktop/src/components/UpdateButton.test.tsx`：覆盖 `idle`/`checking` 不渲染、`available`/`downloading`/`installing`/`error` 渲染、空闲直接安装、有运行中会话弹确认弹窗并可取消或确认安装。
   - `desktop/src/components/ThreadSidebar.test.tsx`：验证右下角挂载位置与无 `updater` prop 时的向后兼容。
   - `desktop/src/lib/i18n/i18nCoverage.test.ts`：中英文 key 完整对称。
2. **发版脚本单测（Vitest）**：
   - `desktop/scripts/generate-updater-manifest.test.mjs`（或纳入 desktop vitest）：覆盖 `latest.json` 字段格式、GitHub Release URL 拼接、缺签名文件报错。
3. **Rust / Tauri 编译与单测**：
   - `desktop/src-tauri` 下 `cargo check` 与 `cargo test` 通过，`capabilities/default.json` 权限被正确加载。
4. **UI 视觉验收**：
   - 使用 `ui-screenshot` 验证深/浅主题、常规与窄侧边栏宽度下右下角更新按钮的布局与可读性。
5. **CI 门禁**：
   - `cd yi-agent-rs && just ci` 全绿。
