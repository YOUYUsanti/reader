import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { searchBookMultiSSE } from '../api/search'
import type { SseLike } from '../api/sse'
import type { Book, SearchBook } from '../types'
import { createCoverCacheSession } from '../utils/coverCacheSession'
import { normalizeSearchConcurrency, SEARCH_CONCURRENCY_DEFAULT } from '../utils/searchConcurrency'
import {
  initializeSearchResult,
  isSearchResultRelevant,
  mergeSearchResult,
  searchMergeKey,
} from '../utils/searchRank'
import { getSearchSessionCache, searchSessionKey } from '../utils/searchSessionCache'
import { useAppStore } from './app'

export const MAX_SEARCH_TABS = 6

export type SearchScope = 'all' | 'group' | 'source'

export interface SearchTabState {
  id: string
  key: string
  scope: SearchScope
  group: string
  sourceUrl: string
  results: SearchBook[]
  isSearching: boolean
  paused: boolean
  complete: boolean
  resultsFromCache: boolean
  lastIndex: number
  page: number
  hasMorePages: boolean
  hasMoreSources: boolean
  pageHadResults: boolean
  generation: number
  scrollTop: number
  errorMsg: string | null
  updatedAt: number
}

export interface OpenSearchTabOptions {
  scope?: SearchScope
  group?: string
  sourceUrl?: string
  inCurrentTab?: boolean
}

let tabSequence = 0

export const useSearchTabsStore = defineStore('searchTabs', () => {
  const sessionCache = getSearchSessionCache()

  function getAppStoreSafe() {
    if (typeof localStorage === 'undefined') return null
    try {
      return useAppStore()
    } catch {
      return null
    }
  }

  const tabs = ref<SearchTabState[]>([])
  const activeTabId = ref<string | null>(null)
  const isViewOpen = ref(false)
  const requestNewTabFocusToken = ref(0)

  // 非响应式运行时句柄保存在普通 Map 中，避免被 Vue Proxy 包裹。
  const streams = new Map<string, SseLike>()
  const coverSessions = new Map<string, ReturnType<typeof createCoverCacheSession>>()

  const activeTab = computed<SearchTabState | null>(() => {
    if (!activeTabId.value) return tabs.value[0] ?? null
    return tabs.value.find((tab) => tab.id === activeTabId.value) ?? tabs.value[0] ?? null
  })

  const hasTabs = computed(() => tabs.value.length > 0)
  const runningCount = computed(() => tabs.value.filter((tab) => tab.isSearching).length)

  function findTab(tabId: string): SearchTabState | undefined {
    return tabs.value.find((tab) => tab.id === tabId)
  }

  function getOrCreateCoverSession(tabId: string) {
    let session = coverSessions.get(tabId)
    if (!session) {
      session = createCoverCacheSession()
      coverSessions.set(tabId, session)
    }
    return session
  }

  function closeTabStream(tabId: string) {
    const stream = streams.get(tabId)
    if (stream) {
      streams.delete(tabId)
      stream.close()
    }
  }

  function releaseTabCovers(tabId: string, shelfBooks: Book[] = []) {
    const session = coverSessions.get(tabId)
    if (session) {
      session.release(shelfBooks)
    }
  }

  function tabSessionCacheKey(tab: Pick<SearchTabState, 'key' | 'scope' | 'group' | 'sourceUrl'>): string {
    return searchSessionKey({
      keyword: tab.key,
      scope: tab.scope,
      group: tab.group,
      sourceUrl: tab.sourceUrl,
    })
  }

  function commitTabCache(tab: SearchTabState, complete: boolean) {
    const cacheKey = tabSessionCacheKey(tab)
    if (!cacheKey) return
    sessionCache.set(
      cacheKey,
      tab.key,
      tab.results.slice(),
      complete,
      tab.lastIndex,
      tab.page,
      tab.hasMorePages || tab.pageHadResults,
      tab.hasMoreSources,
      tab.paused,
    )
  }

  function streamTabSearch(tabId: string, startIndex: number, pageNo: number) {
    const tab = findTab(tabId)
    if (!tab) return

    closeTabStream(tabId)
    const gen = ++tab.generation
    tab.isSearching = true
    tab.errorMsg = null

    let stream: SseLike
    try {
      stream = searchBookMultiSSE({
        key: tab.key,
        page: pageNo,
        concurrentCount: normalizeSearchConcurrency(getAppStoreSafe()?.searchConcurrency ?? SEARCH_CONCURRENCY_DEFAULT),
        bookSourceGroup: tab.scope === 'group' ? tab.group : undefined,
        bookSourceUrl: tab.scope === 'source' ? tab.sourceUrl : undefined,
        lastIndex: startIndex,
      })
    } catch (err) {
      tab.isSearching = false
      tab.errorMsg = err instanceof Error ? err.message : String(err)
      return
    }
    streams.set(tabId, stream)

    const isCurrent = (): SearchTabState | null => {
      const current = findTab(tabId)
      if (!current) return null
      if (current.generation !== gen || streams.get(tabId) !== stream) return null
      return current
    }

    stream.onmessage = (event) => {
      const current = isCurrent()
      if (!current) return
      try {
        const data = event.data as { data?: SearchBook[]; lastIndex?: number }
        if (data.data && Array.isArray(data.data)) {
          if (data.data.length > 0) current.pageHadResults = true
          const byKey = new Map(current.results.map((r) => [searchMergeKey(r), r]))
          getOrCreateCoverSession(current.id).collect(data.data)
          for (const b of data.data) {
            if (!isSearchResultRelevant(b, current.key)) continue
            const mergeKey = searchMergeKey(b)
            const existing = byKey.get(mergeKey)
            if (existing) {
              byKey.set(mergeKey, mergeSearchResult(existing, b))
            } else {
              byKey.set(mergeKey, initializeSearchResult(b))
            }
          }
          current.results = Array.from(byKey.values())
          const nextIndex = typeof data.lastIndex === 'number' ? data.lastIndex : current.lastIndex
          current.lastIndex = Math.max(current.lastIndex, nextIndex)
          current.updatedAt = Date.now()
          commitTabCache(current, false)
        }
      } catch {
        // skip malformed payload
      }
    }

    stream.addEventListener('end', (event) => {
      const current = isCurrent()
      if (!current) return
      if (current.errorMsg) return
      const payload = event.data as {
        lastIndex?: number
        hasMore?: boolean
        hasMorePages?: boolean
      }
      if (typeof payload?.lastIndex === 'number') {
        current.lastIndex = Math.max(current.lastIndex, payload.lastIndex)
      }
      current.isSearching = false
      streams.delete(tabId)
      stream.close()
      current.hasMorePages = current.pageHadResults || payload?.hasMorePages === true
      current.hasMoreSources = payload?.hasMore === true
      current.complete = !current.hasMoreSources
      current.updatedAt = Date.now()
      commitTabCache(current, current.complete)
    })

    const handleStreamError = (event: unknown) => {
      const current = isCurrent()
      if (!current) return
      const maybeData = (event as { data?: { errorMsg?: string } } | undefined)?.data
      const rawMsg = typeof maybeData?.errorMsg === 'string' ? maybeData.errorMsg.trim() : ''
      current.errorMsg = rawMsg || '搜索连接中断'
      current.isSearching = false
      current.complete = false
      current.resultsFromCache = false
      streams.delete(tabId)
      stream.close()
      current.updatedAt = Date.now()
      if (current.results.length > 0) {
        commitTabCache(current, false)
      } else {
        const cacheKey = tabSessionCacheKey(current)
        if (cacheKey) sessionCache.delete(cacheKey)
      }
    }

    stream.addEventListener('error', handleStreamError)
    stream.onerror = handleStreamError
  }

  function startTabSearch(tabId: string, force = false, shelfBooks: Book[] = []) {
    const tab = findTab(tabId)
    if (!tab) return

    closeTabStream(tabId)
    tab.generation += 1
    tab.lastIndex = -1
    tab.page = 1
    tab.hasMorePages = false
    tab.hasMoreSources = false
    tab.paused = false
    tab.complete = false
    tab.pageHadResults = false
    tab.errorMsg = null
    tab.updatedAt = Date.now()

    if ((tab.scope === 'group' && !tab.group) || (tab.scope === 'source' && !tab.sourceUrl)) {
      releaseTabCovers(tabId, shelfBooks)
      tab.results = []
      tab.isSearching = false
      tab.resultsFromCache = false
      return
    }

    const cacheKey = tabSessionCacheKey(tab)
    if (!force && cacheKey) {
      const cached = sessionCache.get(cacheKey)
      if (cached) {
        tab.results = cached.results.slice()
        tab.resultsFromCache = true
        tab.paused = Boolean(cached.paused)
        tab.lastIndex = cached.lastIndex
        const cachedPage = Number.isFinite(cached.page) ? Math.floor(cached.page) : 1
        tab.page = Math.max(1, cachedPage)
        tab.hasMorePages = Boolean(cached.morePages)
        tab.hasMoreSources = Boolean(cached.moreSources)
        const resumedMidPage = !cached.complete && !cached.paused && cached.lastIndex >= 0 && tab.hasMoreSources
        tab.pageHadResults = resumedMidPage || tab.hasMorePages
        const expiredAndIncomplete = !cached.complete && !cached.paused && sessionCache.isStale(cached)

        if (cached.complete || cached.paused) {
          tab.complete = Boolean(cached.complete)
          tab.isSearching = false
        } else if (expiredAndIncomplete) {
          sessionCache.delete(cacheKey)
          tab.resultsFromCache = false
          tab.results = []
          streamTabSearch(tabId, -1, 1)
        } else {
          streamTabSearch(tabId, cached.lastIndex, Math.max(1, cached.page))
        }
        return
      }
    }

    releaseTabCovers(tabId, shelfBooks)
    tab.resultsFromCache = false
    tab.results = []
    streamTabSearch(tabId, -1, 1)
  }

  function openSearchTab(
    key: string,
    options: OpenSearchTabOptions = {},
    shelfBooks: Book[] = [],
  ): SearchTabState | null {
    const nextKey = key.trim()
    if (!nextKey) return null

    const scope: SearchScope = options.scope || 'all'
    const group = options.group || ''
    const sourceUrl = options.sourceUrl || ''

    // 若已有完全同条件标签，优先激活而不重复开新流；
    // 但若上次出错或空结果结束，再次提交（如按回车重试）应主动重新搜索。
    const existing = tabs.value.find(
      (t) => t.key === nextKey && t.scope === scope && t.group === group && t.sourceUrl === sourceUrl,
    )
    if (existing) {
      activeTabId.value = existing.id
      isViewOpen.value = true
      if (
        !existing.isSearching
        && !existing.paused
        && (Boolean(existing.errorMsg) || existing.results.length === 0)
      ) {
        refreshTabSearch(existing.id, shelfBooks)
      }
      return existing
    }

    if (options.inCurrentTab && activeTab.value) {
      const target = activeTab.value
      target.key = nextKey
      target.scope = scope
      target.group = group
      target.sourceUrl = sourceUrl
      target.scrollTop = 0
      activeTabId.value = target.id
      isViewOpen.value = true
      startTabSearch(target.id, true, shelfBooks)
      return target
    }

    if (tabs.value.length >= MAX_SEARCH_TABS) {
      // 优先自动淘汰最旧的非激活且已停止/已完成的标签。
      const evictCandidate = [...tabs.value]
        .filter((t) => t.id !== activeTabId.value && !t.isSearching)
        .sort((a, b) => a.updatedAt - b.updatedAt)[0]
      if (evictCandidate) {
        closeTab(evictCandidate.id, shelfBooks)
      } else {
        getAppStoreSafe()?.showToast(`最多同时开启 ${MAX_SEARCH_TABS} 个搜索标签，请先关闭一个`, 'warning')
        isViewOpen.value = true
        return activeTab.value
      }
    }

    const newTab: SearchTabState = {
      id: `search-tab-${++tabSequence}`,
      key: nextKey,
      scope,
      group,
      sourceUrl,
      results: [],
      isSearching: false,
      paused: false,
      complete: false,
      resultsFromCache: false,
      lastIndex: -1,
      page: 1,
      hasMorePages: false,
      hasMoreSources: false,
      pageHadResults: false,
      generation: 0,
      scrollTop: 0,
      errorMsg: null,
      updatedAt: Date.now(),
    }

    tabs.value.push(newTab)
    activeTabId.value = newTab.id
    isViewOpen.value = true
    startTabSearch(newTab.id, false, shelfBooks)
    return newTab
  }

  function activateTab(tabId: string) {
    if (!findTab(tabId)) return
    activeTabId.value = tabId
    isViewOpen.value = true
  }

  function stopTabSearch(tabId: string) {
    const tab = findTab(tabId)
    if (!tab || !tab.isSearching) return
    tab.generation += 1
    closeTabStream(tabId)
    tab.isSearching = false
    tab.paused = true
    tab.resultsFromCache = false
    tab.updatedAt = Date.now()
    commitTabCache(tab, false)
  }

  function continueTabSearch(tabId: string) {
    const tab = findTab(tabId)
    if (!tab || tab.isSearching) return
    tab.paused = false
    tab.resultsFromCache = false
    if (tab.lastIndex >= -1) {
      streamTabSearch(tabId, tab.lastIndex, tab.page)
      return
    }
    if (!tab.hasMorePages) return
    tab.page += 1
    tab.lastIndex = -1
    tab.pageHadResults = false
    streamTabSearch(tabId, -1, tab.page)
  }

  function loadMoreForTab(tabId: string) {
    const tab = findTab(tabId)
    if (!tab || tab.isSearching || tab.paused) return
    if (tab.hasMoreSources) {
      streamTabSearch(tabId, tab.lastIndex, tab.page)
      return
    }
    if (!tab.hasMorePages) return
    tab.page += 1
    tab.lastIndex = -1
    tab.pageHadResults = false
    streamTabSearch(tabId, -1, tab.page)
  }

  function refreshTabSearch(tabId: string, shelfBooks: Book[] = []) {
    const tab = findTab(tabId)
    if (!tab) return
    const cacheKey = tabSessionCacheKey(tab)
    if (cacheKey) sessionCache.delete(cacheKey)
    startTabSearch(tabId, true, shelfBooks)
  }

  function changeTabScope(
    tabId: string,
    options: { scope: SearchScope; group?: string; sourceUrl?: string },
    shelfBooks: Book[] = [],
  ) {
    const tab = findTab(tabId)
    if (!tab) return
    const nextGroup = options.group ?? tab.group
    const nextSourceUrl = options.sourceUrl ?? tab.sourceUrl
    if (
      tab.scope === options.scope
      && tab.group === nextGroup
      && tab.sourceUrl === nextSourceUrl
    ) {
      return
    }
    tab.scope = options.scope
    tab.group = nextGroup
    tab.sourceUrl = nextSourceUrl
    tab.scrollTop = 0
    startTabSearch(tabId, true, shelfBooks)
  }

  function updateTabSelectionSilently(
    tabId: string,
    patch: { group?: string; sourceUrl?: string },
  ) {
    const tab = findTab(tabId)
    if (!tab) return
    if (typeof patch.group === 'string') tab.group = patch.group
    if (typeof patch.sourceUrl === 'string') tab.sourceUrl = patch.sourceUrl
  }

  function closeTab(tabId: string, shelfBooks: Book[] = []) {
    const idx = tabs.value.findIndex((t) => t.id === tabId)
    if (idx < 0) return

    const tab = tabs.value[idx]
    tab.generation += 1
    closeTabStream(tabId)
    releaseTabCovers(tabId, shelfBooks)
    coverSessions.delete(tabId)
    tabs.value.splice(idx, 1)

    if (activeTabId.value === tabId) {
      const fallback = tabs.value[idx] ?? tabs.value[idx - 1] ?? null
      activeTabId.value = fallback?.id ?? null
    }
    if (tabs.value.length === 0) {
      isViewOpen.value = false
    }
  }

  function closeAllTabs(shelfBooks: Book[] = []) {
    const ids = tabs.value.map((t) => t.id)
    for (const id of ids) {
      const tab = findTab(id)
      if (tab) tab.generation += 1
      closeTabStream(id)
      releaseTabCovers(id, shelfBooks)
      coverSessions.delete(id)
    }
    tabs.value = []
    activeTabId.value = null
    isViewOpen.value = false
    sessionCache.clear()
  }

  function hideSearchView() {
    isViewOpen.value = false
  }

  function showSearchView() {
    if (!hasTabs.value) return
    if (!activeTabId.value || !findTab(activeTabId.value)) {
      activeTabId.value = tabs.value[0]?.id ?? null
    }
    isViewOpen.value = true
  }

  function saveTabScrollTop(tabId: string, scrollTop: number) {
    const tab = findTab(tabId)
    if (tab) tab.scrollTop = Math.max(0, scrollTop)
  }

  function requestNewTabFocus() {
    requestNewTabFocusToken.value += 1
  }

  return {
    tabs,
    activeTabId,
    isViewOpen,
    requestNewTabFocusToken,
    activeTab,
    hasTabs,
    runningCount,
    openSearchTab,
    activateTab,
    startTabSearch,
    stopTabSearch,
    continueTabSearch,
    loadMoreForTab,
    refreshTabSearch,
    changeTabScope,
    updateTabSelectionSilently,
    closeTab,
    closeAllTabs,
    hideSearchView,
    showSearchView,
    saveTabScrollTop,
    requestNewTabFocus,
  }
})
