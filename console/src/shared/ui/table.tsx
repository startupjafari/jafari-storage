import type { ComponentProps, ReactNode } from 'react'
import { cn } from 'shared/lib/utils'

/**
 * A scrolling region for a table: the table scrolls inside its card, never
 * the page. Named for screen readers and focusable for keyboard scrolling.
 */
export function TableContainer({
  label,
  className,
  children,
}: {
  label: string
  className?: string
  children: ReactNode
}) {
  return (
    <div
      role="region"
      aria-label={label}
      tabIndex={0}
      className={cn(
        'w-full overflow-x-auto overscroll-x-contain outline-none focus-visible:ring-2 focus-visible:ring-ring/40 focus-visible:ring-inset',
        className,
      )}
    >
      {children}
    </div>
  )
}

export function Table({ className, ...props }: ComponentProps<'table'>) {
  return (
    <table
      data-slot="table"
      className={cn('w-full border-collapse text-left text-sm', className)}
      {...props}
    />
  )
}

/** Header row on a muted surface, so it never reads as the first data row. */
export function TableHeader({ className, ...props }: ComponentProps<'thead'>) {
  return (
    <thead
      data-slot="table-header"
      className={cn('bg-muted text-muted-foreground', className)}
      {...props}
    />
  )
}

export function TableBody({ className, ...props }: ComponentProps<'tbody'>) {
  return (
    <tbody data-slot="table-body" className={cn('divide-y divide-border', className)} {...props} />
  )
}

export function TableRow({ className, ...props }: ComponentProps<'tr'>) {
  return <tr data-slot="table-row" className={cn('transition-colors', className)} {...props} />
}

export function TableHead({
  className,
  numeric,
  ...props
}: ComponentProps<'th'> & { numeric?: boolean }) {
  return (
    <th
      data-slot="table-head"
      scope="col"
      className={cn(
        'px-3 py-2 text-xs font-semibold whitespace-nowrap shadow-[inset_0_-1px_0_var(--border)] first:pl-4 last:pr-4',
        numeric && 'text-right',
        className,
      )}
      {...props}
    />
  )
}

export function TableCell({
  className,
  numeric,
  ...props
}: ComponentProps<'td'> & { numeric?: boolean }) {
  return (
    <td
      data-slot="table-cell"
      className={cn(
        'px-3 py-2.5 align-middle first:pl-4 last:pr-4',
        numeric && 'text-right tabular-nums',
        className,
      )}
      {...props}
    />
  )
}

/** Row actions: right-aligned, never wrapping into a tall column. */
export function TableActions({ className, ...props }: ComponentProps<'div'>) {
  return <div className={cn('flex items-center justify-end gap-1', className)} {...props} />
}

/** A row button's text: icon-only on phones (the text stays its accessible name). */
export function ActionLabel({ children }: { children: ReactNode }) {
  return <span className="sr-only md:not-sr-only">{children}</span>
}
