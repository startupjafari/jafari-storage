import { cn } from '../lib/utils'

/**
 * A line between groups of menu items. The same as `DropdownMenuSeparator` — for menus
 * built without Radix (row context menus, message menus, "three dots" in headers).
 *
 * Its main place is before dangerous items. A rule for every menu in the product: red
 * actions (delete, block, sign out) go last and are separated by a line, so they aren't
 * reached by an accidental move down the list.
 */
export function MenuSeparator({ className }: { className?: string }) {
  return <div role="separator" className={cn('my-1 h-px shrink-0 bg-border', className)} />
}

/**
 * Splits menu items into regular and dangerous (`danger`), keeping the order within groups.
 * The menu renders `safe` first, then — if both groups are non-empty — `MenuSeparator` and
 * `danger`.
 */
export function splitDanger<T extends { danger?: boolean }>(
  items: T[],
): { safe: T[]; danger: T[] } {
  return {
    safe: items.filter((it) => !it.danger),
    danger: items.filter((it) => it.danger),
  }
}
