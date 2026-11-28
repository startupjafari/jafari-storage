import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  KeyRound,
  Lock,
  LockOpen,
  PackageOpen,
  RefreshCcw,
  RotateCw,
  ShieldCheck,
} from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { RewrapReport } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { MetricTile } from 'shared/ui/legacy/metric-tile'
import { Badge } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { Alert } from 'shared/ui/legacy/alert'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import { Progress } from 'shared/ui/legacy/progress'
import {
  Table,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { LoadingState, QueryView } from 'shared/ui/legacy/query-state'
import { Bytes, Code, Hint, None } from 'shared/ui/legacy/legacy-data'
import { ConfirmDialog } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { formatBytes, formatNumber, formatPercent } from 'shared/lib/format'
import { translate, useI18n } from 'shared/i18n'

function rewrapSummary(r: RewrapReport): string {
  return `${translate('encryption.summary', { count: formatNumber(r.rewrapped), key: r.currentKeyId })}${
    r.failed ? translate('encryption.summaryFailed', { count: formatNumber(r.failed) }) : ''
  }${r.remaining ? translate('encryption.summaryRemaining') : ''}`
}

export function EncryptionPage() {
  const { t, rich } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const status = useQuery({ queryKey: keys.encryption, queryFn: api.encryption })
  const [confirmRotate, setConfirmRotate] = useState(false)
  const [last, setLast] = useState<RewrapReport | null>(null)

  const done = (r: RewrapReport, what: string) => {
    setLast(r)
    toast.success(what, rewrapSummary(r))
    void queryClient.invalidateQueries({ queryKey: keys.encryption })
  }
  const rotate = useMutation({
    mutationFn: api.rotateKek,
    onSuccess: (r) => done(r, t('encryption.rotated')),
    onError: (error) => toast.error(error, t('encryption.rotateFailed')),
    onSettled: () => setConfirmRotate(false),
  })
  const rewrap = useMutation({
    mutationFn: () => api.rewrap(),
    onSuccess: (r) => done(r, t('encryption.rewrapDone')),
    onError: (error) => toast.error(error, t('encryption.rewrapFailed')),
  })
  const busy = rotate.isPending || rewrap.isPending
  const configured = status.data ? status.data.provider !== null : false

  return (
    <Page>
      <PageHeader
        title={t('encryption.title')}
        subtitle={t('encryption.subtitle')}
        actions={
          status.isSuccess && (
            <>
              <Button
                variant="outline"
                size="md"
                disabled={!configured || busy}
                loading={rewrap.isPending}
                onClick={() => rewrap.mutate()}
              >
                <RefreshCcw aria-hidden />
                {t('encryption.rewrap')}
              </Button>
              <Button
                size="md"
                disabled={!configured || busy}
                loading={rotate.isPending}
                onClick={() => setConfirmRotate(true)}
              >
                <RotateCw aria-hidden />
                {t('encryption.rotate')}
              </Button>
            </>
          )
        }
      />
      <QueryView query={status} skeleton="tiles">
        {(s) => {
          const saved = s.logicalBytes > 0 ? Math.max(0, 1 - s.storedBytes / s.logicalBytes) : null
          return (
            <>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4 sh-stagger">
                <MetricTile
                  icon={s.enabled ? Lock : LockOpen}
                  tone={s.enabled ? 'text-success' : 'text-warning'}
                  label={t('encryption.newData')}
                  value={s.enabled ? t('encryption.encrypted') : t('encryption.notEncrypted')}
                  valueTone={s.enabled ? undefined : 'text-warning'}
                />
                <MetricTile
                  icon={ShieldCheck}
                  label={t('encryption.provider')}
                  value={s.provider ?? t('encryption.none')}
                  hint={s.provider ? undefined : t('encryption.providerHint')}
                />
                <MetricTile
                  icon={KeyRound}
                  tone="text-info"
                  label={t('encryption.currentKey')}
                  value={s.currentKeyId ?? t('encryption.none')}
                />
                <MetricTile
                  icon={PackageOpen}
                  tone="text-chart-3"
                  label={t('encryption.savedByCompression')}
                  value={saved === null ? '—' : formatPercent(saved, 0)}
                  hint={t('encryption.savedHint', {
                    stored: formatBytes(s.storedBytes),
                    logical: formatBytes(s.logicalBytes),
                  })}
                />
              </div>
              {!configured && (
                <Alert variant="warning" title={t('encryption.noProviderTitle')}>
                  {t('encryption.noProviderBody')}
                </Alert>
              )}
              {last && (
                <Alert
                  variant={last.failed ? 'warning' : 'success'}
                  role="status"
                  title={t('encryption.lastRun')}
                >
                  {rewrapSummary(last)}
                </Alert>
              )}
              <Hint title={t('encryption.howTitle')}>
                {rich('encryption.how', { em: (chunks) => <em>{chunks}</em> })}
              </Hint>
              <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
                <SectionPanel
                  className="lg:col-span-2"
                  icon={<KeyRound aria-hidden />}
                  title={t('encryption.keyUsage')}
                  subtitle={t('encryption.keyUsageSubtitle')}
                  flush
                >
                  {s.keys.length === 0 ? (
                    <EmptyState
                      className="m-4"
                      icon={<KeyRound />}
                      title={t('encryption.noBlobsTitle')}
                      description={t('encryption.noBlobsDescription')}
                    />
                  ) : (
                    <TableContainer label={t('encryption.keyUsage')}>
                      <Table>
                        <TableHeader>
                          <TableRow>
                            <TableHead>{t('encryption.key')}</TableHead>
                            <TableHead numeric>{t('encryption.blobs')}</TableHead>
                            <TableHead numeric>{t('encryption.stored')}</TableHead>
                          </TableRow>
                        </TableHeader>
                        <TableBody>
                          {s.keys.map((k) => (
                            <TableRow key={k.keyId ?? '(none)'}>
                              <TableCell>
                                <span className="inline-flex flex-wrap items-center gap-1.5">
                                  {k.keyId ? (
                                    <Code>{k.keyId}</Code>
                                  ) : (
                                    <None>{t('encryption.unencrypted')}</None>
                                  )}
                                  {k.current && (
                                    <Badge variant="success">{t('encryption.current')}</Badge>
                                  )}
                                  {k.keyId && !k.current && (
                                    <Badge variant="warning">{t('encryption.older')}</Badge>
                                  )}
                                </span>
                              </TableCell>
                              <TableCell numeric>{formatNumber(k.blobs)}</TableCell>
                              <TableCell numeric>
                                <Bytes value={k.storedBytes} />
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </TableContainer>
                  )}
                </SectionPanel>
                <SectionPanel
                  title={t('encryption.storage')}
                  subtitle={t('encryption.storageSubtitle')}
                >
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-baseline justify-between gap-2 text-xs">
                      <span className="font-medium">{t('encryption.data')}</span>
                      <span className="tabular-nums text-muted-foreground">
                        {formatBytes(s.logicalBytes)}
                      </span>
                    </div>
                    <Progress
                      label={t('encryption.data')}
                      value={s.logicalBytes > 0 ? 100 : 0}
                      indicatorClassName="bg-muted-foreground/40"
                    />
                  </div>
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-baseline justify-between gap-2 text-xs">
                      <span className="font-medium">{t('encryption.onDisk')}</span>
                      <span className="tabular-nums text-muted-foreground">
                        {formatBytes(s.storedBytes)}
                      </span>
                    </div>
                    <Progress
                      label={t('encryption.onDisk')}
                      value={s.logicalBytes > 0 ? (s.storedBytes / s.logicalBytes) * 100 : 0}
                      indicatorClassName="bg-success"
                    />
                  </div>
                  <p className="text-xs text-muted-foreground">
                    {saved === null
                      ? t('encryption.noData')
                      : t('encryption.compressionSaves', { percent: formatPercent(saved, 0) })}
                  </p>
                </SectionPanel>
              </div>
            </>
          )
        }}
      </QueryView>
      {status.isPending && <LoadingState shape="block" />}
      {confirmRotate && (
        <ConfirmDialog
          title={t('encryption.confirmTitle')}
          confirmLabel={t('encryption.confirm')}
          busy={rotate.isPending}
          onCancel={() => setConfirmRotate(false)}
          onConfirm={() => rotate.mutate()}
        >
          <p>{t('encryption.confirmBody')}</p>
          <p>{t('encryption.confirmNote')}</p>
        </ConfirmDialog>
      )}
    </Page>
  )
}
