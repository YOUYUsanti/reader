import { describe, expect, it } from 'vitest'
import {
  buildFromCurrentProgressRange,
  buildSwitchedPendingRetryRanges,
  calcExportProgressPercent,
  estimateBookChapterSelection,
  formatBookCacheBadge,
  formatExportCompletionMessage,
  formatExportSummary,
  isRecoverableExportSourceError,
  isValidChapterRange,
  migrateExportStateAfterSourceSwitch,
  normalizeExportFailedPayload,
  normalizePickedExportFolder,
  parseChapterRangeSegments,
  pruneChapterRanges,
  resolveExportProgressHint,
  resolveExportStageTitle,
  resolveFailedBookCachedCount,
  selectVisibleOrAllBooks,
  summarizeSelectedCacheNeeds,
  toggleBookSelection,
  updateSwitchedPendingBooksForBatch,
  validateExportRanges,
} from './exportBooks'

function book(name: string, extra: Partial<{ bookUrl: string; durChapterIndex: number }> = {}) {
  return {
    bookUrl: extra.bookUrl ?? `url:${name}`,
    name,
    durChapterIndex: extra.durChapterIndex,
  }
}

describe('parseChapterRangeSegments & isValidChapterRange', () => {
  it('留空或纯空白表示全部章节且合法', () => {
    expect(parseChapterRangeSegments('')).toEqual({ valid: true, segments: [] })
    expect(parseChapterRangeSegments('   ')).toEqual({ valid: true, segments: [] })
    expect(isValidChapterRange('')).toBe(true)
  })

  it('支持单章、闭区间、开放区间、中文逗号和波浪号', () => {
    expect(parseChapterRangeSegments('1-50, 80，100~120 130-')).toEqual({
      valid: true,
      segments: [
        { start: 1, end: 50 },
        { start: 80, end: 80 },
        { start: 100, end: 120 },
        { start: 130, end: null },
      ],
    })
  })

  it('拒绝 0、逆序区间与非法字符（与 Rust 后端保持一致）', () => {
    expect(isValidChapterRange('0')).toBe(false)
    expect(isValidChapterRange('0-10')).toBe(false)
    expect(isValidChapterRange('50-10')).toBe(false)
    expect(isValidChapterRange('10~5')).toBe(false)
    expect(isValidChapterRange('abc')).toBe(false)
    expect(isValidChapterRange('1-2-3')).toBe(false)
    expect(isValidChapterRange('-10')).toBe(false)
  })
})

describe('estimateBookChapterSelection', () => {
  it('合并重叠与相邻区间，不重复计数', () => {
    expect(estimateBookChapterSelection('1-50, 20-60, 61, 80')).toEqual({
      kind: 'exact',
      count: 62,
    })
  })

  it('空串返回 all，开放区间返回 open', () => {
    expect(estimateBookChapterSelection('')).toEqual({ kind: 'all' })
    expect(estimateBookChapterSelection('10-')).toEqual({ kind: 'open', openStart: 10 })
    expect(estimateBookChapterSelection('1-5, 10-')).toEqual({ kind: 'open', openStart: 10 })
  })

  it('非法表达式返回 invalid', () => {
    expect(estimateBookChapterSelection('50-10')).toEqual({ kind: 'invalid' })
  })
})

describe('formatExportSummary（彻底消除 NaN）', () => {
  const b1 = book('书一')
  const b2 = book('书二')

  it('未选书与有非法范围时给出清晰提示', () => {
    expect(formatExportSummary([], {})).toBe('未选择书籍')
    expect(formatExportSummary([b1], { [b1.bookUrl]: '50-10' })).toBe('章节范围有误')
  })

  it('全留空时显示全部章节，绝不显示 约 NaN 章', () => {
    expect(formatExportSummary([b1], {})).toBe('1 本书 · 全部章节')
    expect(formatExportSummary([b1, b2], {})).toBe('2 本书 · 全部章节')
  })

  it('全部为闭区间时合并去重显示约 N 章', () => {
    expect(
      formatExportSummary([b1, b2], {
        [b1.bookUrl]: '1-50, 40-55',
        [b2.bookUrl]: '10',
      }),
    ).toBe('2 本书 · 约 56 章')
  })

  it('混选留空（全部章节）与手填范围时给出明确合并文案而非 NaN', () => {
    const summary = formatExportSummary([b1, b2], {
      [b1.bookUrl]: '1-50',
      [b2.bookUrl]: '',
    })
    expect(summary).toBe('2 本书 · 已指定 50 章 + 其余全部')
    expect(summary).not.toContain('NaN')
  })

  it('开放区间与留空混选时不出现 NaN', () => {
    expect(formatExportSummary([b1], { [b1.bookUrl]: '11-' })).toBe('1 本书 · 从指定章至末尾')
    expect(
      formatExportSummary([b1, b2], { [b1.bookUrl]: '11-', [b2.bookUrl]: '' }),
    ).toBe('2 本书 · 全部及剩余章节')
  })
})

describe('validateExportRanges & selection helpers', () => {
  const b1 = book('败犬女主', { durChapterIndex: 10 })
  const b2 = book('红温型上单', { durChapterIndex: 0 })
  const b3 = book('怪谈游戏')

  it('validateExportRanges 只保留非空合法范围并忽略未选书籍', () => {
    expect(
      validateExportRanges([b1, b2], {
        [b1.bookUrl]: ' 1-50 ',
        [b2.bookUrl]: '   ',
        [b3.bookUrl]: 'invalid-but-unselected',
      }),
    ).toEqual({
      valid: true,
      ranges: { [b1.bookUrl]: '1-50' },
    })
  })

  it('buildFromCurrentProgressRange 转为 1-based 开放区间', () => {
    expect(buildFromCurrentProgressRange(b1)).toBe('11-')
    expect(buildFromCurrentProgressRange(b2)).toBe('1-')
    expect(buildFromCurrentProgressRange(b3)).toBe('1-')
  })

  it('搜索筛选态全选匹配项不丢已隐藏的勾选', () => {
    const initial = new Set([b1.bookUrl])
    const merged = selectVisibleOrAllBooks(initial, [b1, b2, b3], [b2], true)
    expect([...merged]).toEqual([b1.bookUrl, b2.bookUrl])

    const all = selectVisibleOrAllBooks(initial, [b1, b2, b3], [b2], false)
    expect([...all]).toEqual([b1.bookUrl, b2.bookUrl, b3.bookUrl])
  })

  it('toggleBookSelection 与 pruneChapterRanges 保持状态一致', () => {
    const toggledOn = toggleBookSelection(new Set(), b1.bookUrl)
    expect(toggledOn.has(b1.bookUrl)).toBe(true)
    const toggledOff = toggleBookSelection(toggledOn, b1.bookUrl)
    expect(toggledOff.has(b1.bookUrl)).toBe(false)

    const ranges: Record<string, string> = { [b1.bookUrl]: '1-5', [b2.bookUrl]: '6-10' }
    pruneChapterRanges(ranges, new Set([b2.bookUrl]))
    expect(ranges).toEqual({ [b2.bookUrl]: '6-10' })
  })

  it('calcExportProgressPercent 钳位在 0..100', () => {
    expect(
      calcExportProgressPercent({
        exportBookTotal: 2,
        selectedBookCount: 2,
        finishedBookCount: 1,
        doneChapterCount: 5,
        chapterTotal: 10,
      }),
    ).toBe(75)
    expect(
      calcExportProgressPercent({
        exportBookTotal: 1,
        selectedBookCount: 1,
        finishedBookCount: 2,
        doneChapterCount: 0,
        chapterTotal: 0,
      }),
    ).toBe(100)
  })
})

describe('normalizePickedExportFolder & resolveExportProgressHint', () => {
  it('正确归一化单选/数组/取消/空白目录路径', () => {
    expect(normalizePickedExportFolder('C:\\Exports\\Books')).toBe('C:\\Exports\\Books')
    expect(normalizePickedExportFolder('  D:/Books  ')).toBe('D:/Books')
    expect(normalizePickedExportFolder(['E:/Out', 'E:/Other'])).toBe('E:/Out')
    expect(normalizePickedExportFolder(null)).toBeNull()
    expect(normalizePickedExportFolder(undefined)).toBeNull()
    expect(normalizePickedExportFolder([])).toBeNull()
    expect(normalizePickedExportFolder('   ')).toBeNull()
  })

  it('区分启动中、目录解析、正文抓取、写出、失败章节计数及取消态提示', () => {
    expect(resolveExportProgressHint({ chapterTotal: 0, chapterTitle: '' })).toBe('正在启动导出任务…')
    expect(resolveExportProgressHint({ chapterTotal: 0, chapterTitle: '', stage: 'toc' })).toBe('正在解析书籍目录…')
    expect(resolveExportProgressHint({ chapterTotal: 582, chapterTitle: '', stage: 'content' })).toBe('正在抓取章节正文…')
    expect(resolveExportProgressHint({ chapterTotal: 582, chapterTitle: '', stage: 'writing', failedChapters: 2 })).toBe('正在写入导出文件…（2 章失败）')
    expect(resolveExportProgressHint({ chapterTotal: 582, chapterTitle: '第1章 开场', failedChapters: 1 })).toBe('第1章 开场（1 章失败）')
    expect(resolveExportProgressHint({ chapterTotal: 582, chapterTitle: '第1章 开场', cancelling: true })).toBe('正在取消导出…')
  })

  it('正确格式化导出终态反馈（全绿、部分章失败、整书失败、已取消）', () => {
    expect(formatExportCompletionMessage({ succeeded: 1, failed: 0, folder: 'D:/Out' }))
      .toEqual({ text: '已导出 1 本到: D:/Out', type: 'success' })
    expect(formatExportCompletionMessage({ succeeded: 1, failed: 0, failedChapters: 3, folder: 'D:/Out' }))
      .toEqual({ text: '已导出 1 本到: D:/Out（3 章抓取失败已留空）', type: 'warning' })
    expect(formatExportCompletionMessage({ succeeded: 0, failed: 1 }))
      .toEqual({ text: '成功 0 本，失败 1 本', type: 'error' })
    expect(formatExportCompletionMessage({ succeeded: 1, failed: 1 }))
      .toEqual({ text: '成功 1 本，失败 1 本', type: 'warning' })
    expect(formatExportCompletionMessage({ succeeded: 0, failed: 0, cancelled: true }))
      .toEqual({ text: '已取消导出', type: 'warning' })
    expect(formatExportCompletionMessage({ succeeded: 2, failed: 0, cancelled: true }))
      .toEqual({ text: '已取消导出（已完成 2 本）', type: 'warning' })
    expect(formatExportCompletionMessage({ succeeded: 1, failed: 0, downloadedChapters: 120, folder: 'D:/Out' }))
      .toEqual({ text: '已导出 1 本到: D:/Out（自动下载 120 章）', type: 'success' })
    expect(formatExportCompletionMessage({ succeeded: 1, failed: 0, skippedUncached: 50, folder: 'D:/Out' }))
      .toEqual({ text: '已导出 1 本到: D:/Out（仅导出已缓存章节，跳过 50 章未下载）', type: 'warning' })
  })
})

describe('cache badges, auto-download summary & stage titles', () => {
  it('区分本地书、已下载、部分下载与未下载徽标', () => {
    expect(formatBookCacheBadge({ bookUrl: 'local-txt:1', name: '本地书', origin: 'local-txt' }, null))
      .toEqual({ label: '本地书', tone: 'local' })
    expect(formatBookCacheBadge({ bookUrl: 'u1', name: 'A' }, { cachedChapterCount: 582, totalChapterCount: 582 }))
      .toEqual({ label: '已下载', tone: 'ready' })
    expect(formatBookCacheBadge({ bookUrl: 'u1', name: 'A' }, { cachedChapterCount: 39, totalChapterCount: 582 }))
      .toEqual({ label: '已下 39/582', tone: 'partial' })
    expect(formatBookCacheBadge({ bookUrl: 'u1', name: 'A' }, { cachedChapterCount: 12, totalChapterCount: 0 }))
      .toEqual({ label: '已下 12 章', tone: 'partial' })
    expect(formatBookCacheBadge({ bookUrl: 'u1', name: 'A' }, { cachedChapterCount: 0, totalChapterCount: 582 }))
      .toEqual({ label: '未下载', tone: 'empty' })
    expect(formatBookCacheBadge({ bookUrl: 'u1', name: 'A' }, null))
      .toEqual({ label: '未下载', tone: 'empty' })
  })

  it('统计已选在线书的待下载章节数并忽略本地书', () => {
    const cacheMap = new Map([
      ['u1', { cachedChapterCount: 39, totalChapterCount: 582 }],
      ['u2', { cachedChapterCount: 100, totalChapterCount: 100 }],
      ['u3', { cachedChapterCount: 0, totalChapterCount: 0 }],
    ])
    const summary = summarizeSelectedCacheNeeds(
      [
        { bookUrl: 'u1', name: '天才俱乐部' },
        { bookUrl: 'u2', name: '已全下' },
        { bookUrl: 'u3', name: '未同步目录' },
        { bookUrl: 'local-epub:9', name: '本地书', origin: 'local-epub' },
      ],
      cacheMap,
    )
    expect(summary).toEqual({
      onlineBookCount: 3,
      uncachedBookCount: 2,
      knownMissingChapters: 543,
      unknownTocBookCount: 1,
    })
  })

  it('生成下载/重试阶段标题与详细进度提示', () => {
    expect(resolveExportStageTitle('toc')).toBe('正在解析目录')
    expect(resolveExportStageTitle('downloading')).toBe('正在自动下载缺失章节')
    expect(resolveExportStageTitle('retrying')).toBe('正在自动重试失败章节')
    expect(resolveExportStageTitle('content')).toBe('正在读取本地正文')
    expect(resolveExportStageTitle('writing')).toBe('正在写入导出文件')
    expect(resolveExportStageTitle('')).toBe('正在导出')

    expect(
      resolveExportProgressHint({
        chapterTotal: 582,
        chapterTitle: '第40章 新世界',
        stage: 'downloading',
        downloadedCount: 12,
        missingCount: 543,
        failedChapters: 1,
      }),
    ).toBe('已补下 12/543 章 · 第40章 新世界（1 章失败）')

    expect(
      resolveExportProgressHint({
        chapterTotal: 582,
        chapterTitle: '第4章 珂珂',
        stage: 'retrying',
        failedChapters: 3,
      }),
    ).toBe('重试补漏 · 第4章 珂珂（3 章失败）')
  })

  it('结构化解析 book_failed 载荷并严格判定可换源条件（绝不按文案猜 429）', () => {
    const rateLimited = normalizeExportFailedPayload(
      {
        bookName: '天才俱乐部',
        bookUrl: 'https://src-a/book/1',
        origin: 'https://src-a',
        error: '导出自动下载已熔断停止：检测到书源限流 (HTTP 429)',
        stopReason: 'circuit_open',
        circuitReason: '检测到书源限流 (HTTP 429)，已自动停止',
        cachedChapters: 51,
      },
      null,
    )
    expect(rateLimited.stopReason).toBe('circuit_open')
    expect(rateLimited.cachedChapters).toBe(51)
    expect(isRecoverableExportSourceError(rateLimited, true)).toBe(true)
    expect(isRecoverableExportSourceError(rateLimited, false)).toBe(false)

    // 本地磁盘错误不误导换源
    const localIo = normalizeExportFailedPayload({
      bookName: '天才俱乐部',
      bookUrl: 'https://src-a/book/1',
      origin: 'https://src-a',
      error: '本地磁盘已满',
      stopReason: 'local_error',
    })
    expect(isRecoverableExportSourceError(localIo, true)).toBe(false)

    // 即使文案包含 "HTTP 429"，缺乏结构化 stopReason 也不靠字符串匹配点亮换源
    const stringOnly = normalizeExportFailedPayload({
      bookName: '天才俱乐部',
      bookUrl: 'https://src-a/book/1',
      origin: 'https://src-a',
      error: 'HTTP 429',
      stopReason: null,
    })
    expect(isRecoverableExportSourceError(stringOnly, true)).toBe(false)

    // 本地书籍永不提供换源
    const localBookErr = normalizeExportFailedPayload({
      bookName: '本地书',
      bookUrl: 'local-txt:1',
      origin: 'local-txt',
      error: '异常',
      stopReason: 'circuit_open',
    })
    expect(isRecoverableExportSourceError(localBookErr, true)).toBe(false)

    // 已缓存章数优先取后端熔断返回，缺省回退 cacheOverview
    expect(resolveFailedBookCachedCount(rateLimited, { cachedChapterCount: 10, totalChapterCount: 582 })).toBe(51)
    expect(resolveFailedBookCachedCount(localIo, { cachedChapterCount: 39, totalChapterCount: 582 })).toBe(39)
  })

  it('原地换源后将选中集与章节范围从旧 URL 平滑迁到新 URL 且保留其他已选书', () => {
    const migrated = migrateExportStateAfterSourceSwitch({
      selectedUrls: new Set(['https://old/b1', 'https://other/b2']),
      chapterRanges: {
        'https://old/b1': '1-100',
        'https://other/b2': '5-',
      },
      oldBookUrl: 'https://old/b1',
      newBookUrl: 'https://new/b9',
    })
    expect([...migrated.selectedUrls]).toEqual(['https://other/b2', 'https://new/b9'])
    expect(migrated.chapterRanges).toEqual({
      'https://other/b2': '5-',
      'https://new/b9': '1-100',
    })
    expect(migrated.hadCustomRange).toBe(true)
  })

  it('批量重导 B 时保留 A 的已换源待确认自定义范围任务，仅在重导 A 或新批次时清理', () => {
    const pending = [
      { bookUrl: 'https://new/a', bookName: '书A', sourceName: '新源A', range: '1-50' },
      { bookUrl: 'https://new/c', bookName: '书C', sourceName: '新源C', range: '10-' },
    ]
    // 重试 B（preserveExistingResults = true）绝不能消费 A 和 C
    const afterRetryB = updateSwitchedPendingBooksForBatch(pending, new Set(['https://old/b']), true)
    expect(afterRetryB).toEqual(pending)

    // 确认只重导 A：只移除 A，保留 C
    const afterRetryA = updateSwitchedPendingBooksForBatch(afterRetryB, new Set(['https://new/a']), true)
    expect(afterRetryA).toEqual([pending[1]])

    // 全新批量导出（preserveExistingResults = false）：全部清空
    const afterFreshBatch = updateSwitchedPendingBooksForBatch(pending, new Set(['https://old/b']), false)
    expect(afterFreshBatch).toEqual([])

    // 即使左侧取消勾选把 chapterRanges[A] 清空，点击「按原范围重导此书」仍严格按 pending.range = '1-50' 导出
    const bookA = { bookUrl: 'https://new/a', name: '书A' }
    expect(buildSwitchedPendingRetryRanges(bookA, pending[0]!, false)).toEqual({
      valid: true,
      ranges: { 'https://new/a': '1-50' },
    })
    // 只有点击「清空范围导全部」才返回空范围
    expect(buildSwitchedPendingRetryRanges(bookA, pending[0]!, true)).toEqual({
      valid: true,
      ranges: {},
    })
  })
})
