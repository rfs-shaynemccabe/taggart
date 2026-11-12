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
 * Whether `path`, relative to the checkout and `/`-separated, is a kernel or dialect
 * text the package carries, at the path `:install` is given in a checkout.
 */
export function shipsText(path: string): boolean {
    if (!path.startsWith('crates/') || !path.endsWith('.tg')) return false
    return !path.split('/').some((part) => NOT_SHIPPED.has(part))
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
