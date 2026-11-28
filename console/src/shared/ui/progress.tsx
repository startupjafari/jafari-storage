import * as React from 'react'
import { Progress as ProgressPrimitive } from 'radix-ui'

import { cn } from 'shared/lib/utils'

// Progress indicator (radix-ui): course progress, curriculum credits,
// gradebook completion, attendance. The bar color is set via `indicatorClassName`
// (primary by default; for statuses — bg-success/bg-warning/bg-destructive).
export interface ProgressProps extends React.ComponentProps<typeof ProgressPrimitive.Root> {
  indicatorClassName?: string
}

function Progress({ className, value, indicatorClassName, ...props }: ProgressProps) {
  return (
    <ProgressPrimitive.Root
      data-slot="progress"
      className={cn('relative h-2 w-full overflow-hidden rounded-full bg-muted', className)}
      value={value}
      {...props}
    >
      <ProgressPrimitive.Indicator
        data-slot="progress-indicator"
        className={cn(
          'h-full w-full flex-1 rounded-full bg-primary transition-all',
          indicatorClassName,
        )}
        style={{ transform: `translateX(-${100 - (value ?? 0)}%)` }}
      />
    </ProgressPrimitive.Root>
  )
}

export { Progress }
