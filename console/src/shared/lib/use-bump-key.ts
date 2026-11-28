import { useRef } from 'react'

/**
 * A key that changes only when the number GREW: a badge with this `key` remounts and replays
 * `sh-badge-pop`, so a new notification or message is noticeable, while reading (the number
 * decreasing) does not jolt the badge.
 */
export function useBumpKey(count: number): number {
  const prev = useRef(count)
  const bump = useRef(0)
  if (count > prev.current) bump.current += 1
  prev.current = count
  return bump.current
}
