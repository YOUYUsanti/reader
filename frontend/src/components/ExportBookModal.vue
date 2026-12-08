<template>
  <Teleport to="body">
    <Transition name="fade">
      <div v-if="modelValue" class="modal-overlay"></div>
    </Transition>
    <Transition name="scale">
      <div v-if="modelValue" class="modal-container" @click.self="close">
        <section class="export-modal" :class="{ exporting }" aria-labelledby="export-title">
          <header class="modal-head">
            <div>
              <p class="eyebrow">本地备份</p>
              <h2 id="export-title">导出书籍</h2>
            </div>
            <button v-if="!exporting && !pickingFolder && !switchingSource" class="icon-btn" aria-label="关闭导出" @click="close">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <path d="M18 6 6 18M6 6l12 12" />
              </svg>
            </button>
          </header>

          <div v-if="!exporting" class="layout">
            <aside class="book-pane" aria-label="选择书籍">
              <div class="pane-head">
                <span>书架</span>
                <strong>{{ selectedBooks.length }}/{{ books.length }}</strong>
              </div>
              <div class="pane-search-wrap">
                <div class="book-search">
                  <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
                    <circle cx="11" cy="11" r="7" />
                    <path d="m20 20-3.5-3.5" />
                  </svg>
                  <input
                    v-model="searchKeyword"
                    type="text"
                    class="book-search-input"
                    placeholder="搜索书名、作者等"
                    aria-label="搜索待导出书籍"
                    spellcheck="false"
                    autocomplete="off"
                    @keydown.esc.stop="searchKeyword = ''"
                  />
                  <button
                    v-if="searchKeyword"
                    type="button"
                    class="book-search-clear"
                    aria-label="清除搜索"
                    @click="searchKeyword = ''"
                  >
                    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" aria-hidden="true">
                      <path d="M6 6l12 12M18 6 6 18" />
                    </svg>
                  </button>
                </div>
                <div v-if="hasSearchQuery" class="search-match-meta">
                  <span>匹配 {{ visibleBooks.length }} 本</span>
                </div>
              </div>
              <div class="book-list">
                <label
                  v-for="book in visibleBooks"
                  :key="book.bookUrl"
                  class="book-item"
                  :class="{ selected: selectedUrls.has(book.bookUrl) }"
                >
                  <input type="checkbox" :checked="selectedUrls.has(book.bookUrl)" @change="toggle(book.bookUrl)" />
                  <span class="book-meta">
                    <span class="book-name">{{ book.name }}</span>
                    <span class="book-sub">
                      <span class="book-author">{{ book.author || '未知作者' }}</span>
                      <span
                        v-if="bookBadge(book)"
                        class="cache-badge"
                        :class="`tone-${bookBadge(book)!.tone}`"
                      >{{ bookBadge(book)!.label }}</span>
                    </span>
                  </span>
                </label>
                <div v-if="books.length === 0" class="empty-hint">书架还没有书籍</div>
                <div v-else-if="visibleBooks.length === 0" class="empty-hint search-empty">
                  <span>没有匹配的书籍</span>
                  <button type="button" class="link-btn" @click="searchKeyword = ''">清除搜索</button>
                </div>
              </div>
              <div class="pane-actions">
                <button type="button" :disabled="visibleBooks.length === 0" @click="selectVisibleOrAll">
                  {{ hasSearchQuery ? '全选匹配项' : '全选' }}
                </button>
                <button type="button" :disabled="selectedBooks.length === 0" @click="clearSelection">
                  {{ selectedBooks.length > 0 ? `清空已选 (${selectedBooks.length})` : '清空已选' }}
                </button>
              </div>
            </aside>

            <div class="settings-pane">
              <section
                v-if="hasBatchOutcomes || switchedPendingRangeBooks.length > 0"
                class="settings-panel rescue-panel"
                role="status"
                aria-label="导出结果与异常处理"
              >
                <div class="panel-head">
                  <h3>{{ failedItems.length || switchedPendingRangeBooks.length ? '导出异常与原地处理' : '本次导出结果' }}</h3>
                  <button
                    type="button"
                    class="link-btn"
                    :disabled="switchingSource"
                    @click="clearBatchOutcomes"
                  >收起</button>
                </div>

                <div
                  v-for="pending in switchedPendingRangeBooks"
                  :key="pending.bookUrl"
                  class="switched-range-tip"
                >
                  <p>
                    《{{ pending.bookName }}》已切换到新书源「{{ pending.sourceName }}」。该书此前设置了自定义章节范围
                    <code>{{ pending.range }}</code>，新源目录章数可能不同，请确认后再重导：
                  </p>
                  <div class="rescue-actions">
                    <button
                      type="button"
                      class="rescue-btn primary"
                      :disabled="pickingFolder || switchingSource"
                      @click="retrySwitchedPendingBook(pending, false)"
                    >按原范围重导此书</button>
                    <button
                      type="button"
                      class="rescue-btn"
                      :disabled="pickingFolder || switchingSource"
                      @click="retrySwitchedPendingBook(pending, true)"
                    >清空范围导全部</button>
                  </div>
                </div>

                <div v-if="failedItems.length" class="rescue-list">
                  <article
                    v-for="item in failedItems"
                    :key="`${item.bookUrl || item.name}`"
                    class="rescue-card"
                    :class="{ 'is-local-error': item.stopReason === 'local_error' }"
                  >
                    <div class="rescue-card-head">
                      <strong>{{ item.name }}</strong>
                      <span v-if="item.stopReason === 'circuit_open'" class="rescue-pill warn">书源熔断</span>
                      <span v-else-if="item.stopReason === 'local_error'" class="rescue-pill danger">本地异常</span>
                      <span v-else class="rescue-pill neutral">导出失败</span>
                    </div>
                    <p class="rescue-reason">{{ item.circuitReason || item.error }}</p>
                    <p v-if="failedItemCachedCount(item) > 0" class="rescue-meta">
                      本地已保留 {{ failedItemCachedCount(item) }} 章缓存未丢失（换源后将按新目录重新缓存，旧缓存默认暂留）
                    </p>
                    <div class="rescue-actions">
                      <button
                        v-if="canSwitchSourceForFailed(item)"
                        type="button"
                        class="rescue-btn primary"
                        :disabled="switchingSource || pickingFolder"
                        @click="toggleInlineSourcePanel(item)"
                      >
                        {{ switchingBookUrl === item.bookUrl ? '收起换源面板' : '原地换书源并重导' }}
                      </button>
                      <button
                        v-if="failedItemCachedCount(item) > 0 && findShelfBook(item.bookUrl)"
                        type="button"
                        class="rescue-btn"
                        :disabled="switchingSource || pickingFolder"
                        @click="exportCachedOnlyForFailed(item)"
                      >先导出已缓存 {{ failedItemCachedCount(item) }} 章</button>
                      <button
                        v-if="canSwitchSourceForFailed(item)"
                        type="button"
                        class="rescue-btn ghost"
                        :disabled="switchingSource || pickingFolder"
                        @click="openInCacheManager(item.bookUrl)"
                      >去缓存管理</button>
                      <button
                        v-if="!canSwitchSourceForFailed(item) && findShelfBook(item.bookUrl)"
                        type="button"
                        class="rescue-btn"
                        :disabled="switchingSource || pickingFolder"
                        @click="retryFailedBookDirect(item)"
                      >重试此书</button>
                    </div>

                    <div
                      v-if="switchingBookUrl === item.bookUrl && activeSwitchPanelBook"
                      class="inline-switch-wrap"
                    >
                      <CacheSourceSwitchPanel
                        :book="activeSwitchPanelBook"
                        :has-active-task="false"
                        :switching="switchingSource"
                        :old-cached-count="activeSwitchPanelBook.cachedChapterCount"
                        :old-cache-size-text="formatBytes(activeSwitchPanelBook.cacheSizeBytes)"
                        :confirm-label="activeSwitchConfirmLabel"
                        :notice-text="activeSwitchNoticeText"
                        :enable-smart-probe="true"
                        :reference-chapter-count="activeSwitchPanelBook.totalChapterCount"
                        @close="switchingBookUrl = null"
                        @confirm="handleExportSourceSwitchConfirm"
                      />
                    </div>
                  </article>
                </div>

                <div v-if="doneItems.length" class="rescue-done-list">
                  <p class="rescue-done-title">已成功导出 {{ doneItems.length }} 本（重导失败书不会覆盖以下文件）</p>
                  <div v-for="(item, idx) in doneItems" :key="`${item.path}-${idx}`" class="done-item compact">
                    <div class="done-item-head">
                      <strong>{{ item.name }}</strong>
                      <span v-if="item.meta" class="done-item-meta">{{ item.meta }}</span>
                    </div>
                    <span>{{ item.path }}</span>
                  </div>
                </div>
              </section>

              <section class="settings-panel" :class="{ wide: hasBatchOutcomes || switchedPendingRangeBooks.length > 0 }">
                <h3>导出格式</h3>
                <div class="format-options">
                  <button type="button" :class="{ active: format === 'txt' }" @click="format = 'txt'">
                    <strong>TXT</strong>
                    <span>通用纯文本</span>
                  </button>
                  <button type="button" :class="{ active: format === 'epub' }" @click="format = 'epub'">
                    <strong>EPUB</strong>
                    <span>保留目录</span>
                  </button>
                </div>
              </section>

              <section class="settings-panel wide">
                <h3>缺失章节</h3>
                <label class="auto-download-option" :class="{ active: autoDownloadMissing }">
                  <input v-model="autoDownloadMissing" type="checkbox" />
                  <span class="auto-download-text">
                    <strong>导出前自动下载未缓存章节</strong>
                    <span>{{ autoDownloadHint }}</span>
                  </span>
                </label>
              </section>

              <section class="settings-panel wide">
                <div class="panel-head">
                  <h3>章节范围</h3>
                  <button type="button" class="link-btn" :disabled="selectedBooks.length !== 1" @click="useCurrentProgress">
                    从当前进度起
                  </button>
                </div>
                <p class="panel-desc">每本书可单独设置；留空表示导出全部章节。</p>
                <div v-if="selectedBooks.length === 0" class="chapter-empty">先选择要导出的书</div>
                <div v-else class="range-list">
                  <div v-for="book in selectedBooks" :key="book.bookUrl" class="range-row">
                    <span class="range-book">{{ book.name }}</span>
                    <input v-model="chapterRanges[book.bookUrl]" type="text" placeholder="全部章节" spellcheck="false" autocomplete="off" />
                  </div>
                </div>
                <p v-if="rangeError" class="range-error">{{ rangeError }}</p>
                <p class="range-help">例：1-50,80 表示导出第 1 到 50 章和第 80 章。</p>
              </section>
            </div>
          </div>

          <div v-else class="progress-body">
            <div class="progress-title">
              <div>
                <p>{{ stageTitle }}</p>
                <h3>{{ currentBookName || selectedBooks[0]?.name }}</h3>
              </div>
              <strong>{{ overallPercent }}%</strong>
            </div>
            <div class="progress-track">
              <div class="progress-fill" :style="{ width: `${overallPercent}%` }"></div>
            </div>
            <div class="progress-meta">
              <span v-if="chapterTotal > 0">{{ doneCount }}/{{ chapterTotal }} 章</span>
              <span>{{ progressHint }}</span>
            </div>
            <div v-if="doneItems.length" class="result-list">
              <div v-for="(item, idx) in doneItems" :key="`${item.path}-${idx}`" class="done-item">
                <div class="done-item-head">
                  <strong>{{ item.name }}</strong>
                  <span v-if="item.meta" class="done-item-meta">{{ item.meta }}</span>
                </div>
                <span>{{ item.path }}</span>
              </div>
            </div>
            <div v-if="failedItems.length" class="result-list failed">
              <div v-for="(item, idx) in failedItems" :key="`${item.name}-${idx}`" class="done-item">
                <strong>{{ item.name }}</strong>
                <span>{{ item.error }}</span>
              </div>
            </div>
          </div>

          <footer class="modal-foot">
            <template v-if="!exporting">
              <span class="foot-summary">{{ switchingSource ? '正在切换书源并准备重导…' : (pickingFolder ? '请在系统弹窗中选择导出目录…' : exportSummary) }}</span>
              <button class="ghost-btn" :disabled="pickingFolder || switchingSource" @click="close">关闭</button>
              <button class="primary-btn" :disabled="!canExport || pickingFolder || switchingSource" @click="startExport">
                {{ pickingFolder ? '选择目录中…' : '开始导出' }}
              </button>
            </template>
            <template v-else>
              <span class="foot-summary">{{ batchFinishedCount }}/{{ exportBookTotal }} 本完成</span>
              <button class="ghost-btn danger" :disabled="cancelling" @click="cancelExport">
                {{ cancelling ? '取消中…' : '取消导出' }}
              </button>
            </template>
          </footer>
        </section>
      </div>
    </Transition>
  </Teleport>
</template>

<script setup lang="ts">
import { computed, onUnmounted, reactive, ref, watch } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { useBookshelfStore } from '../stores/bookshelf'
import { useAppStore } from '../stores/app'
import { saveBookProgress, setBookSource } from '../api/bookshelf'
import { getCacheManifest, getCacheOverview } from '../api/cache'
import { toError } from '../api/invoke'
import { newSseTaskId, openSse, type SseLike } from '../api/sse'
import { isTauriRuntime } from '../api/transport'
import { filterShelfBooks, normalizeShelfKeyword } from '../utils/bookshelfFilter'
import { resolveStrictChapterIndexByTitle } from '../utils/chapterMatch'
import { isLocalBook } from '../utils/localBook'
import CacheSourceSwitchPanel from './CacheSourceSwitchPanel.vue'
import {
  buildFromCurrentProgressRange,
  buildSwitchedPendingRetryRanges,
  calcExportProgressPercent,
  formatBookCacheBadge,
  formatExportCompletionMessage,
  formatExportSummary,
  isRecoverableExportSourceError,
  migrateExportStateAfterSourceSwitch,
  normalizeExportFailedPayload,
  normalizePickedExportFolder,
  pruneChapterRanges,
  resolveExportProgressHint,
  resolveExportStageTitle,
  resolveFailedBookCachedCount,
  selectVisibleOrAllBooks,
  summarizeSelectedCacheNeeds,
  toggleBookSelection,
  updateSwitchedPendingBooksForBatch,
  validateExportRanges,
  type BookCacheBadge,
  type BookCacheStatusSummary,
  type ExportDoneItem,
  type ExportFailedItem,
  type ExportProgressStage,
  type SwitchedPendingRangeBook,
} from '../utils/exportBooks'
import type { Book, CacheBookOverview, SearchBook } from '../types'

const props = defineProps<{ modelValue: boolean }>()
const emit = defineEmits<{
  (e: 'update:modelValue', v: boolean): void
  (e: 'openCacheManager', bookUrl: string): void
}>()
const shelfStore = useBookshelfStore()
const appStore = useAppStore()
const books = computed<Book[]>(() => shelfStore.books)
const searchKeyword = ref('')
const normalizedKeyword = computed(() => normalizeShelfKeyword(searchKeyword.value))
const hasSearchQuery = computed(() => normalizedKeyword.value.length > 0)
const visibleBooks = computed<Book[]>(() => (
  hasSearchQuery.value ? filterShelfBooks(books.value, normalizedKeyword.value) : books.value
))
const selectedUrls = ref<Set<string>>(new Set())
const chapterRanges = reactive<Record<string, string>>({})
const format = ref<'txt' | 'epub'>('txt')
const autoDownloadMissing = ref(true)
const cacheOverviewMap = ref<Map<string, BookCacheStatusSummary>>(new Map())
const cacheOverviewFullMap = ref<Map<string, CacheBookOverview>>(new Map())
const cacheOverviewLoaded = ref(false)
const cacheOverviewFailed = ref(false)
const runtimeError = ref('')
const pickingFolder = ref(false)
const startingBatch = ref(false)
const cancelling = ref(false)
const exporting = ref(false)
const switchingSource = ref(false)
const switchingBookUrl = ref<string | null>(null)
const lastExportFolder = ref<string | null>(null)
const switchedPendingRangeBooks = ref<SwitchedPendingRangeBook[]>([])
const currentBookName = ref('')
const doneCount = ref(0)
const chapterTotal = ref(0)
const exportBookTotal = ref(0)
const batchFinishedCount = ref(0)
const chapterTitle = ref('')
const progressStage = ref<ExportProgressStage>('')
const downloadedChapterCount = ref(0)
const missingChapterCount = ref(0)
const failedChapterCount = ref(0)
const doneItems = ref<ExportDoneItem[]>([])
const failedItems = ref<ExportFailedItem[]>([])
let activeBatchBooks: Book[] = []
let stream: SseLike | null = null
let activeTaskId: string | null = null
let cancelTimer: ReturnType<typeof setTimeout> | null = null
let cacheFetchSeq = 0
let disposed = false

const isDesktop = computed(() => isTauriRuntime())
const hasBatchOutcomes = computed(() => doneItems.value.length > 0 || failedItems.value.length > 0)

const selectedBooks = computed(() => books.value.filter((book) => selectedUrls.value.has(book.bookUrl)))
const rangeValidation = computed(() => validateExportRanges(selectedBooks.value, chapterRanges))
const rangeError = computed(() => (
  rangeValidation.value.valid ? runtimeError.value : rangeValidation.value.error
))
const canExport = computed(() => selectedBooks.value.length > 0 && rangeValidation.value.valid)
const exportSummary = computed(() => formatExportSummary(selectedBooks.value, chapterRanges))
const selectedCacheSummary = computed(() => summarizeSelectedCacheNeeds(selectedBooks.value, cacheOverviewMap.value))
const autoDownloadHint = computed(() => {
  if (!autoDownloadMissing.value) {
    return '仅导出本地已下载章节，未下载章节将被跳过'
  }
  if (selectedBooks.value.length === 0) {
    return '检测到有未下载章节时，导出前自动先下载并保存到本地缓存'
  }
  const summary = selectedCacheSummary.value
  if (summary.onlineBookCount === 0) {
    return '当前均为本地书籍，无需下载'
  }
  if (!cacheOverviewLoaded.value) {
    return cacheOverviewFailed.value
      ? '导出前若检测到未下载章节，将自动先下载并保存到本地缓存'
      : '正在读取本地缓存状态，未下载章节将在导出前自动下载'
  }
  if (summary.uncachedBookCount === 0) {
    return '所选书籍已全部下载，导出时直接复用本地缓存'
  }
  if (summary.knownMissingChapters > 0 && summary.unknownTocBookCount > 0) {
    return `检测到约 ${summary.knownMissingChapters} 章未下载（另含 ${summary.unknownTocBookCount} 本待同步目录），导出前将自动先下载`
  }
  if (summary.knownMissingChapters > 0) {
    return `检测到约 ${summary.knownMissingChapters} 章未下载，导出前将自动先下载并保存到本地缓存`
  }
  return `所选 ${summary.uncachedBookCount} 本书尚未下载完整，导出前将自动先下载再导出`
})
const overallPercent = computed(() => calcExportProgressPercent({
  exportBookTotal: exportBookTotal.value,
  selectedBookCount: selectedBooks.value.length,
  finishedBookCount: batchFinishedCount.value,
  doneChapterCount: doneCount.value,
  chapterTotal: chapterTotal.value,
}))
const stageTitle = computed(() => resolveExportStageTitle(progressStage.value))
const progressHint = computed(() => resolveExportProgressHint({
  chapterTotal: chapterTotal.value,
  chapterTitle: chapterTitle.value,
  stage: progressStage.value,
  downloadedCount: downloadedChapterCount.value,
  missingCount: missingChapterCount.value,
  failedChapters: failedChapterCount.value,
  cancelling: cancelling.value,
}))

const activeSwitchFailedItem = computed<ExportFailedItem | null>(() => {
  if (!switchingBookUrl.value) return null
  return failedItems.value.find((item) => item.bookUrl === switchingBookUrl.value) ?? null
})

const activeSwitchPanelBook = computed<CacheBookOverview | null>(() => {
  const target = activeSwitchFailedItem.value
  if (!target) return null
  const overview = cacheOverviewFullMap.value.get(target.bookUrl)
  if (overview) return overview
  const shelfBook = findShelfBook(target.bookUrl)
  return {
    bookUrl: shelfBook?.bookUrl ?? target.bookUrl,
    name: shelfBook?.name ?? target.name,
    author: shelfBook?.author ?? '',
    origin: shelfBook?.origin ?? target.origin,
    originName: shelfBook?.originName,
    coverUrl: shelfBook?.coverUrl,
    totalChapterCount: shelfBook?.totalChapterNum ?? 0,
    cachedChapterCount: failedItemCachedCount(target),
    failedCount: 0,
    updatedAt: Date.now(),
    failedChapters: [],
    cacheSizeBytes: 0,
  }
})

const activeSwitchConfirmLabel = computed(() => {
  const target = activeSwitchFailedItem.value
  if (!target) return '切换并重导此书'
  const customRange = (chapterRanges[target.bookUrl] || '').trim()
  return customRange ? '切换到此书源（随后确认范围）' : '切换并立即重导此书'
})

const activeSwitchNoticeText = computed(() => {
  const target = activeSwitchFailedItem.value
  const oldCached = target ? failedItemCachedCount(target) : 0
  const customRange = target ? (chapterRanges[target.bookUrl] || '').trim() : ''
  const base = oldCached > 0
    ? `将更改书架中本书的默认书源，并按新源目录重新下载导出；旧源 ${oldCached} 章缓存默认暂留硬盘（闲置 24 小时后可能自动回收），不计入新源进度。`
    : '将更改书架中本书的默认书源，并按新源目录重新下载导出（不跨源混拼旧缓存）。'
  return customRange
    ? `${base} 注意：该书已设置自定义章节范围（${customRange}），切换后需确认范围再重导。`
    : base
})

function findShelfBook(bookUrl: string): Book | undefined {
  if (!bookUrl) return undefined
  return books.value.find((b) => b.bookUrl === bookUrl)
}

function canSwitchSourceForFailed(item: ExportFailedItem): boolean {
  const shelfBook = findShelfBook(item.bookUrl)
  return isRecoverableExportSourceError(item, isDesktop.value, shelfBook) && !!shelfBook
}

function failedItemCachedCount(item: ExportFailedItem): number {
  return resolveFailedBookCachedCount(item, cacheOverviewMap.value.get(item.bookUrl))
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

function bookBadge(book: Book): BookCacheBadge | null {
  if (isLocalBook(book)) {
    return formatBookCacheBadge(book, null)
  }
  if (!cacheOverviewLoaded.value) {
    return null
  }
  return formatBookCacheBadge(book, cacheOverviewMap.value.get(book.bookUrl))
}

async function refreshCacheOverview() {
  const seq = ++cacheFetchSeq
  cacheOverviewFailed.value = false
  try {
    const list = await getCacheOverview()
    if (disposed || seq !== cacheFetchSeq) return
    const next = new Map<string, BookCacheStatusSummary>()
    const nextFull = new Map<string, CacheBookOverview>()
    for (const item of list) {
      next.set(item.bookUrl, {
        cachedChapterCount: item.cachedChapterCount,
        totalChapterCount: item.totalChapterCount,
        failedCount: item.failedCount,
      })
      nextFull.set(item.bookUrl, item)
    }
    cacheOverviewMap.value = next
    cacheOverviewFullMap.value = nextFull
    cacheOverviewLoaded.value = true
    cacheOverviewFailed.value = false
  } catch {
    if (disposed || seq !== cacheFetchSeq) return
    cacheOverviewFailed.value = true
  }
}

function clearCancelTimer() {
  if (cancelTimer !== null) {
    clearTimeout(cancelTimer)
    cancelTimer = null
  }
}

function closeStream() {
  clearCancelTimer()
  stream?.close()
  stream = null
  activeTaskId = null
}

function resetBookProgress() {
  chapterTotal.value = 0
  doneCount.value = 0
  chapterTitle.value = ''
  progressStage.value = ''
  downloadedChapterCount.value = 0
  missingChapterCount.value = 0
  failedChapterCount.value = 0
}

function syncPreset() {
  if (exporting.value || pickingFolder.value || switchingSource.value) return
  searchKeyword.value = ''
  runtimeError.value = ''
  doneItems.value = []
  failedItems.value = []
  switchingBookUrl.value = null
  switchedPendingRangeBooks.value = []
  lastExportFolder.value = null
  selectedUrls.value = new Set(
    shelfStore.editMode && shelfStore.selectedBookUrls.size > 0 ? shelfStore.selectedBookUrls : [],
  )
  pruneChapterRanges(chapterRanges, selectedUrls.value)
  void refreshCacheOverview()
}

function clearBatchOutcomes() {
  if (switchingSource.value) return
  doneItems.value = []
  failedItems.value = []
  switchingBookUrl.value = null
  switchedPendingRangeBooks.value = []
  runtimeError.value = ''
}

function toggleInlineSourcePanel(item: ExportFailedItem) {
  if (switchingSource.value) return
  switchingBookUrl.value = switchingBookUrl.value === item.bookUrl ? null : item.bookUrl
}

function openInCacheManager(bookUrl: string) {
  if (exporting.value || pickingFolder.value || switchingSource.value) return
  emit('openCacheManager', bookUrl)
}

function toggle(url: string) {
  selectedUrls.value = toggleBookSelection(selectedUrls.value, url)
  if (!selectedUrls.value.has(url)) delete chapterRanges[url]
}

function selectVisibleOrAll() {
  selectedUrls.value = selectVisibleOrAllBooks(
    selectedUrls.value,
    books.value,
    visibleBooks.value,
    hasSearchQuery.value,
  )
}

function clearSelection() {
  selectedUrls.value = new Set()
  pruneChapterRanges(chapterRanges, selectedUrls.value)
}

function useCurrentProgress() {
  const book = selectedBooks.value[0]
  if (!book) return
  chapterRanges[book.bookUrl] = buildFromCurrentProgressRange(book)
}

function close() {
  if (exporting.value || pickingFolder.value || switchingSource.value) return
  emit('update:modelValue', false)
}

async function pickFolderOrReuse(reuseFolder: string | null): Promise<string | null> {
  if (reuseFolder) return reuseFolder
  pickingFolder.value = true
  try {
    // 走 Rust 独立有主非阻塞命令：显式绑定主窗句柄 + 选框期间临时解除置顶并在退出时恢复。
    const selected = await invoke<string | null>('pick_export_folder')
    const normalized = normalizePickedExportFolder(selected)
    if (normalized) {
      lastExportFolder.value = normalized
    }
    return normalized
  } catch (err: unknown) {
    const msg = toError(err, '打开目录选择器失败').message
    runtimeError.value = msg
    appStore.showToast(msg, 'error')
    return null
  } finally {
    pickingFolder.value = false
  }
}

async function runExportBatch(options: {
  booksToExport: Book[]
  rangesToExport: Record<string, string>
  selectedFormat: 'txt' | 'epub'
  autoDownload: boolean
  reuseFolder?: string | null
  preserveExistingResults?: boolean
}) {
  if (startingBatch.value || pickingFolder.value || exporting.value || switchingSource.value) return
  if (options.booksToExport.length === 0) return

  startingBatch.value = true
  try {
    runtimeError.value = ''
    if (!isTauriRuntime()) {
      const msg = '仅桌面端支持导出书籍到本地目录'
      runtimeError.value = msg
      appStore.showToast(msg, 'error')
      return
    }

    const folder = await pickFolderOrReuse(options.reuseFolder ?? null)
    if (!folder || disposed || !props.modelValue) {
      return
    }

    const retryUrlSet = new Set(options.booksToExport.map((b) => b.bookUrl))
    if (options.preserveExistingResults) {
      failedItems.value = failedItems.value.filter((item) => !retryUrlSet.has(item.bookUrl))
    } else {
      doneItems.value = []
      failedItems.value = []
    }
    switchingBookUrl.value = null
    switchedPendingRangeBooks.value = updateSwitchedPendingBooksForBatch(
      switchedPendingRangeBooks.value,
      retryUrlSet,
      Boolean(options.preserveExistingResults),
    )
    activeBatchBooks = [...options.booksToExport]

    resetBookProgress()
    currentBookName.value = options.booksToExport[0]?.name ?? ''
    exportBookTotal.value = options.booksToExport.length
    batchFinishedCount.value = 0
    cancelling.value = false
    exporting.value = true
    closeStream()
    const taskId = newSseTaskId('export')
    activeTaskId = taskId
    const batchStartDoneCount = doneItems.value.length
    const batchStartFailedCount = failedItems.value.length
    const activeStream = openSse(
      'export_books_sse',
      {
        books: options.booksToExport,
        format: options.selectedFormat,
        chapterRanges: options.rangesToExport,
        folder,
        taskId,
        autoDownloadMissing: options.autoDownload,
      },
      {
        cancel: {
          command: 'cancel_export_books',
          taskId,
        },
      },
    )
    stream = activeStream
    activeStream.onmessage = (event) => {
      if (stream !== activeStream) return
      const payload = event.data as {
        event?: string
        bookIndex?: number
        bookName?: string
        bookUrl?: string
        origin?: string
        done?: number
        total?: number
        stage?: ExportProgressStage
        downloadedCount?: number
        missingCount?: number
        failedChapters?: number
        downloadedChapters?: number
        skippedUncached?: number
        cachedChapters?: number | null
        chapterTitle?: string
        path?: string
        error?: string
        stopReason?: string | null
        circuitReason?: string | null
      }
      if (payload.event === 'progress') {
        currentBookName.value = payload.bookName ?? currentBookName.value
        doneCount.value = payload.done ?? doneCount.value
        chapterTotal.value = payload.total ?? chapterTotal.value
        progressStage.value = payload.stage ?? progressStage.value
        downloadedChapterCount.value = payload.downloadedCount ?? downloadedChapterCount.value
        missingChapterCount.value = payload.missingCount ?? missingChapterCount.value
        failedChapterCount.value = payload.failedChapters ?? failedChapterCount.value
        chapterTitle.value = payload.chapterTitle ?? ''
      } else if (payload.event === 'book_done') {
        const fallbackBook = typeof payload.bookIndex === 'number'
          ? activeBatchBooks[payload.bookIndex]
          : undefined
        const parts: string[] = []
        if ((payload.downloadedChapters ?? 0) > 0) parts.push(`自动下载 ${payload.downloadedChapters} 章`)
        if ((payload.skippedUncached ?? 0) > 0) parts.push(`跳过 ${payload.skippedUncached} 章未下载`)
        if ((payload.failedChapters ?? 0) > 0) parts.push(`${payload.failedChapters} 章失败`)
        doneItems.value.push({
          bookUrl: fallbackBook?.bookUrl,
          name: payload.bookName ?? fallbackBook?.name ?? '',
          path: payload.path ?? '',
          meta: parts.join(' · ') || undefined,
          failedChapters: payload.failedChapters,
        })
        batchFinishedCount.value += 1
        resetBookProgress()
      } else if (payload.event === 'book_failed') {
        const fallbackBook = typeof payload.bookIndex === 'number'
          ? activeBatchBooks[payload.bookIndex]
          : undefined
        failedItems.value.push(normalizeExportFailedPayload(payload, fallbackBook))
        batchFinishedCount.value += 1
        resetBookProgress()
      }
    }
    activeStream.addEventListener('end', (event) => {
      if (stream !== activeStream) return
      const payload = event.data as {
        succeeded?: number
        failed?: number
        failedChapters?: number
        downloadedChapters?: number
        skippedUncached?: number
        folder?: string
        cancelled?: boolean
      }
      exporting.value = false
      cancelling.value = false
      closeStream()
      void refreshCacheOverview()
      const newFailed = failedItems.value.slice(batchStartFailedCount)
      const newDone = doneItems.value.slice(batchStartDoneCount)
      if (!payload.cancelled && newFailed.length === 0 && newDone.length > 0) {
        runtimeError.value = ''
      }
      const summary = formatExportCompletionMessage(payload)
      appStore.showToast(summary.text, summary.type)
    })
    activeStream.onerror = (event) => {
      if (stream !== activeStream) return
      exporting.value = false
      cancelling.value = false
      closeStream()
      const raw = typeof event === 'object' && event !== null
        ? (event as { data?: unknown }).data
        : event
      const errMsg = typeof raw === 'object' && raw !== null && 'errorMsg' in raw
        ? String((raw as { errorMsg?: unknown }).errorMsg ?? '导出失败')
        : toError(raw, '导出失败').message
      runtimeError.value = errMsg
      appStore.showToast(errMsg, 'error')
    }
  } finally {
    startingBatch.value = false
  }
}

async function startExport() {
  if (pickingFolder.value || exporting.value || switchingSource.value || !rangeValidation.value.valid) return
  const booksToExport = [...selectedBooks.value]
  if (booksToExport.length === 0) return
  await runExportBatch({
    booksToExport,
    rangesToExport: { ...rangeValidation.value.ranges },
    selectedFormat: format.value,
    autoDownload: autoDownloadMissing.value,
    reuseFolder: null,
    preserveExistingResults: false,
  })
}

async function exportCachedOnlyForFailed(item: ExportFailedItem) {
  const shelfBook = findShelfBook(item.bookUrl)
  if (!shelfBook) return
  const rawRange = (chapterRanges[shelfBook.bookUrl] || '').trim()
  const singleValidation = validateExportRanges([shelfBook], chapterRanges)
  if (!singleValidation.valid) {
    runtimeError.value = singleValidation.error
    return
  }
  await runExportBatch({
    booksToExport: [shelfBook],
    rangesToExport: rawRange ? singleValidation.ranges : {},
    selectedFormat: format.value,
    autoDownload: false,
    reuseFolder: lastExportFolder.value,
    preserveExistingResults: true,
  })
}

async function retryFailedBookDirect(item: ExportFailedItem) {
  const shelfBook = findShelfBook(item.bookUrl)
  if (!shelfBook) return
  const singleValidation = validateExportRanges([shelfBook], chapterRanges)
  if (!singleValidation.valid) {
    runtimeError.value = singleValidation.error
    return
  }
  await runExportBatch({
    booksToExport: [shelfBook],
    rangesToExport: singleValidation.ranges,
    selectedFormat: format.value,
    autoDownload: autoDownloadMissing.value,
    reuseFolder: lastExportFolder.value,
    preserveExistingResults: true,
  })
}

async function retrySwitchedPendingBook(pending: SwitchedPendingRangeBook, clearRange: boolean) {
  const shelfBook = findShelfBook(pending.bookUrl)
  if (!shelfBook) {
    switchedPendingRangeBooks.value = switchedPendingRangeBooks.value.filter(
      (item) => item.bookUrl !== pending.bookUrl,
    )
    return
  }
  if (clearRange) {
    delete chapterRanges[shelfBook.bookUrl]
  } else if (pending.range.trim()) {
    chapterRanges[shelfBook.bookUrl] = pending.range.trim()
  }
  const singleValidation = buildSwitchedPendingRetryRanges(shelfBook, pending, clearRange)
  if (!singleValidation.valid) {
    runtimeError.value = singleValidation.error
    return
  }
  await runExportBatch({
    booksToExport: [shelfBook],
    rangesToExport: singleValidation.ranges,
    selectedFormat: format.value,
    autoDownload: true,
    reuseFolder: lastExportFolder.value,
    preserveExistingResults: true,
  })
}

async function handleExportSourceSwitchConfirm(candidate: SearchBook, cleanOldCache: boolean) {
  const target = activeSwitchFailedItem.value
  if (!target || switchingSource.value) return
  const oldBookUrl = target.bookUrl
  const shelfBook = findShelfBook(oldBookUrl)
  if (!shelfBook) {
    appStore.showToast('当前书籍绑定已变更，请刷新书架后重试', 'warning')
    switchingBookUrl.value = null
    await shelfStore.fetchBooks({ prefetch: false }).catch(() => undefined)
    return
  }

  switchingSource.value = true
  const previousDurTitle = shelfBook.durChapterTitle
  try {
    const updated = await setBookSource({
      bookUrl: oldBookUrl,
      newUrl: candidate.bookUrl,
      bookSourceUrl: candidate.origin,
      name: shelfBook.name,
      author: shelfBook.author,
      coverUrl: shelfBook.coverUrl,
      intro: shelfBook.intro,
      kind: shelfBook.kind,
      latestChapterTitle: shelfBook.latestChapterTitle,
      durChapterIndex: shelfBook.durChapterIndex,
      durChapterTitle: shelfBook.durChapterTitle,
      durChapterPos: shelfBook.durChapterPos,
      durChapterTime: shelfBook.durChapterTime,
      cleanOldCache,
    })

    await shelfStore.fetchBooks({ prefetch: false }).catch(() => undefined)
    await refreshCacheOverview()

    // 若新源清单已有目录且旧阅读标题唯一匹配，静默校准阅读索引。
    if (previousDurTitle) {
      const manifest = await getCacheManifest(updated.bookUrl).catch(() => null)
      if (manifest?.chapters?.length) {
        const matched = resolveStrictChapterIndexByTitle(manifest.chapters, previousDurTitle)
        if (matched !== null && matched !== (updated.durChapterIndex ?? 0)) {
          await saveBookProgress({
            bookUrl: updated.bookUrl,
            index: matched,
            position: updated.durChapterPos ?? 0,
          }).catch(() => undefined)
        }
      }
    }

    const migrated = migrateExportStateAfterSourceSwitch({
      selectedUrls: selectedUrls.value,
      chapterRanges,
      oldBookUrl,
      newBookUrl: updated.bookUrl,
    })
    selectedUrls.value = migrated.selectedUrls
    for (const key of Object.keys(chapterRanges)) {
      if (!(key in migrated.chapterRanges)) {
        delete chapterRanges[key]
      }
    }
    for (const [k, v] of Object.entries(migrated.chapterRanges)) {
      chapterRanges[k] = v
    }

    failedItems.value = failedItems.value.filter((item) => item.bookUrl !== oldBookUrl)
    switchingBookUrl.value = null

    const sourceName = updated.originName || updated.origin || candidate.origin
    const latestBook = findShelfBook(updated.bookUrl) ?? updated

    if (migrated.hadCustomRange) {
      switchedPendingRangeBooks.value = [
        ...switchedPendingRangeBooks.value.filter(
          (item) => item.bookUrl !== oldBookUrl && item.bookUrl !== latestBook.bookUrl,
        ),
        {
          bookUrl: latestBook.bookUrl,
          bookName: latestBook.name,
          sourceName,
          range: migrated.chapterRanges[latestBook.bookUrl] || '',
        },
      ]
      appStore.showToast(`已切换到 ${sourceName}，请确认自定义章节范围后继续导出`, 'warning')
      return
    }

    appStore.showToast(`已切换到 ${sourceName}，正在按新源目录重新导出…`, 'success')
    switchingSource.value = false
    await runExportBatch({
      booksToExport: [latestBook],
      rangesToExport: {},
      selectedFormat: format.value,
      autoDownload: true,
      reuseFolder: lastExportFolder.value,
      preserveExistingResults: true,
    })
  } catch (err: unknown) {
    const message = toError(err, '切换书源失败').message
    appStore.showToast(`换源失败：${message}`, 'error')
  } finally {
    switchingSource.value = false
  }
}

async function cancelExport() {
  if (!stream || !activeTaskId || cancelling.value) return
  const taskIdToCancel = activeTaskId
  const targetStream = stream
  cancelling.value = true
  clearCancelTimer()
  // 保持订阅与锁定直至后端发出该 taskId 的终态事件；超 6 秒仅给友好进度提示，绝不提前摘流或放行重入。
  cancelTimer = setTimeout(() => {
    if (stream !== targetStream || !cancelling.value) return
    appStore.showToast('取消请求已发出，正在等待后台安全收尾…', 'warning')
  }, 6000)
  try {
    await invoke('cancel_export_books', { req: { taskId: taskIdToCancel } })
  } catch (err: unknown) {
    if (stream !== targetStream) return
    clearCancelTimer()
    cancelling.value = false
    const msg = toError(err, '发送取消请求失败').message
    appStore.showToast(`取消未确认：${msg}`, 'error')
  }
}

watch(() => props.modelValue, (visible) => {
  if (visible) syncPreset()
})
watch(chapterRanges, () => {
  runtimeError.value = ''
}, { deep: true })
onUnmounted(() => {
  disposed = true
  closeStream()
})
</script>

<style scoped>
.modal-overlay { position: fixed; inset: 0; z-index: var(--z-overlay); background: rgba(24,28,32,.52); backdrop-filter: blur(5px); }
.modal-container { position: fixed; inset: 0; z-index: var(--z-modal); display: grid; place-items: center; padding: clamp(14px,3vw,32px); }
.export-modal { width: min(880px,100%); max-height: min(82vh,760px); display: flex; flex-direction: column; overflow: hidden; background: var(--color-bg-elevated); border: 1px solid var(--color-border); border-radius: var(--radius-xl); box-shadow: var(--shadow-xl); }
.export-modal.exporting { width: min(620px,100%); }
.modal-head { display: flex; align-items: flex-start; justify-content: space-between; padding: 24px 26px 18px; border-bottom: 1px solid var(--color-border); }
.eyebrow { margin: 0 0 5px; font-size: 11px; letter-spacing: .1em; color: var(--color-primary); }
.modal-head h2 { margin: 0; font-size: 24px; line-height: 1.2; letter-spacing: -.02em; }
.icon-btn { display: grid; place-items: center; width: 34px; height: 34px; border: none; border-radius: var(--radius-md); background: transparent; color: var(--color-text-tertiary); cursor: pointer; }
.icon-btn:hover { background: var(--color-bg-sunken); color: var(--color-text); }
.icon-btn svg { width: 19px; height: 19px; }
.layout { display: grid; grid-template-columns: minmax(240px,34%) minmax(0,1fr); min-height: 0; flex: 1; }
.book-pane { display: flex; flex-direction: column; min-height: 0; border-right: 1px solid var(--color-border); background: color-mix(in srgb, var(--color-bg-sunken) 58%, transparent); }
.pane-head, .panel-head, .progress-title { display: flex; align-items: center; justify-content: space-between; }
.pane-head { padding: 16px 18px 10px; font-size: 12px; color: var(--color-text-tertiary); }
.pane-head strong { font-variant-numeric: tabular-nums; color: var(--color-text); }
.pane-search-wrap { padding: 0 14px 10px; }
.book-search { display: flex; align-items: center; gap: 6px; padding: 0 10px; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: var(--color-bg-elevated); color: var(--color-text-tertiary); transition: border-color .15s ease, color .15s ease; }
.book-search:focus-within { border-color: var(--color-primary); color: var(--color-text-secondary); }
.book-search > svg { width: 14px; height: 14px; flex-shrink: 0; }
.book-search-input { flex: 1; min-width: 0; border: 0; background: transparent; padding: 7px 0; font-size: 13px; color: var(--color-text); outline: none; }
.book-search-input::placeholder { color: var(--color-text-tertiary); }
.book-search-clear { display: inline-flex; align-items: center; justify-content: center; width: 18px; height: 18px; flex-shrink: 0; border: 0; border-radius: 50%; background: transparent; color: var(--color-text-tertiary); cursor: pointer; }
.book-search-clear:hover { color: var(--color-text); }
.book-search-clear svg { width: 11px; height: 11px; }
.search-match-meta { margin-top: 6px; padding: 0 2px; font-size: 11px; color: var(--color-text-tertiary); font-variant-numeric: tabular-nums; }
.book-list { flex: 1; overflow-y: auto; padding: 0 10px 10px 14px; }
.book-item { display: flex; align-items: center; gap: 9px; min-height: 40px; padding: 8px 10px; border-radius: var(--radius-md); cursor: pointer; }
.book-item:hover { background: var(--color-bg-elevated); }
.book-item.selected { background: var(--color-primary-bg); }
.book-item input { width: 15px; height: 15px; flex-shrink: 0; accent-color: var(--color-primary); }
.book-meta { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
.book-name { overflow: hidden; font-size: 14px; text-overflow: ellipsis; white-space: nowrap; }
.book-sub { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.book-author { min-width: 0; overflow: hidden; font-size: 11px; color: var(--color-text-tertiary); text-overflow: ellipsis; white-space: nowrap; }
.cache-badge { flex-shrink: 0; padding: 1px 6px; border-radius: 999px; font-size: 10px; line-height: 1.5; font-variant-numeric: tabular-nums; border: 1px solid transparent; }
.cache-badge.tone-ready, .cache-badge.tone-local { background: rgba(22, 163, 74, .1); color: #15803d; border-color: rgba(22, 163, 74, .22); }
.cache-badge.tone-partial { background: rgba(217, 119, 6, .1); color: #b45309; border-color: rgba(217, 119, 6, .22); }
.cache-badge.tone-empty { background: var(--color-bg-sunken); color: var(--color-text-tertiary); border-color: var(--color-border); }
.pane-actions { display: flex; gap: 8px; padding: 12px 14px; border-top: 1px solid var(--color-border); }
.pane-actions button { flex: 1; min-height: 32px; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: transparent; color: var(--color-text-secondary); cursor: pointer; }
.pane-actions button:hover:not(:disabled) { border-color: var(--color-primary-border); color: var(--color-primary); }
.pane-actions button:disabled { opacity: .45; cursor: not-allowed; }
.empty-hint, .chapter-empty { display: grid; place-items: center; min-height: 120px; color: var(--color-text-tertiary); }
.search-empty { display: flex; flex-direction: column; justify-content: center; gap: 6px; font-size: 13px; }
.settings-pane { min-height: 0; overflow-y: auto; padding: 18px; }
.settings-panel { padding: 18px; border: 1px solid var(--color-border); border-radius: var(--radius-lg); background: var(--color-bg-elevated); box-shadow: 0 10px 28px rgba(27,34,40,.05); }
.settings-panel.wide { margin-top: 14px; }
.settings-panel h3 { margin: 0; font-size: 15px; letter-spacing: -.01em; }
.rescue-panel { border-color: color-mix(in srgb, #d97706 32%, var(--color-border)); background: color-mix(in srgb, #d97706 4%, var(--color-bg-elevated)); }
.rescue-list { display: flex; flex-direction: column; gap: 10px; margin-top: 12px; }
.rescue-card { display: flex; flex-direction: column; gap: 6px; padding: 12px; border: 1px solid color-mix(in srgb, #dc2626 24%, var(--color-border)); border-radius: var(--radius-md); background: var(--color-bg-elevated); }
.rescue-card.is-local-error { border-color: color-mix(in srgb, #dc2626 42%, var(--color-border)); }
.rescue-card-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.rescue-card-head strong { font-size: 13.5px; color: var(--color-text); }
.rescue-pill { padding: 1px 7px; border-radius: 999px; font-size: 11px; font-weight: 500; flex-shrink: 0; }
.rescue-pill.warn { background: rgba(217, 119, 6, .14); color: #b45309; }
.rescue-pill.danger { background: rgba(220, 38, 38, .12); color: #dc2626; }
.rescue-pill.neutral { background: var(--color-bg-sunken); color: var(--color-text-secondary); }
.rescue-reason { margin: 0; font-size: 12px; line-height: 1.5; color: #dc2626; word-break: break-word; }
.rescue-meta { margin: 0; font-size: 11.5px; line-height: 1.45; color: var(--color-text-tertiary); font-variant-numeric: tabular-nums; }
.rescue-actions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 4px; }
.rescue-btn { min-height: 30px; padding: 4px 11px; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: var(--color-bg); color: var(--color-text-secondary); font-size: 12px; font-weight: 500; cursor: pointer; }
.rescue-btn:hover:not(:disabled) { border-color: var(--color-primary-border); color: var(--color-primary); }
.rescue-btn.primary { border-color: var(--color-primary); background: var(--color-primary); color: #fff; }
.rescue-btn.primary:hover:not(:disabled) { opacity: .92; color: #fff; }
.rescue-btn.ghost { background: transparent; }
.rescue-btn:focus-visible { outline: 2px solid var(--color-primary); outline-offset: 2px; }
.rescue-btn:disabled { opacity: .48; cursor: not-allowed; }
.inline-switch-wrap { margin-top: 8px; }
.switched-range-tip { margin-top: 10px; padding: 10px 12px; border: 1px solid color-mix(in srgb, var(--color-primary) 30%, var(--color-border)); border-radius: var(--radius-md); background: var(--color-primary-bg); }
.switched-range-tip p { margin: 0 0 8px; font-size: 12px; line-height: 1.5; color: var(--color-text); }
.switched-range-tip code { padding: 1px 5px; border-radius: 4px; background: var(--color-bg-elevated); font-size: 11.5px; }
.rescue-done-list { margin-top: 12px; padding-top: 10px; border-top: 1px dashed var(--color-border); display: flex; flex-direction: column; gap: 6px; }
.rescue-done-title { margin: 0; font-size: 11.5px; color: #15803d; font-weight: 500; }
.done-item.compact { padding: 8px 10px; }
.format-options { display: grid; grid-template-columns: repeat(2,minmax(0,1fr)); gap: 10px; margin-top: 14px; }
.format-options button { display: flex; flex-direction: column; gap: 3px; padding: 12px; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: transparent; cursor: pointer; text-align: left; }
.format-options button strong { font-size: 15px; }
.format-options button span, .panel-desc, .range-help { font-size: 12px; color: var(--color-text-tertiary); }
.format-options button.active { border-color: var(--color-primary-border); background: var(--color-primary-bg); box-shadow: inset 0 0 0 1px var(--color-primary-border); }
.auto-download-option { display: flex; align-items: flex-start; gap: 10px; margin-top: 12px; padding: 12px; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: transparent; cursor: pointer; transition: border-color .15s ease, background .15s ease; }
.auto-download-option.active { border-color: var(--color-primary-border); background: var(--color-primary-bg); }
.auto-download-option input { width: 15px; height: 15px; margin-top: 2px; flex-shrink: 0; accent-color: var(--color-primary); }
.auto-download-text { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.auto-download-text strong { font-size: 14px; font-weight: 600; color: var(--color-text); }
.auto-download-text span { font-size: 12px; line-height: 1.45; color: var(--color-text-tertiary); }
.done-item-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.done-item-meta { font-size: 11px; color: var(--color-primary); flex-shrink: 0; }
.panel-desc { margin: 6px 0 12px; }
.range-list { display: flex; flex-direction: column; gap: 8px; max-height: 260px; overflow-y: auto; }
.range-row { display: grid; grid-template-columns: minmax(90px,34%) minmax(0,1fr); align-items: center; gap: 10px; }
.range-book { overflow: hidden; font-size: 13px; text-overflow: ellipsis; white-space: nowrap; }
.range-row input { width: 100%; min-height: 34px; padding: 0 10px; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: var(--color-bg); color: var(--color-text); font-variant-numeric: tabular-nums; }
.range-row input:focus { border-color: var(--color-primary); outline: none; }
.range-error { margin: 8px 0 0; font-size: 12px; color: #dc2626; }
.range-help { margin: 9px 0 0; }
.link-btn { border: none; background: transparent; color: var(--color-primary); cursor: pointer; font-size: 12px; }
.link-btn:disabled { color: var(--color-text-tertiary); cursor: not-allowed; }
.progress-body { flex: 1; padding: 26px; overflow-y: auto; }
.progress-title h3 { margin: 3px 0 0; font-size: 18px; }
.progress-title p { margin: 0; font-size: 12px; color: var(--color-text-tertiary); }
.progress-title strong { font-size: 24px; font-variant-numeric: tabular-nums; }
.progress-track { height: 9px; margin-top: 18px; overflow: hidden; border-radius: 999px; background: var(--color-bg-sunken); }
.progress-fill { height: 100%; border-radius: inherit; background: linear-gradient(90deg,var(--color-primary),var(--color-primary-light)); transition: width .2s ease; }
.progress-meta { display: flex; justify-content: space-between; gap: 12px; margin-top: 9px; font-size: 12px; color: var(--color-text-tertiary); }
.progress-meta span:last-child { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.result-list { margin-top: 18px; display: flex; flex-direction: column; gap: 8px; }
.done-item { display: flex; flex-direction: column; gap: 2px; padding: 10px 12px; border-radius: var(--radius-md); background: var(--color-bg-sunken); font-size: 12px; }
.done-item strong { font-size: 13px; }
.done-item span { color: var(--color-text-tertiary); word-break: break-all; }
.result-list.failed .done-item { background: rgba(220,38,38,.08); }
.result-list.failed .done-item span { color: #dc2626; }
.modal-foot { display: flex; align-items: center; justify-content: flex-end; gap: 10px; padding: 15px 20px; border-top: 1px solid var(--color-border); }
.foot-summary { margin-right: auto; font-size: 12px; color: var(--color-text-tertiary); }
.primary-btn, .ghost-btn { min-width: 96px; min-height: 38px; border-radius: var(--radius-md); cursor: pointer; font-size: 14px; }
.primary-btn { border: 1px solid var(--color-primary-soft-border); background: var(--color-primary-soft-bg); color: var(--color-primary-soft-text); }
.primary-btn:hover:not(:disabled) { background: var(--color-primary-soft-bg-hover); border-color: var(--color-primary); }
.primary-btn:disabled { opacity: .48; cursor: not-allowed; }
.ghost-btn { border: 1px solid var(--color-border); background: transparent; color: var(--color-text-secondary); }
.ghost-btn:hover:not(:disabled) { border-color: var(--color-primary-border); color: var(--color-primary); }
.ghost-btn.danger:hover { border-color: #dc2626; color: #dc2626; }
@media (max-width: 760px) {
  .layout { grid-template-columns: 1fr; overflow-y: auto; }
  .book-pane { max-height: 260px; border-right: none; border-bottom: 1px solid var(--color-border); }
  .range-list { max-height: none; }
  .foot-summary { margin-right: 0; width: 100%; }
  .modal-foot { flex-wrap: wrap; }
}
</style>
