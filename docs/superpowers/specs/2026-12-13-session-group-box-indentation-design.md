# 侧栏会话分组框缩进对齐设计

## 问题与根因

在提交 `b4f2c0e3`（`fix(desktop): align sidebar session indentation and rename driven sessions to kanban sessions`）将侧栏工作区下的直属会话、看板入口、看板会话标题统一右移至 `pl-7`（`28px`，对齐工作区头部的文件夹图标起点）、附属目录会话移至 `pl-12`（`48px`）之后，合并多个会话的分组框（`renderGroupBox`，`desktop/src/components/ThreadSidebar.tsx`）被遗漏，仍沿用旧的固定外边距 `mx-2`（左 `8px`），且框内成员行继续复用面向全宽行的 `indentLevel`（`pl-10` / `pl-12`）：

| 侧栏行类型 | 现状左起点（相对所在目录节点） | 问题 |
|---|---|---|
| 主项目直属会话 / 看板入口 / 看板会话标题 | `pl-7`（`28px`） | 基准线 |
| 主项目分组框（`data-group-box`） | `mx-2`（框左缘 `8px`，内边距 `px-2` 后标题 caret 在 `17px`） | 明显凸出在同级普通会话左侧 |
| 主项目分组框内成员行 | 框左缘 `8px` + `border` `1px` + `pl-10`（`40px`）= `49px` | 框移到 `ml-7` 后会叠加成 `69px`，缩进过深 |
| 附属目录（linked child）普通会话 | 外层 `pl-3`（`12px`）+ `pl-12`（`48px`）= `60px` | 基准线 |
| 附属目录分组框（`data-group-box`） | 外层 `pl-3`（`12px`）+ `mx-2`（`8px`）= `20px` | 相对同级普通会话左偏 `40px` |
| 附属目录分组框内成员行 | 外层 `pl-3` + `mx-2` + `1px` + `pl-12` = `69px` | 框对齐后若仍用 `pl-12` 会叠加成 `109px` |

## 设计目标

1. **分组框左外缘与同级普通会话左起点对齐**：
   - 主项目下的分组框（`indentLevel === 0`）：使用 `ml-7 mr-2`（左外边距 `28px`），与主项目直属会话（`pl-7`）、看板入口（`pl-7`）、看板会话标题（`pl-7`）齐平。
   - 附属目录下的分组框（`indentLevel === 2`）：使用 `ml-12 mr-2`（相对附属目录容器左外边距 `48px`，加外层 `pl-3` 后为 `60px`），与附属目录普通会话（`pl-12`）齐平。
2. **分组框内成员行使用相对框内的紧凑缩进，不与框外边距重复叠加**：
   - `renderThread` 支持显式的 `inGroupBox?: boolean` 选项（默认 `false`）。
   - 当 `inGroupBox: true` 时，成员行不再套用面向全宽侧栏的 `pl-7` / `pl-10` / `pl-12`，而是使用相对框内左缘的 `pl-5`（`20px`）。
   - 视觉结果：
     - 主项目分组框内：框左缘 `28px` → 框头 `px-2`（`8px`）+ caret（约 `12px`）+ `gap-1`（`4px`）→ 组名文字起点约 `53px`；成员行左内边距 `pl-5`（`20px`）落在框内 `49px`（含 1px 边框），视觉上紧贴框内层级、比同级直属会话（`28px`）自然缩进一档，且与主项目「看板会话」子行（`pl-10` = `40px`）量级协调，不再挤压标题宽度。
     - 附属目录分组框内：框左缘对齐附属目录普通会话（`60px`），成员行相对框内缩进 `pl-5`（`20px`），不再出现超宽左侧空白。
3. **非目标（保持不变）**：
   - 不改置顶区（`pinned`）的 `pl-3`、看板入口与看板会话标题的 `pl-7`、看板会话子行的 `pl-10`、直属会话 `pl-7` 和附属目录会话 `pl-12`。
   - 不改分组框的交互语义（折叠/展开、就地改名/改描述、拖拽进出组、右键删除组、搜索强制展开）。
   - 不改分组框内描述区与标题栏的内部结构（仍为 `px-2 py-1`）。

## 详细改动

### 1. `desktop/src/components/ThreadSidebar.tsx`

- **`renderGroupBox`（`indentLevel: 0 | 2`）**：
  - 将容器外边距由固定 `mx-2 my-1` 改为按 `indentLevel` 选择：
    - `indentLevel === 2` → `ml-12 mr-2 my-1`
    - `indentLevel === 0` → `ml-7 mr-2 my-1`
  - 渲染组内成员时，将：
    ```tsx
    renderThread(t, { rowAttr: "group", indentLevel: indentLevel === 2 ? 2 : 1 })
    ```
    改为：
    ```tsx
    renderThread(t, { rowAttr: "group", indentLevel, inGroupBox: true })
    ```
- **`renderThread`**：
  - 在 `opts` 类型中新增 `inGroupBox?: boolean`，注释说明：分组框本身已通过左外边距（`ml-7` / `ml-12`）与同级会话对齐，框内成员行只需相对框内左缘缩进一档（`pl-5`），不再叠加整条侧栏的绝对缩进。
  - 缩进计算逻辑更新为：
    ```ts
    const indent =
      opts.rowAttr === "pinned"
        ? "pl-3"
        : opts.inGroupBox
          ? "pl-5"
          : opts.indentLevel === 2
            ? "pl-12"
            : opts.indentLevel === 1
              ? "pl-10"
              : "pl-7";
    ```
  - 同步更新 `indent` 上方的注释，准确描述四档全宽缩进与框内相对缩进 `pl-5`。

### 2. 测试验证

在 `desktop/src/components/ThreadSidebar.test.tsx` 的 `describe("会话分组框", ...)` 中补充两组回归测试：

1. **主项目分组框对齐**：
   - 分组框 `[data-group-box="grp-1"]` 拥有 `ml-7` 与 `mr-2`（不包含 `mx-2`），与同级直属会话行（`pl-7`）左对齐；
   - 展开分组框后，框内成员行拥有 `pl-5`（不包含 `pl-10` / `pl-12`）。
2. **附属目录（linked child）分组框对齐**：
   - 在已链接到父工作区的子目录中存在分组框时，该分组框拥有 `ml-12` 与 `mr-2`（与附属目录普通会话行的 `pl-12` 对齐）；
   - 展开后框内成员行拥有 `pl-5`（不叠加 `pl-12`）。

### 3. 文档维护

完成后同步更新 `docs/project-management/desktop.md` 中侧栏会话分组框的条目（补充缩进对齐口径与测试判据）。
