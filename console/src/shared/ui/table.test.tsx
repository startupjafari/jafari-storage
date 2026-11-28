import { describe, expect, it, vi } from 'vitest'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { setLocale } from 'shared/i18n'
import { TablePagination, TableSkeletonRows, nextSort, pageItems, sortRows } from './table'

// Берём настоящие ru-строки, а не заглушки: тест заодно ловит пропавший ключ.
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
  it('мало страниц — все номера подряд', () => {
    expect(pageItems(1, 4)).toEqual([1, 2, 3, 4])
  })

  it('много страниц — первая, окно вокруг текущей, последняя и пропуски', () => {
    expect(pageItems(7, 20)).toEqual([1, 'gap', 6, 7, 8, 'gap', 20])
  })

  it('у краёв пропуск только с одной стороны', () => {
    expect(pageItems(2, 20)).toEqual([1, 2, 3, 'gap', 20])
    expect(pageItems(20, 20)).toEqual([1, 'gap', 19, 20])
  })

  it('одна страница — один номер, без дублей', () => {
    expect(pageItems(1, 1)).toEqual([1])
  })
})

describe('nextSort', () => {
  it('новая колонка сортируется по возрастанию', () => {
    expect(nextSort(null, 'name')).toEqual({ key: 'name', dir: 'asc' })
    expect(nextSort({ key: 'email', dir: 'desc' }, 'name')).toEqual({ key: 'name', dir: 'asc' })
  })

  it('повторные клики: asc → desc → без сортировки', () => {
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

  it('без сортировки возвращает исходный порядок тем же массивом', () => {
    expect(sortRows(rows, null, value)).toBe(rows)
  })

  it('числа сравниваются как числа, а не как строки', () => {
    expect(sortRows(rows, { key: 'score', dir: 'asc' }, value).map((r) => r.id)).toEqual([3, 1, 2])
  })

  it('строки — с учётом чисел внутри: «Группа 2» раньше «Группа 10»', () => {
    expect(sortRows(rows, { key: 'name', dir: 'asc' }, value).map((r) => r.id)).toEqual([3, 2, 1])
  })

  it('направление desc переворачивает порядок', () => {
    expect(sortRows(rows, { key: 'score', dir: 'desc' }, value).map((r) => r.id)).toEqual([2, 1, 3])
  })

  it('пустые значения уходят в конец при любом направлении', () => {
    expect(sortRows(rows, { key: 'note', dir: 'asc' }, value).map((r) => r.id)).toEqual([2, 1, 3])
    expect(sortRows(rows, { key: 'note', dir: 'desc' }, value)[0]!.id).toBe(2)
  })

  it('исходный массив не мутируется', () => {
    const copy = [...rows]
    sortRows(rows, { key: 'score', dir: 'asc' }, value)
    expect(rows).toEqual(copy)
  })
})

describe('TablePagination', () => {
  it('считает число страниц по total и limit', () => {
    renderPagination({ page: 1, total: 57, limit: 20 })
    expect(screen.getByText('57 строк · Страница 1 из 3')).toBeInTheDocument()
  })

  it('на первой странице «назад» недоступна, на последней — «вперёд»', () => {
    renderPagination({ page: 1, total: 40, limit: 20 })
    expect(screen.getByRole('button', { name: 'Предыдущая страница' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Следующая страница' })).toBeEnabled()
  })

  it('стрелка «вперёд» переводит на следующую страницу', async () => {
    const user = userEvent.setup()
    const { onPageChange } = renderPagination({ page: 2, total: 100, limit: 20 })

    await user.click(screen.getByRole('button', { name: 'Следующая страница' }))
    expect(onPageChange).toHaveBeenCalledExactlyOnceWith(3)
  })

  it('страница за пределами выборки прижимается к последней', () => {
    // Так бывает после сужения фильтра: страница в состоянии осталась прежней.
    const { onPageChange } = renderPagination({ page: 9, total: 57, limit: 20 })
    expect(screen.getByText('57 строк · Страница 3 из 3')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Следующая страница' })).toBeDisabled()
    // И сам экран переводится туда: иначе запрос уходит за несуществующей страницей, и
    // таблица над подвалом пуста.
    expect(onPageChange).toHaveBeenCalledWith(3)
  })

  it('пока итог неизвестен (total 0), страницу не трогает', () => {
    const { onPageChange } = renderPagination({ page: 4, total: 0, limit: 20 })
    expect(onPageChange).not.toHaveBeenCalled()
  })

  it('номер страницы открывает именно её, текущая помечена aria-current', async () => {
    const user = userEvent.setup()
    const { onPageChange } = renderPagination({ page: 2, total: 100, limit: 20 })

    expect(screen.getByRole('button', { name: 'Страница 2' })).toHaveAttribute(
      'aria-current',
      'page',
    )
    await user.click(screen.getByRole('button', { name: 'Страница 5' }))
    expect(onPageChange).toHaveBeenCalledExactlyOnceWith(5)
  })

  it('размер страницы показан селектором, только если варианты переданы', () => {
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
    // Выбранный размер виден на кнопке селектора, а страниц при 100 строках — одна.
    expect(screen.getByRole('combobox')).toHaveTextContent('100')
    expect(screen.getByText('57 строк · Страница 1 из 1')).toBeInTheDocument()
  })

  it('пустая выборка — «1 из 1», а не «0 из 0»', () => {
    renderPagination({ page: 1, total: 0, limit: 20 })
    expect(screen.getByText('0 строк · Страница 1 из 1')).toBeInTheDocument()
  })
})

// ── Скелетон строк ───────────────────────────────────────────────────────────

const TABLE_H = 800
const HEAD_H = 40
const ROW_H = 33

/**
 * jsdom не считает раскладку: все размеры нулевые. Подменяем ровно те метрики,
 * которые читает скелетон, и воспроизводим сломанное состояние: у `tbody` высота
 * нулевая (в режиме `Table fill` тело — flex-элемент, и до раскладки родителя это
 * реальное значение), а таблица уже растянута карточкой. Пока счёт шёл по `tbody`,
 * скелетон залипал на восьми строках и оставлял под собой пустоту.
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
  it('заполняет строками всю высоту таблицы, а не первые восемь', () => {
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
      // Свободная высота — таблица минус шапка; строка целиком или её нет.
      const expected = Math.floor((TABLE_H - HEAD_H) / ROW_H)
      expect(expected).toBeGreaterThan(8)
      expect(container.querySelectorAll('tbody > tr')).toHaveLength(expected)
    } finally {
      restore()
    }
  })

  it('строк ровно столько, сколько колонок задано, и колонки не разъезжаются', () => {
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
      // Класс видимости колонки доезжает до ячейки скелетона: во время загрузки
      // ячеек не должно быть больше, чем в шапке.
      expect(firstRow?.querySelectorAll('td')[2]).toHaveClass('hidden')
    } finally {
      restore()
    }
  })
})
