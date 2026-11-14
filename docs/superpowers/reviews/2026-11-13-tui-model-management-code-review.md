# TUI 模型管理代码复核

日期：2026-11-13
范围：`b2bb2d5b..67757144`，以及本次在 `feat/tui-model-add-wizard` worktree 内的修复。

本会话没有 `spawn_agent` 工具，因此审查、复现和修复均由主 agent 完成；没有独立 subagent 审查结果。

## 已复现并修复

| 严重性 | 问题 | 根因与修复 | 回归测试 |
|---|---|---|---|
| Important | 模型选择器内粘贴泄漏到聊天输入；取消后 Enter 会把内容发送给模型 | `Event::Paste` 只拦截向导，未拦截选择器；选择器现在吞掉粘贴 | `review_picker_paste_never_reaches_chat`，驱动真实 TUI 事件循环并断言聊天通道无消息 |
| Important | 空默认选择器 Enter 会创建空配置或清掉默认指针 | `selected_name().flatten()` 把“没有选项”与“清除覆盖”混为 `None`；先区分外层 `None`，无选项不写并提示 `/model add` | `review_empty_default_picker_does_not_write`，调用实际按键拦截并断言文件不存在 |
| Important | 新增时旧快照无默认，盘上已有默认，仍错误切换当前会话 | 是否首次设默认在写入前使用 TUI 快照判断；新增 `append_model_with_outcome` 返回锁内确定的 `became_default`，原 `append_model` 返回类型不变 | `review_saving_with_stale_empty_snapshot_does_not_switch_session`，实际盘上默认 A，传入旧空快照，断言无 SetModel |
| Important | 改默认或重读外部清单后，“当前”标记和 effort 静默跟随新默认 | 会话无显式覆盖时使用可变清单默认推导当前；重读前固定旧会话选择，CLI 注入模型例外 | `review_reloading_new_default_preserves_current_session_marker`；`review_reload_does_not_override_an_injected_model` |
| Important | 首次新增的异步成功路径静默丢弃切换指令，且不记录会话选择 | 成功回调直接忽略 `try_send` 结果；现在成功后记录选择，Full/Closed 时给出未下发及重试命令 | `review_saved_model_dispatch_records_the_session_selection`；`review_full_control_channel_reports_unsent_model_switch` |
| Minor | Tab 绕过第 3 步保留字检查 | Tab 与 Enter 使用不同前进分支；合并校验入口 | `review_tab_cannot_bypass_reserved_model_validation` |
| Minor | 保留字重名时提示“永远选不中”，实际允许保存后缀名 | 渲染看原始输入，状态机看最终名；渲染也改为最终名 | `review_reserved_collision_renders_the_legal_final_name` |

同时将清单重读限定在提交 `/model` 命令时，不在输入 `/model...` 的每个按键上进行磁盘读取。

## 验证

- 修复前第一组 5 个回归测试均按预期失败。
- 当前模型标记测试单独复现失败；修复后通过。
- 异步切换结果的 2 个测试修复前失败；修复后通过。
- `cargo test -p yi-agent --bin yi-agent 'tui::'`：794 passed，0 failed。
- `cargo test -p yi-agent-runtime --lib`：460 passed，0 failed。
- `cargo clippy -p yi-agent --all-targets --all-features -- -D warnings`：exit 0（上游 ts-rs / html5ever 警告仍存在）。
- `cargo fmt --all` 已执行。
- `just ci`：测试阶段 6511 passed / 41 skipped，另一个测试组 50 passed / 1605 skipped；前置门禁全部通过，最终 `audit` 报三条漏洞，exit 1。
- 已在 main 上独立执行 `just audit`：同样 exit 1，报告同一组 RUSTSEC-2026-0523 / RUSTSEC-2026-0524（quinn-proto 0.11.16）与 RUSTSEC-2026-0538（quinn-udp 0.5.15）。两处 `Cargo.lock` 与 `.cargo/audit.toml` 逐字一致，确认本次未引入依赖变化。未新增豁免。
- 完整日志：worktree 内 `.superpowers/sdd/2026-11-13-tui-model-management/review-ci.log` 与 `review-main-audit.log`。
- 初次复核结束时因完整门禁未全绿而保持未提交、未合并。随后用户在知悉上述既有审计失败的情况下明确要求合并到 main；合并流程仍在提交前和合并结果上各执行一次完整 `just ci`，不修改依赖、不添加审计豁免。最终合并结果与日志以本次合并会话为准。

未在本次复核中重复运行真实 LLM API 或 PTY 验收；新增粘贴测试运行的是 TestBackend 上的真实 TUI 主循环。

## 不扩大范围

未迁移 app-server `model_rpc.rs` 的重复实现；未更新依赖或添加 audit 豁免。编辑/删除模型仍不在本需求范围内。
