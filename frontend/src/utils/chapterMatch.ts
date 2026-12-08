import type { BookChapter } from '../types'

/**
 * 归一化章节标题用于跨源比对：去掉空白与标点并转小写。
 * 阅读页换源与缓存弹窗换源共用这一唯一实现。
 */
export function normalizeChapterTitle(title?: string): string {
  return (title || '')
    .replace(/\s+/g, '')
    .replace(/[^\p{L}\p{N}]/gu, '')
    .toLowerCase()
}

/**
 * 按章节标题在新目录里寻找最匹配的新索引：
 * 精确归一化匹配（多命中取距旧索引最近）→ 包含模糊匹配（同取最近）→ 兜底钳位旧索引。
 */
export function resolveChapterIndexByTitle(
  list: Pick<BookChapter, 'title'>[],
  targetTitle?: string,
  fallbackIndex = 0,
): number {
  if (!list.length) return 0
  const fallback = Math.max(0, Math.min(list.length - 1, fallbackIndex))
  const normalizedTarget = normalizeChapterTitle(targetTitle)
  if (!normalizedTarget) {
    return fallback
  }

  let exactIndex = -1
  let partialIndex = -1
  const distance = (index: number) => Math.abs(index - fallback)
  list.forEach((chapter, index) => {
    const title = normalizeChapterTitle(chapter.title)
    if (!title) return
    if (title === normalizedTarget && (exactIndex < 0 || distance(index) < distance(exactIndex))) {
      exactIndex = index
    } else if (
      (title.includes(normalizedTarget) || normalizedTarget.includes(title))
      && (partialIndex < 0 || distance(index) < distance(partialIndex))
    ) {
      partialIndex = index
    }
  })
  if (exactIndex >= 0) return exactIndex
  if (partialIndex >= 0) return partialIndex

  return fallback
}

/**
 * 严格标题对齐（供缓存管理弹窗等非阅读页换源使用）：
 * 仅在存在**唯一可信精确匹配**时返回新索引；重名、缺章或空标题返回 `null`，
 * 避免在无用户视觉确认的后台场景下静默写入错误的阅读位置。
 */
export function resolveStrictChapterIndexByTitle(
  list: Pick<BookChapter, 'title'>[],
  targetTitle?: string,
): number | null {
  if (!list.length) return null
  const normalizedTarget = normalizeChapterTitle(targetTitle)
  if (!normalizedTarget) return null

  const exactMatches: number[] = []
  list.forEach((chapter, index) => {
    if (normalizeChapterTitle(chapter.title) === normalizedTarget) {
      exactMatches.push(index)
    }
  })
  return exactMatches.length === 1 ? exactMatches[0] : null
}
