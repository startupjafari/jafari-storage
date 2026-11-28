import { describe, expect, it, vi } from 'vitest'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { SegmentedTabs, type SegmentedTabItem } from './segmented-tabs'

type Status = 'new' | 'done' | 'all'

const ITEMS: SegmentedTabItem<Status>[] = [
  { value: 'new', label: 'Новые', count: 3 },
  { value: 'done', label: 'Решены' },
  { value: 'all', label: 'Все', count: 0 },
]

describe('SegmentedTabs', () => {
  it('renders a button for each section', () => {
    render(<SegmentedTabs items={ITEMS} value="new" onChange={vi.fn()} aria-label="Жалобы" />)
    expect(screen.getAllByRole('button')).toHaveLength(3)
  })

  it('the active section is marked aria-pressed', () => {
    render(<SegmentedTabs items={ITEMS} value="done" onChange={vi.fn()} />)
    expect(screen.getByRole('button', { name: 'Решены' })).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByRole('button', { name: /Новые/ })).toHaveAttribute('aria-pressed', 'false')
  })

  it('a click passes the section value', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(<SegmentedTabs items={ITEMS} value="new" onChange={onChange} />)
    await user.click(screen.getByRole('button', { name: 'Решены' }))
    expect(onChange).toHaveBeenCalledExactlyOnceWith('done')
  })

  it('the counter is shown only for a non-empty value', () => {
    render(<SegmentedTabs items={ITEMS} value="new" onChange={vi.fn()} />)
    // count: 3 → visible; count: 0 and a missing count → hidden.
    expect(screen.getByRole('button', { name: /^Новые\s?3$/ })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Все' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Решены' })).toBeInTheDocument()
  })

  it('a large counter is capped at 99+', () => {
    render(
      <SegmentedTabs
        items={[{ value: 'new', label: 'Новые', count: 150 }]}
        value="new"
        onChange={vi.fn()}
      />,
    )
    expect(screen.getByRole('button', { name: /^Новые\s?99\+$/ })).toBeInTheDocument()
  })

  it('the group is accessible by name', () => {
    render(<SegmentedTabs items={ITEMS} value="new" onChange={vi.fn()} aria-label="Жалобы" />)
    expect(screen.getByRole('group', { name: 'Жалобы' })).toBeInTheDocument()
  })
})
