import type { ReactNode } from 'react';
import { cn } from '../../lib/utils';
import { Label } from './input';

/**
 * A form field: label, control, optional hint and error. The error reads as
 * an alert and the control should carry `aria-invalid` + `aria-describedby`.
 */
export function Field({
  id,
  label,
  hint,
  error,
  errorId,
  className,
  children,
}: {
  id: string;
  label: ReactNode;
  hint?: ReactNode;
  error?: string | null;
  errorId?: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <div className={cn('flex min-w-0 flex-col gap-2', className)}>
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
      {error && (
        <p id={errorId} role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
    </div>
  );
}

/** A group of radios or checkboxes with a visible legend. */
export function Fieldset({
  legend,
  hint,
  className,
  children,
}: {
  legend: ReactNode;
  hint?: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  return (
    <fieldset className={cn('flex min-w-0 flex-col gap-2', className)}>
      <legend className="mb-2 text-sm leading-none font-medium">{legend}</legend>
      {hint && <p className="-mt-1 text-xs text-muted-foreground">{hint}</p>}
      {children}
    </fieldset>
  );
}

/** A selectable row for radios and checkboxes: the whole row is the label. */
export function ChoiceRow({ checked, children, className }: { checked: boolean; children: ReactNode; className?: string }) {
  return (
    <label
      className={cn(
        'flex cursor-pointer items-start gap-3 rounded-xl border px-3.5 py-3 text-sm transition-colors hover:bg-muted/40 has-[input:focus-visible]:ring-4 has-[input:focus-visible]:ring-ring/20 [&>input]:mt-0.5',
        checked ? 'border-primary/50 bg-primary/5' : 'border-border',
        className,
      )}
    >
      {children}
    </label>
  );
}
