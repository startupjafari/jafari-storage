import { cn } from '../lib/utils'

export interface PageLoaderProps {
  /** Text under the spinner. */
  label: string
  /**
   * Wrapper class — sets the height of the centering zone (the parent's full height by default).
   */
  className?: string
}

// Centered page loader: a ring above a label, centered vertically and horizontally.
//
// The spinner is built from two circles rather than a lucide icon: `Loader2`'s arc is cut
// at an angle and "thins" at the bend — on an empty screen, where there is nothing else to look at,
// it reads as a crooked detail. Here the geometry is even: a static track of constant thickness
// plus a quarter arc with round caps on top of it. The whole svg rotates, but the track is
// symmetric, so the eye sees a single arc travelling in a perfectly round ring.
export function PageLoader({ label, className }: PageLoaderProps) {
  return (
    <div
      role="status"
      aria-live="polite"
      className={cn(
        // Appears with a 150 ms delay and is transparent until then (`fill-mode-backwards`).
        // Usually the screen is ready sooner, and a spinner flashing for two frames between two
        // screens read as flicker; now a short load passes unnoticed, while a long one
        // shows the loader as before. A delay isn't motion, reduced-motion doesn't remove it.
        'flex min-h-full flex-col items-center justify-center gap-3 animate-in fade-in-0 fill-mode-backwards delay-150 duration-(--motion-page)',
        className,
      )}
    >
      <svg viewBox="0 0 28 28" className="size-7 animate-spin" fill="none" aria-hidden>
        <circle
          cx="14"
          cy="14"
          r="12.5"
          className="text-foreground/10"
          stroke="currentColor"
          strokeWidth="2"
        />
        <path
          d="M14 1.5A12.5 12.5 0 0 1 26.5 14"
          className="text-primary"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
        />
      </svg>
      <span className="text-sm text-muted-foreground">{label}</span>
    </div>
  )
}
