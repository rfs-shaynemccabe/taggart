import { readdir } from 'node:fs/promises'
import { resolve } from 'node:path'
import * as core from '@actions/core'
import * as github from '@actions/github'
import { bundle } from './bundle.js'
import { changelog, ghChangeSource } from './changelog.js'
import { buildContext, IMAGE_ARCHES } from './context.js'
import { PackageError } from './errors.js'
import { spawnRunner } from './exec.js'
import { createGitHubReleaseStore } from './github-release.js'
import { platformOf } from './platform.js'
import { attach, summary } from './release.js'
import { versionFor } from './version.js'

function required(name: string): string {
    const value = core.getInput(name)
    if (!value) throw new PackageError(`${name} is required in this mode.`)
    return value
}

/** The packages and checksums in `dir`, by name. */
async function packageFiles(dir: string): Promise<string[]> {
    const files = (await readdir(dir)).filter(
        (f) => f.endsWith('.tar.gz') || f.endsWith('.tar.gz.sha256'),
    )
    if (files.length === 0) throw new PackageError(`no packages in ${dir}`)
    return files.sort()
}

export async function run(): Promise<void> {
    try {
        const mode = core.getInput('mode')
        if (mode === 'bundle') {
            const root = resolve(core.getInput('root') || '.')
            const version = core.getInput('version')
            const result = await bundle(spawnRunner, core, {
                root,
                out: resolve(root, core.getInput('out') || 'target/package'),
                platform: platformOf(),
                env: { ...process.env, ...(version ? { PACKAGE_VERSION: version } : {}) },
            })
            core.setOutput('version', result.version)
            core.setOutput('package', result.dir)
            core.setOutput('tarball', result.tarball)
        } else if (mode === 'context') {
            await buildContext(spawnRunner, core, {
                packages: resolve(core.getInput('packages') || 'dist'),
                context: resolve(core.getInput('context') || 'context'),
                dockerfile: resolve(
                    core.getInput('dockerfile') || 'packaging/Dockerfile',
                ),
                arches: IMAGE_ARCHES,
            })
        } else if (mode === 'version') {
            const { eventName, ref, runNumber, sha, payload } = github.context
            const defaultBranch =
                (payload.repository?.default_branch as string | undefined) ?? 'main'
            const run = versionFor(
                { eventName, ref, defaultBranch, runNumber, sha },
                new Date(),
            )
            core.info(`version ${run.version}, release: ${run.release}`)
            core.setOutput('version', run.version)
            core.setOutput('tag', run.tag)
            core.setOutput('release', run.release)
        } else if (mode === 'release') {
            // action.yml defaults this to github.token, so an empty value means someone wired
            // it to a secret that is not set.
            const token = core.getInput('github-token')
            if (!token) {
                throw new PackageError(
                    'github-token is empty. Check the secret it is wired to.',
                )
            }
            const tag = required('tag')
            const target = core.getInput('target') || github.context.sha
            const packages = resolve(core.getInput('packages') || 'dist')
            const { owner, repo } = github.context.repo
            const store = createGitHubReleaseStore(github.getOctokit(token), owner, repo)
            const source = ghChangeSource(spawnRunner, `${owner}/${repo}`, token)
            const outcome = await attach(
                store,
                core,
                { tag, target, prerelease: core.getBooleanInput('prerelease') },
                (previous) =>
                    changelog(source, {
                        repo: `${owner}/${repo}`,
                        serverUrl: github.context.serverUrl,
                        previous,
                        tag,
                        head: target,
                    }),
                packages,
                await packageFiles(packages),
            )
            core.info(`${outcome} the ${tag} release`)
        } else if (mode === 'summary') {
            const packages = resolve(core.getInput('packages') || 'dist')
            await core.summary
                .addRaw(
                    summary({
                        digest: required('digest'),
                        tags: core.getInput('tags'),
                        files: await packageFiles(packages),
                    }),
                )
                .write()
        } else {
            throw new PackageError(
                `mode must be version, bundle, context, release or summary, not "${mode}".`,
            )
        }
    } catch (error) {
        // A PackageError is something the caller can fix, so it gets the message alone.
        // Anything else keeps its stack, because it is a bug in here.
        if (error instanceof PackageError) {
            core.setFailed(error.message)
        } else if (error instanceof Error) {
            core.setFailed(`taggart package failed: ${error.stack ?? error.message}`)
        } else {
            core.setFailed(`taggart package failed: ${String(error)}`)
        }
    }
}

void run()
