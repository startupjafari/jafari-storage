import { describe, expect, it } from 'vitest'
import { render } from '@testing-library/react'
import {
  CATALOGS,
  LOCALES,
  currentLocale,
  detectLocale,
  i18nFor,
  initLocale,
  loadLocale,
  setLocale,
  type Messages,
} from '.'
import { isPlural, pluralRule, selectPlural } from './core'
import { en } from './en'
import { ru } from './ru'
import { kk } from './kk'

/** Latin words Russian and Kazakh texts may contain: names, protocols, codes, examples, markup. */
const ALLOWED_LATIN = [
  'Jafari',
  'ops-alice',
  'IP',
  'Technologies',
  'Storage',
  'Smart',
  'Cache',
  'S3',
  'AWS',
  'R2',
  'MinIO',
  'KEK',
  'STS',
  'SDK',
  'rclone',
  'JTP',
  'AssumeRoleWithWebIdentity',
  'ETag',
  'JSON',
  'API',
  'CLI',
  'URL',
  'L1',
  'L2',
  'JAFARI_ADMIN__TOKEN',
  'PutBucketLifecycleConfiguration',
  'Content-Disposition',
  'Cache-Control',
  'path-style',
  'endpoint',
  'bucket',
  'key',
  'https',
  'http',
  'amazonaws',
  'com',
  's3',
  'eu-central-1',
  'kz',
  'eu',
  'r2-eu',
  'a',
  'z',
  'host-7',
  'invoices',
  'avatar',
  'invoice',
  'reports',
  'archive',
  'access-key',
  'quota',
  'put',
  'create',
  'enable',
  'disable',
  'delete',
  'node',
  'backend',
  'description',
  'accept',
  'image',
  'video',
  'expireAfterDays',
  'cacheControl',
  'noDerivatives',
  'ID',
  'Path-style',
  'b',
  'code',
  'em',
  'link',
  'OIDC',
  'subject',
  'claim',
  'sub',
  'JSAK',
  'admin',
  'ManageRoles',
  'ManageAccessKeys',
  'media-uploader',
]

/** Every leaf of a catalogue as [dotted key, value]. */
function leaves(node: unknown, prefix = ''): [string, unknown][] {
  if (typeof node === 'string' || isPlural(node)) return [[prefix, node]]
  return Object.entries(node as Record<string, unknown>).flatMap(([k, v]) =>
    leaves(v, prefix ? `${prefix}.${k}` : k),
  )
}

describe('catalogues', () => {
  it('are complete: the type rejects a missing or an unknown key', () => {
    // These lines only type-check because of the @ts-expect-error marks:
    // `npm run lint` (tsc) fails if a catalogue could drop or invent a key.
    // @ts-expect-error — `adminConsole` is missing.
    const missing: Messages = { ...ru, app: { documentTitle: 'x' } }
    // @ts-expect-error — `typo` is not a key of the English catalogue.
    const extra: Messages = { ...kk, app: { ...kk.app, typo: 'x' } }
    // @ts-expect-error — a plural needs its `other` form.
    const noOther: Messages = { ...ru, units: { ...ru.units, bytes: { one: 'x' } } }
    expect([missing, extra, noOther]).toHaveLength(3)
  })

  it('have the same keys and placeholders in every language', () => {
    const reference = new Map(leaves(en))
    for (const locale of LOCALES) {
      const entries = leaves(CATALOGS[locale])
      expect(entries.map(([k]) => k)).toEqual([...reference.keys()])
      for (const [key, value] of entries) {
        const names = (v: unknown) =>
          [
            ...new Set(
              (typeof v === 'string' ? v : Object.values(v as object).join(' ')).match(
                /\{\w+\}/g,
              ) ?? [],
            ),
          ].sort()
        expect(names(value), `${locale}: ${key}`).toEqual(names(reference.get(key)))
      }
    }
  })

  it('give every plural the forms its language needs (Intl.PluralRules)', () => {
    // Russian: one / few / many (+ other for fractions). Kazakh nouns do not
    // change after numerals, so `other` alone is enough there.
    const needs = {
      en: ['one', 'other'],
      ru: ['one', 'few', 'many', 'other'],
      kk: ['other'],
    } as const
    for (const locale of LOCALES) {
      const categories = pluralRule(locale).resolvedOptions().pluralCategories
      for (const form of needs[locale]) expect(categories).toContain(form)
      for (const [key, value] of leaves(CATALOGS[locale])) {
        if (!isPlural(value)) continue
        for (const form of needs[locale])
          expect(value[form], `${locale}: ${key}.${form}`).toBeTypeOf('string')
      }
    }
  })

  it('carry no English left in Russian and Kazakh, apart from names and codes', () => {
    // Words that may stay as they are: product names, protocols, API codes and examples.
    const allowed = new Set(ALLOWED_LATIN)
    const leftovers: string[] = []
    for (const locale of ['ru', 'kk'] as const) {
      for (const [key, value] of leaves(CATALOGS[locale])) {
        const text = typeof value === 'string' ? value : Object.values(value as object).join(' ')
        const words = text.replace(/\{\w+\}/g, '').match(/[A-Za-z][A-Za-z0-9_-]*/g) ?? []
        for (const word of words) {
          const bare = word.replace(/-+$/, '')
          if (!allowed.has(bare)) leftovers.push(`${locale}: ${key}: ${bare}`)
        }
      }
    }
    expect(leftovers).toEqual([])
  })
})

describe('plural rules', () => {
  it('pick Russian one / few / many', () => {
    const forms = ru.objects.objectCount
    const pick = (n: number) => selectPlural('ru', forms, n).replace('{count}', String(n))
    expect(pick(1)).toBe('1 объект')
    expect(pick(2)).toBe('2 объекта')
    expect(pick(4)).toBe('4 объекта')
    expect(pick(5)).toBe('5 объектов')
    expect(pick(11)).toBe('11 объектов')
    expect(pick(21)).toBe('21 объект')
    expect(pick(22)).toBe('22 объекта')
    expect(pick(25)).toBe('25 объектов')
    expect(pick(111)).toBe('111 объектов')
  })

  it('keep the Kazakh noun unchanged after any number', () => {
    const { t } = i18nFor('kk')
    expect(t('objects.objectCount', { count: 1 })).toBe('1 нысан')
    expect(t('objects.objectCount', { count: 2 })).toBe('2 нысан')
    expect(t('objects.objectCount', { count: 25 })).toBe('25 нысан')
  })

  it('format the count for the language', () => {
    expect(i18nFor('en').t('objects.objectCount', { count: 1200 })).toBe('1,200 objects')
    expect(i18nFor('ru').t('objects.objectCount', { count: 1200 }).replace(/\s/g, ' ')).toBe(
      '1 200 объектов',
    )
    expect(i18nFor('en').t('objects.objectCount', { count: 1 })).toBe('1 object')
  })
})

describe('messages', () => {
  it('fill placeholders', () => {
    expect(i18nFor('ru').t('cluster.transitions.confirmDrain', { id: 'node-1' })).toBe(
      'Разгрузить узел node-1?',
    )
    expect(i18nFor('kk').t('backends.deleteTitle', { name: 'archive-eu' })).toBe(
      'archive-eu бэкендін жою керек пе?',
    )
  })

  it('render markup as elements, never as HTML', () => {
    const { rich } = i18nFor('ru')
    const { container } = render(
      <p>
        {rich('overview.attention.quota', {
          name: '<img>',
          percent: '95%',
          code: (c) => <code>{c}</code>,
        })}
      </p>,
    )
    expect(container.querySelector('code')).toHaveTextContent('<img>')
    expect(container.querySelector('img')).toBeNull()
    expect(container).toHaveTextContent('Бакет <img> заполнен на 95% квоты')
  })

  it('label API values, and show unknown ones as they are', () => {
    expect(i18nFor('ru').e('jobState', 'failed')).toBe('ошибка')
    expect(i18nFor('kk').e('nodeState', 'draining')).toBe('босатылуда')
    expect(i18nFor('ru').e('jobState', 'brand-new')).toBe('brand-new')
  })
})

describe('language choice', () => {
  it('follows the browser: ru* → ru, kk* / kz* → kk, otherwise English', () => {
    expect(detectLocale(['ru-RU', 'en'])).toBe('ru')
    expect(detectLocale(['kk-KZ'])).toBe('kk')
    expect(detectLocale(['kz'])).toBe('kk')
    expect(detectLocale(['de-DE', 'ru'])).toBe('ru')
    expect(detectLocale(['en-US', 'ru'])).toBe('en')
    expect(detectLocale(['de-DE'])).toBe('en')
    expect(detectLocale([])).toBe('en')
  })

  it('prefers the saved choice, and sets <html lang> and the title', () => {
    window.localStorage.setItem('jafari.console.locale', 'kk')
    expect(loadLocale()).toBe('kk')
    initLocale()
    expect(currentLocale()).toBe('kk')
    expect(document.documentElement.lang).toBe('kk')
    expect(document.title).toBe('Jafari Storage консолі')
    setLocale('ru')
    expect(document.documentElement.lang).toBe('ru')
    expect(document.title).toBe('Консоль Jafari Storage')
    expect(window.localStorage.getItem('jafari.console.locale')).toBe('ru')
    window.localStorage.setItem('jafari.console.locale', 'nonsense')
    expect(loadLocale()).toBe('en')
  })
})
