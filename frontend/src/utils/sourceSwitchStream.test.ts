import { describe, expect, it } from 'vitest'
import { parseSourceSwitchMessage } from './sourceSwitchStream'

describe('parseSourceSwitchMessage', () => {
  it('reads streamed candidates from payload.data sent by get_available_book_source_sse', () => {
    const action = parseSourceSwitchMessage({
      event: 'data',
      lastIndex: 12,
      hasMore: true,
      data: [{ name: '尸祸一六四四', author: '稚嫩小菠萝', origin: 'https://a.example', bookUrl: 'https://a.example/1' }],
    })
    expect(action).toEqual({
      kind: 'candidates',
      lastIndex: 12,
      hasMore: true,
      books: [{ name: '尸祸一六四四', author: '稚嫩小菠萝', origin: 'https://a.example', bookUrl: 'https://a.example/1' }],
    })
  })

  it('keeps compatibility with legacy payload.books and bare arrays', () => {
    expect(parseSourceSwitchMessage({ books: [{ name: 'A', author: 'B', origin: 'o', bookUrl: 'u' }] })).toMatchObject({
      kind: 'candidates',
      books: [{ name: 'A', author: 'B', origin: 'o', bookUrl: 'u' }],
    })
    expect(parseSourceSwitchMessage([{ name: 'A', author: 'B', origin: 'o', bookUrl: 'u' }])).toMatchObject({
      kind: 'candidates',
      books: [{ name: 'A', author: 'B', origin: 'o', bookUrl: 'u' }],
    })
  })

  it('parses progress events cleanly', () => {
    expect(parseSourceSwitchMessage({
      event: 'progress',
      scanned: 16,
      total: 400,
      failed: 2,
      lastIndex: 15,
    })).toEqual({
      kind: 'progress',
      lastIndex: 15,
      progress: { scanned: 16, total: 400, failed: 2 },
    })
  })
})
