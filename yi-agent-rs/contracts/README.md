# 通用契约夹具

这些 JSON 是**通用设施**（store IPC、daemon socket、session driver 协议）与
看板共用的契约，被两侧用 `include_str!` 在编译期读取。

不属于插件平台，**不要**随 `plugins/contracts/` 一起删除。

| 文件 | 消费方 |
|---|---|
| `fixtures/ipc-protocol.json` | `yi-agent-store`、`yi-agent-kanban-ipc` |
| `fixtures/daemon-socket.json` | `yi-agent-store`、`yi-agent-kanban-ipc` |
| `fixtures/driver-protocol.json` | `yi-agent-app-server`、`yi-agent-kanban-runner` |
| `fixtures/lifecycle-v1.schema.json` | `yi-agent-kanban-runner` |
| `fixtures/plugin-query-protocol.json` | `yi-agent-plugin-wire` |
