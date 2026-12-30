# 首轮会话自动重命名超时放宽设计

## 1. 背景与问题

在关闭 CES Demo 开关（`ces_demo_enabled: false`）且使用云端模型（如 `HORIZON-GM-Neon`）的日常交互中，大量新会话在首轮交互后未能完成 LLM 自动重命名，而是长期停留在「前 30 字符截断」的兜底标题。

### 实测证据

- 对 `HORIZON-GM-Neon`（`/v1/responses`）发起 3 次与 `yi-agent-core::title::generate_title` 完全等价的标题生成请求（`max_output_tokens: 512`、不带 `reasoning`、无工具）：
  - 第 1 次：`HTTP 200`，首包 `2.74s`，**总耗时 `6.44s`**，返回 `'对话时间线磁力条点击Bug'`
  - 第 2 次：`HTTP 200`，首包 `2.84s`，**总耗时 `3.59s`**，返回 `'对话时间线磁力条点击Bug'`
  - 第 3 次：`HTTP 200`，首包 `3.42s`，**总耗时 `5.81s`**，返回 `'对话时间线磁力条点击Bug'`
- 模型本身返回正常（`reasoning_tokens: 0`，标题内容准确），但云端网关加模型生成的端到端耗时经常超过 5 秒；真实会话首轮 prompt 更长且与主 turn 并发时更容易超过 5 秒。

### 根因

`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs:163` 将后台标题生成超时硬编码为 5 秒：

```rust
pub(crate) const TITLE_TIMEOUT: Duration = Duration::from_secs(5);
```

`yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs:38-42, 80-82` 用 `TITLE_TIMEOUT` 包裹 `yi_agent_core::title::generate_title`，超时后仅记一条 `tracing::info!` 并静默保留兜底标题。

该 5 秒上限源自早期同步收尾设计；当前 `generate_title_for_first_input` 已通过独立 `tokio::spawn` 后台异步执行，完全不阻塞主 turn 与用户首字输出，继续保留 5 秒硬上限无任何收益，反而会导致云端模型正常请求频繁被掐断。

## 2. 设计方案

### 2.1 放宽 `TITLE_TIMEOUT` 至 30 秒

- 将 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs` 中的 `TITLE_TIMEOUT` 从 `Duration::from_secs(5)` 调整为 `Duration::from_secs(30)`。
- 30 秒足以覆盖常规云端模型、较长首轮输入及网关轻度抖动的标题生成耗时，同时仍能兜住异常挂死连接，避免后台 task 无限期驻留。
- 同步更新 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` 中提及 `TITLE_TIMEOUT（5 秒）` 的过时注释。

### 2.2 可测试的超时边界辅助入口

- 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs` 中抽出包内私有辅助函数 `generate_title_for_first_input_with_timeout(..., timeout: Duration)`，`generate_title_for_first_input` 固定委托并传入 `TITLE_TIMEOUT`。
- 不改变任何外部调用签名、协议通知（`thread/titleChanged`）、CAS 规则（`set_title_if_unchanged`）或 CES Demo 延迟触发行为。

## 3. 非目标

- 不引入新的用户配置项、环境变量或实验开关（保持零配置默认可用）。
- 不修改 `yi-agent-core::title::generate_title` 的提示词、`TITLE_MAX_TOKENS` 或 `disable_thinking` 策略。
- 不改变 CES Demo 开启时的延迟触发时机（仍在主 turn 正常完成并落盘后再发起）。
- 不改变超时/失败后的静默回退策略（标题生成仍不得阻塞或报错中断主 turn）。

## 4. 验收标准

1. `TITLE_TIMEOUT` 等于 `Duration::from_secs(30)`，且 `turn_driver.rs` 中不再残留「5 秒」过时注释。
2. 新增快速确定性单测（不依赖 `tokio/test-util`，不真实等待 30 秒）：
   - 常量断言：`TITLE_TIMEOUT == Duration::from_secs(30)`；
   - 超时内完成（模拟慢响应 < timeout）：成功写入 LLM 标题并广播 `thread/titleChanged`；
   - 超过 timeout：静默保留兜底标题且不广播 `thread/titleChanged`。
3. 现有 `yi-agent-app-server` 全部 `title` 测试与 `just ci-fast` / `just ci` 全绿。
