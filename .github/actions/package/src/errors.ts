/**
 * A failure the caller can act on: a missing input, an unbuilt checkout, a package
 * that would not boot. Reported with `core.setFailed` and no stack, because the
 * message says what to do.
 */
export class PackageError extends Error {
    constructor(message: string) {
        super(message)
        this.name = 'PackageError'
    }
}

/**
 * A log line's worth of an error. An API error carries its HTTP status, and an error
 * with no message falls back to its name and cause, so a warning never ends in nothing.
 */
export function errorText(error: unknown): string {
    if (!(error instanceof Error)) return String(error)
    const status = (error as { status?: unknown }).status
    const parts = [
        typeof status === 'number' ? `HTTP ${status}` : '',
        error.message.trim(),
    ].filter((part) => part !== '')
    if (!error.message.trim()) {
        parts.push(error.name)
        if (error.cause !== undefined) parts.push(`caused by ${errorText(error.cause)}`)
    }
    return parts.join(' ')
}
