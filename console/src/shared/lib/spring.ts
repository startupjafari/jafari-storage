// Spring animation and gesture physics (apple-design §4-§6, §9).
//
// Why not a CSS transition. A transition fixes its duration and curve in advance, so it cannot
// do two things without which a gesture does not feel alive: start from the current position
// (not the logical one) and carry on moving at the speed the finger released it with.
// A spring can do both: it has no duration, it has state (position + velocity), and changing
// the target on the fly creates no discontinuity.
//
// Why no external library. Motion/Framer would give the same, but a new dependency is a
// stop-point for the project (AGENTS.md), and what is needed here is a couple of formulas and
// an rAF loop.

/** Per-frame catch-up cap: after returning from a background tab dt can be seconds. */
const MAX_FRAME_MS = 64
/** Fixed integration step. Finer than a frame keeps the explicit scheme stable. */
const STEP_MS = 1000 / 120

/** Rest thresholds: closer to the target and slower than this means the spring has settled. */
const REST_DISTANCE = 0.1
const REST_VELOCITY = 0.1

export interface SpringOptions {
  /** Start value. */
  from: number
  /**
   * Damping ratio. `1` is critical (no overshoot, calm), `<1` overshoots. Overshoot is
   * appropriate only where the gesture itself carried momentum: a flung card, a sheet flick.
   */
  damping?: number
  /**
   * Responsiveness in seconds: how quickly the value reaches the target. This is NOT a
   * duration: a spring has none, the settling time follows from the parameters.
   */
  response?: number
  onChange: (value: number) => void
  onRest?: () => void
}

export interface SpringHandle {
  /** Current value (the on-screen position "right now"). */
  readonly value: number
  /** Current velocity, px/s. */
  readonly velocity: number
  readonly animating: boolean
  /** Set the value instantly and kill the motion (a finger grabbing it). */
  set(value: number): void
  /**
   * Change the spring's character on the fly. The same node sometimes moves differently: a
   * viewer frame is paged decisively and fast, while the same frame is dragged by finger
   * softly and with inertia. Value and velocity are left untouched: changing the character
   * mid-motion must not break it.
   */
  configure(tuning: { damping?: number; response?: number }): void
  /**
   * Retarget the spring. Velocity is kept by default, which is what avoids a "brick wall"
   * when a gesture reverses; pass `velocity` to pick up the finger's speed at the moment of
   * release (§5).
   */
  to(target: number, velocity?: number): void
  stop(): void
}

/**
 * A spring for one axis. 2D motion is assembled from two independent springs: a single shared
 * one on the distance goes out of sync when X and Y have different velocities (§3).
 */
export function createSpring(options: SpringOptions): SpringHandle {
  let stiffness = 0
  let friction = 0
  // Convert "damping + responsiveness" into equation coefficients (mass taken as 1):
  // natural frequency ω = 2π / T, stiffness = ω², friction = 2ζω.
  const tune = (damping: number, response: number): void => {
    const omega = (2 * Math.PI) / response
    stiffness = omega * omega
    friction = 2 * damping * omega
  }
  let damping = options.damping ?? 1
  let response = options.response ?? 0.4
  tune(damping, response)

  let value = options.from
  let velocity = 0
  let target = options.from
  let frame: number | null = null
  let lastTime = 0

  const finish = (): void => {
    frame = null
    value = target
    velocity = 0
    options.onChange(value)
    options.onRest?.()
  }

  const step = (now: number): void => {
    // Process the frame in fixed substeps rather than one big one: when fps drops (or after a
    // background tab) a single large step of the explicit scheme "blows up" the spring and it
    // flies off instead of settling. Substeps also make the motion independent of the screen
    // refresh rate: it is identical at 60 and 120 Hz.
    let remaining = Math.min(now - lastTime, MAX_FRAME_MS)
    lastTime = now
    while (remaining > 0) {
      const dt = Math.min(remaining, STEP_MS) / 1000
      remaining -= STEP_MS
      const acceleration = -stiffness * (value - target) - friction * velocity
      velocity += acceleration * dt
      value += velocity * dt
    }

    if (Math.abs(value - target) < REST_DISTANCE && Math.abs(velocity) < REST_VELOCITY) {
      finish()
      return
    }
    options.onChange(value)
    frame = requestAnimationFrame(step)
  }

  const start = (): void => {
    if (frame !== null) return
    lastTime = performance.now()
    frame = requestAnimationFrame(step)
  }

  return {
    get value() {
      return value
    },
    get velocity() {
      return velocity
    },
    get animating() {
      return frame !== null
    },
    configure(tuning: { damping?: number; response?: number }) {
      damping = tuning.damping ?? damping
      response = tuning.response ?? response
      tune(damping, response)
    },
    set(next: number) {
      if (frame !== null) cancelAnimationFrame(frame)
      frame = null
      value = next
      target = next
      velocity = 0
    },
    to(next: number, nextVelocity?: number) {
      target = next
      if (nextVelocity !== undefined) velocity = nextVelocity
      // Already in place and with no velocity: nothing to animate.
      if (Math.abs(value - target) < REST_DISTANCE && Math.abs(velocity) < REST_VELOCITY) {
        finish()
        return
      }
      start()
    },
    stop() {
      if (frame !== null) cancelAnimationFrame(frame)
      frame = null
      velocity = 0
    },
  }
}

/**
 * Where a flung object will end up (§6). This is not the textbook `v²/(2a)` formula but
 * exponential decay, the same that native scrolling decelerates by, and it is what gives the
 * feeling of a fling: a small finger movement turns into a large displacement.
 *
 * @param velocity velocity at the moment of release, px/s
 * @param deceleration 0.998 is ordinary scroll inertia, 0.99 is sharper
 */
export function projectMomentum(velocity: number, deceleration = 0.998): number {
  return ((velocity / 1000) * deceleration) / (1 - deceleration)
}

/**
 * Rubber-band resistance beyond the travel limit (§9). Past the edge the object follows the
 * finger less and less and asymptotically stops: a hard stop reads as "stuck", while growing
 * resistance reads as "I respond, but there is nothing further".
 *
 * @param overshoot how far the finger went past the limit
 * @param dimension characteristic size (usually the element's height/width)
 */
export function rubberband(overshoot: number, dimension: number, constant = 0.55): number {
  if (dimension <= 0) return 0
  return (overshoot * dimension * constant) / (dimension + constant * Math.abs(overshoot))
}

/**
 * Velocity from the recent history of points, px/s.
 *
 * Computed over a window of the latest events rather than the last two points: a single delta
 * is noisy (the finger trembles, frames arrive unevenly), and a flick on it sometimes
 * triggers and sometimes not.
 */
export function velocityFrom(history: { position: number; time: number }[]): number {
  if (history.length < 2) return 0
  const last = history[history.length - 1]!
  // Take a point no older than 100 ms: over a longer window the velocity smears and a sharp
  // movement at the very end of the gesture is lost.
  const first = history.find((p) => last.time - p.time <= 100) ?? history[0]!
  const dt = last.time - first.time
  if (dt <= 0) return 0
  return ((last.position - first.position) / dt) * 1000
}

/** The user asked for less motion: replace the spring with an instant transition. */
export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || !window.matchMedia) return false
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches
}
