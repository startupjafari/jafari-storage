// The console's language: English, Russian or Kazakh. Picked in the sidebar
// (or on the sign-in page) and kept in localStorage; until then it follows
// the browser. The current language is `<html lang>` and names the document.

import { useSyncExternalStore, type ReactNode } from 'react';
import { LOCALES, resolveMessage, selectPlural, lookup, isPlural, type ArgsOf, type At, type Locale, type MessageKey, type ParamValue } from './core';
import { formatRich, type RichValues } from './rich';
import { en, type Messages } from './en';
import { ru } from './ru';
import { kk } from './kk';

export { LOCALES, type Locale } from './core';
export type { Messages } from './en';

export const CATALOGS: Record<Locale, Messages> = { en, ru, kk };

export type Key = MessageKey<typeof en>;
export type TFunction = <K extends Key>(key: K, ...args: ArgsOf<At<typeof en, K>>) => string;
export type RichFunction = (key: Key, values?: RichValues) => ReactNode;
export type EnumGroup = keyof Messages['enums'];

/** How each language presents itself in the switch. */
export const LOCALE_INFO: Record<Locale, { short: string; name: string }> = {
  en: { short: 'EN', name: 'English' },
  ru: { short: 'RU', name: 'Русский' },
  kk: { short: 'ҚАЗ', name: 'Қазақша' },
};

const KEY = 'jafari.console.locale';

function isLocale(value: unknown): value is Locale {
  return typeof value === 'string' && (LOCALES as readonly string[]).includes(value);
}

/** The first browser language we speak: ru* → ru, kk* / kz* → kk, en* → en; otherwise English. */
export function detectLocale(languages: readonly string[]): Locale {
  for (const raw of languages) {
    const tag = raw.toLowerCase();
    if (tag.startsWith('ru')) return 'ru';
    if (tag.startsWith('kk') || tag.startsWith('kz')) return 'kk';
    if (tag.startsWith('en')) return 'en';
  }
  return 'en';
}

function browserLanguages(): readonly string[] {
  if (typeof navigator === 'undefined') return [];
  if (navigator.languages?.length) return navigator.languages;
  return navigator.language ? [navigator.language] : [];
}

/** The saved choice, else the browser's language. */
export function loadLocale(): Locale {
  try {
    const saved = window.localStorage.getItem(KEY);
    if (isLocale(saved)) return saved;
  } catch {
    // ignore
  }
  return detectLocale(browserLanguages());
}

let current: Locale = 'en';
const listeners = new Set<() => void>();

export function currentLocale(): Locale {
  return current;
}

function paint(): void {
  if (typeof document === 'undefined') return;
  document.documentElement.lang = current;
  document.title = CATALOGS[current].app.documentTitle;
}

/**
 * Switch the language. `remember` keeps the choice in localStorage (a pick
 * in the UI); without it the console keeps following the browser.
 */
export function setLocale(locale: Locale, remember = true): void {
  current = locale;
  paint();
  if (remember) {
    try {
      window.localStorage.setItem(KEY, locale);
    } catch {
      // ignore
    }
  }
  for (const l of listeners) l();
}

/** Apply the saved or detected language at start-up. */
export function initLocale(): Locale {
  setLocale(loadLocale(), false);
  return current;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export interface I18n {
  locale: Locale;
  /** A plain-text message; `{placeholders}` filled, plurals chosen by `count`. */
  t: TFunction;
  /** A message with markup (`<b>`, `<code>`, `<link>`…) or React nodes as values. */
  rich: RichFunction;
  /** The label of an API value (a state, a role…), or the value itself if unknown. */
  e: (group: EnumGroup, value: string) => string;
  setLocale: (locale: Locale) => void;
}

function make(locale: Locale): I18n {
  const catalog = CATALOGS[locale];
  const t = ((key: string, params?: Record<string, ParamValue>) => resolveMessage(locale, catalog, key, params)) as TFunction;
  const rich: RichFunction = (key, values) => {
    const value = lookup(catalog, key);
    const count = typeof values?.count === 'number' ? values.count : 0;
    const template = isPlural(value) ? selectPlural(locale, value, count) : value;
    return formatRich(locale, template, values);
  };
  const e = (group: EnumGroup, value: string) => {
    const labels = catalog.enums[group] as Record<string, string>;
    return Object.prototype.hasOwnProperty.call(labels, value) ? (labels[value] as string) : value;
  };
  return { locale, t, rich, e, setLocale };
}

const cache = new Map<Locale, I18n>();

/** Messages of a given language (stable per language). */
export function i18nFor(locale: Locale): I18n {
  let value = cache.get(locale);
  if (!value) {
    value = make(locale);
    cache.set(locale, value);
  }
  return value;
}

/** The current language's messages; re-renders the component when it changes. */
export function useI18n(): I18n {
  const locale = useSyncExternalStore(subscribe, currentLocale, currentLocale);
  return i18nFor(locale);
}

/** `t` of the current language, for code outside components (validation, toasts). */
export const translate: TFunction = ((key: string, params?: Record<string, ParamValue>) =>
  resolveMessage(current, CATALOGS[current], key, params)) as TFunction;
