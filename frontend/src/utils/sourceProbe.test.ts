import { describe, expect, it, vi } from 'vitest'
import type { ProbeExportSourceResult } from '../api/export'
import type { SearchBook } from '../types'
import {
  formatProbeBadge,
  MAX_SMART_PROBE_CANDIDATES,
  pickBestProbedCandidate,
  runBoundedSourceProbes,
  scoreProbedCandidate,
  selectCandidatesForSmartProbe,
  type SmartProbeRecord,
} from './sourceProbe'

function mkCandidate(partial: Partial<SearchBook> & { bookUrl: string; origin: string }): SearchBook {
  return {
    name: '天才俱乐部',
    author: '城城与蝉',
    ...partial,
  }
}

describe('sourceProbe 智能候选源探活', () => {
  it('按身份门与预算门过滤当前源、禁用源与非同名候选，最多保留 4 个', () => {
    const candidates: SearchBook[] = [
      mkCandidate({ bookUrl: 'https://cur/b1', origin: 'https://cur/' }), // 当前源
      mkCandidate({ bookUrl: 'https://disabled/b1', origin: 'https://disabled' }), // 禁用源
      mkCandidate({ bookUrl: 'https://other/b1', origin: 'https://other', name: '完全无关的书' }), // 书名不匹配
      mkCandidate({ bookUrl: 'https://s1/b1', origin: 'https://s1', author: '路人甲' }), // 同名不同作者
      mkCandidate({ bookUrl: 'https://s2/b1', origin: 'https://s2', lastChapter: '第582章' }), // 同名同作者+最新章
      mkCandidate({ bookUrl: 'https://s3/b1', origin: 'https://s3' }), // 同名同作者
      mkCandidate({ bookUrl: 'https://s4/b1', origin: 'https://s4', lastChapter: '第585章' }), // 同名同作者+最新章
      mkCandidate({ bookUrl: 'https://s5/b1', origin: 'https://s5', lastChapter: '第580章' }), // 同名同作者+最新章
      mkCandidate({ bookUrl: 'https://s6/b1', origin: 'https://s6', lastChapter: '第581章' }), // 超出预算
    ]
    const enabled = new Set([
      'https://cur',
      'https://other',
      'https://s1',
      'https://s2',
      'https://s3',
      'https://s4',
      'https://s5',
      'https://s6',
    ])
    const picked = selectCandidatesForSmartProbe(
      { bookUrl: 'https://cur/b1', origin: 'https://cur', name: '天才俱乐部', author: '城城与蝉' },
      candidates,
      enabled,
    )
    expect(picked).toHaveLength(MAX_SMART_PROBE_CANDIDATES)
    expect(picked.map((c) => c.origin)).toEqual([
      'https://s2',
      'https://s4',
      'https://s5',
      'https://s6',
    ])
  })

  it('只推荐 reachable=true 且目录覆盖完整、速度更优的候选源', () => {
    const bad: ProbeExportSourceResult = {
      reachable: false,
      chapterCount: 582,
      sampledCount: 2,
      passedCount: 0,
      latencyMs: 300,
      sampleChars: 0,
      reason: 'HTTP 429',
    }
    const sparse: ProbeExportSourceResult = {
      reachable: true,
      chapterCount: 120,
      sampledCount: 2,
      passedCount: 2,
      latencyMs: 500,
      sampleChars: 3000,
    }
    const fullSlow: ProbeExportSourceResult = {
      reachable: true,
      chapterCount: 582,
      sampledCount: 2,
      passedCount: 2,
      latencyMs: 3500,
      sampleChars: 4000,
    }
    const fullFast: ProbeExportSourceResult = {
      reachable: true,
      chapterCount: 586,
      sampledCount: 2,
      passedCount: 2,
      latencyMs: 900,
      sampleChars: 4200,
    }

    expect(scoreProbedCandidate(bad, 582)).toBeLessThan(0)
    expect(scoreProbedCandidate(fullFast, 582)).toBeGreaterThan(scoreProbedCandidate(fullSlow, 582))
    expect(scoreProbedCandidate(fullSlow, 582)).toBeGreaterThan(scoreProbedCandidate(sparse, 582))

    const records: SmartProbeRecord[] = [
      {
        candidateKey: 'bad',
        candidate: mkCandidate({ bookUrl: 'u1', origin: 'o1' }),
        status: 'done',
        result: bad,
        score: scoreProbedCandidate(bad, 582),
      },
      {
        candidateKey: 'sparse',
        candidate: mkCandidate({ bookUrl: 'u2', origin: 'o2' }),
        status: 'done',
        result: sparse,
        score: scoreProbedCandidate(sparse, 582),
      },
      {
        candidateKey: 'fast',
        candidate: mkCandidate({ bookUrl: 'u3', origin: 'o3' }),
        status: 'done',
        result: fullFast,
        score: scoreProbedCandidate(fullFast, 582),
      },
    ]
    expect(pickBestProbedCandidate(records)?.candidateKey).toBe('fast')
    expect(pickBestProbedCandidate([records[0]!])).toBeNull()
    expect(formatProbeBadge(records[2]!, 582).tone).toBe('good')
    expect(formatProbeBadge(records[1]!, 582).tone).toBe('warn')
    expect(formatProbeBadge(records[0]!, 582).tone).toBe('bad')
  })

  it('有界并发调度器遵守并发上限并响应取消信号', async () => {
    const candidates = [
      mkCandidate({ bookUrl: 'u1', origin: 'o1' }),
      mkCandidate({ bookUrl: 'u2', origin: 'o2' }),
      mkCandidate({ bookUrl: 'u3', origin: 'o3' }),
      mkCandidate({ bookUrl: 'u4', origin: 'o4' }),
    ]
    let inFlight = 0
    let maxInFlight = 0
    const controller = new AbortController()
    const probe = vi.fn(async (candidate: SearchBook): Promise<ProbeExportSourceResult> => {
      inFlight += 1
      maxInFlight = Math.max(maxInFlight, inFlight)
      await new Promise((r) => setTimeout(r, 15))
      inFlight -= 1
      if (candidate.origin === 'o2') {
        controller.abort()
      }
      return {
        reachable: true,
        chapterCount: 580,
        sampledCount: 2,
        passedCount: 2,
        latencyMs: 120,
        sampleChars: 2400,
      }
    })

    const records = await runBoundedSourceProbes({
      candidates,
      concurrency: 2,
      referenceChapterCount: 582,
      signal: controller.signal,
      probe,
    })

    expect(maxInFlight).toBeLessThanOrEqual(2)
    // 取消后不应把全部 4 个都跑完
    expect(probe.mock.calls.length).toBeLessThan(4)
    expect(records.some((r) => r.status === 'pending')).toBe(true)
  })
})
