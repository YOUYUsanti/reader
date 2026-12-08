import { invokeEnvelope } from './invoke'
import { isTauriRuntime } from './transport'

export interface ProbeExportSourceResult {
  reachable: boolean
  chapterCount: number
  sampledCount: number
  passedCount: number
  firstChapterTitle?: string | null
  lastChapterTitle?: string | null
  latencyMs: number
  sampleChars: number
  reason?: string | null
}

/**
 * 导出换源前的只读候选源探活：
 * 仅拉取候选源详情、纯内存目录并抽检 1~2 章正文（拒绝非 2xx、不写本地缓存、不改书架）。
 */
export function probeExportSourceCandidate(params: {
  bookUrl: string
  bookSourceUrl: string
  sampleCount?: number
}): Promise<ProbeExportSourceResult> {
  if (!isTauriRuntime()) {
    return Promise.resolve({
      reachable: false,
      chapterCount: 0,
      sampledCount: 0,
      passedCount: 0,
      latencyMs: 0,
      sampleChars: 0,
      reason: '仅桌面端支持候选书源正文探活',
    })
  }
  return invokeEnvelope<ProbeExportSourceResult>('probe_export_source_candidate', {
    req: params,
  })
}
