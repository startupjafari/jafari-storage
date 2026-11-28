import {
  Boxes,
  KeyRound,
  LayoutDashboard,
  ListChecks,
  ScrollText,
  Search,
  ServerCog,
  ShieldCheck,
  UserCog,
  Users,
  type LucideIcon,
} from 'lucide-react'
import { hasPermission, type AdminPermission } from 'entities/session'
import type { Key } from 'shared/i18n'

// The console's navigation, in StudentHub's model (widgets/app-shell/model/nav.ts): items
// with an icon, grouped into sections with a heading, and sections with pages of their own
// that unfold under their row. What an identity may open decides which items it gets —
// the server still checks every request.

/** A page inside an unfolding section. */
export interface NavLeaf {
  key: Key
  href: string
  exact?: boolean
  /** Hidden without this permission. */
  permission?: AdminPermission
}

export interface NavItem {
  key: Key
  href: string
  icon: LucideIcon
  exact?: boolean
  /** The section heading (`nav.group*`); sections show headings when there are two or more. */
  group?: Key
  /** Hidden without this permission. */
  permission?: AdminPermission
  /** Pages of the section: the row unfolds a list instead of being a link. */
  children?: NavLeaf[]
}

export const NAV: NavItem[] = [
  { key: 'nav.overview', href: '/', icon: LayoutDashboard, exact: true, permission: 'admin:Read' },
  {
    key: 'nav.buckets',
    href: '/buckets',
    icon: Boxes,
    group: 'nav.groupData',
    permission: 'admin:Read',
  },
  {
    key: 'nav.search',
    href: '/search',
    icon: Search,
    group: 'nav.groupData',
    permission: 'admin:Read',
  },
  {
    key: 'nav.intents',
    href: '/intents',
    icon: ListChecks,
    group: 'nav.groupData',
    permission: 'admin:Read',
  },
  {
    key: 'nav.users',
    href: '/users',
    icon: Users,
    group: 'nav.groupAccess',
    permission: 'admin:Read',
  },
  {
    key: 'nav.accessKeys',
    href: '/access-keys',
    icon: KeyRound,
    group: 'nav.groupAccess',
    permission: 'admin:Read',
  },
  {
    key: 'nav.roles',
    href: '/roles',
    icon: UserCog,
    group: 'nav.groupAccess',
    permission: 'admin:Read',
  },
  {
    key: 'nav.audit',
    href: '/audit',
    icon: ScrollText,
    group: 'nav.groupAccess',
    permission: 'admin:ReadAudit',
  },
  {
    key: 'nav.encryption',
    href: '/encryption',
    icon: ShieldCheck,
    group: 'nav.groupInfrastructure',
    permission: 'admin:Read',
  },
  {
    key: 'nav.placement',
    href: '/cluster',
    icon: ServerCog,
    group: 'nav.groupInfrastructure',
    children: [
      { key: 'nav.cluster', href: '/cluster', permission: 'admin:Read' },
      { key: 'nav.backends', href: '/backends', permission: 'admin:Read' },
      { key: 'nav.migrations', href: '/migrations', permission: 'admin:Read' },
      { key: 'nav.cache', href: '/cache', permission: 'admin:Read' },
    ],
  },
]

/**
 * The navigation an identity gets: items and pages it may open. `permissions` undefined —
 * who is signed in is not known yet — keeps everything, so the menu does not jump for the
 * common case of a full administrator.
 */
export function navFor(permissions: readonly string[] | undefined): NavItem[] {
  if (!permissions) return NAV
  const allowed = (p?: AdminPermission) => !p || hasPermission(permissions, p)
  return NAV.filter((item) => allowed(item.permission))
    .map((item) =>
      item.children
        ? { ...item, children: item.children.filter((c) => allowed(c.permission)) }
        : item,
    )
    .filter((item) => !item.children || item.children.length > 0)
}

export function isNavHrefActive(href: string, pathname: string, exact?: boolean): boolean {
  if (href === '/') return pathname === '/'
  if (exact) return pathname === href
  return pathname === href || pathname.startsWith(`${href}/`)
}

/** Whether an item is active: itself or, for a section, one of its pages. */
export function isNavItemActive(item: NavItem, pathname: string): boolean {
  if (item.children) return item.children.some((c) => isNavHrefActive(c.href, pathname, c.exact))
  return isNavHrefActive(item.href, pathname, item.exact)
}

/** Sections by `group`, in order of first appearance; headings only with two or more groups. */
export function toSections(nav: NavItem[]): { group?: Key; items: NavItem[] }[] {
  const distinct = new Set(nav.map((i) => i.group).filter(Boolean))
  if (distinct.size < 2) return [{ items: nav }]
  const order: (Key | undefined)[] = []
  const byGroup = new Map<Key | undefined, NavItem[]>()
  for (const item of nav) {
    if (!byGroup.has(item.group)) {
      byGroup.set(item.group, [])
      order.push(item.group)
    }
    byGroup.get(item.group)?.push(item)
  }
  return order.map((group) => ({ group, items: byGroup.get(group) ?? [] }))
}
