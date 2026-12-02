# THINK 阶段空闲超时默认值调整为 300s Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `AgentConfig::default().think_idle_timeout` 从 60s 提高到 300s，与 HTTP 层 `read_timeout` 对齐，避免上游网关整块缓冲大 `tool_call` 参数时误报 `Provider stalled`。

**Architecture:** 只调整 `yi-agent-core` 中 `AgentConfig::default()` 的默认空闲阈值并补充回归测试，同时同步更新 `docs/project-management/` 中记录该默认值的两处模块文档。不修改重试机制、HTTP 层超时、SSE 解析或 UI 文案。

**Tech Stack:** Rust (`yi-agent-core`), `cargo test` / `cargo nextest`, `just ci`.

## Global Constraints

- 必须严格在 worktree 新分支上修改，禁止直接在 `main` 分支修改代码。
- 提交前必须在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 并确认全绿。
- commit message 使用 conventional commits 风格，首行 <= 72 字符，不包含 `Co-Authored-By: Claude ...`。
- 不改动 `think_idle_timeout` 字段类型（保持 `Option<std::time::Duration>`）、重试次数、退避策略及 UI 文案。
- 同步更新 `docs/project-management/yi-agent-core.md` 与 `docs/project-management/yi-agent-llm.md`，并在同一提交内交付。

---

### Task 1: 将 `AgentConfig::default().think_idle_timeout` 调整为 300s 并补充测试与文档

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:227-234`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:6328-6345`
- Modify: `docs/project-management/yi-agent-core.md:45`
- Modify: `docs/project-management/yi-agent-llm.md:25`

**Interfaces:**
- Consumes: `AgentConfig::default()` (`yi-agent-rs/crates/yi-agent-core/src/agent.rs:217`)
- Produces: `AgentConfig::default().think_idle_timeout == Some(std::time::Duration::from_secs(300))`

- [ ] **Step 1: Write the failing test**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 中 `agent_think_stream_stall_emits_terminal_within_timeout` 测试函数正上方新增单元测试：

```rust
    #[test]
    fn default_think_idle_timeout_matches_300s_http_read_timeout() {
        assert_eq!(
            AgentConfig::default().think_idle_timeout,
            Some(std::time::Duration::from_secs(300)),
        );
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-core --lib agent::tests::default_think_idle_timeout_matches_300s_http_read_timeout -- --exact
```

Expected: FAIL，报错类似：
```text
assertion `left == right` failed
  left: Some(60s)
 right: Some(300s)
```

- [ ] **Step 3: Update `AgentConfig::default()` and comments**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs:227-231` 修改默认值和注释：

```rust
            // Default idle timeout: 300s between provider events. Matches the
            // HTTP layer's 300s read_timeout: some providers/gateways buffer an
            // entire tool_call argument payload (e.g. writing a large file)
            // before flushing it as a single SSE frame, during which no deltas
            // arrive for over a minute. Still bounded so a genuinely dead
            // connection resolves instead of hanging forever.
            think_idle_timeout: Some(std::time::Duration::from_secs(300)),
```

同时更新 `agent_think_stream_stall_emits_terminal_within_timeout` 中的注释，将 `waiting for the 60s default` 改为 `waiting for the 300s default`。

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-core --lib agent::tests::default_think_idle_timeout_matches_300s_http_read_timeout -- --exact && cargo test -p yi-agent-core --lib agent::tests::agent_think_stream_stall_emits_terminal_within_timeout -- --exact
```

Expected: 2 passed, 0 failed.

- [ ] **Step 5: Update project management docs**

1. 在 `docs/project-management/yi-agent-core.md` 的 `THINK 阶段空闲停滞退避重试` 条目中，补充 `AgentConfig.think_idle_timeout` 默认 300s 说明及新测试命令 `cargo test -p yi-agent-core --lib agent::tests::default_think_idle_timeout_matches_300s_http_read_timeout`（总条目数不变，仍为已完成的既有条目，无需改 `docs/project-management/README.md` 计数）。
2. 在 `docs/project-management/yi-agent-llm.md` 的「超时语义改为『无输出才计时』」条目中，将 `think_idle_timeout(60s)` 更新为 `think_idle_timeout(300s)`。

- [ ] **Step 6: Format and run full CI verification**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```

Expected: exit 0，所有门禁通过。

- [ ] **Step 7: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs docs/project-management/yi-agent-core.md docs/project-management/yi-agent-llm.md
git commit -m "fix(core): raise default think_idle_timeout from 60s to 300s"
```
