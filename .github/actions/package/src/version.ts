/** What kind of release a run makes. */
export type ReleaseKind = 'release' | 'prerelease' | 'none'

export interface RunVersion {
    /** Names the package and the image: `2026.10.15.42`, `1.2.3`, or the commit. */
    version: string
    /** The release's tag, `v<version>`; empty when the run makes no release. */
    tag: string
    release: ReleaseKind
}

export interface RunContext {
    eventName: string
    /** `refs/heads/main`, `refs/tags/v1.2.3`, `refs/pull/1/merge`. */
    ref: string
    defaultBranch: string
    runNumber: number
    sha: string
}

/** The calendar version for a run on `date` (UTC): `2026.10.15.42`. */
export function calver(date: Date, runNumber: number): string {
    const pad = (n: number): string => String(n).padStart(2, '0')
    return [
        date.getUTCFullYear(),
        pad(date.getUTCMonth() + 1),
        pad(date.getUTCDate()),
        runNumber,
    ].join('.')
}

/**
 * The run's version and release. A pushed `v<version>` tag is a release of that
 * version. A merge to the default branch is a prerelease named by the date and run.
 * Anything else, a pull request say, is named by its commit and released nowhere.
 */
export function versionFor(run: RunContext, now: Date): RunVersion {
    const tag = /^refs\/tags\/(v.+)$/.exec(run.ref)?.[1]
    if (tag) return { version: tag.slice(1), tag, release: 'release' }
    if (run.eventName === 'push' && run.ref === `refs/heads/${run.defaultBranch}`) {
        const version = calver(now, run.runNumber)
        return { version, tag: `v${version}`, release: 'prerelease' }
    }
    return { version: run.sha.slice(0, 12), tag: '', release: 'none' }
}
