import type { ComponentProps } from 'react'
import { Checkbox as CheckboxPrimitive } from 'radix-ui'
import { Check } from 'lucide-react'
import { cn } from 'shared/lib/utils'

// StudentHub's checkbox (shared/ui/checkbox.tsx, radix-ui): a rounded square, blue fill
// when checked, the same soft focus ring as Input/Select. Controlled via
// checked/onCheckedChange.
//
// The root and the visible box are different elements: the box stays 20×20 while the
// root that takes the press is 28×28 (WCAG 2.5.8 asks for 24×24). A negative margin
// cancels the extra, so in the flow the checkbox still takes 20px.
function Checkbox({ className, ...props }: ComponentProps<typeof CheckboxPrimitive.Root>) {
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
