import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { MAX_SEARCH_TABS, useSearchTabsStore, type SearchTabState } from './searchTabs'
import { resetSearchSessionCacheForTests } from '../utils/searchSessionCache'
import type { SseLike } from '../api/sse'
import type { SearchBook } from '../types'

interface MockStreamHandle {
  params: {
    key: string
    page?: number
    bookSourceGroup?: string
    bookSourceUrl?: string
    lastIndex?: number
  }
  stream: SseLike
  emitData: (books: SearchBook[], lastIndex: number) => void
  emitEnd: (payload?: { lastIndex?: number; hasMore?: boolean; hasMorePages?: boolean }) => void
  emitError: (errorMsg?: string) => void
  closeSpy: ReturnType<typeof vi.fn>
}

const activeStreams: MockStreamHandle[] = []

vi.mock('../api/search', () => ({
  searchBookMultiSSE: vi.fn((params: MockStreamHandle['params']) => {
    const listeners: Record<string, Array<(event: { data: unknown }) => void>> = {}
    const closeSpy = vi.fn()
    const stream: SseLike = {
      onmessage: null,
      onerror: null,
      addEventListener(type, cb) {
        if (!listeners[type]) listeners[type] = []
        listeners[type].push(cb)
      },
      close: closeSpy,
    }
    const handle: MockStreamHandle = {
      params,
      stream,
      closeSpy,
      emitData(books, lastIndex) {
        const event = { data: { data: books, lastIndex } }
        listeners['message']?.forEach((cb) => cb(event))
        stream.onmessage?.(event)
      },
      emitEnd(payload = {}) {
        const event = { data: payload }
        listeners['end']?.forEach((cb) => cb(event))
      },
      emitError(errorMsg?: string) {
        const event = { data: errorMsg ? { errorMsg } : {} }
        listeners['error']?.forEach((cb) => cb(event))
        stream.onerror?.(event)
      },
    }
    activeStreams.push(handle)
    return stream
  }),
}))

vi.mock('../api/bookshelf', () => ({
  clearSearchCoverCache: vi.fn().mockResolvedValue({ deleted: 0 }),
  getBookshelfWithCacheInfo: vi.fn().mockResolvedValue([]),
  getBookGroups: vi.fn().mockResolvedValue([]),
}))

function makeBook(name: string, origin = 'https://source-a.test'): SearchBook {
  return {
    name,
    author: '作者',
    bookUrl: `${origin}/book/${encodeURIComponent(name)}`,
    origin,
  }
}

describe('useSearchTabsStore (multi-tab concurrent search)', () => {
  beforeEach(() => {
    activeStreams.length = 0
    resetSearchSessionCacheForTests()
    setActivePinia(createPinia())
  })

  it('runs 3 concurrent search tabs with isolated results and counts', () => {
    const store = useSearchTabsStore()

    const tabA = store.openSearchTab('斗破苍穹')!
    const tabB = store.openSearchTab('遮天')!
    const tabC = store.openSearchTab('凡人修仙传')!

    expect(store.tabs).toHaveLength(3)
    expect(store.activeTabId).toBe(tabC.id)
    expect(store.runningCount).toBe(3)
    expect(activeStreams).toHaveLength(3)

    // 3 路流乱序推入结果，各标签互不串台。
    activeStreams[0].emitData([makeBook('斗破苍穹')], 0)
    activeStreams[1].emitData([makeBook('遮天'), makeBook('遮天前传')], 1)
    activeStreams[2].emitData([makeBook('凡人修仙传')], 2)

    expect(tabA.results.map((b) => b.name)).toEqual(['斗破苍穹'])
    expect(tabB.results.map((b) => b.name)).toEqual(['遮天', '遮天前传'])
    expect(tabC.results.map((b) => b.name)).toEqual(['凡人修仙传'])
  })

  it('keeps background tabs running when switching tabs or hiding search view', () => {
    const store = useSearchTabsStore()

    const tabA = store.openSearchTab('剑来')!
    const tabB = store.openSearchTab('雪中悍刀行')!

    // 切回 A 并收起视图回书架
    store.activateTab(tabA.id)
    store.hideSearchView()
    expect(store.isViewOpen).toBe(false)

    // 后台 B 依然可以继续收数据和结束，不丢失状态
    activeStreams[1].emitData([makeBook('雪中悍刀行')], 3)
    activeStreams[1].emitEnd({ lastIndex: 3, hasMore: false, hasMorePages: false })

    expect(tabB.results).toHaveLength(1)
    expect(tabB.isSearching).toBe(false)
    expect(tabB.complete).toBe(true)
    expect(tabA.isSearching).toBe(true)

    store.showSearchView()
    expect(store.isViewOpen).toBe(true)
    expect(store.activeTabId).toBe(tabA.id)
  })

  it('closes only the target tab stream without interrupting sibling tabs', () => {
    const store = useSearchTabsStore()
    const tabA = store.openSearchTab('诡秘之主')!
    const tabB = store.openSearchTab('宿命之环')!

    store.closeTab(tabA.id)

    expect(activeStreams[0].closeSpy).toHaveBeenCalledTimes(1)
    expect(activeStreams[1].closeSpy).not.toHaveBeenCalled()
    expect(store.tabs.map((t) => t.id)).toEqual([tabB.id])
    expect(tabB.isSearching).toBe(true)
  })

  it('ignores stale generation callbacks after changing scope or refreshing', () => {
    const store = useSearchTabsStore()
    const tab = store.openSearchTab('大道朝天')!
    const oldStream = activeStreams[0]

    // 切换范围触发重搜（generation 自增）
    store.changeTabScope(tab.id, { scope: 'group', group: '精品' })
    expect(oldStream.closeSpy).toHaveBeenCalledTimes(1)
    expect(activeStreams).toHaveLength(2)

    // 旧流迟到的消息必须被丢弃，不能污染新范围结果
    oldStream.emitData([makeBook('大道朝天-旧源')], 0)
    expect(tab.results).toHaveLength(0)

    activeStreams[1].emitData([makeBook('大道朝天-新源')], 0)
    expect(tab.results.map((b) => b.name)).toEqual(['大道朝天-新源'])
  })

  it('preserves lastIndex on stop/continue and advances page on loadMore per tab', () => {
    const store = useSearchTabsStore()
    const tab = store.openSearchTab('深空彼岸')!

    activeStreams[0].emitData([makeBook('深空彼岸')], 4)
    store.stopTabSearch(tab.id)
    expect(tab.paused).toBe(true)
    expect(tab.isSearching).toBe(false)

    store.continueTabSearch(tab.id)
    expect(activeStreams[1].params.lastIndex).toBe(4)
    expect(activeStreams[1].params.page).toBe(1)

    // 第一页全部书源扫完且有结果 -> loadMore 自动推进到 page 2
    activeStreams[1].emitData([makeBook('深空彼岸')], 9)
    activeStreams[1].emitEnd({ lastIndex: 9, hasMore: false, hasMorePages: true })
    expect(tab.hasMorePages).toBe(true)

    store.loadMoreForTab(tab.id)
    expect(activeStreams[2].params.page).toBe(2)
    expect(activeStreams[2].params.lastIndex).toBe(-1)
  })

  it('evicts oldest idle tab when exceeding MAX_SEARCH_TABS and warns if all are running', () => {
    const store = useSearchTabsStore()
    const created: SearchTabState[] = []
    for (let i = 1; i <= MAX_SEARCH_TABS; i++) {
      created.push(store.openSearchTab(`测试书${i}`)!)
    }
    expect(store.tabs).toHaveLength(MAX_SEARCH_TABS)

    // 全部都在搜索中时，第 7 个不会挤爆上限
    store.openSearchTab('测试书7')
    expect(store.tabs).toHaveLength(MAX_SEARCH_TABS)

    // 停掉第 1 个（非激活）后，再开第 7 个会自动淘汰第 1 个
    store.stopTabSearch(created[0].id)
    const tab7 = store.openSearchTab('测试书7')!
    expect(store.tabs).toHaveLength(MAX_SEARCH_TABS)
    expect(store.tabs.some((t) => t.id === created[0].id)).toBe(false)
    expect(store.tabs.some((t) => t.id === tab7.id)).toBe(true)
  })

  it('preserves configuration errorMsg even if end follows, skips empty error cache, and retries on Enter', () => {
    const store = useSearchTabsStore()
    const tab = store.openSearchTab('丈夫装穷七年，我和儿子不要他了')!
    expect(activeStreams).toHaveLength(1)

    // 后端空书源分支依次发出 error 和 end
    activeStreams[0].emitError('未配置书源或分组为空')
    activeStreams[0].emitEnd({ lastIndex: -1, hasMore: false, hasMorePages: false })

    expect(tab.isSearching).toBe(false)
    expect(tab.complete).toBe(false)
    expect(tab.errorMsg).toBe('未配置书源或分组为空')
    expect(tab.resultsFromCache).toBe(false)

    // 同一关键词再次回车：出错态必须主动重试，且不命中失败空缓存
    store.openSearchTab('丈夫装穷七年，我和儿子不要他了')
    expect(activeStreams).toHaveLength(2)
    expect(tab.isSearching).toBe(true)
    expect(tab.errorMsg).toBeNull()
  })

  it('retries empty completed tab on repeated Enter but reuses populated completed tab', () => {
    const store = useSearchTabsStore()
    const emptyTab = store.openSearchTab('无结果测试书')!
    activeStreams[0].emitEnd({ lastIndex: 0, hasMore: false, hasMorePages: false })
    expect(emptyTab.complete).toBe(true)
    expect(emptyTab.results).toHaveLength(0)

    // 正常零命中后再按回车，应重开流重搜
    store.openSearchTab('无结果测试书')
    expect(activeStreams).toHaveLength(2)
    expect(emptyTab.isSearching).toBe(true)

    // 已有结果的已完成标签再按回车，直接复用而不重复开流
    const hitTab = store.openSearchTab('斗破苍穹')!
    activeStreams[2].emitData([makeBook('斗破苍穹')], 0)
    activeStreams[2].emitEnd({ lastIndex: 0, hasMore: false, hasMorePages: false })
    expect(hitTab.complete).toBe(true)
    expect(hitTab.results).toHaveLength(1)

    store.openSearchTab('斗破苍穹')
    expect(activeStreams).toHaveLength(3)
    expect(store.activeTabId).toBe(hitTab.id)
  })
})
