/** The two-file tree the smoke check snapshots, by path in the tree. */
export const SMOKE_TREE: Record<string, string> = {
    'src/greet.ts':
        'export function greet(name: string): string {\n  return "hi " + name;\n}\n',
    'package.json': '{ "name": "smoke", "version": "0.0.0" }\n',
}

/** The module the TypeScript extractor has to record for the check to pass. */
export const SMOKE_MODULE = 'mod:app:smoke/src/greet.ts'

/**
 * A new store from the package: dialect/code, then the TypeScript and package.json
 * extractors over the tree, then the daemon stops.
 */
export function smokeScript(pkg: string, tree: string): string {
    return [
        `:install dialect/code ${pkg}/crates/taggart-testkit/fixtures/dialect-code.tg`,
        `:snapshot app:smoke ${tree}`,
        ':extract extractor:lsp app:smoke',
        ':extract extractor:lsp-json app:smoke',
        ':warnings',
        ':shutdown',
        '',
    ].join('\n')
}

export interface SmokeResult {
    ok: boolean
    claims: number
}

/** Reads the REPL's output: how many claims it committed, and whether the module is one. */
export function readSmoke(output: string): SmokeResult {
    const committed = output.split('\n').filter((line) => line.includes(' committed '))
    return {
        claims: committed.length,
        ok: committed.some((line) =>
            line.includes(` committed ${SMOKE_MODULE} IS Module`),
        ),
    }
}
