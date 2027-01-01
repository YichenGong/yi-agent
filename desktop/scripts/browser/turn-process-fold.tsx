import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { AgentMessage } from "../../src/components/MarkdownText";
import { TurnProcessFold } from "../../src/components/TurnProcessFold";
import { ToolCallCard } from "../../src/components/ToolCallCard";
import { I18nProvider } from "../../src/lib/i18n";
import "../../src/index.css";

const NOW = Date.now();

function Fixture() {
  const [collapsedTurnExpanded, setCollapsedTurnExpanded] = useState(false);
  const [expandedTurnExpanded, setExpandedTurnExpanded] = useState(true);
  const [activeTurnExpanded, setActiveTurnExpanded] = useState(true);

  // Durable regression check for the expanded-card overflow bug: `ToolCallCard` opens
  // on click only (`useState(false)` internally, no prop to open it), so a plain
  // `npm run shot -- --page turn-process-fold` capture would only ever show the
  // collapsed one-line header. Click the long-content card open once on mount so every
  // screenshot shows its expanded Input/Result blocks (long spaced command + long
  // unbreakable `segment_` token + oversized output).
  useEffect(() => {
    const fold = document.querySelector('[data-turn-process-fold="turn-expanded"]');
    // `TurnProcessFold`'s own toggles carry no `aria-controls`, so this uniquely
    // selects the `ToolCallCard` header button.
    const toggle = fold?.querySelector<HTMLButtonElement>("button[aria-controls]");
    if (toggle?.getAttribute("aria-expanded") === "false") toggle.click();
  }, []);

  return (
    <I18nProvider language="zh-CN">
      <div className="min-h-screen bg-surface px-4 py-6 text-fg">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-4">
          <section className="flex flex-col">
            <div className="my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white">
              帮我定位一下折叠条的样式定义
            </div>
            <TurnProcessFold
              groupKey="turn-collapsed"
              isActive={false}
              expanded={collapsedTurnExpanded}
              onToggle={() => setCollapsedTurnExpanded((v) => !v)}
              timing={{ turnId: "t1", startedAt: NOW - 66_000, durationMs: 66_000 }}
              stepCount={4}
              toolCallCount={2}
            >
              <AgentMessage text="已查阅相关配置文件并定位到目标组件。" />
            </TurnProcessFold>
            <AgentMessage text="这是一个紧跟在折叠行下方的正文段落，用来直观核对字号、左对齐与视觉层次是否协调。" />
          </section>

          <section className="flex flex-col">
            <div className="my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white">
              展开态和下方正文的层次也一起检查一下
            </div>
            <TurnProcessFold
              groupKey="turn-expanded"
              isActive={false}
              expanded={expandedTurnExpanded}
              onToggle={() => setExpandedTurnExpanded((v) => !v)}
              timing={{ turnId: "t2", startedAt: NOW - 154_000, durationMs: 154_000 }}
              stepCount={6}
              toolCallCount={3}
            >
              <AgentMessage text="我会先查一下组件和主题 token 定义，再对比正文排版和 hover 交互。" />
              <div className="my-1 text-sm text-fg-faint">已读取 desktop/src/index.css</div>
              <ToolCallCard
                item={{
                  type: "toolCall",
                  id: "tc-fixture-long",
                  call_id: "c-fixture-long",
                  name: "bash",
                  status: "completed",
                  input: {
                    command:
                      "curl -sS https://example.com/api/v1/very/long/unbreakable/endpoint/" +
                      "segment_".repeat(30) +
                      " --header 'Authorization: Bearer " +
                      "tok".repeat(40) +
                      "'",
                  },
                  result:
                    "LONG_OUTPUT_" + "0123456789abcdef".repeat(25) + "\n" + "line\n".repeat(40),
                }}
              />
            </TurnProcessFold>
            <AgentMessage text="展开状态下保留左侧细竖线与底部无框收起按钮，确保长执行过程易于收起且与最终答复边界清晰。" />
          </section>

          <section className="flex flex-col">
            <div className="my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white">
              跑一下完整测试并确认桌面端渲染效果
            </div>
            <TurnProcessFold
              groupKey="turn-active"
              isActive={true}
              expanded={activeTurnExpanded}
              onToggle={() => setActiveTurnExpanded((v) => !v)}
              timing={{ turnId: "t3", startedAt: NOW - 12_000 }}
              stepCount={2}
              toolCallCount={1}
            >
              <AgentMessage text="正在运行单元测试并检查桌面端渲染效果。" />
            </TurnProcessFold>
          </section>
        </div>
      </div>
    </I18nProvider>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
