import { existsSync } from 'node:fs'
import { cp, mkdir, mkdtemp, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, sep } from 'node:path'
import { checksumLine, sha256 } from './checksums.js'
import {
    BINARIES,
    BOOT_CACHES,
    TARGET_DIRS,
    manifest,
    missing,
    shipsText,
} from './contents.js'
import { PackageError } from './errors.js'
import { check, type Logger, type Runner } from './exec.js'
import { tarballName, versionOf, type Platform } from './platform.js'
import { readSmoke, SMOKE_TREE, smokeScript } from './smoke.js'

export interface BundleOptions {
    /** The built checkout. */
    root: string
    /** Where the package directory and its tarball go. */
    out: string
    platform: Platform
    /** Names the version (see `versionOf`), and is what the smoke check's REPL runs with. */
    env: Record<string, string | undefined>
}

export interface Bundled {
    version: string
    /** The package directory, `<out>/taggart`. */
    dir: string
    tarball: string
    checksum: string
    /** Claims the smoke check committed. */
    claims: number
}

/**
 * The kernel and dialect texts, and the law crates' suites and prompts, in the
 * checkout, relative to it and `/`-separated.
 */
export async function shippedTexts(root: string): Promise<string[]> {
    const entries = await readdir(join(root, 'crates'), { recursive: true })
    return entries
        .map((e) => `crates/${e.split(sep).join('/')}`)
        .filter(shipsText)
        .sort()
}

/**
 * Assembles the built checkout into the package: a directory to point TAGGART_HOME
 * and `--root` at, wherever it is unpacked. Checks it boots and extracts from there,
 * then packs it with its sha256.
 */
export async function bundle(
    run: Runner,
    log: Logger,
    options: BundleOptions,
): Promise<Bundled> {
    const { root, out, platform, env } = options
    const lacks = missing((path) => existsSync(join(root, path)))
    if (lacks.length > 0) throw new PackageError(lacks.join('\n'))

    const head = await run('git', ['rev-parse', 'HEAD'], {
        stdout: 'pipe',
        stderr: 'ignore',
        cwd: root,
    })
    const commit = head.code === 0 ? head.stdout.trim() : undefined
    const version = versionOf(env, commit)

    const dir = join(out, 'taggart')
    await rm(dir, { recursive: true, force: true })
    await mkdir(join(dir, 'target/release'), { recursive: true })
    for (const b of BINARIES) {
        await cp(join(root, 'target/release', b), join(dir, 'target/release', b))
    }
    if (platform.os === 'linux') {
        await stripBinaries(run, log, dir)
    }
    for (const d of TARGET_DIRS) {
        await cp(join(root, 'target', d), join(dir, 'target', d), {
            recursive: true,
            verbatimSymlinks: true,
        })
    }
    for (const text of await shippedTexts(root)) {
        await mkdir(dirname(join(dir, text)), { recursive: true })
        await cp(join(root, text), join(dir, text))
    }
    await writeFile(
        join(dir, 'PACKAGE.json'),
        `${JSON.stringify(manifest(version, commit, platform), null, 2)}\n`,
    )

    const claims = await smoke(run, log, dir, env)
    for (const c of BOOT_CACHES) {
        await rm(join(dir, 'target', c), { recursive: true, force: true })
    }

    const name = tarballName(version, platform)
    const tarball = join(out, name)
    await check(run, 'tar', ['-C', out, '-czf', tarball, 'taggart'], {
        stdout: 'inherit',
        stderr: 'inherit',
    })
    const checksum = `${tarball}.sha256`
    await writeFile(checksum, checksumLine(name, await sha256(tarball)))
    log.info(`packed ${tarball}`)
    return { version, dir, tarball, checksum, claims }
}

async function stripBinaries(run: Runner, log: Logger, dir: string): Promise<void> {
    const probe = await run('strip', ['--version'], {
        stdout: 'ignore',
        stderr: 'ignore',
    }).catch(() => undefined)
    if (probe?.code !== 0) {
        log.warning('strip is not on PATH, so the binaries keep their symbols')
        return
    }
    for (const b of BINARIES) {
        await check(run, 'strip', [join(dir, 'target/release', b)], {
            stdout: 'inherit',
            stderr: 'inherit',
        })
    }
}

/**
 * Boots a new store from the package, not the checkout, and extracts a two-file tree.
 * Returns how many claims it committed; throws with the REPL's output when it fails.
 */
export async function smoke(
    run: Runner,
    log: Logger,
    dir: string,
    env: Record<string, string | undefined>,
): Promise<number> {
    const work = await mkdtemp(join(tmpdir(), 'taggart-smoke-'))
    try {
        const tree = join(work, 'tree')
        for (const [path, text] of Object.entries(SMOKE_TREE)) {
            await mkdir(dirname(join(tree, path)), { recursive: true })
            await writeFile(join(tree, path), text)
        }
        await mkdir(join(work, 'run'))
        await writeFile(join(work, 'smoke.tgr'), smokeScript(dir, tree))
        const repl = join(dir, 'target/release/taggart')
        const args = ['--store', join(work, 'smoke.db'), '--root', dir, '--prebuilt']
        const r = await run(repl, [...args, '--batch', 'smoke.tgr'], {
            stdout: 'pipe',
            stderr: 'pipe',
            cwd: work,
            env: { ...env, TAGGART_HOME: dir, TAGGART_RUNTIME_DIR: join(work, 'run') },
        })
        const result = readSmoke(r.stdout)
        if (r.code !== 0 || !result.ok) {
            throw new PackageError(
                `the package did not boot and extract from ${dir} (exit ${r.code}):\n${r.stdout}${r.stderr}`,
            )
        }
        log.info(`smoke: ${result.claims} claims from ${dir}`)
        return result.claims
    } finally {
        await rm(work, { recursive: true, force: true })
    }
}
