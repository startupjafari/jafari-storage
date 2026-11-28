import { api } from 'shared/api/endpoints'
import { signOut } from 'shared/api/auth'

/**
 * Sign out: end the server session (a password or OIDC session; the admin token has none)
 * without waiting for it, then forget the token. The app root clears every cached query
 * when the token goes, so nothing of this identity is shown to the next one.
 */
export function endSession(): void {
  void api.logout().catch(() => undefined)
  signOut('manual')
}
