import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { readdir, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { pipeline } from 'node:stream/promises'
import { PackageError } from './errors.js'

export interface Checksum {
    name: string
    hex: string
}

/** A `sha256sum` line: `<hex>  <name>`. */
export function checksumLine(name: string, hex: string): string {
    return `${hex}  ${name}\n`
}

/** The entries of a `sha256sum` file, written in text or binary mode. */
export function parseChecksums(text: string): Checksum[] {
    return text
        .split('\n')
        .filter((line) => line.trim() !== '')
        .map((line) => {
            const m = /^([0-9a-f]{64}) [ *](.+)$/.exec(line)
            if (!m?.[1] || !m[2]) throw new PackageError(`not a sha256sum line: ${line}`)
            return { hex: m[1], name: m[2] }
        })
}

export async function sha256(path: string): Promise<string> {
    const hash = createHash('sha256')
    await pipeline(createReadStream(path), hash)
    return hash.digest('hex')
}

/**
 * Checks every entry of every `*.sha256` file in `dir` against the file it names,
 * which has to be in `dir` too. Returns the names it checked.
 */
export async function verifyDir(dir: string): Promise<string[]> {
    const lists = (await readdir(dir)).filter((f) => f.endsWith('.sha256')).sort()
    if (lists.length === 0) throw new PackageError(`no .sha256 files in ${dir}`)
    const checked: string[] = []
    for (const list of lists) {
        for (const { name, hex } of parseChecksums(
            await readFile(join(dir, list), 'utf8'),
        )) {
            const got = await sha256(join(dir, name))
            if (got !== hex) {
                throw new PackageError(
                    `${name}: sha256 is ${got}, but ${list} says ${hex}`,
                )
            }
            checked.push(name)
        }
    }
    return checked
}
