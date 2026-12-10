import { describe, expect, it, vi } from 'vitest'
import { post } from './invoke'
import { getCacheManifest } from './cache'

vi.mock('./invoke', () => ({
  get: vi.fn(),
  post: vi.fn(),
}))

describe('getCacheManifest', () => {
  it('omits refresh by default for cached manifest reads', async () => {
    vi.mocked(post).mockResolvedValueOnce({ data: null } as never)

    await getCacheManifest('http://www.miaobige.cc/0/116/')

    expect(post).toHaveBeenCalledWith('/getCacheManifest', {
      bookUrl: 'http://www.miaobige.cc/0/116/',
    })
  })

  it('passes refresh: true when forcing a full TOC refresh', async () => {
    vi.mocked(post).mockResolvedValueOnce({ data: null } as never)

    await getCacheManifest('http://www.miaobige.cc/0/116/', true)

    expect(post).toHaveBeenCalledWith('/getCacheManifest', {
      bookUrl: 'http://www.miaobige.cc/0/116/',
      refresh: true,
    })
  })
})
