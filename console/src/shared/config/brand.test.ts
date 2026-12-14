import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

// The console bundles its own copy of the logo and serves another as the favicon; both must
// stay the brand source (assets/brand/logo.svg), so the three never drift apart.
const read = (path: string) => readFileSync(resolve(__dirname, path), 'utf8')

describe('brand logo', () => {
  const source = read('../../../../assets/brand/logo.svg')

  it('the console logo is the brand logo', () => {
    expect(read('../../assets/logo.svg')).toBe(source)
  })

  it('the favicon is the brand logo', () => {
    expect(read('../../../public/favicon.svg')).toBe(source)
  })
})
