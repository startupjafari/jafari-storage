import { useCallback, useSyncExternalStore } from 'react'

/**
 * A reactive media query.
 *
 * Via `useSyncExternalStore` rather than `useState` + `useEffect`: during hydration React
 * must render exactly what came from the server. The previous version read `window.matchMedia`
 * synchronously in a lazy state initializer: on a wide screen the first client render got
 * `true` against the server's `false`, and React threw "Hydration failed...", re-rendering the
 * whole subtree (in StudentHub chats, the `<aside>` with the conversation details).
 *
 * `getServerSnapshot` returns the same `false` as SSR, so the markup matches. React picks up
 * the real value right after hydration, before painting a frame, so the layout does not
 * "flash", which is what the initializer was introduced for.
 */

/** Stable reference: React compares `getServerSnapshot` between renders. */
const serverSnapshot = (): boolean => false

// matchMedia is not available everywhere: old webviews and jsdom in tests do not implement
// it. The hook is shared, so without a check any render of its consumer (tabs, chats, log)
// would crash there entirely; in such an environment we return the same `false` as SSR: the
// query simply did not match.
const supported = (): boolean => typeof window.matchMedia === 'function'

/** Unsubscribe for the no-`matchMedia` case: there was nothing to subscribe to. */
const noop = (): void => undefined

export function useMediaQuery(query: string): boolean {
  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      if (!supported()) return noop
      const mql = window.matchMedia(query)
      mql.addEventListener('change', onStoreChange)
      return () => mql.removeEventListener('change', onStoreChange)
    },
    [query],
  )

  const getSnapshot = useCallback(() => supported() && window.matchMedia(query).matches, [query])

  return useSyncExternalStore(subscribe, getSnapshot, serverSnapshot)
}
