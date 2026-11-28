// Human-readable sizes, counts, durations and times, formatted for the
// console's language with Intl (the current one unless a locale is given).

import { CATALOGS, currentLocale, type Locale } from 'shared/i18n'
import {
  formatLocale,
  hasIntlData,
  interpolate,
  numberFormat,
  onFormatReset,
  resolveMessage,
} from 'shared/i18n/core'

const UNIT_KEYS = ['b', 'kib', 'mib', 'gib', 'tib', 'pib', 'eib'] as const

function unitLabel(locale: Locale, unit: number): string {
  return CATALOGS[locale].units[UNIT_KEYS[unit] ?? 'b']
}

const cachedFormats = new Map<string, Intl.NumberFormat>()
onFormatReset(() => cachedFormats.clear())

function decimals(locale: Locale, digits: number): Intl.NumberFormat {
  const key = `${locale}:${digits}`
  let format = cachedFormats.get(key)
  if (!format) {
    format = new Intl.NumberFormat(formatLocale(locale), {
      maximumFractionDigits: digits,
      useGrouping: false,
    })
    cachedFormats.set(key, format)
  }
  return format
}

/** Binary units: 1536 → "1.5 KiB" (en), "1,5 КиБ" (ru). */
export function formatBytes(
  bytes: number | null | undefined,
  locale: Locale = currentLocale(),
): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) return '—'
  const negative = bytes < 0
  let value = Math.abs(bytes)
  let unit = 0
  while (value >= 1024 && unit < UNIT_KEYS.length - 1) {
    value /= 1024
    unit += 1
  }
  const digits = unit === 0 || value >= 100 ? 0 : value >= 10 ? 1 : 2
  const text = decimals(locale, digits).format(unit === 0 ? Math.round(value) : value)
  return `${negative ? '-' : ''}${text} ${unitLabel(locale, unit)}`
}

/** 1234567 → "1,234,567" (en), "1 234 567" (ru, kk). */
export function formatNumber(
  value: number | null | undefined,
  locale: Locale = currentLocale(),
): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—'
  return numberFormat(locale).format(value)
}

/** 0.4567 → "45.7%" (en), "45,7 %" (ru), "45,7%" (kk). */
export function formatPercent(
  fraction: number | null | undefined,
  digits = 1,
  locale: Locale = currentLocale(),
): string {
  if (fraction === null || fraction === undefined || !Number.isFinite(fraction)) return '—'
  const n = new Intl.NumberFormat(formatLocale(locale), { maximumFractionDigits: digits }).format(
    fraction * 100,
  )
  return interpolate(locale, CATALOGS[locale].units.percent, { n })
}

/** Hit rate of a cache tier, or null before any request. */
export function hitRate(hits: number, misses: number): number | null {
  const total = hits + misses
  return total === 0 ? null : hits / total
}

/** 93784 → "1d 2h" (en), "1 д 2 ч" (ru); 125 → "2m 5s". */
export function formatDuration(
  totalSeconds: number | null | undefined,
  locale: Locale = currentLocale(),
): string {
  if (totalSeconds === null || totalSeconds === undefined || !Number.isFinite(totalSeconds))
    return '—'
  const u = CATALOGS[locale].units
  const part = (template: string, n: number) => interpolate(locale, template, { n: String(n) })
  let s = Math.max(0, Math.floor(totalSeconds))
  const d = Math.floor(s / 86400)
  s -= d * 86400
  const h = Math.floor(s / 3600)
  s -= h * 3600
  const m = Math.floor(s / 60)
  s -= m * 60
  const pair = (a: string, b: string | null) => (b ? `${a} ${b}` : a)
  if (d > 0) return pair(part(u.days, d), h > 0 ? part(u.hours, h) : null)
  if (h > 0) return pair(part(u.hours, h), m > 0 ? part(u.minutes, m) : null)
  if (m > 0) return pair(part(u.minutes, m), s > 0 ? part(u.seconds, s) : null)
  return part(u.seconds, s)
}

const relativeFormats = new Map<Locale, Intl.RelativeTimeFormat>()
onFormatReset(() => relativeFormats.clear())

function relativeFormat(locale: Locale): Intl.RelativeTimeFormat {
  let format = relativeFormats.get(locale)
  if (!format) {
    format = new Intl.RelativeTimeFormat(locale, { numeric: 'auto' })
    relativeFormats.set(locale, format)
  }
  return format
}

const STEPS: [Intl.RelativeTimeFormatUnit, number][] = [
  ['year', 365 * 24 * 3600],
  ['month', 30 * 24 * 3600],
  ['week', 7 * 24 * 3600],
  ['day', 24 * 3600],
  ['hour', 3600],
  ['minute', 60],
  ['second', 1],
]

/** "3 minutes ago" / «3 минуты назад» / «3 минут бұрын», "in 2 hours", "just now". */
export function formatRelative(
  iso: string | null | undefined,
  now: Date = new Date(),
  locale: Locale = currentLocale(),
): string {
  if (!iso) return '—'
  const then = new Date(iso)
  if (Number.isNaN(then.getTime())) return '—'
  const diff = (then.getTime() - now.getTime()) / 1000
  const abs = Math.abs(diff)
  if (abs < 5) return CATALOGS[locale].units.justNow
  const [unit, seconds] = STEPS.find(([u, secs]) => abs >= secs || u === 'second') ?? ['second', 1]
  const value = Math.round(diff / seconds)
  if (hasIntlData(locale)) return relativeFormat(locale).format(value, unit)
  // No Intl data for the language: the catalogue's own forms.
  const time = CATALOGS[locale].time
  if (unit === 'day' && value === -1) return time.yesterday
  if (unit === 'day' && value === 1) return time.tomorrow
  const key = `time.${value < 0 ? 'past' : 'future'}.${unit as RelativeUnit}`
  return resolveMessage(locale, CATALOGS[locale], key, { count: Math.abs(value) })
}

type RelativeUnit = 'year' | 'month' | 'week' | 'day' | 'hour' | 'minute' | 'second'

/** Absolute local time for tooltips: "Nov 27, 2026, 14:03:05" in the language's own style. */
export function formatDateTime(
  iso: string | null | undefined,
  locale: Locale = currentLocale(),
): string {
  if (!iso) return '—'
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return '—'
  const time = { hour: '2-digit', minute: '2-digit', second: '2-digit' } as const
  if (!hasIntlData(locale)) {
    // Without month names for the language: "27.11.2026, 14:03:05".
    return new Intl.DateTimeFormat(formatLocale(locale), {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      ...time,
    }).format(d)
  }
  return new Intl.DateTimeFormat(locale, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    ...time,
  }).format(d)
}

/**
 * Exact size for form inputs: the largest unit that divides the value
 * evenly ("800 GiB", «800 ГиБ»), else plain bytes. Never rounds, so saving
 * an unchanged form keeps the value.
 */
export function exactBytes(bytes: number, locale: Locale = currentLocale()): string {
  for (let unit = UNIT_KEYS.length - 1; unit > 0; unit -= 1) {
    const size = 1024 ** unit
    if (bytes >= size && bytes % size === 0 && bytes / size < 100_000)
      return `${bytes / size} ${unitLabel(locale, unit)}`
  }
  return String(bytes)
}

const PREFIX: Record<string, number> = {
  '': 0,
  k: 1,
  m: 2,
  g: 3,
  t: 4,
  p: 5,
  к: 1,
  м: 2,
  г: 3,
  т: 4,
  п: 5,
}

/**
 * Parse "10 GiB", "512MB", "1.5 t", «1,5 ГиБ», "1024" into bytes; null when
 * invalid. Latin and Cyrillic unit letters and a decimal comma are accepted.
 */
export function parseBytes(input: string): number | null {
  const m = /^\s*(\d+(?:[.,]\d+)?)\s*([kmgtpкмгтп]?)([iи]?[bб]?)\s*$/i.exec(input)
  if (!m) return null
  const value = Number((m[1] ?? '').replace(',', '.'))
  const power = PREFIX[(m[2] ?? '').toLowerCase()]
  if (power === undefined) return null
  // Both KB and KiB are taken as binary units, like the rest of the console.
  return Math.round(value * 1024 ** power)
}

/** Shorten long identifiers in the middle: "bk1234…cdef". */
export function shortId(id: string, keep = 6): string {
  return id.length <= keep * 2 + 1 ? id : `${id.slice(0, keep)}…${id.slice(-keep)}`
}
