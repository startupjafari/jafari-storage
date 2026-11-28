import { cn } from '../lib/utils'

// StudentHub's settings switch (widgets/account-settings: `ToggleSwitch`), lifted into
// shared/ui as DESIGN_SYSTEM §9 "What the system lacks" asks for the second use: here the
// access keys, backends and the account settings all need it. An on/off state that applies
// at once; `role="switch"` + `aria-checked`, the name from `label`.
export function ToggleSwitch({
  checked,
  onChange,
  disabled,
  label,
  className,
}: {
  checked: boolean
  onChange: (value: boolean) => void
  disabled?: boolean
  label: string
  className?: string
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cn(
        'relative h-6 w-11 shrink-0 rounded-full outline-none transition-colors focus-visible:ring-4 focus-visible:ring-ring/25 disabled:cursor-not-allowed disabled:opacity-50',
        checked ? 'bg-primary' : 'bg-muted',
        className,
      )}
    >
      <span
        className={cn(
          'absolute top-0.5 left-0.5 size-5 rounded-full bg-background ring-1 ring-border transition-transform motion-reduce:transition-none',
          checked && 'translate-x-5',
        )}
      />
    </button>
  )
}
