// Human-readable sizes, counts, durations and times.

const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'];

/** Binary units: 1536 → "1.5 KiB". */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) return '—';
  const negative = bytes < 0;
  let value = Math.abs(bytes);
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const digits = unit === 0 || value >= 100 ? 0 : value >= 10 ? 1 : 2;
  const text = unit === 0 ? String(Math.round(value)) : trimZeros(value.toFixed(digits));
  return `${negative ? '-' : ''}${text} ${UNITS[unit]}`;
}

function trimZeros(fixed: string): string {
  return fixed.includes('.') ? fixed.replace(/\.?0+$/, '') : fixed;
}

const numberFormat = new Intl.NumberFormat('en-US');

/** 1234567 → "1,234,567". */
export function formatNumber(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—';
  return numberFormat.format(value);
}

/** 0.4567 → "45.7%". */
export function formatPercent(fraction: number | null | undefined, digits = 1): string {
  if (fraction === null || fraction === undefined || !Number.isFinite(fraction)) return '—';
  return `${trimZeros((fraction * 100).toFixed(digits))}%`;
}

/** Hit rate of a cache tier, or null before any request. */
export function hitRate(hits: number, misses: number): number | null {
  const total = hits + misses;
  return total === 0 ? null : hits / total;
}

/** 93784 → "1d 2h"; 125 → "2m 5s". */
export function formatDuration(totalSeconds: number | null | undefined): string {
  if (totalSeconds === null || totalSeconds === undefined || !Number.isFinite(totalSeconds)) return '—';
  let s = Math.max(0, Math.floor(totalSeconds));
  const d = Math.floor(s / 86400);
  s -= d * 86400;
  const h = Math.floor(s / 3600);
  s -= h * 3600;
  const m = Math.floor(s / 60);
  s -= m * 60;
  if (d > 0) return h > 0 ? `${d}d ${h}h` : `${d}d`;
  if (h > 0) return m > 0 ? `${h}h ${m}m` : `${h}h`;
  if (m > 0) return s > 0 ? `${m}m ${s}s` : `${m}m`;
  return `${s}s`;
}

const relativeFormat = new Intl.RelativeTimeFormat('en', { numeric: 'auto' });

const STEPS: [Intl.RelativeTimeFormatUnit, number][] = [
  ['year', 365 * 24 * 3600],
  ['month', 30 * 24 * 3600],
  ['week', 7 * 24 * 3600],
  ['day', 24 * 3600],
  ['hour', 3600],
  ['minute', 60],
  ['second', 1],
];

/** "3 minutes ago", "in 2 hours", "now". */
export function formatRelative(iso: string | null | undefined, now: Date = new Date()): string {
  if (!iso) return '—';
  const then = new Date(iso);
  if (Number.isNaN(then.getTime())) return '—';
  const diff = (then.getTime() - now.getTime()) / 1000;
  const abs = Math.abs(diff);
  if (abs < 5) return 'just now';
  for (const [unit, seconds] of STEPS) {
    if (abs >= seconds || unit === 'second') {
      return relativeFormat.format(Math.round(diff / seconds), unit);
    }
  }
  return relativeFormat.format(Math.round(diff), 'second');
}

/** Absolute local time for tooltips: "2026-11-27 14:03:05". */
export function formatDateTime(iso: string | null | undefined): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '—';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(
    d.getMinutes(),
  )}:${pad(d.getSeconds())}`;
}

/**
 * Exact size for form inputs: the largest unit that divides the value
 * evenly ("800 GiB"), else plain bytes. Never rounds, so saving an
 * unchanged form keeps the value.
 */
export function exactBytes(bytes: number): string {
  for (let unit = UNITS.length - 1; unit > 0; unit -= 1) {
    const size = 1024 ** unit;
    if (bytes >= size && bytes % size === 0 && bytes / size < 100_000) return `${bytes / size} ${UNITS[unit]}`;
  }
  return String(bytes);
}

/** "1 object", "3 objects". */
export function plural(count: number, one: string, many = `${one}s`): string {
  return `${formatNumber(count)} ${count === 1 ? one : many}`;
}

/** Parse "10 GiB", "512MB", "1.5 t", "1024" into bytes; null when invalid. */
export function parseBytes(input: string): number | null {
  const m = /^\s*(\d+(?:\.\d+)?)\s*([kmgtp]?)(i?b?)\s*$/i.exec(input);
  if (!m) return null;
  const value = Number(m[1]);
  const prefix = (m[2] ?? '').toLowerCase();
  const power = ['', 'k', 'm', 'g', 't', 'p'].indexOf(prefix);
  if (power < 0) return null;
  // Both KB and KiB are taken as binary units, like the rest of the console.
  return Math.round(value * 1024 ** power);
}

/** Shorten long identifiers in the middle: "bk1234…cdef". */
export function shortId(id: string, keep = 6): string {
  return id.length <= keep * 2 + 1 ? id : `${id.slice(0, keep)}…${id.slice(-keep)}`;
}
