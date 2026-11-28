import type { ComponentProps, ReactNode } from 'react';
import { Dialog as SheetPrimitive } from 'radix-ui';
import { cn } from 'shared/lib/utils';

export const Sheet = SheetPrimitive.Root;
export const SheetClose = SheetPrimitive.Close;

/** A panel sliding in from the left (mobile navigation). */
export function SheetContent({
  className,
  children,
  title,
  ...props
}: Omit<ComponentProps<typeof SheetPrimitive.Content>, 'title'> & { title: ReactNode }) {
  return (
    <SheetPrimitive.Portal>
      <SheetPrimitive.Overlay className="fixed inset-0 z-[190] bg-overlay/30 backdrop-blur-[2px] data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:duration-(--motion-panel) data-[state=closed]:animate-out data-[state=closed]:fade-out-0" />
      <SheetPrimitive.Content
        aria-describedby={undefined}
        className={cn(
          'fixed inset-y-0 left-0 z-[200] flex h-dvh w-[min(20rem,calc(100%-3rem))] flex-col border-r border-sidebar-border bg-sidebar text-sidebar-foreground outline-none data-[state=open]:animate-in data-[state=open]:slide-in-from-left data-[state=open]:duration-(--motion-panel) data-[state=closed]:animate-out data-[state=closed]:slide-out-to-left',
          className,
        )}
        {...props}
      >
        <SheetPrimitive.Title className="sr-only">{title}</SheetPrimitive.Title>
        {children}
      </SheetPrimitive.Content>
    </SheetPrimitive.Portal>
  );
}
