import type { ComponentProps } from 'react'
import { cn } from 'shared/lib/utils'
import { AREA_SIZE, type ControlSize } from './control-size'

// StudentHub's textarea (shared/ui/textarea.tsx), styled as Input: the same radius,
// border, hover and focus. The size sets the minimum height and padding; the height then
// grows with rows/className without getting in the way of resizing.
function Textarea({
  className,
  size = 'md',
  ...props
}: ComponentProps<'textarea'> & { size?: ControlSize }) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(
        'w-full min-w-0 rounded-xl border border-input bg-background transition-[color,box-shadow,border-color] outline-none placeholder:text-muted-foreground/70 hover:border-ring/50 focus-visible:border-ring focus-visible:ring-4 focus-visible:ring-ring/15 disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-4 aria-invalid:ring-destructive/15 dark:bg-input/30 dark:disabled:bg-input/60',
        AREA_SIZE[size],
        className,
      )}
      {...props}
    />
  )
}

export { Textarea }
