import { describe, expect, it } from 'vitest'
import { errorText, PackageError } from '../src/errors.js'

describe('PackageError', () => {
    it('is an Error with its own name', () => {
        const e = new PackageError('fix this')
        expect(e).toBeInstanceOf(Error)
        expect(e.name).toBe('PackageError')
    })
})

describe('errorText', () => {
    it('leads with an HTTP status', () => {
        expect(errorText(Object.assign(new Error('Not Found'), { status: 404 }))).toBe(
            'HTTP 404 Not Found',
        )
    })

    it('falls back to the name and cause for an empty message', () => {
        const e = new Error('', { cause: new Error('socket hang up') })
        expect(errorText(e)).toBe('Error caused by socket hang up')
    })

    it('stringifies a non-error', () => {
        expect(errorText('boom')).toBe('boom')
    })
})
