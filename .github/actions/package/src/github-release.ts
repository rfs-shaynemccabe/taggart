import { readFile } from 'node:fs/promises'
import type * as github from '@actions/github'
import type { NewRelease, Release, ReleaseStore } from './release.js'

type Octokit = ReturnType<typeof github.getOctokit>

interface ReleaseData {
    id: number
    tag_name: string
    prerelease: boolean
    assets: { id: number; name: string }[]
}

function notFound(error: unknown): boolean {
    return (error as { status?: unknown }).status === 404
}

function toRelease(data: ReleaseData): Release {
    return {
        id: data.id,
        tag: data.tag_name,
        prerelease: data.prerelease,
        assets: data.assets.map((a) => ({ id: a.id, name: a.name })),
    }
}

export function contentType(name: string): string {
    if (name.endsWith('.tar.gz')) return 'application/gzip'
    if (name.endsWith('.sha256')) return 'text/plain'
    return 'application/octet-stream'
}

export function createGitHubReleaseStore(
    octokit: Octokit,
    owner: string,
    repo: string,
): ReleaseStore {
    return {
        async find(tag: string): Promise<Release | undefined> {
            try {
                const { data } = await octokit.rest.repos.getReleaseByTag({
                    owner,
                    repo,
                    tag,
                })
                return toRelease(data)
            } catch (error) {
                if (notFound(error)) return undefined
                throw error
            }
        },

        async recent(): Promise<Release[]> {
            const { data } = await octokit.rest.repos.listReleases({
                owner,
                repo,
                per_page: 100,
            })
            return data.filter((r) => !r.draft).map(toRelease)
        },

        async create(release: NewRelease): Promise<Release> {
            const { data } = await octokit.rest.repos.createRelease({
                owner,
                repo,
                tag_name: release.tag,
                target_commitish: release.target,
                name: release.tag,
                prerelease: release.prerelease,
                make_latest: release.prerelease ? 'false' : 'true',
                body: release.body,
            })
            return toRelease(data)
        },

        async deleteAsset(id: number): Promise<void> {
            await octokit.rest.repos.deleteReleaseAsset({ owner, repo, asset_id: id })
        },

        async upload(release: Release, name: string, path: string): Promise<void> {
            const data = await readFile(path)
            await octokit.rest.repos.uploadReleaseAsset({
                owner,
                repo,
                release_id: release.id,
                name,
                // Octokit types the body as a string, but sends a Buffer as is.
                data: data as unknown as string,
                // fetch sets content-length from the Buffer, and rejects one set here.
                headers: { 'content-type': contentType(name) },
            })
        },
    }
}
