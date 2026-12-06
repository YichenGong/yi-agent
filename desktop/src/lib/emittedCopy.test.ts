/**
 * 两条「发射时才求值」的文案：被移除设备的配对提示与 Superpowers 安装指令。
 *
 * 二者都在事件发生的那一刻取文案，而不是在模块加载时冻结。冻结的后果是真实
 * 的：一台已经切到英文的桌面，在凭据被服务端拒绝时仍弹出中文提示；发出去的
 * 安装指令也是旧语言。这里的用例把「按当前 locale 求值」钉住。
 */
import { afterEach, describe, expect, it } from "vitest";
import { repairRemovedText } from "./repairCopy";
import { superpowersInstallPrompt } from "./kanbanGuide";
import { setActiveLocale } from "./i18n";

afterEach(() => {
  setActiveLocale("zh-CN");
});

describe("repairRemovedText", () => {
  it("follows the active locale on each call", () => {
    setActiveLocale("zh-CN");
    const zh = repairRemovedText();
    setActiveLocale("en");
    const en = repairRemovedText();
    expect(zh).not.toBe(en);
    expect(en).toMatch(/removed from the desktop/i);
    // 再切回来必须回到中文，说明没有把第一次的结果缓存住。
    setActiveLocale("zh-CN");
    expect(repairRemovedText()).toBe(zh);
  });
});

describe("superpowersInstallPrompt", () => {
  it("follows the active locale on each call", () => {
    setActiveLocale("zh-CN");
    const zh = superpowersInstallPrompt();
    setActiveLocale("en");
    const en = superpowersInstallPrompt();
    expect(zh).not.toBe(en);
    expect(en).not.toMatch(/[\u4e00-\u9fff]/);
    setActiveLocale("zh-CN");
    expect(superpowersInstallPrompt()).toBe(zh);
  });
});
