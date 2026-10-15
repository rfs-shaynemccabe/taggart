import js from '@eslint/js'
import tseslint from 'typescript-eslint'

export default tseslint.config(
    { ignores: ['dist/', 'coverage/', 'node_modules/'] },
    js.configs.recommended,
    ...tseslint.configs.recommendedTypeChecked,
    {
        files: ['src/**/*.ts', '__tests__/**/*.ts'],
        languageOptions: {
            parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
        },
        rules: {
            '@typescript-eslint/explicit-function-return-type': 'error',
        },
    },
    {
        // Test helpers return inferred stub shapes; naming them adds noise, not safety.
        files: ['__tests__/**/*.ts'],
        rules: { '@typescript-eslint/explicit-function-return-type': 'off' },
    },
    {
        // Build and config scripts sit outside the tsconfig project.
        files: ['**/*.mjs'],
        extends: [tseslint.configs.disableTypeChecked],
        languageOptions: { globals: {} },
    },
)
