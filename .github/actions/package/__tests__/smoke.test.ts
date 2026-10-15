import { describe, expect, it } from 'vitest'
import { readSmoke, SMOKE_MODULE, smokeScript } from '../src/smoke.js'

describe('smokeScript', () => {
    it('installs from the package, extracts the tree, and stops the daemon', () => {
        const lines = smokeScript('/opt/taggart', '/tmp/tree').split('\n')
        expect(lines[0]).toBe(
            ':install dialect/code /opt/taggart/crates/taggart-testkit/fixtures/dialect-code.tg',
        )
        expect(lines).toContain(':snapshot app:smoke /tmp/tree')
        expect(lines).toContain(':extract extractor:lsp app:smoke')
        expect(lines).toContain(':extract extractor:lsp-json app:smoke')
        expect(lines.at(-2)).toBe(':shutdown')
    })
})

describe('readSmoke', () => {
    it('passes when the module is committed, and counts every commit', () => {
        const output = [
            '> :snapshot app:smoke /tmp/tree',
            `%1 committed ${SMOKE_MODULE} IS Module @src:${SMOKE_MODULE}@f9d6#L1-L3 [badd58c5]`,
            '%2 committed pkg:npm/smoke IS Package [a83b0bae]',
        ].join('\n')
        expect(readSmoke(output)).toEqual({ ok: true, claims: 2 })
    })

    it('fails when the module is only rejected', () => {
        const output = `%1 rejected ${SMOKE_MODULE} IS Module: law/exists`
        expect(readSmoke(output)).toEqual({ ok: false, claims: 0 })
    })

    it('fails on another module', () => {
        const output = '%1 committed mod:app:smoke/src/other.ts IS Module [1]'
        expect(readSmoke(output)).toEqual({ ok: false, claims: 1 })
    })
})
