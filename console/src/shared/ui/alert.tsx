import type { ComponentProps, ReactNode } from 'react'
import { cva, type VariantProps } from 'class-variance-authority'
import { CircleAlert, CircleCheck, Info, TriangleAlert } from 'lucide-react'
import { cn } from 'shared/lib/utils'

const alertVariants = cva(
  'flex items-start gap-3 rounded-xl px-4 py-3 text-sm [&>svg]:mt-0.5 [&>svg]:size-4 [&>svg]:shrink-0',
  {
    variants: {
      variant: {
        info: 'bg-info/10 text-foreground [&>svg]:text-info',
        success: 'bg-success/10 text-foreground [&>svg]:text-success',
        warning: 'bg-warning/15 text-foreground [&>svg]:text-warning',
        destructive: 'bg-destructive/10 text-foreground [&>svg]:text-destructive',
        muted: 'bg-muted/60 text-muted-foreground [&>svg]:text-muted-foreground',
      },
    },
    defaultVariants: { variant: 'info' },
  },
)

const ICONS = {
  info: Info,
  success: CircleCheck,
  warning: TriangleAlert,
  destructive: CircleAlert,
  muted: Info,
}

/** A lasting status in the flow of the page (not an answer to a click). */
export function Alert({
  variant = 'info',
  title,
  children,
  action,
  className,
  ...props
}: Omit<ComponentProps<'div'>, 'title'> &
  VariantProps<typeof alertVariants> & { title?: ReactNode; action?: ReactNode }) {
  const Icon = ICONS[variant ?? 'info']
  return (
    <div data-slot="alert" className={cn(alertVariants({ variant }), className)} {...props}>
      <Icon aria-hidden />
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        {title && <p className="font-medium">{title}</p>}
        {children && <div className={cn(title && 'text-muted-foreground')}>{children}</div>}
      </div>
      {action && <div className="shrink-0 self-center">{action}</div>}
    </div>
  )
}
