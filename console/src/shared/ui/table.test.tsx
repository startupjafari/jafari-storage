import { describe, expect, it, vi } from 'vitest'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { setLocale } from 'shared/i18n'
import { TablePagination, TableSkeletonRows, nextSort, pageItems, sortRows } from './table'

// We use the real ru strings, not stubs: the test also catches a missing key.
function renderPagination(props: {
  page: number
  total: number
  limit: number
  onPageChange?: (page: number) => void
  limitOptions?: readonly number[]
  onLimitChange?: (limit: number) => void
}) {
  const onPageChange = props.onPageChange ?? vi.fn()
  setLocale('ru', false)
  render(<TablePagination {...props} onPageChange={onPageChange} />)
  return { onPageChange }
}

describe('pageItems', () => {
  it('few pages: all numbers in a row', () => {
    expect(pageItems(1, 4)).toEqual([1, 2, 3, 4])
  })

  it('many pages: the first, a window around the current, the last, and gaps', () => {
    expect(pageItems(7, 20)).toEqual([1, 'gap', 6, 7, 8, 'gap', 20])
  })

  it('near the edges the gap is on one side only', () => {
    expect(pageItems(2, 20)).toEqual([1, 2, 3, 'gap', 20])
    expect(pageItems(20, 20)).toEqual([1, 'gap', 19, 20])
  })

  it('one page: one number, no duplicates', () => {
    expect(pageItems(1, 1)).toEqual([1])
  })
})

describe('nextSort', () => {
  it('a new column sorts ascending', () => {
    expect(nextSort(null, 'name')).toEqual({ key: 'name', dir: 'asc' })
    expect(nextSort({ key: 'email', dir: 'desc' }, 'name')).toEqual({ key: 'name', dir: 'asc' })
  })

  it('repeated clicks: asc → desc → no sorting', () => {
    expect(nextSort({ key: 'name', dir: 'asc' }, 'name')).toEqual({ key: 'name', dir: 'desc' })
    expect(nextSort({ key: 'name', dir: 'desc' }, 'name')).toBeNull()
  })
})

describe('sortRows', () => {
  const rows = [
    { id: 1, name: 'Группа 10', score: 3, note: '' },
    { id: 2, name: 'Группа 2', score: 10, note: 'есть' },
    { id: 3, name: 'Абишев', score: 1, note: null },
  ]
  const value = (r: (typeof rows)[number], key: string): unknown =>
    key === 'name' ? r.name : key === 'score' ? r.score : r.note

  it('without sorting returns the original order as the same array', () => {
    expect(sortRows(rows, null, value)).toBe(rows)
  })

  it('numbers compare as numbers, not as strings', () => {
    expect(sortRows(rows, { key: 'score', dir: 'asc' }, value).map((r) => r.id)).toEqual([3, 1, 2])
  })

  it('strings account for embedded numbers: group 2 comes before group 10', () => {
    expect(sortRows(rows, { key: 'name', dir: 'asc' }, value).map((r) => r.id)).toEqual([3, 2, 1])
  })

  it('the desc direction reverses the order', () => {
    expect(sortRows(rows, { key: 'score', dir: 'desc' }, value).map((r) => r.id)).toEqual([2, 1, 3])
  })

  it('empty values go last in either direction', () => {
    expect(sortRows(rows, { key: 'note', dir: 'asc' }, value).map((r) => r.id)).toEqual([2, 1, 3])
    expect(sortRows(rows, { key: 'note', dir: 'desc' }, value)[0]!.id).toBe(2)
  })

  it('the source array is not mutated', () => {
    const copy = [...rows]
    sortRows(rows, { key: 'score', dir: 'asc' }, value)
    expect(rows).toEqual(copy)
  })
})

describe('TablePagination', () => {
  it('computes the page count from total and limit', () => {
    renderPagination({ page: 1, total: 57, limit: 20 })
    expect(screen.getByText('57 строк · Страница 1 из 3')).toBeInTheDocument()
  })

  it('on the first page "back" is unavailable, on the last "forward" is', () => {
    renderPagination({ page: 1, total: 40, limit: 20 })
    expect(screen.getByRole('button', { name: 'Предыдущая страница' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Следующая страница' })).toBeEnabled()
  })

  it('the "forward" arrow moves to the next page', async () => {
    const user = userEvent.setup()
    const { onPageChange } = renderPagination({ page: 2, total: 100, limit: 20 })

    await user.click(screen.getByRole('button', { name: 'Следующая страница' }))
    expect(onPageChange).toHaveBeenCalledExactlyOnceWith(3)
  })

  it('a page beyond the selection is clamped to the last one', () => {
    // This happens after a filter is narrowed: the page in state stayed the same.
    const { onPageChange } = renderPagination({ page: 9, total: 57, limit: 20 })
    expect(screen.getByText('57 строк · Страница 3 из 3')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Следующая страница' })).toBeDisabled()
    // The screen itself is moved there too: otherwise the request goes for a nonexistent page,
    // and the table above the footer is empty.
    expect(onPageChange).toHaveBeenCalledWith(3)
  })

  it('while the total is unknown (total 0), leaves the page alone', () => {
    const { onPageChange } = renderPagination({ page: 4, total: 0, limit: 20 })
    expect(onPageChange).not.toHaveBeenCalled()
  })

  it('a page number opens exactly that page, the current one is marked aria-current', async () => {
    const user = userEvent.setup()
    const { onPageChange } = renderPagination({ page: 2, total: 100, limit: 20 })

    expect(screen.getByRole('button', { name: 'Страница 2' })).toHaveAttribute(
      'aria-current',
      'page',
    )
    await user.click(screen.getByRole('button', { name: 'Страница 5' }))
    expect(onPageChange).toHaveBeenCalledExactlyOnceWith(5)
  })

  it('page size is shown as a selector only if options are passed', () => {
    setLocale('ru', false)
    const { unmount } = render(
      <TablePagination page={1} total={57} limit={20} onPageChange={vi.fn()} />,
    )
    expect(screen.queryByText('На странице')).not.toBeInTheDocument()
    unmount()

    renderPagination({
      page: 1,
      total: 57,
      limit: 100,
      limitOptions: [20, 100, 150, 200],
      onLimitChange: vi.fn(),
    })
    expect(screen.getByText('На странице')).toBeInTheDocument()
    // The selected size is visible on the selector button, and with 100 rows there is one page.
    expect(screen.getByRole('combobox')).toHaveTextContent('100')
    expect(screen.getByText('57 строк · Страница 1 из 1')).toBeInTheDocument()
  })

  it('an empty selection reads "1 of 1", not "0 of 0"', () => {
    renderPagination({ page: 1, total: 0, limit: 20 })
    expect(screen.getByText('0 строк · Страница 1 из 1')).toBeInTheDocument()
  })
})

// ── Row skeleton ─────────────────────────────────────────────────────────────

const TABLE_H = 800
const HEAD_H = 40
const ROW_H = 33

/**
 * jsdom doesn't compute layout: all sizes are zero. We stub exactly the metrics the skeleton
 * reads and reproduce the broken state: `tbody` has zero height (in `Table fill` mode the body
 * is a flex item, and before the parent's layout this is a real value), while the table is
 * already stretched by the card. While the count was based on `tbody`, the skeleton stuck at
 * eight rows and left emptiness below it.
 */
function stubLayout(): () => void {
  const offset = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight')
  const client = Object.getOwnPropertyDescriptor(Element.prototype, 'clientHeight')
  const observer = globalThis.ResizeObserver
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
    configurable: true,
    get(this: HTMLElement) {
      if (this.tagName === 'TR') return ROW_H
      if (this.tagName === 'THEAD') return HEAD_H
      return 0
    },
  })
  Object.defineProperty(Element.prototype, 'clientHeight', {
    configurable: true,
    get(this: Element) {
      return this.tagName === 'TABLE' ? TABLE_H : 0
    },
  })
  globalThis.ResizeObserver = class {
    observe(): void {}
    unobserve(): void {}
    disconnect(): void {}
  } as unknown as typeof ResizeObserver
  return () => {
    if (offset) Object.defineProperty(HTMLElement.prototype, 'offsetHeight', offset)
    if (client) Object.defineProperty(Element.prototype, 'clientHeight', client)
    globalThis.ResizeObserver = observer
  }
}

describe('TableSkeletonRows', () => {
  it('fills the whole table height with rows, not just the first eight', () => {
    const restore = stubLayout()
    try {
      const { container } = render(
        <table>
          <thead>
            <tr>
              <th>Название</th>
            </tr>
          </thead>
          <tbody>
            <TableSkeletonRows columns={3} />
          </tbody>
        </table>,
      )
      // Free height is the table minus the header; a row fits whole or not at all.
      const expected = Math.floor((TABLE_H - HEAD_H) / ROW_H)
      expect(expected).toBeGreaterThan(8)
      expect(container.querySelectorAll('tbody > tr')).toHaveLength(expected)
    } finally {
      restore()
    }
  })

  it('there are exactly as many cells as columns set, and the columns do not drift apart', () => {
    const restore = stubLayout()
    try {
      const { container } = render(
        <table>
          <tbody>
            <TableSkeletonRows columns={['', undefined, 'hidden md:table-cell']} />
          </tbody>
        </table>,
      )
      const firstRow = container.querySelector('tbody > tr')
      expect(firstRow?.querySelectorAll('td')).toHaveLength(3)
      // The column's visibility class reaches the skeleton cell: while loading there must be
      // no more cells than in the header.
      expect(firstRow?.querySelectorAll('td')[2]).toHaveClass('hidden')
    } finally {
      restore()
    }
  })
})
