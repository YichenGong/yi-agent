import { describe, expect, it } from "vitest";
import {
  parseIncomingSessionMessage,
  shiftLinksForBody,
  shortenThreadId,
} from "./incomingSessionMessage";

const encoder = new TextEncoder();

describe("parseIncomingSessionMessage", () => {
  it("parses peer message with title and project", () => {
    const raw = "[来自会话 thread-1 | 后端 API 调整 @ backend] 请同步更新接口类型";
    const parsed = parseIncomingSessionMessage(raw);
    expect(parsed).toEqual({
      origin: {
        kind: "peer",
        threadId: "thread-1",
        title: "后端 API 调整",
        project: "backend",
      },
      body: "请同步更新接口类型",
      bodyByteOffset: encoder.encode("[来自会话 thread-1 | 后端 API 调整 @ backend] ").length,
    });
  });

  it("parses peer message with project only", () => {
    const raw = "[来自会话 thread-1 @ backend] hi";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "peer", threadId: "thread-1", project: "backend" },
      body: "hi",
      bodyByteOffset: encoder.encode("[来自会话 thread-1 @ backend] ").length,
    });
  });

  it("parses peer message with title only", () => {
    const raw = "[来自会话 thread-1 | 标题] hi";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "peer", threadId: "thread-1", title: "标题" },
      body: "hi",
      bodyByteOffset: encoder.encode("[来自会话 thread-1 | 标题] ").length,
    });
  });

  it("parses peer message with threadId only (ask_lead format)", () => {
    const raw = "[来自会话 thread-abc] 需要确认发布方案";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "peer", threadId: "thread-abc" },
      body: "需要确认发布方案",
      bodyByteOffset: encoder.encode("[来自会话 thread-abc] ").length,
    });
  });

  it("handles title containing @ and multiline body", () => {
    const raw = "[来自会话 t-2 | review @foo PR @ web-app]\n第一行\n第二行";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: {
        kind: "peer",
        threadId: "t-2",
        title: "review @foo PR",
        project: "web-app",
      },
      body: "第一行\n第二行",
      bodyByteOffset: encoder.encode("[来自会话 t-2 | review @foo PR @ web-app]\n").length,
    });
  });

  it("parses cross-environment peer header with environment prefix", () => {
    const raw = "[来自会话 prod-gpu:thread-42 | 训练任务 @ trainer] loss 降了";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: {
        kind: "peer",
        environment: "prod-gpu",
        threadId: "thread-42",
        title: "训练任务",
        project: "trainer",
      },
      body: "loss 降了",
      bodyByteOffset: encoder
        .encode("[来自会话 prod-gpu:thread-42 | 训练任务 @ trainer] ")
        .length,
    });
  });

  it("parses the local environment as an explicit environment prefix", () => {
    const raw = "[来自会话 local:thread-1] hi";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "peer", environment: "local", threadId: "thread-1" },
      body: "hi",
      bodyByteOffset: encoder.encode("[来自会话 local:thread-1] ").length,
    });
  });

  it("keeps legacy headers without an environment prefix", () => {
    const raw = "[来自会话 thread-1 | 标题 @ proj] hi";
    const parsed = parseIncomingSessionMessage(raw);
    expect(parsed).toEqual({
      origin: { kind: "peer", threadId: "thread-1", title: "标题", project: "proj" },
      body: "hi",
      bodyByteOffset: encoder.encode("[来自会话 thread-1 | 标题 @ proj] ").length,
    });
    // 同端（老格式）消息不携带 environment：键必须缺省，而不是空串。
    expect(parsed!.origin).not.toHaveProperty("environment");
  });

  it("rejects an environment prefix with an empty side of the colon", () => {
    expect(parseIncomingSessionMessage("[来自会话 :thread-1] hi")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话 local:] hi")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话 :] hi")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话 :thread-1 | 标题] hi")).toBeNull();
  });

  it("parses project lead message", () => {
    const raw = "[来自项目组长] 先跑一遍测试";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "lead" },
      body: "先跑一遍测试",
      bodyByteOffset: encoder.encode("[来自项目组长] ").length,
    });
  });

  it("returns null for ordinary user text and malformed headers", () => {
    expect(parseIncomingSessionMessage("普通消息")).toBeNull();
    expect(parseIncomingSessionMessage("前缀 [来自项目组长] 正文")).toBeNull();
    expect(parseIncomingSessionMessage("[todo] fix bug")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话] hi")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话  ] hi")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话 t1]   ")).toBeNull();
    expect(parseIncomingSessionMessage("[来自项目组长]")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话 t1 unexpected] hi")).toBeNull();
  });
});

describe("shiftLinksForBody", () => {
  it("shifts UTF-8 byte offsets and drops links inside prefix", () => {
    const prefix = "[来自会话 t1 | 标题 @ app] ";
    const offset = encoder.encode(prefix).length;
    const docStart = offset + encoder.encode("看这里").length;
    const docEnd = docStart + encoder.encode("文档").length;

    const shifted = shiftLinksForBody(
      [
        { start: 0, end: 4, url: "https://ignored.example" },
        { start: docStart, end: docEnd, url: "https://docs.example" },
      ],
      offset,
    );
    expect(shifted).toEqual([
      {
        start: encoder.encode("看这里").length,
        end: encoder.encode("看这里文档").length,
        url: "https://docs.example",
      },
    ]);
  });

  it("returns undefined when input is empty", () => {
    expect(shiftLinksForBody(undefined, 10)).toBeUndefined();
    expect(shiftLinksForBody([], 10)).toBeUndefined();
  });
});

describe("shortenThreadId", () => {
  it("keeps short ids intact and truncates long ids", () => {
    expect(shortenThreadId("thread-1")).toBe("thread-1");
    expect(shortenThreadId("0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b")).toBe("0196a1b2…");
  });
});
