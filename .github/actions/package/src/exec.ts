import { spawn } from 'node:child_process'

export interface RunOptions {
    stdout: 'pipe' | 'inherit' | 'ignore'
    stderr: 'pipe' | 'inherit' | 'ignore'
    cwd?: string
    env?: Record<string, string | undefined>
}

export interface RunResult {
    code: number
    /** What the command printed, when that stream was piped. */
    stdout: string
    stderr: string
}

/** Runs a command and gives back its exit code and whatever output was piped. */
export type Runner = (
    command: string,
    args: string[],
    options: RunOptions,
) => Promise<RunResult>

export const spawnRunner: Runner = (command, args, options) =>
    new Promise((resolve, reject) => {
        const child = spawn(command, args, {
            stdio: ['ignore', options.stdout, options.stderr],
            ...(options.cwd === undefined ? {} : { cwd: options.cwd }),
            ...(options.env === undefined ? {} : { env: options.env }),
        })
        let stdout = ''
        let stderr = ''
        child.stdout?.setEncoding('utf8').on('data', (chunk: string) => (stdout += chunk))
        child.stderr?.setEncoding('utf8').on('data', (chunk: string) => (stderr += chunk))
        child.on('error', reject)
        child.on('close', (code, signal) => {
            if (code === null)
                reject(new Error(`${command} was killed by ${signal ?? 'a signal'}`))
            else resolve({ code, stdout, stderr })
        })
    })

/** Runs a command and throws unless it exits 0. */
export async function check(
    run: Runner,
    command: string,
    args: string[],
    options: RunOptions,
): Promise<RunResult> {
    const result = await run(command, args, options)
    if (result.code !== 0) {
        throw new Error(`${command} ${args.join(' ')} exited with ${result.code}`)
    }
    return result
}

/** Where progress goes: `@actions/core` in the action, a stub in tests. */
export interface Logger {
    info(message: string): void
    warning(message: string): void
}
