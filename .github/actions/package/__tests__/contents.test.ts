import { describe, expect, it } from 'vitest'
import { manifest, missing, shipsText } from '../src/contents.js'

describe('shipsText', () => {
    it('ships kernel and dialect texts under crates/', () => {
        expect(shipsText('crates/taggart-kernel/kernel@1.tg')).toBe(true)
        expect(shipsText('crates/taggart-testkit/fixtures/dialect-code.tg')).toBe(true)
    })

    it('leaves out corpora, tests, examples, node_modules and build output', () => {
        for (const path of [
            'crates/taggart-syntax/corpus/claim/basics.tg',
            'crates/taggart-cli/tests/session.tg',
            'crates/taggart-cli/examples/basics.tg',
            'crates/x/node_modules/y/z.tg',
            'crates/x/target/z.tg',
        ]) {
            expect(shipsText(path), path).toBe(false)
        }
    })

    it('ships nothing outside crates/ or that is not a .tg', () => {
        expect(shipsText('cookbooks/a.tg')).toBe(false)
        expect(shipsText('crates/taggart-kernel/README.md')).toBe(false)
    })
})

describe('missing', () => {
    it('names nothing for a built checkout', () => {
        expect(missing(() => true)).toEqual([])
    })

    it('names each missing piece with the step that makes it', () => {
        const present = new Set(['target/release/taggart', 'target/laws'])
        const lacks = missing((p) => present.has(p))
        expect(lacks).toContain(
            'target/release/taggartd is missing: build in release first',
        )
        expect(lacks).toContain(
            'target/sources is missing: run cargo xtask build-laws first',
        )
        expect(lacks.some((m) => m.startsWith('target/release/taggart '))).toBe(false)
        expect(lacks.some((m) => m.startsWith('target/laws '))).toBe(false)
    })
})

describe('manifest', () => {
    it('records the version, commit and platform', () => {
        expect(manifest('1.2.3', 'abc', { os: 'linux', arch: 'amd64' })).toEqual({
            name: 'taggart',
            version: '1.2.3',
            commit: 'abc',
            platform: 'linux-amd64',
        })
    })

    it('says unknown for a missing commit', () => {
        expect(manifest('1', undefined, { os: 'linux', arch: 'amd64' }).commit).toBe(
            'unknown',
        )
    })
})
