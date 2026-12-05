/** @vitest-environment node */
import { describe, it, expect } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";

/**
 * 手机端「贴合画面」的静态门禁。
 *
 * 与 `MarkdownText.test.tsx` 的浅色主题用例同源：直接读**真实**的 `index.html`
 * 与 `index.css`，断言的是真正会打包进去的产物，而不是测试里另写一份常量。
 *
 * 三条都是 iOS 上「上下高度不对」的直接成因，任何一条回退都会让手机端再次
 * 出现刘海遮挡、底部输入框被顶出画面或整页可上下滑动。桌面端不匹配 `[data-mobile]`
 * 前缀，因此这些选择器对桌面逐字节无影响。
 */
const dir = String((import.meta as unknown as { dirname: string }).dirname);
const html = () => readFileSync(`${dir}/../index.html`, "utf8");
const css = () => readFileSync(`${dir}/index.css`, "utf8");

describe("phone viewport metadata", () => {
  it("opts into the notch/rounded-corner safe area", () => {
    // 没有 viewport-fit=cover，`env(safe-area-inset-*)` 恒为 0，下面所有安全区留白
    // 全部失效。
    expect(html()).toMatch(/viewport-fit=cover/);
  });
});

describe("phone layout CSS", () => {
  it("fits the shell to the dynamic viewport, with a vh fallback", () => {
    // `100vh` 在 iOS 上大于可视高度（Safari 工具栏 + 刘海区都不计入），底部输入框
    // 因此被顶出画面。`100dvh` 跟的是动态可视高度；但 Safari < 15.4 不认识 `dvh`，
    // 必须先给 `100vh` 回退，否则会落到 `height: auto`（比不修更糟）。
    const rule = /\[data-mobile="true"\]\s+body\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(rule).toMatch(/height:\s*100vh/);
    expect(rule).toMatch(/height:\s*100dvh/);
    // 覆盖必须晚于回退（后者写在前、前者写在后）。
    expect(rule.indexOf("100vh")).toBeLessThan(rule.indexOf("100dvh"));
  });

  it("boxes the safe areas into that height so they are not added on top", () => {
    // body 的上下安全区内边距必须与动态视口高度同处一个 `border-box` 高度的盒子里，
    // 否则两条留白会把内容整体撑高，抵消高度修正。
    expect(css()).toMatch(
      /\[data-mobile="true"\]\s+body\s*\{[^}]*padding-top:\s*env\(safe-area-inset-top[^}]*padding-bottom:\s*env\(safe-area-inset-bottom/,
    );
  });

  it("hides the desktop-only titlebar strip on the phone", () => {
    // iOS 上没有红绿灯按钮，那条 32px 的空条只白占高度。
    expect(css()).toMatch(/\[data-mobile="true"\]\s+\.app-titlebar\s*\{[^}]*display:\s*none/);
  });

  it("floats the drawer toggle over the main column instead of a rail", () => {
    // 收起抽屉时聊天列本该拿满整宽；那颗按钮原先坐在一条常驻的 44px 竖条列里，白占
    // 横向宽度。改为浮层后，让位交给主列自己的顶部内边距：按钮 top(4px) + 高 44px，
    // 内容从 48px 起，首条消息与看板顶栏都不会被压住。
    expect(css()).toMatch(/\[data-mobile="true"\]\s+\.app-main\s*\{[^}]*padding-top:\s*48px/);
    // 竖条按钮那条补白规则必须消失：`body` 已经加了同一段安全区，两处叠加会把图标
    // 下推两倍——按钮已不再是那条竖条。
    expect(css()).not.toMatch(/\.app-mobile-toggle\s*\{[^}]*padding-top/);
  });

  it("keeps the status bar on a single line on the phone", () => {
    // 状态栏是一条单行 flex（连接点 / 状态 / cwd / 用量）。手机上 cwd 与用量都是长
    // 文本，一旦被压到内容下限以下，「N in / M out」会折成多行，整条底栏随之变高
    // （实测单行 33px、折行后 81px）——正是用户报的「底栏过高」。
    //
    // 修法：让状态栏文本不可折行。挤压因此只能落到会截断的 cwd 上（它是唯一的
    // `.truncate`），用量按钮保持自身宽度、恒为一行。桌面不匹配 `[data-mobile]`，
    // 逐字节不变；手机端这条也只在文本真的需要折行时才与桌面不同。
    const rule =
      /\[data-mobile="true"\]\s+\.app-statusbar\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(rule).toMatch(/white-space:\s*nowrap/);
  });

  it("matches top safe area to surface and keeps bottom safe area as panel", () => {
    // 上下两条安全区留白由 `body` 自己铺色：上半部分与正文 `.app-shell` 的 `--surface`
    // 对齐，避免顶部出现一条与正文断层的色带；下半部分保持 `--panel`，与底部
    // `MessageInput` / `StatusBar` 接成一片。50% 处的分界线完全被满屏 `.app-shell` 遮住。
    expect(css()).toMatch(
      /\[data-mobile="true"\]\s+body\s*\{[^}]*background:\s*linear-gradient\(\s*to bottom,\s*var\(--surface\)\s+50%,\s*var\(--panel\)\s+50%\s*\)/,
    );
  });

  it("trims the bottom inset to the clearance the home indicator needs", () => {
    // 整段 `safe-area-inset-bottom`（iPhone 14 Pro 上 34pt）全留，输入区被顶得过高，
    // 底边因此显得空。收窄到一个固定的 12pt 净空后，Home Indicator 仍有净空而不浪费
    // 高度；`max(..., 0)` 让没有底部安全区的设备回到 0。
    const src = css();
    expect(src).toMatch(/@media\s*\(max-width:\s*767\.98px\)/);
    expect(src).toMatch(
      /padding-bottom:\s*max\(env\(safe-area-inset-bottom,\s*0px\)\s*-\s*12px,\s*0px\)/,
    );
  });

  it("gives the drawer's scrolling element its own safe-area insets", () => {
    // 抽屉是 `position: fixed`，脱离文档流，父级的内边距管不到它。安全区要落在
    // 真正会滚动的 `aside` 上，滚动到底时最后一行才不被 Home Indicator 压住。
    expect(css()).toMatch(
      /\[data-mobile="true"\]\s+\.app-sidebar\s+aside\s*\{[^}]*safe-area-inset-top[^}]*safe-area-inset-bottom/,
    );
  });

  it("applies the drawer safe area exactly once, on the scrolling element", () => {
    // 包裹层 `.app-sidebar` 与内层 `aside` 都补 `safe-area-inset-top` 时，两条内边距
    // 首尾相接叠成两倍：fixed 包裹层从 `top: 0` 起，内层 `aside` 又落进包裹层的内容盒
    // （padding 之内），iPhone 14 Pro 上 59pt 变 118pt，「+ New thread」与整个文件夹
    // 列表被整体下推，顶出一条点不到的大空白。安全区只允许出现在 `aside` 上。
    const wrapper =
      /\[data-mobile="true"\]\s+\.app-sidebar\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(wrapper).not.toMatch(/safe-area-inset-top/);
    expect(wrapper).not.toMatch(/safe-area-inset-bottom/);
  });

  it("keeps the phone search box big enough to tap and clears the scroller's top edge", () => {
    // 字号 16px：WKWebView 对字号 < 16px 的输入框会在聚焦时自动放大页面，而 `lockZoom`
    // 只能禁掉用户的手动捏合缩放，挡不住这条自动放大——放大后页面不再贴合屏幕，
    // 每次滑动变成两轴平移，正是「缩放之后就需要拖拽」的同一个症状。
    // 44px：手机上搜索框是高频点击控件，本项目的触控目标按 Apple HIG 的 44px
    // （原约 34px = 20px 行高 + 12px 内边距 + 2px 边框）。
    // margin-top 8px：补回移入滚动容器后丢失的顶部间距（原由「+ New thread」区块的
    // `p-2` 下内边距提供，换父节点后归零，输入框因此贴上容器顶边）。
    const rule =
      /\[data-mobile="true"\]\s+\.app-sidebar\s+input\[type="search"\]\s*\{([^}]*)\}/.exec(
        css(),
      )?.[1] ?? "";
    expect(rule).toMatch(/font-size:\s*16px/);
    expect(rule).toMatch(/min-height:\s*44px/);
    expect(rule).toMatch(/margin-top:\s*0\.5rem/);
  });

  it("hugs the drawer so its blank strip cannot swallow the close-tap", () => {
    // 「抽屉打开后有一半空白点不缩回」的根因：包裹层 `.app-sidebar` 是 fixed 的
    // 空盒子，比内层 `aside` 宽出一截（256px vs 82vw≈320px @390pt）。那一截透明
    // 空白仍接收点击，而背板（z-20）在它之下，于是落在该带里的点击到不了背板。
    // 两道保险都必须钉住：包裹层贴合抽屉宽度，且透明区域不接收指针事件；抽屉本体
    // 再把指针事件收回来，滚动/长按/行内点击照常。
    const wrapper =
      /\[data-mobile="true"\]\s+\.app-sidebar\s*\{([^}]*overscroll-behavior[^}]*)\}/.exec(css())?.[1] ??
      "";
    expect(wrapper).toMatch(/width:\s*auto/);
    expect(wrapper).not.toMatch(/min\(\s*82vw/);
    expect(wrapper).toMatch(/pointer-events:\s*none/);
    const asideRule =
      /\[data-mobile="true"\]\s+\.app-sidebar\s+aside\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(asideRule).toMatch(/pointer-events:\s*auto/);
  });

  it("constrains free-standing images so overflow-x-hidden cannot clip them", () => {
    // typography 基准里 `img` 只有上下外边距、没有 `max-width`；会话列一旦
    // `overflow-x-hidden`，超宽图片被裁掉的部分将永久不可达。
    const src = readFileSync(`${dir}/components/MarkdownText.tsx`, "utf8");
    expect(src).toContain("prose-img:max-w-full");
  });

  it("refuses pinch-zoom, without also refusing scrolling", () => {
    // WKWebView 默认允许双指缩放；放大后页面不再贴合屏幕，之后每次滑动都变成
    // 两轴平移（用户报的「缩放之后就需要拖拽」）。`pan-x pan-y` 只禁缩放：
    // 抽屉列表与 `overflow-x-auto` 的表格仍可滑动。
    expect(css()).toMatch(/html\[data-mobile="true"\]\s*\{[^}]*touch-action:\s*pan-x pan-y/);
  });

  it("suppresses the native long-press callout on sidebar thread rows", () => {
    // 按住会话行时 iOS 会先弹文字选择/放大镜 callout，把长按抢走——长按=右键就
    // 永远触发不了。这三条都必须限定在 [data-mobile="true"] 下，桌面端逐字节不变。
    const rule =
      /\[data-mobile="true"\]\s+\.app-sidebar\s+\[data-thread-row\]\s*\{([^}]*)\}/.exec(
        css(),
      )?.[1] ?? "";
    expect(rule).toMatch(/-webkit-touch-callout:\s*none/);
    expect(rule).toMatch(/-webkit-user-select:\s*none/);
    expect(rule).toMatch(/user-select:\s*none/);
    // 组头也是长按目标，同样必须关掉原生 callout，否则组头菜单在 iOS 上按不出来。
    const headerRule =
      /\[data-mobile="true"\]\s+\.app-sidebar\s+\[data-ws-header\]\s*\{([^}]*)\}/.exec(
        css(),
      )?.[1] ?? "";
    expect(headerRule).toMatch(/-webkit-touch-callout:\s*none/);
    expect(headerRule).toMatch(/-webkit-user-select:\s*none/);
    expect(headerRule).toMatch(/user-select:\s*none/);
  });

  it("keeps the rename field's text selectable on the phone", () => {
    // 关掉 user-select 后，重命名输入框里选不中字——那是同一段 CSS 的必须豁免。
    const rule =
      /\[data-mobile="true"\]\s+\.app-sidebar\s+\[data-thread-row\]\s+input\s*\{([^}]*)\}/.exec(
        css(),
      )?.[1] ?? "";
    expect(rule).toMatch(/-webkit-user-select:\s*text/);
    expect(rule).toMatch(/user-select:\s*text/);
  });

  it("turns the phone settings into a full-screen page with a category list", () => {
    // 「设置区域过于小」的根因：弹窗 `w-[70vw]` 在 390pt 上只有 273px，左侧竖栏又是
    // 写死的 `w-40`(160px)，占去 59%，内容面板只剩 111px 且横向溢出滚不到。手机端
    // 必须整屏（`position: fixed` + `inset: 0`），导航改横向**列表**才拿得到全部宽度。
    const shell =
      /\[data-mobile="true"\]\s+\.settings-shell\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(shell).toMatch(/position:\s*fixed/);
    expect(shell).toMatch(/inset:\s*0/);
    expect(shell).toMatch(/flex-direction:\s*column/);
    // 弹窗那套尺寸必须被解除，否则 fixed 了却仍是 70vw/70vh 的小盒子。
    expect(shell).toMatch(/width:\s*auto/);
    expect(shell).toMatch(/max-width:\s*none/);
    expect(shell).toMatch(/height:\s*auto/);

    // 分类列表：纵向一列、每行满宽，因此不存在横向溢出。
    const list =
      /\[data-mobile="true"\]\s+\.settings-categories\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(list).toMatch(/flex-direction:\s*column/);
    expect(list).toMatch(/overflow-y:\s*auto/);

    // 每行 44px 触控下限（Apple HIG）：上下各 12px 内边距 + 行高。
    const row =
      /\[data-mobile="true"\]\s+\.settings-categories\s*>\s*\[data-settings-category\]\s*\{([^}]*)\}/.exec(
        css(),
      )?.[1] ?? "";
    expect(row).toMatch(/padding-top:\s*12px/);
    expect(row).toMatch(/padding-bottom:\s*12px/);
    expect(row).toMatch(/white-space:\s*nowrap/);

    // 旧横条那套规则必须彻底消失：留着它会在手机端重新挤出横向滚动。
    expect(css()).not.toMatch(/\[data-mobile="true"\]\s+\.settings-nav\s*\{/);
    expect(css()).not.toMatch(/\[data-mobile="true"\]\s+\.settings-nav\s*>/);
  });

  it("hides the settings backdrop on the phone", () => {
    // 全屏页没有浮层，遮罩只剩白占屏；关闭改走右上角按钮或 Escape。
    expect(css()).toMatch(
      /\[data-mobile="true"\]\s+\[data-settings-backdrop\]\s*\{[^}]*display:\s*none/,
    );
  });

  it("gives the phone settings page its own safe-area insets", () => {
    // 全屏页是 `fixed`，脱离 `body` 的内边距，顶部（刘海）与底部（Home Indicator）
    // 都必须自己补：顶部落在头部栏，底部落在唯一的滚动容器上，且各只补一次。
    const head =
      /\[data-mobile="true"\]\s+\.settings-header\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(head).toMatch(/padding-top:\s*max\(env\(safe-area-inset-top/);

    const panel =
      /\[data-mobile="true"\]\s+\.settings-panel\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(panel).toMatch(/padding-bottom:\s*env\(safe-area-inset-bottom/);

    // shell 自身不得再补底部安全区，否则与面板那条叠成两倍。
    const shell =
      /\[data-mobile="true"\]\s+\.settings-shell\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(shell).toMatch(/padding-bottom:\s*0/);
  });

  it("keeps the settings header above the panel on the phone", () => {
    // 手机端不渲染 nav，`.settings-body { display: contents }` 让 header 与 panel 直接
    // 升为 shell 的 flex item，DOM 顺序即视觉顺序 [header, panel]——不需要 `order`。
    // 顶部安全区内边距（刘海）仍挂在 header 上，故它必须排在最前，否则那段留白会落到
    // 屏幕中部、面板顶到状态栏下面。
    const bodyRule =
      /\[data-mobile="true"\]\s+\.settings-body\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(bodyRule).toMatch(/display:\s*contents/);

    // 同一选择器会有多条规则块（顶部安全区、flex-shrink），必须汇总全部声明再断言；
    // 只取第一条会漏掉 `flex-shrink`。
    const head = [
      ...css().matchAll(/\[data-mobile="true"\]\s+\.settings-header\s*\{([^}]*)\}/g),
    ]
      .map((m) => m[1])
      .join("\n");
    // 升为 flex item 后必须锁住高度，否则会被纵向 flex 压缩。
    expect(head).toMatch(/flex-shrink:\s*0/);
    // 旧机制必须彻底消失：留着 `order` 只会在没有 nav 的页面上造成误解。
    expect(css()).not.toMatch(/\[data-mobile="true"\]\s+\.settings-header\s*\{[^}]*order:/);
    expect(css()).not.toMatch(/\[data-mobile="true"\]\s+\.settings-nav\s*\{/);
  });


  it("keeps the settings inputs at 16px so iOS cannot auto-zoom on focus", () => {
    // 面板里的文本输入框是 14px（`text-sm`），低于 iOS 自动放大阈值 16px。`lockZoom`
    // 只禁手动捏合，挡不住这条自动放大——放大后页面不再贴合屏幕，每次滑动变成两轴
    // 平移。与侧栏搜索框那条同源、同理由。
    const rule =
      /\[data-mobile="true"\]\s+\.settings-panel\s+(?:input|select)[^{]*\{([^}]*)\}/.exec(
        css(),
      )?.[1] ?? "";
    expect(rule).toMatch(/font-size:\s*16px/);
  });

  it("only enlarges the settings close button on the phone", () => {
    // 手机端关闭按钮要 44px（Apple HIG）：遮罩被隐藏后它成了主要出口。但它必须
    // **条件化**——无条件 `size-11` 会把桌面那颗按钮从约 24px 撑到 44px，破坏
    // 「桌面逐字节不变」这条硬不变量（实测量测：桌面弹窗几何 800px 窗口下 560x420
    // 本应完全不变，按钮却是唯一被撑大的元素）。
    const src = readFileSync(`${dir}/components/SettingsDialog.tsx`, "utf8");
    expect(src).toMatch(/isMobile\s*\?\s*"flex size-11[^"]*"\s*:\s*"px-2"/);
  });

  it("keeps the scan overlay's exit inside the safe area", () => {
    // 扫码覆盖层是 `fixed inset-0`，头部（含唯一的「返回」按钮）若不自己补安全区，
    // 就会落到刘海/灵动岛底下——用户报的「扫码过程中没有返回按钮」。提示条同理
    // （`bottom-6` 贴底会被 Home Indicator 压住）。
    const bar =
      /\[data-mobile="true"\]\s+\.scan-overlay-bar\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(bar).toMatch(/padding-top:\s*max\(env\(safe-area-inset-top/);
    const alert =
      /\[data-mobile="true"\]\s+\.scan-overlay-alert\s*\{([^}]*)\}/.exec(css())?.[1] ?? "";
    expect(alert).toMatch(/bottom:\s*max\(env\(safe-area-inset-bottom/);
  });
});
