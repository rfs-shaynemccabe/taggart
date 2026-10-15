import { join } from 'node:path'
import type { Logger } from './exec.js'

export interface Asset {
    id: number
    name: string
}

export interface Release {
    id: number
    tag: string
    prerelease: boolean
    assets: Asset[]
}

export interface NewRelease {
    tag: string
    /** The commit the tag is made on, when the tag doesn't exist yet. */
    target: string
    prerelease: boolean
    body: string
}

/** What attaching asks of GitHub's releases. */
export interface ReleaseStore {
    /** The release for `tag`, or undefined when there is none. */
    find(tag: string): Promise<Release | undefined>
    /** The most recent releases, newest first. */
    recent(): Promise<Release[]>
    create(release: NewRelease): Promise<Release>
    deleteAsset(id: number): Promise<void>
    upload(release: Release, name: string, path: string): Promise<void>
}

/**
 * Where a new release's notes start. A prerelease's start at the release before it,
 * so each lists the pull requests one merge brought. A release's start at the last
 * release, so it lists everything since.
 */
export function previousTag(
    recent: readonly Release[],
    tag: string,
    prerelease: boolean,
): string | undefined {
    return recent.find((r) => r.tag !== tag && (prerelease || !r.prerelease))?.tag
}

/**
 * Puts each of `files`, from `dir`, on the release for `release.tag`. When there is
 * no such release it is made, with `notes` from the release before it. An asset of
 * the same name is replaced, so a rerun ends the same way.
 */
export async function attach(
    store: ReleaseStore,
    log: Logger,
    release: Omit<NewRelease, 'body'>,
    notes: (previous: string | undefined) => Promise<string>,
    dir: string,
    files: readonly string[],
): Promise<'created' | 'updated'> {
    let found = await store.find(release.tag)
    const outcome = found ? 'updated' : 'created'
    if (!found) {
        const from = previousTag(await store.recent(), release.tag, release.prerelease)
        log.info(`notes for ${release.tag} start at ${from ?? 'the first commit'}`)
        found = await store.create({ ...release, body: await notes(from) })
    }
    for (const file of files) {
        const old = found.assets.find((a) => a.name === file)
        if (old) await store.deleteAsset(old.id)
        await store.upload(found, file, join(dir, file))
        log.info(`${old ? 'replaced' : 'attached'} ${file}`)
    }
    return outcome
}

export interface Published {
    digest: string
    /** `docker/metadata-action`'s tags output: one image reference per line. */
    tags: string
    files: readonly string[]
}

/** The job summary's Markdown. */
export function summary({ digest, tags, files }: Published): string {
    const refs = tags
        .split('\n')
        .map((t) => t.trim())
        .filter((t) => t !== '')
    return [
        '## Published',
        '',
        `Digest: \`${digest || '(none)'}\``,
        '',
        '```',
        ...refs,
        '```',
        '',
        ...files.map((f) => `- ${f}`),
        '',
    ].join('\n')
}
