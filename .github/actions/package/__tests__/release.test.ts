import { describe, expect, it } from 'vitest'
import {
    attach,
    previousTag,
    summary,
    type Release,
    type ReleaseStore,
} from '../src/release.js'
import { fakeLogger } from './helpers.js'

function rel(tag: string, prerelease: boolean, id = 1): Release {
    return { id, tag, prerelease, assets: [] }
}

/** Releases by tag in memory, recording every call. */
function fakeStore(existing: Record<string, Release> = {}, recent: Release[] = []) {
    const calls: string[] = []
    let next = 100
    const store: ReleaseStore = {
        find: (tag) => {
            calls.push(`find ${tag}`)
            return Promise.resolve(existing[tag])
        },
        recent: () => {
            calls.push('recent')
            return Promise.resolve(recent)
        },
        create: (release) => {
            calls.push(
                `create ${release.tag} at ${release.target}` +
                    `${release.prerelease ? ' (prerelease)' : ''}: ${release.body}`,
            )
            return Promise.resolve(rel(release.tag, release.prerelease, next++))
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

const notes = (previous: string | undefined): Promise<string> =>
    Promise.resolve(`since ${previous ?? 'the start'}`)

describe('previousTag', () => {
    const recent = [
        rel('v2026.10.15.3', true),
        rel('v2026.10.14.2', true),
        rel('v1.0.0', false),
        rel('v2026.10.13.1', true),
    ]

    it("starts a prerelease's notes at the release just before it", () => {
        expect(previousTag(recent, 'v2026.10.15.4', true)).toBe('v2026.10.15.3')
    })

    it("starts a release's notes at the last full release", () => {
        expect(previousTag(recent, 'v1.1.0', false)).toBe('v1.0.0')
    })

    it('passes over the release being made, on a rerun', () => {
        expect(previousTag(recent, 'v2026.10.15.3', true)).toBe('v2026.10.14.2')
    })

    it('is undefined for the first release', () => {
        expect(previousTag([], 'v1.0.0', false)).toBeUndefined()
        expect(previousTag([rel('v2026.10.15.3', true)], 'v1.0.0', false)).toBeUndefined()
    })
})

describe('attach', () => {
    it('makes the release with notes from the one before, and uploads each file', async () => {
        const { store, calls } = fakeStore({}, [rel('v2026.10.14.1', true)])
        const { log, infos } = fakeLogger()
        const outcome = await attach(
            store,
            log,
            { tag: 'v2026.10.15.2', target: 'abc', prerelease: true },
            notes,
            '/dist',
            ['a.tar.gz', 'a.tar.gz.sha256'],
        )
        expect(outcome).toBe('created')
        expect(calls).toEqual([
            'find v2026.10.15.2',
            'recent',
            'create v2026.10.15.2 at abc (prerelease): since v2026.10.14.1',
            'upload 100 a.tar.gz /dist/a.tar.gz',
            'upload 100 a.tar.gz.sha256 /dist/a.tar.gz.sha256',
        ])
        expect(infos).toEqual([
            'notes for v2026.10.15.2 start at v2026.10.14.1',
            'attached a.tar.gz',
            'attached a.tar.gz.sha256',
        ])
    })

    it('replaces an asset of the same name on an existing release, keeping its notes', async () => {
        const { store, calls } = fakeStore({
            'v1.2.3': {
                ...rel('v1.2.3', false, 7),
                assets: [{ id: 70, name: 'a.tar.gz' }],
            },
        })
        const { log, infos } = fakeLogger()
        const outcome = await attach(
            store,
            log,
            { tag: 'v1.2.3', target: 'abc', prerelease: false },
            notes,
            '/dist',
            ['a.tar.gz', 'b.tar.gz'],
        )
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
