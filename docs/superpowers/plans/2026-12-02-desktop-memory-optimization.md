# 桌面端内存占用治理实现计划（项 1 / 项 2 / 项 3）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 降低 `desktop/` WKWebView 常驻内存：通过非当前会话正文 LRU 回收（项 1）、收紧转录 DOM 挂载窗口（项 2）、消除 `.rolling-strip` 静态 GPU 合成层并收紧图片 Blob URL 缓存上限（项 3），在不破坏现有滚动/缓存/后台流式体验的前提下控制内存上限。

**Architecture:**
- **项 1**：在 `desktop/src/lib/session.ts` 新增 `Session.evictTranscript()`；新建纯逻辑模块 `desktop/src/lib/transcriptEviction.ts` 管理 LRU 队列与淘汰筛选（上限 `MAX_RESIDENT_TRANSCRIPTS = 6`，豁免当前/运行中/待审批/压缩中/回放中/远端订阅窗口内会话）；在 `desktop/src/App.tsx` 的 `selectThread` 及连接重置路径接入淘汰，被淘汰会话只清正文并重置分页/移出 `warm`，保留草稿/未读/状态等元数据，切回时透明冷开恢复。
- **项 2**：将 `desktop/src/lib/transcriptWindow.ts` 中 `DEFAULT_LIMITS` 的 `pageSize` 从 `200` 调整为 `100`、`maxMounted` 从 `400` 调整为 `160`（保持 `initialSize: 60` 与 `buffer: 20`），同步更新依赖旧常量的测试并跑通浏览器窗口检查脚本。
- **项 3**：移除 `desktop/src/index.css` 中 `.rolling-strip` 的常驻 `will-change: transform`，改为在 `desktop/src/components/RollingNumber.tsx` 按 `state.ms > 0 ? "transform" : "auto"` 动态设置；将 `desktop/src/lib/useImageData.ts` 的 `IMAGE_CACHE_LIMIT` 从 `60` 降为 `24`。

**Tech Stack:** TypeScript, React 19, Vite, Vitest (`@testing-library/react`, `jsdom`), Tailwind CSS, Headless Chrome browser check scripts (`desktop/scripts/browser/transcript-window-check.mjs`).

**Spec:** `docs/superpowers/specs/2026-12-02-desktop-memory-optimization-design.md`

---

### Task 1: `Session.evictTranscript()`（TDD）

**Files:**
- Modify: `desktop/src/lib/session.ts`
- Test: `desktop/src/lib/session.test.ts`

- [ ] **Step 1: 读 `desktop/src/lib/session.ts` 中 `reset()` 与字段声明**

确认 `Session` 类的所有字段（特别是 `items`、`textVersion`、`structuralVersion`、`openReasoning`、`lastServerItemId`、`contentEpoch`、`epochInvalidated`、`replayIds`、`replayOrder`、`replaySeen`、`turnActive`、`usage`、`usageTotals`、`subagentTotals`、`lastStatus`、`lastError`）。

- [ ] **Step 2: 在 `desktop/src/lib/session.test.ts` 写失败单测**

新增 `describe("evictTranscript", ...)`，覆盖：
1. 有消息、thinking、lastServerItemId、contentEpoch 的会话调用 `evictTranscript()` 返回 `true`：
   - `items` 变为空数组、`lastServerItemId === null`、`contentEpoch === null`、`textVersion === 0`、`structuralVersion` 严格递增。
   - `usage`、`usageTotals`、`subagentTotals`、`lastError`、`turnActive` 保持不变。
2. 已经是空的会话再次调用 `evictTranscript()` 返回 `false`，且不无故递增 `structuralVersion`。
3. 淘汰后再调用 `apply` / `upsertItems` 能正常接收新消息（无残留 `openReasoning` 或 `replayIds` 干扰）。

- [ ] **Step 3: 跑单测确认失败**

Run: `cd desktop && npx vitest run src/lib/session.test.ts`
Expected: FAIL (`evictTranscript is not a function`)

- [ ] **Step 4: 在 `desktop/src/lib/session.ts` 实现 `evictTranscript()`**

```ts
  /**
   * 仅清空内存中的转录正文与回放/分页锚点，保留会话级状态与用量元数据。
   * 用于后台空闲会话的 LRU 内存回收；下次切回时通过缓存预填 + resume/readItems 恢复。
   * 返回 `true` 表示确实释放了正文，`false` 表示本来就是空的。
   */
  evictTranscript(): boolean {
    if (
      this.items.length === 0 &&
      this.openReasoning === null &&
      this.lastServerItemId === null &&
      this.replayIds === null
    ) {
      return false;
    }
    this.items = [];
    this.textVersion = 0;
    this.structuralVersion += 1;
    this.openReasoning = null;
    this.lastServerItemId = null;
    this.contentEpoch = null;
    this.epochInvalidated = false;
    this.replayIds = null;
    this.replayOrder = null;
    this.replaySeen = null;
    return true;
  }
```

- [ ] **Step 5: 跑单测确认通过并提交**

Run: `cd desktop && npx vitest run src/lib/session.test.ts`
Expected: PASS

```bash
git add desktop/src/lib/session.ts desktop/src/lib/session.test.ts
git commit -m "feat(desktop): add Session.evictTranscript for memory reclamation"
```

---

### Task 2: 纯逻辑 LRU 淘汰器 `transcriptEviction.ts`（TDD）

**Files:**
- Create: `desktop/src/lib/transcriptEviction.ts`
- Create: `desktop/src/lib/transcriptEviction.test.ts`

- [ ] **Step 1: 写 `desktop/src/lib/transcriptEviction.test.ts` 失败测试**

设计纯函数 / 轻量类 `TranscriptResidencyTracker`：
- 导出常量 `MAX_RESIDENT_TRANSCRIPTS = 6`。
- 方法：
  - `touch(id: string): void` — 记为最近访问（移到队尾）。
  - `forget(id: string): void` — 删除记录（会话删除或已被淘汰时）。
  - `clear(): void` — 重置（切槽位/重连重置时）。
  - `selectEvictions(args: { residentIds: Iterable<string>; protectedIds: ReadonlySet<string>; maxResident?: number }): string[]` — 返回应被淘汰的 id 列表（从最旧到最新）。

测试用例必须覆盖：
1. `residentIds` 总数 <= `maxResident` 时返回空数组。
2. 超过上限时按 LRU 顺序淘汰最旧的未受保护会话，直到 `residentIds.size - evicted.length <= maxResident`。
3. 重新 `touch` 某个旧会话后，它不再是最先被淘汰的对象。
4. `protectedIds` 中的会话即使最旧也绝不返回；若受保护会话本身就超过 `maxResident`，只淘汰非受保护的，不会把受保护的塞进返回列表。
5. 未被 `touch` 过但出现在 `residentIds` 中（例如后台推送或预取加载）的非受保护会话视作最旧，优先被淘汰。
6. `forget(id)` 与 `clear()` 后状态正确清理。

- [ ] **Step 2: 跑单测确认失败**

Run: `cd desktop && npx vitest run src/lib/transcriptEviction.test.ts`
Expected: FAIL (module not found)

- [ ] **Step 3: 实现 `desktop/src/lib/transcriptEviction.ts`**

保持零 React、零 DOM 依赖。用 `Map<string, number>`（单调递增序号）或 `Set<string>`（利用 JS `Set` 插入顺序：delete + add 移到队尾）实现 O(1) `touch` 与确定性排序。

- [ ] **Step 4: 跑单测确认通过并提交**

Run: `cd desktop && npx vitest run src/lib/transcriptEviction.test.ts`
Expected: PASS

```bash
git add desktop/src/lib/transcriptEviction.ts desktop/src/lib/transcriptEviction.test.ts
git commit -m "feat(desktop): add LRU residency tracker for transcript eviction"
```

---

### Task 3: 在 `App.tsx` 接入非当前会话正文 LRU 回收（TDD）

**Files:**
- Modify: `desktop/src/lib/threadStore.ts`（如需提供只读遍历 `entries()` 或 `ids()`，先检查是否已有 `ids()`）
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/App.test.tsx`

- [ ] **Step 1: 检查 `ThreadStore` 现有遍历方法与 `App.tsx` 关键位置**

在 `desktop/src/lib/threadStore.ts` 确认是否已有 `ids()` 或 `allViews()`；在 `desktop/src/App.tsx` 核对：
- `selectThread`（约 1757-1820 行）
- `deleteThread` / `action === "drop"`（约 1857、2950 行）
- `store.reset()` 重置路径（约 4467 行）

- [ ] **Step 2: 在 `desktop/src/App.test.tsx` 写集成测试（先红后绿）**

新增测试用例（参考现有 `App.test.tsx` 的 mock 风格）：
1. **超限淘汰空闲旧会话并保留元数据**：
   - 准备 `MAX_RESIDENT_TRANSCRIPTS + 2` 个会话，依次切换并让服务端回放消息；给最早打开的会话 `t1` 写入输入框草稿（draft）。
   - 切换到第 7、8 个会话后，断言最旧的空闲会话 `t1` 已被移出内存正文（再次切回 `t1` 时会重新触发 `thread/resume`，且 `t1` 的 draft 仍完好保留）。
2. **后台运行中会话豁免淘汰**：
   - 会话 `t1` 状态为 `running`（或 `awaiting_approval`），连续切换超过 `MAX_RESIDENT_TRANSCRIPTS` 个其他空闲会话后，再切回 `t1` 不触发破坏性重放，且 `t1` 原有消息仍在。

- [ ] **Step 3: 跑新增集成测试确认失败**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "<新测试名>"`
Expected: FAIL

- [ ] **Step 4: 在 `desktop/src/App.tsx` 接入 `TranscriptResidencyTracker`**

1. 添加 `const residencyRef = useRef(new TranscriptResidencyTracker());`
2. 新增辅助函数 `evictIdleTranscripts(keepIds: string[])`：
   - 收集 `residentIds`：遍历 `store`，所有 `v.session.items.length > 0` 的 `threadId`。
   - 收集 `protectedIds`：
     - `keepIds`（含当前 `id` 与刚切走的 `prevId`，确保刚切走的会话有足够时间完成 `flushContent`）
     - `store.currentId`
     - 所有 `v.status === "running" || v.status === "awaiting_approval" || v.session.turnActive || v.compacting`
     - `inFlightResume.current` 中的所有 id
     - 若 `isRemoteClient()`，`subWindow.current.current()` 中的所有 id
   - 调用 `residencyRef.current.selectEvictions({ residentIds, protectedIds })`。
   - 对每个 `victimId`：
     - `const v = store.peek(victimId);`
     - `if (!v) continue;`
     - `v.session.evictTranscript();`
     - `store.resetPagination(victimId);`
     - `warm.current.delete(victimId);`
     - `toppedUp.current.delete(victimId);`
     - `residencyRef.current.forget(victimId);`
3. 在 `selectThread(id)` 中：
   - `residencyRef.current.touch(id);`
   - 在 `if (prevId && prevId !== id) void flushContent(prevId);` 之后调用 `evictIdleTranscripts(prevId ? [id, prevId] : [id]);`。
4. 在删除会话（`store.drop(id)` 处）调用 `residencyRef.current.forget(id)`；在 `store.reset()` 处调用 `residencyRef.current.clear()`。

- [ ] **Step 5: 跑 `App.test.tsx` 与全量单测确认通过并提交**

Run: `cd desktop && npx vitest run src/App.test.tsx`
Expected: PASS

```bash
git add desktop/src/lib/threadStore.ts desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): evict idle non-active thread transcripts via LRU"
```

---

### Task 4: 收紧 `DEFAULT_LIMITS` DOM 挂载窗口（项 2）

**Files:**
- Modify: `desktop/src/lib/transcriptWindow.ts`
- Modify: `desktop/src/lib/transcriptWindow.test.ts`
- Modify: `desktop/src/App.test.tsx`（如有依赖 `DEFAULT_LIMITS.pageSize === 200` 的断言）

- [ ] **Step 1: 修改 `desktop/src/lib/transcriptWindow.ts` 的 `DEFAULT_LIMITS`**

```ts
export const DEFAULT_LIMITS: WindowLimits = {
  initialSize: 60,
  pageSize: 100,
  maxMounted: 160,
  buffer: 20,
  // 默认按 40px 一条估；组件层会用真实中位数重算后覆盖。
  bufferPx: 20 * 40,
};
```

更新第 82 行注释以说明当前已确认的参数取值。

- [ ] **Step 2: 运行测试找出依赖旧字面量（200 / 399 / 400）的断言**

Run: `cd desktop && npx vitest run src/lib/transcriptWindow.test.ts src/hooks/useTranscriptWindow.test.ts src/components/ChatView.test.tsx src/App.test.tsx`

- [ ] **Step 3: 同步更新受影响的测试断言**

核对每一处失败：
- `desktop/src/lib/transcriptWindow.test.ts`：把基于旧 `DEFAULT_LIMITS`（200 / 399 / 400）的断言更新为基于新值（100 / 159 / 160）或直接引用 `DEFAULT_LIMITS.pageSize` / `DEFAULT_LIMITS.maxMounted - 1`，确保所有不变量测试（含 D01 `maxMounted - 1` 留名额给 `LiveTail`、双向裁剪、周期预算）语义保持严格一致。
- `desktop/src/App.test.tsx`：如第 9058 行附近测试断言桌面分页为 `DEFAULT_LIMITS.pageSize`，同步更新注释与期望值（100 而非 200，同时仍严格区别于远端的 20）。

- [ ] **Step 4: 跑单测与真实浏览器窗口验收脚本**

Run: `cd desktop && npx vitest run src/lib/transcriptWindow.test.ts src/hooks/useTranscriptWindow.test.ts src/components/ChatView.test.tsx && npm run test:browser:transcript-window`
Expected: 全部 PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/transcriptWindow.ts desktop/src/lib/transcriptWindow.test.ts desktop/src/App.test.tsx
git commit -m "perf(desktop): tighten transcript window limits to 100 pageSize and 160 maxMounted"
```

---

### Task 5: `.rolling-strip` 动态 `will-change` 与收紧 `IMAGE_CACHE_LIMIT`（项 3）

**Files:**
- Modify: `desktop/src/index.css`
- Modify: `desktop/src/components/RollingNumber.tsx`
- Test: `desktop/src/components/RollingNumber.test.tsx`
- Modify: `desktop/src/lib/useImageData.ts`
- Test: `desktop/src/lib/useImageData.test.ts`

- [ ] **Step 1: 在 `desktop/src/components/RollingNumber.test.tsx` 添加失败单测**

新增测试：
1. 初始挂载时，所有 `.rolling-strip` 的 `style.willChange` 为 `"auto"`。
2. `value` 变化触发滚动时，发生变化的位 `style.willChange === "transform"`，未变化的位仍为 `"auto"`。
3. 触发 `fireEvent.transitionEnd(strip)`（`settle`）后，该位的 `style.willChange` 恢复为 `"auto"`。

- [ ] **Step 2: 跑单测确认失败**

Run: `cd desktop && npx vitest run src/components/RollingNumber.test.tsx`
Expected: FAIL

- [ ] **Step 3: 改造 `index.css` 与 `RollingNumber.tsx`**

1. 在 `desktop/src/index.css` 的 `.rolling-strip` 中删除 `will-change: transform;`。
2. 在 `desktop/src/components/RollingNumber.tsx` 的 `.rolling-strip` 内联 `style` 增加：
   ```ts
   willChange: state.ms > 0 ? "transform" : "auto",
   ```

- [ ] **Step 4: 调整 `IMAGE_CACHE_LIMIT` 为 `24`**

在 `desktop/src/lib/useImageData.ts`：
- 将 `export const IMAGE_CACHE_LIMIT = 60;` 改为 `export const IMAGE_CACHE_LIMIT = 24;`，同步更新上方注释。
- 检查 `desktop/src/lib/useImageData.test.ts` 是否通过（若有硬编码 60 的断言一并更新为引用 `IMAGE_CACHE_LIMIT`）。

- [ ] **Step 5: 跑两份单测确认通过并提交**

Run: `cd desktop && npx vitest run src/components/RollingNumber.test.tsx src/lib/useImageData.test.ts`
Expected: PASS

```bash
git add desktop/src/index.css desktop/src/components/RollingNumber.tsx desktop/src/components/RollingNumber.test.tsx desktop/src/lib/useImageData.ts desktop/src/lib/useImageData.test.ts
git commit -m "perf(desktop): scope rolling-strip will-change to transitions and lower image cache limit"
```

---

### Task 6: 全量验证与视觉回归抽检

**Files:**
- 无代码改动（如发现回归则按对应 Task 修复）

- [ ] **Step 1: 跑 `desktop/` 全量单测与构建**

Run: `cd desktop && npm test && npm run build`
Expected: 全部单测通过，`tsc && vite build` 零错误。

- [ ] **Step 2: 跑浏览器真实渲染验收**

Run: `cd desktop && npm run test:browser:transcript-window && npm run test:browser:session-view && npm run test:browser:stream-live`
Expected: 全部 PASS。

- [ ] **Step 3: 如需视觉确认，截图抽检 `session-view`**

Run: `cd desktop && npm run shot -- --page session-view --viewport 800x900`
用 `view_image` 确认状态栏数字与会话渲染正常、无错位。
