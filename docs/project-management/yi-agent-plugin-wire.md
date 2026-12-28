# yi-agent-plugin-wire

## 模块说明

`plugin.query` 线格式信封的唯一真相源：一个只依赖 `serde` + `serde_json` 的零业务依赖 crate。此前这套信封在 `yi-agent-supervisors`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner` 三处各手写一份（各有一份 `MAX_FRAME_BYTES` 与各自的 `plugin.query` / `plugin.result` / `plugin.error` 拼装与解析），三份副本一旦漂移就只剩运行期 socket 上「一侧发出、另一侧看不懂」的故障。收口到本 crate 后三处共用同一套强类型编解码与同一个长度上限。设计见
[2026-12-28-kanban-ipc-envelope-and-service-split-design.md](../superpowers/specs/2026-12-28-kanban-ipc-envelope-and-service-split-design.md)，实现计划见
[2026-12-28-kanban-ipc-envelope-and-service-split.md](../superpowers/plans/2026-12-28-kanban-ipc-envelope-and-service-split.md) Task 1–2。

线上形状固定为三行（每帧带尾 `\n`，键序由本 crate 统一稳定：`type` 在首）：

```text
请求 {"type":"plugin.query","method":"<method>","params":<any>}\n
成功 {"type":"plugin.result","value":<any>}\n
失败 {"type":"plugin.error","error":"<reason>"}\n
```

## 范围边界

**做什么：** `MAX_FRAME_BYTES`、`WireError`、`PluginQueryRequest` / `PluginQueryReply` 信封类型与五个编解码函数。

**不做什么：** 不含任何 socket / I/O / 业务逻辑；不规定对端的读写循环与重试策略。

## 功能

- [x] crate 成立且依赖极薄 — `yi-agent-rs/crates/yi-agent-plugin-wire/Cargo.toml` 的 `[dependencies]` 仅 `serde = { workspace = true, features = ["derive"] }` 与 `serde_json = { workspace = true }`；已在 `yi-agent-rs/Cargo.toml:22`（members）与 `:53`（workspace.dependencies）登记。判据：`cd yi-agent-rs && cargo tree -p yi-agent-plugin-wire --prefix none` 只输出 `serde` / `serde_json` 及其传递依赖（无 socket、无业务 crate）
- [x] 信封类型与长度上限 — `src/lib.rs:39` 的 `pub const MAX_FRAME_BYTES: usize = 1024 * 1024`；`src/lib.rs:47` 的 `WireError { FrameTooLarge { actual, limit }, EmptyFrame, InvalidJson(String), UnexpectedEnvelope(String) }`（带 `Display` + `std::error::Error`）；`src/lib.rs:82` 的 `PluginQueryRequest` 与 `:99` 的 `PluginQueryReply` 均 `#[serde(tag = "type")]`，`params` 缺失时默认 `Value::Null`。判据：`cargo nextest run --all-features -p yi-agent-plugin-wire -E 'test(errors_display_and_are_std_errors) | test(missing_params_defaults_to_null)'`
- [x] 五个编解码函数 — `src/lib.rs:112` `encode_request`、`:123` `decode_request`、`:131` `encode_result`、`:136` `encode_error`、`:147` `decode_reply`；编码经 `encode_frame`（`:185`）追加尾 `\n` 并做长度检查，解码经 `frame_body`（`:153`）先查长度→裁 `\r\n`→判空，再经 `decode_json`（`:175`）区分 `InvalidJson` 与 `UnexpectedEnvelope`。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-plugin-wire`（14 passed）
- [x] 共享契约夹具与单测 — `yi-agent-rs/contracts/fixtures/plugin-query-protocol.json`（`maxFrameBytes` + 三类样例帧）已在 `yi-agent-rs/contracts/README.md:14` 登记，`src/lib.rs:206` 以 `include_str!` 加载；测试钉住夹具声明的长度上限与 request/result/error 往返、超限/空行/未知 `type`/非 JSON 四类拒绝路径。判据：`cd yi-agent-rs && just test-crate yi-agent-plugin-wire`（14 passed，含 `the_contract_declares_our_frame_limit`）
- [x] 三处消费方迁移为单一实现（Task 2）— `yi-agent-supervisors/src/query_client.rs:43`（`MAX_FRAME_BYTES` 转发）/`:103`（`encode_request`）/`:130`（`decode_reply`）、`yi-agent-kanban-ipc/src/server.rs:70`（`decode_request`）/`:94`（`encode_result`）/`:102`（`encode_error`）、`yi-agent-kanban-runner/src/cli.rs:1395`（`encode_request`）/`:1422`（`decode_reply`）；三处 `Cargo.toml` 均加 `yi-agent-plugin-wire`。判据：`grep -rn "yi_agent_plugin_wire::" yi-agent-rs/crates/yi-agent-supervisors/src yi-agent-rs/crates/yi-agent-kanban-ipc/src yi-agent-rs/crates/yi-agent-kanban-runner/src` 命中 12 处；生产代码中不再手写 `"plugin.query"` / `"plugin.result"` / `"plugin.error"` 拼装
