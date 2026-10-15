import { describe, expect, it } from 'vitest'
import { attach, summary, type Release, type ReleaseStore } from '../src/release.js'
import { fakeLogger } from './helpers.js'

/** Releases by tag in memory, recording every call. */
function fakeStore(existing: Record<string, Release> = {}) {
    const calls: string[] = []
    let next = 100
    const store: ReleaseStore = {
        find: (tag) => {
            calls.push(`find ${tag}`)
            return Promise.resolve(existing[tag])
        },
        create: (tag) => {
            calls.push(`create ${tag}`)
            return Promise.resolve({ id: next++, assets: [] })
        },
        deleteAsset: (id) => {
            calls.push(`delete ${id}`)
            return Promise.resolve()
        },
        upload: (release, name, path) => {
            calls.push(`upload ${release.id} ${name} ${path}`)
            return Promise.resolve()
        },
    }
    return { store, calls }
}

describe('attach', () => {
    it('makes the release when there is none, and uploads each file', async () => {
        const { store, calls } = fakeStore()
        const { log, infos } = fakeLogger()
        const outcome = await attach(store, log, 'v1.2.3', '/dist', [
            'a.tar.gz',
            'a.tar.gz.sha256',
        ])
        expect(outcome).toBe('created')
        expect(calls).toEqual([
            'find v1.2.3',
            'create v1.2.3',
            'upload 100 a.tar.gz /dist/a.tar.gz',
            'upload 100 a.tar.gz.sha256 /dist/a.tar.gz.sha256',
        ])
        expect(infos).toEqual(['attached a.tar.gz', 'attached a.tar.gz.sha256'])
    })

    it('replaces an asset of the same name on an existing release', async () => {
        const { store, calls } = fakeStore({
            'v1.2.3': { id: 7, assets: [{ id: 70, name: 'a.tar.gz' }] },
        })
        const { log, infos } = fakeLogger()
        const outcome = await attach(store, log, 'v1.2.3', '/dist', [
            'a.tar.gz',
            'b.tar.gz',
        ])
        expect(outcome).toBe('updated')
        expect(calls).toEqual([
            'find v1.2.3',
            'delete 70',
            'upload 7 a.tar.gz /dist/a.tar.gz',
            'upload 7 b.tar.gz /dist/b.tar.gz',
        ])
        expect(infos).toEqual(['replaced a.tar.gz', 'attached b.tar.gz'])
    })
})

describe('summary', () => {
    it('lists the digest, each image reference, and the files', () => {
        const text = summary({
            digest: 'sha256:abc',
            tags: 'ghcr.io/o/taggart:edge\n  ghcr.io/o/taggart:sha-123 \n\n',
            files: ['a.tar.gz', 'a.tar.gz.sha256'],
        })
        expect(text).toBe(
            [
                '## Published',
                '',
                'Digest: `sha256:abc`',
                '',
                '```',
                'ghcr.io/o/taggart:edge',
                'ghcr.io/o/taggart:sha-123',
                '```',
                '',
                '- a.tar.gz',
                '- a.tar.gz.sha256',
                '',
            ].join('\n'),
        )
    })

    it('says so when there is no digest', () => {
        expect(summary({ digest: '', tags: '', files: [] })).toContain('Digest: `(none)`')
    })
})
