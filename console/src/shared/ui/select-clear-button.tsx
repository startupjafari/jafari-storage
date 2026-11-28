import { X } from 'lucide-react'
import { cn } from '../lib/utils'
import type { ControlSize } from './control-size'

// The cross sits over the space the trigger leaves empty before the chevron
// (`SelectClearSlot`): right offset = the field's horizontal padding + chevron + gap −
// half the difference between the cross and slot sizes.
const RIGHT: Record<ControlSize, string> = {
  sm: 'right-7',
  md: 'right-7',
  lg: 'right-[1.875rem]',
  xl: 'right-[1.875rem]',
}

/**
 * The "Clear" button of a select is a separate button next to the trigger, not an element inside
 * it.
 *
 * It used to be a `<span role="button" tabIndex={-1}>` inside a `<button>`: it couldn't be reached
 * from the keyboard, and a nested interactive role inside a button is invalid markup, which
 * screen readers read as a single button. The parent must be `relative`.
 */
export function SelectClearButton({
  size,
  label,
  onClear,
}: {
  size: ControlSize
  label: string
  onClear: () => void
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      onClick={onClear}
      className={cn(
        'absolute top-1/2 flex size-6 -translate-y-1/2 cursor-pointer items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/40',
        RIGHT[size],
      )}
    >
      <X className="size-4" aria-hidden />
    </button>
  )
}

/** Empty space for the cross inside the trigger: the label doesn't run under it. */
export function SelectClearSlot() {
  return <span className="size-4 shrink-0" aria-hidden />
}
