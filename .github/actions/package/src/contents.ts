import type { Platform } from './platform.js'

/** The binaries under `target/release`. */
export const BINARIES = [
    'taggart',
    'taggartd',
    'taggart-mcp',
    'taggart-ls',
    'taggart-hub',
] as const

/** What `cargo xtask build-laws` leaves under `target/` that the daemon reads. */
export const TARGET_DIRS = ['laws', 'registry', 'sources', 'embed-model'] as const

/**
 * What booting from the package writes under its `target/`. Compiled laws are per
 * machine and extractor caches per store, so neither ships.
 */
export const BOOT_CACHES = ['law-cache', 'source-cache'] as const

const NOT_SHIPPED = new Set(['corpus', 'tests', 'examples', 'node_modules', 'target'])

/**
 * Whether `path`, relative to the checkout and `/`-separated, is a file the package
 * carries at its checkout path: a kernel or dialect text, as `:install` is given it,
 * or a law crate's suite or prompt, which stamping a text hashes and a kernel's
 * `file://crates/...` pins read.
 */
export function shipsText(path: string): boolean {
    if (!path.startsWith('crates/')) return false
    const parts = path.split('/')
    if (parts.some((part) => NOT_SHIPPED.has(part))) return false
    if (path.endsWith('.tg')) return true
    const [, , dir, file, ...rest] = parts
    if (file === undefined || rest.length > 0) return false
    return (
        (dir === 'suites' && file.endsWith('.suite')) ||
        (dir === 'prompts' && file.endsWith('.md'))
    )
}

/** What a checkout lacks to be packaged, each with the step that makes it. */
export function missing(exists: (path: string) => boolean): string[] {
    const out: string[] = []
    for (const b of BINARIES) {
        if (!exists(`target/release/${b}`)) {
            out.push(`target/release/${b} is missing: build in release first`)
        }
    }
    for (const d of TARGET_DIRS) {
        if (!exists(`target/${d}`)) {
            out.push(`target/${d} is missing: run cargo xtask build-laws first`)
        }
    }
    return out
}

export interface Manifest {
    name: 'taggart'
    version: string
    commit: string
    platform: string
}

/** `PACKAGE.json`: what the package is and what it was built from. */
export function manifest(
    version: string,
    commit: string | undefined,
    platform: Platform,
): Manifest {
    return {
        name: 'taggart',
        version,
        commit: commit ?? 'unknown',
        platform: `${platform.os}-${platform.arch}`,
    }
}
