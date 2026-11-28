import { useQuery } from '@tanstack/react-query'
import { api, keys } from 'shared/api/endpoints'
import type { IdentityKind, WhoAmI } from 'shared/api/types'
import type { Key } from 'shared/i18n'

/** Admin permissions the console checks before showing an action. */
export type AdminPermission =
  | 'admin:Read'
  | 'admin:ReadAudit'
  | 'admin:ManageAccessKeys'
  | 'admin:ManageCluster'
  | 'admin:ManageEncryption'
  | 'admin:ManageIntents'
  | 'admin:ManageQuotas'
  | 'admin:ManageRoles'
  | 'admin:ManageStsSessions'
  | 'admin:ManageUsers'
  | 'admin:RunMaintenance'

/** How an identity signed in, in words. */
export const KIND_LABEL: Record<IdentityKind, Key> = {
  'admin-token': 'shell.kindAdminToken',
  oidc: 'shell.kindOidc',
  password: 'shell.kindPassword',
}

/**
 * Whether a permission list grants `permission`: `*` (the admin token, a full-admin role),
 * the permission itself, or its area's wildcard (`admin:*`).
 */
export function hasPermission(
  permissions: readonly string[],
  permission: AdminPermission,
): boolean {
  if (permissions.includes('*') || permissions.includes(permission)) return true
  const area = permission.slice(0, permission.indexOf(':'))
  return permissions.includes(`${area}:*`)
}

/** Who is signed in (`/admin/v1/auth/whoami`), shared by the shell and every screen. */
export function useWhoami() {
  return useQuery({ queryKey: keys.whoami, queryFn: api.whoami, staleTime: 60_000, retry: false })
}

/**
 * Whether the signed-in identity may do something. Hiding an action is not protection —
 * the server decides — but an action the roles do not allow is not offered (StudentHub
 * FRONTEND_RULES §3). Until `whoami` answers nothing is allowed, so a button never appears
 * and then disappears.
 */
export function useCan(permission: AdminPermission): boolean {
  const me = useWhoami()
  return me.data ? hasPermission(me.data.permissions, permission) : false
}

/** The name to show for an identity: a person's name, their id, or "Admin token". */
export function identityName(who: WhoAmI, adminTokenLabel: string): string {
  if (who.kind === 'admin-token') return adminTokenLabel
  return who.name ?? who.id ?? adminTokenLabel
}

/** Initials for the avatar: the first letters of two words, or the first two letters. */
export function initialsOf(name: string): string {
  const words = name
    .trim()
    .split(/[\s._-]+/)
    .filter(Boolean)
  const letters =
    words.length >= 2
      ? `${words[0]?.[0] ?? ''}${words[1]?.[0] ?? ''}`
      : (words[0] ?? '').slice(0, 2)
  return letters.toUpperCase() || '·'
}
