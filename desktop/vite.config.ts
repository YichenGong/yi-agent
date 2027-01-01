import { defineConfig } from "vite";
import { configDefaults } from "vitest/config";
import react from "@vitejs/plugin-react";
import { katexWoff2OnlyPlugin } from "./scripts/vite-katex-woff2-only";
// @ts-expect-error type error without @types/node package
import process from "node:process";
const host = process.env.TAURI_DEV_HOST;

// https://vite.dev/config/
export default defineConfig(() => ({
  plugins: [react(), katexWoff2OnlyPlugin()],

  // 两个 HTML 入口：`index.html` 是主窗口，`island.html` 是灵动岛浮窗。
  // 不显式列出的话 Vite 只认 index.html，浮窗加载会 404。
  build: {
    rollupOptions: {
      input: {
        main: "index.html",
        island: "island.html",
      },
    },
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `src-tauri`
      ignored: ["**/src-tauri/**"],
    },
    // 浏览器版 dev server 与 sidecar WebSocket 同源：把 `/ws` 代理到本机 sidecar
    // （默认 7292），前端不必再为纯浏览器开发单独配远端地址。
    proxy: {
      "/ws": {
        target: "http://127.0.0.1:7292",
        ws: true,
      },
    },
  },

  test: {
    // `scripts/plugins/probe-report.test.mjs` uses `node:test`, not vitest, so
    // the probe stays runnable with plain
    // `node --test desktop/scripts/plugins/probe-report.test.mjs` (the path the
    // plan specifies) while `npm test` stays green. Vitest's default include
    // would otherwise collect it and fail with "No test suite found".
    exclude: [...configDefaults.exclude, "scripts/plugins/**"],
  },
}));
