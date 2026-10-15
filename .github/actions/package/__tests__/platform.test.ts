import { describe, expect, it } from 'vitest'
import { packageName, platformOf, tarballName, versionOf } from '../src/platform.js'

describe('platformOf', () => {
    it('spells architectures as container platforms do', () => {
        expect(platformOf('linux', 'x64')).toEqual({ os: 'linux', arch: 'amd64' })
        expect(platformOf('linux', 'arm64')).toEqual({ os: 'linux', arch: 'arm64' })
    })

    it('passes other architectures through', () => {
        expect(platformOf('linux', 'riscv64')).toEqual({ os: 'linux', arch: 'riscv64' })
    })
})

describe('versionOf', () => {
    const commit = '0f52b59cba97046570493facdcbca67f72849de1'

    it('takes PACKAGE_VERSION over everything', () => {
        const env = {
            PACKAGE_VERSION: '9.9.9',
            GITHUB_REF_TYPE: 'tag',
            GITHUB_REF_NAME: 'v1.2.3',
        }
        expect(versionOf(env, commit)).toBe('9.9.9')
    })

    it("takes a tag's version without its v", () => {
        expect(
            versionOf({ GITHUB_REF_TYPE: 'tag', GITHUB_REF_NAME: 'v1.2.3' }, commit),
        ).toBe('1.2.3')
    })

    it('ignores the ref name of a branch', () => {
        expect(
            versionOf({ GITHUB_REF_TYPE: 'branch', GITHUB_REF_NAME: 'main' }, commit),
        ).toBe('0f52b59cba97')
    })

    it('falls back to unknown with no commit', () => {
        expect(versionOf({}, undefined)).toBe('unknown')
    })
})

describe('names', () => {
    it('name the version and platform', () => {
        const p = { os: 'linux', arch: 'arm64' }
        expect(packageName('1.2.3', p)).toBe('taggart-1.2.3-linux-arm64')
        expect(tarballName('1.2.3', p)).toBe('taggart-1.2.3-linux-arm64.tar.gz')
    })
})
