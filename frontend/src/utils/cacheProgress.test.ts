import { describe, expect, it } from 'vitest'
import {
  applyCancelRequestResult,
  applyNewlyCachedCount,
  cacheTaskProcessedPercent,
  shouldShowRescueBanner,
} from './cacheProgress'

describe('cacheProgress', () => {
  it('calculates processed percent strictly from processed / total', () => {
    expect(cacheTaskProcessedPercent({ total: 0, processed: 0 })).toBe(0)
    expect(cacheTaskProcessedPercent({ total: 543, processed: 0 })).toBe(0)
    expect(cacheTaskProcessedPercent({ total: 100, processed: 38 })).toBe(38)
    expect(cacheTaskProcessedPercent({ total: 10, processed: 15 })).toBe(100)
  })

  it('probe P5: keeps book cached coverage at 39->39->39->40 across overwrite, failure, and first-time success', () => {
    const base = 39
    const total = 582
    // 1. 覆写旧章成功 -> newlyCached 仍为 0 -> 覆盖数保持 39
    expect(applyNewlyCachedCount(base, 0, total)).toBe(39)
    // 2. 抓取失败 -> newlyCached 仍为 0 -> 覆盖数保持 39
    expect(applyNewlyCachedCount(base, 0, total)).toBe(39)
    // 3. 首次新增缺失章成功 -> newlyCached 为 1 -> 覆盖数涨到 40
    expect(applyNewlyCachedCount(base, 1, total)).toBe(40)
    // 4. 不超过总章数上限
    expect(applyNewlyCachedCount(580, 10, total)).toBe(582)
  })

  it('only shows rescue banner on circuit_open or local_error', () => {
    expect(shouldShowRescueBanner('circuit_open')).toBe(true)
    expect(shouldShowRescueBanner('local_error')).toBe(true)
    expect(shouldShowRescueBanner('completed')).toBe(false)
    expect(shouldShowRescueBanner('cancelled')).toBe(false)
    expect(shouldShowRescueBanner(null)).toBe(false)
  })

  it('keeps abort button retryable after cancel request failure and ignores stale taskId', () => {
    const running = {
      taskId: 'task-1',
      total: 100,
      cached: 39,
      initialCached: 39,
      success: 0,
      newlyCached: 0,
      failed: 2,
      processed: 2,
      stopping: false,
    }
    // 第一次取消请求网络失败（返回 null）-> stopping 必须保持 false，允许第二次点击再发取消
    const afterFail = applyCancelRequestResult(running, 'task-1', null)
    expect(afterFail?.stopping).toBe(false)

    // 后端未接受（cancelled: false）-> 同样不能永久锁死按钮
    const afterRejected = applyCancelRequestResult(running, 'task-1', { cancelled: false })
    expect(afterRejected?.stopping).toBe(false)

    // 迟到的旧任务响应不能把同 URL 新任务置成 stopping
    const newerTask = { ...running, taskId: 'task-2' }
    const afterStale = applyCancelRequestResult(newerTask, 'task-1', { cancelled: true })
    expect(afterStale?.stopping).toBe(false)

    // 匹配 taskId 且后端确认 cancelled: true -> 进入 stopping 状态
    const afterConfirmed = applyCancelRequestResult(newerTask, 'task-2', { cancelled: true })
    expect(afterConfirmed?.stopping).toBe(true)
  })
})
