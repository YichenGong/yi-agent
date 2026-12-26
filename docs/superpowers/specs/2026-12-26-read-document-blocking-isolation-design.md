# `read_document` 异步阻塞隔离、超时保护与 `act_phase` Span 修复设计文档

- **日期**：2026-12-26
- **状态**：已确认，待实现

---

## 1. 背景与问题

在排查线上 `read_document` 读取附件 PDF 卡住的问题时（直接原因为桌面端覆盖安装后旧进程未重启，仍在运行早于 `035b33fa` 的二进制），我们对当前主干的 `read_document` 与 `act_phase` 进行了全链路代码审查，发现两个真实存在的架构隐患：

1. **`read_document` 在 Tokio async worker 上同步执行磁盘 IO 与 CPU 密集型文档解析，且无超时保护**
   - 位置：`yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs:464-566`
   - `ReadDocumentTool::extract()` 虽然声明为 `async fn`，但函数体内没有任何 `.await` 点：文件元数据读取（`std::fs::metadata`）、全量字节读入（`read_bounded`）、PDF 解析（`lopdf::Document::load_mem`、`single_page_pdf`、`pdf_extract::extract_text_from_mem`、`repair_cjk`）、DOCX/HTML/电子表格解析全部在 Tokio async worker 线程上同步执行。
   - 后果：
     - 当文档较大或触发第三方解析库（`lopdf` / `pdf-extract` / `calamine` / `zip`）慢路径时，会直接长时间占死共享 `app-server` 的 Tokio async worker 线程，连带卡顿同一进程内的其他会话与事件泵；
     - `act_phase` 外层的 `tokio::select!`（监听用户点击停止的 `call_token.cancelled()` 或整轮取消 `cancel_token.cancelled()`）在同步解析未返回前完全拿不到调度权，**用户无法中断正在执行的 `read_document` 调用**；
     - 缺少解析超时上限，遇到异常慢文档时回合只能无限等待。

2. **`act_phase` 跨 `.await` 持有同步 `tracing::Span::enter()` guard**
   - 位置：`yi-agent-rs/crates/yi-agent-core/src/agent.rs:2546-2670`
   - 外层已经通过 `.instrument(info_span!("tool", name = %name, id = %id))` 正确挂载了异步 span；
   - 但内层 `async move` 块第 2547-2548 行又额外创建了 `let tool_span = info_span!("tool_call", tool = %name, id = %id); let _enter = tool_span.enter();`，并跨多个 `.await` 点一直持有到 future 结束。
   - 在 Tokio 多线程调度器下，跨 `.await` 持有同步 `Entered` guard 属于 `tracing` 官方明确禁止的反模式，会导致同一工作线程上其他任务的 span 栈错乱、日志 span 污染与冗余嵌套。

---

## 2. 目标与非目标

### 目标

1. 将 `ReadDocumentTool::extract()` 的同步文件读取与文档解析完整迁入 `tokio::task::spawn_blocking`，确保不阻塞 Tokio async worker，且在 `act_phase` 中可被 `call_token.cancelled()` / `cancel_token.cancelled()` 立即打断等待。
2. 为 `read_document` 文档解析增加默认 **60 秒（1 分钟）** 超时保护，支持环境变量 `YI_AGENT_READ_DOCUMENT_TIMEOUT_SECS` 覆盖，超时返回显式 `ToolsError::DocumentTimeout { seconds }` 并转为 `ToolResult::error(...)` 反馈给模型。
3. 妥善处理 `spawn_blocking` 的 `JoinError`（例如阻塞线程 panic 或被取消），转为 `ToolsError::DocumentParse`，绝不击穿调用方。
4. 移除 `yi-agent-core` `act_phase` 中跨 `.await` 持有的同步 `tool_span.enter()`，统一由外层 `.instrument(info_span!("tool", name = %name, id = %id))` 负责异步 span 追踪。

### 非目标

- 不引入外部子进程隔离或进程池（YAGNI；不新增 crate 依赖）。
- 不修改 `pdf-extract` / `lopdf` / `calamine` / `zip` 的解析算法或依赖版本。
- 不修改 `read_document` 的工具 schema、参数名、输出格式与正常成功路径的返回文本。
- 不改动 `single_page_pdf` 既有修复及 `catch_pdf_extract_panic`（继续保留双层防御）。

---

## 3. 详细设计

### 3.1 `yi-agent-tools`：错误类型扩展

位置：`yi-agent-rs/crates/yi-agent-tools/src/error.rs`

在 `ToolsError` 新增变体：

```rust
#[error("document parse timed out after {seconds}s")]
DocumentTimeout { seconds: u64 },
```

经既有的 `impl From<ToolsError> for ToolResult` 自动转为 `ToolResult::error("document parse timed out after 60s")`，供模型感知并缩小读取范围（例如指定 `pages` / `rows`）。

### 3.2 `yi-agent-tools`：`ReadDocumentTool` 阻塞隔离与超时控制

位置：`yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs`

1. **超时常量与解析规则**：
   - 新增常量：
     ```rust
     /// 单次文档读取与解析的默认超时（秒）。
     const DEFAULT_EXTRACT_TIMEOUT_SECS: u64 = 60;
     const TIMEOUT_SECS_ENV: &str = "YI_AGENT_READ_DOCUMENT_TIMEOUT_SECS";
     ```
   - 新增解析函数 `resolve_extract_timeout() -> std::time::Duration`：
     - 读取 `YI_AGENT_READ_DOCUMENT_TIMEOUT_SECS`，`trim().parse::<u64>().ok().filter(|n| *n > 0)`，有效则返回 `Duration::from_secs(n)`；未设置、非法或为 `0` 时回退 `Duration::from_secs(DEFAULT_EXTRACT_TIMEOUT_SECS)`（与 `resolve_max_chars()` 口径完全一致）。
   - `ReadDocumentTool` 结构体增加字段 `timeout: std::time::Duration`：
     - `ReadDocumentTool::new(ctx)` 中初始化为 `resolve_extract_timeout()`；
     - 新增 `pub fn with_timeout(mut self, timeout: std::time::Duration) -> Self`（供测试或调用方覆盖超时，不需要依赖全局环境变量）。

2. **抽离纯同步提取核心**：
   - 将现有 `ReadDocumentTool::extract` 的同步主体抽为独立函数：
     ```rust
     fn extract_sync(
         path: &Path,
         pages: Option<(u32, u32)>,
         sheet: Option<&str>,
         rows: Option<(u32, u32)>,
         max_chars: usize,
     ) -> Result<String, ToolsError>
     ```
   - 内部逻辑与当前完全一致：`std::fs::metadata` 大小预检 → 扩展名提取 → `read_bounded` → `read_document_body`（包含 `extract_pdf` 的 `catch_pdf_extract_panic`、DOCX、HTML、电子表格与 UTF-8 文本处理）。

3. **封装可测的 `run_blocking_with_timeout` 调度原语**：
   - 新增内部辅助函数：
     ```rust
     async fn run_blocking_with_timeout<F>(
         timeout: std::time::Duration,
         work: F,
     ) -> Result<String, ToolsError>
     where
         F: FnOnce() -> Result<String, ToolsError> + Send + 'static,
     {
         let handle = tokio::task::spawn_blocking(work);
         match tokio::time::timeout(timeout, handle).await {
             Ok(Ok(res)) => res,
             Ok(Err(join_err)) => Err(ToolsError::DocumentParse(format!(
                 "document parse task failed: {join_err}"
             ))),
             Err(_elapsed) => Err(ToolsError::DocumentTimeout {
                 seconds: timeout.as_secs().max(1),
             }),
         }
     }
     ```
   - 边界说明：
     - `timeout.as_secs().max(1)` 保证测试传入亚秒级超时（如 `50ms`）时错误信息仍为正整数秒数，不会显示 `after 0s`；正常使用（秒级配置，默认 `60s`）精确显示 `60s`。
     - 当 `ReadDocumentTool::extract` 通过 `run_blocking_with_timeout` 等待阻塞任务时，当前 Future 在 `.await` 处让出控制权：
       - 同 runtime 的其他异步任务与事件泵正常调度，不被文档解析卡死；
       - `act_phase` 中 `call_token.cancelled()` 或 `cancel_token.cancelled()` 触发时，`tokio::select!` 可立即 drop `extract` future，当前回合立刻响应取消，不再等待阻塞任务完成。
     - Rust / OS 层面对已进入同步计算循环的阻塞线程无法做异步硬杀；超时或取消后该阻塞线程会在自身计算结束或进程退出时回收，不会阻塞任何 async worker 或 `turn_driver`。

4. **`ReadDocumentTool::extract` 改为调用 `run_blocking_with_timeout`**：
   ```rust
   async fn extract(
       &self,
       path: &Path,
       pages: Option<(u32, u32)>,
       sheet: Option<&str>,
       rows: Option<(u32, u32)>,
   ) -> Result<String, ToolsError> {
       let path = path.to_path_buf();
       let sheet = sheet.map(str::to_owned);
       let max_chars = self.max_chars;
       run_blocking_with_timeout(self.timeout, move || {
           extract_sync(&path, pages, sheet.as_deref(), rows, max_chars)
       })
       .await
   }
   ```

### 3.3 `yi-agent-core`：清理 `act_phase` 跨 `.await` 的 `tool_span.enter()`

位置：`yi-agent-rs/crates/yi-agent-core/src/agent.rs:2546-2670`

- 删除第 2547-2548 行：
  ```rust
  let tool_span = info_span!("tool_call", tool = %name, id = %id);
  let _enter = tool_span.enter();
  ```
- 保留第 2669 行外层已有的 `.instrument(info_span!("tool", name = %name, id = %id))`：
  - `info!(input = %input, "tool call start")`、`info!(is_error = result.is_error, "tool call done")`、`tracing::error!(..., "tool call panicked")` 以及 `tool.call_stream(...)` 内部所有异步日志都自动正确挂载在 `tool` span 下；
  - 不再存在跨 `.await` 持有的同步 `Entered` guard；
  - 全仓库 `grep` 已核实没有任何代码、日志消费者或测试依赖 `"tool_call"` 这个 tracing span 名称。

---

## 4. 约束与兼容性

- **不新增依赖**：`yi-agent-tools/Cargo.toml` 中 `tokio` 已启用 `["process", "time", "fs", "io-util", "rt"]`，直接满足 `tokio::task::spawn_blocking` 与 `tokio::time::timeout`，无需改动 `Cargo.toml` 或 `rust-version`。
- **向后兼容**：
  - `ReadDocumentTool::new(ctx)` 签名不变，默认超时 60s；
  - 所有正常文档读取行为、输出格式与现有 23 个单测保持兼容。
- **进度文档同步**：实现完成后在同一 commit/PR 内按仓库规范核对并更新 `docs/project-management/` 对应条目（如有登记）。

---

## 5. 测试与验证策略

1. **`yi-agent-tools` 单元测试**（`crates/yi-agent-tools/src/fs/read_document.rs`）：
   - `run_blocking_with_timeout_does_not_block_async_worker`：在单线程 Tokio runtime（`current_thread`）上启动一个阻塞 120ms 的任务，验证同一 runtime 上的另一个 async 任务（如 `tokio::time::sleep(10ms)`）能够在阻塞任务完成之前顺利推进并完成，证明解析确实脱离了 async worker。
   - `run_blocking_with_timeout_returns_document_timeout_error`：传入 50ms 超时与睡眠 500ms 的闭包，验证立即返回 `Err(ToolsError::DocumentTimeout { seconds: 1 })`，且 `ToolResult::from(err)` 为 `is_error == true` 并包含 `"document parse timed out after"`。
   - `run_blocking_with_timeout_turns_join_panic_into_document_parse_error`：传入会 `panic!("worker boom")` 的闭包，验证返回 `Err(ToolsError::DocumentParse(msg))`（包含 `"document parse task failed"`），不会向调用方传播 panic。
   - `run_blocking_with_timeout_can_be_cancelled_promptly`：用 `tokio::select!` 模拟 `act_phase` 的取消信号（20ms 后触发），对睡眠 500ms 的阻塞任务发起取消，验证 `< 150ms` 内即可退出 `select!`。
   - `resolve_timeout_respects_default_and_fallback`（通过纯函数 `parse_timeout_secs(raw: Option<&str>) -> Duration` 测试，避免并行测试修改进程环境变量竞争）：验证 `None` / `""` / `"0"` / `"abc"` 均回退 `60s`，合法正整数 `"120"` 返回 `120s`。
   - 既有 23 个 `read_document` 单测全量通过。
2. **`yi-agent-core` 单元测试**（`crates/yi-agent-core/src/agent.rs`）：
   - 运行 `just test-crate yi-agent-core`，确认所有 `act_phase` / 工具并发 / 取消 / panic 隔离测试全绿。
3. **全量 CI 验证**：
   - 在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿。
