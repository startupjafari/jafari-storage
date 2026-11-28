import { useCallback, useEffect, useRef, useState } from 'react'
import { prefersReducedMotion } from './spring'

/**
 * Closing a layer with an exit animation.
 *
 * Layers get their entrance for free (`animate-in` plays on mount), but not the exit: the
 * parent removes the layer from the render and it vanishes in one frame, with no transition.
 * To the eye this reads as a glitch: a panel was just on screen and suddenly it is gone.
 *
 * The hook separates the two moments in time: `dismiss()` first puts the layer into the
 * `closing` state (which carries the `animate-out` classes) and only after the animation ends
 * calls the parent's `onClose`. Repeated calls are ignored, otherwise a tap on a menu item and
 * a tap on the backdrop would start two timers. With `prefers-reduced-motion` we close at
 * once: there is simply no exit animation.
 */
export function useDismissAnimation(
  onClose: () => void,
  ms = 150,
): { closing: boolean; dismiss: () => void } {
  const [closing, setClosing] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const closeRef = useRef(onClose)
  closeRef.current = onClose

  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current)
    },
    [],
  )

  const dismiss = useCallback(() => {
    if (timer.current) return
    if (prefersReducedMotion()) {
      closeRef.current()
      return
    }
    setClosing(true)
    timer.current = setTimeout(() => closeRef.current(), ms)
  }, [ms])

  return { closing, dismiss }
}
