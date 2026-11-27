import type { ComponentProps } from 'react';
import { ChevronDown } from 'lucide-react';
import { cn } from '../../lib/utils';
import { FIELD_SIZE, type ControlSize } from './control-size';

const FIELD =
  'w-full min-w-0 rounded-xl border border-input bg-background py-2 transition-[color,box-shadow,border-color] outline-none placeholder:text-muted-foreground/70 hover:border-ring/50 focus-visible:border-ring focus-visible:ring-4 focus-visible:ring-ring/15 disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-4 aria-invalid:ring-destructive/15 dark:bg-input/30';

export function Input({ className, size = 'lg', ...props }: Omit<ComponentProps<'input'>, 'size'> & { size?: ControlSize }) {
  return <input data-slot="input" className={cn(FIELD, FIELD_SIZE[size], className)} {...props} />;
}

export function Textarea({ className, ...props }: ComponentProps<'textarea'>) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(FIELD, 'min-h-24 px-3.5 py-2.5 text-base md:text-sm', className)}
      {...props}
    />
  );
}

/**
 * A native <select> dressed as StudentHub's select trigger. Native on
 * purpose: it is keyboard and screen-reader friendly out of the box and uses
 * the phone's own picker at 375px.
 */
export function NativeSelect({
  className,
  size = 'lg',
  children,
  ...props
}: Omit<ComponentProps<'select'>, 'size'> & { size?: ControlSize }) {
  return (
    <div className={cn('relative w-full min-w-0', className)}>
      <select
        data-slot="select"
        className={cn(FIELD, FIELD_SIZE[size], 'cursor-pointer appearance-none pr-9 dark:[&>option]:bg-popover')}
        {...props}
      >
        {children}
      </select>
      <ChevronDown
        className="pointer-events-none absolute top-1/2 right-3 size-4 -translate-y-1/2 text-muted-foreground"
        aria-hidden
      />
    </div>
  );
}

export function Label({ className, ...props }: ComponentProps<'label'>) {
  return (
    <label data-slot="label" className={cn('text-sm leading-none font-medium select-none', className)} {...props} />
  );
}

/** Native checkbox in the system's colors (accent-color) with a visible focus ring. */
export function Checkbox({ className, ...props }: Omit<ComponentProps<'input'>, 'type'>) {
  return (
    <input
      type="checkbox"
      className={cn(
        'size-4 shrink-0 cursor-pointer rounded-md accent-primary outline-none focus-visible:ring-4 focus-visible:ring-ring/20',
        className,
      )}
      {...props}
    />
  );
}

export function Radio({ className, ...props }: Omit<ComponentProps<'input'>, 'type'>) {
  return (
    <input
      type="radio"
      className={cn(
        'size-4 shrink-0 cursor-pointer accent-primary outline-none focus-visible:ring-4 focus-visible:ring-ring/20',
        className,
      )}
      {...props}
    />
  );
}
