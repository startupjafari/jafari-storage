// The message-catalogue machinery: types that make every catalogue match
// the English one key for key, interpolation of `{name}` placeholders and
// plural selection with Intl.PluralRules. No framework, no runtime lookups
// that can miss: a key that does not exist is a type error.

export const LOCALES = ['en', 'ru', 'kk'] as const;
export type Locale = (typeof LOCALES)[number];

/**
 * Plural forms of one message, by CLDR category. `other` is always there;
 * Russian also needs `one`, `few` and `many` (a test checks every catalogue
 * against Intl.PluralRules). Kazakh nouns do not change after numerals, so
 * its entries usually carry `other` only.
 */
export interface PluralForms {
  zero?: string;
  one?: string;
  two?: string;
  few?: string;
  many?: string;
  other: string;
}

/** The shape every catalogue must have: the English one with plain strings. */
export type Catalog<T> = {
  readonly [K in keyof T]: T[K] extends string ? string : T[K] extends { other: string } ? PluralForms : Catalog<T[K]>;
};

type Join<K extends string, P extends string> = `${K}.${P}`;

/** Every message key as a dotted path: "buckets.title", "common.objects". */
export type MessageKey<T> = {
  [K in keyof T & string]: T[K] extends string
    ? K
    : T[K] extends { other: string }
      ? K
      : Join<K, MessageKey<T[K]>>;
}[keyof T & string];

/** The value at a dotted path. */
export type At<T, P extends string> = P extends `${infer H}.${infer R}`
  ? H extends keyof T
    ? At<T[H], R>
    : never
  : P extends keyof T
    ? T[P]
    : never;

/** Placeholder names in a template: "{a} of {b}" → "a" | "b". */
type Names<S> = S extends `${string}{${infer N}}${infer R}` ? N | Names<R> : never;

export type ParamValue = string | number;

/** The parameters a message needs; plurals always need `count`. */
export type ParamsOf<V> = V extends string
  ? { [N in Names<V>]: ParamValue }
  : V extends { other: string }
    ? { [N in Exclude<Names<V[keyof V]>, 'count'>]: ParamValue } & { count: number }
    : never;

/** `t(key)` for messages without placeholders, `t(key, params)` otherwise. */
export type ArgsOf<V> = keyof ParamsOf<V> extends never ? [params?: undefined] : [params: ParamsOf<V>];

export function isPlural(value: unknown): value is PluralForms {
  return typeof value === 'object' && value !== null && typeof (value as PluralForms).other === 'string';
}

const pluralRules = new Map<Locale, Intl.PluralRules>();
const numberFormats = new Map<Locale, Intl.NumberFormat>();
const intlData = new Map<Locale, boolean>();

/**
 * Whether this browser's Intl has CLDR data for the language. Some builds
 * (Chromium's headless shell, for one) carry no Kazakh data and answer in
 * the root locale ("-1 min", "1,234.5"); the console then formats Kazakh
 * itself (see `formatLocale` and the `time` messages).
 */
export function hasIntlData(locale: Locale): boolean {
  if (locale === 'en') return true;
  let known = intlData.get(locale);
  if (known === undefined) {
    try {
      known = /[\u0400-\u04ff]/.test(new Intl.RelativeTimeFormat(locale).format(-1, 'day'));
    } catch {
      known = false;
    }
    intlData.set(locale, known);
  }
  return known;
}

/** Tests only: pretend the browser has (or lacks) a language's Intl data; `undefined` re-detects. */
export function overrideIntlData(locale: Locale, available: boolean | undefined): void {
  if (available === undefined) intlData.delete(locale);
  else intlData.set(locale, available);
  numberFormats.clear();
  for (const listener of formatResets) listener();
}

const formatResets = new Set<() => void>();

/** Lets formatters drop their caches when `overrideIntlData` changes the answer. */
export function onFormatReset(listener: () => void): void {
  formatResets.add(listener);
}

/**
 * The locale to format numbers and dates with: the language itself, or —
 * when the browser lacks its data — one with the same conventions. Kazakh
 * writes numbers like Russian: spaces between groups, a decimal comma.
 */
export function formatLocale(locale: Locale): string {
  if (hasIntlData(locale)) return locale;
  return locale === 'kk' ? 'ru' : 'en';
}

export function pluralRule(locale: Locale): Intl.PluralRules {
  let rule = pluralRules.get(locale);
  if (!rule) {
    rule = new Intl.PluralRules(locale);
    pluralRules.set(locale, rule);
  }
  return rule;
}

export function numberFormat(locale: Locale): Intl.NumberFormat {
  let format = numberFormats.get(locale);
  if (!format) {
    format = new Intl.NumberFormat(formatLocale(locale));
    numberFormats.set(locale, format);
  }
  return format;
}

/** The form for `count`: the locale's category, falling back to `other`. */
export function selectPlural(locale: Locale, forms: PluralForms, count: number): string {
  const category = pluralRule(locale).select(count) as keyof PluralForms;
  return forms[category] ?? forms.other;
}

/** Fill `{name}` placeholders; numbers are formatted for the locale. */
export function interpolate(locale: Locale, template: string, params?: Record<string, ParamValue>): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) => {
    const value = params[name];
    if (value === undefined) return match;
    return typeof value === 'number' ? numberFormat(locale).format(value) : value;
  });
}

/** Look a dotted key up in a catalogue (the types guarantee it exists). */
export function lookup(catalog: unknown, key: string): string | PluralForms {
  let node: unknown = catalog;
  for (const part of key.split('.')) node = (node as Record<string, unknown>)[part];
  return node as string | PluralForms;
}

/** Resolve a message: pick the plural form, then interpolate. */
export function resolveMessage(
  locale: Locale,
  catalog: unknown,
  key: string,
  params?: Record<string, ParamValue>,
): string {
  const value = lookup(catalog, key);
  if (typeof value === 'string') return interpolate(locale, value, params);
  if (isPlural(value)) {
    const count = typeof params?.count === 'number' ? params.count : 0;
    return interpolate(locale, selectPlural(locale, value, count), params);
  }
  // Unreachable with a well-typed key; show the key rather than crash.
  return key;
}
