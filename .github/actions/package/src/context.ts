import { cp, mkdir, readdir, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { verifyDir } from './checksums.js'
import { PackageError } from './errors.js'
import { check, type Logger, type Runner } from './exec.js'

/** The image's platforms: each needs its package in the build context. */
export const IMAGE_ARCHES = ['amd64', 'arm64'] as const

/** Each architecture's tarball among `files`: exactly one each. */
export function tarballsByArch(
    files: readonly string[],
    arches: readonly string[],
    os = 'linux',
): Map<string, string> {
    const out = new Map<string, string>()
    for (const arch of arches) {
        const found = files.filter(
            (f) => f.startsWith('taggart-') && f.endsWith(`-${os}-${arch}.tar.gz`),
        )
        const [only] = found
        if (only === undefined) {
            throw new PackageError(
                `no ${os}-${arch} package among: ${files.join(', ') || '(none)'}`,
            )
        }
        if (found.length > 1) {
            throw new PackageError(
                `more than one ${os}-${arch} package: ${found.join(', ')}`,
            )
        }
        out.set(arch, only)
    }
    return out
}

export interface ContextOptions {
    /** Where the downloaded packages and their `.sha256` files are. */
    packages: string
    /** The build context to write. */
    context: string
    dockerfile: string
    arches: readonly string[]
}

/**
 * The image's build context: the Dockerfile, and each platform's package unpacked at
 * `packages/<arch>/taggart`, after every package's checksum is checked.
 */
export async function buildContext(
    run: Runner,
    log: Logger,
    options: ContextOptions,
): Promise<Map<string, string>> {
    const { packages, context, dockerfile, arches } = options
    const checked = await verifyDir(packages)
    const byArch = tarballsByArch(await readdir(packages), arches)
    for (const [arch, file] of byArch) {
        if (!checked.includes(file)) {
            throw new PackageError(`${file} has no checksum in ${packages}`)
        }
        const dest = join(context, 'packages', arch)
        await rm(dest, { recursive: true, force: true })
        await mkdir(dest, { recursive: true })
        await check(run, 'tar', ['-xzf', join(packages, file), '-C', dest], {
            stdout: 'inherit',
            stderr: 'inherit',
        })
        log.info(`${arch}: ${file}`)
    }
    await cp(dockerfile, join(context, 'Dockerfile'))
    return byArch
}
