import { readFile } from 'node:fs/promises'
import type * as github from '@actions/github'
import type { Release, ReleaseStore } from './release.js'

type Octokit = ReturnType<typeof github.getOctokit>

function notFound(error: unknown): boolean {
    return (error as { status?: unknown }).status === 404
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
    const toRelease = (data: {
        id: number
        assets: { id: number; name: string }[]
    }): Release => ({
        id: data.id,
        assets: data.assets.map((a) => ({ id: a.id, name: a.name })),
    })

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

        async create(tag: string): Promise<Release> {
            const { data } = await octokit.rest.repos.createRelease({
                owner,
                repo,
                tag_name: tag,
                name: tag,
                generate_release_notes: true,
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
                headers: {
                    'content-type': contentType(name),
                    'content-length': data.length,
                },
            })
        },
    }
}
