import { describe, expect, it } from 'vitest'
import {
  normalizeChapterTitle,
  resolveChapterIndexByTitle,
  resolveStrictChapterIndexByTitle,
} from './chapterMatch'

describe('chapterMatch', () => {
  const chapters = [
    { title: '第1章 启程' },
    { title: '第2章 风起！' },
    { title: '第3章 迷雾' },
    { title: '番外 终章' },
    { title: '番外 终章' },
  ]

  it('normalizes whitespace and punctuation consistently', () => {
    expect(normalizeChapterTitle('  第2章：风起！ ')).toBe('第2章风起')
  })

  it('resolves nearest exact or partial match for reader source switch', () => {
    expect(resolveChapterIndexByTitle(chapters, '第2章 风起', 0)).toBe(1)
    expect(resolveChapterIndexByTitle(chapters, '番外 终章', 4)).toBe(4)
    expect(resolveChapterIndexByTitle(chapters, '未知章节', 2)).toBe(2)
  })

  it('strict matcher only returns index on unique exact match', () => {
    expect(resolveStrictChapterIndexByTitle(chapters, '第2章：风起！')).toBe(1)
    // 重名章不静默猜测
    expect(resolveStrictChapterIndexByTitle(chapters, '番外 终章')).toBeNull()
    // 缺章或空标题不覆盖
    expect(resolveStrictChapterIndexByTitle(chapters, '第999章')).toBeNull()
    expect(resolveStrictChapterIndexByTitle(chapters, '')).toBeNull()
  })
})
