/** A package's platform, as its name spells it: `linux-arm64`. */
export interface Platform {
    os: string
    arch: string
}

/** Node's architecture names, as container platforms spell them. */
const ARCHES: Record<string, string> = { x64: 'amd64', arm64: 'arm64' }

export function platformOf(
    os: string = process.platform,
    arch: string = process.arch,
): Platform {
    return { os, arch: ARCHES[arch] ?? arch }
}

/**
 * The version a package is named by: `PACKAGE_VERSION`, else a `v<version>` tag's
 * version, else the commit's first 12 digits.
 */
export function versionOf(
    env: Record<string, string | undefined>,
    commit: string | undefined,
): string {
    if (env['PACKAGE_VERSION']) return env['PACKAGE_VERSION']
    const ref = env['GITHUB_REF_NAME']
    if (env['GITHUB_REF_TYPE'] === 'tag' && ref) return ref.replace(/^v/, '')
    return commit ? commit.slice(0, 12) : 'unknown'
}

export function packageName(version: string, platform: Platform): string {
    return `taggart-${version}-${platform.os}-${platform.arch}`
}

export function tarballName(version: string, platform: Platform): string {
    return `${packageName(version, platform)}.tar.gz`
}
