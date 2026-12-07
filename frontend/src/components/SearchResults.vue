<template>
  <div ref="resultsContainerRef" class="search-results" @scroll="handleResultsScroll">
    <!-- 浏览器风格多搜索标签栏 -->
    <div v-if="tabs.length > 0" class="search-tabs-bar">
      <div
        ref="tabsScrollRef"
        class="search-tabs-scroll"
        role="tablist"
        aria-label="并发搜索标签页"
        @wheel="handleTabsWheel"
      >
        <div
          v-for="tab in tabs"
          :key="tab.id"
          role="tab"
          :aria-selected="tab.id === activeTab?.id"
          class="search-tab-pill"
          :class="{ active: tab.id === activeTab?.id }"
          :title="tab.key"
          @click="activateTab(tab.id)"
          @auxclick.middle.prevent="closeTab(tab.id)"
        >
          <span v-if="tab.isSearching" class="tab-spinner" aria-hidden="true"></span>
          <span v-else-if="tab.errorMsg" class="tab-dot is-error" aria-hidden="true"></span>
          <span v-else-if="tab.paused" class="tab-dot is-paused" aria-hidden="true"></span>
          <span v-else class="tab-dot is-done" aria-hidden="true"></span>
          <span class="tab-title">{{ tab.key }}</span>
          <span class="tab-count">{{ tab.results.length }}</span>
          <button
            type="button"
            class="tab-close"
            :title="`关闭「${tab.key}」`"
            :aria-label="`关闭「${tab.key}」`"
            @click.stop="closeTab(tab.id)"
          >
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" width="12" height="12">
              <path d="M18 6 6 18M6 6l12 12" />
            </svg>
          </button>
        </div>

        <button
          type="button"
          class="new-tab-btn"
          title="新建搜索标签（保留当前搜索在后台继续）"
          aria-label="新建搜索标签"
          @click="requestNewTab"
        >
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" width="14" height="14">
            <path d="M12 5v14M5 12h14" />
          </svg>
        </button>
      </div>

      <div class="search-tabs-global-actions">
        <button
          type="button"
          class="back-btn"
          title="收起回书架（后台搜索继续运行）"
          @click="backToShelf"
        >
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" width="16" height="16">
            <path d="m15 18-6-6 6-6" />
          </svg>
          收起回书架
        </button>
        <button
          v-if="tabs.length > 1"
          type="button"
          class="close-all-btn"
          title="停止并关闭所有搜索标签"
          @click="closeAllTabs"
        >
          关闭全部
        </button>
      </div>
    </div>

    <template v-if="activeTab">
      <div class="search-header">
        <h2>
          搜索 "{{ activeTab.key }}"
          <span v-if="activeTab.isSearching" class="searching-indicator">
            <span class="dot-pulse"></span>
            搜索中...
          </span>
          <span v-else-if="activeTab.errorMsg" class="error-indicator">搜索受阻</span>
          <span v-else-if="activeTab.paused" class="paused-indicator">已停止</span>
          <span v-else class="result-count">({{ rankedResults.length }} 个结果)</span>
          <button
            v-if="activeTab.resultsFromCache"
            type="button"
            class="cache-badge"
            title="结果来自上次搜索，点击重新搜索"
            @click="refreshSearch"
          >缓存 ⟳</button>
        </h2>
        <div class="search-header-actions">
          <button
            v-if="activeTab.isSearching"
            type="button"
            class="stop-btn"
            title="停止当前标签搜索"
            aria-label="停止搜索"
            @click="stopSearch"
          >
            <svg viewBox="0 0 24 24" fill="currentColor" width="14" height="14">
              <rect x="5" y="5" width="14" height="14" rx="2" />
            </svg>
            停止搜索
          </button>
          <button
            v-else-if="activeTab.paused"
            type="button"
            class="continue-btn"
            title="继续搜索剩余书源"
            @click="continueSearch"
          >
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" width="14" height="14">
              <path d="m5 3 14 9-14 9V3z" />
            </svg>
            继续搜索
          </button>
          <button
            v-else-if="activeTab.errorMsg"
            type="button"
            class="continue-btn"
            title="重新搜索"
            @click="refreshSearch"
          >
            重新搜索
          </button>
        </div>
      </div>

      <div class="search-filters">
        <div class="filter-tabs" role="tablist" aria-label="搜索范围">
          <button
            type="button"
            class="filter-tab"
            :class="{ active: activeTab.scope === 'all' }"
            @click="setScope('all')"
          >
            全部书源
          </button>
          <button
            type="button"
            class="filter-tab"
            :class="{ active: activeTab.scope === 'group' }"
            @click="setScope('group')"
          >
            按分组
          </button>
          <button
            type="button"
            class="filter-tab"
            :class="{ active: activeTab.scope === 'source' }"
            @click="setScope('source')"
          >
            单个书源
          </button>
        </div>

        <div v-if="activeTab.scope === 'group'" class="filter-select-wrap">
          <select
            :value="activeTab.group"
            class="filter-select"
            @change="handleGroupChange"
          >
            <option v-for="group in sourceGroups" :key="group" :value="group">
              {{ group }}
            </option>
          </select>
        </div>

        <div v-else-if="activeTab.scope === 'source'" class="filter-select-wrap">
          <select
            :value="activeTab.sourceUrl"
            class="filter-select"
            @change="handleSourceChange"
          >
            <option v-for="source in sourceOptions" :key="source.bookSourceUrl" :value="source.bookSourceUrl">
              {{ source.bookSourceName }}
            </option>
          </select>
        </div>
      </div>

      <div
        v-if="activeTab.errorMsg && !activeTab.isSearching"
        class="search-error-banner"
        role="alert"
      >
        <div class="search-error-text">
          <strong>无法完成搜索：</strong>
          <span>{{ activeTab.errorMsg }}</span>
        </div>
        <div class="search-error-actions">
          <button
            v-if="!appStore.isWebMode && activeTab.errorMsg.includes('书源')"
            type="button"
            class="search-error-primary"
            @click="openSourceManager"
          >
            打开书源管理
          </button>
          <button
            type="button"
            class="search-error-retry"
            @click="refreshSearch"
          >
            重新搜索
          </button>
        </div>
      </div>

      <BookGrid
        v-if="!activeTab.errorMsg || rankedResults.length > 0"
        :books="rankedResults"
        :is-search="true"
        :shelf-book-urls="shelfBookUrls"
        :shelf-book-keys="shelfBookKeys"
        :loading="activeTab.isSearching && rankedResults.length === 0"
        :animate="false"
        empty-text="未找到相关书籍"
        @click="handleBookClick"
        @info="handleBookInfo"
        @addToShelf="handleAddToShelf"
        @contextmenu="handleBookContextMenu"
      />
    </template>

    <BookDetailModal
      v-model="showBookDetail"
      :book="selectedBook"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { storeToRefs } from 'pinia'
import { useBookshelfStore } from '../stores/bookshelf'
import { useAppStore } from '../stores/app'
import { useSourceStore } from '../stores/source'
import { useSearchTabsStore, type SearchScope } from '../stores/searchTabs'
import { saveBook } from '../api/bookshelf'
import { isBookOnShelf } from '../utils/bookEdit'
import { rankSearchResults, shelfMatchKey } from '../utils/searchRank'
import { shouldResearchForSourceChange } from '../utils/searchSourceChange'
import BookGrid from './BookGrid.vue'
import BookDetailModal from './BookDetailModal.vue'
import { showContextMenu } from '../composables/useContextMenu'
import type { Book, SearchBook } from '../types'

const emit = defineEmits<{
  back: []
}>()

const shelfStore = useBookshelfStore()
const appStore = useAppStore()
const sourceStore = useSourceStore()
const searchTabsStore = useSearchTabsStore()

const { tabs, activeTab, activeTabId } = storeToRefs(searchTabsStore)

const resultsContainerRef = ref<HTMLElement | null>(null)
const tabsScrollRef = ref<HTMLElement | null>(null)
const showBookDetail = ref(false)
const selectedBook = ref<Book | SearchBook | null>(null)

const sourceByUrl = computed(() => {
  return new Map(sourceStore.sources.map((source) => [source.bookSourceUrl, source]))
})

const shelfBookUrls = computed(() => {
  return new Set(shelfStore.books.map((book) => book.bookUrl))
})

const shelfBookKeys = computed(() => {
  return new Set(shelfStore.books.map((book) => shelfMatchKey(book)))
})

const sourceGroups = computed(() => {
  const groups = new Set<string>()
  for (const source of sourceStore.sources.filter((item) => item.enabled !== false)) {
    const parts = (source.bookSourceGroup || '')
      .split(/[;,，；、|/]/)
      .map((item) => item.trim())
      .filter(Boolean)
    for (const group of parts) {
      groups.add(group)
    }
  }
  return Array.from(groups).sort((a, b) => a.localeCompare(b, 'zh-Hans-CN'))
})

const sourceOptions = computed(() => {
  return [...sourceStore.sources]
    .filter((source) => source.enabled !== false)
    .sort((a, b) => {
      const orderDiff = (a.customOrder ?? 0) - (b.customOrder ?? 0)
      if (orderDiff !== 0) return orderDiff
      return a.bookSourceName.localeCompare(b.bookSourceName, 'zh-Hans-CN')
    })
})

const enabledSourceUrls = computed(() => {
  return new Set(sourceOptions.value.map((source) => source.bookSourceUrl))
})

const enabledSourceSignature = computed(() => {
  return sourceOptions.value.map((source) => source.bookSourceUrl).join('\n')
})

const rankedResults = computed<SearchBook[]>(() => {
  const tab = activeTab.value
  if (!tab) return []
  const enriched = tab.results
    .filter((book) => enabledSourceUrls.value.has(book.origin))
    .map((book) => {
      const source = sourceByUrl.value.get(book.origin)
      return {
        ...book,
        bookSourceUrls: book.bookSourceUrls?.filter((url) => enabledSourceUrls.value.has(url)),
        sourceCandidates: book.sourceCandidates?.filter((candidate) => (
          enabledSourceUrls.value.has(candidate.origin)
        )),
        originName: book.originName || source?.bookSourceName || book.origin,
        originGroup: book.originGroup || source?.bookSourceGroup,
      }
    })
  return rankSearchResults(enriched, tab.key)
})

function ensureSelectionForActiveTab() {
  const tab = activeTab.value
  if (!tab) return
  if (tab.scope === 'group') {
    const valid = tab.group && sourceGroups.value.includes(tab.group)
    if (!valid && sourceGroups.value.length > 0) {
      searchTabsStore.updateTabSelectionSilently(tab.id, { group: sourceGroups.value[0] })
    }
  }
  if (tab.scope === 'source') {
    const valid = sourceOptions.value.some((source) => source.bookSourceUrl === tab.sourceUrl)
    if (!valid && sourceOptions.value.length > 0) {
      searchTabsStore.updateTabSelectionSilently(tab.id, { sourceUrl: sourceOptions.value[0].bookSourceUrl })
    }
  }
}

function handleTabsWheel(event: WheelEvent) {
  const el = tabsScrollRef.value
  if (!el || el.scrollWidth <= el.clientWidth + 1) return
  const delta = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY
  if (delta !== 0) {
    event.preventDefault()
    el.scrollLeft += delta
  }
}

function handleResultsScroll() {
  const el = resultsContainerRef.value
  const tab = activeTab.value
  if (!el || !tab) return
  searchTabsStore.saveTabScrollTop(tab.id, el.scrollTop)
  if (tab.isSearching || tab.paused) return
  const { scrollTop, scrollHeight, clientHeight } = el
  if (scrollTop + clientHeight >= scrollHeight - 160) {
    searchTabsStore.loadMoreForTab(tab.id)
  }
}

function activateTab(tabId: string) {
  const current = activeTab.value
  if (current && resultsContainerRef.value) {
    searchTabsStore.saveTabScrollTop(current.id, resultsContainerRef.value.scrollTop)
  }
  searchTabsStore.activateTab(tabId)
}

function closeTab(tabId: string) {
  searchTabsStore.closeTab(tabId, shelfStore.books)
}

function closeAllTabs() {
  searchTabsStore.closeAllTabs(shelfStore.books)
  emit('back')
}

function requestNewTab() {
  searchTabsStore.requestNewTabFocus()
}

function stopSearch() {
  if (!activeTab.value) return
  searchTabsStore.stopTabSearch(activeTab.value.id)
}

function continueSearch() {
  if (!activeTab.value) return
  searchTabsStore.continueTabSearch(activeTab.value.id)
}

function refreshSearch() {
  if (!activeTab.value) return
  searchTabsStore.refreshTabSearch(activeTab.value.id, shelfStore.books)
}

function openSourceManager() {
  appStore.showSourceManager = true
}

function backToShelf() {
  if (activeTab.value && resultsContainerRef.value) {
    searchTabsStore.saveTabScrollTop(activeTab.value.id, resultsContainerRef.value.scrollTop)
  }
  emit('back')
}

function setScope(scope: SearchScope) {
  const tab = activeTab.value
  if (!tab) return
  let group = tab.group
  let sourceUrl = tab.sourceUrl
  if (scope === 'group' && (!group || !sourceGroups.value.includes(group))) {
    group = sourceGroups.value[0] || ''
  }
  if (scope === 'source' && (!sourceUrl || !sourceOptions.value.some((s) => s.bookSourceUrl === sourceUrl))) {
    sourceUrl = sourceOptions.value[0]?.bookSourceUrl || ''
  }
  searchTabsStore.changeTabScope(tab.id, { scope, group, sourceUrl }, shelfStore.books)
}

function handleGroupChange(event: Event) {
  const tab = activeTab.value
  if (!tab) return
  const group = (event.target as HTMLSelectElement).value
  searchTabsStore.changeTabScope(tab.id, { scope: 'group', group }, shelfStore.books)
}

function handleSourceChange(event: Event) {
  const tab = activeTab.value
  if (!tab) return
  const sourceUrl = (event.target as HTMLSelectElement).value
  searchTabsStore.changeTabScope(tab.id, { scope: 'source', sourceUrl }, shelfStore.books)
}

watch(activeTabId, () => {
  ensureSelectionForActiveTab()
  nextTick(() => {
    const el = resultsContainerRef.value
    if (!el || !activeTab.value) return
    el.scrollTo({ top: activeTab.value.scrollTop })
    handleResultsScroll()
  })
})

watch([sourceGroups, sourceOptions], () => {
  ensureSelectionForActiveTab()
}, { immediate: true })

let mountedSourceSignature = ''

watch(enabledSourceSignature, (next, previous) => {
  const baseline = mountedSourceSignature
  if (!shouldResearchForSourceChange({
    hasSearchKey: Boolean(activeTab.value?.key),
    previous,
    next,
    baseline,
  })) {
    if (next && !previous) mountedSourceSignature = next
    return
  }
  mountedSourceSignature = next
  if (activeTab.value) {
    searchTabsStore.refreshTabSearch(activeTab.value.id, shelfStore.books)
  }
})

onMounted(async () => {
  await sourceStore.fetchSources(true).catch(() => undefined)
  ensureSelectionForActiveTab()
  mountedSourceSignature = enabledSourceSignature.value
  nextTick(() => {
    const el = resultsContainerRef.value
    if (el && activeTab.value) {
      el.scrollTo({ top: activeTab.value.scrollTop })
      handleResultsScroll()
    }
  })
})

onUnmounted(() => {
  // 卸载时仅保存滚动位置，绝不关闭后台搜索流，保证切去阅读页或回书架时搜索不中断。
  if (activeTab.value && resultsContainerRef.value) {
    searchTabsStore.saveTabScrollTop(activeTab.value.id, resultsContainerRef.value.scrollTop)
  }
})

function handleBookClick(book: Book | SearchBook) {
  selectedBook.value = book
  showBookDetail.value = true
}

function handleBookInfo(book: Book | SearchBook) {
  selectedBook.value = book
  showBookDetail.value = true
}

async function handleAddToShelf(book: Book | SearchBook) {
  if (isBookOnShelf(book, shelfStore.books)) {
    appStore.showToast(`"${book.name}" 已在书架中`, 'warning')
    return
  }
  try {
    await saveBook({
      name: book.name,
      author: book.author,
      bookUrl: book.bookUrl,
      origin: book.origin,
      coverUrl: book.coverUrl,
      sourceCandidates: (book as SearchBook).sourceCandidates,
    })
    await shelfStore.fetchBooks()
    appStore.showToast('成功加入书架', 'success')
  } catch (e: unknown) {
    appStore.showToast((e as Error).message, 'error')
  }
}

function handleBookContextMenu({ book, event }: { book: Book | SearchBook; event: MouseEvent }) {
  const inShelf = shelfBookUrls.value.has(book.bookUrl)
    || shelfBookKeys.value.has(shelfMatchKey(book))
  const menuItems = [
    { label: '查看详情', action: () => handleBookInfo(book) },
    { divider: true },
    inShelf
      ? { label: '已在书架', disabled: true }
      : { label: '加入书架', action: () => handleAddToShelf(book) },
  ]
  showContextMenu(event, menuItems, book)
}
</script>

<style scoped>
.search-results {
  height: 100%;
  min-height: 0;
  overflow: auto;
  padding: 0 var(--space-6);
}

.search-tabs-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  padding: var(--space-3) 0 var(--space-2);
  border-bottom: 1px solid var(--color-divider);
}

.search-tabs-scroll {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex: 1 1 auto;
  min-width: 0;
  overflow-x: auto;
  scrollbar-width: none;
}

.search-tabs-scroll::-webkit-scrollbar {
  display: none;
}

.search-tab-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
  max-width: 220px;
  height: 32px;
  padding: 0 8px 0 10px;
  border-radius: var(--radius-full);
  border: 1px solid var(--color-border-light);
  background: var(--color-bg-elevated);
  color: var(--color-text-secondary);
  font-size: var(--text-xs);
  cursor: pointer;
  user-select: none;
  transition: all var(--duration-fast);
}

.search-tab-pill:hover {
  color: var(--color-text);
  border-color: var(--color-border);
  background: var(--color-bg-hover);
}

.search-tab-pill.active {
  color: var(--color-primary-soft-text);
  background: var(--color-primary-soft-bg);
  border-color: var(--color-primary-border);
  font-weight: 600;
}

.tab-spinner {
  width: 10px;
  height: 10px;
  flex: 0 0 auto;
  border-radius: 50%;
  border: 1.5px solid color-mix(in srgb, var(--color-primary) 25%, transparent);
  border-top-color: var(--color-primary);
  animation: tab-spin 0.8s linear infinite;
}

@keyframes tab-spin {
  to {
    transform: rotate(360deg);
  }
}

.tab-dot {
  width: 7px;
  height: 7px;
  flex: 0 0 auto;
  border-radius: 50%;
}

.tab-dot.is-done {
  background: #22c55e;
}

.tab-dot.is-error {
  background: var(--color-danger, #ef4444);
}

.tab-dot.is-paused {
  background: var(--color-text-tertiary);
}

.tab-title {
  max-width: 120px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tab-count {
  font-variant-numeric: tabular-nums;
  padding: 0 5px;
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--color-text) 8%, transparent);
  font-size: 11px;
  line-height: 1.5;
  color: var(--color-text-tertiary);
}

.search-tab-pill.active .tab-count {
  color: var(--color-primary-soft-text);
  background: color-mix(in srgb, var(--color-primary) 16%, transparent);
}

.tab-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  border-radius: 50%;
  color: var(--color-text-tertiary);
  transition: all var(--duration-fast);
}

.tab-close:hover {
  color: var(--color-text);
  background: color-mix(in srgb, var(--color-text) 12%, transparent);
}

.new-tab-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: 0 0 auto;
  width: 30px;
  height: 30px;
  border-radius: 50%;
  border: 1px dashed var(--color-border);
  color: var(--color-text-secondary);
  transition: all var(--duration-fast);
}

.new-tab-btn:hover {
  color: var(--color-primary);
  border-color: var(--color-primary-border);
  background: var(--color-primary-soft-bg);
}

.search-tabs-global-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex: 0 0 auto;
}

.close-all-btn {
  padding: 6px 10px;
  border-radius: var(--radius-md);
  font-size: var(--text-xs);
  color: var(--color-text-tertiary);
  border: 1px solid var(--color-border-light);
  transition: all var(--duration-fast);
}

.close-all-btn:hover {
  color: var(--color-text);
  background: var(--color-bg-hover);
}

.search-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: var(--space-4) 0;
  gap: var(--space-4);
}

.search-header h2 {
  font-size: var(--text-xl);
  font-weight: 700;
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

.result-count {
  font-size: var(--text-sm);
  font-weight: 400;
  color: var(--color-text-tertiary);
}

.searching-indicator {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  font-size: var(--text-sm);
  font-weight: 400;
  color: var(--color-primary);
}

.paused-indicator {
  display: inline-flex;
  align-items: center;
  font-size: var(--text-sm);
  font-weight: 400;
  color: var(--color-text-tertiary);
}

.error-indicator {
  display: inline-flex;
  align-items: center;
  font-size: var(--text-sm);
  font-weight: 500;
  color: var(--color-danger, #dc2626);
}

.search-error-banner {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  margin-bottom: var(--space-4);
  padding: var(--space-4);
  border-radius: var(--radius-lg);
  border: 1px solid color-mix(in srgb, var(--color-danger, #ef4444) 30%, transparent);
  background: color-mix(in srgb, var(--color-danger, #ef4444) 8%, var(--color-bg-elevated));
  color: var(--color-text);
}

.search-error-text {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: var(--space-1);
  font-size: var(--text-sm);
  line-height: 1.5;
}

.search-error-text strong {
  color: var(--color-danger, #dc2626);
}

.search-error-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-shrink: 0;
}

.search-error-primary,
.search-error-retry {
  padding: 6px 14px;
  border-radius: var(--radius-md);
  font-size: var(--text-xs);
  font-weight: 500;
  transition: all var(--duration-fast);
}

.search-error-primary {
  color: var(--color-primary-soft-text);
  background: var(--color-primary-soft-bg);
  border: 1px solid var(--color-primary-border);
}

.search-error-primary:hover {
  background: var(--color-primary-soft-bg-hover);
}

.search-error-retry {
  color: var(--color-text-secondary);
  background: var(--color-bg-elevated);
  border: 1px solid var(--color-border);
}

.search-error-retry:hover {
  color: var(--color-text);
  background: var(--color-bg-hover);
}

.dot-pulse {
  display: inline-block;
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--color-primary);
  animation: pulse 1.2s infinite ease-in-out;
}

@keyframes pulse {
  0%, 80%, 100% {
    transform: scale(0.6);
    opacity: 0.5;
  }
  40% {
    transform: scale(1);
    opacity: 1;
  }
}

.back-btn {
  display: flex;
  align-items: center;
  gap: var(--space-1);
  padding: 6px 12px;
  border-radius: var(--radius-md);
  font-size: var(--text-xs);
  font-weight: 500;
  color: var(--color-text-secondary);
  border: 1px solid var(--color-border);
  transition: all var(--duration-fast);
}

.search-header-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex: 0 0 auto;
}

.stop-btn,
.continue-btn {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-2) var(--space-4);
  border-radius: var(--radius-md);
  font-size: var(--text-sm);
  font-weight: 500;
  color: var(--color-text-secondary);
  background: transparent;
  border: 1px solid var(--color-border);
  transition: all var(--duration-fast);
}

.stop-btn {
  color: var(--color-text-tertiary);
}

.stop-btn:hover {
  color: var(--color-text);
  background: var(--color-bg-hover);
}

.continue-btn {
  color: var(--color-primary-soft-text);
  background: var(--color-primary-soft-bg);
  border: 1px solid var(--color-primary-border);
}

.continue-btn:hover {
  background: var(--color-primary-soft-bg-hover);
}

.back-btn:hover {
  background: var(--color-bg-hover);
  color: var(--color-text);
}

.cache-badge {
  display: inline-block;
  margin-left: var(--space-2);
  padding: 1px 6px;
  border: 1px solid var(--color-border-light);
  border-radius: var(--radius-full);
  background: transparent;
  color: var(--color-text-tertiary);
  font-family: inherit;
  font-size: var(--text-xs);
  font-weight: 400;
  line-height: 1.6;
  vertical-align: middle;
  cursor: pointer;
  transition: color var(--duration-fast), border-color var(--duration-fast);
}

.cache-badge:hover {
  color: var(--color-primary);
  border-color: var(--color-primary-border);
}

.search-filters {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  margin-bottom: var(--space-5);
}

.filter-tabs {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  padding: 4px;
  border-radius: var(--radius-full);
  background: var(--color-bg-elevated);
  border: 1px solid var(--color-border-light);
}

.filter-tab {
  min-height: 34px;
  padding: 0 var(--space-4);
  border-radius: var(--radius-full);
  font-size: var(--text-sm);
  font-weight: 500;
  color: var(--color-text-secondary);
  transition: all var(--duration-fast);
}

.filter-tab:hover {
  color: var(--color-text);
  background: var(--color-bg-hover);
}

.filter-tab.active {
  color: var(--color-primary-soft-text);
  background: var(--color-primary-soft-bg);
}

.filter-select-wrap {
  min-width: min(100%, 280px);
}

.filter-select {
  width: 100%;
  min-height: 40px;
  padding: 0 var(--space-4);
  border-radius: var(--radius-lg);
  border: 1px solid var(--color-border);
  background: var(--color-bg-elevated);
  color: var(--color-text);
  font-size: var(--text-sm);
}

@media (max-width: 720px) {
  .search-results {
    padding: 0 var(--space-4);
  }

  .search-tabs-bar {
    flex-direction: column;
    align-items: stretch;
  }

  .search-tabs-global-actions {
    justify-content: flex-end;
  }

  .search-header {
    flex-direction: column;
    align-items: stretch;
  }

  .search-header h2 {
    flex-wrap: wrap;
  }

  .search-header-actions {
    width: 100%;
  }

  .search-header-actions .stop-btn,
  .search-header-actions .continue-btn {
    flex: 1;
    justify-content: center;
  }

  .filter-tabs {
    width: 100%;
    justify-content: space-between;
  }

  .filter-tab {
    flex: 1;
    padding: 0 var(--space-2);
  }

  .filter-select-wrap {
    width: 100%;
    min-width: 0;
  }
}
</style>
