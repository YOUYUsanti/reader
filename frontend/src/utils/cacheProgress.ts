import type { CacheStopReason } from '../types'

export interface CacheTaskViewState {
  taskId?: string
  total: number
  cached: number
  initialCached: number
  success: number
  newlyCached: number
  failed: number
  processed: number
  stopping?: boolean
  /** 弹窗重开时从后端快照恢复的后台任务（无本地 SSE 订阅，可刷新或中断）。 */
  detached?: boolean
}

export interface CacheTaskOutcomeBanner {
  stopReason: CacheStopReason
  circuitReason: string
  newlyCached: number
  failed: number
  unattempted: number
}

/**
 * 计算本轮任务的「已处理进度」百分比（严格对应已取得终态结果的章节占比，不冒充已缓存率）。
 */
export function cacheTaskProcessedPercent(task: Pick<CacheTaskViewState, 'total' | 'processed'>): number {
  if (!task.total) return 0
  return Math.min(100, Math.round((Math.max(0, task.processed) / task.total) * 100))
}

/**
 * 计算整书覆盖增量：只有原先缺失章节首次成功落盘（`newlyCached`）才会增加书本已缓存数，
 * 覆写成功或失败均不虚增覆盖计数（探针 P5：`39 -> 39 -> 39 -> 40`）。
 */
export function applyNewlyCachedCount(
  baseBookCachedCount: number,
  newlyCached: number,
  totalChapterCount: number,
): number {
  const next = Math.max(0, baseBookCachedCount) + Math.max(0, newlyCached)
  return totalChapterCount > 0 ? Math.min(totalChapterCount, next) : next
}

/**
 * 判断该任务终态是否需要展示熔断/异常救生横幅。
 */
export function shouldShowRescueBanner(stopReason?: CacheStopReason | string | null): boolean {
  return stopReason === 'circuit_open' || stopReason === 'local_error'
}

/**
 * 取消请求返回后的状态转移：
 * - 只有后端确认 `cancelled === true` 且仍是同一任务（`taskId` 匹配）时，才置 `stopping: true`；
 * - 取消请求失败或被拒时保持 `stopping: false`，确保用户可立即重试点击「中断」；
 * - 迟到的旧任务响应不会改写同 URL 新任务的 `stopping` 状态。
 */
export function applyCancelRequestResult(
  current: CacheTaskViewState | undefined,
  expectedTaskId: string | undefined,
  result: { cancelled?: boolean } | null,
): CacheTaskViewState | undefined {
  if (!current) return undefined
  if (expectedTaskId && current.taskId && current.taskId !== expectedTaskId) {
    return current
  }
  if (result?.cancelled) {
    return { ...current, stopping: true }
  }
  return { ...current, stopping: false }
}
