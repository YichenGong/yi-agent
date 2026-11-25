# 通用契约夹具

这些 JSON 是**通用设施**（store IPC、lifecycle socket、session driver 协议）与
看板共用的契约，被两侧用 `include_str!` 在编译期读取。

不属于插件平台，**不要**随 `plugins/contracts/` 一起删除。

| 文件 | 消费方 |
|---|---|
| `fixtures/ipc-protocol.json` | `yi-agent-store`、`superpowers-kanban-ipc` |
| `fixtures/daemon-socket.json` | `yi-agent-lifecycle`、`superpowers-kanban-ipc` |
| `fixtures/driver-protocol.json` | `yi-agent-app-server`、`superpowers-kanban-runner` |
| `fixtures/lifecycle-v1.schema.json` | `superpowers-kanban-runner` |
