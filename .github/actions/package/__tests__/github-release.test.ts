import { join } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { contentType, createGitHubReleaseStore } from '../src/github-release.js'
import { tempTree } from './helpers.js'

type Octokit = Parameters<typeof createGitHubReleaseStore>[0]

function fakeOctokit(repos: Record<string, unknown>): Octokit {
    return { rest: { repos } } as unknown as Octokit
}

const release = {
    id: 7,
    tag_name: 'v1',
    prerelease: false,
    assets: [{ id: 70, name: 'a.tar.gz', size: 1 }],
}

describe('find', () => {
    it('returns the release with its assets', async () => {
        const getReleaseByTag = vi.fn().mockResolvedValue({ data: release })
        const store = createGitHubReleaseStore(fakeOctokit({ getReleaseByTag }), 'o', 'r')
        await expect(store.find('v1')).resolves.toEqual({
            id: 7,
            tag: 'v1',
            prerelease: false,
            assets: [{ id: 70, name: 'a.tar.gz' }],
        })
        expect(getReleaseByTag).toHaveBeenCalledWith({ owner: 'o', repo: 'r', tag: 'v1' })
    })

    it('returns undefined for a 404', async () => {
        const getReleaseByTag = vi
            .fn()
            .mockRejectedValue(Object.assign(new Error('Not Found'), { status: 404 }))
        const store = createGitHubReleaseStore(fakeOctokit({ getReleaseByTag }), 'o', 'r')
        await expect(store.find('v1')).resolves.toBeUndefined()
    })

    it('throws anything else', async () => {
        const getReleaseByTag = vi
            .fn()
            .mockRejectedValue(Object.assign(new Error('nope'), { status: 500 }))
        const store = createGitHubReleaseStore(fakeOctokit({ getReleaseByTag }), 'o', 'r')
        await expect(store.find('v1')).rejects.toThrow('nope')
    })
})

describe('recent', () => {
    it('lists the releases, leaving out drafts', async () => {
        const listReleases = vi.fn().mockResolvedValue({
            data: [
                { ...release, id: 9, tag_name: 'v2', draft: true },
                { ...release, draft: false },
            ],
        })
        const store = createGitHubReleaseStore(fakeOctokit({ listReleases }), 'o', 'r')
        await expect(store.recent()).resolves.toEqual([
            {
                id: 7,
                tag: 'v1',
                prerelease: false,
                assets: [{ id: 70, name: 'a.tar.gz' }],
            },
        ])
        expect(listReleases).toHaveBeenCalledWith({
            owner: 'o',
            repo: 'r',
            per_page: 100,
        })
    })
})

describe('create', () => {
    it('makes the tag on the commit, with the notes given', async () => {
        const createRelease = vi.fn().mockResolvedValue({
            data: { id: 8, tag_name: 'v1', prerelease: false, assets: [] },
        })
        const store = createGitHubReleaseStore(fakeOctokit({ createRelease }), 'o', 'r')
        await expect(
            store.create({ tag: 'v1', target: 'abc', prerelease: false, body: 'notes' }),
        ).resolves.toEqual({ id: 8, tag: 'v1', prerelease: false, assets: [] })
        expect(createRelease).toHaveBeenCalledWith({
            owner: 'o',
            repo: 'r',
            tag_name: 'v1',
            target_commitish: 'abc',
            name: 'v1',
            prerelease: false,
            make_latest: 'true',
            body: 'notes',
        })
    })

    it('never makes a prerelease the latest release', async () => {
        const createRelease = vi.fn().mockResolvedValue({
            data: { id: 8, tag_name: 'v1', prerelease: true, assets: [] },
        })
        const store = createGitHubReleaseStore(fakeOctokit({ createRelease }), 'o', 'r')
        await store.create({ tag: 'v1', target: 'abc', prerelease: true, body: '' })
        expect(createRelease).toHaveBeenCalledWith(
            expect.objectContaining({ prerelease: true, make_latest: 'false' }),
        )
    })
})

describe('upload', () => {
    it('sends the file with its type, leaving its length to fetch', async () => {
        const dir = await tempTree({ 'a.tar.gz': 'abc' })
        const uploadReleaseAsset = vi.fn().mockResolvedValue({})
        const store = createGitHubReleaseStore(
            fakeOctokit({ uploadReleaseAsset }),
            'o',
            'r',
        )
        await store.upload(
            { id: 7, tag: 'v1', prerelease: false, assets: [] },
            'a.tar.gz',
            join(dir, 'a.tar.gz'),
        )
        const [args] = uploadReleaseAsset.mock.calls[0] as [Record<string, unknown>]
        expect(args).toMatchObject({
            owner: 'o',
            repo: 'r',
            release_id: 7,
            name: 'a.tar.gz',
            headers: { 'content-type': 'application/gzip' },
        })
        expect(String(args['data'])).toBe('abc')
        expect(args['headers']).not.toHaveProperty('content-length')
    })

    it('deletes an asset by id', async () => {
        const deleteReleaseAsset = vi.fn().mockResolvedValue({})
        const store = createGitHubReleaseStore(
            fakeOctokit({ deleteReleaseAsset }),
            'o',
            'r',
        )
        await store.deleteAsset(70)
        expect(deleteReleaseAsset).toHaveBeenCalledWith({
            owner: 'o',
            repo: 'r',
            asset_id: 70,
        })
    })
})

describe('contentType', () => {
    it('types tarballs, checksums, and anything else', () => {
        expect(contentType('a.tar.gz')).toBe('application/gzip')
        expect(contentType('a.tar.gz.sha256')).toBe('text/plain')
        expect(contentType('a.bin')).toBe('application/octet-stream')
    })
})
