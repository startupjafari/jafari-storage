import * as React from 'react'
import { Checkbox as CheckboxPrimitive } from 'radix-ui'
import { Check } from 'lucide-react'

import { cn } from 'shared/lib/utils'

// System checkbox (radix-ui): a rounded square, blue fill when checked,
// soft focus ring in the style of Input/Select. Controlled via checked/onCheckedChange.
//
// The root and the visible square are different elements. The square stays 20×20, while the
// root is 28×28 for pressing: a 20px target is below the WCAG 2.5.8 minimum (24×24) and hard to
// hit on a phone. The extra size is offset by a negative outer margin, so the checkbox still
// takes the same 20px in the flow and form layout doesn't change. The square itself must not
// grow — that changes the control's visual weight in every form at once (DESIGN_SYSTEM §13:
// grow the hit area with padding).
function Checkbox({ className, ...props }: React.ComponentProps<typeof CheckboxPrimitive.Root>) {
  return (
    <CheckboxPrimitive.Root
      data-slot="checkbox"
      className={cn(
        'group peer -m-1 inline-flex size-7 shrink-0 cursor-pointer items-center justify-center p-1 outline-none disabled:cursor-not-allowed disabled:opacity-50',
        className,
      )}
      {...props}
    >
      <span
        data-slot="checkbox-box"
        className="flex size-5 items-center justify-center rounded-md border border-input bg-background text-primary-foreground transition-[color,box-shadow,border-color] group-hover:border-ring/50 group-focus-visible:border-ring group-focus-visible:ring-4 group-focus-visible:ring-ring/15 group-data-[state=checked]:border-primary group-data-[state=checked]:bg-primary group-aria-invalid:border-destructive group-aria-invalid:ring-4 group-aria-invalid:ring-destructive/15 dark:bg-input/30"
      >
        <CheckboxPrimitive.Indicator
          data-slot="checkbox-indicator"
          className="flex items-center justify-center text-current"
        >
          <Check className="size-3.5" strokeWidth={3} aria-hidden />
        </CheckboxPrimitive.Indicator>
      </span>
    </CheckboxPrimitive.Root>
  )
}

export { Checkbox }
