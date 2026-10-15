import { join } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { contentType, createGitHubReleaseStore } from '../src/github-release.js'
import { tempTree } from './helpers.js'

type Octokit = Parameters<typeof createGitHubReleaseStore>[0]

function fakeOctokit(repos: Record<string, unknown>): Octokit {
    return { rest: { repos } } as unknown as Octokit
}

const release = { id: 7, assets: [{ id: 70, name: 'a.tar.gz', size: 1 }] }

describe('find', () => {
    it('returns the release with its assets', async () => {
        const getReleaseByTag = vi.fn().mockResolvedValue({ data: release })
        const store = createGitHubReleaseStore(fakeOctokit({ getReleaseByTag }), 'o', 'r')
        await expect(store.find('v1')).resolves.toEqual({
            id: 7,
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

describe('create', () => {
    it('names the release by its tag, with generated notes', async () => {
        const createRelease = vi.fn().mockResolvedValue({ data: { id: 8, assets: [] } })
        const store = createGitHubReleaseStore(fakeOctokit({ createRelease }), 'o', 'r')
        await expect(store.create('v1')).resolves.toEqual({ id: 8, assets: [] })
        expect(createRelease).toHaveBeenCalledWith({
            owner: 'o',
            repo: 'r',
            tag_name: 'v1',
            name: 'v1',
            generate_release_notes: true,
        })
    })
})

describe('upload', () => {
    it('sends the file with its type and length', async () => {
        const dir = await tempTree({ 'a.tar.gz': 'abc' })
        const uploadReleaseAsset = vi.fn().mockResolvedValue({})
        const store = createGitHubReleaseStore(
            fakeOctokit({ uploadReleaseAsset }),
            'o',
            'r',
        )
        await store.upload({ id: 7, assets: [] }, 'a.tar.gz', join(dir, 'a.tar.gz'))
        const [args] = uploadReleaseAsset.mock.calls[0] as [Record<string, unknown>]
        expect(args).toMatchObject({
            owner: 'o',
            repo: 'r',
            release_id: 7,
            name: 'a.tar.gz',
            headers: { 'content-type': 'application/gzip', 'content-length': 3 },
        })
        expect(String(args['data'])).toBe('abc')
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
