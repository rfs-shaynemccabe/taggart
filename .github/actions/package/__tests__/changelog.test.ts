import { describe, expect, it } from 'vitest'
import {
    changelog,
    ghChangeSource,
    type ChangeSource,
    type Pull,
} from '../src/changelog.js'
import { fakeRunner } from './helpers.js'

const range = {
    repo: 'o/r',
    serverUrl: 'https://github.com',
    previous: 'v2026.10.14.1',
    tag: 'v2026.10.15.2',
    head: 'c3',
}

function pull(number: number, title: string, author = 'dev'): Pull {
    return { number, title, author }
}

function fakeSource(commits: string[], pulls: Record<string, Pull[]>): ChangeSource {
    return {
        commits: () => Promise.resolve(commits),
        pulls: (sha) => Promise.resolve(pulls[sha] ?? []),
    }
}

describe('changelog', () => {
    it('lists each merged pull request once, in the order they landed', async () => {
        const source = fakeSource(['c1', 'c2', 'c3'], {
            c1: [pull(4, 'Add the thing', 'ann')],
            c2: [pull(4, 'Add the thing', 'ann')],
            c3: [pull(5, 'Fix the thing', 'bob')],
        })
        expect(await changelog(source, range)).toBe(
            [
                "## What's Changed",
                '',
                '- Add the thing by @ann in https://github.com/o/r/pull/4',
                '- Fix the thing by @bob in https://github.com/o/r/pull/5',
                '',
                '**Full Changelog**: https://github.com/o/r/compare/v2026.10.14.1...v2026.10.15.2',
                '',
            ].join('\n'),
        )
    })

    it('counts the commits that came without a pull request', async () => {
        const source = fakeSource(['c1', 'c2'], {})
        const text = await changelog(source, range)
        expect(text).toContain('No pull requests were merged.')
        expect(text).toContain('2 commits came without a pull request.')
    })

    it('says a first release is one, asking nothing', async () => {
        const source: ChangeSource = {
            commits: () => Promise.reject(new Error('asked')),
            pulls: () => Promise.reject(new Error('asked')),
        }
        expect(await changelog(source, { ...range, previous: undefined })).toBe(
            'The first release, at c3.\n',
        )
    })
})

describe('ghChangeSource', () => {
    it('compares the two refs, every page, as the token', async () => {
        const { run, calls } = fakeRunner({ gh: { stdout: 'c1\nc2\n\nc3\n' } })
        const source = ghChangeSource(run, 'o/r', 'tok')
        expect(await source.commits('v1', 'abc')).toEqual(['c1', 'c2', 'c3'])
        expect(calls[0]?.args).toEqual([
            'api',
            '--paginate',
            'repos/o/r/compare/v1...abc?per_page=100',
            '--jq',
            '.commits[].sha',
        ])
        expect(calls[0]?.options.env?.['GH_TOKEN']).toBe('tok')
    })

    it("reads a commit's merged pull requests", async () => {
        const { run, calls } = fakeRunner({
            gh: { stdout: '{"number":4,"title":"Add it","author":"ann"}\n' },
        })
        const source = ghChangeSource(run, 'o/r', 'tok')
        expect(await source.pulls('c1')).toEqual([pull(4, 'Add it', 'ann')])
        expect(calls[0]?.args.slice(0, 2)).toEqual(['api', 'repos/o/r/commits/c1/pulls'])
        expect(calls[0]?.args[3]).toContain('select(.merged_at != null)')
    })

    it('fails when gh does', async () => {
        const { run } = fakeRunner({ gh: { code: 1 } })
        await expect(ghChangeSource(run, 'o/r', 'tok').commits('a', 'b')).rejects.toThrow(
            'exited with 1',
        )
    })
})
