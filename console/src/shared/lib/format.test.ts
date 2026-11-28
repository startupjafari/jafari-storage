import { afterEach, describe, expect, it } from 'vitest';
import { overrideIntlData } from 'shared/i18n/core';
import {
  exactBytes,
  formatBytes,
  formatDuration,
  formatNumber,
  formatPercent,
  formatDateTime,
  formatRelative,
  hitRate,
  parseBytes,
  shortId,
} from './format';

// Normalise the no-break spaces Intl uses between groups and units.
const plain = (text: string) => text.replace(/[\u00a0\u202f]/g, ' ');

describe('formatBytes', () => {
  it.each([
    [0, '0 B'],
    [1, '1 B'],
    [1023, '1023 B'],
    [1024, '1 KiB'],
    [1536, '1.5 KiB'],
    [10 * 1024 + 512, '10.5 KiB'],
    [150 * 1024 * 1024, '150 MiB'],
    [5 * 1024 ** 3, '5 GiB'],
    [1.25 * 1024 ** 4, '1.25 TiB'],
    [-2048, '-2 KiB'],
  ])('%d → %s', (input, expected) => {
    expect(formatBytes(input)).toBe(expected);
  });

  it('renders missing values as a dash', () => {
    expect(formatBytes(null)).toBe('—');
    expect(formatBytes(undefined)).toBe('—');
    expect(formatBytes(Number.NaN)).toBe('—');
  });
});

describe('parseBytes', () => {
  it.each([
    ['1024', 1024],
    ['10 GiB', 10 * 1024 ** 3],
    ['512MB', 512 * 1024 ** 2],
    ['1.5 t', Math.round(1.5 * 1024 ** 4)],
    ['2k', 2048],
  ])('%s → %d', (input, expected) => {
    expect(parseBytes(input)).toBe(expected);
  });

  it('rejects garbage', () => {
    expect(parseBytes('')).toBeNull();
    expect(parseBytes('ten gigs')).toBeNull();
    expect(parseBytes('5 XB')).toBeNull();
    expect(parseBytes('-5')).toBeNull();
  });

  it('prefills forms with exact sizes that parse back unchanged', () => {
    expect(exactBytes(800 * 1024 ** 3)).toBe('800 GiB');
    expect(exactBytes(1536)).toBe('1536');
    expect(exactBytes(8e11)).toBe('800000000000');
    for (const n of [1, 1024, 1536, 8e11, 5 * 1024 ** 4]) expect(parseBytes(exactBytes(n))).toBe(n);
  });

  it('round-trips formatted sizes', () => {
    expect(parseBytes(formatBytes(100 * 1024 ** 3))).toBe(100 * 1024 ** 3);
  });
});

describe('formatRelative', () => {
  const now = new Date('2026-11-27T12:00:00Z');
  it.each([
    ['2026-11-27T12:00:02Z', 'just now'],
    ['2026-11-27T11:59:30Z', '30 seconds ago'],
    ['2026-11-27T11:57:00Z', '3 minutes ago'],
    ['2026-11-27T10:00:00Z', '2 hours ago'],
    ['2026-11-26T12:00:00Z', 'yesterday'],
    ['2026-11-20T12:00:00Z', 'last week'],
    ['2026-11-27T14:00:00Z', 'in 2 hours'],
  ])('%s → %s', (iso, expected) => {
    expect(formatRelative(iso, now)).toBe(expected);
  });

  it('handles missing and invalid input', () => {
    expect(formatRelative(null, now)).toBe('—');
    expect(formatRelative('not a date', now)).toBe('—');
  });
});

describe('formatDuration', () => {
  it.each([
    [0, '0s'],
    [59, '59s'],
    [125, '2m 5s'],
    [3600, '1h'],
    [3 * 3600 + 120, '3h 2m'],
    [86400 + 2 * 3600, '1d 2h'],
    [5 * 86400, '5d'],
  ])('%d → %s', (input, expected) => {
    expect(formatDuration(input)).toBe(expected);
  });
});

describe('numbers', () => {
  it('formats counts, percentages and hit rates', () => {
    expect(formatNumber(1234567)).toBe('1,234,567');
    expect(formatNumber(null)).toBe('—');
    expect(formatPercent(0.4567)).toBe('45.7%');
    expect(formatPercent(1)).toBe('100%');
    expect(formatPercent(null)).toBe('—');
    expect(hitRate(0, 0)).toBeNull();
    expect(hitRate(3, 1)).toBe(0.75);
  });

  it('shortens long ids in the middle', () => {
    expect(shortId('bk0123456789abcdef')).toBe('bk0123…abcdef');
    expect(shortId('short')).toBe('short');
  });
});

describe('formatting per language', () => {
  it('formats sizes with the language’s decimal mark and unit labels', () => {
    expect(formatBytes(1536, 'en')).toBe('1.5 KiB');
    expect(formatBytes(1536, 'ru')).toBe('1,5 КиБ');
    expect(formatBytes(1536, 'kk')).toBe('1,5 КиБ');
    expect(formatBytes(1023, 'ru')).toBe('1023 Б');
    expect(formatBytes(1.25 * 1024 ** 4, 'kk')).toBe('1,25 ТиБ');
  });

  it('formats numbers and percentages', () => {
    expect(plain(formatNumber(1234567, 'ru'))).toBe('1 234 567');
    expect(plain(formatNumber(1234567, 'kk'))).toBe('1 234 567');
    expect(plain(formatPercent(0.4567, 1, 'ru'))).toBe('45,7 %');
    expect(formatPercent(0.4567, 1, 'kk')).toBe('45,7%');
  });

  it('says how long ago in each language', () => {
    const now = new Date('2026-11-27T12:00:00Z');
    expect(formatRelative('2026-11-27T11:55:00Z', now, 'en')).toBe('5 minutes ago');
    expect(formatRelative('2026-11-27T11:55:00Z', now, 'ru')).toBe('5 минут назад');
    expect(formatRelative('2026-11-27T11:59:00Z', now, 'ru')).toBe('1 минуту назад');
    expect(formatRelative('2026-11-27T11:57:00Z', now, 'ru')).toBe('3 минуты назад');
    expect(formatRelative('2026-11-27T11:55:00Z', now, 'kk')).toBe('5 минут бұрын');
    expect(formatRelative('2026-11-27T12:00:01Z', now, 'ru')).toBe('только что');
    expect(formatRelative('2026-11-27T12:00:01Z', now, 'kk')).toBe('жаңа ғана');
    expect(formatRelative('2026-11-26T12:00:00Z', now, 'kk')).toBe('кеше');
  });

  it('formats durations and dates', () => {
    expect(plain(formatDuration(86400 + 2 * 3600, 'ru'))).toBe('1 д 2 ч');
    expect(plain(formatDuration(125, 'kk'))).toBe('2 мин 5 с');
    const iso = '2026-11-27T12:00:00Z';
    expect(formatDateTime(iso, 'ru')).toMatch(/нояб/);
    expect(formatDateTime(iso, 'kk')).toMatch(/2026/);
    expect(formatDateTime(iso, 'en')).toMatch(/Nov/);
  });

  it('parses sizes typed with Cyrillic units or a decimal comma, and round-trips them', () => {
    expect(parseBytes('100 ГиБ')).toBe(100 * 1024 ** 3);
    expect(parseBytes('1,5 МиБ')).toBe(1.5 * 1024 ** 2);
    expect(parseBytes('512 МБ')).toBe(512 * 1024 ** 2);
    expect(parseBytes('2 тиб')).toBe(2 * 1024 ** 4);
    for (const locale of ['en', 'ru', 'kk'] as const) {
      expect(exactBytes(800 * 1024 ** 3, locale)).toMatch(/^800 /);
      for (const n of [1024, 8e11, 5 * 1024 ** 4]) expect(parseBytes(exactBytes(n, locale))).toBe(n);
      expect(parseBytes(formatBytes(1.5 * 1024 ** 2, locale))).toBe(1.5 * 1024 ** 2);
    }
  });
});

describe('formatting without the browser’s Intl data for Kazakh', () => {
  // Some Chromium builds ship no Kazakh CLDR data; the console then formats
  // numbers like Russian (same conventions) and relative times from its catalogue.
  afterEach(() => overrideIntlData('kk', undefined));

  it('keeps Kazakh numbers, percentages and dates readable', () => {
    overrideIntlData('kk', false);
    expect(plain(formatNumber(1234567.5, 'kk'))).toBe('1 234 567,5');
    expect(formatBytes(1536, 'kk')).toBe('1,5 КиБ');
    expect(formatPercent(0.4567, 1, 'kk')).toBe('45,7%');
    expect(formatDateTime('2026-11-27T12:00:00', 'kk')).toBe('27.11.2026, 12:00:00');
  });

  it('says how long ago from the catalogue', () => {
    overrideIntlData('kk', false);
    const now = new Date('2026-11-27T12:00:00Z');
    expect(formatRelative('2026-11-27T11:55:00Z', now, 'kk')).toBe('5 минут бұрын');
    expect(formatRelative('2026-11-27T11:59:00Z', now, 'kk')).toBe('1 минут бұрын');
    expect(formatRelative('2026-11-27T09:00:00Z', now, 'kk')).toBe('3 сағат бұрын');
    expect(formatRelative('2026-11-27T14:00:00Z', now, 'kk')).toBe('2 сағаттан кейін');
    expect(formatRelative('2026-11-26T12:00:00Z', now, 'kk')).toBe('кеше');
    expect(formatRelative('2026-11-20T12:00:00Z', now, 'kk')).toBe('1 апта бұрын');
  });

  it('uses the same catalogue forms for Russian when needed', () => {
    overrideIntlData('ru', false);
    try {
      const now = new Date('2026-11-27T12:00:00Z');
      expect(formatRelative('2026-11-27T11:59:00Z', now, 'ru')).toBe('1 минуту назад');
      expect(formatRelative('2026-11-27T11:57:00Z', now, 'ru')).toBe('3 минуты назад');
      expect(formatRelative('2026-11-27T11:55:00Z', now, 'ru')).toBe('5 минут назад');
      expect(formatRelative('2026-11-27T14:00:00Z', now, 'ru')).toBe('через 2 часа');
    } finally {
      overrideIntlData('ru', undefined);
    }
  });
});
