<template>
  <section class="csp-panel" tabindex="-1" aria-label="切换书源">
    <header class="csp-head">
      <div class="csp-head-main">
        <h4>切换书源</h4>
        <p>{{ book.name }} · 当前：{{ book.originName || book.origin }}</p>
      </div>
      <div class="csp-head-actions">
        <button
          v-if="enableSmartProbe && !probing"
          class="csp-icon-btn probe"
          type="button"
          :disabled="preparedResults.length === 0 || switching"
          title="对最匹配的最多 4 个候选源执行目录与 2 章正文只读抽检"
          @click="startSmartProbe"
        >自动探活选优</button>
        <button
          v-else-if="enableSmartProbe && probing"
          class="csp-icon-btn probe-stop"
          type="button"
          title="停止探活"
          @click="stopSmartProbe"
        >停止探活</button>
        <button
          v-if="searching"
          class="csp-icon-btn"
          type="button"
          title="停止搜索"
          @click="stopSearch"
        >停止</button>
        <button
          v-else
          class="csp-icon-btn"
          type="button"
          title="重新搜索书源"
          @click="startSearch(true)"
        >刷新</button>
        <button class="csp-icon-btn" type="button" title="返回" @click="$emit('close')">返回</button>
      </div>
    </header>

    <div v-if="enableSmartProbe && probeBanner" class="csp-probe-banner" :class="`tone-${probeBanner.tone}`" role="status">
      <span v-if="probing" class="csp-spinner small"></span>
      <span>{{ probeBanner.text }}</span>
    </div>

    <div class="csp-body">
      <div v-if="searching && !preparedResults.length" class="csp-status">
        <span class="csp-spinner"></span>
        <span>{{ scanProgressText || '正在搜索其他可用书源…' }}</span>
      </div>
      <div v-else-if="!preparedResults.length && !searching" class="csp-empty">
        {{ streamError || '暂未找到其他可用书源，可点击右上角「刷新」重搜。' }}
      </div>

      <div v-else class="csp-list">
        <button
          v-for="item in displayResults"
          :key="item.key"
          type="button"
          class="csp-item"
          :class="{ active: isSelected(item.book), recommended: bestProbedKey === item.key }"
          @click="selectedCandidate = item.book"
        >
          <span class="csp-item-top">
            <span class="csp-item-name">{{ sourceNameByOrigin(item.book.origin) }}</span>
            <span v-if="bestProbedKey === item.key" class="csp-badge best">探活推荐</span>
            <span v-if="!item.sameName" class="csp-badge warn">书名有差异</span>
            <span v-else-if="item.sameAuthor" class="csp-badge good">同名同作者</span>
          </span>
          <span class="csp-item-meta">
            <span v-if="item.book.author">{{ item.book.author }}</span>
            <span v-if="item.book.lastChapter" class="csp-item-latest" :title="item.book.lastChapter">
              {{ item.book.lastChapter }}
            </span>
          </span>
          <span v-if="item.probeBadge" class="csp-probe-tag" :class="`tone-${item.probeBadge.tone}`">
            {{ item.probeBadge.text }}
          </span>
        </button>
      </div>

      <div v-if="searching && preparedResults.length" class="csp-inline-loading">
        <span class="csp-spinner small"></span>
        <span>{{ scanProgressInlineText }}</span>
      </div>

      <div v-if="hasMoreSources && !searching" class="csp-more-wrap">
        <button class="csp-more-btn" type="button" :disabled="loadingMore" @click="loadMore">
          {{ loadingMore ? '加载中…' : '继续扫描更多书源' }}
        </button>
      </div>
    </div>

    <footer class="csp-foot">
      <div v-if="noticeText" class="csp-notice">
        {{ noticeText }}
      </div>
      <div v-else-if="hasActiveTask" class="csp-notice">
        切换前将自动停止当前缓存任务；新源目录与缓存按新书源独立统计。
      </div>
      <div v-else class="csp-notice">
        新源目录与缓存将独立统计（默认保留旧源缓存作切回退路）。
      </div>

      <label
        v-if="showCleanOldOption"
        class="csp-clean-check"
      >
        <input v-model="cleanOldCache" type="checkbox" :disabled="switching" />
        <span>同时清理旧源本地缓存与失败记录（{{ oldCachedCount }} 章 / {{ oldCacheSizeText }}）</span>
      </label>

      <div class="csp-foot-actions">
        <button class="csp-ghost" type="button" :disabled="switching" @click="$emit('close')">取消</button>
        <button
          class="csp-primary"
          type="button"
          :disabled="!selectedCandidate || switching"
          @click="confirmSwitch"
        >
          {{ switching ? '正在停止并切换…' : (confirmLabel || '切换到此书源') }}
        </button>
      </div>
    </footer>
  </section>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { useSourceStore } from '../stores/source'
import { probeExportSourceCandidate } from '../api/export'
import { getAvailableBookSourceSSE } from '../api/search'
import type { SseLike } from '../api/sse'
import {
  matchesSourceSwitchTitle,
  mergeSourceCandidates,
  normalizeSourceSwitchAuthor,
  normalizeSourceSwitchTitle,
  sourceCandidateKey,
} from '../utils/searchRank'
import {
  parseSourceSwitchMessage,
  type SourceSwitchProgress,
} from '../utils/sourceSwitchStream'
import {
  formatProbeBadge,
  MAX_SMART_PROBE_CANDIDATES,
  pickBestProbedCandidate,
  runBoundedSourceProbes,
  selectCandidatesForSmartProbe,
  type SmartProbeRecord,
} from '../utils/sourceProbe'
import {
  getSourceCandidateCache,
  mergeForCommit,
  sourceCandidateBookKey,
  sourceCatalogSignatureOf,
} from '../utils/sourceCandidateCache'
import type { CacheBookOverview, SearchBook } from '../types'

const props = defineProps<{
  book: CacheBookOverview
  hasActiveTask: boolean
  switching: boolean
  oldCachedCount: number
  oldCacheSizeText: string
  /** 自定义主确认按钮文案（如导出弹窗的「切换并重导此书」）。 */
  confirmLabel?: string
  /** 自定义底部风险与缓存隔离说明。 */
  noticeText?: string
  /** 开启只读候选源正文探活与自动推荐能力（不改书架、不写本地缓存）。 */
  enableSmartProbe?: boolean
  /** 参考总章数，用于判断探活候选目录是否完整。 */
  referenceChapterCount?: number
}>()

const emit = defineEmits<{
  close: []
  confirm: [candidate: SearchBook, cleanOldCache: boolean]
}>()

const sourceStore = useSourceStore()
const sourceCandidateCache = getSourceCandidateCache()

const searching = ref(false)
const loadingMore = ref(false)
const results = ref<SearchBook[]>([])
const lastIndex = ref(-1)
const hasMoreSources = ref(false)
const selectedCandidate = ref<SearchBook | null>(null)
const cleanOldCache = ref(false)
const probing = ref(false)
const probeDoneCount = ref(0)
const probeTotalCount = ref(0)
const probeRecords = ref<Map<string, SmartProbeRecord>>(new Map())
const scanProgress = ref<SourceSwitchProgress | null>(null)
const streamError = ref('')
let probeAbort: AbortController | null = null
let probeSeq = 0
let sse: SseLike | null = null

const scanProgressText = computed(() => {
  if (!scanProgress.value || scanProgress.value.total <= 0) return ''
  const { scanned, total, failed } = scanProgress.value
  return failed > 0
    ? `正在搜索其他可用书源…（已扫描 ${scanned}/${total}，跳过/失败 ${failed}）`
    : `正在搜索其他可用书源…（已扫描 ${scanned}/${total}）`
})

const scanProgressInlineText = computed(() => {
  if (!scanProgress.value || scanProgress.value.total <= 0) {
    return `继续探测更多书源…（已找到 ${preparedResults.value.length} 个）`
  }
  const { scanned, total } = scanProgress.value
  return `继续探测更多书源…（已找到 ${preparedResults.value.length} 个 · 已扫描 ${scanned}/${total}）`
})

function sourceKey(origin?: string) {
  return (origin || '').trim().replace(/\/+$/, '')
}

const enabledSourceOrigins = computed<Set<string> | null>(() => {
  if (!sourceStore.sources.length) return null
  return new Set(
    sourceStore.sources
      .filter((item) => item.enabled !== false)
      .map((item) => sourceKey(item.bookSourceUrl)),
  )
})

const sourceNameMap = computed(() => {
  const map = new Map<string, string>()
  for (const s of sourceStore.sources) {
    map.set(sourceKey(s.bookSourceUrl), s.bookSourceName || s.bookSourceUrl)
  }
  return map
})

function sourceNameByOrigin(origin: string) {
  return sourceNameMap.value.get(sourceKey(origin)) || origin
}

const preparedResults = computed(() => {
  const currentName = normalizeSourceSwitchTitle(props.book.name)
  const currentAuthor = normalizeSourceSwitchAuthor(props.book.author)
  const currentOriginKey = sourceKey(props.book.origin)

  return results.value
    .filter((item) => {
      if (item.bookUrl === props.book.bookUrl && sourceKey(item.origin) === currentOriginKey) {
        return false
      }
      if (enabledSourceOrigins.value && !enabledSourceOrigins.value.has(sourceKey(item.origin))) {
        return false
      }
      return matchesSourceSwitchTitle(item.name, props.book.name)
    })
    .map((book) => {
      const sameName = normalizeSourceSwitchTitle(book.name) === currentName
      const sameAuthor = !!currentAuthor && normalizeSourceSwitchAuthor(book.author) === currentAuthor
      const score = (sameName ? 3 : 0) + (sameAuthor ? 3 : 0) + (book.lastChapter ? 1 : 0)
      return { book, sameName, sameAuthor, score }
    })
    .sort((a, b) => b.score - a.score)
})

const bestProbedRecord = computed(() => (
  pickBestProbedCandidate([...probeRecords.value.values()])
))

const bestProbedKey = computed(() => bestProbedRecord.value?.candidateKey ?? null)

const referenceChapters = computed(() => (
  props.referenceChapterCount ?? props.book.totalChapterCount ?? 0
))

const displayResults = computed(() => {
  const map = probeRecords.value
  const refCount = referenceChapters.value
  return preparedResults.value
    .map((item, idx) => {
      const key = sourceCandidateKey(item.book)
      const record = map.get(key)
      const probeBadge = record ? formatProbeBadge(record, refCount) : null
      const probeRank = record
        ? record.status === 'done' && record.result?.reachable
          ? 10000 + record.score
          : record.status === 'probing'
            ? 500
            : -1000
        : 0
      return { ...item, key, probeBadge, probeRank, idx }
    })
    .sort((a, b) => b.probeRank - a.probeRank || a.idx - b.idx)
})

const probeBanner = computed<{ text: string; tone: 'info' | 'good' | 'warn' } | null>(() => {
  if (probing.value) {
    return {
      text: `正在只读抽检目录与正文（已完成 ${probeDoneCount.value}/${probeTotalCount.value} 个候选，不改书架、不写缓存）…`,
      tone: 'info',
    }
  }
  if (probeRecords.value.size === 0) return null
  const best = bestProbedRecord.value
  if (best?.result) {
    const name = sourceNameByOrigin(best.candidate.origin)
    return {
      text: `已自动选中探活最优源「${name}」（${best.result.chapterCount} 章 · 抽检 ${best.result.passedCount}/${best.result.sampledCount} 通过），确认无误即可切换`,
      tone: 'good',
    }
  }
  return {
    text: `已抽检 ${probeRecords.value.size} 个候选源，暂未发现正文全部通过的健康源；可点「刷新 / 扫描更多」或手动挑选其他书源`,
    tone: 'warn',
  }
})

const showCleanOldOption = computed(() => {
  if (!selectedCandidate.value) return false
  // 仅跨 URL 换源且旧源确有缓存或失败记录时提供「顺手清理旧源」勾选项；
  // 同 URL 换规则后端会自动隔离清空旧缓存，无需重复勾选。
  return selectedCandidate.value.bookUrl !== props.book.bookUrl
    && (props.oldCachedCount > 0 || props.book.failedCount > 0)
})

function isSelected(book: SearchBook) {
  return selectedCandidate.value?.bookUrl === book.bookUrl
    && sourceKey(selectedCandidate.value?.origin) === sourceKey(book.origin)
}

function cacheKey() {
  return sourceCandidateBookKey({
    name: props.book.name,
    author: props.book.author,
    bookUrl: props.book.bookUrl,
    origin: props.book.origin,
  })
}

function closeStream() {
  if (sse) {
    sse.close()
    sse = null
  }
}

function mergeCandidates(incoming: SearchBook[]) {
  if (!incoming.length) return
  results.value = mergeSourceCandidates(results.value, incoming)
}

function openStream(mode: 'initial' | 'more', refresh = false) {
  closeStream()
  const cachedBefore = sourceCandidateCache.get(cacheKey())?.books ?? []
  const stream = getAvailableBookSourceSSE({
    url: props.book.bookUrl,
    name: props.book.name,
    author: props.book.author,
    origin: props.book.origin,
    refresh: refresh ? 1 : 0,
    lastIndex: mode === 'more' ? lastIndex.value : -1,
    concurrentCount: 16,
  })
  sse = stream

  stream.onmessage = (event) => {
    if (sse !== stream) return
    const parsed = parseSourceSwitchMessage(event.data)
    if (parsed.kind === 'progress') {
      if (parsed.progress) scanProgress.value = parsed.progress
      if (typeof parsed.lastIndex === 'number') lastIndex.value = parsed.lastIndex
      return
    }
    if (parsed.books.length) {
      mergeCandidates(parsed.books)
      const partial = mergeForCommit(cachedBefore, results.value, false, mergeSourceCandidates)
      if (partial.length > 0) {
        sourceCandidateCache.set(cacheKey(), sourceCatalogSignatureOf(sourceStore.sources), partial, false)
      }
      if (!selectedCandidate.value && preparedResults.value.length) {
        selectedCandidate.value = preparedResults.value[0].book
      }
    }
    if (typeof parsed.lastIndex === 'number') lastIndex.value = parsed.lastIndex
    if (typeof parsed.hasMore === 'boolean') hasMoreSources.value = parsed.hasMore
  }

  stream.addEventListener('end', (event) => {
    if (sse !== stream) return
    const payload = event.data as { lastIndex?: number; hasMore?: boolean; hasErrors?: boolean } | undefined
    if (typeof payload?.lastIndex === 'number') lastIndex.value = payload.lastIndex
    if (typeof payload?.hasMore === 'boolean') hasMoreSources.value = payload.hasMore
    searching.value = false
    loadingMore.value = false
    closeStream()
    const merged = mergeForCommit(cachedBefore, results.value, !payload?.hasErrors, mergeSourceCandidates)
    if (merged.length > 0) {
      sourceCandidateCache.set(cacheKey(), sourceCatalogSignatureOf(sourceStore.sources), merged, !payload?.hasErrors)
    }
    if (!selectedCandidate.value && preparedResults.value.length) {
      selectedCandidate.value = preparedResults.value[0].book
    }
  })

  stream.onerror = () => {
    if (sse !== stream) return
    streamError.value = '搜索连接异常中断，可点击右上角「刷新」重试。'
    searching.value = false
    loadingMore.value = false
    closeStream()
  }
}

function stopSmartProbe() {
  probeSeq += 1
  if (probeAbort) {
    probeAbort.abort()
    probeAbort = null
  }
  probing.value = false
}

async function startSmartProbe() {
  if (!props.enableSmartProbe || props.switching) return
  stopSmartProbe()
  const targets = selectCandidatesForSmartProbe(
    {
      bookUrl: props.book.bookUrl,
      origin: props.book.origin,
      name: props.book.name,
      author: props.book.author,
    },
    preparedResults.value.map((item) => item.book),
    enabledSourceOrigins.value,
    MAX_SMART_PROBE_CANDIDATES,
  )
  if (targets.length === 0) return

  const currentSeq = ++probeSeq
  const controller = new AbortController()
  probeAbort = controller
  probing.value = true
  probeDoneCount.value = 0
  probeTotalCount.value = targets.length
  const nextMap = new Map<string, SmartProbeRecord>()
  for (const candidate of targets) {
    const key = sourceCandidateKey(candidate)
    nextMap.set(key, {
      candidateKey: key,
      candidate,
      status: 'pending',
      score: -1,
    })
  }
  probeRecords.value = nextMap

  const finalRecords = await runBoundedSourceProbes({
    candidates: targets,
    referenceChapterCount: referenceChapters.value,
    signal: controller.signal,
    probe: (candidate) => probeExportSourceCandidate({
      bookUrl: candidate.bookUrl,
      bookSourceUrl: candidate.origin,
      sampleCount: 2,
    }),
    onUpdate: (record) => {
      if (currentSeq !== probeSeq || controller.signal.aborted) return
      const updated = new Map(probeRecords.value)
      updated.set(record.candidateKey, record)
      probeRecords.value = updated
      if (record.status === 'done' || record.status === 'error') {
        let finished = 0
        for (const r of updated.values()) {
          if (r.status === 'done' || r.status === 'error') finished += 1
        }
        probeDoneCount.value = finished
      }
    },
  })

  if (currentSeq !== probeSeq || controller.signal.aborted) return
  probing.value = false
  probeAbort = null
  const best = pickBestProbedCandidate(finalRecords)
  if (best) {
    selectedCandidate.value = best.candidate
  }
}

function startSearch(refresh = false) {
  closeStream()
  stopSmartProbe()
  probeRecords.value = new Map()
  probeDoneCount.value = 0
  probeTotalCount.value = 0
  searching.value = true
  loadingMore.value = false
  scanProgress.value = null
  streamError.value = ''
  results.value = []
  lastIndex.value = -1
  hasMoreSources.value = false
  selectedCandidate.value = null
  cleanOldCache.value = false
  const cached = sourceCandidateCache.get(cacheKey())
  if (cached?.books?.length) mergeCandidates(cached.books)
  openStream('initial', refresh)
}

function loadMore() {
  if (searching.value || loadingMore.value || !hasMoreSources.value) return
  loadingMore.value = true
  searching.value = true
  streamError.value = ''
  openStream('more', false)
}

function stopSearch() {
  closeStream()
  searching.value = false
  loadingMore.value = false
  if (results.value.length > 0) {
    const cachedBefore = sourceCandidateCache.get(cacheKey())?.books ?? []
    const partial = mergeForCommit(cachedBefore, results.value, false, mergeSourceCandidates)
    if (partial.length > 0) {
      sourceCandidateCache.set(cacheKey(), sourceCatalogSignatureOf(sourceStore.sources), partial, false)
    }
  }
  if (!selectedCandidate.value && preparedResults.value.length) {
    selectedCandidate.value = preparedResults.value[0].book
  }
}

function confirmSwitch() {
  if (!selectedCandidate.value || props.switching) return
  stopSearch()
  stopSmartProbe()
  emit('confirm', selectedCandidate.value, showCleanOldOption.value ? cleanOldCache.value : false)
}

onMounted(async () => {
  startSearch(false)
  await sourceStore.fetchSources().catch(() => undefined)
})

watch(() => props.book.bookUrl, () => {
  startSearch(false)
})

onUnmounted(() => {
  closeStream()
  stopSmartProbe()
})
</script>

<style scoped>
.csp-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 12px 16px;
  border: 1px solid var(--cl-divider, var(--color-border));
  border-radius: 12px;
  background: var(--cl-control, var(--color-bg-elevated));
  line-height: 1.5;
}

.csp-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.csp-head-main {
  min-width: 0;
}

.csp-head-main h4 {
  margin: 0;
  font-size: 13.5px;
  font-weight: 600;
}

.csp-head-main p {
  margin: 2px 0 0;
  font-size: 12px;
  color: var(--color-text-tertiary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.csp-head-actions {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 6px;
  flex-shrink: 0;
}

.csp-icon-btn {
  padding: 4px 10px;
  border: 1px solid var(--cl-divider, var(--color-border));
  border-radius: 6px;
  background: transparent;
  color: var(--color-text-secondary);
  font-size: 12px;
  cursor: pointer;
}

.csp-icon-btn:hover:not(:disabled) {
  background: var(--color-bg-hover, var(--color-bg-sunken));
  color: var(--color-text);
}

.csp-icon-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.csp-icon-btn.probe {
  border-color: var(--color-primary-border, var(--color-primary));
  background: var(--color-primary-bg, color-mix(in srgb, var(--color-primary) 10%, transparent));
  color: var(--color-primary);
  font-weight: 500;
}

.csp-icon-btn.probe-stop {
  border-color: rgba(217, 119, 6, 0.4);
  color: #b45309;
}

.csp-probe-banner {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 8px;
  font-size: 12px;
  line-height: 1.45;
  font-variant-numeric: tabular-nums;
}

.csp-probe-banner.tone-info {
  background: color-mix(in srgb, var(--color-primary) 10%, transparent);
  color: var(--color-text-secondary);
}

.csp-probe-banner.tone-good {
  background: rgba(22, 163, 74, 0.1);
  color: #15803d;
}

.csp-probe-banner.tone-warn {
  background: rgba(217, 119, 6, 0.1);
  color: #b45309;
}

.csp-icon-btn:focus-visible,
.csp-item:focus-visible,
.csp-more-btn:focus-visible,
.csp-ghost:focus-visible,
.csp-primary:focus-visible {
  outline: 2px solid var(--color-primary);
  outline-offset: 2px;
}

.csp-body {
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 240px;
  overflow-y: auto;
}

.csp-status,
.csp-inline-loading {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--color-text-tertiary);
  padding: 6px 2px;
  font-variant-numeric: tabular-nums;
}

.csp-empty {
  padding: 16px 4px;
  font-size: 12px;
  color: var(--color-text-tertiary);
  text-align: center;
}

.csp-spinner {
  width: 14px;
  height: 14px;
  border: 2px solid var(--cl-divider, var(--color-border));
  border-top-color: var(--color-primary);
  border-radius: 50%;
  animation: csp-spin 0.8s linear infinite;
}

.csp-spinner.small {
  width: 12px;
  height: 12px;
}

@keyframes csp-spin {
  to { transform: rotate(360deg); }
}

.csp-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.csp-item {
  display: flex;
  flex-direction: column;
  gap: 2px;
  width: 100%;
  padding: 8px 10px;
  border: 1px solid transparent;
  border-radius: 8px;
  background: var(--cl-panel, var(--color-bg-sunken));
  color: var(--color-text);
  text-align: left;
  cursor: pointer;
  transition: border-color 0.15s ease, background 0.15s ease;
}

.csp-item:hover {
  background: var(--color-bg-hover, var(--color-bg-sunken));
}

.csp-item.active {
  border-color: var(--color-primary);
  background: color-mix(in srgb, var(--color-primary) 10%, var(--cl-panel, var(--color-bg-sunken)));
}

.csp-item.recommended {
  border-color: rgba(22, 163, 74, 0.45);
}

.csp-item-top {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.csp-item-name {
  font-size: 13.5px;
  font-weight: 550;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.csp-badge {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 6px;
  flex-shrink: 0;
}

.csp-badge.best {
  color: #15803d;
  background: rgba(22, 163, 74, 0.14);
  font-weight: 600;
}

.csp-badge.good {
  color: var(--color-primary);
  background: color-mix(in srgb, var(--color-primary) 14%, transparent);
}

.csp-badge.warn {
  color: var(--color-danger, #dc2626);
  background: color-mix(in srgb, var(--color-danger, #dc2626) 12%, transparent);
}

.csp-probe-tag {
  margin-top: 2px;
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}

.csp-probe-tag.tone-probing {
  color: var(--color-primary);
}

.csp-probe-tag.tone-good {
  color: #15803d;
}

.csp-probe-tag.tone-warn {
  color: #b45309;
}

.csp-probe-tag.tone-bad {
  color: var(--color-danger, #dc2626);
}

.csp-item-meta {
  display: flex;
  gap: 8px;
  font-size: 12px;
  color: var(--color-text-tertiary);
  min-width: 0;
}

.csp-item-latest {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.csp-more-wrap {
  display: flex;
  justify-content: center;
  padding-top: 2px;
}

.csp-more-btn {
  padding: 4px 12px;
  border: 1px solid var(--cl-divider, var(--color-border));
  border-radius: 6px;
  background: transparent;
  color: var(--color-text-secondary);
  font-size: 12px;
  cursor: pointer;
}

.csp-more-btn:hover:not(:disabled) {
  background: var(--color-bg-hover, var(--color-bg-sunken));
  color: var(--color-text);
}

.csp-more-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.csp-foot {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 10px;
  border-top: 1px solid var(--cl-divider, var(--color-border));
}

.csp-notice {
  font-size: 12px;
  color: var(--color-text-tertiary);
}

.csp-clean-check {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--color-text-secondary);
  cursor: pointer;
  user-select: none;
  font-variant-numeric: tabular-nums;
}

.csp-foot-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}

.csp-ghost,
.csp-primary {
  padding: 6px 12px;
  border-radius: 8px;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.csp-ghost {
  border: 1px solid var(--cl-divider, var(--color-border));
  background: transparent;
  color: var(--color-text-secondary);
}

.csp-ghost:hover:not(:disabled) {
  background: var(--color-bg-hover, var(--color-bg-sunken));
  color: var(--color-text);
}

.csp-primary {
  border: none;
  background: var(--color-primary);
  color: #fff;
}

.csp-primary:disabled,
.csp-ghost:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.csp-panel:focus {
  outline: none;
}
</style>
