import '@testing-library/jest-dom/vitest'
import { afterEach } from 'vitest'
import { cleanup, configure } from '@testing-library/react'
import { setLocale } from 'shared/i18n'
import { signOut } from 'shared/api/auth'

// Radix dialogs and toasts render a little later than plain markup; give
// findBy* queries room on a busy machine.
configure({ asyncUtilTimeout: 3000 })

// Radix Select uses pointer capture and scrolls the selected option into view.
for (const name of [
  'hasPointerCapture',
  'setPointerCapture',
  'releasePointerCapture',
  'scrollIntoView',
] as const) {
  if (!(name in Element.prototype)) {
    ;(Element.prototype as unknown as Record<string, () => boolean>)[name] = () => false
  }
}

// jsdom does not implement scrolling; the router's scroll restoration calls it.
window.scrollTo = () => {}

// jsdom lacks these; Radix (dialogs, tooltips) and the theme code use them.
if (!window.matchMedia) {
  window.matchMedia = (query: string) =>
    ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    }) as MediaQueryList
}
if (!('ResizeObserver' in window)) {
  ;(window as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
}

afterEach(() => {
  cleanup()
  // The token also lives in memory (when sessionStorage is blocked): forget it between tests.
  signOut('manual')
  window.sessionStorage.clear()
  window.localStorage.clear()
  setLocale('en', false)
})
