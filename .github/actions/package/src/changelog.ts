import { check, type Runner } from './exec.js'

export interface Pull {
    number: number
    title: string
    author: string
}

/** What a changelog asks of the repository. */
export interface ChangeSource {
    /** The commits on `head` since `base`, oldest first. */
    commits(base: string, head: string): Promise<string[]>
    /** The merged pull requests that brought `sha`. */
    pulls(sha: string): Promise<Pull[]>
}

/** A ChangeSource that asks `gh api`, authenticated with `token`. */
export function ghChangeSource(run: Runner, repo: string, token: string): ChangeSource {
    const gh = async (path: string, jq: string, paginate = false): Promise<string[]> => {
        const args = ['api', ...(paginate ? ['--paginate'] : []), path, '--jq', jq]
        const { stdout } = await check(run, 'gh', args, {
            stdout: 'pipe',
            stderr: 'inherit',
            env: { ...process.env, GH_TOKEN: token },
        })
        return stdout.split('\n').filter((line) => line !== '')
    }
    return {
        commits: (base, head) =>
            gh(
                `repos/${repo}/compare/${base}...${head}?per_page=100`,
                '.commits[].sha',
                true,
            ),
        async pulls(sha): Promise<Pull[]> {
            const lines = await gh(
                `repos/${repo}/commits/${sha}/pulls`,
                '.[] | select(.merged_at != null) | {number, title, author: .user.login}',
            )
            return lines.map((line) => JSON.parse(line) as Pull)
        },
    }
}

export interface ChangelogRange {
    /** `owner/name`. */
    repo: string
    serverUrl: string
    /** The release the changelog starts at; undefined for the first. */
    previous: string | undefined
    /** The new release's tag, and the commit it is made on. */
    tag: string
    head: string
}

/**
 * The release notes: each pull request merged between the previous release and this
 * one, in the order they landed, and a link to the full comparison.
 */
export async function changelog(
    source: ChangeSource,
    range: ChangelogRange,
): Promise<string> {
    const { repo, serverUrl, previous, tag, head } = range
    if (previous === undefined) return `The first release, at ${head}.\n`
    const pulls = new Map<number, Pull>()
    let unmerged = 0
    for (const sha of await source.commits(previous, head)) {
        const found = await source.pulls(sha)
        if (found.length === 0) unmerged++
        for (const pull of found)
            if (!pulls.has(pull.number)) pulls.set(pull.number, pull)
    }
    const lines = ["## What's Changed", '']
    if (pulls.size === 0) lines.push('No pull requests were merged.')
    for (const { number, title, author } of pulls.values()) {
        lines.push(`- ${title} by @${author} in ${serverUrl}/${repo}/pull/${number}`)
    }
    if (unmerged > 0) {
        lines.push(
            '',
            `${unmerged} commit${unmerged === 1 ? '' : 's'} came without a pull request.`,
        )
    }
    lines.push(
        '',
        `**Full Changelog**: ${serverUrl}/${repo}/compare/${previous}...${tag}`,
        '',
    )
    return lines.join('\n')
}
