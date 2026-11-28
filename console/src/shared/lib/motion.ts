// Motion tokens for JS: inline transitions, unmount timers, rAF animations.
// The values are the same as `--motion-*` in app/globals.css (DESIGN_SYSTEM §7); change them
// together. Gestures do not belong here: they use the spring in `spring.ts`, not a
// duration (§7.1).

export const MOTION = {
  /** Fast start, soft stop: for all ordinary interactions. */
  ease: 'cubic-bezier(0.16, 1, 0.3, 1)',
  micro: 120,
  control: 150,
  menu: 180,
  exit: 150,
  page: 200,
  modal: 220,
  panel: 260,
  large: 320,
} as const

const STAGGER_STEP_MS = 40
const STAGGER_MAX_MS = 160

/**
 * Entrance delay for an element of a wave (dashboard tiles). The step is short and capped: a
 * long cascade makes users wait for content that has already arrived; with a 70 ms step the
 * eighth tile appeared after almost half a second.
 */
export function staggerDelay(index: number): number {
  return Math.min(Math.max(index, 0) * STAGGER_STEP_MS, STAGGER_MAX_MS)
}
