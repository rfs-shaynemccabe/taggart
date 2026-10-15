import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { afterEach } from 'vitest'
import type { RunOptions, RunResult, Runner } from '../src/exec.js'

export interface Call {
    command: string
    args: string[]
    options: RunOptions
}

type Reply =
    | Partial<RunResult>
    | ((call: Call) => Partial<RunResult> | Promise<Partial<RunResult>>)

/** Answers each command by its name, exiting 0 with no output unless told otherwise. */
export function fakeRunner(replies: Record<string, Reply> = {}) {
    const calls: Call[] = []
    const run: Runner = async (command, args, options) => {
        const call = { command, args, options }
        calls.push(call)
        const name = command.split('/').pop() ?? command
        const reply = replies[name] ?? {}
        const got = typeof reply === 'function' ? await reply(call) : reply
        return { code: got.code ?? 0, stdout: got.stdout ?? '', stderr: got.stderr ?? '' }
    }
    return { run, calls }
}

export function fakeLogger() {
    const infos: string[] = []
    const warnings: string[] = []
    return {
        log: {
            info: (m: string) => void infos.push(m),
            warning: (m: string) => void warnings.push(m),
        },
        infos,
        warnings,
    }
}

const dirs: string[] = []

afterEach(async () => {
    await Promise.all(dirs.splice(0).map((d) => rm(d, { recursive: true, force: true })))
})

/** A temporary directory with `files` written into it, removed after the test. */
export async function tempTree(files: Record<string, string> = {}): Promise<string> {
    const dir = await mkdtemp(join(tmpdir(), 'package-action-'))
    dirs.push(dir)
    for (const [path, text] of Object.entries(files)) {
        await mkdir(dirname(join(dir, path)), { recursive: true })
        await writeFile(join(dir, path), text)
    }
    return dir
}
