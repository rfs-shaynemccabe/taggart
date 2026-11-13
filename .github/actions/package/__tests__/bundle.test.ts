import { createHash } from 'node:crypto'
import { existsSync } from 'node:fs'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { bundle, shippedTexts } from '../src/bundle.js'
import { SMOKE_MODULE } from '../src/smoke.js'
import { fakeLogger, fakeRunner, tempTree, type Call } from './helpers.js'

const COMMIT = '0f52b59cba97046570493facdcbca67f72849de1'
const linux = { os: 'linux', arch: 'arm64' }

/** A checkout as `cargo xtask build-laws` and the release build leave it. */
function builtCheckout(skip: string[] = []) {
    const files: Record<string, string> = {
        'target/release/taggart': 'repl',
        'target/release/taggartd': 'daemon',
        'target/release/taggart-mcp': 'mcp',
        'target/release/taggart-ls': 'ls',
        'target/release/taggart-hub': 'hub',
        'target/laws/kernel-laws.sha256': 'abc',
        'target/registry/@rfsmart/taggart-kernel-laws.json': '{}',
        'target/sources/built.json': '[]',
        'target/embed-model/model': 'weights',
        'target/source-build/stale': 'not shipped',
        'crates/taggart-kernel/kernel@1.tg': 'kernel',
        'crates/taggart-testkit/fixtures/dialect-code.tg': 'dialect',
        'crates/taggart-syntax/corpus/claim/basics.tg': 'corpus',
        'crates/taggart-generative-laws/suites/refresh.suite': 'suite',
        'crates/taggart-generative-laws/prompts/taggart-claims.md': 'prompt',
        'crates/taggart-generative-laws/README.md': 'not shipped',
    }
    for (const s of skip) delete files[s]
    return tempTree(files)
}

/** The commands a good build answers: git, the smoke REPL, and tar. */
function goodRunner(overrides: Parameters<typeof fakeRunner>[0] = {}) {
    return fakeRunner({
        git: { stdout: `${COMMIT}\n` },
        // The REPL boots from the package, so it leaves the package's boot caches.
        taggart: async (call: Call) => {
            const home = call.options.env?.['TAGGART_HOME'] ?? ''
            await mkdir(join(home, 'target/law-cache'), { recursive: true })
            await mkdir(join(home, 'target/source-cache'), { recursive: true })
            return {
                stdout: `%1 committed ${SMOKE_MODULE} IS Module [1]\n%2 committed pkg:npm/smoke IS Package [2]\n`,
            }
        },
        tar: async (call: Call) => {
            await writeFile(call.args[3] ?? '', 'tarball')
            return {}
        },
        ...overrides,
    })
}

describe('shippedTexts', () => {
    it('finds the kernel and dialect texts and the law suites and prompts, leaving out corpora', async () => {
        const root = await builtCheckout()
        await expect(shippedTexts(root)).resolves.toEqual([
            'crates/taggart-generative-laws/prompts/taggart-claims.md',
            'crates/taggart-generative-laws/suites/refresh.suite',
            'crates/taggart-kernel/kernel@1.tg',
            'crates/taggart-testkit/fixtures/dialect-code.tg',
        ])
    })
})

describe('bundle', () => {
    it('assembles, smoke-checks and packs the package', async () => {
        const root = await builtCheckout()
        const out = join(root, 'target/package')
        const { run, calls } = goodRunner()
        const { log, infos } = fakeLogger()

        const result = await bundle(run, log, { root, out, platform: linux, env: {} })

        const dir = join(out, 'taggart')
        expect(result).toEqual({
            version: '0f52b59cba97',
            dir,
            tarball: join(out, 'taggart-0f52b59cba97-linux-arm64.tar.gz'),
            checksum: join(out, 'taggart-0f52b59cba97-linux-arm64.tar.gz.sha256'),
            claims: 2,
        })
        for (const path of [
            'target/release/taggartd',
            'target/laws/kernel-laws.sha256',
            'target/release/taggart-hub',
            'target/registry/@rfsmart/taggart-kernel-laws.json',
            'target/sources/built.json',
            'target/embed-model/model',
            'crates/taggart-kernel/kernel@1.tg',
            'crates/taggart-testkit/fixtures/dialect-code.tg',
        ]) {
            expect(existsSync(join(dir, path)), path).toBe(true)
        }
        for (const path of [
            'target/source-build',
            'target/law-cache',
            'target/source-cache',
            'crates/taggart-syntax',
        ]) {
            expect(existsSync(join(dir, path)), path).toBe(false)
        }
        expect(JSON.parse(await readFile(join(dir, 'PACKAGE.json'), 'utf8'))).toEqual({
            name: 'taggart',
            version: '0f52b59cba97',
            commit: COMMIT,
            platform: 'linux-arm64',
        })
        const sum = createHash('sha256').update('tarball').digest('hex')
        expect(await readFile(result.checksum, 'utf8')).toBe(
            `${sum}  taggart-0f52b59cba97-linux-arm64.tar.gz\n`,
        )
        expect(infos).toContain(`smoke: 2 claims from ${dir}`)

        const repl = calls.find((c) => c.command === join(dir, 'target/release/taggart'))
        expect(repl?.args).toContain('--prebuilt')
        expect(repl?.args.slice(-2)).toEqual(['--batch', 'smoke.tgr'])
        expect(repl?.options.env?.['TAGGART_HOME']).toBe(dir)
    })

    it('takes a tag for the version', async () => {
        const root = await builtCheckout()
        const result = await bundle(goodRunner().run, fakeLogger().log, {
            root,
            out: join(root, 'out'),
            platform: { os: 'darwin', arch: 'arm64' },
            env: { GITHUB_REF_TYPE: 'tag', GITHUB_REF_NAME: 'v1.2.3' },
        })
        expect(result.tarball).toBe(
            join(root, 'out', 'taggart-1.2.3-darwin-arm64.tar.gz'),
        )
    })

    it('names what an unbuilt checkout lacks, and runs nothing', async () => {
        const root = await builtCheckout([
            'target/release/taggart-mcp',
            'target/embed-model/model',
        ])
        const { run, calls } = goodRunner()
        await expect(
            bundle(run, fakeLogger().log, {
                root,
                out: join(root, 'out'),
                platform: linux,
                env: {},
            }),
        ).rejects.toThrow(
            'target/release/taggart-mcp is missing: build in release first\n' +
                'target/embed-model is missing: run cargo xtask build-laws first',
        )
        expect(calls).toEqual([])
    })

    it("packs nothing when the package doesn't boot, and shows the REPL's output", async () => {
        const root = await builtCheckout()
        const { run, calls } = goodRunner({
            taggart: { code: 1, stderr: 'taggartd exited before it listened' },
        })
        await expect(
            bundle(run, fakeLogger().log, {
                root,
                out: join(root, 'out'),
                platform: linux,
                env: {},
            }),
        ).rejects.toThrow(
            /did not boot and extract .*\(exit 1\):\ntaggartd exited before it listened/,
        )
        expect(calls.some((c) => c.command === 'tar')).toBe(false)
    })

    it('fails the smoke check when the module was not recorded', async () => {
        const root = await builtCheckout()
        const { run } = goodRunner({
            taggart: { stdout: '%1 committed pkg:npm/smoke IS Package\n' },
        })
        await expect(
            bundle(run, fakeLogger().log, {
                root,
                out: join(root, 'out'),
                platform: linux,
                env: {},
            }),
        ).rejects.toThrow(/did not boot and extract .*\(exit 0\)/)
    })

    it('strips the binaries on Linux', async () => {
        const root = await builtCheckout()
        const { run, calls } = goodRunner()
        await bundle(run, fakeLogger().log, {
            root,
            out: join(root, 'out'),
            platform: linux,
            env: {},
        })
        const stripped = calls.filter(
            (c) => c.command === 'strip' && c.args[0] !== '--version',
        )
        expect(stripped.map((c) => c.args[0]?.split('/').pop())).toEqual([
            'taggart',
            'taggartd',
            'taggart-mcp',
            'taggart-ls',
            'taggart-hub',
        ])
    })

    it("warns and keeps going when strip isn't there", async () => {
        const root = await builtCheckout()
        const { run, calls } = goodRunner({ strip: { code: 127 } })
        const { log, warnings } = fakeLogger()
        await bundle(run, log, { root, out: join(root, 'out'), platform: linux, env: {} })
        expect(warnings).toEqual([
            'strip is not on PATH, so the binaries keep their symbols',
        ])
        expect(calls.filter((c) => c.command === 'strip')).toHaveLength(1)
    })

    it("doesn't strip on macOS", async () => {
        const root = await builtCheckout()
        const { run, calls } = goodRunner()
        await bundle(run, fakeLogger().log, {
            root,
            out: join(root, 'out'),
            platform: { os: 'darwin', arch: 'arm64' },
            env: {},
        })
        expect(calls.some((c) => c.command === 'strip')).toBe(false)
    })
})
