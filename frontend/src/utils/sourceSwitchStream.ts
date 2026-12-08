import type { SearchBook } from '../types'

export interface SourceSwitchProgress {
  scanned: number
  total: number
  failed: number
}

export type SourceSwitchStreamAction =
  | { kind: 'progress'; progress?: SourceSwitchProgress; lastIndex?: number }
  | { kind: 'candidates'; books: SearchBook[]; lastIndex?: number; hasMore?: boolean }

export function parseSourceSwitchMessage(raw: unknown): SourceSwitchStreamAction {
  if (Array.isArray(raw)) {
    return { kind: 'candidates', books: raw as SearchBook[] }
  }
  if (!raw || typeof raw !== 'object') {
    return { kind: 'candidates', books: [] }
  }

  const payload = raw as {
    event?: string
    data?: unknown
    books?: unknown
    lastIndex?: unknown
    hasMore?: unknown
    scanned?: unknown
    total?: unknown
    failed?: unknown
  }

  const lastIndex = typeof payload.lastIndex === 'number' ? payload.lastIndex : undefined

  if (payload.event === 'progress') {
    const progress =
      typeof payload.scanned === 'number' && typeof payload.total === 'number'
        ? {
            scanned: payload.scanned,
            total: payload.total,
            failed: typeof payload.failed === 'number' ? payload.failed : 0,
          }
        : undefined
    return { kind: 'progress', progress, lastIndex }
  }

  const books = Array.isArray(payload.data)
    ? (payload.data as SearchBook[])
    : Array.isArray(payload.books)
      ? (payload.books as SearchBook[])
      : []

  return {
    kind: 'candidates',
    books,
    lastIndex,
    hasMore: typeof payload.hasMore === 'boolean' ? payload.hasMore : undefined,
  }
}
