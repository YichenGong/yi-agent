# Release 二进制与安装包体积优化设计

- 日期：2027-01-01
- 状态：已确认，待实施
- 适用范围：`yi-agent-rs`、`desktop`、`scripts/rebuild.sh`

## 1. 背景与基线

基于 `v0.1.31`（macOS `aarch64`）实测基线：

| 产物 | 当前配置 | 基线体积 |
|---|---|---:|
| `yi-agent-rs/target/release/yi-agent` | `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, 默认 `opt-level = 3` | 33 MB（`__text` 段占 25.1 MB） |
| `desktop/src-tauri/target/release/desktop` | `lto = true`, `codegen-units = 1`, `opt-level = 3`, `panic = "abort"`, `strip = true` | 11 MB |
| `desktop/dist/assets/KaTeX*` | 同时打包 `.ttf`（501.6 KB）+ `.woff`（296.0 KB）+ `.woff2`（250.2 KB） | ~1.05 MB（其中 797.6 KB 为冗余旧格式） |
| `yi-agent.app` | `desktop`（11 MB）+ sidecar `yi-agent`（33 MB）+ 资源（~1 MB） | 45 MB |
| `yi-agent_0.1.31_aarch64.dmg` | `hdiutil create -format UDZO`（zlib） | 23 MB |

注：`desktop/scripts/build-sidecar.mjs` 已传入 `--no-default-features` 关闭 `embed-web-ui`，桌面 sidecar 不存在重复内嵌 `desktop/dist` 的问题，本设计不改动该路径。

## 2. 目标与非目标

### 目标

在不改动业务逻辑、不引入新第三方依赖、不破坏代码签名与崩溃隔离语义的前提下，通过低风险配置与构建链路优化进一步压缩 release 二进制与安装包体积：

1. 将 `yi-agent-rs` release profile 升级为 `lto = true`（fat LTO）+ `opt-level = "s"`。
2. 将 `desktop` Tauri 壳 release profile 升级为 `opt-level = "s"`。
3. 在前端 Vite 构建阶段剔除 `katex.min.css` 中的 `.woff` 与 `.ttf` 冗余回退字体，仅保留现代浏览器与 WKWebView 原生支持的 `.woff2`。
4. 将 `scripts/rebuild.sh` 的本地 `.dmg` 压缩格式从 `UDZO`（zlib）升级为 `ULMO`（LZMA，macOS 10.15+ 原生支持）。

### 非目标（明确不做）

1. **禁止在 `yi-agent-rs` 开启 `panic = "abort"`**：虽然栈展开表（`__gcc_except_tab` + `__eh_frame` + `__unwind_info`）合计占 ~3.8 MB，但生产代码多处依赖 `std::panic::catch_unwind` 实现异常隔离：
   - `yi-agent-rs/crates/yi-agent-core/src/agent.rs`（工具调用隔离）
   - `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs`（第三方 PDF/DOCX 解析器防崩溃）
   - `yi-agent-rs/crates/yi-agent-runtime/src/supervise.rs`（生产对账循环）
   - `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`（子 agent 隔离）
   开启 `panic = "abort"` 会导致上述路径的 panic 直接击穿并终止整个 `app-server` / sidecar 进程。必须在 `yi-agent-rs/Cargo.toml` 注释中显式记录该约束。
2. **不使用 UPX 加壳**：会破坏 macOS 代码签名与 Apple 公证，并增加杀软误报。
3. **不拆分 `tokio` / TUI / 文档解析依赖**：留待后续按需评估，不在本轮低风险范围内。

## 3. 详细设计

### 3.1 `yi-agent-rs/Cargo.toml` `[profile.release]`

将 `yi-agent-rs/Cargo.toml` 的 `[profile.release]` 调整为：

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

### 3.2 `desktop/src-tauri/Cargo.toml` `[profile.release]`

将 `desktop/src-tauri/Cargo.toml` 的 `[profile.release]` 中 `opt-level = 3` 改为 `opt-level = "s"`，其余已开启项（`codegen-units = 1`、`lto = true`、`panic = "abort"`、`strip = true`）保持不变。桌面壳仅负责窗口管理、原生菜单/托盘与 sidecar IPC 桥接，非 CPU 密集型。

### 3.3 `desktop` 前端剔除 KaTeX 冗余字体（`.ttf` / `.woff`）

- 新增纯函数模块与 Vite 插件 `desktop/scripts/vite-katex-woff2-only.ts`：
  - `stripLegacyKatexFonts(css: string): string`：移除 `@font-face` `src` 中形如 `,url(...woff) format("woff")` 与 `,url(...ttf) format("truetype")` 的回退条目（同时兼容单双引号与空白），仅保留 `.woff2`。
  - `katexWoff2OnlyPlugin(): Plugin`：在 `enforce: "pre"` 的 `transform` 钩子中，仅当模块路径（去掉 query 后，兼容 POSIX `/` 与 Windows `\` 分隔符）以 `katex/dist/katex.min.css` 结尾时调用 `stripLegacyKatexFonts`，其他模块直接返回 `null` 透传。
- 在 `desktop/vite.config.ts` 的 `plugins` 列表中注册 `katexWoff2OnlyPlugin()`。
- 说明：`katex/dist/fonts/` 中全部 20 个字体均提供 `.woff2` 版本（极小字体由 Vite 自动内联为 data URI，其余以 `.woff2` 文件输出），剔除 `.woff` 与 `.ttf` 后所有数学公式字重完整保留，零视觉回退，同时减小 `desktop/dist` 与 CLI `embed-web-ui` 内嵌体积约 800 KB。

### 3.4 `scripts/rebuild.sh` `.dmg` 压缩格式升级

将 `scripts/rebuild.sh` 中 `hdiutil create` 的 `-format UDZO` 改为 `-format ULMO`（LZMA 压缩），并补充注释说明 macOS 10.15+ 原生支持 ULMO、可比 UDZO 进一步缩小 `.dmg` 下载体积 15%~25%。

## 4. 验证与验收标准

1. **后端与全仓门禁**：
   - `yi-agent-rs` 下 `just ci` 全绿（含 `catch_unwind` 相关单测）。
   - `cargo build -p yi-agent --release --no-default-features` 成功，产物体积低于基线 33 MB，`yi-agent --version` 正常输出。
2. **前端与桌面壳**：
   - `desktop` 下 `npm test` 全绿（含新增 `vite-katex-woff2-only.test.ts` 与既有 `MarkdownText.test.tsx`）。
   - `desktop` 下 `npm run build` 成功后，`desktop/dist/assets/` 中 `KaTeX*.ttf` 与 `KaTeX*.woff` 文件数均为 `0`，且存在 `KaTeX*.woff2` 文件。
   - `desktop/src-tauri` 下 `cargo build --release` 成功，`desktop` 二进制体积不大于基线 11 MB。
3. **打包脚本**：
   - `bash -n scripts/rebuild.sh` 语法检查通过，`scripts/rebuild.sh` 中 `hdiutil create` 使用 `-format ULMO`。
4. **实测体积记录**：
   - 实现完成后在汇报中附带优化前后的实测字节/MB 对比（`yi-agent`、`desktop`、`desktop/dist`）。
