/**
 * 非当前会话转录正文的驻留预算。
 *
 * 含当前正在查看的会话：也就是除它之外，最多再保留 5 个空闲会话的正文。
 * 桌面端已经具备 IndexedDB 正文快照与服务端 `thread/resume` / `thread/readItems`
 * 补齐能力，超出预算的空闲会话丢掉正文后可以透明重建，没必要把几十个会话的
 * 消息、工具输出、思考块一起钉在 JS 堆里。
 */
export const MAX_RESIDENT_TRANSCRIPTS = 6;

/**
 * 记录「谁最近被访问过」，并据此挑出该回收正文的会话。
 *
 * 纯逻辑、零 React / 零 DOM：它只决定淘汰名单，真正清 `Session` 的调用点在
 * `App.tsx`。用 `Set` 的插入顺序当 LRU 队列（`delete` + `add` 即移到队尾），
 * 不用时间戳——同一毫秒内的两次切换也必须分出先后。
 */
export class TranscriptResidencyTracker {
  /** 按最近访问排序的 id 集合；迭代顺序即 LRU 顺序（队首最旧）。 */
  private readonly recency = new Set<string>();

  /** 记为最近访问；已在队列中的先摘掉再放回队尾。 */
  touch(id: string): void {
    this.recency.delete(id);
    this.recency.add(id);
  }

  /** 忘掉某条会话：会话被删除，或它刚被淘汰，都不该再影响后续排序。 */
  forget(id: string): void {
    this.recency.delete(id);
  }

  /** 重置全部记录（切换槽位 / 断线重连后旧会话的记忆不再可信）。 */
  clear(): void {
    this.recency.clear();
  }

  /**
   * 返回应被淘汰的 id 列表，按「最旧 -> 最新」排列。
   *
   * 规则：
   * - 总数不超过 `maxResident` 时无事可做。
   * - 候选 = `residentIds` 中不在 `protectedIds` 里的会话，按 LRU 从旧到新。
   * - 从未 touch 过、却已驻留的会话（后台推送 / 预取加载进来的）视作最旧，
   *   排在所有 touch 过的会话之前。
   * - 受保护的会话无论多旧都绝不返回，即使它们自己就超过预算——超预算时宁可
   *   让总数留在预算之上，也不破坏正在运行 / 正在读取的会话。
   */
  selectEvictions(args: {
    residentIds: Iterable<string>;
    protectedIds: ReadonlySet<string>;
    maxResident?: number;
  }): string[] {
    const maxResident = args.maxResident ?? MAX_RESIDENT_TRANSCRIPTS;
    const resident = new Set(args.residentIds);
    let excess = resident.size - maxResident;
    if (excess <= 0) return [];

    // 「未 touch」按 residentIds 的传入顺序并列；「已 touch」按 LRU 队列顺序。
    const untouched: string[] = [];
    const touched: string[] = [];
    const listed = new Set<string>();
    for (const id of args.residentIds) {
      if (listed.has(id)) continue;
      listed.add(id);
      (this.recency.has(id) ? touched : untouched).push(id);
    }
    const touchedByRecency = [...this.recency].filter((id) => listed.has(id));

    const evicted: string[] = [];
    for (const id of [...untouched, ...touchedByRecency]) {
      if (excess <= 0) break;
      if (!args.protectedIds.has(id)) {
        evicted.push(id);
        excess -= 1;
      }
    }
    return evicted;
  }
}
