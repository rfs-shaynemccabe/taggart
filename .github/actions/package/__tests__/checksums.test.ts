import { createHash } from 'node:crypto'
import { writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { checksumLine, parseChecksums, sha256, verifyDir } from '../src/checksums.js'
import { tempTree } from './helpers.js'

const hex = (text: string) => createHash('sha256').update(text).digest('hex')

describe('checksum lines', () => {
    it('round-trip in the sha256sum format', () => {
        const line = checksumLine('a.tar.gz', hex('a'))
        expect(line).toBe(`${hex('a')}  a.tar.gz\n`)
        expect(parseChecksums(line)).toEqual([{ name: 'a.tar.gz', hex: hex('a') }])
    })

    it('read binary-mode lines too', () => {
        expect(parseChecksums(`${hex('a')} *a.tar.gz\n`)).toEqual([
            { name: 'a.tar.gz', hex: hex('a') },
        ])
    })

    it('reject anything else', () => {
        expect(() => parseChecksums('abc  a.tar.gz')).toThrow('not a sha256sum line')
    })
})

describe('sha256', () => {
    it('hashes the file', async () => {
        const dir = await tempTree({ a: 'hello' })
        await expect(sha256(join(dir, 'a'))).resolves.toBe(hex('hello'))
    })
})

describe('verifyDir', () => {
    it('checks every listed file and returns their names', async () => {
        const dir = await tempTree({
            'a.tar.gz': 'a',
            'a.tar.gz.sha256': checksumLine('a.tar.gz', hex('a')),
            'b.tar.gz': 'b',
            'b.tar.gz.sha256': checksumLine('b.tar.gz', hex('b')),
        })
        await expect(verifyDir(dir)).resolves.toEqual(['a.tar.gz', 'b.tar.gz'])
    })

    it('throws on a mismatch, naming both sums', async () => {
        const dir = await tempTree({
            'a.tar.gz': 'tampered',
            'a.tar.gz.sha256': checksumLine('a.tar.gz', hex('a')),
        })
        await expect(verifyDir(dir)).rejects.toThrow(
            `a.tar.gz: sha256 is ${hex('tampered')}, but a.tar.gz.sha256 says ${hex('a')}`,
        )
    })

    it('throws when a listed file is missing', async () => {
        const dir = await tempTree({
            'a.tar.gz.sha256': checksumLine('a.tar.gz', hex('a')),
        })
        await expect(verifyDir(dir)).rejects.toThrow(/ENOENT/)
    })

    it('throws when there is nothing to check', async () => {
        const dir = await tempTree()
        await writeFile(join(dir, 'a.tar.gz'), 'a')
        await expect(verifyDir(dir)).rejects.toThrow('no .sha256 files')
    })
})
