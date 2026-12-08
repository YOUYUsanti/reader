/**
 * 批量导出书籍弹窗的纯逻辑层。
 *
 * 与 Rust 后端 `src/api/commands/export.rs::parse_chapter_ranges` 保持一致的
 * 1-based 章节范围语法与校验语义，彻底抽离出可单测的纯函数：
 * - 章节范围解析、去重合并计数与防 NaN 底部摘要
 * - 搜索筛选态与全局勾选集的解耦操作
 * - 导出总进度百分比计算
 */

import { isLocalBook } from './localBook'
import type { CacheStopReason } from '../types'

export interface ExportableBook {
  bookUrl: string
  name: string
  origin?: string
  durChapterIndex?: number
}

export interface ExportDoneItem {
  bookUrl?: string
  name: string
  path: string
  meta?: string
  failedChapters?: number
}

export interface ExportFailedItem {
  bookUrl: string
  origin: string
  name: string
  error: string
  stopReason: CacheStopReason | null
  circuitReason: string | null
  cachedChapters: number | null
}

export interface SwitchedPendingRangeBook {
  bookUrl: string
  bookName: string
  sourceName: string
  range: string
}

export interface BookCacheStatusSummary {
  cachedChapterCount: number
  totalChapterCount: number
  failedCount?: number
}

export interface BookCacheBadge {
  label: string
  tone: 'local' | 'ready' | 'partial' | 'empty'
}

export interface SelectedCacheSummary {
  onlineBookCount: number
  uncachedBookCount: number
  knownMissingChapters: number
  unknownTocBookCount: number
}

export interface ChapterRangeSegment {
  /** 1-based 起始章号（>= 1）。 */
  start: number
  /** 1-based 结束章号（>= start）；为 null 表示开放到末尾（如 `10-`）。 */
  end: number | null
}

export type ChapterRangeParseResult =
  | { valid: true; segments: ChapterRangeSegment[] }
  | { valid: false; error: string }

export type BookChapterEstimate =
  | { kind: 'all' }
  | { kind: 'exact'; count: number }
  | { kind: 'open'; openStart: number }
  | { kind: 'invalid' }

export type ExportRangesValidation =
  | { valid: true; ranges: Record<string, string> }
  | { valid: false; error: string }

const RANGE_PART_RE = /^(\d+)(?:[-~](\d*))?$/
const RANGE_SPLIT_RE = /[,，\s]+/

/** 解析单本书的 1-based 章节范围表达式（留空表示全部章节）。 */
export function parseChapterRangeSegments(raw: string): ChapterRangeParseResult {
  const trimmed = raw.trim()
  if (!trimmed) {
    return { valid: true, segments: [] }
  }

  const parts = trimmed.split(RANGE_SPLIT_RE).filter(Boolean)
  const segments: ChapterRangeSegment[] = []

  for (const part of parts) {
    const match = RANGE_PART_RE.exec(part)
    if (!match) {
      return { valid: false, error: '章节范围格式不正确，请使用如 1-50,80' }
    }
    const start = Number(match[1])
    if (!Number.isSafeInteger(start) || start < 1) {
      return { valid: false, error: '章节序号需从 1 开始' }
    }

    const hasSeparator = part.includes('-') || part.includes('~')
    if (!hasSeparator) {
      segments.push({ start, end: start })
      continue
    }

    const endRaw = match[2] ?? ''
    if (!endRaw) {
      segments.push({ start, end: null })
      continue
    }

    const end = Number(endRaw)
    if (!Number.isSafeInteger(end) || end < 1) {
      return { valid: false, error: '章节序号需从 1 开始' }
    }
    if (end < start) {
      return { valid: false, error: `章节区间无效（${part}），起始章不能大于结束章` }
    }
    segments.push({ start, end })
  }

  return { valid: true, segments }
}

/** 校验单本书的章节范围是否合法（空串合法，表示导出全部章节）。 */
export function isValidChapterRange(raw: string): boolean {
  return parseChapterRangeSegments(raw).valid
}

/** 合并重叠/相邻的闭区间并返回唯一章节总数。 */
function countMergedClosedSegments(segments: ReadonlyArray<{ start: number; end: number }>): number {
  if (segments.length === 0) return 0
  const sorted = [...segments].sort((a, b) => a.start - b.start || a.end - b.end)
  let total = 0
  let curStart = sorted[0]!.start
  let curEnd = sorted[0]!.end

  for (let i = 1; i < sorted.length; i += 1) {
    const seg = sorted[i]!
    if (seg.start <= curEnd + 1) {
      if (seg.end > curEnd) curEnd = seg.end
    } else {
      total += curEnd - curStart + 1
      curStart = seg.start
      curEnd = seg.end
    }
  }
  total += curEnd - curStart + 1
  return total
}

/**
 * 估算单本书按当前表达式选中的章节类型与数量。
 *
 * 与旧版 `countSelectedChapters()` 返回 `'全部' | number` 导致 `Number('全部') => NaN`
 * 不同，这里返回判别联合类型，上层汇总时绝不可能出现 `NaN`。
 */
export function estimateBookChapterSelection(raw: string): BookChapterEstimate {
  const parsed = parseChapterRangeSegments(raw)
  if (!parsed.valid) return { kind: 'invalid' }
  if (parsed.segments.length === 0) return { kind: 'all' }

  const openStarts: number[] = []
  const closed: Array<{ start: number; end: number }> = []
  for (const seg of parsed.segments) {
    if (seg.end === null) openStarts.push(seg.start)
    else closed.push({ start: seg.start, end: seg.end })
  }

  if (openStarts.length > 0) {
    return { kind: 'open', openStart: Math.min(...openStarts) }
  }
  return { kind: 'exact', count: countMergedClosedSegments(closed) }
}

/** 校验全部已选书籍的章节范围，仅输出非空范围传给后端 `export_books_sse`。 */
export function validateExportRanges(
  selectedBooks: ReadonlyArray<ExportableBook>,
  chapterRanges: Readonly<Record<string, string>>,
): ExportRangesValidation {
  const ranges: Record<string, string> = {}
  for (const book of selectedBooks) {
    const value = (chapterRanges[book.bookUrl] || '').trim()
    if (!value) continue
    const parsed = parseChapterRangeSegments(value)
    if (!parsed.valid) {
      return { valid: false, error: parsed.error }
    }
    ranges[book.bookUrl] = value
  }
  return { valid: true, ranges }
}

/** 生成弹窗底部状态摘要（杜绝 `约 NaN 章`）。 */
export function formatExportSummary(
  selectedBooks: ReadonlyArray<ExportableBook>,
  chapterRanges: Readonly<Record<string, string>>,
): string {
  const count = selectedBooks.length
  if (count === 0) return '未选择书籍'

  let allCount = 0
  let openCount = 0
  let exactBookCount = 0
  let exactChapterSum = 0

  for (const book of selectedBooks) {
    const estimate = estimateBookChapterSelection(chapterRanges[book.bookUrl] || '')
    if (estimate.kind === 'invalid') return '章节范围有误'
    if (estimate.kind === 'all') {
      allCount += 1
    } else if (estimate.kind === 'open') {
      openCount += 1
    } else {
      exactBookCount += 1
      exactChapterSum += estimate.count
    }
  }

  if (allCount === count) return `${count} 本书 · 全部章节`
  if (exactBookCount === count) return `${count} 本书 · 约 ${exactChapterSum} 章`
  if (openCount === count) return `${count} 本书 · 从指定章至末尾`
  if (exactChapterSum > 0) return `${count} 本书 · 已指定 ${exactChapterSum} 章 + 其余全部`
  return `${count} 本书 · 全部及剩余章节`
}

/** 生成「从当前进度起」的 1-based 开放范围表达式（如 `11-`）。 */
export function buildFromCurrentProgressRange(book: ExportableBook): string {
  return `${Math.max(1, (book.durChapterIndex ?? 0) + 1)}-`
}

/** 切换单本书的勾选状态，返回新的 Set（不原地修改入参）。 */
export function toggleBookSelection(selectedUrls: ReadonlySet<string>, bookUrl: string): Set<string> {
  const next = new Set(selectedUrls)
  if (next.has(bookUrl)) next.delete(bookUrl)
  else next.add(bookUrl)
  return next
}

/**
 * 全选或全选当前搜索匹配项：
 * - 无搜索词：全选书架全部书籍；
 * - 有搜索词：将当前可见匹配项并入已选集合，不丢失被筛选隐藏的已选书籍。
 */
export function selectVisibleOrAllBooks(
  selectedUrls: ReadonlySet<string>,
  allBooks: ReadonlyArray<ExportableBook>,
  visibleBooks: ReadonlyArray<ExportableBook>,
  hasSearchQuery: boolean,
): Set<string> {
  if (!hasSearchQuery) {
    return new Set(allBooks.map((book) => book.bookUrl))
  }
  const next = new Set(selectedUrls)
  for (const book of visibleBooks) {
    next.add(book.bookUrl)
  }
  return next
}

/** 清理已不在勾选集中的章节范围键。 */
export function pruneChapterRanges(
  chapterRanges: Record<string, string>,
  selectedUrls: ReadonlySet<string>,
): void {
  for (const key of Object.keys(chapterRanges)) {
    if (!selectedUrls.has(key)) {
      delete chapterRanges[key]
    }
  }
}

/** 计算导出弹窗整体进度百分比（0..100）。 */
export function calcExportProgressPercent(params: {
  exportBookTotal: number
  selectedBookCount: number
  finishedBookCount: number
  doneChapterCount: number
  chapterTotal: number
}): number {
  const total = params.exportBookTotal || params.selectedBookCount || 1
  const chapterPart = params.chapterTotal > 0
    ? Math.min(1, Math.max(0, params.doneChapterCount / params.chapterTotal))
    : 0
  return Math.min(100, Math.max(0, Math.round(((params.finishedBookCount + chapterPart) / total) * 100)))
}

/** 归一化系统目录选择框返回值，取消或空串时返回 null。 */
export function normalizePickedExportFolder(
  selected: string | string[] | null | undefined,
): string | null {
  const raw = Array.isArray(selected) ? selected[0] : selected
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  return trimmed.length > 0 ? trimmed : null
}

export type ExportProgressStage = '' | 'toc' | 'downloading' | 'retrying' | 'content' | 'writing'

/** 生成单本书在导出列表中的缓存状态徽标。 */
export function formatBookCacheBadge(
  book: ExportableBook,
  status?: BookCacheStatusSummary | null,
): BookCacheBadge {
  if (isLocalBook({ origin: book.origin ?? '', bookUrl: book.bookUrl })) {
    return { label: '本地书', tone: 'local' }
  }
  if (!status) {
    return { label: '未下载', tone: 'empty' }
  }
  const cached = Math.max(0, status.cachedChapterCount)
  const total = Math.max(0, status.totalChapterCount)
  if (total > 0 && cached >= total) {
    return { label: '已下载', tone: 'ready' }
  }
  if (cached > 0 && total > 0) {
    return { label: `已下 ${cached}/${total}`, tone: 'partial' }
  }
  if (cached > 0) {
    return { label: `已下 ${cached} 章`, tone: 'partial' }
  }
  return { label: '未下载', tone: 'empty' }
}

/** 统计已选书籍中的在线书待下载情况，供导出设置卡片提示。 */
export function summarizeSelectedCacheNeeds(
  selectedBooks: ReadonlyArray<ExportableBook>,
  cacheMap: ReadonlyMap<string, BookCacheStatusSummary>,
): SelectedCacheSummary {
  let onlineBookCount = 0
  let uncachedBookCount = 0
  let knownMissingChapters = 0
  let unknownTocBookCount = 0

  for (const book of selectedBooks) {
    if (isLocalBook({ origin: book.origin ?? '', bookUrl: book.bookUrl })) {
      continue
    }
    onlineBookCount += 1
    const status = cacheMap.get(book.bookUrl)
    if (!status || status.totalChapterCount <= 0) {
      uncachedBookCount += 1
      unknownTocBookCount += 1
      continue
    }
    const missing = Math.max(0, status.totalChapterCount - status.cachedChapterCount)
    if (missing > 0) {
      uncachedBookCount += 1
      knownMissingChapters += missing
    }
  }

  return {
    onlineBookCount,
    uncachedBookCount,
    knownMissingChapters,
    unknownTocBookCount,
  }
}

/** 生成导出弹窗进度页顶部阶段标题。 */
export function resolveExportStageTitle(stage?: ExportProgressStage): string {
  switch (stage) {
    case 'toc':
      return '正在解析目录'
    case 'downloading':
      return '正在自动下载缺失章节'
    case 'retrying':
      return '正在自动重试失败章节'
    case 'content':
      return '正在读取本地正文'
    case 'writing':
      return '正在写入导出文件'
    default:
      return '正在导出'
  }
}

/** 生成导出进度条下方的可读阶段提示，区分未收到后端 ACK 与真实后端阶段。 */
export function resolveExportProgressHint(params: {
  chapterTotal: number
  chapterTitle: string
  stage?: ExportProgressStage
  downloadedCount?: number
  missingCount?: number
  failedChapters?: number
  cancelling?: boolean
}): string {
  if (params.cancelling) return '正在取消导出…'
  const title = params.chapterTitle.trim()
  const failedSuffix = (params.failedChapters ?? 0) > 0
    ? `（${params.failedChapters} 章失败）`
    : ''
  if (params.stage === 'downloading') {
    const missing = params.missingCount ?? 0
    const downloaded = params.downloadedCount ?? 0
    if (missing > 0 && downloaded > 0 && title) {
      return `已补下 ${downloaded}/${missing} 章 · ${title}${failedSuffix}`
    }
    if (title) return `${title}${failedSuffix}`
    return missing > 0
      ? `正在自动下载缺失章节（${downloaded}/${missing}）…${failedSuffix}`
      : `正在自动下载缺失章节…${failedSuffix}`
  }
  if (params.stage === 'retrying') {
    if (title) return `重试补漏 · ${title}${failedSuffix}`
    return `正在自动重试失败章节…${failedSuffix}`
  }
  if (title) return `${title}${failedSuffix}`
  if (params.stage === 'toc') return '正在解析书籍目录…'
  if (params.stage === 'writing') return `正在写入导出文件…${failedSuffix}`
  if (params.stage === 'content' || params.chapterTotal > 0) {
    return `正在抓取章节正文…${failedSuffix}`
  }
  return '正在启动导出任务…'
}

/** 构造导出终态 Toast 文案与级别，区分取消、自动补下、跳过未缓存、部分章节失败与整书失败。 */
export function formatExportCompletionMessage(payload: {
  succeeded?: number
  failed?: number
  failedChapters?: number
  downloadedChapters?: number
  skippedUncached?: number
  folder?: string
  cancelled?: boolean
}): { text: string; type: 'success' | 'warning' | 'error' } {
  const ok = payload.succeeded ?? 0
  const fail = payload.failed ?? 0
  const failedChapters = payload.failedChapters ?? 0
  const downloadedChapters = payload.downloadedChapters ?? 0
  const skippedUncached = payload.skippedUncached ?? 0
  const folder = payload.folder ?? ''

  if (payload.cancelled) {
    return {
      text: ok > 0 ? `已取消导出（已完成 ${ok} 本）` : '已取消导出',
      type: 'warning',
    }
  }
  if (fail > 0) {
    return {
      text: `成功 ${ok} 本，失败 ${fail} 本`,
      type: ok > 0 ? 'warning' : 'error',
    }
  }
  if (failedChapters > 0) {
    return {
      text: `已导出 ${ok} 本到: ${folder}（${failedChapters} 章抓取失败已留空）`,
      type: 'warning',
    }
  }
  if (skippedUncached > 0) {
    return {
      text: `已导出 ${ok} 本到: ${folder}（仅导出已缓存章节，跳过 ${skippedUncached} 章未下载）`,
      type: 'warning',
    }
  }
  if (downloadedChapters > 0) {
    return {
      text: `已导出 ${ok} 本到: ${folder}（自动下载 ${downloadedChapters} 章）`,
      type: 'success',
    }
  }
  return {
    text: `已导出 ${ok} 本到: ${folder}`,
    type: 'success',
  }
}

const VALID_STOP_REASONS = new Set<CacheStopReason>([
  'completed',
  'cancelled',
  'circuit_open',
  'local_error',
])

/** 规整后端 `book_failed` SSE 载荷，严格提取结构化停因字段，绝不依赖文案正则猜原因。 */
export function normalizeExportFailedPayload(
  payload: {
    bookIndex?: number
    bookName?: string
    bookUrl?: string
    origin?: string
    error?: string
    stopReason?: string | null
    circuitReason?: string | null
    cachedChapters?: number | null
  },
  fallbackBook?: ExportableBook | null,
): ExportFailedItem {
  const rawStop = typeof payload.stopReason === 'string' ? payload.stopReason : null
  const stopReason = rawStop && VALID_STOP_REASONS.has(rawStop as CacheStopReason)
    ? (rawStop as CacheStopReason)
    : null
  const cachedChapters = typeof payload.cachedChapters === 'number' && Number.isFinite(payload.cachedChapters)
    ? Math.max(0, Math.floor(payload.cachedChapters))
    : null
  const circuitReason = typeof payload.circuitReason === 'string' && payload.circuitReason.trim()
    ? payload.circuitReason.trim()
    : null
  return {
    bookUrl: (payload.bookUrl || fallbackBook?.bookUrl || '').trim(),
    origin: (payload.origin || fallbackBook?.origin || '').trim(),
    name: (payload.bookName || fallbackBook?.name || '未命名书籍').trim(),
    error: (payload.error || '导出失败').trim(),
    stopReason,
    circuitReason,
    cachedChapters,
  }
}

/**
 * 判定某条导出失败是否可安全展示「原地换书源」救生入口：
 * - 必须为桌面端；
 * - 必须具有有效 `bookUrl` 且不是本地书籍；
 * - 必须由后端结构化标记为 `circuit_open`（`local_error` 或未知普通错不误导换源）。
 */
export function isRecoverableExportSourceError(
  item: Pick<ExportFailedItem, 'bookUrl' | 'origin' | 'stopReason'>,
  isDesktop: boolean,
  shelfBook?: Pick<ExportableBook, 'bookUrl' | 'origin'> | null,
): boolean {
  if (!isDesktop) return false
  if (item.stopReason !== 'circuit_open') return false
  const effectiveUrl = shelfBook?.bookUrl || item.bookUrl
  const effectiveOrigin = shelfBook?.origin || item.origin
  if (!effectiveUrl) return false
  return !isLocalBook({ origin: effectiveOrigin, bookUrl: effectiveUrl })
}

/** 计算失败书可立即走「仅导出已缓存」落盘的已缓存章数。 */
export function resolveFailedBookCachedCount(
  item: Pick<ExportFailedItem, 'cachedChapters'>,
  cacheStatus?: BookCacheStatusSummary | null,
): number {
  if (typeof item.cachedChapters === 'number' && item.cachedChapters >= 0) {
    return item.cachedChapters
  }
  return Math.max(0, cacheStatus?.cachedChapterCount ?? 0)
}

/**
 * 原地换源成功后，把导出弹窗的选中集与章节范围从旧 `bookUrl` 无损迁到新 `bookUrl`：
 * - 保留其他已选书籍与范围；
 * - 若新旧 URL 不同，迁移勾选状态与章节范围（不把旧缓存计数带到新源）。
 */
export function migrateExportStateAfterSourceSwitch(params: {
  selectedUrls: ReadonlySet<string>
  chapterRanges: Readonly<Record<string, string>>
  oldBookUrl: string
  newBookUrl: string
}): {
  selectedUrls: Set<string>
  chapterRanges: Record<string, string>
  hadCustomRange: boolean
} {
  const nextSelected = new Set(params.selectedUrls)
  const nextRanges: Record<string, string> = { ...params.chapterRanges }
  const oldRange = (nextRanges[params.oldBookUrl] || '').trim()
  const hadCustomRange = oldRange.length > 0

  if (params.oldBookUrl !== params.newBookUrl) {
    if (nextSelected.has(params.oldBookUrl)) {
      nextSelected.delete(params.oldBookUrl)
    }
    nextSelected.add(params.newBookUrl)
    if (params.oldBookUrl in nextRanges) {
      delete nextRanges[params.oldBookUrl]
    }
    if (hadCustomRange) {
      nextRanges[params.newBookUrl] = oldRange
    }
  } else {
    nextSelected.add(params.newBookUrl)
  }

  return {
    selectedUrls: nextSelected,
    chapterRanges: nextRanges,
    hadCustomRange,
  }
}

/**
 * 在发起单书重导或全新批量导出时维护「已换源待确认自定义范围」列表：
 * - `preserveExistingResults = true`：仅消费本次实际重导书对应的待确认项，绝不误清其他书的待确认任务；
 * - `preserveExistingResults = false`：全新批量导出时清空旧待确认项。
 */
export function updateSwitchedPendingBooksForBatch(
  pendingBooks: ReadonlyArray<SwitchedPendingRangeBook>,
  retryBookUrls: ReadonlySet<string>,
  preserveExistingResults: boolean,
): SwitchedPendingRangeBook[] {
  if (!preserveExistingResults) return []
  return pendingBooks.filter((entry) => !retryBookUrls.has(entry.bookUrl))
}

/**
 * 为「已换源待确认自定义范围」的单书重导构造并校验章节范围映射：
 * - `clearRange = true`：导出全部章节（返回空范围）；
 * - `clearRange = false`：严格使用用户确认卡片上展示的 `pending.range`，即使左侧勾选曾被取消也不会退化成导全书。
 */
export function buildSwitchedPendingRetryRanges(
  book: ExportableBook,
  pending: SwitchedPendingRangeBook,
  clearRange: boolean,
): ExportRangesValidation {
  if (clearRange) {
    return { valid: true, ranges: {} }
  }
  const confirmedRange = pending.range.trim()
  if (!confirmedRange) {
    return { valid: true, ranges: {} }
  }
  return validateExportRanges([book], { [book.bookUrl]: confirmedRange })
}
