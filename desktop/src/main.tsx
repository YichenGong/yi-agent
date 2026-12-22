import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { applyHostDataset } from "./lib/platform";
import { syncCacheScope } from "./lib/cacheScope";
import { applyLanguage, readCachedLanguage } from "./lib/language";
import { setActiveLocale } from "./lib/i18n";
import { ErrorBoundary } from "./ui/ErrorBoundary";
import { AppCrashedScreen } from "./ui/AppCrashedScreen";
import "./index.css";

// 必须在任何组件渲染之前跑一次：它是模块初始化期副作用，不是渲染期副作用。
// 放进 App.tsx 的 render body（如 initialListCache 那行旁边）会导致每次重渲染
// 都比对一遍并可能重写 localStorage，StrictMode 的双次渲染会放大这个问题。
syncCacheScope();
// 浏览器 Web UI（非 Tauri 壳）不需要 macOS 交通灯留白与自绘拖拽标题栏；
// 首帧前写 `<html data-host>`，让 CSS 在首次绘制时就选中对应分支。
applyHostDataset();

// 同一理由：首帧（以及首帧崩溃时的兜底页）就该是用户上次选的语言。`I18nProvider`
// 挂载后还会再同步一次，但那是**渲染期**；在此之前 out of React 的代码（含
// `AppCrashedScreen` 这类兜底页）读的是模块级 locale，不在这里先写就会先闪一帧
// 中文。没有缓存时按「跟随系统」解析，与偏好默认值一致。
// `setActiveLocale` 一并写模块级 locale——`applyLanguage` 只落 `<html lang>` 与缓存，
// 而 React 之外（首帧兜底页、纯函数里的 `t()`）读的是模块级 locale。
setActiveLocale(applyLanguage(readCachedLanguage() ?? "auto"));

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    {/*
      根级兜底：没有它，任何渲染期异常都会让 React 19 卸载整棵树——手机深色底上
      就是一屏黑，且没有任何恢复入口（设计 §3 R4 / PROBE-E）。它必须在
      `React.StrictMode` 之内、`<App />` 之外，才能接住 App 自身的渲染期异常。
    */}
    <ErrorBoundary
      onError={(e) => {
        // 只留证据，不改渲染：这类异常常常是预期内的失败（一次失败的 RPC）。
        console.error("app render failed", e);
      }}
      fallback={<AppCrashedScreen />}
    >
      <App />
    </ErrorBoundary>
  </React.StrictMode>,
);

// 同一类问题在异步路径上不会经过 React 的 boundary：留一条日志便于下次排查，
// 但**不**改渲染——接住它们也不会让界面变好，反而会制造误报。
window.addEventListener("unhandledrejection", (e) => {
  console.error("unhandled rejection", e.reason);
});
window.addEventListener("error", (e) => {
  console.error("window error", e.error ?? e.message);
});
