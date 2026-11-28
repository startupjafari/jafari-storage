import type { ComponentProps } from 'react'
import { Tabs as TabsPrimitive } from 'radix-ui'
import { useScrollRow } from 'shared/lib/use-scroll-row'
import { cn } from 'shared/lib/utils'

// StudentHub's Tabs (shared/ui/tabs.tsx, radix-ui), in the same visual language as
// SegmentedTabs: a visible track `bg-muted/50` and a raised active tab `bg-background`.
// On phones the tab list scrolls.
const Tabs = TabsPrimitive.Root

function TabsList({ className, style, ...props }: ComponentProps<typeof TabsPrimitive.List>) {
  // A long tab list drags with the mouse, fades at its edges and knows it scrolls
  // (lib/use-scroll-row). Touch scrolling is native.
  const row = useScrollRow<HTMLDivElement>()
  return (
    <TabsPrimitive.List
      data-slot="tabs-list"
      className={cn(
        'inline-flex w-full items-center gap-1 overflow-x-auto rounded-2xl border border-border bg-muted/50 p-1 text-muted-foreground [scrollbar-width:none] sm:w-auto lg:rounded-xl [&::-webkit-scrollbar]:hidden',
        row.overflowing && 'cursor-grab',
        row.dragging && 'cursor-grabbing select-none',
        className,
      )}
      style={{ maskImage: row.fadeMask, WebkitMaskImage: row.fadeMask, ...style }}
      {...props}
      ref={row.ref}
    />
  )
}

function TabsTrigger({ className, ...props }: ComponentProps<typeof TabsPrimitive.Trigger>) {
  return (
    <TabsPrimitive.Trigger
      data-slot="tabs-trigger"
      className={cn(
        'inline-flex min-h-11 flex-1 cursor-pointer items-center justify-center gap-1.5 rounded-xl px-3.5 text-sm lg:min-h-8 lg:rounded-lg lg:px-3 font-medium whitespace-nowrap transition-[color,background-color] outline-none select-none hover:text-foreground focus-visible:ring-4 focus-visible:ring-ring/20 disabled:pointer-events-none disabled:opacity-50 data-[state=active]:bg-background data-[state=active]:text-foreground data-[state=active]:shadow-sm sm:flex-none',
        className,
      )}
      {...props}
    />
  )
}

function TabsContent({ className, ...props }: ComponentProps<typeof TabsPrimitive.Content>) {
  return (
    <TabsPrimitive.Content
      data-slot="tabs-content"
      className={cn('mt-4 outline-none', className)}
      {...props}
    />
  )
}

export { Tabs, TabsList, TabsTrigger, TabsContent }
