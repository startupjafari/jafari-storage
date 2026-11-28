import * as React from 'react'

import { cn } from 'shared/lib/utils'
import { AREA_SIZE, type ControlSize } from './control-size'

// System textarea in the style of Input: the same rounding, borders, hover and "breathing"
// blue focus. The size from the shared control scale sets the minimum height and padding,
// after that the height grows with the content (rows/className), without blocking resizing.
function Textarea({
  className,
  size = 'md',
  ...props
}: React.ComponentProps<'textarea'> & { size?: ControlSize }) {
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
