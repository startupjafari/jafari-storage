import { Monitor, Moon, Sun, type LucideIcon } from 'lucide-react'
import type { Key, Locale } from 'shared/i18n'
import type { ThemeChoice } from 'shared/lib/theme'

// The language and theme choices, offered in the account menu, in the account settings and
// on the sign-in page — one list, one order (StudentHub's: Russian, Kazakh, English).

/** Interface languages in StudentHub's order. Their names are endonyms, never translated. */
export const MENU_LOCALES: readonly Locale[] = ['ru', 'kk', 'en']

/** StudentHub's flag codes: Kazakh is the Kazakhstan flag (`kz`). */
export const LOCALE_FLAG = { en: 'en', ru: 'ru', kk: 'kz' } as const satisfies Record<
  Locale,
  'en' | 'ru' | 'kz'
>

/** System / light / dark, as in StudentHub's theme select. */
export const THEME_OPTIONS: readonly { value: ThemeChoice; label: Key; icon: LucideIcon }[] = [
  { value: 'system', label: 'theme.systemShort', icon: Monitor },
  { value: 'light', label: 'theme.lightShort', icon: Sun },
  { value: 'dark', label: 'theme.darkShort', icon: Moon },
]
