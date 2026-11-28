import { useEffect, useRef, useState } from 'react'
import { MOTION } from './motion'

// Smooth count from zero to the value for metric tiles. It noticeably livens up the
// dashboard but is pure decoration, so:
//  · with prefers-reduced-motion the value is set immediately, without animation;
//  · the animation runs on requestAnimationFrame rather than a timer per step —
//    otherwise five tiles would give five timers triggering renders outside a frame.

// Data animation is the upper bound of the motion scale: the longer it runs, the longer
// the number stays wrong.
const DURATION_MS = MOTION.large

/** easeOutCubic: fast start, soft stop, so the number does not lurch into place. */
function ease(t: number): number {
  return 1 - (1 - t) ** 3
}

function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || !window.matchMedia) return false
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

/**
 * Returns a value that counts up to `target`. Fractional values (a median in hours)
 * keep one decimal place: an integer count would turn 2.6 into 3.
 */
export function useCountUp(target: number, fractional = false): number {
  const [value, setValue] = useState(() => (prefersReducedMotion() ? target : 0))
  const frame = useRef<number | null>(null)
  const from = useRef(0)

  useEffect(() => {
    if (prefersReducedMotion()) {
      setValue(target)
      return
    }
    const start = performance.now()
    const initial = from.current
    const round = (v: number): number => (fractional ? Math.round(v * 10) / 10 : Math.round(v))

    const step = (now: number): void => {
      const t = Math.min(1, (now - start) / DURATION_MS)
      setValue(round(initial + (target - initial) * ease(t)))
      if (t < 1) {
        frame.current = requestAnimationFrame(step)
      } else {
        from.current = target
        frame.current = null
      }
    }
    frame.current = requestAnimationFrame(step)

    return () => {
      if (frame.current !== null) cancelAnimationFrame(frame.current)
      // Finish instantly if unmounted midway: otherwise the next display of the tile
      // would start from the middle of the previous animation.
      from.current = target
    }
  }, [target, fractional])

  return value
}
