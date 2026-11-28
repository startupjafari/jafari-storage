import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { toast } from 'sonner'
import { Boxes, Building2, MoreHorizontal, Pencil, Search, SearchX } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { Bucket, Quota, UsageEntry } from 'shared/api/types'
import {
  Badge,
  Button,
  Bytes,
  Card,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  EmptyState,
  ErrorState,
  Input,
  Modal,
  PageHeader,
  RelativeTime,
  SegmentedTabs,
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableHead,
  TableHeader,
  TableRow,
  TableSkeletonRows,
  TableText,
  useTableSort,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { QuotaEditor, QuotaUsage } from 'features/edit-quota'
import { useCan } from 'entities/session'
import { formatNumber } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'

type Section = 'buckets' | 'tenants'

// Name · tenant · versioning · objects · size · quota · created. On phones: name, objects, size.
const BUCKET_COLS = ['22%', '12%', '11%', '10%', '11%', '20%', '14%'] as const
const BUCKET_COLS_NARROW = ['50%', '0', '0', '22%', '28%', '0', '0'] as const
const HIDE = 'hidden md:table-cell'
const BUCKET_SKELETON = [undefined, HIDE, HIDE, undefined, undefined, HIDE, HIDE]

// Tenant · objects · size · quota · actions. On phones: tenant, size and actions.
const TENANT_COLS = ['28%', '16%', '16%', 'calc(40% - 3.5rem)', '3.5rem'] as const
const TENANT_COLS_NARROW = ['45%', '0', 'calc(55% - 3.5rem)', '0', '3.5rem'] as const
const TENANT_SKELETON = [undefined, HIDE, undefined, HIDE, undefined]

interface BucketRow {
  bucket: Bucket
  usage: UsageEntry | undefined
}

// Sort accessors live outside the components (they are useMemo dependencies).
const bucketSortValue = (row: BucketRow, key: string): unknown => {
  switch (key) {
    case 'name':
      return row.bucket.name
    case 'tenant':
      return row.bucket.tenantId
    case 'objects':
      return row.usage?.objects
    case 'size':
      return row.usage?.bytes
    case 'created':
      return row.bucket.createdAt
    default:
      return null
  }
}

const tenantSortValue = (row: UsageEntry, key: string): unknown => {
  switch (key) {
    case 'tenant':
      return row.id
    case 'objects':
      return row.objects
    case 'size':
      return row.bytes
    default:
      return null
  }
}

export function BucketsPage() {
  const { t } = useI18n()
  const [section, setSection] = useState<Section>('buckets')
  const [filter, setFilter] = useState('')

  return (
    <div className="flex min-h-0 w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('buckets.title')}
        subtitle={t('buckets.subtitle')}
        tabs={
          <SegmentedTabs<Section>
            value={section}
            onChange={setSection}
            aria-label={t('buckets.sections')}
            items={[
              { value: 'buckets', label: t('buckets.all') },
              { value: 'tenants', label: t('buckets.tenants') },
            ]}
          />
        }
        actions={
          section === 'buckets' && (
            <div className="relative w-full sm:w-56">
              <Search
                className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground"
                aria-hidden
              />
              <Input
                type="search"
                size="md"
                className="pl-9"
                placeholder={t('buckets.filterPlaceholder')}
                aria-label={t('buckets.filterLabel')}
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
              />
            </div>
          )
        }
      />
      {section === 'buckets' ? (
        <BucketsTable filter={filter} onClearFilter={() => setFilter('')} />
      ) : (
        <TenantsTable />
      )}
    </div>
  )
}

function BucketsTable({ filter, onClearFilter }: { filter: string; onClearFilter: () => void }) {
  const { t, e } = useI18n()
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage })

  const usageByName = new Map<string, UsageEntry>()
  for (const u of usage.data?.buckets ?? []) if (u.name) usageByName.set(u.name, u)
  const all: BucketRow[] = (buckets.data?.buckets ?? []).map((b) => ({
    bucket: b,
    usage: usageByName.get(b.name),
  }))
  const needle = filter.trim()
  const shown = all.filter((r) => r.bucket.name.includes(needle))
  const { rows, sort, toggle } = useTableSort(shown, bucketSortValue)

  if (buckets.isError) {
    return (
      <ErrorState
        error={buckets.error}
        title={t('buckets.loadFailed')}
        onRetry={() => void buckets.refetch()}
      />
    )
  }
  if (buckets.isSuccess && all.length === 0) {
    return (
      <EmptyState
        icon={<Boxes className="size-6" aria-hidden />}
        title={t('buckets.emptyTitle')}
        description={t('buckets.emptyDescription', {
          command: 'aws s3 mb s3://photos --endpoint-url https://your-node',
        })}
      />
    )
  }
  if (buckets.isSuccess && shown.length === 0) {
    return (
      <EmptyState
        icon={<SearchX className="size-6" aria-hidden />}
        title={t('buckets.noMatch', { filter: needle })}
        description={t('buckets.noMatchDescription')}
        action={
          <Button variant="outline" onClick={onClearFilter}>
            {t('buckets.clearFilter')}
          </Button>
        }
      />
    )
  }

  return (
    <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
      <Table
        fixed
        scrollBody
        fill
        cols={BUCKET_COLS}
        colsNarrow={BUCKET_COLS_NARROW}
        aria-label={t('buckets.all')}
      >
        <TableHeader>
          <TableRow>
            <TableHead sortKey="name" sort={sort} onSort={toggle}>
              {t('buckets.name')}
            </TableHead>
            <TableHead sortKey="tenant" sort={sort} onSort={toggle} className={HIDE}>
              {t('buckets.tenant')}
            </TableHead>
            <TableHead className={HIDE}>{t('buckets.versioning')}</TableHead>
            <TableHead sortKey="objects" sort={sort} onSort={toggle} numeric>
              {t('buckets.objects')}
            </TableHead>
            <TableHead sortKey="size" sort={sort} onSort={toggle} numeric>
              {t('buckets.size')}
            </TableHead>
            <TableHead className={HIDE}>{t('buckets.quota')}</TableHead>
            <TableHead sortKey="created" sort={sort} onSort={toggle} className={HIDE}>
              {t('buckets.created')}
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {buckets.isPending && <TableSkeletonRows columns={BUCKET_SKELETON} />}
          {rows.map(({ bucket: b, usage: u }) => (
            <TableRow key={b.name} className="hover:bg-muted/40">
              <TableCell>
                <Link
                  to="/buckets/$bucket"
                  params={{ bucket: b.name }}
                  className="flex min-w-0 items-center gap-2 rounded-md font-medium outline-none hover:text-primary focus-visible:ring-2 focus-visible:ring-ring/40"
                >
                  <span className="flex size-7 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                    <Boxes className="size-3.5" aria-hidden />
                  </span>
                  <TableText value={b.name} />
                </Link>
              </TableCell>
              <TableCell className={HIDE}>
                <TableText value={b.tenantId} className="font-mono text-xs" />
              </TableCell>
              <TableCell className={HIDE}>
                <Badge variant={b.versioning === 'enabled' ? 'info' : 'secondary'}>
                  {e('versioning', b.versioning)}
                </Badge>
              </TableCell>
              <TableCell className="text-right tabular-nums">
                {u ? formatNumber(u.objects) : <TableEmpty />}
              </TableCell>
              <TableCell className="text-right tabular-nums">
                {u ? <Bytes value={u.bytes} /> : <TableEmpty />}
              </TableCell>
              <TableCell className={HIDE}>
                <QuotaUsage entry={u} />
              </TableCell>
              <TableCell className={`${HIDE} text-muted-foreground`}>
                <RelativeTime iso={b.createdAt} />
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </Card>
  )
}

function TenantsTable() {
  const { t } = useI18n()
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage })
  const canManage = useCan('admin:ManageQuotas')
  const [editing, setEditing] = useState<UsageEntry | null>(null)
  const { rows, sort, toggle } = useTableSort(usage.data?.tenants ?? [], tenantSortValue)

  if (usage.isError) {
    return (
      <ErrorState
        error={usage.error}
        title={t('buckets.tenantsLoadFailed')}
        onRetry={() => void usage.refetch()}
      />
    )
  }
  if (usage.isSuccess && usage.data.tenants.length === 0) {
    return (
      <EmptyState
        icon={<Building2 className="size-6" aria-hidden />}
        title={t('buckets.tenantsEmptyTitle')}
        description={t('buckets.tenantsEmptyDescription')}
      />
    )
  }

  return (
    <>
      <p className="text-xs text-muted-foreground">{t('buckets.tenantsSubtitle')}</p>
      <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
        <Table
          fixed
          scrollBody
          fill
          cols={TENANT_COLS}
          colsNarrow={TENANT_COLS_NARROW}
          aria-label={t('buckets.tenants')}
        >
          <TableHeader>
            <TableRow>
              <TableHead sortKey="tenant" sort={sort} onSort={toggle}>
                {t('buckets.tenant')}
              </TableHead>
              <TableHead sortKey="objects" sort={sort} onSort={toggle} numeric className={HIDE}>
                {t('buckets.objects')}
              </TableHead>
              <TableHead sortKey="size" sort={sort} onSort={toggle} numeric>
                {t('buckets.size')}
              </TableHead>
              <TableHead className={HIDE}>{t('buckets.quota')}</TableHead>
              <TableHead>
                <span className="sr-only">{t('common.actions')}</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {usage.isPending && <TableSkeletonRows columns={TENANT_SKELETON} />}
            {rows.map((tenant) => (
              <TableRow key={tenant.id}>
                <TableCell>
                  <TableText value={tenant.id} className="font-mono text-xs" />
                </TableCell>
                <TableCell className={`${HIDE} text-right tabular-nums`}>
                  {formatNumber(tenant.objects)}
                </TableCell>
                <TableCell className="text-right tabular-nums">
                  <Bytes value={tenant.bytes} />
                </TableCell>
                <TableCell className={HIDE}>
                  <QuotaUsage entry={tenant} />
                </TableCell>
                <TableCell className="text-right">
                  {canManage && (
                    <DropdownMenu>
                      <DropdownMenuTrigger asChild>
                        <Button
                          variant="ghost"
                          size="sm"
                          icon
                          aria-label={t('buckets.tenantActions', { tenant: tenant.id })}
                        >
                          <MoreHorizontal className="size-4" aria-hidden />
                        </Button>
                      </DropdownMenuTrigger>
                      <DropdownMenuContent align="end">
                        <DropdownMenuItem onClick={() => setEditing(tenant)}>
                          <Pencil aria-hidden />
                          {tenant.quota ? t('buckets.editQuota') : t('buckets.setQuota')}
                        </DropdownMenuItem>
                      </DropdownMenuContent>
                    </DropdownMenu>
                  )}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Card>
      {editing && (
        <TenantQuotaModal
          tenant={editing.id}
          quota={editing.quota}
          onClose={() => setEditing(null)}
        />
      )}
    </>
  )
}

function TenantQuotaModal({
  tenant,
  quota,
  onClose,
}: {
  tenant: string
  quota: Quota | null
  onClose: () => void
}) {
  const { t } = useI18n()
  const { show } = useErrorToast('tenant-quota')
  const queryClient = useQueryClient()
  const done = () => {
    void queryClient.invalidateQueries({ queryKey: keys.usage })
    onClose()
  }
  const save = useMutation({
    mutationFn: (q: Quota) => api.putTenantQuota(tenant, q),
    onSuccess: () => {
      toast.success(t('buckets.tenantQuotaSaved', { tenant }))
      done()
    },
    onError: (error) => show(error, t('quota.saveFailed')),
  })
  const clear = useMutation({
    mutationFn: () => api.deleteTenantQuota(tenant),
    onSuccess: () => {
      toast.success(t('buckets.tenantQuotaRemoved', { tenant }))
      done()
    },
    onError: (error) => show(error, t('quota.removeFailed')),
  })
  return (
    <Modal title={t('buckets.tenantQuotaTitle', { tenant })} onClose={onClose} size="lg">
      <div className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t('buckets.tenantQuotaDescription')}</p>
        <QuotaEditor
          clearMessage={t('buckets.tenantQuotaClear', { tenant })}
          quota={quota}
          busy={save.isPending || clear.isPending}
          onSave={(q) => save.mutate(q)}
          onClear={() => clear.mutate()}
        />
      </div>
    </Modal>
  )
}
