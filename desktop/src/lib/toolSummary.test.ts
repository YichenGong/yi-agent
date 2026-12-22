import { describe, it, expect } from "vitest";
import { toolCallSummary } from "./toolSummary";

import { setActiveLocale } from "./i18n";
describe("toolCallSummary", () => {
  it("uses the command for bash and process_start", () => {
    expect(toolCallSummary("bash", { command: "git status" })).toBe("git status");
    expect(toolCallSummary("process_start", { command: "npm run dev" })).toBe("npm run dev");
  });

  it("uses the path for file tools", () => {
    expect(toolCallSummary("read", { path: "src/App.tsx" })).toBe("src/App.tsx");
    expect(toolCallSummary("write", { path: "docs/x.md" })).toBe("docs/x.md");
    expect(toolCallSummary("edit", { path: "a.rs" })).toBe("a.rs");
    expect(toolCallSummary("view_image", { path: "/tmp/a.png" })).toBe("/tmp/a.png");
  });

  it("uses the pattern for grep and glob", () => {
    expect(toolCallSummary("grep", { pattern: "rename", path: "desktop" })).toBe("rename");
    expect(toolCallSummary("glob", { pattern: "**/*.tsx" })).toBe("**/*.tsx");
  });

  it("uses the path for the Skill tool", () => {
    expect(toolCallSummary("Skill", { path: "/home/u/.yi-agent/skills/x/SKILL.md" })).toBe(
      "/home/u/.yi-agent/skills/x/SKILL.md",
    );
  });

  it("uses the query and url for web tools", () => {
    expect(toolCallSummary("web_search", { query: "rust lifetimes" })).toBe("rust lifetimes");
    expect(toolCallSummary("web_fetch", { url: "https://example.com" })).toBe(
      "https://example.com",
    );
  });

  it("summarizes ask_lead message", () => {
    expect(toolCallSummary("ask_lead", { message: "已完成接口重构" })).toBe(
      "向组长发消息：已完成接口重构",
    );
    // 没有 message 就没有可读摘要，回落到裸工具名。
    expect(toolCallSummary("ask_lead", {})).toBeNull();
  });

  it("summarizes lead orchestration tools", () => {
    expect(toolCallSummary("lead_create_thread", { title: "修复登录" })).toBe("创建会话：修复登录");
    expect(toolCallSummary("lead_create_thread", {})).toBe("创建会话");
    expect(toolCallSummary("lead_send_message", { message: "开始干活" })).toBe(
      "向会话发消息：开始干活",
    );
    expect(toolCallSummary("lead_send_message", {})).toBe("向会话发消息");
    expect(toolCallSummary("lead_close_thread", { thread_id: "abc123" })).toBe("关闭会话：abc123");
    expect(toolCallSummary("lead_close_thread", {})).toBe("关闭会话");
    expect(toolCallSummary("lead_delete_thread", { thread_id: "abc123" })).toBe("删除会话：abc123");
    expect(toolCallSummary("lead_delete_thread", {})).toBe("删除会话");
  });

  it("summarizes session messaging tools", () => {
    expect(toolCallSummary("list_sessions", {})).toBe("查看可对话会话");
    expect(toolCallSummary("list_sessions", { project: "backend" })).toBe("查看会话（backend）");
    expect(toolCallSummary("send_to_session", { thread_id: "t1", message: "开始干活" })).toBe(
      "向会话发消息：开始干活",
    );
    expect(toolCallSummary("send_to_session", {})).toBe("向会话发消息");
  });

  it("truncates session messaging summaries over 80 columns", () => {
    const long = "x".repeat(200);
    const out = toolCallSummary("send_to_session", { message: long });
    expect(out).not.toBeNull();
    expect(out!.startsWith("向会话发消息：")).toBe(true);
    expect(out!.endsWith("...")).toBe(true);
    expect(out!.length).toBeLessThanOrEqual(80);
  });

  it("truncates lead tool summaries over 80 columns", () => {
    const long = "x".repeat(200);
    const out = toolCallSummary("lead_send_message", { message: long });
    expect(out).not.toBeNull();
    expect(out!.startsWith("向会话发消息：")).toBe(true);
    expect(out!.endsWith("...")).toBe(true);
    expect(out!.length).toBeLessThanOrEqual(80);
  });

  it("returns null when the field is absent", () => {
    expect(toolCallSummary("bash", {})).toBeNull();
    expect(toolCallSummary("read", { offset: 1 })).toBeNull();
    expect(toolCallSummary("bash", { command: 42 })).toBeNull();
    expect(toolCallSummary("bash", { command: "" })).toBeNull();
    expect(toolCallSummary("bash", { command: "   " })).toBeNull();
  });

  it("returns null for unknown tools and non-object input", () => {
    expect(toolCallSummary("mystery", { command: "x" })).toBeNull();
    expect(toolCallSummary("bash", null)).toBeNull();
    expect(toolCallSummary("bash", "git status")).toBeNull();
    expect(toolCallSummary("bash", 42)).toBeNull();
    expect(toolCallSummary("bash", ["git status"])).toBeNull();
  });

  it("collapses whitespace and keeps only the first line", () => {
    expect(toolCallSummary("bash", { command: "mkdir -p a\ncd a\ntouch b" })).toBe("mkdir -p a");
    expect(toolCallSummary("bash", { command: "  ls   -la  " })).toBe("ls -la");
  });

  it("truncates to 80 columns with an ellipsis", () => {
    const long = "x".repeat(200);
    const out = toolCallSummary("bash", { command: long });
    expect(out).not.toBeNull();
    expect(out!.endsWith("...")).toBe(true);
    expect(out!.length).toBeLessThanOrEqual(80);
    const exact = "y".repeat(80);
    expect(toolCallSummary("bash", { command: exact })).toBe(exact);
  });
});

describe("toolCallSummary (en)", () => {
  it("renders English lead-tool prose while tool names and payloads stay raw", () => {
    setActiveLocale("en");
    try {
      expect(toolCallSummary("ask_lead", { message: "ship it" })).toBe("Message the lead: ship it");
      expect(toolCallSummary("lead_create_thread", { title: "Fix login" })).toBe(
        "Create session: Fix login",
      );
      expect(toolCallSummary("lead_create_thread", {})).toBe("Create session");
      expect(toolCallSummary("lead_delete_thread", { thread_id: "abc123" })).toBe(
        "Delete session: abc123",
      );
      expect(toolCallSummary("list_sessions", {})).toBe("List sessions");
      expect(toolCallSummary("list_sessions", { project: "backend" })).toBe(
        "List sessions (backend)",
      );
      expect(toolCallSummary("send_to_session", { message: "ship it" })).toBe(
        "Message session: ship it",
      );
      expect(toolCallSummary("send_to_session", {})).toBe("Message session");
      // 普通工具仍只回命令/路径原文，不翻译。
      expect(toolCallSummary("bash", { command: "git status" })).toBe("git status");
    } finally {
      setActiveLocale("zh-CN");
    }
  });
});

