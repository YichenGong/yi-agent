import { LOCAL_SLOT, type Slot } from "./slots";

/**
 * params for `thread/start`.
 *
 * 远端槽位（SSH 服务器）与本地一样**带 `cwd`**：连接建立后 `cwd` 是用户在那台
 * 机器上用目录选择器挑的真实远端目录（`fs/listDir` 浏览出来的绝对路径），在
 * 远端 `canonicalize` 得通。旧实现按槽位省略 `cwd`，那是「远端项目 = 中继会话、
 * 路径只属于本机」时代的规则；服务器模型下它反过来会让新建会话落进 ssh 会话
 * 自己的 `$HOME`，而不是用户明确选中的工作区。
 *
 * `cwd` 缺省时省略该字段，服务端退回 `cfg.workdir`。
 */
export function threadStartParams(cwd?: string): Record<string, string> {
  return cwd ? { cwd } : {};
}

/**
 * 这个槽位的路径是否属于**本机**文件系统。
 *
 * 只用来决定「能不能弹本机原生文件对话框」与「这个路径能不能进本机最近目录
 * 索引」。远端槽位的路径确实要作为 `cwd`/`workspace/add` 发出去，但它不是本机
 * 路径——调 `plugin-dialog` 只会让用户在本机磁盘上挑一个远端不存在的目录。
 */
export function usesLocalPaths(slot: Slot): boolean {
  return slot === LOCAL_SLOT;
}
