/**
 * 桌面壳右键菜单守卫。
 *
 * WebView2 默认在页面任何位置弹出浏览器的「后退 / 刷新 / 打印 / 检查」菜单；
 * 桌面应用里那是一组对用户没有意义的选项。真桌面应用的惯例是只在**可以输入
 * 或选中文本**的地方保留原生菜单（粘贴 / 全选 / 复制），其余区域什么都不弹。
 *
 * 调用方在**所有** Tauri 桌面壳安装本守卫（`isTauriRuntime()`，含 Windows
 * WebView2 与 macOS WKWebView）——WKWebView 下同样不想要这套浏览器菜单，故
 * 不是 Windows 专属逻辑。本模块自身不判平台，保持纯逻辑可测。
 */

/** 读屏/输入类元素：在这些地方右键必须保留原生菜单（粘贴/拼写检查）。 */
function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA") return true;
  // `isContentEditable` 会沿祖先链判断，命中 `contenteditable` 宿主及其后代；
  // `contenteditable="false"` 的子树不算可编辑（浏览器也是这个口径）。某些宿主
  // （jsdom 的离屏节点）不维护 `isContentEditable`，故沿祖先链显式查属性作主判据。
  for (let el: HTMLElement | null = target; el; el = el.parentElement) {
    const attr = el.getAttribute("contenteditable");
    if (attr !== null) {
      const v = attr.trim().toLowerCase();
      return v !== "false" && v !== "off";
    }
  }
  return target.isContentEditable === true;
}

/**
 * 这次右键是否应该放行原生菜单。
 *
 * 放行的两种情形：目标本身是可编辑元素，或页面上有一段非空选区（用户选字后
 * 右键多半想要「复制」）。纯空白选区等同没有选区——拖选过后的空选区不该让
 * 整页右键菜单漏出来。
 */
export function allowsNativeContextMenu(
  target: EventTarget | null,
  selectionText: string,
): boolean {
  if (isEditableTarget(target)) return true;
  return selectionText.trim().length > 0;
}

/** 守卫需要的宿主形状：只取 `getSelection`，测试可注入最小替身。 */
export interface ContextMenuHost {
  getSelection?: () => Selection | null;
}

/**
 * 在 `doc` 上安装全局 `contextmenu` 守卫，返回卸载函数。
 *
 * 选区读取经 `host.getSelection`：某些嵌入宿主没有或会抛错，故 `try/catch`
 * 兜底——拿不到选区按「无选区」处理，普通区域照样拦下菜单，不能因此崩掉。
 */
export function installContextMenuGuard(
  doc: Document,
  host: ContextMenuHost | Window = doc.defaultView ?? { getSelection: () => doc.getSelection() },
): () => void {
  const handler = (event: Event) => {
    let selectionText = "";
    try {
      selectionText = host.getSelection?.()?.toString() ?? "";
    } catch {
      selectionText = "";
    }
    if (!allowsNativeContextMenu(event.target, selectionText)) {
      event.preventDefault();
    }
  };
  doc.addEventListener("contextmenu", handler);
  return () => doc.removeEventListener("contextmenu", handler);
}
