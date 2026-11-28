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
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import type { Encryption, RewrapReport } from 'shared/api/types'
import { useCan } from 'entities/session'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Bytes,
  Button,
  Code,
  EmptyState,
  Hint,
  MetricTile,
  PageHeader,
  Progress,
  QueryView,
  SectionPanel,
  Skeleton,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  useConfirm,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { formatBytes, formatNumber, formatPercent } from 'shared/lib/format'
import { translate, useI18n } from 'shared/i18n'

type EncryptionKeyUsage = Encryption['keys'][number]

function rewrapSummary(r: RewrapReport): string {
  return `${translate('encryption.summary', { count: formatNumber(r.rewrapped), key: r.currentKeyId })}${
    r.failed ? translate('encryption.summaryFailed', { count: formatNumber(r.failed) }) : ''
  }${r.remaining ? translate('encryption.summaryRemaining') : ''}`
}

/** Key · blobs · stored. */
const KEY_COLS = ['50%', '20%', '30%'] as const

function EncryptionSkeleton() {
  return (
    <>
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-4">
        {['provider', 'key', 'new-data', 'saved'].map((k) => (
          <Skeleton key={k} className="h-24 rounded-xl" />
        ))}
      </div>
      <Skeleton fill className="min-h-64 rounded-xl" />
    </>
  )
}

export function EncryptionPage() {
  const { t, rich } = useI18n()
  const confirm = useConfirm()
  const canManage = useCan('admin:ManageEncryption')
  const { show } = useErrorToast('encryption')
  const queryClient = useQueryClient()
  const status = useQuery({ queryKey: keys.encryption, queryFn: api.encryption })
  const [last, setLast] = useState<RewrapReport | null>(null)

  const done = (r: RewrapReport, what: string) => {
    setLast(r)
    toast.success(what, { description: rewrapSummary(r) })
    void queryClient.invalidateQueries({ queryKey: keys.encryption })
  }
  const rotate = useMutation({
    mutationFn: api.rotateKek,
    onSuccess: (r) => done(r, t('encryption.rotated')),
    onError: (error) => show(error, t('encryption.rotateFailed')),
  })
  const rewrap = useMutation({
    mutationFn: () => api.rewrap(),
    onSuccess: (r) => done(r, t('encryption.rewrapDone')),
    onError: (error) => show(error, t('encryption.rewrapFailed')),
  })
  const busy = rotate.isPending || rewrap.isPending
  const configured = status.data ? status.data.provider !== null : false

  async function askRotate() {
    const ok = await confirm({
      title: t('encryption.confirmTitle'),
      description: `${t('encryption.confirmBody')} ${t('encryption.confirmNote')}`,
      confirmLabel: t('encryption.confirm'),
    })
    if (ok) rotate.mutate()
  }

  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('encryption.title')}
        subtitle={t('encryption.subtitle')}
        actions={
          status.isSuccess &&
          canManage && (
            <>
              {/* Without a provider both stay off; the warning below says why (§8). */}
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
                onClick={() => void askRotate()}
              >
                <RotateCw aria-hidden />
                {t('encryption.rotate')}
              </Button>
            </>
          )
        }
      />
      <QueryView query={status} skeleton={<EncryptionSkeleton />}>
        {(s) => {
          const saved = s.logicalBytes > 0 ? Math.max(0, 1 - s.storedBytes / s.logicalBytes) : null
          return (
            <>
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-4">
                <MetricTile
                  index={0}
                  icon={s.enabled ? Lock : LockOpen}
                  tone={s.enabled ? 'text-success' : 'text-warning'}
                  label={t('encryption.newData')}
                  value={s.enabled ? t('encryption.encrypted') : t('encryption.notEncrypted')}
                  valueTone={s.enabled ? undefined : 'text-warning'}
                />
                <MetricTile
                  index={1}
                  icon={ShieldCheck}
                  label={t('encryption.provider')}
                  value={s.provider ?? t('encryption.none')}
                  hint={s.provider ? undefined : t('encryption.providerHint')}
                />
                <MetricTile
                  index={2}
                  icon={KeyRound}
                  tone="text-info"
                  label={t('encryption.currentKey')}
                  value={s.currentKeyId ?? t('encryption.none')}
                />
                <MetricTile
                  index={3}
                  icon={PackageOpen}
                  tone="text-success"
                  label={t('encryption.savedByCompression')}
                  value={saved === null ? null : formatPercent(saved, 0)}
                  hint={t('encryption.savedHint', {
                    stored: formatBytes(s.storedBytes),
                    logical: formatBytes(s.logicalBytes),
                  })}
                />
              </div>
              {!configured && (
                <Alert variant="warning">
                  <LockOpen aria-hidden />
                  <AlertTitle>{t('encryption.noProviderTitle')}</AlertTitle>
                  <AlertDescription>{t('encryption.noProviderBody')}</AlertDescription>
                </Alert>
              )}
              {last && (
                <Alert variant={last.failed ? 'warning' : 'success'} role="status">
                  <RotateCw aria-hidden />
                  <AlertTitle>{t('encryption.lastRun')}</AlertTitle>
                  <AlertDescription>{rewrapSummary(last)}</AlertDescription>
                </Alert>
              )}
              <Hint title={t('encryption.howTitle')}>
                {rich('encryption.how', { em: (chunks) => <em>{chunks}</em> })}
              </Hint>
              {/* The last row takes the free height of the page from `lg`. */}
              <div className="grid grid-cols-1 items-start gap-4 lg:flex-1 lg:grid-cols-3 lg:items-stretch">
                <SectionPanel
                  className="lg:col-span-2"
                  title={t('encryption.keyUsage')}
                  subtitle={t('encryption.keyUsageSubtitle')}
                  bodyClassName={s.keys.length === 0 ? 'flex flex-1 flex-col p-4' : 'p-0'}
                >
                  {s.keys.length === 0 ? (
                    <EmptyState
                      icon={<KeyRound className="size-6" aria-hidden />}
                      title={t('encryption.noBlobsTitle')}
                      description={t('encryption.noBlobsDescription')}
                    />
                  ) : (
                    <Table fixed cols={KEY_COLS} aria-label={t('encryption.keyUsage')}>
                      <TableHeader>
                        <TableRow>
                          <TableHead>{t('encryption.key')}</TableHead>
                          <TableHead numeric>{t('encryption.blobs')}</TableHead>
                          <TableHead numeric>{t('encryption.stored')}</TableHead>
                        </TableRow>
                      </TableHeader>
                      <TableBody>
                        {s.keys.map((k) => (
                          <KeyRow key={k.keyId ?? '(none)'} k={k} />
                        ))}
                      </TableBody>
                    </Table>
                  )}
                </SectionPanel>
                <SectionPanel
                  title={t('encryption.storage')}
                  subtitle={t('encryption.storageSubtitle')}
                  bodyClassName="flex flex-col gap-4"
                >
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-baseline justify-between gap-2 text-xs">
                      <span className="font-medium">{t('encryption.data')}</span>
                      <span className="text-muted-foreground tabular-nums">
                        {formatBytes(s.logicalBytes)}
                      </span>
                    </div>
                    <Progress
                      aria-label={t('encryption.data')}
                      value={s.logicalBytes > 0 ? 100 : 0}
                      indicatorClassName="bg-muted-foreground/40"
                    />
                  </div>
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-baseline justify-between gap-2 text-xs">
                      <span className="font-medium">{t('encryption.onDisk')}</span>
                      <span className="text-muted-foreground tabular-nums">
                        {formatBytes(s.storedBytes)}
                      </span>
                    </div>
                    <Progress
                      aria-label={t('encryption.onDisk')}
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
    </div>
  )
}

function KeyRow({ k }: { k: EncryptionKeyUsage }) {
  const { t } = useI18n()
  return (
    <TableRow>
      <TableCell>
        <span className="flex min-w-0 flex-wrap items-center gap-1.5">
          {k.keyId ? (
            <Code>{k.keyId}</Code>
          ) : (
            <span className="text-muted-foreground">{t('encryption.unencrypted')}</span>
          )}
          {k.current && <Badge variant="success">{t('encryption.current')}</Badge>}
          {k.keyId && !k.current && <Badge variant="warning">{t('encryption.older')}</Badge>}
        </span>
      </TableCell>
      <TableCell className="text-right tabular-nums">{formatNumber(k.blobs)}</TableCell>
      <TableCell className="text-right">
        <Bytes value={k.storedBytes} />
      </TableCell>
    </TableRow>
  )
}
