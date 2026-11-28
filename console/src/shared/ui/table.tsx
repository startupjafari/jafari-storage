import { useEffect, useMemo, useRef, useState, type ComponentProps } from 'react'
import { useI18n } from 'shared/i18n'
import { ArrowDown, ArrowUp, ArrowUpDown, ChevronLeft, ChevronRight, Copy } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from './button'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from './select'
import { Skeleton } from './skeleton'
import { Tooltip, TooltipContent, TooltipTrigger } from './tooltip'
import { cn } from '../lib/utils'

// The project's base table. Five properties that hand-made markup lacked:
//   1) `tbody` scrolls (`Table scrollBody`): the header sits ABOVE the scrollbar instead of
//      sliding under it, and rows don't pass under the headings;
//   2) the header differs in surface (`bg-muted`): it's visible that it isn't the first data row;
//   3) sorting by any column (`TableHead sortKey` + `useTableSort`);
//   4) its own column width (`cols` on `Table` + `Table fixed`);
//   5) a value that doesn't fit is `TableText`: truncated, with the full text and copy on hover.
//
// Stickiness is set on `th`, not on `thead`: Safari ignores sticky on a row group.
// The header's bottom border is an inset shadow, not `border-b`: with `border-collapse` the
// border belongs to the neighbouring row and scrolls away together with it.

/**
 * Scroll container for two-dimensional tables (a gradebook matrix): scrolling along both
 * axes at once, with the header and the first column held by `sticky`. Ordinary lists don't
 * need it: there `tbody` scrolls (`Table scrollBody`).
 */
export function TableScroll({ className, ...props }: ComponentProps<'div'>) {
  return (
    <div
      data-slot="table-scroll"
      className={cn('max-h-[60vh] overflow-auto overscroll-contain', className)}
      {...props}
    />
  )
}

// Column widths are distributed through `--col-N` CSS variables: in scrollBody mode the header
// and every body row are separate tables, and `width` on `th` no longer affects the body rows
// (they would split the width evenly, so the heading and the value drift apart). The selectors
// are static because Tailwind can't generate nth-child on the fly; ten columns are enough for
// every table in the project, the extra variables are simply unset (`auto`).
const COL_WIDTHS = [
  '[&_tr>*:nth-child(1)]:w-[var(--col-1,auto)]',
  '[&_tr>*:nth-child(2)]:w-[var(--col-2,auto)]',
  '[&_tr>*:nth-child(3)]:w-[var(--col-3,auto)]',
  '[&_tr>*:nth-child(4)]:w-[var(--col-4,auto)]',
  '[&_tr>*:nth-child(5)]:w-[var(--col-5,auto)]',
  '[&_tr>*:nth-child(6)]:w-[var(--col-6,auto)]',
  '[&_tr>*:nth-child(7)]:w-[var(--col-7,auto)]',
  '[&_tr>*:nth-child(8)]:w-[var(--col-8,auto)]',
  '[&_tr>*:nth-child(9)]:w-[var(--col-9,auto)]',
  '[&_tr>*:nth-child(10)]:w-[var(--col-10,auto)]',
].join(' ')

// The same widths for a narrow screen. Percentages computed for six to eight columns give a
// 34px column at 375px: after the cell padding only 2-20px remain for content, and a heading
// with a sort button turns into an unreadable column of ellipses. Columns hidden with the
// `hidden md:table-cell` class don't take their share, but don't give it to their neighbours
// either: the widths are set explicitly, so a second set is needed separately. If a variable
// is unset, the wide one is used.
const COL_WIDTHS_NARROW = [
  'max-md:[&_tr>*:nth-child(1)]:w-[var(--col-1-narrow,var(--col-1,auto))]',
  'max-md:[&_tr>*:nth-child(2)]:w-[var(--col-2-narrow,var(--col-2,auto))]',
  'max-md:[&_tr>*:nth-child(3)]:w-[var(--col-3-narrow,var(--col-3,auto))]',
  'max-md:[&_tr>*:nth-child(4)]:w-[var(--col-4-narrow,var(--col-4,auto))]',
  'max-md:[&_tr>*:nth-child(5)]:w-[var(--col-5-narrow,var(--col-5,auto))]',
  'max-md:[&_tr>*:nth-child(6)]:w-[var(--col-6-narrow,var(--col-6,auto))]',
  'max-md:[&_tr>*:nth-child(7)]:w-[var(--col-7-narrow,var(--col-7,auto))]',
  'max-md:[&_tr>*:nth-child(8)]:w-[var(--col-8-narrow,var(--col-8,auto))]',
  'max-md:[&_tr>*:nth-child(9)]:w-[var(--col-9-narrow,var(--col-9,auto))]',
  'max-md:[&_tr>*:nth-child(10)]:w-[var(--col-10-narrow,var(--col-10,auto))]',
].join(' ')

export function Table({
  className,
  fixed = false,
  scrollBody = false,
  fill = false,
  cols,
  colsNarrow,
  style,
  ...props
}: ComponentProps<'table'> & {
  /**
   * Fixed layout: column widths come from `cols`, not from the content. Required where values
   * are truncated: with `auto` a long string pushes the column apart instead of being truncated.
   * Matrices (gradebook) go without it.
   */
  fixed?: boolean
  /**
   * Scrolling inside `tbody`: the header stays above the scrollbar, rows don't slide under it.
   * The height is set by `max-h-*` on `TableBody` (default `max-h-[60vh]`).
   */
  scrollBody?: boolean
  /**
   * Take all the free height (instead of `max-h-*`): the table reaches the bottom of the
   * content area and the rows share that height between them, so on a tall screen a page of
   * twenty rows fills the card entirely, not half of it. With more rows than room, each keeps
   * its normal height and the table body scrolls. Lists shorter than ten rows aren't stretched
   * at all: they stay at normal height.
   */
  fill?: boolean
  /**
   * Column widths in order: CSS values (`'12%'`, `'8rem'`). Set on the table, not on an
   * individual header cell: only that way the same width reaches both the header and the body
   * rows, which in `scrollBody` mode are separate tables.
   */
  cols?: readonly string[]
  /**
   * Column widths below `md`. Needed where some columns are hidden with the
   * `hidden md:table-cell` class: the shares in `cols` are computed for the full set, and the
   * remaining columns get 30-40px each including padding. If unset, `cols` is used.
   */
  colsNarrow?: readonly string[]
}) {
  const ref = useRef<HTMLTableElement>(null)
  // The scrollbar eats width only in `tbody`, so without compensation the header ends up wider
  // than the body and the columns drift apart. The browser itself provides the scrollbar width:
  // we measure it and expose it as `--table-gutter`, which the header subtracts from its width.
  const [gutter, setGutter] = useState(0)
  useEffect(() => {
    if (!scrollBody) return
    const body = ref.current?.querySelector('tbody')
    if (!body) return
    const measure = (): void => {
      setGutter(body.offsetWidth - body.clientWidth)
      // A scrollable body with no links or buttons in its rows (audit log) otherwise can't be
      // scrolled from the keyboard (WCAG 2.1.1, axe scrollable-region-focusable): we give it
      // focus, but only while it has something to scroll: an extra Tab stop is pointless.
      if (body.scrollHeight > body.clientHeight) body.tabIndex = 0
      else body.removeAttribute('tabindex')
    }
    measure()
    // Rows were added/removed: the scrollbar appears or disappears, the width must be recomputed.
    const observer = new ResizeObserver(measure)
    observer.observe(body)
    // The body is stretched to the free height (`fill`): arriving rows change only
    // scrollHeight, the size of tbody itself stays the same: ResizeObserver doesn't see that.
    const rows = new MutationObserver(measure)
    rows.observe(body, { childList: true })
    return () => {
      observer.disconnect()
      rows.disconnect()
    }
  }, [scrollBody])

  return (
    <table
      ref={ref}
      data-slot="table"
      style={{
        ...style,
        ['--table-gutter' as string]: `${gutter}px`,
        ...Object.fromEntries((cols ?? []).map((w, i) => [`--col-${i + 1}`, w])),
        ...Object.fromEntries((colsNarrow ?? []).map((w, i) => [`--col-${i + 1}-narrow`, w])),
      }}
      className={cn(
        'w-full text-left text-sm',
        fixed && 'table-fixed',
        cols && COL_WIDTHS,
        colsNarrow && COL_WIDTHS_NARROW,
        // `thead` and every `tbody` row become standalone tables: only that way can `tbody` be
        // made a scroll container while leaving the header outside.
        scrollBody &&
          'block [&>tbody>tr]:table [&>tbody>tr]:w-full [&>tbody>tr]:table-fixed [&>thead]:table [&>thead]:table-fixed',
        scrollBody && !fill && '[&>tbody]:block',
        // The body is a flex column over all the free height, rows share it equally:
        // `grow` stretches them while there is free room (a page of twenty rows fills the card
        // entirely), and `shrink-0` stops them from shrinking below their own height when there
        // are more rows than room, which is when body scrolling kicks in. The minimum for a row
        // is its own height (cell padding), no separate `min-h` is set.
        //
        // Only lists of ten rows or more stretch: `:has(> tr:nth-child(10))` is the check
        // "at least ten rows", so there is no need to count them in JS. Three rows across the
        // whole screen look like broken markup rather than a filled table, so a short list
        // stays at normal height, with free space below it.
        scrollBody &&
          fill &&
          'flex min-h-0 flex-1 flex-col [&>tbody]:flex [&>tbody]:min-h-0 [&>tbody]:max-h-none [&>tbody]:flex-1 [&>tbody]:flex-col [&>tbody>tr]:shrink-0 [&>tbody:has(>tr:nth-child(10))>tr]:grow',
        // A header at `calc(100% - scrollbar)` leaves a strip the width of the scrollbar to its
        // right: an "empty corner". Table fill = header color, body fill = card color: the
        // corner becomes a continuation of the header, and the rows keep their own background.
        scrollBody && 'bg-muted [&>tbody]:bg-card',
        className,
      )}
      {...props}
    />
  )
}

export function TableHeader({ className, ...props }: ComponentProps<'thead'>) {
  return (
    <thead
      data-slot="table-header"
      // Width minus the `tbody` scrollbar (outside scrollBody mode the variable is 0, and the
      // width of a row group is ignored anyway).
      className={cn(
        'w-[calc(100%-var(--table-gutter,0px))] text-sm text-muted-foreground',
        className,
      )}
      {...props}
    />
  )
}

export function TableBody({ className, ...props }: ComponentProps<'tbody'>) {
  return (
    <tbody
      data-slot="table-body"
      // max-h/overflow work only when the parent `Table` is in scrollBody mode;
      // the browser ignores them on a regular row group.
      className={cn(
        'max-h-[60vh] divide-y divide-border overflow-y-auto overscroll-contain outline-none focus-visible:ring-2 focus-visible:ring-ring/30 focus-visible:ring-inset',
        className,
      )}
      {...props}
    />
  )
}

export function TableRow({ className, ...props }: ComponentProps<'tr'>) {
  return <tr data-slot="table-row" className={className} {...props} />
}

export interface TableHeadProps extends Omit<ComponentProps<'th'>, 'onClick'> {
  /**
   * Numeric column: the heading is pushed right, toward the numbers themselves.
   * `text-right` alone doesn't achieve this: a sortable heading has a `flex w-full` button
   * inside the `th`, and the cell's text alignment doesn't affect it: the label stayed at the
   * column's left edge while the numbers sat at the right.
   */
  numeric?: boolean
  /** Sort key. When set, the heading becomes a sort button. */
  sortKey?: string
  /** The table's current sort (from `useTableSort`). */
  sort?: SortState | null
  onSort?: (key: string) => void
}

/**
 * Header cell: sticks to the top of the scroll container, `bg-muted` surface: the header
 * reads as a header, not as the first data row.
 */
export function TableHead({
  className,
  sortKey,
  sort,
  onSort,
  numeric = false,
  children,
  ...props
}: TableHeadProps) {
  const active = sortKey != null && sort?.key === sortKey
  const dir = active ? sort!.dir : null
  const Icon = dir === 'asc' ? ArrowUp : dir === 'desc' ? ArrowDown : ArrowUpDown

  return (
    <th
      data-slot="table-head"
      aria-sort={dir === 'asc' ? 'ascending' : dir === 'desc' ? 'descending' : undefined}
      className={cn(
        // Below `md` the cell padding is half as wide: a pair of 16px ate a third of the column
        // at 375px, leaving 20-40px for content.
        'sticky top-0 z-10 bg-muted px-2 py-2 font-semibold shadow-[inset_0_-1px_0_var(--border)] md:px-4',
        numeric && 'text-right',
        className,
      )}
      {...props}
    >
      {sortKey != null && onSort ? (
        <button
          type="button"
          onClick={() => onSort(sortKey)}
          className={cn(
            // The button spans the cell's full width and height: the whole heading is clickable,
            // not just the text. `-my-2 py-2` takes over the `th` vertical padding: a 20px row is
            // below the WCAG 2.5.8 minimum target (24x24), and with cell padding it comes to 36px.
            // The outer negative margin cancels the addition: the header height doesn't change.
            'flex w-full cursor-pointer items-center gap-1 -my-2 py-2 transition-colors hover:text-foreground',
            numeric ? 'justify-end text-right' : 'text-left',
            active && 'text-foreground',
          )}
        >
          <span className="truncate">{children}</span>
          <Icon className={cn('size-3.5 shrink-0', !active && 'opacity-40')} aria-hidden />
        </button>
      ) : (
        children
      )}
    </th>
  )
}

export function TableCell({ className, ...props }: ComponentProps<'td'>) {
  return <td data-slot="table-cell" className={cn('px-2 py-2 md:px-4', className)} {...props} />
}

/**
 * A missing value in a cell: the word "empty", not a dash. A dash reads both as
 * "no data" and as a real value (minus, range), and a screen reader skips it.
 * The rule is shared by all tables (DESIGN_SYSTEM §10.7).
 */
export function TableEmpty({ className }: { className?: string }) {
  const { t } = useI18n()
  return <span className={cn('text-muted-foreground', className)}>{t('ui.tableEmpty')}</span>
}

/**
 * A single-line value: if it doesn't fit it is truncated, and on hover it shows the full
 * text with a "Copy" button (the tooltip is hoverable, its text can be selected).
 * The tooltip appears only for values that are actually truncated, otherwise it would get in
 * the way on every cell. An empty value (`null`, `''`) is `TableEmpty`.
 */
export function TableText({
  value,
  className,
}: {
  value: string | null | undefined
  className?: string
}) {
  const { t } = useI18n()
  const ref = useRef<HTMLSpanElement>(null)
  const [clipped, setClipped] = useState(false)

  // We check when the cursor/focus enters, not in an effect: the column width depends on the
  // table layout, and at mount time it isn't final yet.
  function check(): void {
    const el = ref.current
    if (el) setClipped(el.scrollWidth > el.clientWidth + 1)
  }

  function copy(): void {
    navigator.clipboard.writeText(value ?? '').then(
      () => toast.success(t('ui.copied')),
      () => toast.error(t('ui.copyFailed')),
    )
  }

  // The check comes after the hooks: hook order must not depend on the cell value.
  if (value == null || value.trim() === '') return <TableEmpty className={className} />

  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span
          ref={ref}
          onMouseEnter={check}
          onFocus={check}
          tabIndex={clipped ? 0 : undefined}
          // A custom tooltip: the shared one (OverflowHint) would be a second one here.
          data-overflow-hint="off"
          className={cn('block truncate', className)}
        >
          {value}
        </span>
      </TooltipTrigger>
      {clipped && (
        <TooltipContent className="max-w-sm">
          <div className="flex items-start gap-2">
            <span className="break-all select-text">{value}</span>
            <button
              type="button"
              onClick={copy}
              aria-label={t('ui.copy')}
              className="shrink-0 cursor-pointer rounded p-0.5 opacity-70 transition-opacity hover:opacity-100"
            >
              <Copy className="size-3.5" aria-hidden />
            </button>
          </div>
        </TooltipContent>
      )}
    </Tooltip>
  )
}

/**
 * Placeholder rows while loading. The table renders in full: the header, column widths and
 * footer are in place, only the row contents change, so the screen doesn't "jump" when the
 * data arrives (FRONTEND_RULES: a skeleton repeats the content geometry).
 */
/**
 * Skeleton rows while loading.
 *
 * `columns` is either the number of columns or their visibility classes in order. The latter
 * is needed for tables that hide some columns on a narrow screen: the skeleton must hide the
 * same ones, otherwise while loading the rows have more cells than the header and the
 * columns drift apart.
 */
export function TableSkeletonRows({
  columns,
  rows = 8,
}: {
  columns: number | readonly (string | undefined)[]
  rows?: number
}) {
  const cells = typeof columns === 'number' ? Array.from<undefined>({ length: columns }) : columns
  // The placeholder takes the table's whole height, not the first eight rows: on a tall screen
  // a fixed row count left emptiness, which read as "the data arrived, there is little of it".
  // We count how many rows fit ourselves: free height / row height.
  //
  // We take the free height from the `table` itself, not from `tbody`. In `Table fill` mode
  // the body is a `flex-1` flex item, and its height depends on the parent's layout: at the
  // time of the effect it may still be zero or equal to the content height, and then
  // `clientHeight / h` gives exactly the same eight rows we started with: the counter stuck.
  // `table` is stretched by the card (`flex-1` in the chain up to `main`), so its height is
  // always defined; we subtract `thead`, which sits above the body.
  //
  // We take the row height from the first rendered row and remember it: with ten or more rows
  // they are stretched by flex (`grow` on `Table fill`), and a repeat measurement would take
  // the already stretched height, underestimating the row count with each recalculation.
  const firstRow = useRef<HTMLTableRowElement>(null)
  const rowHeight = useRef(0)
  const [count, setCount] = useState(rows)
  useEffect(() => {
    const row = firstRow.current
    const body = row?.parentElement
    const table = body?.parentElement
    if (!row || !body || !table) return
    const head = table.querySelector('thead')
    const measure = (): void => {
      rowHeight.current ||= row.offsetHeight
      const h = rowHeight.current
      const available = table.clientHeight - (head?.offsetHeight ?? 0)
      // The layout hasn't settled yet: wait for the observer's notification, don't undercount.
      if (!h || available <= 0) return
      // Round down: a row fits whole or not at all. An extra row would stick out of the body and
      // turn on scrolling for a placeholder that has nothing to scroll. The remainder smaller
      // than a row is made up by the rows themselves: from ten of them they have `grow`.
      setCount(Math.max(1, Math.floor(available / h)))
    }
    measure()
    // We observe both the table and the body: the first catches window resizes and late
    // layout, the second catches the scrollbar appearing.
    const observer = new ResizeObserver(measure)
    observer.observe(table)
    observer.observe(body)
    return () => observer.disconnect()
  }, [])
  return (
    <>
      {Array.from({ length: count }).map((_, r) => (
        <TableRow key={r} ref={r === 0 ? firstRow : undefined}>
          {cells.map((cls, c) => (
            <TableCell key={c} className={cls}>
              <Skeleton className="h-4 w-full" />
            </TableCell>
          ))}
        </TableRow>
      ))}
    </>
  )
}

// ── Sorting ──────────────────────────────────────────────────────────────────

export type SortDirection = 'asc' | 'desc'
export interface SortState {
  key: string
  dir: SortDirection
}

/** The next state on click: asc → desc → no sorting. */
export function nextSort(sort: SortState | null, key: string): SortState | null {
  if (sort?.key !== key) return { key, dir: 'asc' }
  return sort.dir === 'asc' ? { key, dir: 'desc' } : null
}

const isEmpty = (v: unknown): boolean => v == null || v === ''

function compare(a: unknown, b: unknown): number {
  if (typeof a === 'number' && typeof b === 'number') return a - b
  if (typeof a === 'boolean' && typeof b === 'boolean') return Number(a) - Number(b)
  // numeric: 'Group 2' < 'Group 10', rather than the reverse by character codes.
  return String(a).localeCompare(String(b), undefined, { numeric: true, sensitivity: 'base' })
}

/** Sort rows by a column's value. The source array isn't modified. */
export function sortRows<T>(
  rows: T[],
  sort: SortState | null,
  value: (row: T, key: string) => unknown,
): T[] {
  if (!sort) return rows
  const sign = sort.dir === 'asc' ? 1 : -1
  return [...rows].sort((a, b) => {
    const av = value(a, sort.key)
    const bv = value(b, sort.key)
    // Empty values always go last, in both directions: otherwise reversing the sort
    // would raise a page of dashes to the top instead of data.
    if (isEmpty(av) || isEmpty(bv)) {
      return isEmpty(av) && isEmpty(bv) ? 0 : isEmpty(av) ? 1 : -1
    }
    return sign * compare(av, bv)
  })
}

/**
 * Only the sort state, without re-sorting the data: the order is set by the server
 * (`sort`/`order` in the request). For server lists use this hook, otherwise only the
 * open page would be sorted.
 */
export function useSortState(initial: SortState | null = null): {
  sort: SortState | null
  toggle: (key: string) => void
} {
  const [sort, setSort] = useState<SortState | null>(initial)
  return { sort, toggle: (key) => setSort((s) => nextSort(s, key)) }
}

/**
 * Sort state + client-side sorting. Only for data that is already entirely on the client
 * (import preview, gradebook matrix). `value` must be stable (declared outside the
 * component), otherwise it re-sorts on every render.
 */
/**
 * Server table state: page, size and order in one place.
 *
 * `query` is handed over ready to send: it is also what goes into the cache key. Changing the
 * sort or the page size resets to the first page: otherwise the user stays on the fifth page
 * of a freshly reordered list, and with a large page size it may no longer exist.
 */
export function usePagedSort<S extends string = string>(
  initialLimit = 20,
): {
  page: number
  limit: number
  sort: SortState | null
  toggle: (key: string) => void
  setPage: (page: number) => void
  setLimit: (limit: number) => void
  query: { page: number; limit: number; sort?: S; order?: SortDirection }
} {
  const [page, setPage] = useState(1)
  const [limit, setLimitRaw] = useState(initialLimit)
  const [sort, setSort] = useState<SortState | null>(null)

  return {
    page,
    limit,
    sort,
    toggle: (key) => {
      setSort((s) => nextSort(s, key))
      setPage(1)
    },
    setPage,
    setLimit: (next) => {
      setLimitRaw(next)
      setPage(1)
    },
    // The column key comes from the heading's sortKey, which is also the server enum value.
    // The S parameter narrows the type to the columns valid for a specific list.
    query: { page, limit, ...(sort ? { sort: sort.key as S, order: sort.dir } : {}) },
  }
}

export function useTableSort<T>(
  rows: T[],
  value: (row: T, key: string) => unknown,
  initial: SortState | null = null,
): { rows: T[]; sort: SortState | null; toggle: (key: string) => void } {
  const [sort, setSort] = useState<SortState | null>(initial)
  const sorted = useMemo(() => sortRows(rows, sort, value), [rows, sort, value])
  return { rows: sorted, sort, toggle: (key) => setSort((s) => nextSort(s, key)) }
}

// ── Pagination ───────────────────────────────────────────────────────────────

/**
 * Page numbers for the switcher: first, last, a window around the current one, with gaps
 * between them. Without a window there would be as many buttons as there are pages.
 */
export function pageItems(current: number, pages: number, span = 1): (number | 'gap')[] {
  const shown = new Set<number>([1, pages])
  for (let p = current - span; p <= current + span; p++) {
    if (p >= 1 && p <= pages) shown.add(p)
  }
  const out: (number | 'gap')[] = []
  let prev = 0
  for (const p of [...shown].sort((a, b) => a - b)) {
    // We put in a gap only if it hides more than one page: "1 … 3 4" instead of "1 2 3 4" would
    // replace a number with an ellipsis of the same width, with no benefit at all.
    if (p - prev === 2) out.push(p - 1)
    else if (prev > 0 && p - prev > 1) out.push('gap')
    out.push(p)
    prev = p
  }
  return out
}

export interface TablePaginationProps {
  /** The current page, one-based. */
  page: number
  /** Total rows in the whole selection (not on the page): from the response's `meta.total`. */
  total: number
  /** Page size. */
  limit: number
  onPageChange: (page: number) => void
  /**
   * Page size options. Set together with `onLimitChange`: a "per page" selector appears in
   * the footer. The server schema's limit is 200 rows.
   */
  limitOptions?: readonly number[]
  onLimitChange?: (limit: number) => void
  className?: string
}

/** Table footer: total row count, page size, page numbers and navigation through them. */
export function TablePagination({
  page,
  total,
  limit,
  onPageChange,
  limitOptions,
  onLimitChange,
  className,
}: TablePaginationProps) {
  const { t } = useI18n()
  const pages = Math.max(1, Math.ceil(total / limit))
  const current = Math.min(Math.max(page, 1), pages)

  // The page is outside the selection (the last row of the last page was deleted, the page size
  // changed): we move the screen to the last existing one. Clamping the number just for display
  // isn't enough: the footer said "last page" while the table above it was empty, because the
  // request went for a nonexistent one. `total > 0`: while there is no response, the total is
  // unknown.
  useEffect(() => {
    if (total > 0 && page > pages) onPageChange(pages)
  }, [total, page, pages, onPageChange])

  return (
    <div
      className={cn(
        'flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-border px-4 py-2 text-sm text-muted-foreground',
        className,
      )}
    >
      <span className="whitespace-nowrap tabular-nums">
        {t('ui.rows', { count: total })} · {t('ui.page', { page: current, pages })}
      </span>
      {/* The count, the page size and the arrows (`ml-auto`) are three pieces of one wrapping
          row: on a phone the count takes the first line, the page size and the arrows the
          second, and none of them is squeezed. The size select is the scale's `sm` and as wide
          as its value (at least 5rem, so 20 → 100 does not move the row): a fixed 4.75rem with
          `lg` padding showed "1…" of 100 once a longer "per page" label (Russian) took the
          room. */}
      {limitOptions && onLimitChange && (
        <label className="flex shrink-0 items-center gap-2">
          <span className="whitespace-nowrap">{t('ui.perPage')}</span>
          <Select value={String(limit)} onValueChange={(v) => onLimitChange(Number(v))}>
            <SelectTrigger size="sm" className="w-auto min-w-20 shrink-0 tabular-nums">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {limitOptions.map((n) => (
                <SelectItem key={n} value={String(n)}>
                  {n}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </label>
      )}
      <div className="ml-auto flex items-center gap-1">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          icon
          aria-label={t('ui.prev')}
          disabled={current <= 1}
          onClick={() => onPageChange(current - 1)}
        >
          <ChevronLeft className="size-4" aria-hidden />
        </Button>
        {pageItems(current, pages).map((item, i) =>
          item === 'gap' ? (
            <span key={`gap-${i}`} className="px-1 opacity-60" aria-hidden>
              …
            </span>
          ) : (
            <Button
              key={item}
              type="button"
              variant={item === current ? 'default' : 'ghost'}
              size="sm"
              icon
              aria-label={t('ui.goToPage', { page: item })}
              aria-current={item === current ? 'page' : undefined}
              className="tabular-nums"
              onClick={() => onPageChange(item)}
            >
              {item}
            </Button>
          ),
        )}
        <Button
          type="button"
          variant="ghost"
          size="sm"
          icon
          aria-label={t('ui.next')}
          disabled={current >= pages}
          onClick={() => onPageChange(current + 1)}
        >
          <ChevronRight className="size-4" aria-hidden />
        </Button>
      </div>
    </div>
  )
}

// ── Cursor pagination (console) ──────────────────────────────────────────────

/**
 * Pages of a cursor-paged list (`?after=&limit=` → `next`): the admin API returns no total,
 * so pages are walked forwards and back through a stack of cursors. Changing the page size
 * or a filter starts again from the first page (`reset`), as with `usePagedSort`.
 */
export function useCursorPages(initialLimit: number): {
  after: string | undefined
  page: number
  limit: number
  next: (cursor: string) => void
  prev: () => void
  reset: () => void
  setLimit: (limit: number) => void
} {
  const [stack, setStack] = useState<(string | undefined)[]>([undefined])
  const [limit, setLimitState] = useState(initialLimit)
  return {
    after: stack[stack.length - 1],
    page: stack.length,
    limit,
    next: (cursor) => setStack((s) => [...s, cursor]),
    prev: () => setStack((s) => (s.length > 1 ? s.slice(0, -1) : s)),
    reset: () => setStack([undefined]),
    setLimit: (n) => {
      setLimitState(n)
      setStack([undefined])
    },
  }
}

export interface TableCursorPaginationProps {
  /** Page number, from one (the depth of the cursor stack). */
  page: number
  /** Rows on this page. */
  rows: number
  /** The cursor of the next page, if there is one. */
  nextCursor: string | null | undefined
  onPrev: () => void
  onNext: (cursor: string) => void
  limit?: number
  limitOptions?: readonly number[]
  onLimitChange?: (limit: number) => void
  className?: string
}

/**
 * The footer of a cursor-paged table: `TablePagination`'s footer (same row, sizes and
 * buttons) for lists without a total — rows on the page, the page number, back and forth.
 */
export function TableCursorPagination({
  page,
  rows,
  nextCursor,
  onPrev,
  onNext,
  limit,
  limitOptions,
  onLimitChange,
  className,
}: TableCursorPaginationProps) {
  const { t } = useI18n()
  return (
    <div
      className={cn(
        'flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-border px-4 py-2 text-sm text-muted-foreground',
        className,
      )}
    >
      <span className="whitespace-nowrap tabular-nums">
        {t('ui.rows', { count: rows })} · {t('ui.pageOnly', { page })}
      </span>
      {limit !== undefined && limitOptions && onLimitChange && (
        <label className="flex shrink-0 items-center gap-2">
          <span className="whitespace-nowrap">{t('ui.perPage')}</span>
          <Select value={String(limit)} onValueChange={(v) => onLimitChange(Number(v))}>
            <SelectTrigger size="sm" className="w-auto min-w-20 shrink-0 tabular-nums">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {limitOptions.map((n) => (
                <SelectItem key={n} value={String(n)}>
                  {n}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </label>
      )}
      <div className="ml-auto flex items-center gap-1">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          icon
          aria-label={t('ui.prev')}
          disabled={page <= 1}
          onClick={onPrev}
        >
          <ChevronLeft className="size-4" aria-hidden />
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          icon
          aria-label={t('ui.next')}
          disabled={!nextCursor}
          onClick={() => nextCursor && onNext(nextCursor)}
        >
          <ChevronRight className="size-4" aria-hidden />
        </Button>
      </div>
    </div>
  )
}
