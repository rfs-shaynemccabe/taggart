import { build } from 'esbuild'

const banner = [
    '// Built from src/. Do not edit by hand; run `npm run build`.',
    // esbuild's ESM output cannot dynamically require CommonJS, and Octokit's
    // transport reaches for node builtins that way.
    "import { createRequire as __createRequire } from 'node:module'",
    'const require = __createRequire(import.meta.url)',
].join('\n')

await build({
    entryPoints: ['src/main.ts'],
    outfile: 'dist/index.js',
    bundle: true,
    platform: 'node',
    target: 'node24',
    format: 'esm',
    banner: { js: banner },
})
