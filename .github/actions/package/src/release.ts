import { join } from 'node:path'
import type { Logger } from './exec.js'

export interface Asset {
    id: number
    name: string
}

export interface Release {
    id: number
    assets: Asset[]
}

/** What attaching asks of GitHub's releases. */
export interface ReleaseStore {
    /** The release for `tag`, or undefined when there is none. */
    find(tag: string): Promise<Release | undefined>
    /** A new release for `tag`, with generated notes. */
    create(tag: string): Promise<Release>
    deleteAsset(id: number): Promise<void>
    upload(release: Release, name: string, path: string): Promise<void>
}

/**
 * Puts each of `files`, from `dir`, on `tag`'s release, making the release when there
 * is none. An asset of the same name is replaced, so a rerun ends the same way.
 */
export async function attach(
    store: ReleaseStore,
    log: Logger,
    tag: string,
    dir: string,
    files: readonly string[],
): Promise<'created' | 'updated'> {
    const found = await store.find(tag)
    const release = found ?? (await store.create(tag))
    for (const file of files) {
        const old = release.assets.find((a) => a.name === file)
        if (old) await store.deleteAsset(old.id)
        await store.upload(release, file, join(dir, file))
        log.info(`${old ? 'replaced' : 'attached'} ${file}`)
    }
    return found ? 'updated' : 'created'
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
