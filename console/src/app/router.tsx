import { useSyncExternalStore, type ComponentType, type ReactElement } from 'react'
import {
  Navigate,
  Outlet,
  createRootRoute,
  createRoute,
  createRouter,
  useRouterState,
  type RouterHistory,
} from '@tanstack/react-router'
import { Compass } from 'lucide-react'
import { currentToken, subscribe } from 'shared/api/auth'
import { useI18n } from 'shared/i18n'
import { ErrorScreen, Forbidden, StatusScreen } from 'shared/ui'
import { hasPermission, useWhoami, type AdminPermission } from 'entities/session'
import { SignIn, useLoginRedirect } from 'features/sign-in'
import { AppShell } from 'widgets/app-shell'
import { AccountPage } from 'pages/account'
import { OverviewPage } from 'pages/overview'
import { BucketsPage } from 'pages/buckets'
import { BucketPage } from 'pages/bucket'
import { AccessKeysPage } from 'pages/access-keys'
import { IntentsPage } from 'pages/intents'
import { AuditPage } from 'pages/audit'
import { EncryptionPage } from 'pages/encryption'
import { ClusterPage } from 'pages/cluster'
import { BackendsPage } from 'pages/backends'
import { MigrationsPage } from 'pages/migrations'
import { SearchPage } from 'pages/search'
import { CachePage } from 'pages/cache'
import { RolesPage } from 'pages/roles'
import { UsersPage } from 'pages/users'

function useToken(): string | null {
  return useSyncExternalStore(subscribe, currentToken, currentToken)
}

function Root() {
  const token = useToken()
  const login = useLoginRedirect()
  if (!token) return <SignIn login={login} />
  return (
    <AppShell>
      <Outlet />
    </AppShell>
  )
}

/** 404 inside the shell (StudentHub's not-found: the code, the address and the way back). */
function NotFound() {
  const { t } = useI18n()
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  return (
    <StatusScreen
      code="404"
      icon={Compass}
      title={t('ui.notFound')}
      description={t('ui.notFoundDesc')}
      detail={{ label: t('ui.notFoundPath'), value: pathname }}
      showHome
      showBack
    />
  )
}

/**
 * A screen that needs a permission. Without it the screen is not opened: a 403 screen says
 * so, instead of a page of failing requests. While `whoami` is on its way the screen
 * renders — its own requests are checked by the server anyway.
 */
function guarded(Page: ComponentType, permission: AdminPermission): () => ReactElement {
  function Guarded() {
    const me = useWhoami()
    if (me.data && !hasPermission(me.data.permissions, permission)) return <Forbidden />
    return <Page />
  }
  Guarded.displayName = `Guarded(${Page.displayName ?? Page.name})`
  return Guarded
}

/**
 * The start page. An identity that may not read the node (a console user without roles yet)
 * has nothing to see on the overview: it lands on its account instead.
 */
function Home() {
  const me = useWhoami()
  if (me.data && !hasPermission(me.data.permissions, 'admin:Read')) {
    return <Navigate to="/account" replace />
  }
  return <OverviewPage />
}

const rootRoute = createRootRoute({
  component: Root,
  notFoundComponent: NotFound,
  errorComponent: ({ error, reset }) => <ErrorScreen error={error as Error} reset={reset} />,
})

const read = 'admin:Read' as const

export interface BucketSearch {
  prefix?: string
  key?: string
}

export const bucketRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/buckets/$bucket',
  validateSearch: (search: Record<string, unknown>): BucketSearch => ({
    prefix: typeof search.prefix === 'string' && search.prefix ? search.prefix : undefined,
    key: typeof search.key === 'string' && search.key ? search.key : undefined,
  }),
  component: guarded(BucketPage, read),
})

const homeRoute = createRoute({ getParentRoute: () => rootRoute, path: '/', component: Home })
const accountRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/account',
  component: AccountPage,
})
const bucketsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/buckets',
  component: guarded(BucketsPage, read),
})
const usersRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/users',
  component: guarded(UsersPage, read),
})
const accessKeysRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/access-keys',
  component: guarded(AccessKeysPage, read),
})
const rolesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/roles',
  component: guarded(RolesPage, read),
})
const intentsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/intents',
  component: guarded(IntentsPage, read),
})
const auditRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/audit',
  component: guarded(AuditPage, 'admin:ReadAudit'),
})
const encryptionRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/encryption',
  component: guarded(EncryptionPage, read),
})
const clusterRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/cluster',
  component: guarded(ClusterPage, read),
})
const backendsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/backends',
  component: guarded(BackendsPage, read),
})
const migrationsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/migrations',
  component: guarded(MigrationsPage, read),
})
const searchRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/search',
  component: guarded(SearchPage, read),
})
const cacheRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/cache',
  component: guarded(CachePage, read),
})

const routeTree = rootRoute.addChildren([
  homeRoute,
  accountRoute,
  bucketsRoute,
  bucketRoute,
  usersRoute,
  accessKeysRoute,
  rolesRoute,
  intentsRoute,
  auditRoute,
  encryptionRoute,
  clusterRoute,
  backendsRoute,
  migrationsRoute,
  searchRoute,
  cacheRoute,
])

export const BASEPATH = '/console'

export function createAppRouter(history?: RouterHistory) {
  return createRouter({
    routeTree,
    basepath: BASEPATH,
    history,
    defaultPreload: false,
  })
}

declare module '@tanstack/react-router' {
  interface Register {
    router: ReturnType<typeof createAppRouter>
  }
}
