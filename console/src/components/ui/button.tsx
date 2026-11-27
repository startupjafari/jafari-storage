import type { ComponentProps } from 'react';
import { cva, type VariantProps } from 'class-variance-authority';
import { Slot } from 'radix-ui';
import { LoaderCircle } from 'lucide-react';
import { cn } from '../../lib/utils';
import { CONTROL_SIZE, CONTROL_SQUARE, type ControlSize } from './control-size';

// StudentHub's button: rounded-xl, a soft "breathing" focus ring, instant
// press feedback (transform is not transitioned).
export const buttonVariants = cva(
  "inline-flex shrink-0 cursor-pointer items-center justify-center gap-2 rounded-xl text-sm font-medium whitespace-nowrap transition-[color,background-color,border-color,box-shadow,opacity] duration-150 outline-none select-none focus-visible:ring-4 focus-visible:ring-ring/20 active:translate-y-px disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
  {
    variants: {
      variant: {
        default: 'bg-primary text-primary-foreground hover:bg-primary/90',
        outline:
          'border border-input bg-background hover:border-ring/50 hover:bg-muted hover:text-foreground aria-expanded:bg-muted dark:bg-input/30 dark:hover:bg-input/50',
        secondary: 'bg-secondary text-secondary-foreground hover:bg-secondary/80',
        ghost: 'hover:bg-muted hover:text-foreground aria-expanded:bg-muted',
        destructive: 'bg-destructive/10 text-destructive hover:bg-destructive/20 focus-visible:ring-destructive/20',
        link: 'h-auto px-0 text-primary underline-offset-4 hover:text-primary/70 hover:underline',
      },
      size: CONTROL_SIZE,
    },
    defaultVariants: { variant: 'default', size: 'lg' },
  },
);

export type ButtonProps = ComponentProps<'button'> &
  Omit<VariantProps<typeof buttonVariants>, 'size'> & {
    size?: ControlSize;
    /** Square icon button of the chosen height. Needs an aria-label. */
    icon?: boolean;
    asChild?: boolean;
    /** Request in flight: the label is replaced by a spinner, the width is kept. */
    loading?: boolean;
  };

export function Button({
  className,
  variant = 'default',
  size = 'lg',
  icon = false,
  asChild = false,
  loading = false,
  disabled,
  children,
  type,
  ...props
}: ButtonProps) {
  const Comp = asChild ? Slot.Root : 'button';
  const isLoading = loading && !asChild;
  return (
    <Comp
      data-slot="button"
      type={asChild ? undefined : (type ?? 'button')}
      className={cn(
        buttonVariants({ variant, size }),
        variant === 'link' && 'h-auto px-0',
        icon && CONTROL_SQUARE[size],
        isLoading && 'pointer-events-none bg-muted text-muted-foreground hover:bg-muted disabled:opacity-80',
        className,
      )}
      disabled={asChild ? undefined : disabled || isLoading}
      aria-busy={isLoading || undefined}
      {...props}
    >
      {isLoading ? (
        <span className="grid place-items-center">
          <span className="invisible col-start-1 row-start-1 inline-flex items-center gap-2">{children}</span>
          <LoaderCircle className="col-start-1 row-start-1 size-4 animate-spin" aria-hidden />
        </span>
      ) : (
        children
      )}
    </Comp>
  );
}
