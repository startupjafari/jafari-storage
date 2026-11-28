import { useEffect, useSyncExternalStore } from 'react'
import {
  Link,
  Outlet,
  createRootRoute,
  createRoute,
  createRouter,
  type RouterHistory,
} from '@tanstack/react-router'
import { useQueryClient } from '@tanstack/react-query'
import { currentToken, subscribe } from 'shared/api/auth'
import { Compass } from 'lucide-react'
import { Shell } from 'widgets/app-shell/ui/app-shell'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import { buttonVariants } from 'shared/ui/legacy/button'
import { SignIn } from 'features/sign-in/ui/sign-in-page'
import { useLoginRedirect } from 'features/sign-in/model/login-redirect'
import { useI18n } from 'shared/i18n'
import { OverviewPage } from 'pages/overview/ui/overview-page'
import { BucketsPage } from 'pages/buckets/ui/buckets-page'
import { BucketPage } from 'pages/bucket/ui/bucket-page'
import { AccessKeysPage } from 'pages/access-keys/ui/access-keys-page'
import { IntentsPage } from 'pages/intents/ui/intents-page'
import { AuditPage } from 'pages/audit/ui/audit-page'
import { EncryptionPage } from 'pages/encryption/ui/encryption-page'
import { ClusterPage } from 'pages/cluster/ui/cluster-page'
import { BackendsPage } from 'pages/backends/ui/backends-page'
import { MigrationsPage } from 'pages/migrations/ui/migrations-page'
import { SearchPage } from 'pages/search/ui/search-page'
import { CachePage } from 'pages/cache/ui/cache-page'
import { RolesPage } from 'pages/roles/ui/roles-page'

function useToken(): string | null {
  return useSyncExternalStore(subscribe, currentToken, currentToken)
}

function Root() {
  const token = useToken()
  const queryClient = useQueryClient()
  const login = useLoginRedirect()
  useEffect(() => {
    // Nothing cached under one token may be shown after signing out.
    if (!token) queryClient.clear()
  }, [token, queryClient])
  if (!token) return <SignIn login={login} />
  return (
    <Shell>
      <Outlet />
    </Shell>
  )
}

function NotFound() {
  const { t } = useI18n()
  return (
    <Page>
      <PageHeader title={t('notFound.title')} subtitle={t('notFound.subtitle')} />
      <EmptyState
        icon={<Compass aria-hidden />}
        title={t('notFound.emptyTitle')}
        description={t('notFound.emptyDescription')}
        action={
          <Link to="/" className={buttonVariants({ variant: 'outline', size: 'md' })}>
            {t('notFound.back')}
          </Link>
        }
      />
    </Page>
  )
}

const rootRoute = createRootRoute({ component: Root, notFoundComponent: NotFound })

const overviewRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/',
  component: OverviewPage,
})
const bucketsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/buckets',
  component: BucketsPage,
})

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
  component: BucketPage,
})

const accessKeysRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/access-keys',
  component: AccessKeysPage,
})
const rolesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/roles',
  component: RolesPage,
})
const intentsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/intents',
  component: IntentsPage,
})
const auditRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/audit',
  component: AuditPage,
})
const encryptionRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/encryption',
  component: EncryptionPage,
})
const clusterRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/cluster',
  component: ClusterPage,
})
const backendsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/backends',
  component: BackendsPage,
})
const migrationsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/migrations',
  component: MigrationsPage,
})
const searchRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/search',
  component: SearchPage,
})
const cacheRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/cache',
  component: CachePage,
})

const routeTree = rootRoute.addChildren([
  overviewRoute,
  bucketsRoute,
  bucketRoute,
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
    scrollRestoration: true,
  })
}

declare module '@tanstack/react-router' {
  interface Register {
    router: ReturnType<typeof createAppRouter>
  }
}
