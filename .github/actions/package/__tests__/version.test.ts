import { describe, expect, it } from 'vitest'
import { calver, versionFor, type RunContext } from '../src/version.js'

const now = new Date('2026-01-05T23:30:00Z')

function ctx(over: Partial<RunContext>): RunContext {
    return {
        eventName: 'push',
        ref: 'refs/heads/main',
        defaultBranch: 'main',
        runNumber: 42,
        sha: '0123456789abcdef0123',
        ...over,
    }
}

describe('calver', () => {
    it('pads the month and day, in UTC', () => {
        expect(calver(now, 42)).toBe('2026.01.05.42')
        expect(calver(new Date('2026-10-15T00:00:00-04:00'), 7)).toBe('2026.10.15.7')
    })
})

describe('versionFor', () => {
    it('makes a merge to the default branch a dated prerelease', () => {
        expect(versionFor(ctx({}), now)).toEqual({
            version: '2026.01.05.42',
            tag: 'v2026.01.05.42',
            release: 'prerelease',
        })
    })

    it('makes a pushed v tag a release of its version', () => {
        expect(versionFor(ctx({ ref: 'refs/tags/v1.2.3' }), now)).toEqual({
            version: '1.2.3',
            tag: 'v1.2.3',
            release: 'release',
        })
    })

    it('names anything else by its commit, with no release', () => {
        const none = { version: '0123456789ab', tag: '', release: 'none' }
        expect(
            versionFor(ctx({ eventName: 'pull_request', ref: 'refs/pull/1/merge' }), now),
        ).toEqual(none)
        expect(versionFor(ctx({ ref: 'refs/heads/ci/package' }), now)).toEqual(none)
        expect(versionFor(ctx({ eventName: 'workflow_dispatch' }), now)).toEqual(none)
        expect(versionFor(ctx({ ref: 'refs/tags/nightly' }), now)).toEqual(none)
    })
})
