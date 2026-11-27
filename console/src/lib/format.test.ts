import { describe, expect, it } from 'vitest';
import {
  exactBytes,
  formatBytes,
  formatDuration,
  formatNumber,
  formatPercent,
  formatRelative,
  hitRate,
  parseBytes,
  plural,
  shortId,
} from './format';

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

  it('pluralizes counts', () => {
    expect(plural(1, 'object')).toBe('1 object');
    expect(plural(1200, 'object')).toBe('1,200 objects');
  });

  it('shortens long ids in the middle', () => {
    expect(shortId('bk0123456789abcdef')).toBe('bk0123…abcdef');
    expect(shortId('short')).toBe('short');
  });
});
