/**
 * Full-width title-bar strip for the macOS Overlay window.
 *
 * With `titleBarStyle: "Overlay"` the native title bar becomes a transparent
 * layer over the content, so this element supplies both the surface behind the
 * traffic lights and the drag region that moves the window. It deliberately
 * reuses the sidebar's surface color (`bg-panel` + `border-b
 * border-line`) so the top strip and the sidebar read as one surface.
 *
 * `hiddenTitle: true` also removes the native window title, which would
 * otherwise be the app's only brand mark. The centred wordmark puts it back.
 */
export function TitleBar() {
  return (
    <div
      data-tauri-drag-region
      className="app-titlebar relative h-8 shrink-0 border-b border-line bg-panel"
    >
      {/*
       * 居中基准是**整条顶栏**（即窗口宽度），不是主聊天列：顶栏横跨侧栏与主列，
       * 以窗口居中得到一条恒定不动的轴线，不随侧栏展开/收起或宽度记忆值漂移。
       *
       * `pointer-events-none` 是必须的：文字是拖拽区的子节点，若它接收指针事件，
       * 鼠标落在文字上的那几十像素就拖不动窗口。同时它也顺带满足了「不可选中」，
       * 但 `select-none` 仍显式写上——将来若有人去掉前者，拖窗时仍不会划选文字。
       *
       * 配色只用语义 token（`--fg-muted` 在暗/亮两套 `--panel` 上分别实测
       * 7.11:1 与 7.17:1），切主题自动跟随。
       */}
      <span className="pointer-events-none absolute top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2 text-[12px] leading-none font-semibold tracking-[0.08em] text-fg-muted select-none">
        Yi-Agent
      </span>
    </div>
  );
}
