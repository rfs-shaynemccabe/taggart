import { createHash } from 'node:crypto'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { checksumLine } from '../src/checksums.js'
import { buildContext, IMAGE_ARCHES, tarballsByArch } from '../src/context.js'
import { fakeLogger, fakeRunner, tempTree } from './helpers.js'

const hex = (text: string) => createHash('sha256').update(text).digest('hex')

describe('tarballsByArch', () => {
    const files = [
        'taggart-1.2.3-linux-amd64.tar.gz',
        'taggart-1.2.3-linux-amd64.tar.gz.sha256',
        'taggart-1.2.3-linux-arm64.tar.gz',
        'taggart-1.2.3-linux-arm64.tar.gz.sha256',
    ]

    it('finds one tarball per architecture', () => {
        expect([...tarballsByArch(files, IMAGE_ARCHES)]).toEqual([
            ['amd64', 'taggart-1.2.3-linux-amd64.tar.gz'],
            ['arm64', 'taggart-1.2.3-linux-arm64.tar.gz'],
        ])
    })

    it('throws when an architecture is missing', () => {
        expect(() => tarballsByArch(files.slice(0, 2), IMAGE_ARCHES)).toThrow(
            'no linux-arm64 package among: taggart-1.2.3-linux-amd64.tar.gz,',
        )
    })

    it('throws when an architecture has two', () => {
        const two = [...files, 'taggart-1.2.4-linux-arm64.tar.gz']
        expect(() => tarballsByArch(two, IMAGE_ARCHES)).toThrow(
            'more than one linux-arm64 package',
        )
    })

    it("doesn't take another OS's package", () => {
        expect(() =>
            tarballsByArch(['taggart-1-darwin-arm64.tar.gz'], ['arm64']),
        ).toThrow('no linux-arm64 package')
    })
})

async function downloaded(tarballs: Record<string, string>, checksummed = true) {
    const files: Record<string, string> = { Dockerfile: 'FROM scratch\n' }
    for (const [name, body] of Object.entries(tarballs)) {
        files[`dist/${name}`] = body
        if (checksummed) files[`dist/${name}.sha256`] = checksumLine(name, hex(body))
    }
    return tempTree(files)
}

describe('buildContext', () => {
    it('checks the sums, unpacks each platform, and copies the Dockerfile', async () => {
        const dir = await downloaded({
            'taggart-1-linux-amd64.tar.gz': 'amd',
            'taggart-1-linux-arm64.tar.gz': 'arm',
        })
        const { run, calls } = fakeRunner()
        const { log, infos } = fakeLogger()
        await buildContext(run, log, {
            packages: join(dir, 'dist'),
            context: join(dir, 'context'),
            dockerfile: join(dir, 'Dockerfile'),
            arches: IMAGE_ARCHES,
        })
        expect(calls.map((c) => c.args)).toEqual([
            [
                '-xzf',
                join(dir, 'dist/taggart-1-linux-amd64.tar.gz'),
                '-C',
                join(dir, 'context/packages/amd64'),
            ],
            [
                '-xzf',
                join(dir, 'dist/taggart-1-linux-arm64.tar.gz'),
                '-C',
                join(dir, 'context/packages/arm64'),
            ],
        ])
        expect(await readFile(join(dir, 'context/Dockerfile'), 'utf8')).toBe(
            'FROM scratch\n',
        )
        expect(infos).toEqual([
            'amd64: taggart-1-linux-amd64.tar.gz',
            'arm64: taggart-1-linux-arm64.tar.gz',
        ])
    })

    it('unpacks nothing when a sum is wrong', async () => {
        const dir = await downloaded({
            'taggart-1-linux-amd64.tar.gz': 'amd',
            'taggart-1-linux-arm64.tar.gz': 'arm',
        })
        await writeFile(join(dir, 'dist/taggart-1-linux-arm64.tar.gz'), 'tampered')
        const { run, calls } = fakeRunner()
        await expect(
            buildContext(run, fakeLogger().log, {
                packages: join(dir, 'dist'),
                context: join(dir, 'context'),
                dockerfile: join(dir, 'Dockerfile'),
                arches: IMAGE_ARCHES,
            }),
        ).rejects.toThrow('taggart-1-linux-arm64.tar.gz: sha256 is')
        expect(calls).toEqual([])
    })

    it('refuses a package with no checksum', async () => {
        const dir = await downloaded({ 'taggart-1-linux-amd64.tar.gz': 'amd' })
        await writeFile(join(dir, 'dist/taggart-1-linux-arm64.tar.gz'), 'arm')
        await expect(
            buildContext(fakeRunner().run, fakeLogger().log, {
                packages: join(dir, 'dist'),
                context: join(dir, 'context'),
                dockerfile: join(dir, 'Dockerfile'),
                arches: IMAGE_ARCHES,
            }),
        ).rejects.toThrow('taggart-1-linux-arm64.tar.gz has no checksum')
    })

    it('fails when tar does', async () => {
        const dir = await downloaded({ 'taggart-1-linux-amd64.tar.gz': 'amd' })
        const { run } = fakeRunner({ tar: { code: 2 } })
        await expect(
            buildContext(run, fakeLogger().log, {
                packages: join(dir, 'dist'),
                context: join(dir, 'context'),
                dockerfile: join(dir, 'Dockerfile'),
                arches: ['amd64'],
            }),
        ).rejects.toThrow(/tar -xzf .* exited with 2/)
    })
})
