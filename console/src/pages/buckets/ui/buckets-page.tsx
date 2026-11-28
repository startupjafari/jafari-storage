import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Boxes, ChevronRight, Search, SearchX } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { Quota, UsageEntry } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import {
  Table,
  TableActions,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { QueryView } from 'shared/ui/legacy/query-state'
import { Bytes, Code, None, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { QuotaEditor, QuotaUsage } from 'features/edit-quota/ui/quota-editor'
import { Modal } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { formatNumber } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'

export function BucketsPage() {
  const { t, rich, e } = useI18n()
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage })
  const [filter, setFilter] = useState('')

  const usageByName = new Map<string, UsageEntry>()
  for (const u of usage.data?.buckets ?? []) if (u.name) usageByName.set(u.name, u)

  return (
    <Page>
      <PageHeader
        title={t('buckets.title')}
        subtitle={t('buckets.subtitle')}
        actions={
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
        }
      />
      <SectionPanel
        icon={<Boxes aria-hidden />}
        title={t('buckets.all')}
        subtitle={t('buckets.allSubtitle')}
        flush
      >
        <QueryView query={buckets} skeleton="table">
          {({ buckets: list }) => {
            const shown = list.filter((b) => b.name.includes(filter.trim()))
            if (list.length === 0)
              return (
                <EmptyState
                  className="m-4"
                  icon={<Boxes />}
                  title={t('buckets.emptyTitle')}
                  description={rich('buckets.emptyDescription', {
                    command: <Code>aws s3 mb s3://photos --endpoint-url https://your-node</Code>,
                  })}
                />
              )
            if (shown.length === 0)
              return (
                <EmptyState
                  className="m-4"
                  icon={<SearchX />}
                  title={t('buckets.noMatch', { filter })}
                  description={t('buckets.noMatchDescription')}
                  action={
                    <Button variant="outline" size="sm" onClick={() => setFilter('')}>
                      {t('buckets.clearFilter')}
                    </Button>
                  }
                />
              )
            return (
              <TableContainer label={t('buckets.title')}>
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{t('buckets.name')}</TableHead>
                      <TableHead className="hidden md:table-cell">{t('buckets.tenant')}</TableHead>
                      <TableHead className="hidden sm:table-cell">
                        {t('buckets.versioning')}
                      </TableHead>
                      <TableHead numeric>{t('buckets.objects')}</TableHead>
                      <TableHead numeric>{t('buckets.size')}</TableHead>
                      <TableHead className="hidden md:table-cell">{t('buckets.quota')}</TableHead>
                      <TableHead className="hidden lg:table-cell">{t('buckets.created')}</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {shown.map((b) => {
                      const u = usageByName.get(b.name)
                      return (
                        <TableRow key={b.name} className="hover:bg-muted/40">
                          <TableCell>
                            <Link
                              to="/buckets/$bucket"
                              params={{ bucket: b.name }}
                              className="group inline-flex items-center gap-2 rounded-md font-medium text-foreground outline-none hover:text-primary focus-visible:ring-2 focus-visible:ring-ring/40"
                            >
                              <span className="flex size-7 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                                <Boxes className="size-3.5" aria-hidden />
                              </span>
                              {b.name}
                              <ChevronRight
                                className="size-4 text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100"
                                aria-hidden
                              />
                            </Link>
                          </TableCell>
                          <TableCell className="hidden md:table-cell">
                            <Code>{b.tenantId}</Code>
                          </TableCell>
                          <TableCell className="hidden sm:table-cell">
                            <Badge variant={b.versioning === 'enabled' ? 'info' : 'secondary'}>
                              {e('versioning', b.versioning)}
                            </Badge>
                          </TableCell>
                          <TableCell numeric>
                            {u ? formatNumber(u.objects) : <None>—</None>}
                          </TableCell>
                          <TableCell numeric>
                            {u ? <Bytes value={u.bytes} /> : <None>—</None>}
                          </TableCell>
                          <TableCell className="hidden md:table-cell">
                            <QuotaUsage entry={u} />
                          </TableCell>
                          <TableCell className="hidden text-muted-foreground lg:table-cell">
                            <RelativeTime iso={b.createdAt} />
                          </TableCell>
                        </TableRow>
                      )
                    })}
                  </TableBody>
                </Table>
              </TableContainer>
            )
          }}
        </QueryView>
      </SectionPanel>

      <SectionPanel title={t('buckets.tenants')} subtitle={t('buckets.tenantsSubtitle')} flush>
        <QueryView query={usage} skeleton="table">
          {({ tenants }) =>
            tenants.length === 0 ? (
              <EmptyState
                className="m-4"
                title={t('buckets.tenantsEmptyTitle')}
                description={t('buckets.tenantsEmptyDescription')}
              />
            ) : (
              <TableContainer label={t('buckets.tenants')}>
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{t('buckets.tenant')}</TableHead>
                      <TableHead numeric>{t('buckets.objects')}</TableHead>
                      <TableHead numeric>{t('buckets.size')}</TableHead>
                      <TableHead className="hidden sm:table-cell">{t('buckets.quota')}</TableHead>
                      <TableHead>
                        <span className="sr-only">{t('common.actions')}</span>
                      </TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {tenants.map((t) => (
                      <TableRow key={t.id}>
                        <TableCell>
                          <Code>{t.id}</Code>
                        </TableCell>
                        <TableCell numeric>{formatNumber(t.objects)}</TableCell>
                        <TableCell numeric>
                          <Bytes value={t.bytes} />
                        </TableCell>
                        <TableCell className="hidden sm:table-cell">
                          <QuotaUsage entry={t} />
                        </TableCell>
                        <TableCell>
                          <TableActions>
                            <TenantQuotaButton tenant={t.id} quota={t.quota} />
                          </TableActions>
                        </TableCell>
                      </TableRow>
                    ))}
                  </TableBody>
                </Table>
              </TableContainer>
            )
          }
        </QueryView>
      </SectionPanel>
    </Page>
  )
}

function TenantQuotaButton({ tenant, quota }: { tenant: string; quota: Quota | null }) {
  const { t, rich } = useI18n()
  const [open, setOpen] = useState(false)
  const toast = useToast()
  const queryClient = useQueryClient()
  const done = () => {
    void queryClient.invalidateQueries({ queryKey: keys.usage })
    setOpen(false)
  }
  const save = useMutation({
    mutationFn: (q: Quota) => api.putTenantQuota(tenant, q),
    onSuccess: () => {
      toast.success(t('buckets.tenantQuotaSaved', { tenant }))
      done()
    },
    onError: (error) => toast.error(error, t('quota.saveFailed')),
  })
  const clear = useMutation({
    mutationFn: () => api.deleteTenantQuota(tenant),
    onSuccess: () => {
      toast.success(t('buckets.tenantQuotaRemoved', { tenant }))
      done()
    },
    onError: (error) => toast.error(error, t('quota.removeFailed')),
  })
  return (
    <>
      <Button variant="outline" size="sm" onClick={() => setOpen(true)}>
        {quota ? t('buckets.editQuota') : t('buckets.setQuota')}
      </Button>
      {open && (
        <Modal
          title={t('buckets.tenantQuotaTitle', { tenant })}
          description={t('buckets.tenantQuotaDescription')}
          onClose={() => setOpen(false)}
        >
          <QuotaEditor
            clearMessage={rich('buckets.tenantQuotaClear', {
              tenant,
              code: (chunks) => <Code>{chunks}</Code>,
            })}
            quota={quota}
            busy={save.isPending || clear.isPending}
            onSave={(q) => save.mutate(q)}
            onClear={() => clear.mutate()}
          />
        </Modal>
      )}
    </>
  )
}
