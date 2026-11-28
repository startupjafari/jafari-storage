import type { ReactNode } from 'react'
import { BRAND_NAME, BrandIcon } from 'shared/config/brand'
import { cn } from '../lib/utils'
import { MeshBrandPanel } from './mesh-brand-panel'

export interface AuthSplitLayoutProps {
  /** Brand panel text — separate for sign-in, university application and employer signup. */
  title: string
  subtitle: string
  copyright: string
  /** Card width: `xl` is for forms with paired fields, which stack into a column on `md`. */
  width?: 'md' | 'xl'
  children: ReactNode
}

/**
 * Split screen without a session: sign-in, signup, university application, employer signup.
 * Brand panel on the left (hidden on mobile), form in a card on the right.
 *
 * The screen is full-height and doesn't scroll itself: the panel always stays in place, while
 * a long form (signup, application) scrolls inside the right column. Previously the whole
 * page scrolled along with the panel, exposing an empty strip below it.
 *
 * A form shorter than the screen is centered in the column; a longer one starts at the top
 * with padding rather than being centered: a centered one would push its first field
 * above the top edge.
 */
export function AuthSplitLayout({
  title,
  subtitle,
  copyright,
  width = 'md',
  children,
}: AuthSplitLayoutProps) {
  return (
    <div className="flex h-dvh overflow-hidden">
      <MeshBrandPanel title={title} subtitle={subtitle} copyright={copyright} />

      {/* The dot grid (mobile) sits on the fixed `main`, and the layer above it scrolls —
          the dots don't move with the form. */}
      <main className="relative flex min-w-0 flex-1 flex-col overflow-hidden">
        <div className="auth-dots lg:hidden" aria-hidden />
        <div className="relative z-10 flex min-h-0 flex-1 flex-col overflow-y-auto overscroll-contain p-6">
          <div className="mt-[calc(1rem+env(safe-area-inset-top))] flex items-center justify-center gap-3 lg:hidden">
            <BrandIcon className="size-9 text-primary" aria-hidden />
            <span className="text-2xl font-bold">{BRAND_NAME}</span>
          </div>
          <div className="flex flex-1 items-center justify-center py-6 lg:py-10">
            <div
              className={cn(
                'w-full rounded-2xl border border-border bg-card p-6 shadow-sm sm:p-8',
                width === 'xl' ? 'max-w-xl' : 'max-w-md',
              )}
            >
              {children}
            </div>
          </div>
        </div>
      </main>
    </div>
  )
}
