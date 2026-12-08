import type { ProbeExportSourceResult } from '../api/export'
import type { SearchBook } from '../types'
import {
  matchesSourceSwitchTitle,
  normalizeSourceSwitchAuthor,
  sourceCandidateKey,
} from './searchRank'

/** 单次一键智能探活最多测试的候选源数，严控请求预算避免并发风暴。 */
export const MAX_SMART_PROBE_CANDIDATES = 4

/** 智能探活并发上限（保持克制，防连环触发站点风控）。 */
export const SMART_PROBE_CONCURRENCY = 2

export interface SmartProbeBookContext {
  bookUrl: string
  origin: string
  name: string
  author?: string
}

export interface SmartProbeRecord {
  candidateKey: string
  candidate: SearchBook
  status: 'pending' | 'probing' | 'done' | 'error'
  result?: ProbeExportSourceResult
  error?: string
  score: number
}

function normalizeOrigin(origin?: string): string {
  return (origin || '').trim().replace(/\/+$/, '')
}

function normalizeText(value?: string): string {
  return (value || '').trim().toLowerCase()
}

/**
 * 身份与预算门：从候选源列表中筛出最值得探活的前 N 个候选（默认 4 个）。
 * - 剔除当前源与已禁用源；
 * - 剔除书名不匹配的候选；
 * - 优先同名同作者、带最新章信息，且按 candidateKey 去重。
 */
export function selectCandidatesForSmartProbe(
  book: SmartProbeBookContext,
  candidates: ReadonlyArray<SearchBook>,
  enabledOrigins: ReadonlySet<string> | null,
  maxCount = MAX_SMART_PROBE_CANDIDATES,
): SearchBook[] {
  const limit = Math.max(0, Math.floor(maxCount))
  if (limit === 0) return []

  const currentOrigin = normalizeOrigin(book.origin)
  const currentName = normalizeText(book.name)
  const currentAuthor = normalizeSourceSwitchAuthor(book.author)
  const seen = new Set<string>()
  const scored: Array<{ candidate: SearchBook; rank: number; index: number }> = []

  for (let i = 0; i < candidates.length; i += 1) {
    const item = candidates[i]!
    const originKey = normalizeOrigin(item.origin)
    if (!originKey || !item.bookUrl?.trim()) continue
    if (item.bookUrl === book.bookUrl && originKey === currentOrigin) continue
    if (enabledOrigins && !enabledOrigins.has(originKey)) continue
    if (!matchesSourceSwitchTitle(item.name, book.name)) continue

    const key = sourceCandidateKey(item)
    if (seen.has(key)) continue
    seen.add(key)

    const sameName = normalizeText(item.name) === currentName
    const sameAuthor = !!currentAuthor && normalizeSourceSwitchAuthor(item.author) === currentAuthor
    const hasLatest = !!(item.lastChapter && item.lastChapter.trim())
    const rank = (sameName ? 4 : 0) + (sameAuthor ? 4 : 0) + (hasLatest ? 1 : 0)
    scored.push({ candidate: item, rank, index: i })
  }

  scored.sort((a, b) => b.rank - a.rank || a.index - b.index)
  return scored.slice(0, limit).map((entry) => entry.candidate)
}

/**
 * 对单条探活结果打分：
 * - 只有 `reachable === true`（目录可用且抽检正文全通过）才会得到正推荐分；
 * - 结合目录章节覆盖度与响应耗时排序，缺章严重者自动降权。
 */
export function scoreProbedCandidate(
  result: ProbeExportSourceResult,
  referenceChapterCount = 0,
): number {
  if (!result.reachable || result.chapterCount <= 0 || result.passedCount <= 0) {
    return -1
  }
  let score = 1000
  if (referenceChapterCount > 0) {
    const ratio = result.chapterCount / referenceChapterCount
    if (ratio >= 0.95) score += 260
    else if (ratio >= 0.85) score += 200
    else if (ratio >= 0.65) score += 90
    else score -= 180
  } else {
    score += Math.min(200, Math.round(result.chapterCount / 5))
  }
  // 速度加权：越快分越高（上限 120 分）
  const speedBonus = Math.max(0, 120 - Math.round(result.latencyMs / 100))
  score += speedBonus
  // 正文字数加权：确保长正文略优于刚过 80 字门槛的短章
  score += Math.min(40, Math.round(result.sampleChars / 400))
  return score
}

/** 从已完成探活记录中选出综合分最高的健康推荐源；无达标项返回 null。 */
export function pickBestProbedCandidate(
  records: ReadonlyArray<SmartProbeRecord>,
): SmartProbeRecord | null {
  let best: SmartProbeRecord | null = null
  for (const record of records) {
    if (record.status !== 'done' || !record.result?.reachable || record.score < 0) continue
    if (!best || record.score > best.score) {
      best = record
    }
  }
  return best
}

/** 格式化探活徽标文案，供换源列表直观展示目录数、抽检结果与耗时。 */
export function formatProbeBadge(
  record: SmartProbeRecord,
  referenceChapterCount = 0,
): { text: string; tone: 'probing' | 'good' | 'warn' | 'bad' } {
  if (record.status === 'pending' || record.status === 'probing') {
    return { text: '正文探活中…', tone: 'probing' }
  }
  if (record.status === 'error') {
    return { text: `探活异常：${record.error || '请求失败'}`, tone: 'bad' }
  }
  const res = record.result
  if (!res) {
    return { text: '未探测', tone: 'warn' }
  }
  const sec = res.latencyMs >= 1000
    ? `${(res.latencyMs / 1000).toFixed(1)}s`
    : `${Math.max(1, res.latencyMs)}ms`
  if (res.reachable) {
    const sparse = referenceChapterCount > 0 && res.chapterCount < Math.floor(referenceChapterCount * 0.7)
    const chapterHint = sparse ? `${res.chapterCount}章(偏少)` : `${res.chapterCount}章`
    return {
      text: `可用 · ${chapterHint} · 抽检${res.passedCount}/${res.sampledCount} · ${sec}`,
      tone: sparse ? 'warn' : 'good',
    }
  }
  const reason = (res.reason || '不可用').trim()
  if (res.chapterCount > 0 && res.sampledCount > 0) {
    return {
      text: `不可用(${res.passedCount}/${res.sampledCount}) · ${reason}`,
      tone: 'bad',
    }
  }
  return { text: `不可用 · ${reason}`, tone: 'bad' }
}

/**
 * 带并发上限与取消信号的有界候选探活调度器。
 * 每完成一个候选即通过 `onUpdate` 推回最新状态；取消信号触发后不再派发新候选。
 */
export async function runBoundedSourceProbes(params: {
  candidates: ReadonlyArray<SearchBook>
  referenceChapterCount?: number
  concurrency?: number
  signal?: AbortSignal
  probe: (candidate: SearchBook) => Promise<ProbeExportSourceResult>
  onUpdate?: (record: SmartProbeRecord) => void
}): Promise<SmartProbeRecord[]> {
  const candidates = [...params.candidates]
  const referenceChapterCount = params.referenceChapterCount ?? 0
  const concurrency = Math.max(1, Math.min(params.concurrency ?? SMART_PROBE_CONCURRENCY, candidates.length || 1))
  const records: SmartProbeRecord[] = candidates.map((candidate) => ({
    candidateKey: sourceCandidateKey(candidate),
    candidate,
    status: 'pending',
    score: -1,
  }))
  if (records.length === 0) return records

  let cursor = 0
  const worker = async () => {
    while (cursor < records.length) {
      if (params.signal?.aborted) return
      const index = cursor
      cursor += 1
      const current = records[index]!
      const probingRecord: SmartProbeRecord = { ...current, status: 'probing' }
      records[index] = probingRecord
      params.onUpdate?.(probingRecord)
      try {
        const result = await params.probe(current.candidate)
        if (params.signal?.aborted) return
        const doneRecord: SmartProbeRecord = {
          ...current,
          status: 'done',
          result,
          score: scoreProbedCandidate(result, referenceChapterCount),
        }
        records[index] = doneRecord
        params.onUpdate?.(doneRecord)
      } catch (err: unknown) {
        if (params.signal?.aborted) return
        const message = err instanceof Error ? err.message : String(err || '探活失败')
        const errorRecord: SmartProbeRecord = {
          ...current,
          status: 'error',
          error: message,
          score: -1,
        }
        records[index] = errorRecord
        params.onUpdate?.(errorRecord)
      }
    }
  }

  await Promise.all(Array.from({ length: concurrency }, () => worker()))
  return records
}
