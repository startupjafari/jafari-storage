import type { ReactNode } from 'react';
import { cn } from 'shared/lib/utils';
import { Label } from './label';
import { FieldError } from './field-error';

/**
 * A form field in StudentHub's layout (DESIGN_SYSTEM §10.3): a `flex flex-col gap-2`
 * column of `Label` → control → hint → `FieldError`. With the label first, an error moves
 * up into the label's row on the right (the `[data-field-error]` rule in styles.css), so
 * the form never changes height. The control carries `aria-invalid` (and may point at
 * `errorId` with `aria-describedby`).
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
  id?: string;
  label: ReactNode;
  hint?: ReactNode;
  error?: ReactNode;
  errorId?: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <div className={cn('flex min-w-0 flex-col gap-2', className)}>
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
      <FieldError id={errorId}>{error}</FieldError>
    </div>
  );
}
