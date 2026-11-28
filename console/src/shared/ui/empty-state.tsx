import type { ReactNode } from 'react'

import { cn } from 'shared/lib/utils'

export interface EmptyStateProps {
  icon?: ReactNode
  title: string
  description?: string
  action?: ReactNode
  className?: string
}

// Universal empty/"coming soon" state (docs/FRONTEND_RULES.md §9: async
// screens must have a meaningful empty state).
//
// `min-h-0 flex-1` — the state takes all the available block height: in a flex column
// (panel, card, page with a table) it stretches and centers vertically,
// instead of huddling in a strip at the top edge. In normal flow these classes change nothing,
// so no toggle prop is needed.
//
// `data-empty-state` — a marker for the shell: a page that contains an empty state
// stretches to the free height of the content area (`.sh-page-fill` in globals.css), and
// the block fills the whole screen height instead of a strip under the heading.
export function EmptyState({ icon, title, description, action, className }: EmptyStateProps) {
  return (
    <div
      data-empty-state=""
      className={cn(
        'flex min-h-0 flex-1 flex-col items-center justify-center gap-3 rounded-xl border border-dashed border-border p-10 text-center',
        className,
      )}
    >
      {icon && (
        <div className="flex size-12 items-center justify-center rounded-full bg-muted text-muted-foreground">
          {icon}
        </div>
      )}
      <div className="flex flex-col gap-1">
        <h3 className="font-semibold">{title}</h3>
        {description && <p className="max-w-sm text-sm text-muted-foreground">{description}</p>}
      </div>
      {action}
    </div>
  )
}
